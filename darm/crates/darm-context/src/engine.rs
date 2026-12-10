//! Deterministic executor: no model, no randomness, integer math only.

use crate::error::{ContextError, Result};
use crate::policy::Principal;
use crate::profile::{QueryProfile, QueryResult};
use crate::store::ContextStore;

impl ContextStore {
    /// Execute a validated profile. Every call appends an audit event, also
    /// when it is denied. A vector overlay, when requested, is scored by
    /// `darm-vector`, quantised to milli units, and flagged in the result.
    pub fn execute(
        &mut self,
        _who: &Principal,
        _profile: &QueryProfile,
        _now_ms: u64,
    ) -> Result<QueryResult> {
        Err(ContextError::Unimplemented("ContextStore::execute"))
    }
}
