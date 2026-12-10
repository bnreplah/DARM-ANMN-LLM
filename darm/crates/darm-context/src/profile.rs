//! The typed, canonical, hashable query. This is the MOSS "QueryProfiler"
//! output. Executed by a pure-Rust deterministic engine (see `engine.rs`);
//! SQL text can be rendered for humans but is never executed.

use crate::catalog::{
    MAX_CONCEPTS, MAX_KEYWORDS, MAX_PARTICIPANT_BYTES, MAX_PARTICIPANTS, RelationKind, SegmentId,
    clean_text, valid_concept,
};
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::reference::ContextRef;
use darm_core::Hash32;
use darm_core::canonical::Canonical;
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

/// Hard ceilings for a profile (every list and string is bounded).
pub const MAX_PROFILE_BYTES: usize = 64 * 1024;
pub const MAX_PROFILE_LIST: usize = 16;
pub const MAX_KEYWORD_BYTES: usize = 64;
pub const MAX_OVERLAYS: usize = 4;
pub const MAX_VECTOR_TEXT_BYTES: usize = 2048;

fn sorted(list: &[String]) -> Vec<&str> {
    let mut v: Vec<&str> = list.iter().map(String::as_str).collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn enc_list(enc: &mut Canonical, list: &[String]) {
    enc.str_list(&sorted(list));
}

fn valid_overlay_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

impl QueryProfile {
    /// Parse a profile from untrusted JSON: at most 64 KiB, depth <= 32,
    /// `deny_unknown_fields`, then [`QueryProfile::validate`]. Never panics.
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        let p: Self = crate::util::parse_json(bytes, MAX_PROFILE_BYTES)?;
        p.validate()?;
        Ok(p)
    }

    /// Strict bounds on every list and string; fail closed. Threat model: the
    /// profile is produced by a model or a caller and is hostile.
    pub fn validate(&self) -> Result<()> {
        let bad = |m: &'static str| Err(ContextError::Invalid(m));
        if !(1..=50).contains(&self.k) {
            return bad("k");
        }
        if let Some(t) = self.time
            && t.from_ms > t.to_ms
        {
            return bad("time range");
        }
        if self.participants.len() > MAX_PARTICIPANTS
            || !self
                .participants
                .iter()
                .all(|p| !p.is_empty() && clean_text(p, MAX_PARTICIPANT_BYTES, false))
        {
            return bad("participants");
        }
        for list in [&self.concepts_any, &self.concepts_all] {
            if list.len() > MAX_CONCEPTS.min(MAX_PROFILE_LIST)
                || !list.iter().all(|c| valid_concept(c))
            {
                return bad("concepts");
            }
        }
        if self.keywords.len() > MAX_KEYWORDS.min(MAX_PROFILE_LIST)
            || !self
                .keywords
                .iter()
                .all(|k| !k.trim().is_empty() && clean_text(k, MAX_KEYWORD_BYTES, false))
        {
            return bad("keywords");
        }
        if let Some(a) = self.affect {
            let ok = (-1000..=1000).contains(&a.valence_min)
                && (-1000..=1000).contains(&a.valence_max)
                && (0..=1000).contains(&a.activation_min)
                && (0..=1000).contains(&a.activation_max)
                && a.valence_min <= a.valence_max
                && a.activation_min <= a.activation_max;
            if !ok {
                return bad("affect box");
            }
        }
        let w = self.weights;
        if [
            w.time_milli,
            w.concept_milli,
            w.affect_milli,
            w.keyword_milli,
            w.graph_milli,
        ]
        .iter()
        .any(|&x| x > 1000)
        {
            return bad("weights");
        }
        if let Some(e) = self.expand
            && !(1..=2).contains(&e.depth)
        {
            return bad("expand depth");
        }
        if self.overlays.len() > MAX_OVERLAYS
            || !self.overlays.iter().all(|o| valid_overlay_name(o))
        {
            return bad("overlays");
        }
        if let Some(v) = &self.vector {
            self.validate_vector(v)?;
        }
        Ok(())
    }

    fn validate_vector(&self, v: &VectorOverlay) -> Result<()> {
        let bad = |m: &'static str| Err(ContextError::Invalid(m));
        let first = v.collection.split('/').next().unwrap_or("");
        if v.collection.len() > 128
            || darm_vector::CollectionPath::parse(&v.collection).is_err()
            || first != self.ns.as_str()
        {
            return bad("vector collection");
        }
        let space_ok = !v.space.is_empty()
            && v.space.len() <= 32
            && v.space
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if !space_ok {
            return bad("vector space");
        }
        if v.text.trim().is_empty() || !clean_text(&v.text, MAX_VECTOR_TEXT_BYTES, true) {
            return bad("vector text");
        }
        if v.weight_milli > 1000 || v.coarse_dim.is_some_and(|d| d == 0 || d > 8192) {
            return bad("vector params");
        }
        Ok(())
    }

    /// Canonical bytes, domain `ctx-profile`. List fields are sorted and
    /// de-duplicated (they are sets), so two profiles that mean the same thing
    /// hash the same.
    pub fn canonical(&self) -> Vec<u8> {
        let mut e = Canonical::new("ctx-profile");
        e.str(self.ns.as_str()).u8(match self.intent {
            Intent::Temporal => 1,
            Intent::Thematic => 2,
            Intent::Affective => 3,
            Intent::Personal => 4,
            Intent::Documentary => 5,
        });
        match self.time {
            None => e.u8(0),
            Some(t) => e.u8(1).u64(t.from_ms).u64(t.to_ms),
        };
        enc_list(&mut e, &self.participants);
        enc_list(&mut e, &self.concepts_any);
        enc_list(&mut e, &self.concepts_all);
        match self.affect {
            None => e.u8(0),
            Some(a) => e
                .u8(1)
                .i16(a.valence_min)
                .i16(a.valence_max)
                .i16(a.activation_min)
                .i16(a.activation_max),
        };
        enc_list(&mut e, &self.keywords);
        match self.expand {
            None => e.u8(0),
            Some(x) => e.u8(1).u8(kind_tag(x.kind)).bool(x.learned).u8(x.depth),
        };
        let w = self.weights;
        e.u16(w.time_milli)
            .u16(w.concept_milli)
            .u16(w.affect_milli)
            .u16(w.keyword_milli)
            .u16(w.graph_milli);
        enc_list(&mut e, &self.overlays);
        match &self.vector {
            None => e.u8(0),
            Some(v) => {
                e.u8(1)
                    .str(&v.collection)
                    .str(&v.space)
                    .str(&v.text)
                    .u16(v.weight_milli);
                match v.coarse_dim {
                    None => e.u8(0),
                    Some(d) => e.u8(1).u32(d),
                }
            }
        };
        e.u8(match self.order {
            Order::ScoreDesc => 1,
            Order::TimeAsc => 2,
            Order::TimeDesc => 3,
        })
        .u8(self.k);
        e.finish()
    }

    pub fn id(&self) -> Hash32 {
        Hash32::digest("ctx-profile", &self.canonical())
    }

    /// Human-readable equivalent SQL for audit display ONLY. Values are
    /// rendered as escaped literals; the text is never executed. Safe on
    /// unvalidated profiles: each literal is capped at 200 characters and each
    /// list at 64 items, quotes are doubled, backslashes doubled and control
    /// characters shown as `\xNN`.
    pub fn render_sql(&self) -> String {
        crate::render_sql::render(self)
    }
}

pub(crate) fn kind_tag(k: RelationKind) -> u8 {
    match k {
        RelationKind::CoOccurrence => 1,
        RelationKind::TemporalAdjacency => 2,
        RelationKind::AffectiveResonance => 3,
        RelationKind::ThematicCohesion => 4,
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
    /// Digest of the hit list (domain `ctx-result`), recorded in the audit
    /// log. Covers profile id, state root, flag, epoch and every hit.
    pub fn digest(&self) -> Hash32 {
        let mut e = Canonical::new("ctx-result");
        e.fixed32(self.profile_id.as_bytes())
            .fixed32(self.state_root.as_bytes())
            .bool(self.vector_assisted)
            .u64(self.epoch)
            .u32(u32::try_from(self.hits.len()).unwrap_or(u32::MAX));
        for h in &self.hits {
            e.fixed32(h.segment.0.as_bytes())
                .u64(u64::from_be_bytes(h.score_milli.to_be_bytes()));
            h.source.encode(&mut e);
        }
        Hash32::digest("ctx-result", &e.finish())
    }
}
