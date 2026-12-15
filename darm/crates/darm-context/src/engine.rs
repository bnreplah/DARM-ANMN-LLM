//! Deterministic executor: no model, no randomness, integer math only.
//!
//! Scoring (all milli units, each component 0..=1000, weighted by the profile):
//! `time` (later inside the window scores higher, 1..=1000), `concept`
//! (fraction of requested concepts present), `affect` (closeness to the box
//! centre), `keyword` (fraction of keywords found, ASCII case-insensitive, in
//! summary or concept names), `graph` (typed relations of the best seeds up to
//! depth 2, plus learned pathways when asked), and the optional `vector`
//! overlay. Hard filters: time window, participants, `concepts_all`, affect box.
//! Ties: `(score desc, SegmentId asc)`.

use crate::audit::AuditKind;
use crate::catalog::{SegmentId, SegmentRow};
use crate::error::{ContextError, Result};
use crate::ns_state::NsState;
use crate::policy::{Op, Principal};
use crate::profile::{Order, QueryProfile, QueryResult, ScoredSegment};
use crate::store::ContextStore;
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use std::collections::BTreeMap;

/// Most candidate rows one query may examine.
pub const MAX_SCAN: usize = 200_000;
const SEEDS: usize = 32;
const FANOUT: usize = 8;
const PARTS: [&str; 6] = ["time", "concept", "affect", "keyword", "graph", "vector"];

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

#[derive(Debug, Default, Clone, Copy)]
struct Acc {
    parts: [i64; 6],
}

impl Acc {
    fn total(&self) -> i64 {
        self.parts.iter().sum()
    }
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn passes(row: &SegmentRow, p: &QueryProfile) -> bool {
    if let Some(t) = p.time
        && (row.start_ms < t.from_ms || row.start_ms > t.to_ms)
    {
        return false;
    }
    if !p.participants.iter().all(|x| row.participants.contains(x)) {
        return false;
    }
    if !p.concepts_all.iter().all(|c| row.concepts.contains(c)) {
        return false;
    }
    match (p.affect, row.affect) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(b), Some(a)) => {
            (b.valence_min..=b.valence_max).contains(&a.valence_milli)
                && (b.activation_min..=b.activation_max).contains(&a.activation_milli)
        }
    }
}

fn has_soft(p: &QueryProfile) -> bool {
    let w = p.weights;
    (w.keyword_milli > 0 && !p.keywords.is_empty())
        || (w.concept_milli > 0 && !(p.concepts_any.is_empty() && p.concepts_all.is_empty()))
        || (w.time_milli > 0 && p.time.is_some())
        || (w.affect_milli > 0 && p.affect.is_some())
        || p.vector.as_ref().is_some_and(|v| v.weight_milli > 0)
}

fn fraction(hits: usize, total: usize) -> i64 {
    if total == 0 {
        return 0;
    }
    i64::try_from(hits.saturating_mul(1000) / total).unwrap_or(0)
}

fn time_component(row: &SegmentRow, p: &QueryProfile) -> i64 {
    let Some(t) = p.time else { return 0 };
    let span = u128::from(t.to_ms.saturating_sub(t.from_ms));
    if span == 0 {
        return 1000;
    }
    let off = u128::from(row.start_ms.saturating_sub(t.from_ms));
    i64::try_from(off.saturating_mul(999) / span)
        .unwrap_or(0)
        .saturating_add(1)
}

fn affect_component(row: &SegmentRow, p: &QueryProfile) -> i64 {
    let (Some(b), Some(a)) = (p.affect, row.affect) else {
        return 0;
    };
    let cv = (i64::from(b.valence_min) + i64::from(b.valence_max)) / 2;
    let ca = (i64::from(b.activation_min) + i64::from(b.activation_max)) / 2;
    let span = (i64::from(b.valence_max) - i64::from(b.valence_min)) / 2
        + (i64::from(b.activation_max) - i64::from(b.activation_min)) / 2;
    let d = (i64::from(a.valence_milli) - cv).abs() + (i64::from(a.activation_milli) - ca).abs();
    if span == 0 {
        return if d == 0 { 1000 } else { 0 };
    }
    ((span - d).max(0) * 1000 / span).min(1000)
}

fn concept_component(row: &SegmentRow, terms: &[&String]) -> i64 {
    let hit = terms.iter().filter(|t| row.concepts.contains(**t)).count();
    fraction(hit, terms.len())
}

fn keyword_component(row: &SegmentRow, kws: &[String]) -> i64 {
    if kws.is_empty() {
        return 0;
    }
    let mut hay = lower(&row.summary);
    for c in &row.concepts {
        hay.push(' ');
        hay.push_str(c);
    }
    fraction(
        kws.iter().filter(|k| hay.contains(k.as_str())).count(),
        kws.len(),
    )
}

fn weighted(weight: u16, comp: i64) -> i64 {
    i64::from(weight).saturating_mul(comp) / 1000
}

fn base_scores(state: &NsState, p: &QueryProfile) -> Result<BTreeMap<SegmentId, Acc>> {
    let src: Vec<SegmentId> = if let Some(t) = p.time {
        state
            .time_range(t.from_ms, t.to_ms)
            .take(MAX_SCAN + 1)
            .collect()
    } else if let Some(c) = p.concepts_all.first() {
        state
            .with_concept(c)
            .map(|s| s.iter().copied().take(MAX_SCAN + 1).collect())
            .unwrap_or_default()
    } else {
        state.segments.keys().copied().take(MAX_SCAN + 1).collect()
    };
    if src.len() > MAX_SCAN {
        return Err(ContextError::LimitExceeded("query scan"));
    }
    let mut terms: Vec<&String> = p.concepts_any.iter().chain(&p.concepts_all).collect();
    terms.sort();
    terms.dedup();
    let mut kws: Vec<String> = p.keywords.iter().map(|k| lower(k.trim())).collect();
    kws.sort();
    kws.dedup();
    let w = p.weights;
    let mut out = BTreeMap::new();
    for id in src {
        let Some(row) = state.segments.get(&id) else {
            continue;
        };
        if !passes(row, p) {
            continue;
        }
        let mut acc = Acc::default();
        acc.parts[0] = weighted(w.time_milli, time_component(row, p));
        acc.parts[1] = weighted(w.concept_milli, concept_component(row, &terms));
        acc.parts[2] = weighted(w.affect_milli, affect_component(row, p));
        acc.parts[3] = weighted(w.keyword_milli, keyword_component(row, &kws));
        out.insert(id, acc);
    }
    Ok(out)
}

fn top_by_total(
    scores: &BTreeMap<SegmentId, Acc>,
    n: usize,
    positive_only: bool,
) -> Vec<(SegmentId, i64)> {
    let mut v: Vec<(SegmentId, i64)> = scores
        .iter()
        .map(|(id, a)| (*id, a.total()))
        .filter(|(_, t)| !positive_only || *t > 0)
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

fn neighbours_of(
    state: &NsState,
    seg: &SegmentId,
    x: &crate::profile::GraphExpand,
    pathways: Option<&dyn PathwaySource>,
) -> Vec<(SegmentId, i64)> {
    let mut out: Vec<(SegmentId, i64)> = state
        .relations_of(seg, x.kind, FANOUT)
        .into_iter()
        .map(|r| (r.to, i64::from(r.weight_milli)))
        .collect();
    if let (true, Some(pw)) = (x.learned, pathways) {
        for (id, w) in pw.neighbours(seg, FANOUT).into_iter().take(FANOUT) {
            out.push((id, i64::from(w.min(1000))));
        }
    }
    out
}

fn expand_graph(
    state: &NsState,
    p: &QueryProfile,
    scores: &mut BTreeMap<SegmentId, Acc>,
    pathways: Option<&dyn PathwaySource>,
) {
    let Some(x) = p.expand else { return };
    let gw = p.weights.graph_milli;
    if gw == 0 {
        return;
    }
    let cap = i64::from(gw);
    let mut frontier: Vec<(SegmentId, i64)> = top_by_total(scores, SEEDS, has_soft(p))
        .into_iter()
        .map(|(id, _)| (id, 1000))
        .collect();
    for _ in 0..x.depth {
        let mut touched: BTreeMap<SegmentId, i64> = BTreeMap::new();
        for (seg, path_w) in &frontier {
            for (to, w) in neighbours_of(state, seg, &x, pathways) {
                let Some(row) = state.segments.get(&to) else {
                    continue;
                };
                if !passes(row, p) {
                    continue;
                }
                let eff = path_w.saturating_mul(w) / 1000;
                let acc = scores.entry(to).or_default();
                acc.parts[4] = acc.parts[4].saturating_add(weighted(gw, eff)).min(cap);
                let t = touched.entry(to).or_insert(0);
                *t = (*t).max(eff);
            }
        }
        let mut next: Vec<(SegmentId, i64)> = touched.into_iter().collect();
        next.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        next.truncate(SEEDS);
        frontier = next;
    }
}

impl ContextStore {
    /// Execute a validated profile. Every call appends an audit event, also
    /// when it is denied or invalid. A vector overlay, when requested, is scored by
    /// `darm-vector`, quantised to milli units, and flagged in the result;
    /// when absent no vector code runs.
    ///
    /// Threat model: `profile` is hostile (validated here); work is bounded by
    /// `MAX_SCAN`, seeds <= 32, fan-out <= 8, depth <= 2, `k <= 50`. The
    /// result depends only on (profile, catalog rows of the namespace, pinned
    /// pathway epoch, and for an overlay the vector index state).
    pub fn execute(
        &mut self,
        who: &Principal,
        profile: &QueryProfile,
        pathways: Option<&dyn PathwaySource>,
        now_ms: u64,
    ) -> Result<QueryResult> {
        // SECURITY: policy first, then validation, so an unauthorized caller
        // learns nothing about the namespace from validation errors. The query
        // only returns rows of `profile.ns`; pathway and vector hits that name
        // segments of another namespace are dropped (`state.segments.get`).
        self.authorize(who, &profile.ns, Op::Read, 0, now_ms)?;
        if let Err(e) = profile.validate() {
            let _ = self.audit_event(
                who,
                now_ms,
                AuditKind::Deny {
                    op: "query:invalid".to_string(),
                },
            );
            return Err(e);
        }
        let catalog_root = self
            .nss
            .get_mut(&profile.ns)
            .map_or_else(|| NsState::default().catalog_root(), NsState::refresh_root);
        let result = match self.run_query(profile, pathways, catalog_root) {
            Ok(r) => r,
            Err(e) => {
                // SECURITY: a failed query still cost scan work (and may have
                // reached the vector overlay), so it is recorded too.
                let op = if profile.vector.is_some() {
                    "query:failed:vector"
                } else {
                    "query:failed"
                };
                let _ = self.audit_event(who, now_ms, AuditKind::Deny { op: op.to_string() });
                return Err(e);
            }
        };
        self.audit_event(
            who,
            now_ms,
            AuditKind::Query {
                profile_id: result.profile_id,
                result: result.digest(),
                vector_assisted: result.vector_assisted,
                epoch: result.epoch,
            },
        )?;
        Ok(result)
    }

    fn run_query(
        &self,
        p: &QueryProfile,
        pathways: Option<&dyn PathwaySource>,
        catalog_root: Hash32,
    ) -> Result<QueryResult> {
        if !p.overlays.is_empty() {
            return Err(ContextError::Unsupported(
                "custom overlays are not built in v1",
            ));
        }
        let empty = NsState::default();
        let state = self.nss.get(&p.ns).unwrap_or(&empty);
        let mut scores = base_scores(state, p)?;
        expand_graph(state, p, &mut scores, pathways);
        let vector_assisted = p.vector.is_some();
        if vector_assisted {
            self.apply_vector(state, p, &mut scores)?;
        }
        let use_paths = p.expand.is_some_and(|x| x.learned) && pathways.is_some();
        let state_root = match (use_paths, pathways) {
            (true, Some(pw)) => {
                let mut e = Canonical::new("ctx-state");
                e.fixed32(catalog_root.as_bytes())
                    .fixed32(pw.root().as_bytes());
                Hash32::digest("ctx-state", &e.finish())
            }
            _ => catalog_root,
        };
        let hits = select_hits(state, p, &scores);
        Ok(QueryResult {
            profile_id: p.id(),
            state_root,
            vector_assisted,
            epoch: if use_paths {
                pathways.map_or(0, PathwaySource::epoch)
            } else {
                0
            },
            hits,
        })
    }

    fn apply_vector(
        &self,
        state: &NsState,
        p: &QueryProfile,
        scores: &mut BTreeMap<SegmentId, Acc>,
    ) -> Result<()> {
        let Some(v) = &p.vector else { return Ok(()) };
        let Some(emb) = self.embedder.0.as_ref() else {
            return Err(ContextError::Unsupported(
                "vector overlay needs an embedder",
            ));
        };
        let path = darm_vector::CollectionPath::parse(&v.collection)?;
        let query = darm_vector::Query {
            scope: darm_vector::Scope::Exact(path),
            stages: vec![darm_vector::Stage {
                space: v.space.clone(),
                vector: darm_vector::VectorValue::Dense(emb.embed(&v.text)),
                weight_milli: 1000,
                coarse_dim: v.coarse_dim,
                oversample: 1,
                embedder: Some(emb.embedder_id().to_string()),
            }],
            k: usize::from(p.k)
                .saturating_mul(4)
                .min(self.vectors().limits().max_k),
            filter: Vec::new(),
            fusion: darm_vector::Fusion::SingleStage,
            min_score: None,
        };
        for hit in self.vectors().search(&query)? {
            let Some(payload) = hit.payload else { continue };
            let id = SegmentId(payload);
            let Some(row) = state.segments.get(&id) else {
                continue;
            };
            if !passes(row, p) || !hit.score.is_finite() {
                continue;
            }
            let milli = (hit.score.clamp(-1.0, 1.0) * 1000.0).round();
            // SECURITY: `as` from f32 saturates (and NaN was excluded above);
            // the value is already clamped to [-1000, 1000].
            #[allow(
                clippy::cast_possible_truncation,
                reason = "f32 -> i64 `as` saturates; value is clamped to [-1000, 1000]"
            )]
            let milli = milli as i64;
            let slot = &mut scores.entry(id).or_default().parts[5];
            *slot = slot.saturating_add(weighted(v.weight_milli, milli));
        }
        Ok(())
    }
}

fn select_hits(
    state: &NsState,
    p: &QueryProfile,
    scores: &BTreeMap<SegmentId, Acc>,
) -> Vec<ScoredSegment> {
    let soft = has_soft(p);
    let mut ranked: Vec<(SegmentId, Acc)> = scores
        .iter()
        .filter(|(_, a)| !soft || a.total() > 0)
        .map(|(id, a)| (*id, *a))
        .collect();
    ranked.sort_by(|a, b| b.1.total().cmp(&a.1.total()).then(a.0.cmp(&b.0)));
    ranked.truncate(usize::from(p.k));
    let start = |id: &SegmentId| state.segments.get(id).map_or(0, |r| r.start_ms);
    match p.order {
        Order::ScoreDesc => {}
        Order::TimeAsc => ranked.sort_by(|a, b| start(&a.0).cmp(&start(&b.0)).then(a.0.cmp(&b.0))),
        Order::TimeDesc => ranked.sort_by(|a, b| start(&b.0).cmp(&start(&a.0)).then(a.0.cmp(&b.0))),
    }
    ranked
        .into_iter()
        .filter_map(|(id, acc)| {
            let row = state.segments.get(&id)?;
            let breakdown = PARTS
                .iter()
                .zip(acc.parts)
                .filter(|(_, v)| *v != 0)
                .map(|(n, v)| ((*n).to_string(), v))
                .collect();
            Some(ScoredSegment {
                segment: id,
                source: row.source,
                score_milli: acc.total(),
                breakdown,
                summary: row.summary.clone(),
            })
        })
        .collect()
}
