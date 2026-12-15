//! Queries: scoped, staged, filtered, fused.

use crate::path::CollectionPath;
use crate::record::RecordId;
use crate::space::VectorValue;
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Which collections a query covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Exactly one collection.
    Exact(CollectionPath),
    /// A collection and descendants down to `max_depth` levels below it,
    /// capped by `VectorLimits::max_subtree_collections`.
    Subtree {
        /// Subtree root.
        path: CollectionPath,
        /// Levels below `path` to include.
        max_depth: u8,
    },
}

/// Attribute filter (key and values are validated like record attributes;
/// at most 8 filters per query, 16 values per `In`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AttrFilter {
    /// Attribute equals `value`.
    Eq {
        /// Attribute key.
        key: String,
        /// Required value.
        value: String,
    },
    /// Attribute is one of `values`.
    In {
        /// Attribute key.
        key: String,
        /// Allowed values.
        values: Vec<String>,
    },
    /// Attribute is absent or differs from `value`.
    Not {
        /// Attribute key.
        key: String,
        /// Excluded value.
        value: String,
    },
}

/// One retrieval stage of a query. Untrusted; `search` validates it.
#[derive(Debug, Clone, PartialEq)]
pub struct Stage {
    /// Space to search.
    pub space: String,
    /// Query vector; must match the space's shape and be finite.
    pub vector: VectorValue,
    /// 1..=1000
    pub weight_milli: u16,
    /// Must be one of the space's `levels`.
    pub coarse_dim: Option<u32>,
    /// 1..=`max_oversample`
    pub oversample: u16,
    /// Checked against the space's embedder id when `Some`.
    pub embedder: Option<String>,
}

/// How stage rankings are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fusion {
    /// Weighted reciprocal-rank fusion with constant `k` (integer arithmetic).
    Rrf {
        /// RRF constant.
        k: u16,
    },
    /// Use the single stage's own score; needs exactly one stage.
    SingleStage,
}

/// A bounded search request. Untrusted; see `VectorDb::search`.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Collections to search.
    pub scope: Scope,
    /// 1..=4
    pub stages: Vec<Stage>,
    /// Results wanted, `1..=max_k`.
    pub k: usize,
    /// At most 8
    pub filter: Vec<AttrFilter>,
    /// Fusion rule.
    pub fusion: Fusion,
    /// Drop results below this (finite) score.
    pub min_score: Option<f32>,
}

/// One search result.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// Collection the record lives in.
    pub collection: CollectionPath,
    /// Record key.
    pub key: String,
    /// Content id of the stored record.
    pub id: RecordId,
    /// Display score; derived from `rank_key`, never hash it.
    pub score: f32,
    /// Exact integer ranking key in nano units (`score * 1e9`, rounded). Hits
    /// are ordered by `(rank_key desc, RecordId asc, collection path asc)`.
    /// Use this, or [`Hit::score_milli`], wherever a result is hashed or
    /// audited; never hash the `f32`.
    pub rank_key: i64,
    /// Payload hash, if any.
    pub payload: Option<Hash32>,
    /// Effective attrs (ancestors' defaults overlaid by the record's own).
    pub attrs: BTreeMap<String, String>,
    /// Per-stage display scores (space name, score).
    pub stage_scores: Vec<(String, f32)>,
}

impl Hit {
    /// Score in milli units (`score * 1000`, rounded half up), integer only.
    pub fn score_milli(&self) -> i64 {
        self.rank_key.saturating_add(500_000).div_euclid(1_000_000)
    }
}
