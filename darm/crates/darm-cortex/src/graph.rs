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

pub const SHARDS: usize = 16;
/// Counters one edge may hold (origins x epochs x causes), a DoS ceiling.
pub const MAX_KEYS_PER_EDGE: usize = 65_536;
/// How far ahead of the local epoch a peer batch may be.
pub const MAX_FUTURE_EPOCHS: u64 = 2;
/// Most distinct signed batches remembered per (origin, epoch).
pub const MAX_BATCHES_PER_ORIGIN_EPOCH: usize = 32;
/// Most quarantined origins remembered.
pub const MAX_QUARANTINED: usize = 4096;
/// Default and ceiling for retained snapshots.
pub const DEFAULT_RETAIN_EPOCHS: usize = 8;
pub const MAX_RETAIN_EPOCHS: usize = 64;

/// Shard of a node id; stable across platforms.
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
    pub edge: EdgeKey,
    pub cause: Cause,
    pub author: NodeId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsolidationReport {
    pub epoch: u64,
    pub created: u64,
    pub reinforced: u64,
    pub pruned: u64,
    pub promoted: u64,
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
}

type Budget = BTreeMap<(NodeId, u64), OriginEpoch>;

enum Combine {
    Add,
    Max,
}

#[derive(Debug)]
pub struct Cortex {
    learn: LearnParams,
    abuse: AbuseLimits,
    local: NodeId,
    ready: bool,
    decay: Vec<u64>,
    retain: usize,
    epoch: AtomicU64,
    budgets: Vec<Mutex<Budget>>,
    shards: Vec<RwLock<Shard>>,
    edges_total: AtomicUsize,
    nodes_total: AtomicUsize,
    quarantined: RwLock<BTreeSet<NodeId>>,
    latest: RwLock<Option<Arc<Snapshot>>>,
    history: Mutex<VecDeque<Arc<Snapshot>>>,
}

fn poisoned() -> CortexError {
    CortexError::Corrupt("lock poisoned".to_string())
}

fn reserve(counter: &AtomicUsize, n: usize, cap: usize) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            v.checked_add(n).filter(|t| *t <= cap)
        })
        .is_ok()
}

fn release(counter: &AtomicUsize, n: usize) {
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
        Some(v.saturating_sub(n))
    });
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
            ready,
            decay,
            retain: DEFAULT_RETAIN_EPOCHS,
            epoch: AtomicU64::new(0),
            budgets: (0..SHARDS).map(|_| Mutex::new(Budget::new())).collect(),
            shards: (0..SHARDS).map(|_| RwLock::new(Shard::default())).collect(),
            edges_total: AtomicUsize::new(0),
            nodes_total: AtomicUsize::new(0),
            quarantined: RwLock::new(BTreeSet::new()),
            latest: RwLock::new(None),
            history: Mutex::new(VecDeque::new()),
        }
    }

    /// Validating constructor.
    pub fn try_new(local: NodeId, learn: LearnParams, abuse: AbuseLimits) -> Result<Self> {
        policy::validate(&learn, &abuse)?;
        Ok(Self::new(local, learn, abuse))
    }

    /// Number of past snapshots kept (clamped to `1..=64`).
    pub fn with_retention(mut self, epochs: usize) -> Self {
        self.retain = epochs.clamp(1, MAX_RETAIN_EPOCHS);
        self
    }

    pub fn params(&self) -> (&LearnParams, &AbuseLimits) {
        (&self.learn, &self.abuse)
    }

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

    pub fn edge_count(&self) -> usize {
        self.edges_total.load(Ordering::Acquire)
    }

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

    /// Reputation gate shared by every path that adds a counter.
    fn admit(&self, origin: &NodeId, rep: &dyn ReputationView) -> Result<()> {
        self.check_ready()?;
        if self
            .quarantined
            .read()
            .map_err(|_| poisoned())?
            .contains(origin)
        {
            return Err(CortexError::Quarantined(origin.short()));
        }
        if rep.reputation_milli(origin) < self.abuse.min_reputation_milli {
            return Err(CortexError::Rejected("reputation below floor"));
        }
        Ok(())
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

    /// Record a trusted local observation (thread-safe; one budget mutex and
    /// one shard lock). The caller has already verified the signed event this
    /// came from; for events from outside the process use
    /// [`Cortex::observe_signed`]. Adds `reinforce_milli` to the author's
    /// counter for `(edge, current epoch, cause)`.
    pub fn observe(&self, obs: &Observation, reputation: &dyn ReputationView) -> Result<()> {
        self.admit(&obs.author, reputation)?;
        let mut budget = self.lock_budget(&obs.author)?;
        let epoch = self.epoch.load(Ordering::Acquire);
        self.write_counter(
            &mut budget,
            &obs.author,
            &obs.edge,
            (epoch, obs.cause),
            (Combine::Add, self.learn.reinforce_milli),
        )
    }

    /// Like `observe`, but verifies the author's signature, requires the
    /// signed epoch to be the open epoch and rejects replays of the same
    /// event. The event digest is kept as evidence for [`Cortex::evidence`].
    pub fn observe_signed(
        &self,
        signed: &SignedObservation,
        reputation: &dyn ReputationView,
    ) -> Result<()> {
        let author = signed.observation.author;
        self.admit(&author, reputation)?;
        signed.verify()?;
        let digest = signed.digest();
        let mut budget = self.lock_budget(&author)?;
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
        match shard.edges.get(edge) {
            Some(m) if m.len() >= MAX_KEYS_PER_EDGE => {
                return Err(CortexError::LimitExceeded("counters per edge"));
            }
            Some(_) => {}
            None => self.insert_edge(shard, edge)?,
        }
        budget.entry((*origin, epoch)).or_default().keys += 1;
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
            *shard.nodes.entry(n).or_insert(0) += 1;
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
                    *c -= 1;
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
    /// Order of checks: reputation, quarantine, structure, signature, then
    /// the counters. Entries older than the horizon are skipped. A limit
    /// error part-way leaves earlier entries merged, which is safe because
    /// merging is monotone and idempotent; the error tells the caller to stop.
    pub fn merge(&self, batch: &SignedDeltaBatch, reputation: &dyn ReputationView) -> Result<()> {
        let origin = batch.batch.origin;
        self.admit(&origin, reputation)?;
        batch.verify()?;
        let digest = batch.digest();
        let mut budget = self.lock_budget(&origin)?;
        let now = self.epoch.load(Ordering::Acquire);
        if batch.batch.epoch > now.saturating_add(MAX_FUTURE_EPOCHS) {
            return Err(CortexError::Rejected("batch epoch too far ahead"));
        }
        let slot = budget.entry((origin, batch.batch.epoch)).or_default();
        if slot.batches.contains(&digest) {
            return Ok(());
        }
        if slot.batches.len() >= MAX_BATCHES_PER_ORIGIN_EPOCH {
            return Err(CortexError::LimitExceeded("batches per origin epoch"));
        }
        slot.batches.insert(digest);
        for e in &batch.batch.entries {
            self.merge_entry(&mut budget, &origin, e, now)?;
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
    /// `(origin, epoch)`: the evidence behind that origin's counters.
    pub fn evidence(&self, origin: &NodeId, epoch: u64) -> Result<Vec<Hash32>> {
        let budget = self.lock_budget(origin)?;
        Ok(budget
            .get(&(*origin, epoch))
            .map(|b| b.events.iter().chain(b.batches.iter()).copied().collect())
            .unwrap_or_default())
    }

    /// Our own counters for publication, signed by the caller. Entries with
    /// epoch `<= epoch`, in canonical order, at most 512 per batch.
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
            for (edge, m) in &s.edges {
                for (k, v) in m {
                    if k.epoch <= at && at - k.epoch < horizon {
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
        raws
    }

    /// Compute the next immutable snapshot: reinforce, decay, prune, promote.
    /// Pure function of (merged state, epoch number). Writers pause while it
    /// runs; readers holding a snapshot never do.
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
                m.retain(|k, _| at - k.epoch.min(at) < horizon);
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

    /// Pinned snapshot for readers; cheap `Arc` clone, never blocks writers.
    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.latest.read().ok().and_then(|g| g.clone())
    }

    /// A retained snapshot by epoch (the last `retain_epochs` only).
    pub fn snapshot_at(&self, epoch: u64) -> Option<Arc<Snapshot>> {
        let h = self.history.lock().ok()?;
        h.iter().find(|s| s.epoch() == epoch).cloned()
    }

    /// Checkpoint over the latest snapshot's promoted edges plus the supplied
    /// chain and vector roots (see [`crate::named_root`]).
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
    pub fn explain(&self, edge: &EdgeKey) -> Result<Vec<Contribution>> {
        let epoch = self.snapshot().map_or(0, |s| s.epoch());
        let locks = self.lock_all()?;
        let raws = Self::collect_raw(&locks.shards, epoch, self.horizon());
        let accepted: Vec<Accepted> = snapshot::apply_budgets(raws, &self.abuse);
        Ok(snapshot::contributions(&accepted, edge))
    }

    /// Drop a poisoned origin's contributions, bar it from further input and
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
                m.retain(|k, _| &k.origin != origin);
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

    /// Neighbouring segments in the latest snapshot (convenience).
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
            None => r.created += 1,
            Some(o) if i.weight() > o.weight() => r.reinforced += 1,
            Some(_) => {}
        }
        match (before.get(k).is_some_and(|o| o.promoted()), i.promoted()) {
            (false, true) => r.promoted += 1,
            (true, false) => r.demoted += 1,
            _ => {}
        }
    }
    r.pruned = before.keys().filter(|k| !after.contains_key(*k)).count() as u64;
    r
}
