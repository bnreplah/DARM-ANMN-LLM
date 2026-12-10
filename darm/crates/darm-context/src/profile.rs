//! The typed, canonical, hashable query. This is the MOSS "QueryProfiler"
//! output. Executed by a pure-Rust deterministic engine (see `engine.rs`);
//! SQL text can be rendered for humans but is never executed.

use crate::catalog::{RelationKind, SegmentId};
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::reference::ContextRef;
use darm_core::Hash32;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Temporal,
    Thematic,
    Affective,
    Personal,
    Documentary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeFilter {
    pub from_ms: u64,
    pub to_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AffectBox {
    pub valence_min: i16,
    pub valence_max: i16,
    pub activation_min: i16,
    pub activation_max: i16,
}

/// Per-query weights (the query is sovereign), each 0..=1000.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Weights {
    pub time_milli: u16,
    pub concept_milli: u16,
    pub affect_milli: u16,
    pub keyword_milli: u16,
    pub graph_milli: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphExpand {
    pub kind: RelationKind,
    /// Also follow learned (weighted) pathways from the pinned epoch snapshot.
    pub learned: bool,
    /// 1..=2
    pub depth: u8,
}

/// OPTIONAL embedding overlay. Absent unless the profile asks for it; when
/// present its weight is part of the audited profile and the result is
/// flagged `vector_assisted`. Deliberate hybrid: MOSS keeps embeddings out of
/// the retrieval path; DARM allows them only as an explicit, logged overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VectorOverlay {
    pub collection: String,
    pub space: String,
    pub text: String,
    pub weight_milli: u16,
    pub coarse_dim: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    ScoreDesc,
    TimeAsc,
    TimeDesc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryProfile {
    pub ns: NamespaceName,
    pub intent: Intent,
    #[serde(default)]
    pub time: Option<TimeFilter>,
    #[serde(default)]
    pub participants: Vec<String>,
    #[serde(default)]
    pub concepts_any: Vec<String>,
    #[serde(default)]
    pub concepts_all: Vec<String>,
    #[serde(default)]
    pub affect: Option<AffectBox>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub expand: Option<GraphExpand>,
    pub weights: Weights,
    #[serde(default)]
    pub overlays: Vec<String>,
    #[serde(default)]
    pub vector: Option<VectorOverlay>,
    pub order: Order,
    /// 1..=50
    pub k: u8,
}

impl QueryProfile {
    /// Strict bounds on every list and string; fail closed.
    pub fn validate(&self) -> Result<()> {
        Err(ContextError::Unimplemented("QueryProfile::validate"))
    }

    /// Canonical bytes, domain `ctx-profile`.
    pub fn canonical(&self) -> Vec<u8> {
        Vec::new()
    }

    pub fn id(&self) -> Hash32 {
        Hash32::ZERO
    }

    /// Human-readable equivalent SQL for audit display ONLY. Values are
    /// rendered as escaped literals; the text is never executed.
    pub fn render_sql(&self) -> String {
        String::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoredSegment {
    pub segment: SegmentId,
    pub source: ContextRef,
    pub score_milli: i64,
    /// (component, contribution) pairs, so the score is explainable.
    pub breakdown: Vec<(String, i64)>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryResult {
    pub profile_id: Hash32,
    /// Catalog root the query ran against: same profile + same root = same hits.
    pub state_root: Hash32,
    pub vector_assisted: bool,
    /// Pathway snapshot epoch used (0 = none); part of reproducibility.
    pub epoch: u64,
    pub hits: Vec<ScoredSegment>,
}

impl QueryResult {
    /// Digest of the hit list (domain `ctx-result`), recorded in the audit log.
    pub fn digest(&self) -> Hash32 {
        Hash32::ZERO
    }
}
