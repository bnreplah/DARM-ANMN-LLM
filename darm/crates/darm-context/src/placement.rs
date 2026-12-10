//! Integer-only weighted rendezvous hashing (identical on every platform).

use crate::reference::ContextId;
use darm_core::NodeId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementNode {
    pub node: NodeId,
    /// 1..=8
    pub weight_class: u8,
}

/// Top `replicas` (at most 5) holders. `nodes` may be unsorted or contain duplicates.
pub fn holders(_id: &ContextId, _nodes: &[PlacementNode], _replicas: usize) -> Vec<NodeId> {
    Vec::new()
}
