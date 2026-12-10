//! Queries: scoped, staged, filtered, fused.

use crate::path::CollectionPath;
use crate::record::RecordId;
use crate::space::VectorValue;
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Exact(CollectionPath),
    Subtree { path: CollectionPath, max_depth: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AttrFilter {
    Eq { key: String, value: String },
    In { key: String, values: Vec<String> },
    Not { key: String, value: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage {
    pub space: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fusion {
    Rrf { k: u16 },
    SingleStage,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub scope: Scope,
    /// 1..=4
    pub stages: Vec<Stage>,
    pub k: usize,
    /// At most 8
    pub filter: Vec<AttrFilter>,
    pub fusion: Fusion,
    pub min_score: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub collection: CollectionPath,
    pub key: String,
    pub id: RecordId,
    pub score: f32,
    /// Exact integer ranking key in nano units (`score * 1e9`, rounded). Hits
    /// are ordered by `(rank_key desc, RecordId asc, collection path asc)`.
    /// Use this, or [`Hit::score_milli`], wherever a result is hashed or
    /// audited; never hash the `f32`.
    pub rank_key: i64,
    pub payload: Option<Hash32>,
    /// Effective attrs (ancestors' defaults overlaid by the record's own).
    pub attrs: BTreeMap<String, String>,
    pub stage_scores: Vec<(String, f32)>,
}

impl Hit {
    /// Score in milli units (`score * 1000`, rounded half up), integer only.
    pub fn score_milli(&self) -> i64 {
        self.rank_key.saturating_add(500_000).div_euclid(1_000_000)
    }
}
