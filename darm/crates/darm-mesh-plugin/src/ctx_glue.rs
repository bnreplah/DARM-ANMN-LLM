//! Glue shared by every fabric tool: the combined handle, lock helpers and
//! error mapping. Nothing here reaches the network.

use crate::SharedNode;
use crate::ctx_runtime::{CtxRuntime, SharedCtx, lock_ctx};
use crate::node::DarmNode;
use darm_context::{ContextError, NamespaceName};
use mesh_llm_plugin::PluginError;
use std::sync::Arc;

/// The node and the fabric runtime. Lock order: node, then ctx.
#[derive(Clone)]
pub struct Fabric {
    pub node: SharedNode,
    pub ctx: SharedCtx,
}

impl Fabric {
    pub fn new(node: SharedNode, ctx: SharedCtx) -> Self {
        Self { node, ctx }
    }

    /// Run `f` with both locks held (node first). Poisoned locks are errors.
    pub fn with_both<T>(
        &self,
        f: impl FnOnce(&mut DarmNode, &mut CtxRuntime) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        let mut node = self
            .node
            .lock()
            .map_err(|_| PluginError::internal("node state is unavailable"))?;
        let mut rt = lock_ctx(&self.ctx)?;
        f(&mut node, &mut rt)
    }

    /// Run `f` with only the fabric runtime locked.
    pub fn with_ctx<T>(
        &self,
        f: impl FnOnce(&mut CtxRuntime) -> Result<T, PluginError>,
    ) -> Result<T, PluginError> {
        let mut rt = lock_ctx(&self.ctx)?;
        f(&mut rt)
    }

    pub fn shared(node: &SharedNode, ctx: &SharedCtx) -> Self {
        Self::new(Arc::clone(node), Arc::clone(ctx))
    }
}

/// Map a context error to a tool error. Caller mistakes become
/// `invalid_params`; storage faults become `internal` with a fixed text so no
/// path or key material can leak.
///
/// SECURITY: the `Display` of the remaining variants names only the caller's
/// own input (a malformed reference) or a fixed code (`denied: Namespace`,
/// `not found`); none carries a namespace other than the one asked about, a
/// path or key material. Keep it that way when adding variants.
pub fn ctx_err(error: ContextError) -> PluginError {
    match error {
        ContextError::Corrupt(_) | ContextError::Io(_) | ContextError::Unimplemented(_) => {
            PluginError::internal("context store error")
        }
        other => PluginError::invalid_params(other.to_string()),
    }
}

pub fn bad(message: impl Into<String>) -> PluginError {
    PluginError::invalid_params(message)
}

/// Parse a namespace argument. `_ctx` is reserved for anchors and is
/// rejected here (and by `NamespaceName::parse` itself).
///
/// Threat model: `text` is hostile. The charset, length and the reserved
/// name are checked; the error text is fixed and echoes nothing.
pub fn parse_ns(text: &str) -> Result<NamespaceName, PluginError> {
    NamespaceName::parse(text)
        .map_err(|_| bad("namespace must be 1..=40 characters of [a-z0-9_.-] and not _ctx"))
}

/// `true` when `namespace` is the reserved anchor namespace in any spelling
/// the memory tag mapping would collapse onto `ns:_ctx`.
pub fn is_reserved_namespace(namespace: &str) -> bool {
    crate::node::namespace_tag(namespace) == "ns:_ctx"
}

use crate::anchor_view::NodeAnchorView;
use crate::ctx_ops::anchor_namespace;
use crate::wire::Outbound;
use darm_context::{CTX_CHANNEL, CtxOut, CtxWire, PeerInfo};

fn peer_info(node: &DarmNode, peer: &str) -> PeerInfo {
    let proven = node.sessions.session_peer(peer);
    PeerInfo {
        peer: peer.to_string(),
        node: proven,
        rtt_ms: proven.as_ref().and_then(|n| node.rtt_to(n)),
        trust: proven.as_ref().map_or(0.0, |n| f64::from(node.trust(n))),
        session: proven.is_some(),
    }
}

/// Handle one `darm.ctx.v1` message. Malformed or oversized bodies are
/// dropped (decode bounds the size before parsing). Sync (and therefore the
/// store) is touched only when replication is enabled.
///
/// Threat model: `body` is hostile and `source_peer` is the host-reported mesh
/// peer id (the sender is only *proven* when a Noise session exists, see
/// [`peer_info`]; `darm-context` treats unproven peers as untrusted for
/// anchored data). Fails closed: with replication off nothing is parsed, so a
/// peer cannot make a node spend CPU on messages it will never act on; the
/// body is capped at 1 MiB and its JSON depth bounded before parsing; replies
/// are bounded by the per-peer token bucket and credit window in `CtxSync`.
pub fn handle_ctx_message(f: &Fabric, source_peer: &str, body: &[u8], now_ms: u64) -> Vec<CtxOut> {
    // SECURITY: decide whether this node replicates at all BEFORE parsing a
    // message of up to 1 MiB from an arbitrary peer.
    let enabled = f
        .with_ctx(|rt| Ok(rt.cfg.ctx && rt.sync_enabled()))
        .unwrap_or(false);
    if !enabled {
        return Vec::new();
    }
    let Ok(message) = CtxWire::decode(body) else {
        return Vec::new();
    };
    f.with_both(|node, rt| {
        if !rt.cfg.ctx || !rt.sync_enabled() {
            return Ok(Vec::new());
        }
        rt.note_peer(source_peer);
        let peer = peer_info(node, source_peer);
        let view = NodeAnchorView::new(node);
        check_own_head(rt, &view, &message);
        let rt = &mut *rt;
        Ok(rt.sync.handle(&mut rt.store, &view, &peer, message, now_ms))
    })
    .unwrap_or_default()
}

/// When a head that WE signed comes back over the channel (a peer echoing it
/// or replicating it), and it is verified and anchored, compare our audit
/// log with it. A mismatch means the on-disk log was edited or truncated: the
/// fault flag is set and every context tool then fails closed.
fn check_own_head(rt: &mut CtxRuntime, view: &dyn darm_context::AnchorView, message: &CtxWire) {
    let CtxWire::Head { head } = message else {
        return;
    };
    if head.head.owner != rt.local || head.verify().is_err() {
        return;
    }
    if view
        .finalized_anchor(&head.head.ns, &head.head.id())
        .is_none()
    {
        return;
    }
    if rt.store.verify_audit_against_head(&head.head).is_err() {
        rt.audit_fault = true;
    }
}

/// Periodic work: expire blobs, drive replication, anchor due namespaces.
/// Returns channel messages and ledger gossip to send.
///
/// Threat model: no external input except the peer set learned from host
/// events (capped at 256). Anchoring is limited to namespaces the policy lets
/// the operator anchor, at most 1 per namespace per 60 s and 8 per minute
/// (`AnchorLimiter`); failures are skipped, never retried in a loop.
pub fn tick(f: &Fabric, now_ms: u64) -> (Vec<CtxOut>, Vec<Outbound>) {
    f.with_both(|node, rt| {
        if !rt.cfg.ctx {
            return Ok((Vec::new(), Vec::new()));
        }
        let _ = rt.store.sweep(now_ms);
        let mut outs = Vec::new();
        if rt.sync_enabled() {
            let peers: Vec<PeerInfo> = rt.peers.iter().map(|p| peer_info(node, p)).collect();
            let rt2 = &mut *rt;
            outs = rt2.sync.tick(&mut rt2.store, &peers, now_ms);
        }
        let mut gossip = Vec::new();
        let interval = rt.cfg.ctx_anchor_interval_s.saturating_mul(1000);
        let due: Vec<_> = rt
            .store
            .policy()
            .explicit_namespaces()
            .into_iter()
            .filter(|ns| {
                let last = rt.last_anchor_ms.get(ns).copied().unwrap_or(0);
                now_ms.saturating_sub(last) >= interval
                    && rt
                        .store
                        .policy()
                        .check(&Principal::Operator, ns, darm_context::Op::Anchor, 0)
                        .is_ok()
                    && rt
                        .store
                        .list(&Principal::Operator, ns, None, 1)
                        .is_ok_and(|e| !e.is_empty())
            })
            .collect();
        for ns in due {
            if let Ok(anchored) = anchor_namespace(node, rt, &ns, now_ms) {
                gossip.extend(anchored.outbound);
            }
        }
        Ok((outs, gossip))
    })
    .unwrap_or_default()
}

pub fn channel_name() -> &'static str {
    CTX_CHANNEL
}

use darm_context::Principal;
