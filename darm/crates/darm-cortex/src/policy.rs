//! Anti-poisoning and learning parameters. Every number is bounded; nothing
//! here can be raised past its hard ceiling by configuration.

use crate::error::{CortexError, Result};
use darm_core::NodeId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnParams {
    /// Co-retrieval count within `window_epochs` before a pathway is created.
    pub create_threshold: u16,
    pub window_epochs: u16,
    /// Milli units added per accepted event.
    pub reinforce_milli: u32,
    /// Per-epoch multiplicative decay in 1/1024 units (e.g. 1000 = x0.977).
    pub decay_per_epoch_1024: u16,
    /// Below this the edge is pruned.
    pub prune_floor_milli: u32,
    /// At or above this for `promote_epochs` epochs an edge is promoted.
    pub promote_milli: u32,
    pub promote_epochs: u16,
}

impl Default for LearnParams {
    fn default() -> Self {
        Self {
            create_threshold: 3,
            window_epochs: 8,
            reinforce_milli: 100,
            decay_per_epoch_1024: 1000,
            prune_floor_milli: 20,
            promote_milli: 2_000,
            promote_epochs: 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbuseLimits {
    /// Per origin, per epoch, total accepted milli units.
    pub per_origin_epoch_milli: u32,
    /// Per origin, per epoch, per edge.
    pub per_origin_edge_epoch_milli: u32,
    /// Per edge, all origins, per epoch.
    pub per_edge_epoch_milli: u32,
    /// Maximum distinct edges one origin may touch per epoch.
    pub per_origin_edges_per_epoch: u32,
    /// Reputation (0..=1000) an origin needs before its events count.
    pub min_reputation_milli: u16,
    pub max_edges_total: usize,
    pub max_nodes_total: usize,
}

impl Default for AbuseLimits {
    fn default() -> Self {
        Self {
            per_origin_epoch_milli: 5_000,
            per_origin_edge_epoch_milli: 500,
            per_edge_epoch_milli: 2_000,
            per_origin_edges_per_epoch: 256,
            min_reputation_milli: 300,
            max_edges_total: 1_000_000,
            max_nodes_total: 500_000,
        }
    }
}

/// Supplies reputation from the existing DARM reputation system.
pub trait ReputationView: Send + Sync {
    fn reputation_milli(&self, node: &NodeId) -> u16;
}

pub fn validate(_learn: &LearnParams, _abuse: &AbuseLimits) -> Result<()> {
    Err(CortexError::Unimplemented("policy::validate"))
}
