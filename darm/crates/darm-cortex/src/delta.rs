//! Mergeable reinforcement state. Per `(edge, origin, epoch)` a grow-only
//! counter; merge is `max`, so merges are commutative, associative and
//! idempotent and replicas converge in any order.

use crate::error::{CortexError, Result};
use darm_core::{Hash32, NodeId, NodeIdentity, Signature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Segment,
    Concept,
    VectorRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GraphNode {
    pub kind: NodeKind,
    pub id: Hash32,
}

/// Undirected learned pathway; endpoints stored in ascending order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EdgeKey {
    pub a: GraphNode,
    pub b: GraphNode,
}

impl EdgeKey {
    /// Canonicalises order; rejects self-loops.
    pub fn new(_x: GraphNode, _y: GraphNode) -> Result<Self> {
        Err(CortexError::Unimplemented("EdgeKey::new"))
    }
}

/// Why a pathway was reinforced. Outcomes reuse the existing
/// `darm_memory_outcome` / pheromone signals; nothing new is invented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    CoRetrieved,
    CoCited,
    PositiveOutcome,
}

/// Fixed-point weight in milli units, saturating at [`Weight::CAP`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub struct Weight(pub u32);

impl Weight {
    pub const CAP: u32 = 10_000;

    pub fn saturating(v: u64) -> Self {
        Self(u32::try_from(v.min(u64::from(Self::CAP))).unwrap_or(Self::CAP))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaEntry {
    pub edge: EdgeKey,
    pub epoch: u64,
    pub cause: Cause,
    /// Cumulative total this origin has contributed for (edge, epoch, cause).
    pub total_milli: u32,
}

/// What a node publishes: its own counters only, signed by its identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaBatch {
    pub origin: NodeId,
    pub epoch: u64,
    /// At most 512 entries.
    pub entries: Vec<DeltaEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedDeltaBatch {
    pub batch: DeltaBatch,
    pub signature: Signature,
}

impl DeltaBatch {
    /// Canonical bytes, domain `cortex-delta`.
    pub fn canonical(&self) -> Vec<u8> {
        Vec::new()
    }
}

impl SignedDeltaBatch {
    pub fn sign(_identity: &NodeIdentity, _batch: DeltaBatch) -> Result<Self> {
        Err(CortexError::Unimplemented("SignedDeltaBatch::sign"))
    }

    pub fn verify(&self) -> Result<()> {
        Err(CortexError::Unimplemented("SignedDeltaBatch::verify"))
    }
}
