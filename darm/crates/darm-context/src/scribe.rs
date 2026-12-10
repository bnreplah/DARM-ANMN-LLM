//! Scribe ingest: content leaving the sliding window becomes a territory blob
//! plus a catalog row, so context is effectively unbounded.

use crate::catalog::{Affect, SegmentId};
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::policy::Principal;
use crate::reference::ContextRef;
use crate::store::ContextStore;
use darm_core::NodeId;

/// What the scribe (an agent, or a deterministic pipeline) supplies.
/// `summary`, `concepts` and `affect` may be empty: the system works without a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentDraft {
    pub text: String,
    pub start_ms: u64,
    pub participants: Vec<String>,
    pub summary: String,
    pub concepts: Vec<String>,
    pub affect: Option<Affect>,
}

impl ContextStore {
    /// Stores `draft.text` as an immutable blob, appends the catalog row, and
    /// weaves deterministic relations (temporal adjacency, co-occurrence).
    pub fn scribe_ingest(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _draft: SegmentDraft,
        _author: NodeId,
        _now_ms: u64,
    ) -> Result<(SegmentId, ContextRef)> {
        Err(ContextError::Unimplemented("scribe_ingest"))
    }
}
