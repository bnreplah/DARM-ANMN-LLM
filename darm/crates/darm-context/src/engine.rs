//! Deterministic executor: no model, no randomness, integer math only.

use crate::catalog::SegmentId;
use crate::error::{ContextError, Result};
use crate::policy::Principal;
use crate::profile::{QueryProfile, QueryResult};
use crate::store::ContextStore;
use darm_core::Hash32;

/// Read-only view of learned pathways, pinned to ONE immutable epoch.
/// Implemented by `darm-cortex`; the engine never mutates it, which is what
/// keeps a query re-executable while learning continues in the background.
pub trait PathwaySource: Send + Sync {
    fn epoch(&self) -> u64;
    /// Merkle root of the snapshot (recorded in the audit log).
    fn root(&self) -> Hash32;
    /// Up to `limit` neighbours as (segment, integer weight in milli units),
    /// ordered by (weight desc, id asc).
    fn neighbours(&self, segment: &SegmentId, limit: usize) -> Vec<(SegmentId, u32)>;
}

impl ContextStore {
    /// Execute a validated profile. Every call appends an audit event, also
    /// when it is denied. A vector overlay, when requested, is scored by
    /// `darm-vector`, quantised to milli units, and flagged in the result.
    pub fn execute(
        &mut self,
        _who: &Principal,
        _profile: &QueryProfile,
        _pathways: Option<&dyn PathwaySource>,
        _now_ms: u64,
    ) -> Result<QueryResult> {
        Err(ContextError::Unimplemented("ContextStore::execute"))
    }
}
