//! Anchoring heads through an ordinary signed memory (`MemoryCommit`), with
//! no ledger or wire format change.

use crate::error::{ContextError, DenyCode, Result};
use crate::head::SignedHead;
use crate::namespace::NamespaceName;
use crate::policy::NamespacePolicy;
use darm_core::{Hash32, NodeId};
use darm_memory::{MemoryKind, MemoryRecord, Scope};

/// Tag carried by every anchor memory.
pub const ANCHOR_TAG: &str = "ctx-head";
const ANCHOR_PREFIX: &str = "darm-ctx-head/1";

/// The exact memory of architecture B.5. Author is the head owner. The head
/// signature is verified first: an unsigned or forged head is never anchored.
pub fn anchor_record(
    head: &SignedHead,
    parent: Option<Hash32>,
    now_ms: u64,
) -> Result<MemoryRecord> {
    head.verify()?;
    let h = &head.head;
    let record = MemoryRecord {
        author: h.owner,
        created_ms: now_ms,
        kind: MemoryKind::Semantic,
        scope: Scope::Mesh,
        importance_milli: 300,
        valence_milli: 0,
        tags: vec![
            ANCHOR_TAG.to_string(),
            "ns:_ctx".to_string(),
            format!("ctxn:{}", h.ns.as_str()),
            format!("ctxe:{}", h.epoch),
        ],
        content: format!(
            "{ANCHOR_PREFIX} ns={} epoch={} head={}",
            h.ns.as_str(),
            h.epoch,
            h.id().to_hex()
        ),
        parent,
    };
    record
        .validate()
        .map_err(|_| ContextError::Invalid("anchor record"))?;
    Ok(record)
}

/// Strict parse of `darm-ctx-head/1 ns=<ns> epoch=<n> head=<hex>`: exactly
/// four single-space separated fields, canonical decimal epoch, lowercase hex.
pub fn parse_anchor(content: &str) -> Option<(NamespaceName, u64, Hash32)> {
    if content.len() > 256 {
        return None;
    }
    let mut it = content.split(' ');
    if it.next()? != ANCHOR_PREFIX {
        return None;
    }
    let ns = NamespaceName::parse(it.next()?.strip_prefix("ns=")?).ok()?;
    let epoch_s = it.next()?.strip_prefix("epoch=")?;
    let head_s = it.next()?.strip_prefix("head=")?;
    if it.next().is_some() {
        return None;
    }
    let canonical = epoch_s == "0" || (!epoch_s.starts_with('0') && !epoch_s.is_empty());
    if !canonical || !epoch_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let epoch = epoch_s.parse::<u64>().ok()?;
    let hex_ok = head_s.len() == 64
        && head_s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !hex_ok {
        return None;
    }
    Some((ns, epoch, Hash32::from_hex(head_s).ok()?))
}

/// What the ledger view says about an anchor memory. Produced by the `AnchorView` implementor, never by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchoredHead {
    pub owner: NodeId,
    pub epoch: u64,
    pub memory_id: Hash32,
    pub finalized: bool,
}

/// Implemented by the plugin over `DarmNode`; the library never reads the ledger.
pub trait AnchorView {
    fn finalized_anchor(&self, ns: &NamespaceName, head_id: &Hash32) -> Option<AnchoredHead>;
    fn latest_epoch(&self, ns: &NamespaceName, owner: &NodeId) -> Option<u64>;
}

/// If two heads by the same owner for the same namespace and epoch differ,
/// the owner equivocated. Both signatures must verify.
pub fn detect_equivocation(a: &SignedHead, b: &SignedHead) -> Option<NodeId> {
    let same_slot =
        a.head.owner == b.head.owner && a.head.ns == b.head.ns && a.head.epoch == b.head.epoch;
    if same_slot && a.head.id() != b.head.id() && a.verify().is_ok() && b.verify().is_ok() {
        Some(a.head.owner)
    } else {
        None
    }
}

/// Steps 1-3 of B.5: (1) owner signature valid and owner listed in the
/// namespace policy; (2) a finalized anchor memory authored by the owner exists
/// for exactly this head id and epoch; (3) the epoch never goes backwards, and
/// an unanchored head at the latest anchored epoch is `Equivocation`.
///
/// Threat model: `signed` and the view's answers about peers are untrusted
/// until each check passes; the function never trusts the head's own claims
/// about anchoring and fails closed (`Unanchored` is not success).
pub fn verify_head(
    signed: &SignedHead,
    policy: &NamespacePolicy,
    view: &dyn AnchorView,
) -> Result<AnchoredHead> {
    signed.verify()?;
    let h = &signed.head;
    if !policy.owners.contains(&h.owner) {
        return Err(ContextError::Denied(DenyCode::Principal));
    }
    let latest = view.latest_epoch(&h.ns, &h.owner);
    if latest.is_some_and(|l| h.epoch < l) {
        return Err(ContextError::Verification("epoch rollback"));
    }
    let Some(anchor) = view.finalized_anchor(&h.ns, &h.id()) else {
        return if latest == Some(h.epoch) {
            Err(ContextError::Equivocation(h.owner))
        } else {
            Err(ContextError::Unanchored)
        };
    };
    if anchor.owner != h.owner || anchor.epoch != h.epoch {
        return Err(ContextError::Verification("anchor does not match head"));
    }
    if !anchor.finalized {
        return Err(ContextError::Unanchored);
    }
    Ok(anchor)
}
