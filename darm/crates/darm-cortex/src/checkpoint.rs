//! Tier 3: periodic checkpoints that the plugin anchors through the existing
//! signed-memory / `MemoryCommit` path. Roots only, never edges.

use darm_core::Hash32;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub epoch: u64,
    /// Snapshot root of the pathway graph.
    pub graph_root: Hash32,
    /// Merkle root over the heads of all segment chains, ascending.
    pub chains_root: Hash32,
    /// Merkle root over vector collection `tree_root`s, ascending by path.
    pub vectors_root: Hash32,
}

impl Checkpoint {
    /// Domain `cortex-checkpoint`; this is the value placed in
    /// `NamespaceHead::cortex_root`.
    pub fn root(&self) -> Hash32 {
        Hash32::ZERO
    }
}
