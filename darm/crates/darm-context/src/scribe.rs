//! Scribe ingest: content leaving the sliding window becomes a territory blob
//! plus a catalog row, so context is effectively unbounded.

use crate::audit::AuditKind;
use crate::catalog::{Affect, SegmentId, SegmentRow};
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::policy::Principal;
use crate::reference::ContextRef;
use crate::store::{BlobMeta, ContextStore};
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

fn normalized(list: &[String]) -> Vec<String> {
    let mut v = list.to_vec();
    v.sort_unstable();
    v.dedup();
    v
}

/// Deterministic fallback summary: the first line, at most 200 bytes, cut on
/// a character boundary.
fn fallback_summary(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out = String::new();
    for c in line.trim().chars() {
        if out.len().saturating_add(c.len_utf8()) > 200 {
            break;
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out
}

impl ContextStore {
    /// Stores `draft.text` as an immutable blob, appends the catalog row and
    /// returns its id and source reference. Relations (temporal adjacency,
    /// co-occurrence, affect proximity, concept overlap) are woven
    /// deterministically from the row set at query time, each bounded per
    /// segment, so they never depend on ingest order.
    ///
    /// Threat model: the draft is agent-supplied and hostile: lists are
    /// bounded and validated, the text size follows the put limits, policy
    /// `Write` is enforced, and a duplicate draft is idempotent.
    pub fn scribe_ingest(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        draft: SegmentDraft,
        author: NodeId,
        now_ms: u64,
    ) -> Result<(SegmentId, ContextRef)> {
        // SECURITY: authorize first, so an unauthorized caller is denied (and
        // the denial audited) instead of learning which validation rule failed.
        let len = u64::try_from(draft.text.len()).unwrap_or(u64::MAX);
        self.authorize(who, ns, crate::policy::Op::Write, len, now_ms)?;
        if draft.text.trim().is_empty() {
            return Err(ContextError::Invalid("empty segment text"));
        }
        let summary = if draft.summary.trim().is_empty() {
            fallback_summary(&draft.text)
        } else {
            draft.summary.clone()
        };
        let tokens = u32::try_from(draft.text.len().div_ceil(4)).unwrap_or(u32::MAX);
        let row_probe = SegmentRow {
            source: ContextRef {
                id: crate::reference::ContextId(darm_core::Hash32::ZERO),
                range: None,
            },
            start_ms: draft.start_ms,
            tokens,
            summary: summary.clone(),
            participants: normalized(&draft.participants),
            affect: draft.affect,
            concepts: normalized(&draft.concepts),
        };
        row_probe.validate()?;
        if self.segment_count(ns) >= self.limits().max_catalog_entries {
            return Err(ContextError::LimitExceeded("catalog entries"));
        }
        let meta = BlobMeta {
            media: "text/plain".to_string(),
            name: None,
            ttl_ms: None,
        };
        let (source, _entry) = self.put(who, ns, draft.text.as_bytes(), meta, author, now_ms)?;
        let row = SegmentRow {
            source,
            ..row_probe
        };
        let id = row.id();
        if self.segment(ns, &id).is_none() {
            self.log_segment(ns, &row)?;
            self.ns_mut(ns)?.insert_segment(id, row);
        }
        self.audit_event(who, now_ms, AuditKind::Ingest { segment: id.0 })?;
        Ok((id, source))
    }
}
