//! Tier 2: the sharded weighted pathway graph with epoch snapshots.
//!
//! Writers append mergeable counters (sharded by the lower endpoint's first
//! byte, one lock per shard, no global lock on the write fast path). Readers
//! use a pinned immutable [`Snapshot`]. The next epoch is computed by
//! `advance_epoch`; learning is therefore not retroactive for queries already
//! pinned to an earlier epoch.
//!
//! Lock order (the only order anywhere): origin-budget mutexes ascending, then
//! shard locks ascending, then the leaf locks (`quarantined`, `latest`,
//! `history`) which are never held while taking another lock. `observe` and
//! `merge` take one budget mutex and then one shard at a time; `advance_epoch`,
//! `quarantine_and_rebuild` take all of them.
//!
//! Security contract: [`Cortex`] is `Send + Sync`. Untrusted inputs are
//! [`SignedDeltaBatch`] (`merge`) and [`SignedObservation`] (`observe_signed`);
//! both are authenticated, reputation-gated, quarantine-checked (again under the
//! origin lock, so a concurrent `quarantine_and_rebuild` cannot be bypassed)
//! and bounded in memory (edges, nodes, counters, per-origin keys, batches).
//! `observe` is a TRUSTED local path. `advance_epoch`, `explain`,
//! `quarantine_and_rebuild` and `export_local` are operator/local calls that
//! cost O(all counters); do not expose them to remote callers.
//!
//! Deviation from the sketch in architecture.md: an edge and both endpoint
//! reference counts live in ONE shard (the lower endpoint's), so a write takes
//! one shard lock, and adjacency exists only inside snapshots. The node cap is
//! therefore conservative (a node used in several shards is counted once per
//! shard), never looser than `max_nodes_total`.

use crate::delta::{Cause, DeltaBatch, DeltaEntry, EdgeKey, GraphNode, SignedDeltaBatch};
use crate::delta::{MAX_BATCH_ENTRIES, SignedObservation};
use crate::error::{CortexError, Result};
use crate::policy::{self, AbuseLimits, LearnParams, ReputationView};
use crate::snapshot::{self, Accepted, Contribution, RawCounter, Rules, Snapshot};
use darm_context::SegmentId;
use darm_core::{Hash32, NodeId};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockWriteGuard};

/// Number of shards and of origin-budget mutexes.
pub const SHARDS: usize = 16;
/// Ceiling for the total number of stored counters (about 2 GiB worst case).
pub const MAX_COUNTERS_TOTAL: usize = 32_000_000;
/// Counters one edge may hold (origins x epochs x causes), a DoS ceiling.
pub const MAX_KEYS_PER_EDGE: usize = 65_536;
/// How far ahead of the local epoch a peer batch may be.
pub const MAX_FUTURE_EPOCHS: u64 = 2;
/// Most distinct signed batches remembered per (origin, epoch).
pub const MAX_BATCHES_PER_ORIGIN_EPOCH: usize = 32;
/// Most quarantined origins remembered.
pub const MAX_QUARANTINED: usize = 4096;
/// Default number of retained snapshots.
pub const DEFAULT_RETAIN_EPOCHS: usize = 8;
/// Ceiling for retained snapshots.
pub const MAX_RETAIN_EPOCHS: usize = 64;

/// Shard of a node id (`first byte % 16`); stable across platforms. Total.
pub fn shard_of(id: &Hash32) -> usize {
    usize::from(id.as_bytes()[0]) % SHARDS
}

fn budget_of(node: &NodeId) -> usize {
    usize::from(node.as_bytes()[0]) % SHARDS
}

/// A local observation to learn from. Use [`SignedObservation`] when the
/// event comes from outside the trusted local process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// Canonical pathway that was used.
    pub edge: EdgeKey,
    /// Why it counts.
    pub cause: Cause,
    /// Node credited with the event; the reputation gate applies to it.
    pub author: NodeId,
}

/// What changed between two consecutive snapshots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsolidationReport {
    /// Epoch of the new snapshot.
    pub epoch: u64,
    /// Edges that became live.
    pub created: u64,
    /// Live edges whose weight rose.
    pub reinforced: u64,
    /// Edges that stopped being live.
    pub pruned: u64,
    /// Edges newly promoted.
    pub promoted: u64,
    /// Edges no longer promoted.
    pub demoted: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CKey {
    origin: NodeId,
    epoch: u64,
    cause: Cause,
}

#[derive(Debug, Default)]
pub(crate) struct Shard {
    edges: BTreeMap<EdgeKey, BTreeMap<CKey, u32>>,
    nodes: BTreeMap<GraphNode, u32>,
}

#[derive(Debug, Default)]
pub(crate) struct OriginEpoch {
    keys: u32,
    events: BTreeSet<Hash32>,
    batches: BTreeSet<Hash32>,
    /// Batches whose merge stopped part-way; they are re-applied on retry.
    incomplete: BTreeSet<Hash32>,
}

type Budget = BTreeMap<(NodeId, u64), OriginEpoch>;

enum Combine {
    Add,
    Max,
}

/// Sharded, thread-safe learning state plus the snapshot history.
pub struct Cortex {
    learn: LearnParams,
    abuse: AbuseLimits,
    local: NodeId,
    namespace: Hash32,
    ready: bool,
    decay: Vec<u64>,
    retain: usize,
    epoch: AtomicU64,
    budgets: Vec<Mutex<Budget>>,
    shards: Vec<RwLock<Shard>>,
    edges_total: AtomicUsize,
    nodes_total: AtomicUsize,
    counters_total: AtomicUsize,
    max_counters: usize,
    quarantined: RwLock<BTreeSet<NodeId>>,
    latest: RwLock<Option<Arc<Snapshot>>>,
    history: Mutex<VecDeque<Arc<Snapshot>>>,
}

impl std::fmt::Debug for Cortex {
    // SECURITY: counts only. The derived impl would print every counter of
    // every shard, which is both a log-flooding DoS and a data leak.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cortex")
            .field("local", &self.local)
            .field("epoch", &self.epoch.load(Ordering::Relaxed))
            .field("edges", &self.edges_total.load(Ordering::Relaxed))
            .field("nodes", &self.nodes_total.load(Ordering::Relaxed))
            .field("counters", &self.counters_total.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

fn poisoned() -> CortexError {
    CortexError::Corrupt("lock poisoned".to_string())
}

/// Atomically add `n` to `counter` unless the total would exceed `cap` (or overflow).
///
/// SECURITY: an explicit compare-and-swap loop instead of `fetch_update`, which newer
/// compilers deprecate in favour of `try_update` (a rename that older compilers lack).
/// The result is all-or-nothing: the counter is never left above `cap`.
fn reserve(counter: &AtomicUsize, n: usize, cap: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        let Some(next) = current.checked_add(n).filter(|t| *t <= cap) else {
            return false;
        };
        match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// Atomically subtract `n` from `counter`, saturating at zero.
fn release(counter: &AtomicUsize, n: usize) {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        let next = current.saturating_sub(n);
        match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }
}

struct AllLocks<'a> {
    budgets: Vec<MutexGuard<'a, Budget>>,
    shards: Vec<RwLockWriteGuard<'a, Shard>>,
}

impl Cortex {
    /// Infallible constructor kept from the skeleton. Invalid parameters make
    /// every mutating call fail closed with `Rejected`; prefer [`try_new`].
    ///
    /// [`try_new`]: Cortex::try_new
    pub fn new(local: NodeId, learn: LearnParams, abuse: AbuseLimits) -> Self {
        let decay = policy::validate(&learn, &abuse).and_then(|()| {
            policy::decay_table(learn.decay_per_epoch_1024, abuse.per_edge_epoch_milli)
        });
        let (ready, decay) = match decay {
            Ok(t) => (true, t),
            Err(_) => (false, Vec::new()),
        };
        Self {
            learn,
            abuse,
            local,
            namespace: Hash32::ZERO,
            ready,
            decay,
            retain: DEFAULT_RETAIN_EPOCHS,
            epoch: AtomicU64::new(0),
            budgets: (0..SHARDS).map(|_| Mutex::new(Budget::new())).collect(),
            shards: (0..SHARDS).map(|_| RwLock::new(Shard::default())).collect(),
            edges_total: AtomicUsize::new(0),
            nodes_total: AtomicUsize::new(0),
            counters_total: AtomicUsize::new(0),
            max_counters: abuse
                .max_edges_total
                .saturating_mul(16)
                .clamp(65_536, MAX_COUNTERS_TOTAL),
            quarantined: RwLock::new(BTreeSet::new()),
            latest: RwLock::new(None),
            history: Mutex::new(VecDeque::new()),
        }
    }

    /// Validating constructor (operator configuration is trusted but checked
    /// by [`policy::validate`]; fails closed).
    pub fn try_new(local: NodeId, learn: LearnParams, abuse: AbuseLimits) -> Result<Self> {
        policy::validate(&learn, &abuse)?;
        Ok(Self::new(local, learn, abuse))
    }

    /// Number of past snapshots kept (clamped to `1..=64`). Builder, call
    /// before sharing.
    pub fn with_retention(mut self, epochs: usize) -> Self {
        self.retain = epochs.clamp(1, MAX_RETAIN_EPOCHS);
        self
    }

    /// Bind this cortex to a namespace (default: all zero). Builder; call
    /// before sharing. Signed records for any other namespace are rejected.
    #[must_use]
    pub fn with_namespace(mut self, namespace: Hash32) -> Self {
        self.namespace = namespace;
        self
    }

    /// The namespace this cortex accepts and exports.
    pub fn namespace(&self) -> &Hash32 {
        &self.namespace
    }

    /// The (validated) parameters in force.
    pub fn params(&self) -> (&LearnParams, &AbuseLimits) {
        (&self.learn, &self.abuse)
    }

    /// This node's id (the origin of `export_local` batches).
    pub fn local(&self) -> &NodeId {
        &self.local
    }

    /// The epoch currently open for writes.
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Epochs after which a counter contributes exactly zero and is dropped.
    pub fn horizon(&self) -> u64 {
        u64::try_from(self.decay.len()).unwrap_or(u64::MAX)
    }

    /// Q32 decay factor for a contribution `age` epochs old (0 past horizon).
    pub fn decay_factor_q32(&self, age: u64) -> u64 {
        usize::try_from(age)
            .ok()
            .and_then(|a| self.decay.get(a))
            .copied()
            .unwrap_or(0)
    }

    /// Stored edges (including not-yet-live ones).
    pub fn edge_count(&self) -> usize {
        self.edges_total.load(Ordering::Acquire)
    }

    /// Stored nodes (per-shard sum, conservative).
    pub fn node_count(&self) -> usize {
        self.nodes_total.load(Ordering::Acquire)
    }

    fn check_ready(&self) -> Result<()> {
        if self.ready {
            Ok(())
        } else {
            Err(CortexError::Rejected("invalid parameters"))
        }
    }

    fn check_quarantine(&self, origin: &NodeId) -> Result<()> {
        if self
            .quarantined
            .read()
            .map_err(|_| poisoned())?
            .contains(origin)
        {
            return Err(CortexError::Quarantined(origin.short()));
        }
        Ok(())
    }

    /// Reputation gate shared by every path that adds a counter. Called with
    /// no lock held (the view is caller code).
    fn admit(&self, origin: &NodeId, rep: &dyn ReputationView) -> Result<()> {
        self.check_ready()?;
        self.check_quarantine(origin)?;
        if rep.reputation_milli(origin) < self.abuse.min_reputation_milli {
            return Err(CortexError::Rejected("reputation below floor"));
        }
        Ok(())
    }

    /// Take the origin's budget mutex for a WRITE and re-check quarantine under
    /// it.
    ///
    /// SECURITY: `admit` ran before this lock. `quarantine_and_rebuild` marks
    /// the origin, then takes every budget mutex; a writer that passed `admit`
    /// earlier and was waiting here would otherwise write after the purge.
    /// The quarantine set is a leaf lock, so reading it under the budget mutex
    /// respects the lock order.
    fn lock_budget_for_write(&self, origin: &NodeId) -> Result<MutexGuard<'_, Budget>> {
        let guard = self.lock_budget(origin)?;
        self.check_quarantine(origin)?;
        Ok(guard)
    }

    fn lock_budget(&self, origin: &NodeId) -> Result<MutexGuard<'_, Budget>> {
        self.budgets
            .get(budget_of(origin))
            .ok_or_else(poisoned)?
            .lock()
            .map_err(|_| poisoned())
    }

    fn shard_for(&self, edge: &EdgeKey) -> Result<&RwLock<Shard>> {
        self.shards.get(shard_of(&edge.a.id)).ok_or_else(poisoned)
    }

    /// TRUSTED local path: no signature is checked, so only code that already
    /// authenticated the event may call it. Still gated by quarantine and
    /// reputation, and bounded by the key, edge, node and counter caps.
    /// Record a trusted local observation (thread-safe; one budget mutex and
    /// one shard lock). The caller has already verified the signed event this
    /// came from; for events from outside the process use
    /// [`Cortex::observe_signed`]. Adds `reinforce_milli` to the author's
    /// counter for `(edge, current epoch, cause)`.
    pub fn observe(&self, obs: &Observation, reputation: &dyn ReputationView) -> Result<()> {
        self.admit(&obs.author, reputation)?;
        let mut budget = self.lock_budget_for_write(&obs.author)?;
        let epoch = self.epoch.load(Ordering::Acquire);
        self.write_counter(
            &mut budget,
            &obs.author,
            &obs.edge,
            (epoch, obs.cause),
            (Combine::Add, self.learn.reinforce_milli),
        )
    }

    /// Untrusted-input path for events from outside the process. Like
    /// `observe`, but verifies the author's signature, requires the
    /// signed epoch to be the open epoch and rejects replays of the same
    /// event. The event digest is kept as evidence for [`Cortex::evidence`].
    pub fn observe_signed(
        &self,
        signed: &SignedObservation,
        reputation: &dyn ReputationView,
    ) -> Result<()> {
        let author = signed.observation.author;
        self.admit(&author, reputation)?;
        // SECURITY: cheap namespace check first; the signature covers it, so a
        // record signed for another namespace cannot be replayed here.
        if signed.namespace != self.namespace {
            return Err(CortexError::Rejected("namespace mismatch"));
        }
        signed.verify()?;
        let digest = signed.digest();
        let mut budget = self.lock_budget_for_write(&author)?;
        let epoch = self.epoch.load(Ordering::Acquire);
        if signed.epoch != epoch {
            return Err(CortexError::Rejected("observation epoch is not open"));
        }
        let max_events =
            usize::try_from(self.abuse.per_origin_epoch_milli / self.learn.reinforce_milli.max(1))
                .unwrap_or(usize::MAX);
        let seen = budget.get(&(author, epoch));
        if seen.is_some_and(|b| b.events.contains(&digest)) {
            return Err(CortexError::Rejected("replayed event"));
        }
        if seen.is_some_and(|b| b.events.len() >= max_events) {
            return Err(CortexError::RateLimited);
        }
        self.write_counter(
            &mut budget,
            &author,
            &signed.observation.edge,
            (epoch, signed.observation.cause),
            (Combine::Add, self.learn.reinforce_milli),
        )?;
        budget
            .entry((author, epoch))
            .or_default()
            .events
            .insert(digest);
        Ok(())
    }

    /// Insert or update one counter. Caller holds the origin's budget mutex.
    fn write_counter(
        &self,
        budget: &mut Budget,
        origin: &NodeId,
        edge: &EdgeKey,
        at: (u64, Cause),
        op: (Combine, u32),
    ) -> Result<()> {
        if !edge.is_canonical() {
            return Err(CortexError::Rejected("edge not canonical"));
        }
        let mut shard = self.shard_for(edge)?.write().map_err(|_| poisoned())?;
        let ckey = CKey {
            origin: *origin,
            epoch: at.0,
            cause: at.1,
        };
        let cap = self.abuse.per_origin_edge_epoch_milli;
        let old = shard.edges.get(edge).and_then(|m| m.get(&ckey)).copied();
        let new = match (&op.0, old) {
            (Combine::Add, o) => o.unwrap_or(0).saturating_add(op.1).min(cap),
            (Combine::Max, o) => o.unwrap_or(0).max(op.1.min(cap)),
        };
        if old == Some(new) || (old.is_none() && new == 0) {
            return if matches!(op.0, Combine::Add) && old == Some(cap) {
                Err(CortexError::RateLimited)
            } else {
                Ok(())
            };
        }
        if old.is_none() {
            self.admit_new_key(budget, &mut shard, origin, edge, at.0)?;
        }
        // SECURITY: after admit_new_key the entry for `edge` exists, so this
        // insert always happens and the counter reservation matches it.
        if let Some(m) = shard.edges.get_mut(edge) {
            m.insert(ckey, new);
        }
        Ok(())
    }

    /// Reserve table space for a counter that does not exist yet.
    fn admit_new_key(
        &self,
        budget: &mut Budget,
        shard: &mut Shard,
        origin: &NodeId,
        edge: &EdgeKey,
        epoch: u64,
    ) -> Result<()> {
        let limit = self.abuse.per_origin_edges_per_epoch.saturating_mul(3);
        if budget
            .get(&(*origin, epoch))
            .is_some_and(|b| b.keys >= limit)
        {
            return Err(CortexError::RateLimited);
        }
        if shard
            .edges
            .get(edge)
            .is_some_and(|m| m.len() >= MAX_KEYS_PER_EDGE)
        {
            return Err(CortexError::LimitExceeded("counters per edge"));
        }
        // SECURITY: global counter ceiling; edges x counters-per-edge alone
        // would allow tens of billions of entries.
        if !reserve(&self.counters_total, 1, self.max_counters) {
            return Err(CortexError::LimitExceeded("counters"));
        }
        if !shard.edges.contains_key(edge)
            && let Err(e) = self.insert_edge(shard, edge)
        {
            release(&self.counters_total, 1);
            return Err(e);
        }
        let slot = budget.entry((*origin, epoch)).or_default();
        slot.keys = slot.keys.saturating_add(1);
        Ok(())
    }

    fn insert_edge(&self, shard: &mut Shard, edge: &EdgeKey) -> Result<()> {
        if !reserve(&self.edges_total, 1, self.abuse.max_edges_total) {
            return Err(CortexError::LimitExceeded("edges"));
        }
        let fresh: usize = [edge.a, edge.b]
            .iter()
            .filter(|n| !shard.nodes.contains_key(*n))
            .count();
        if !reserve(&self.nodes_total, fresh, self.abuse.max_nodes_total) {
            release(&self.edges_total, 1);
            return Err(CortexError::LimitExceeded("nodes"));
        }
        for n in [edge.a, edge.b] {
            let c = shard.nodes.entry(n).or_insert(0);
            *c = c.saturating_add(1);
        }
        shard.edges.insert(*edge, BTreeMap::new());
        Ok(())
    }

    fn remove_edge(&self, shard: &mut Shard, edge: &EdgeKey) {
        if shard.edges.remove(edge).is_none() {
            return;
        }
        release(&self.edges_total, 1);
        for n in [edge.a, edge.b] {
            let gone = match shard.nodes.get_mut(&n) {
                Some(c) if *c > 1 => {
                    *c = c.saturating_sub(1);
                    false
                }
                Some(_) => true,
                None => false,
            };
            if gone {
                shard.nodes.remove(&n);
                release(&self.nodes_total, 1);
            }
        }
    }

    /// Merge a peer's signed counters. Commutative, associative, idempotent.
    ///
    /// Who: the transport layer, for any peer batch (UNTRUSTED input). Cost:
    /// one signature verification plus at most 512 counter writes. Rejects
    /// unauthorised, quarantined, unverifiable, too-far-ahead and
    /// older-than-horizon batches. Never panics, never blocks on other origins'
    /// writers longer than one shard write.
    ///
    /// Order of checks: reputation, quarantine, structure, signature, then
    /// the counters. Entries older than the horizon are skipped. A limit
    /// error part-way leaves earlier entries merged, which is safe because
    /// merging is monotone and idempotent; the error tells the caller to stop.
    pub fn merge(&self, batch: &SignedDeltaBatch, reputation: &dyn ReputationView) -> Result<()> {
        let origin = batch.batch.origin;
        self.admit(&origin, reputation)?;
        if batch.batch.namespace != self.namespace {
            return Err(CortexError::Rejected("namespace mismatch"));
        }
        batch.verify()?;
        let digest = batch.digest();
        let mut budget = self.lock_budget_for_write(&origin)?;
        let now = self.epoch.load(Ordering::Acquire);
        if batch.batch.epoch > now.saturating_add(MAX_FUTURE_EPOCHS) {
            return Err(CortexError::Rejected("batch epoch too far ahead"));
        }
        // SECURITY: without this bound a reputable origin could create a
        // budget slot (32 digests) for every epoch number in 0..now, growing
        // memory until the next advance_epoch.
        if now.saturating_sub(batch.batch.epoch) >= self.horizon() {
            // Contributes exactly zero by construction: skipped, not an error.
            return Ok(());
        }
        let slot = budget.entry((origin, batch.batch.epoch)).or_default();
        if slot.batches.contains(&digest) && !slot.incomplete.contains(&digest) {
            return Ok(());
        }
        if !slot.batches.contains(&digest) && slot.batches.len() >= MAX_BATCHES_PER_ORIGIN_EPOCH {
            return Err(CortexError::LimitExceeded("batches per origin epoch"));
        }
        // Recorded up front so the evidence trail covers a partial merge;
        // marked incomplete until every entry is applied, so a retry after a
        // limit error is not silently treated as a duplicate.
        slot.batches.insert(digest);
        slot.incomplete.insert(digest);
        for e in &batch.batch.entries {
            self.merge_entry(&mut budget, &origin, e, now)?;
        }
        if let Some(slot) = budget.get_mut(&(origin, batch.batch.epoch)) {
            slot.incomplete.remove(&digest);
        }
        Ok(())
    }

    fn merge_entry(
        &self,
        budget: &mut Budget,
        origin: &NodeId,
        e: &DeltaEntry,
        now: u64,
    ) -> Result<()> {
        if now.saturating_sub(e.epoch) >= self.horizon() {
            return Ok(());
        }
        self.write_counter(
            budget,
            origin,
            &e.edge,
            (e.epoch, e.cause),
            (Combine::Max, e.total_milli),
        )
    }

    /// Digests of the signed batches and signed events recorded for
    /// `(origin, epoch)`: the evidence behind that origin's counters. Read
    /// only; takes one origin mutex briefly.
    pub fn evidence(&self, origin: &NodeId, epoch: u64) -> Result<Vec<Hash32>> {
        let budget = self.lock_budget(origin)?;
        Ok(budget
            .get(&(*origin, epoch))
            .map(|b| b.events.iter().chain(b.batches.iter()).copied().collect())
            .unwrap_or_default())
    }

    /// Our own counters for publication, signed by the caller. Entries with
    /// epoch `<= epoch`, in canonical order, at most 512 per batch.
    ///
    /// Local call; O(own counters). Returns an empty list when a lock is
    /// poisoned (fail closed: nothing is published). Output is public data.
    pub fn export_local(&self, epoch: u64) -> Vec<DeltaBatch> {
        let mut entries = Vec::new();
        for shard in &self.shards {
            let Ok(s) = shard.read() else {
                return Vec::new();
            };
            for (edge, m) in &s.edges {
                for (k, total) in m.iter().filter(|(k, _)| k.origin == self.local) {
                    if k.epoch <= epoch && *total > 0 {
                        entries.push(DeltaEntry {
                            edge: *edge,
                            epoch: k.epoch,
                            cause: k.cause,
                            total_milli: *total,
                        });
                    }
                }
            }
        }
        entries.sort_by_key(|e| (e.edge, e.epoch, e.cause));
        entries
            .chunks(MAX_BATCH_ENTRIES)
            .map(|c| DeltaBatch {
                namespace: self.namespace,
                origin: self.local,
                epoch,
                entries: c.to_vec(),
            })
            .collect()
    }

    fn lock_all(&self) -> Result<AllLocks<'_>> {
        let mut budgets = Vec::with_capacity(SHARDS);
        for b in &self.budgets {
            budgets.push(b.lock().map_err(|_| poisoned())?);
        }
        let mut shards = Vec::with_capacity(SHARDS);
        for s in &self.shards {
            shards.push(s.write().map_err(|_| poisoned())?);
        }
        Ok(AllLocks { budgets, shards })
    }

    fn collect_raw(
        shards: &[RwLockWriteGuard<'_, Shard>],
        at: u64,
        horizon: u64,
    ) -> Vec<RawCounter> {
        let mut raws = Vec::new();
        for s in shards {
            Self::collect_raw_into(&s.edges, at, horizon, &mut raws);
        }
        raws
    }

    fn collect_raw_into(
        edges: &BTreeMap<EdgeKey, BTreeMap<CKey, u32>>,
        at: u64,
        horizon: u64,
        raws: &mut Vec<RawCounter>,
    ) {
        for (edge, m) in edges {
            for (k, v) in m {
                if k.epoch <= at && at.saturating_sub(k.epoch) < horizon {
                    raws.push(RawCounter {
                        origin: k.origin,
                        epoch: k.epoch,
                        edge: *edge,
                        cause: k.cause,
                        raw: *v,
                    });
                }
            }
        }
    }

    /// Compute the next immutable snapshot: reinforce, decay, prune, promote.
    /// Pure function of (merged state, epoch number). Writers pause while it
    /// runs; readers holding a snapshot never do.
    ///
    /// Who: the owner's epoch timer only (not remote callers): it holds every
    /// lock for O(counters log counters). `now_ms` is stored, never hashed.
    pub fn advance_epoch(&self, now_ms: u64) -> Result<(Arc<Snapshot>, ConsolidationReport)> {
        self.check_ready()?;
        let mut locks = self.lock_all()?;
        self.advance_locked(&mut locks, now_ms)
    }

    fn advance_locked(
        &self,
        locks: &mut AllLocks<'_>,
        now_ms: u64,
    ) -> Result<(Arc<Snapshot>, ConsolidationReport)> {
        let at = self.epoch.load(Ordering::Acquire);
        let next = at
            .checked_add(1)
            .ok_or(CortexError::LimitExceeded("epoch counter"))?;
        let raws = Self::collect_raw(&locks.shards, at, self.horizon());
        let accepted = snapshot::apply_budgets(raws, &self.abuse);
        let rules = Rules {
            learn: &self.learn,
            decay: &self.decay,
        };
        let snap = Arc::new(snapshot::build(&accepted, at, now_ms, &rules));
        let previous = self.latest.read().map_err(|_| poisoned())?.clone();
        let report = diff(previous.as_deref(), &snap);
        self.collect_garbage(locks, at);
        self.epoch.store(next, Ordering::Release);
        self.publish(&snap)?;
        Ok((snap, report))
    }

    fn publish(&self, snap: &Arc<Snapshot>) -> Result<()> {
        *self.latest.write().map_err(|_| poisoned())? = Some(Arc::clone(snap));
        let mut h = self.history.lock().map_err(|_| poisoned())?;
        h.push_back(Arc::clone(snap));
        while h.len() > self.retain {
            h.pop_front();
        }
        Ok(())
    }

    /// Drop counters and budget records the horizon makes irrelevant.
    fn collect_garbage(&self, locks: &mut AllLocks<'_>, at: u64) {
        let horizon = self.horizon();
        for shard in &mut locks.shards {
            let mut empty = Vec::new();
            for (edge, m) in &mut shard.edges {
                let before = m.len();
                m.retain(|k, _| at.saturating_sub(k.epoch) < horizon);
                release(&self.counters_total, before.saturating_sub(m.len()));
                if m.is_empty() {
                    empty.push(*edge);
                }
            }
            for edge in empty {
                self.remove_edge(shard, &edge);
            }
        }
        for b in &mut locks.budgets {
            b.retain(|(_, e), _| at.saturating_sub(*e) < horizon);
        }
    }

    /// Pinned snapshot for readers (any thread, no input); cheap `Arc` clone, never blocks writers.
    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.latest.read().ok().and_then(|g| g.clone())
    }

    /// A retained snapshot by epoch (any thread; the last `retain_epochs` only).
    pub fn snapshot_at(&self, epoch: u64) -> Option<Arc<Snapshot>> {
        let h = self.history.lock().ok()?;
        h.iter().find(|s| s.epoch() == epoch).cloned()
    }

    /// Checkpoint over the latest snapshot's promoted edges plus the supplied
    /// chain and vector roots (see [`crate::named_root`]). The roots are
    /// trusted local values; `None` before the first epoch.
    pub fn checkpoint(
        &self,
        chains_root: Hash32,
        vectors_root: Hash32,
    ) -> Option<crate::Checkpoint> {
        let s = self.snapshot()?;
        Some(crate::Checkpoint {
            epoch: s.epoch(),
            graph_root: s.promoted_root(),
            chains_root,
            vectors_root,
        })
    }

    /// Audit: every counter behind `edge` as of the latest snapshot, with
    /// what each contributed after the budgets.
    ///
    /// Operator call, O(all counters). It takes shard READ locks only (so
    /// writers on a shard wait only while that shard is copied) and computes
    /// after releasing them.
    pub fn explain(&self, edge: &EdgeKey) -> Result<Vec<Contribution>> {
        let raws = {
            let mut guards = Vec::with_capacity(SHARDS);
            for s in &self.shards {
                guards.push(s.read().map_err(|_| poisoned())?);
            }
            // SECURITY: the epoch is read AFTER the shard locks are held.
            // `advance_epoch` publishes under all write locks, so it cannot
            // run between this read and the copy (it used to be read before
            // locking, so a concurrent advance could mismatch them).
            let epoch = self.snapshot().map_or(0, |s| s.epoch());
            let horizon = self.horizon();
            let mut raws = Vec::new();
            for g in &guards {
                Self::collect_raw_into(&g.edges, epoch, horizon, &mut raws);
            }
            raws
        };
        let accepted: Vec<Accepted> = snapshot::apply_budgets(raws, &self.abuse);
        Ok(snapshot::contributions(&accepted, edge))
    }

    /// Operator call (holds every lock, O(all counters)); never expose it to a
    /// remote caller. Drop a poisoned origin's contributions, bar it from further input and
    /// recompute from the remaining counters as the next epoch. The history
    /// already anchored is not rewritten: the new snapshot has a new epoch.
    pub fn quarantine_and_rebuild(&self, origin: &NodeId) -> Result<ConsolidationReport> {
        self.check_ready()?;
        {
            let mut q = self.quarantined.write().map_err(|_| poisoned())?;
            if !q.contains(origin) && q.len() >= MAX_QUARANTINED {
                return Err(CortexError::LimitExceeded("quarantine list"));
            }
            q.insert(*origin);
        }
        let mut locks = self.lock_all()?;
        for shard in &mut locks.shards {
            let mut empty = Vec::new();
            for (edge, m) in &mut shard.edges {
                let before = m.len();
                m.retain(|k, _| &k.origin != origin);
                release(&self.counters_total, before.saturating_sub(m.len()));
                if m.is_empty() {
                    empty.push(*edge);
                }
            }
            for edge in empty {
                self.remove_edge(shard, &edge);
            }
        }
        for b in &mut locks.budgets {
            b.retain(|(o, _), _| o != origin);
        }
        self.advance_locked(&mut locks, 0).map(|(_, r)| r)
    }

    /// Neighbouring segments in the latest snapshot (convenience; any thread).
    pub fn neighbours_latest(&self, segment: &SegmentId, limit: usize) -> Vec<(SegmentId, u32)> {
        use darm_context::PathwaySource;
        self.snapshot()
            .map(|s| s.neighbours(segment, limit))
            .unwrap_or_default()
    }
}

fn diff(prev: Option<&Snapshot>, next: &Snapshot) -> ConsolidationReport {
    let mut r = ConsolidationReport {
        epoch: next.epoch(),
        ..ConsolidationReport::default()
    };
    let empty = BTreeMap::new();
    let before = prev.map_or(&empty, Snapshot::edge_map);
    let after = next.edge_map();
    for (k, i) in after {
        match before.get(k) {
            None => r.created = r.created.saturating_add(1),
            Some(o) if i.weight() > o.weight() => r.reinforced = r.reinforced.saturating_add(1),
            Some(_) => {}
        }
        match (before.get(k).is_some_and(|o| o.promoted()), i.promoted()) {
            (false, true) => r.promoted = r.promoted.saturating_add(1),
            (true, false) => r.demoted = r.demoted.saturating_add(1),
            _ => {}
        }
    }
    r.pruned = u64::try_from(before.keys().filter(|k| !after.contains_key(*k)).count())
        .unwrap_or(u64::MAX);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delta::NodeKind;
    use darm_core::NodeIdentity;

    struct Rep(u16);
    impl ReputationView for Rep {
        fn reputation_milli(&self, _: &NodeId) -> u16 {
            self.0
        }
    }

    fn node(n: u8) -> GraphNode {
        GraphNode {
            kind: NodeKind::Segment,
            id: Hash32::digest("t", &[n]),
        }
    }

    fn edge(a: u8, b: u8) -> EdgeKey {
        EdgeKey::new(node(a), node(b)).unwrap()
    }

    fn ident(n: u8) -> NodeIdentity {
        NodeIdentity::from_secret_bytes(&[n; 32])
    }

    fn cortex(abuse: AbuseLimits) -> Cortex {
        Cortex::try_new(ident(1).node_id(), LearnParams::default(), abuse).unwrap()
    }

    fn batch_for(id: &NodeIdentity, epoch: u64, edges: u8) -> SignedDeltaBatch {
        let entries = (1..=edges)
            .map(|i| DeltaEntry {
                edge: edge(100, i),
                epoch,
                cause: Cause::CoCited,
                total_milli: 100,
            })
            .collect();
        SignedDeltaBatch::sign(
            id,
            DeltaBatch {
                namespace: Hash32::ZERO,
                origin: id.node_id(),
                epoch,
                entries,
            },
        )
        .unwrap()
    }

    #[test]
    fn writer_waiting_on_the_origin_lock_cannot_outlive_quarantine() {
        let c = Arc::new(cortex(AbuseLimits::default()));
        let abuser = ident(9).node_id();
        let guard = c.lock_budget(&abuser).unwrap();
        let writer = {
            let c = Arc::clone(&c);
            std::thread::spawn(move || {
                c.observe(
                    &Observation {
                        edge: edge(1, 2),
                        cause: Cause::CoCited,
                        author: abuser,
                    },
                    &Rep(1000),
                )
            })
        };
        // The writer passes `admit` (not yet quarantined) and blocks on the
        // mutex held here; quarantine now lands before it gets the lock.
        std::thread::sleep(std::time::Duration::from_millis(150));
        c.quarantined.write().unwrap().insert(abuser);
        drop(guard);
        assert!(matches!(
            writer.join().unwrap(),
            Err(CortexError::Quarantined(_))
        ));
        assert_eq!(c.edge_count(), 0);
    }

    #[test]
    fn poisoned_locks_fail_closed_without_panicking() {
        let c = Arc::new(cortex(AbuseLimits::default()));
        let a = ident(2).node_id();
        let poison = |c: Arc<Cortex>| {
            let _ = std::thread::spawn(move || {
                let _g = c.budgets[budget_of(&ident(2).node_id())].lock().unwrap();
                let _s = c.shards[0].write().unwrap();
                let _q = c.quarantined.write().unwrap();
                let _l = c.latest.write().unwrap();
                let _h = c.history.lock().unwrap();
                panic!("poison");
            })
            .join();
        };
        poison(Arc::clone(&c));
        let obs = Observation {
            edge: edge(1, 2),
            cause: Cause::CoCited,
            author: a,
        };
        assert!(matches!(
            c.observe(&obs, &Rep(1000)),
            Err(CortexError::Corrupt(_))
        ));
        assert!(matches!(c.advance_epoch(1), Err(CortexError::Corrupt(_))));
        assert!(matches!(
            c.explain(&edge(1, 2)),
            Err(CortexError::Corrupt(_))
        ));
        assert!(c.snapshot().is_none());
        assert!(c.snapshot_at(0).is_none());
        assert!(c.export_local(0).is_empty());
        assert!(format!("{c:?}").contains("Cortex"));
    }

    #[test]
    fn merge_skips_batches_older_than_the_horizon_and_creates_no_slot() {
        let c = cortex(AbuseLimits::default());
        for t in 0..(c.horizon() + 3) {
            c.advance_epoch(t).unwrap();
        }
        let id = ident(3);
        let old = batch_for(&id, 0, 1);
        assert_eq!(c.merge(&old, &Rep(1000)), Ok(()));
        assert!(c.budgets.iter().all(|b| b.lock().unwrap().is_empty()));
        assert!(c.evidence(&id.node_id(), 0).unwrap().is_empty());
        assert_eq!(c.edge_count(), 0);
        let fresh = batch_for(&id, c.current_epoch(), 1);
        assert!(c.merge(&fresh, &Rep(1000)).is_ok());
    }

    #[test]
    fn failed_partial_merge_is_not_remembered_as_done() {
        let abuse = AbuseLimits {
            max_edges_total: 2,
            ..AbuseLimits::default()
        };
        let c = cortex(abuse);
        let id = ident(4);
        let b = batch_for(&id, 0, 5);
        assert_eq!(
            c.merge(&b, &Rep(1000)),
            Err(CortexError::LimitExceeded("edges"))
        );
        // Before the fix the digest was stored first and this returned Ok(()).
        assert_eq!(
            c.merge(&b, &Rep(1000)),
            Err(CortexError::LimitExceeded("edges"))
        );
        // The partial merge is still attributable.
        assert_eq!(c.evidence(&id.node_id(), 0).unwrap().len(), 1);
        assert_eq!(c.edge_count(), 2);
    }

    #[test]
    fn global_counter_cap_is_enforced_and_released() {
        let abuse = AbuseLimits {
            max_edges_total: 1,
            ..AbuseLimits::default()
        };
        let mut c = cortex(abuse);
        c.max_counters = 3;
        let a = ident(5).node_id();
        let one = |c: &Cortex, cause| {
            c.observe(
                &Observation {
                    edge: edge(1, 2),
                    cause,
                    author: a,
                },
                &Rep(1000),
            )
        };
        assert!(one(&c, Cause::CoRetrieved).is_ok());
        assert!(one(&c, Cause::CoCited).is_ok());
        assert!(one(&c, Cause::PositiveOutcome).is_ok());
        c.advance_epoch(0).unwrap();
        let b = ident(6).node_id();
        let r = c.observe(
            &Observation {
                edge: edge(1, 2),
                cause: Cause::CoCited,
                author: b,
            },
            &Rep(1000),
        );
        assert_eq!(r, Err(CortexError::LimitExceeded("counters")));
        assert_eq!(c.counters_total.load(Ordering::Acquire), 3);
        c.quarantine_and_rebuild(&a).unwrap();
        assert_eq!(c.counters_total.load(Ordering::Acquire), 0);
        assert_eq!(c.edge_count(), 0);
    }

    #[test]
    fn debug_output_is_a_bounded_summary() {
        let c = cortex(AbuseLimits::default());
        let a = ident(7).node_id();
        for i in 1..50u8 {
            c.observe(
                &Observation {
                    edge: edge(0, i),
                    cause: Cause::CoCited,
                    author: a,
                },
                &Rep(1000),
            )
            .unwrap();
        }
        let (snap, _) = c.advance_epoch(0).unwrap();
        assert!(format!("{c:?}").len() < 400);
        assert!(format!("{snap:?}").len() < 400);
    }
}
