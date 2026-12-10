//! Tier 2: the sharded weighted pathway graph with epoch snapshots.
//!
//! Writers append mergeable counters (sharded by node hash, per-shard lock,
//! no global lock). Readers use a pinned immutable [`Snapshot`]. The next
//! epoch is computed by a background `advance_epoch`; learning is therefore
//! not retroactive for queries already pinned to an earlier epoch.

use crate::delta::{Cause, EdgeKey, SignedDeltaBatch, Weight};
use crate::error::{CortexError, Result};
use crate::policy::{AbuseLimits, LearnParams, ReputationView};
use darm_context::{PathwaySource, SegmentId};
use darm_core::{Hash32, NodeId};
use std::sync::Arc;

pub const SHARDS: usize = 16;

/// Shard of a node id; stable across platforms.
pub fn shard_of(id: &Hash32) -> usize {
    usize::from(id.as_bytes()[0]) % SHARDS
}

/// A signed local observation to learn from.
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

/// Immutable view of the graph at one epoch.
#[derive(Debug)]
pub struct Snapshot {
    epoch: u64,
    root: Hash32,
}

impl Snapshot {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Merkle root over canonical `(edge, weight)` leaves, ascending.
    pub fn root(&self) -> Hash32 {
        self.root
    }

    pub fn weight(&self, _edge: &EdgeKey) -> Weight {
        Weight(0)
    }
}

impl PathwaySource for Snapshot {
    fn epoch(&self) -> u64 {
        self.epoch
    }
    fn root(&self) -> Hash32 {
        self.root
    }
    fn neighbours(&self, _segment: &SegmentId, _limit: usize) -> Vec<(SegmentId, u32)> {
        Vec::new()
    }
}

#[derive(Debug)]
pub struct Cortex {
    learn: LearnParams,
    abuse: AbuseLimits,
    local: NodeId,
}

impl Cortex {
    pub fn new(local: NodeId, learn: LearnParams, abuse: AbuseLimits) -> Self {
        Self {
            learn,
            abuse,
            local,
        }
    }

    pub fn params(&self) -> (&LearnParams, &AbuseLimits) {
        (&self.learn, &self.abuse)
    }

    pub fn local(&self) -> &NodeId {
        &self.local
    }

    /// Record a local observation (thread-safe; shard lock only).
    pub fn observe(&self, _obs: &Observation, _reputation: &dyn ReputationView) -> Result<()> {
        Err(CortexError::Unimplemented("Cortex::observe"))
    }

    /// Merge a peer's signed counters. Commutative, associative, idempotent.
    pub fn merge(&self, _batch: &SignedDeltaBatch, _reputation: &dyn ReputationView) -> Result<()> {
        Err(CortexError::Unimplemented("Cortex::merge"))
    }

    /// Our own counters for publication, signed by the caller.
    pub fn export_local(&self, _epoch: u64) -> Vec<crate::delta::DeltaBatch> {
        Vec::new()
    }

    /// Compute the next immutable snapshot: reinforce, decay, prune, promote.
    /// Pure function of (merged state, epoch number).
    pub fn advance_epoch(&self, _now_ms: u64) -> Result<(Arc<Snapshot>, ConsolidationReport)> {
        Err(CortexError::Unimplemented("Cortex::advance_epoch"))
    }

    /// Pinned snapshot for readers; cheap `Arc` clone, never blocks writers.
    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        None
    }

    /// Drop a poisoned origin's contributions and recompute from signed logs.
    pub fn quarantine_and_rebuild(&self, _origin: &NodeId) -> Result<ConsolidationReport> {
        Err(CortexError::Unimplemented("Cortex::quarantine_and_rebuild"))
    }
}
