//! Anchoring heads through an ordinary signed memory (`MemoryCommit`), with
//! no ledger or wire format change.

use crate::error::{ContextError, Result};
use crate::head::SignedHead;
use crate::namespace::NamespaceName;
use crate::policy::NamespacePolicy;
use darm_core::{Hash32, NodeId};
use darm_memory::MemoryRecord;

pub const ANCHOR_TAG: &str = "ctx-head";

/// The exact memory of architecture B.5. Author is the head owner.
pub fn anchor_record(
    _head: &SignedHead,
    _parent: Option<Hash32>,
    _now_ms: u64,
) -> Result<MemoryRecord> {
    Err(ContextError::Unimplemented("anchor_record"))
}

/// Strict parse of `darm-ctx-head/1 ns=<ns> epoch=<n> head=<hex>`.
pub fn parse_anchor(_content: &str) -> Option<(NamespaceName, u64, Hash32)> {
    None
}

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

/// Steps 1-3 of B.5; `Equivocation` on conflict.
pub fn verify_head(
    _signed: &SignedHead,
    _policy: &NamespacePolicy,
    _view: &dyn AnchorView,
) -> Result<AnchoredHead> {
    Err(ContextError::Unimplemented("verify_head"))
}
