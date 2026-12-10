//! Sans-IO replication engine: no sockets, no timers. The caller supplies
//! time and the peer list and sends the returned messages.

use crate::anchor::{AnchorView, detect_equivocation, verify_head};
use crate::blob::{ChunkProof, chunk_count_for};
use crate::error::{ContextError, DenyCode, Result};
use crate::head::{SignedHead, verify_blob_proof};
use crate::namespace::NamespaceName;
use crate::policy::{Op, Principal};
use crate::reference::ContextId;
use crate::store::{ContextStore, IngestChunk, Origin};
use crate::util::{b64_decode, b64_encode};
use crate::wire::{BlobProofWire, ChunkMsg, CtxWire, MAX_HAVE_IDS, MAX_WANT_CHUNKS, ProofWire};
use darm_core::NodeId;
use std::collections::{BTreeMap, BTreeSet};

/// Most distinct peers whose rate state is kept.
pub const MAX_PEERS: usize = 256;
/// Most outgoing messages one `tick` returns.
pub const MAX_TICK_OUT: usize = 256;
const MAX_PEER_KEY: usize = 128;
const MAX_HEADS: usize = 64;
const MAX_CHUNK_B64: usize = 22 * 1024;
const RETRY_AFTER_MS: u64 = 3000;
const MAX_ATTEMPTS: u8 = 3;

/// `Deny.code` values on the wire.
pub fn deny_wire_code(c: DenyCode) -> u8 {
    match c {
        DenyCode::Namespace => 1,
        DenyCode::Principal => 2,
        DenyCode::Operation => 3,
        DenyCode::Size => 4,
        DenyCode::Quota => 5,
        DenyCode::Remote => 6,
    }
}
const CODE_NOT_FOUND: u8 = 9;
const CODE_UNANCHORED: u8 = 10;

/// Rate and window limits. Zero values make the engine refuse work rather than allow unbounded work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncConfig {
    pub replicas: u8,
    pub max_inflight_per_peer: usize,
    pub bucket_burst: u32,
    pub bucket_per_sec: u32,
    pub max_pending_fetch: usize,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            replicas: 2,
            max_inflight_per_peer: 8,
            bucket_burst: 200,
            bucket_per_sec: 50,
            max_pending_fetch: 256,
        }
    }
}

/// Transport facts about a peer. `node` must be set only when proven (session or binding); everything else is advisory.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    /// Mesh peer id (transport identity).
    pub peer: String,
    /// DARM node id, only when proven by a session or binding.
    pub node: Option<NodeId>,
    pub rtt_ms: Option<f64>,
    pub trust: f64,
    pub session: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxOut {
    /// Empty string = direct peers.
    pub target: String,
    pub message: CtxWire,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchState {
    Pending { attempts: u8 },
    Done,
    Failed(String),
    Unknown,
}

#[derive(Debug)]
struct PeerState {
    milli_tokens: u64,
    last_ms: u64,
    inflight: usize,
    ok: u32,
    failed: u32,
}

#[derive(Debug)]
struct Fetch {
    ns: NamespaceName,
    peer: String,
    attempts: u8,
    last_ms: u64,
    state: FetchState,
    requested: BTreeSet<u32>,
}

/// Sans-IO replication state. Bounded: <= 256 tracked peers, <= 64 heads, <= `max_pending_fetch` pending fetches. SECURITY: `PeerInfo.node` must be proven by the transport; an unproven peer is served only `MeshMembers` namespaces and is never credited as an author.
#[derive(Debug)]
pub struct CtxSync {
    cfg: SyncConfig,
    local: NodeId,
    peers: BTreeMap<String, PeerState>,
    fetches: BTreeMap<ContextId, Fetch>,
    heads: BTreeMap<(NamespaceName, NodeId), SignedHead>,
    own_heads: BTreeMap<NamespaceName, SignedHead>,
    distrust: BTreeSet<(NamespaceName, NodeId)>,
}

/// Namespace entries covered by one extra token when a `Want` needs a proof.
const WANT_PROOF_ENTRIES_PER_TOKEN: usize = 2048;

/// First-occurrence order, duplicates removed, at most `MAX_CHUNKS`; must
/// agree with `ContextStore::read_chunks`.
fn dedup_indexes(chunks: &[u32]) -> Vec<u32> {
    let mut v: Vec<u32> = Vec::new();
    for i in chunks.iter().take(crate::blob::MAX_CHUNKS) {
        if !v.contains(i) {
            v.push(*i);
        }
    }
    v
}

fn out(target: &str, message: CtxWire) -> CtxOut {
    CtxOut {
        target: target.to_string(),
        message,
    }
}

fn deny(target: &str, code: u8) -> Vec<CtxOut> {
    vec![out(target, CtxWire::Deny { code })]
}

impl CtxSync {
    /// New engine for `local`.
    pub fn new(cfg: SyncConfig, local: NodeId) -> Self {
        Self {
            cfg,
            local,
            peers: BTreeMap::new(),
            fetches: BTreeMap::new(),
            heads: BTreeMap::new(),
            own_heads: BTreeMap::new(),
            distrust: BTreeSet::new(),
        }
    }

    /// Active configuration.
    pub fn config(&self) -> &SyncConfig {
        &self.cfg
    }

    /// Local node id.
    pub fn local(&self) -> &NodeId {
        &self.local
    }

    /// Provide the owner's latest signed head for a namespace; it is attached
    /// to served chunks and gossiped by `tick`. The head must be signed.
    pub fn set_own_head(&mut self, head: SignedHead) -> Result<()> {
        head.verify()?;
        if self.own_heads.len() >= MAX_HEADS && !self.own_heads.contains_key(&head.head.ns) {
            return Err(ContextError::LimitExceeded("heads"));
        }
        self.own_heads.insert(head.head.ns.clone(), head);
        Ok(())
    }

    /// True when `owner` was caught equivocating in `ns` and is no longer trusted.
    pub fn is_distrusted(&self, ns: &NamespaceName, owner: &NodeId) -> bool {
        self.distrust.contains(&(ns.clone(), *owner))
    }

    /// Peers with rate-limit state (<= [`MAX_PEERS`]).
    pub fn tracked_peers(&self) -> usize {
        self.peers.len()
    }

    /// Fetches currently waiting for chunks (<= `max_pending_fetch`).
    pub fn pending_fetches(&self) -> usize {
        self.pending_count()
    }

    /// (successes, failures) reported through [`CtxSync::note_outcome`].
    pub fn peer_outcomes(&self, peer: &str) -> (u32, u32) {
        self.peers.get(peer).map_or((0, 0), |p| (p.ok, p.failed))
    }

    /// Token bucket: refill from elapsed time, spend one token.
    fn admit(&mut self, peer: &str, now_ms: u64) -> bool {
        if peer.len() > MAX_PEER_KEY {
            return false;
        }
        if !self.peers.contains_key(peer) {
            if self.peers.len() >= MAX_PEERS {
                return false;
            }
            self.peers.insert(
                peer.to_string(),
                PeerState {
                    milli_tokens: u64::from(self.cfg.bucket_burst) * 1000,
                    last_ms: now_ms,
                    inflight: 0,
                    ok: 0,
                    failed: 0,
                },
            );
        }
        let (burst, rate) = (
            u64::from(self.cfg.bucket_burst) * 1000,
            u64::from(self.cfg.bucket_per_sec),
        );
        let Some(p) = self.peers.get_mut(peer) else {
            return false;
        };
        let add = now_ms.saturating_sub(p.last_ms).saturating_mul(rate);
        p.last_ms = p.last_ms.max(now_ms);
        p.milli_tokens = p.milli_tokens.saturating_add(add).min(burst);
        if p.milli_tokens < 1000 {
            return false;
        }
        p.milli_tokens = p.milli_tokens.saturating_sub(1000);
        true
    }

    /// Charge `tokens` extra whole tokens for an expensive request (after the
    /// base token was taken by `admit`). False when the peer cannot afford it.
    fn charge(&mut self, peer: &str, tokens: u64) -> bool {
        let cost = tokens.saturating_mul(1000);
        match self.peers.get_mut(peer) {
            Some(p) if p.milli_tokens >= cost => {
                p.milli_tokens = p.milli_tokens.saturating_sub(cost);
                true
            }
            _ => false,
        }
    }

    fn credit(&self, peer: &str) -> usize {
        let used = self.peers.get(peer).map_or(0, |p| p.inflight);
        self.cfg.max_inflight_per_peer.saturating_sub(used)
    }

    fn bump_inflight(&mut self, peer: &str, delta: isize) {
        if let Some(p) = self.peers.get_mut(peer) {
            p.inflight = p.inflight.saturating_add_signed(delta);
        }
    }

    /// Handle one inbound message from `peer`. Never panics, never blocks;
    /// replies are bounded (<= `MAX_WANT_CHUNKS` chunks or one list).
    ///
    /// Threat model: `msg` and `peer.peer` are hostile. Every peer is token
    /// bucketed (over-budget gets `Busy`), per-peer state is capped at 256
    /// peers, `Want` is served only for `Mesh` namespaces the policy lets the
    /// peer read, and chunks are accepted only for fetches this node started,
    /// only after `verify_chunk` (inside the store) and, when the namespace
    /// has `require_anchor`, only after `verify_head` and `verify_blob_proof`.
    pub fn handle(
        &mut self,
        store: &mut ContextStore,
        view: &dyn AnchorView,
        peer: &PeerInfo,
        msg: CtxWire,
        now_ms: u64,
    ) -> Vec<CtxOut> {
        let to = peer.peer.as_str();
        if !self.admit(to, now_ms) {
            return vec![out(
                to,
                CtxWire::Busy {
                    retry_after_ms: 1000,
                },
            )];
        }
        match msg {
            CtxWire::Head { head } => {
                self.on_head(store, *head);
                Vec::new()
            }
            CtxWire::Digest { ns, buckets } => self.on_digest(store, peer, &ns, &buckets),
            CtxWire::Have { ns, ids } => self.on_have(store, peer, &ns, &ids, now_ms),
            CtxWire::Want { ns, id, chunks } => self.on_want(store, peer, &ns, &id, &chunks),
            CtxWire::Chunk(c) => self.on_chunk(store, view, peer, *c, now_ms),
            CtxWire::Busy { .. } | CtxWire::Deny { .. } => {
                self.note_outcome(to, false, 0.0);
                Vec::new()
            }
        }
    }

    fn serve_allowed(
        store: &ContextStore,
        peer: &PeerInfo,
        ns: &NamespaceName,
    ) -> std::result::Result<(), u8> {
        let policy = store.policy();
        match peer.node {
            Some(node) => policy
                .check(&Principal::Peer(node), ns, Op::Serve, 0)
                .map_err(|e| match e {
                    ContextError::Denied(c) => deny_wire_code(c),
                    _ => deny_wire_code(DenyCode::Principal),
                }),
            None => {
                let p = policy.policy(ns);
                if !p.is_mesh() {
                    Err(deny_wire_code(DenyCode::Remote))
                } else if p.readers != crate::policy::Readers::MeshMembers {
                    Err(deny_wire_code(DenyCode::Principal))
                } else {
                    Ok(())
                }
            }
        }
    }

    // SECURITY: a gossiped head is only remembered after its signature, the
    // namespace policy (mesh + listed owner) and the equivocation check pass;
    // remembering a head is NOT trusting it: chunks still need `verify_head`
    // against the ledger view and a blob proof.
    fn on_head(&mut self, store: &ContextStore, head: SignedHead) {
        if head.verify().is_err() {
            return;
        }
        let key = (head.head.ns.clone(), head.head.owner);
        let p = store.policy().policy(&head.head.ns);
        if !p.is_mesh() || !p.owners.contains(&head.head.owner) || self.distrust.contains(&key) {
            return;
        }
        if let Some(known) = self.heads.get(&key) {
            if detect_equivocation(known, &head).is_some() {
                self.distrust.insert(key.clone());
                self.heads.remove(&key);
                return;
            }
            if head.head.epoch <= known.head.epoch {
                return;
            }
        } else if self.heads.len() >= MAX_HEADS {
            return;
        }
        self.heads.insert(key, head);
    }

    fn on_digest(
        &mut self,
        store: &ContextStore,
        peer: &PeerInfo,
        ns: &NamespaceName,
        theirs: &[(u8, darm_core::Hash32)],
    ) -> Vec<CtxOut> {
        if let Err(code) = Self::serve_allowed(store, peer, ns) {
            return deny(&peer.peer, code);
        }
        if theirs.len() > 256 {
            return deny(&peer.peer, deny_wire_code(DenyCode::Size));
        }
        let their: BTreeMap<u8, darm_core::Hash32> = theirs.iter().copied().collect();
        let mut ids = Vec::new();
        for (bucket, digest) in store.bucket_digests(ns) {
            if their.get(&bucket) != Some(&digest) {
                let room = MAX_HAVE_IDS.saturating_sub(ids.len());
                ids.extend(store.ids_in_bucket(ns, bucket, room));
            }
            if ids.len() >= MAX_HAVE_IDS {
                break;
            }
        }
        if ids.is_empty() {
            return Vec::new();
        }
        vec![out(
            &peer.peer,
            CtxWire::Have {
                ns: ns.clone(),
                ids,
            },
        )]
    }

    fn on_have(
        &mut self,
        store: &ContextStore,
        peer: &PeerInfo,
        ns: &NamespaceName,
        ids: &[ContextId],
        now_ms: u64,
    ) -> Vec<CtxOut> {
        if ids.len() > MAX_HAVE_IDS {
            return deny(&peer.peer, deny_wire_code(DenyCode::Size));
        }
        if !store.policy().policy(ns).is_mesh() {
            return deny(&peer.peer, deny_wire_code(DenyCode::Remote));
        }
        let mut msgs = Vec::new();
        for id in ids {
            if self.credit(&peer.peer) == 0 {
                break;
            }
            if store.contains(ns, id) || self.fetches.contains_key(id) {
                continue;
            }
            if let Some(m) = self.start_fetch(ns, *id, &peer.peer, now_ms) {
                msgs.push(m);
            }
        }
        msgs
    }

    fn pending_count(&self) -> usize {
        self.fetches
            .values()
            .filter(|f| matches!(f.state, FetchState::Pending { .. }))
            .count()
    }

    fn start_fetch(
        &mut self,
        ns: &NamespaceName,
        id: ContextId,
        peer: &str,
        now_ms: u64,
    ) -> Option<CtxOut> {
        if self.pending_count() >= self.cfg.max_pending_fetch {
            return None;
        }
        self.trim_finished();
        self.fetches.insert(
            id,
            Fetch {
                ns: ns.clone(),
                peer: peer.to_string(),
                attempts: 1,
                last_ms: now_ms,
                state: FetchState::Pending { attempts: 1 },
                requested: BTreeSet::from([0]),
            },
        );
        self.bump_inflight(peer, 1);
        Some(out(
            peer,
            CtxWire::Want {
                ns: ns.clone(),
                id,
                chunks: vec![0],
            },
        ))
    }

    /// Keep the table bounded: drop the oldest finished fetches.
    fn trim_finished(&mut self) {
        let cap = self.cfg.max_pending_fetch.saturating_mul(4);
        if self.fetches.len() < cap {
            return;
        }
        let mut done: Vec<(u64, ContextId)> = self
            .fetches
            .iter()
            .filter(|(_, f)| !matches!(f.state, FetchState::Pending { .. }))
            .map(|(id, f)| (f.last_ms, *id))
            .collect();
        done.sort();
        for (_, id) in done.into_iter().take(cap / 2) {
            self.fetches.remove(&id);
        }
    }

    fn on_want(
        &mut self,
        store: &ContextStore,
        peer: &PeerInfo,
        ns: &NamespaceName,
        id: &ContextId,
        chunks: &[u32],
    ) -> Vec<CtxOut> {
        if let Err(code) = Self::serve_allowed(store, peer, ns) {
            return deny(&peer.peer, code);
        }
        if chunks.len() > MAX_WANT_CHUNKS {
            return deny(&peer.peer, deny_wire_code(DenyCode::Size));
        }
        let head = self.own_heads.get(ns).cloned();
        // SECURITY: attaching a blob proof costs O(entries in the namespace)
        // hashes. Charge the peer's token bucket in proportion, so a flood of
        // `Want`s cannot turn a big namespace into a CPU amplifier.
        if head.is_some() {
            let extra = u64::try_from(store.entry_count(ns) / WANT_PROOF_ENTRIES_PER_TOKEN)
                .unwrap_or(u64::MAX);
            if !self.charge(&peer.peer, extra) {
                return vec![out(
                    &peer.peer,
                    CtxWire::Busy {
                        retry_after_ms: 1000,
                    },
                )];
            }
        }
        let blob_proof = head
            .as_ref()
            .and_then(|_| store.blob_proof(ns, id).ok())
            .map(BlobProofWire::from);
        // One disk read and one whole-blob hash for the whole request.
        let Ok(parts) = store.read_chunks(ns, id, chunks) else {
            return deny(&peer.peer, CODE_NOT_FOUND);
        };
        let mut msgs = Vec::new();
        for (&index, (entry, data, proof)) in dedup_indexes(chunks).iter().zip(parts) {
            msgs.push(out(
                &peer.peer,
                CtxWire::Chunk(Box::new(ChunkMsg {
                    ns: ns.clone(),
                    entry,
                    index,
                    data_b64: b64_encode(&data),
                    proof: ProofWire {
                        chunk_count: proof.chunk_count,
                        proof: proof.proof,
                    },
                    head: head.clone(),
                    blob_proof: blob_proof.clone(),
                })),
            ));
        }
        msgs
    }

    /// Anchoring decision for one received chunk. `Ok(true)` = covered by a
    /// verified finalized head; `Ok(false)` = accepted unanchored (only when
    /// the namespace does not require an anchor); `Err` = reject.
    fn check_anchor(
        &mut self,
        store: &ContextStore,
        view: &dyn AnchorView,
        c: &ChunkMsg,
    ) -> std::result::Result<bool, u8> {
        let policy = store.policy().policy(&c.ns);
        let head = c.head.clone().or_else(|| {
            self.heads
                .iter()
                .filter(|((ns, _), _)| *ns == c.ns)
                .map(|(_, h)| h.clone())
                .next()
        });
        let verified = match (&head, &c.blob_proof) {
            (Some(h), Some(bp)) => self.verify_cover(h, bp, &policy, view, c),
            _ => Err(CODE_UNANCHORED),
        };
        match verified {
            Ok(()) => Ok(true),
            Err(code) if policy.require_anchor => Err(code),
            Err(_) => Ok(false),
        }
    }

    fn verify_cover(
        &mut self,
        h: &SignedHead,
        bp: &BlobProofWire,
        policy: &crate::policy::NamespacePolicy,
        view: &dyn AnchorView,
        c: &ChunkMsg,
    ) -> std::result::Result<(), u8> {
        if h.head.ns != c.ns || self.distrust.contains(&(c.ns.clone(), h.head.owner)) {
            return Err(CODE_UNANCHORED);
        }
        match verify_head(h, policy, view) {
            Ok(_) => {}
            Err(ContextError::Equivocation(owner)) => {
                self.distrust.insert((c.ns.clone(), owner));
                return Err(CODE_UNANCHORED);
            }
            Err(_) => return Err(CODE_UNANCHORED),
        }
        let proof = crate::head::BlobProof {
            entry: bp.entry.clone(),
            proof: bp.proof.clone(),
        };
        if bp.entry != c.entry || !verify_blob_proof(&h.head, &proof) {
            return Err(CODE_UNANCHORED);
        }
        Ok(())
    }

    fn on_chunk(
        &mut self,
        store: &mut ContextStore,
        view: &dyn AnchorView,
        peer: &PeerInfo,
        c: ChunkMsg,
        now_ms: u64,
    ) -> Vec<CtxOut> {
        let id = c.entry.id;
        let asked = self.fetches.get(&id).is_some_and(|f| {
            matches!(f.state, FetchState::Pending { .. })
                && f.peer == peer.peer
                && f.ns == c.ns
                && f.requested.contains(&c.index)
        });
        if !asked {
            return Vec::new();
        }
        self.release_inflight(&peer.peer, 1);
        if let Some(f) = self.fetches.get_mut(&id) {
            f.requested.remove(&c.index);
            f.last_ms = now_ms;
        }
        let Ok(data) = b64_decode(&c.data_b64, MAX_CHUNK_B64) else {
            return self.fail(store, &id, &peer.peer, "bad chunk encoding");
        };
        let anchored = match self.check_anchor(store, view, &c) {
            Ok(a) => a,
            Err(_) => return self.fail(store, &id, &peer.peer, "unanchored"),
        };
        let proof = ChunkProof {
            chunk_count: c.proof.chunk_count,
            proof: c.proof.proof.clone(),
        };
        // SECURITY: `entry.author` is peer-supplied and unauthenticated unless
        // the entry is covered by a verified head. Never let an unproven peer
        // attribute data to someone else: use the claimed author only when
        // anchored, otherwise the peer's proven node id, otherwise our own
        // id (meaning "received from an unidentified peer").
        let origin = Origin::Peer(match (anchored, peer.node) {
            (true, _) => c.entry.author,
            (false, Some(node)) => node,
            (false, None) => self.local,
        });
        let ing = IngestChunk {
            entry: &c.entry,
            index: c.index,
            data: &data,
            proof: &proof,
            origin,
            anchored,
        };
        match store.ingest_chunk(&c.ns, &ing, now_ms) {
            Ok(true) => {
                self.finish(&id, &peer.peer);
                Vec::new()
            }
            Ok(false) => self.want_more(store, &c.ns, &id, &peer.peer),
            Err(_) => self.fail(store, &id, &peer.peer, "chunk rejected"),
        }
    }

    fn finish(&mut self, id: &ContextId, peer: &str) {
        if let Some(f) = self.fetches.get_mut(id) {
            f.state = FetchState::Done;
        }
        self.note_outcome(peer, true, 0.0);
    }

    fn fail(
        &mut self,
        store: &mut ContextStore,
        id: &ContextId,
        peer: &str,
        why: &str,
    ) -> Vec<CtxOut> {
        let outstanding = self.fetches.get(id).map(|f| f.requested.clone());
        if let Some(o) = outstanding {
            self.bump_inflight_for(&o, peer);
        }
        if let Some(f) = self.fetches.get_mut(id) {
            f.state = FetchState::Failed(why.to_string());
            store.abort_partial(&f.ns, id);
        }
        self.note_outcome(peer, false, 0.0);
        Vec::new()
    }

    fn bump_inflight_for(&mut self, outstanding: &BTreeSet<u32>, peer: &str) {
        self.release_inflight(peer, outstanding.len());
    }

    /// Request further missing chunks within the peer's credit window.
    fn want_more(
        &mut self,
        store: &ContextStore,
        ns: &NamespaceName,
        id: &ContextId,
        peer: &str,
    ) -> Vec<CtxOut> {
        let credit = self.credit(peer);
        let Some(f) = self.fetches.get_mut(id) else {
            return Vec::new();
        };
        let missing = store.missing_chunks(ns, id);
        let next: Vec<u32> = missing
            .into_iter()
            .filter(|i| !f.requested.contains(i))
            .take(credit.min(MAX_WANT_CHUNKS))
            .collect();
        if next.is_empty() {
            return Vec::new();
        }
        f.requested.extend(next.iter().copied());
        self.bump_inflight(peer, isize::try_from(next.len()).unwrap_or(0));
        vec![out(
            peer,
            CtxWire::Want {
                ns: ns.clone(),
                id: *id,
                chunks: next,
            },
        )]
    }

    /// Periodic work: gossip digests and heads for `Mesh` namespaces to at most
    /// 32 peers (full replication among them in v1: the replication factor in
    /// the policy is not used for placement here) and retry stale fetches.
    /// Output is capped at [`MAX_TICK_OUT`] messages.
    pub fn tick(
        &mut self,
        store: &mut ContextStore,
        peers: &[PeerInfo],
        now_ms: u64,
    ) -> Vec<CtxOut> {
        let mut msgs = Vec::new();
        let mut names = store.namespaces();
        names.extend(store.policy().explicit_namespaces());
        names.sort();
        names.dedup();
        let mesh: Vec<NamespaceName> = names
            .into_iter()
            .filter(|ns| store.policy().policy(ns).is_mesh())
            .collect();
        // Digests cost O(entries); compute each namespace's once, not per peer.
        let digests: Vec<Vec<(u8, darm_core::Hash32)>> =
            mesh.iter().map(|ns| store.bucket_digests(ns)).collect();
        for peer in peers.iter().take(32) {
            for (ns, buckets) in mesh.iter().zip(&digests) {
                msgs.push(out(
                    &peer.peer,
                    CtxWire::Digest {
                        ns: ns.clone(),
                        buckets: buckets.clone(),
                    },
                ));
                if let Some(h) = self.own_heads.get(ns) {
                    msgs.push(out(
                        &peer.peer,
                        CtxWire::Head {
                            head: Box::new(h.clone()),
                        },
                    ));
                }
            }
        }
        msgs.extend(self.retry_stale(store, peers, now_ms));
        msgs.truncate(MAX_TICK_OUT);
        msgs
    }

    fn retry_stale(
        &mut self,
        store: &mut ContextStore,
        peers: &[PeerInfo],
        now_ms: u64,
    ) -> Vec<CtxOut> {
        let stale: Vec<ContextId> = self
            .fetches
            .iter()
            .filter(|(_, f)| {
                matches!(f.state, FetchState::Pending { .. })
                    && now_ms.saturating_sub(f.last_ms) >= RETRY_AFTER_MS
            })
            .map(|(id, _)| *id)
            .collect();
        let mut msgs = Vec::new();
        for id in stale {
            let Some(f) = self.fetches.get_mut(&id) else {
                continue;
            };
            // SECURITY/liveness: the chunks still outstanding at the old peer
            // will never be answered; give that peer its credit back, or an
            // honest-but-slow peer would lose its whole window for good.
            let (old_peer, released) = (f.peer.clone(), f.requested.len());
            if f.attempts >= MAX_ATTEMPTS || peers.is_empty() {
                let ns = f.ns.clone();
                f.state = FetchState::Failed("timeout".to_string());
                f.requested.clear();
                store.abort_partial(&ns, &id);
                self.release_inflight(&old_peer, released);
                self.note_outcome(&old_peer, false, 0.0);
                continue;
            }
            f.attempts = f.attempts.saturating_add(1);
            f.last_ms = now_ms;
            f.state = FetchState::Pending {
                attempts: f.attempts,
            };
            let pick = peers
                .get(
                    usize::from(f.attempts)
                        .checked_rem(peers.len())
                        .unwrap_or(0),
                )
                .map(|p| p.peer.clone());
            let Some(target) = pick else { continue };
            let missing = store.missing_chunks(&f.ns, &id);
            let want: Vec<u32> = missing.into_iter().take(MAX_WANT_CHUNKS).collect();
            f.peer.clone_from(&target);
            f.requested = want.iter().copied().collect();
            let ns = f.ns.clone();
            self.release_inflight(&old_peer, released);
            self.bump_inflight(&target, isize::try_from(want.len()).unwrap_or(0));
            msgs.push(out(
                &target,
                CtxWire::Want {
                    ns,
                    id,
                    chunks: want,
                },
            ));
        }
        msgs
    }

    fn release_inflight(&mut self, peer: &str, n: usize) {
        let n = isize::try_from(n).unwrap_or(isize::MAX);
        self.bump_inflight(peer, n.saturating_neg());
    }

    /// Start a bounded fetch for a `Missing` reference from the first peer
    /// (the caller orders `peers` by preference); `tick` retries on others.
    pub fn request(
        &mut self,
        ns: &NamespaceName,
        id: ContextId,
        peers: &[PeerInfo],
        now_ms: u64,
    ) -> Vec<CtxOut> {
        if self
            .fetches
            .get(&id)
            .is_some_and(|f| matches!(f.state, FetchState::Pending { .. }))
        {
            return Vec::new();
        }
        let Some(peer) = peers.first() else {
            return Vec::new();
        };
        self.fetches.remove(&id);
        self.start_fetch(ns, id, &peer.peer, now_ms)
            .into_iter()
            .collect()
    }

    /// State of the fetch for `id` (`Unknown` when none).
    pub fn fetch_state(&self, id: &ContextId) -> FetchState {
        self.fetches
            .get(id)
            .map_or(FetchState::Unknown, |f| match &f.state {
                FetchState::Pending { .. } => FetchState::Pending {
                    attempts: f.attempts,
                },
                other => other.clone(),
            })
    }

    /// The plugin forwards this to the pheromone field; here it only keeps
    /// bounded per-peer counters (see [`CtxSync::peer_outcomes`]).
    pub fn note_outcome(&mut self, peer: &str, ok: bool, _latency_ms: f64) {
        if let Some(p) = self.peers.get_mut(peer) {
            if ok {
                p.ok = p.ok.saturating_add(1);
            } else {
                p.failed = p.failed.saturating_add(1);
            }
        }
    }
}

/// Chunk count helper re-exported for callers sizing windows.
pub fn chunks_for(len: u64) -> u64 {
    chunk_count_for(len)
}
