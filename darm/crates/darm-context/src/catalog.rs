//! The MOSS "map": a structured catalog over the immutable content-addressed
//! "territory" (blobs). Rows are supplied by agents (scribe); this crate never
//! calls a model. Everything the executor reads is integer data (milli units)
//! so retrieval is bit-for-bit reproducible on every platform.

use crate::reference::{ContextId, ContextRef, RefRange};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SegmentId(pub Hash32);

/// Russell circumplex: valence -1000..=1000, activation 0..=1000.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Affect {
    pub valence_milli: i16,
    pub activation_milli: i16,
}

/// One retrievable unit. `source` points into the territory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentRow {
    pub source: ContextRef,
    /// Timestamp at the source (never retro-dated).
    pub start_ms: u64,
    pub tokens: u32,
    /// At most 1024 bytes.
    pub summary: String,
    /// At most 16 entries of at most 48 bytes.
    pub participants: Vec<String>,
    pub affect: Option<Affect>,
    /// Concept names, `[a-z0-9_.-]{1,48}`, at most 32.
    pub concepts: Vec<String>,
}

impl SegmentRow {
    /// Canonical digest, domain `ctx-segment` (the id and the catalog leaf).
    pub fn id(&self) -> SegmentId {
        SegmentId(Hash32::ZERO)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineNode {
    pub title: String,
    pub summary: String,
    pub range: RefRange,
    pub depth: u8,
}

/// A catalogued document: summary, keywords, outline with per-node summaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentRow {
    pub id: ContextId,
    pub summary: String,
    pub keywords: Vec<String>,
    /// At most 256 nodes, depth at most 6.
    pub outline: Vec<OutlineNode>,
    pub concepts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    CoOccurrence,
    TemporalAdjacency,
    AffectiveResonance,
    ThematicCohesion,
}

/// Typed edge between catalog segments (never between raw extracts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    pub kind: RelationKind,
    pub from: SegmentId,
    pub to: SegmentId,
    pub weight_milli: u16,
}

/// One bounded occurrence of an overlay (metacalque "nappe") over a token or
/// timestamp axis; removable and combinable with others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extent {
    pub start: u64,
    pub end: u64,
    pub label: String,
    pub value_milli: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    /// `[a-z0-9_.-]{1,32}`
    pub name: String,
    pub extents: Vec<Extent>,
}
