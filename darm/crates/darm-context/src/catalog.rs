//! The MOSS "map": a structured catalog over the immutable content-addressed
//! "territory" (blobs). Rows are supplied by agents (scribe); this crate never
//! calls a model. Everything the executor reads is integer data (milli units)
//! so retrieval is bit-for-bit reproducible on every platform.

use crate::error::{ContextError, Result};
use crate::reference::{ContextId, ContextRef, RefRange};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};

pub const MAX_SUMMARY_BYTES: usize = 1024;
pub const MAX_PARTICIPANTS: usize = 16;
pub const MAX_PARTICIPANT_BYTES: usize = 48;
pub const MAX_CONCEPTS: usize = 32;
pub const MAX_CONCEPT_BYTES: usize = 48;
pub const MAX_OUTLINE_NODES: usize = 256;
pub const MAX_OUTLINE_DEPTH: u8 = 6;
pub const MAX_KEYWORDS: usize = 32;
pub const MAX_TOKENS: u32 = 10_000_000;

/// `[a-z0-9_.-]{1,48}`.
pub fn valid_concept(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_CONCEPT_BYTES
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// Printable text: no control characters (newline and tab allowed when `multiline`).
pub fn clean_text(s: &str, max_bytes: usize, multiline: bool) -> bool {
    s.len() <= max_bytes
        && s.chars()
            .all(|c| !c.is_control() || (multiline && matches!(c, '\n' | '\t')))
}

fn valid_participant(s: &str) -> bool {
    !s.is_empty() && clean_text(s, MAX_PARTICIPANT_BYTES, false)
}

/// Id of a catalog row: `SegmentRow::id`, domain `ctx-segment`.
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

impl Affect {
    pub fn is_valid(&self) -> bool {
        (-1000..=1000).contains(&self.valence_milli) && (0..=1000).contains(&self.activation_milli)
    }
}

impl SegmentRow {
    /// Canonical digest, domain `ctx-segment` (the id and the catalog leaf).
    /// Lists are hashed as given: the scribe sorts and de-duplicates them
    /// before building a row, so equal content gives an equal id.
    pub fn id(&self) -> SegmentId {
        let mut enc = Canonical::new("ctx-segment");
        self.source.encode(&mut enc);
        enc.u64(self.start_ms)
            .u32(self.tokens)
            .str(&self.summary)
            .str_list(&self.participants);
        match &self.affect {
            None => {
                enc.u8(0);
            }
            Some(a) => {
                enc.u8(1).i16(a.valence_milli).i16(a.activation_milli);
            }
        }
        enc.str_list(&self.concepts);
        SegmentId(Hash32::digest("ctx-segment", &enc.finish()))
    }

    /// Strict bounds. Threat model: rows come from agents or peers; fails closed.
    pub fn validate(&self) -> Result<()> {
        let bad = |m: &'static str| Err(ContextError::Invalid(m));
        if self.source.range.is_some_and(|r| !r.is_valid()) {
            return bad("segment range");
        }
        if !clean_text(&self.summary, MAX_SUMMARY_BYTES, true) {
            return bad("segment summary");
        }
        if self.tokens > MAX_TOKENS {
            return bad("segment tokens");
        }
        if self.participants.len() > MAX_PARTICIPANTS
            || !self.participants.iter().all(|p| valid_participant(p))
        {
            return bad("segment participants");
        }
        if self.concepts.len() > MAX_CONCEPTS || !self.concepts.iter().all(|c| valid_concept(c)) {
            return bad("segment concepts");
        }
        if self.affect.is_some_and(|a| !a.is_valid()) {
            return bad("segment affect");
        }
        Ok(())
    }
}

/// One outline node of a document row; bounded by `DocumentRow::validate`.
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

impl DocumentRow {
    /// Digest, domain `ctx-doc` (catalog leaf).
    pub fn digest(&self) -> Hash32 {
        let mut enc = Canonical::new("ctx-doc");
        enc.fixed32(self.id.0.as_bytes())
            .str(&self.summary)
            .str_list(&self.keywords)
            .str_list(&self.concepts)
            .u32(u32::try_from(self.outline.len()).unwrap_or(u32::MAX));
        for n in &self.outline {
            enc.str(&n.title).str(&n.summary).u8(n.depth);
            n.range.encode(&mut enc);
        }
        Hash32::digest("ctx-doc", &enc.finish())
    }

    /// Outline at most 256 nodes of depth <= 6, bounded strings.
    pub fn validate(&self) -> Result<()> {
        let bad = |m: &'static str| Err(ContextError::Invalid(m));
        if !clean_text(&self.summary, MAX_SUMMARY_BYTES, true) {
            return bad("document summary");
        }
        if self.keywords.len() > MAX_KEYWORDS
            || !self
                .keywords
                .iter()
                .all(|k| !k.is_empty() && clean_text(k, 64, false))
        {
            return bad("document keywords");
        }
        if self.concepts.len() > MAX_CONCEPTS || !self.concepts.iter().all(|c| valid_concept(c)) {
            return bad("document concepts");
        }
        if self.outline.len() > MAX_OUTLINE_NODES {
            return bad("outline size");
        }
        for n in &self.outline {
            if n.depth > MAX_OUTLINE_DEPTH
                || !n.range.is_valid()
                || !clean_text(&n.title, 128, false)
                || !clean_text(&n.summary, 512, true)
            {
                return bad("outline node");
            }
        }
        Ok(())
    }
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

/// Named overlay of extents (reserved; custom overlays are not built in v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overlay {
    /// `[a-z0-9_.-]{1,32}`
    pub name: String,
    pub extents: Vec<Extent>,
}
