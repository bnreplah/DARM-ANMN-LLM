//! Search: exact flat scans, Matryoshka coarse-then-full refinement,
//! multi-vector rescoring, weighted reciprocal-rank fusion.
//!
//! Scores are computed in `f64` with a fixed iteration order (IEEE-754
//! multiplication, addition and square root are exactly rounded, so the same
//! inputs give the same bits on every platform), then quantised to an `i64`
//! key in nano units. Ordering and fusion use only that integer key and the
//! record id, so results never depend on float comparison subtleties.

use crate::db::{Coll, EffectiveSpec, Stored, VectorDb};
use crate::error::{Result, VectorError};
use crate::limits::{MAX_RESCORE_CANDIDATES, MAX_SEARCH_OPS, VectorLimits};
use crate::path::CollectionPath;
use crate::query::{AttrFilter, Fusion, Hit, Query, Scope, Stage};
use crate::record::{RecordId, valid_attr_key, valid_attr_value};
use crate::space::{Metric, SpaceKind, SpaceSpec, VectorValue};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

const NANO: f64 = 1_000_000_000.0;
const MAX_FILTERS: usize = 8;
const MAX_IN_VALUES: usize = 16;

/// Quantise a score to the integer ranking key (non-finite scores rank 0).
pub(crate) fn to_nano(score: f64) -> i64 {
    if score.is_finite() {
        // SECURITY: the clamp keeps the product within +-9e18, inside i64, and
        // Rust's float to int `as` saturates, so this cannot wrap or panic.
        #[allow(clippy::cast_possible_truncation)]
        let key = (score.clamp(-9.0e9, 9.0e9) * NANO).round() as i64;
        key
    } else {
        0
    }
}

struct View<'a> {
    path: &'a CollectionPath,
    coll: &'a Coll,
    eff: EffectiveSpec,
}

#[derive(Clone, Copy)]
struct Cand<'a> {
    key: i64,
    view: usize,
    stored: &'a Stored,
}

fn cand_order(a: &Cand<'_>, b: &Cand<'_>) -> Ordering {
    b.key
        .cmp(&a.key)
        .then_with(|| a.stored.id.cmp(&b.stored.id))
        .then_with(|| a.view.cmp(&b.view))
}

/// Bounded best-n selection with amortised trimming.
struct TopK<'a> {
    n: usize,
    items: Vec<Cand<'a>>,
}

impl<'a> TopK<'a> {
    fn new(n: usize) -> Self {
        Self {
            n,
            items: Vec::new(),
        }
    }

    fn push(&mut self, cand: Cand<'a>) {
        self.items.push(cand);
        if self.items.len() >= self.n.saturating_mul(4).max(64) {
            self.trim();
        }
    }

    fn trim(&mut self) {
        self.items.sort_by(cand_order);
        self.items.truncate(self.n);
    }

    fn finish(mut self) -> Vec<Cand<'a>> {
        self.trim();
        self.items
    }
}

struct Plan<'a> {
    stage: &'a Stage,
    spec: SpaceSpec,
    members: Vec<usize>,
}

impl Plan<'_> {
    fn is_multi(&self) -> bool {
        matches!(self.spec.kind, SpaceKind::Multi { .. })
    }
}

struct Budget(u64);

impl Budget {
    fn spend(&mut self, ops: u64) -> Result<()> {
        self.0 = self.0.saturating_add(ops);
        if self.0 > MAX_SEARCH_OPS {
            Err(VectorError::LimitExceeded("search work"))
        } else {
            Ok(())
        }
    }
}

fn validate_query(query: &Query, limits: &VectorLimits) -> Result<()> {
    if query.k == 0 || query.k > limits.max_k {
        return Err(VectorError::LimitExceeded("k"));
    }
    if query.stages.is_empty() || query.stages.len() > 4 {
        return Err(VectorError::LimitExceeded("stages"));
    }
    if matches!(query.fusion, Fusion::SingleStage) && query.stages.len() != 1 {
        return Err(VectorError::Unsupported(
            "SingleStage needs exactly one stage",
        ));
    }
    if query.filter.len() > MAX_FILTERS {
        return Err(VectorError::LimitExceeded("filters"));
    }
    for stage in &query.stages {
        if stage.weight_milli == 0 || stage.weight_milli > 1000 {
            return Err(VectorError::LimitExceeded("stage weight"));
        }
        if stage.oversample == 0 || stage.oversample > limits.max_oversample {
            return Err(VectorError::LimitExceeded("oversample"));
        }
    }
    for filter in &query.filter {
        validate_filter(filter)?;
    }
    if query.min_score.is_some_and(|m| !m.is_finite()) {
        return Err(VectorError::NonFinite);
    }
    Ok(())
}

fn validate_filter(filter: &AttrFilter) -> Result<()> {
    let bad = || VectorError::InvalidRecord("filter".to_string());
    match filter {
        AttrFilter::Eq { key, value } | AttrFilter::Not { key, value } => {
            if !valid_attr_key(key) || !valid_attr_value(value) {
                return Err(bad());
            }
        }
        AttrFilter::In { key, values } => {
            if !valid_attr_key(key) || values.len() > MAX_IN_VALUES {
                return Err(bad());
            }
            if !values.iter().all(|v| valid_attr_value(v)) {
                return Err(bad());
            }
        }
    }
    Ok(())
}

fn attr_of<'a>(
    key: &str,
    stored: &'a Stored,
    defaults: &'a BTreeMap<String, String>,
) -> Option<&'a String> {
    stored.body.attrs.get(key).or_else(|| defaults.get(key))
}

fn passes(filters: &[AttrFilter], stored: &Stored, defaults: &BTreeMap<String, String>) -> bool {
    filters.iter().all(|f| match f {
        AttrFilter::Eq { key, value } => attr_of(key, stored, defaults) == Some(value),
        AttrFilter::Not { key, value } => attr_of(key, stored, defaults) != Some(value),
        AttrFilter::In { key, values } => {
            attr_of(key, stored, defaults).is_some_and(|v| values.contains(v))
        }
    })
}

fn dot(a: &[f32], b: &[f32], n: usize) -> f64 {
    a.iter()
        .zip(b)
        .take(n)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum()
}

fn dist2(a: &[f32], b: &[f32], n: usize) -> f64 {
    a.iter()
        .zip(b)
        .take(n)
        .map(|(x, y)| {
            let d = f64::from(*x) - f64::from(*y);
            d * d
        })
        .sum()
}

fn dense_score(metric: Metric, q: &[f32], q_norm2: f64, d: &[f32], prefix: usize) -> f64 {
    match metric {
        Metric::Dot => dot(q, d, prefix),
        Metric::L2 => -dist2(q, d, prefix),
        Metric::Cosine => {
            let d_norm2 = dot(d, d, prefix);
            if q_norm2 <= 0.0 || d_norm2 <= 0.0 {
                0.0
            } else {
                dot(q, d, prefix) / (q_norm2.sqrt() * d_norm2.sqrt())
            }
        }
    }
}

fn sparse_dot(qi: &[u32], qv: &[f32], di: &[u32], dv: &[f32]) -> f64 {
    let (mut i, mut j) = (0usize, 0usize);
    let mut sum = 0.0f64;
    while let (Some(a), Some(b)) = (qi.get(i), di.get(j)) {
        match a.cmp(b) {
            Ordering::Less => i = i.saturating_add(1),
            Ordering::Greater => j = j.saturating_add(1),
            Ordering::Equal => {
                if let (Some(x), Some(y)) = (qv.get(i), dv.get(j)) {
                    sum += f64::from(*x) * f64::from(*y);
                }
                i = i.saturating_add(1);
                j = j.saturating_add(1);
            }
        }
    }
    sum
}

fn max_sim(query: &[Vec<f32>], doc: &[Vec<f32>]) -> f64 {
    query
        .iter()
        .map(|q| {
            doc.iter()
                .map(|d| dot(q, d, q.len()))
                .fold(None, |best: Option<f64>, s| {
                    Some(best.map_or(s, |b| b.max(s)))
                })
                .unwrap_or(0.0)
        })
        .sum()
}

fn full_score(plan: &Plan<'_>, value: &VectorValue, prefix: Option<usize>) -> Option<f64> {
    match (&plan.stage.vector, value, &plan.spec.kind) {
        (VectorValue::Dense(q), VectorValue::Dense(d), SpaceKind::Dense { metric, dim, .. }) => {
            let n = prefix.unwrap_or(usize::try_from(*dim).unwrap_or(usize::MAX));
            Some(dense_score(*metric, q, dot(q, q, n), d, n))
        }
        (
            VectorValue::Sparse {
                indices: qi,
                values: qv,
            },
            VectorValue::Sparse {
                indices: di,
                values: dv,
            },
            _,
        ) => Some(sparse_dot(qi, qv, di, dv)),
        (VectorValue::Multi(q), VectorValue::Multi(d), _) => Some(max_sim(q, d)),
        _ => None,
    }
}

impl VectorDb {
    /// Pure read with bounded work.
    ///
    /// Scope: one collection, or a subtree capped by `max_depth` and by
    /// `max_subtree_collections`. Stages: dense and sparse stages scan every
    /// matching record exactly (flat); a dense stage with `coarse_dim` first
    /// ranks by the prefix, keeps `k * oversample` candidates and rescores
    /// them with the full vector; multi-vector stages only rescore (at most
    /// 1000 candidates taken from the other stages), or scan when the scope
    /// holds at most `flat_max` records. Results are ordered by
    /// `(score desc, RecordId asc)`.
    ///
    /// Threat model: the query is hostile. Counts, weights, filters and
    /// vector shapes are validated first, and the estimated multiply-add work
    /// is checked against a fixed budget before each scan starts.
    pub fn search(&self, query: &Query) -> Result<Vec<Hit>> {
        validate_query(query, &self.limits)?;
        let views = self.views(&query.scope)?;
        let mut plans = Vec::with_capacity(query.stages.len());
        for stage in &query.stages {
            plans.push(plan_stage(&views, stage)?);
        }
        let mut budget = Budget(0);
        let mut lists: Vec<Vec<Cand<'_>>> = vec![Vec::new(); plans.len()];
        for (slot, plan) in lists.iter_mut().zip(&plans) {
            if !plan.is_multi() {
                *slot = scan(&views, plan, query, &mut budget)?;
            }
        }
        let pool = rescore_pool(&plans, &lists);
        for (slot, plan) in lists.iter_mut().zip(&plans) {
            if plan.is_multi() {
                *slot = match &pool {
                    Some(pool) => rescore(&views, plan, query, pool, &mut budget)?,
                    None => scan(&views, plan, query, &mut budget)?,
                };
            }
        }
        Ok(fuse(&views, &plans, &lists, query))
    }

    fn views(&self, scope: &Scope) -> Result<Vec<View<'_>>> {
        let (root, max_depth) = match scope {
            Scope::Exact(path) => (path, 0usize),
            Scope::Subtree { path, max_depth } => (path, usize::from(*max_depth)),
        };
        if !self.colls.contains_key(root) {
            return Err(VectorError::NotFound(root.as_str().to_string()));
        }
        let base = root.depth();
        let mut views = Vec::new();
        for (path, coll) in &self.colls {
            if !root.is_ancestor_of(path) || path.depth().saturating_sub(base) > max_depth {
                continue;
            }
            if views.len() >= self.limits.max_subtree_collections {
                return Err(VectorError::LimitExceeded("subtree collections"));
            }
            views.push(View {
                path,
                coll,
                eff: self.effective_spec(path)?,
            });
        }
        Ok(views)
    }
}

fn plan_stage<'a>(views: &[View<'_>], stage: &'a Stage) -> Result<Plan<'a>> {
    let mut chosen: Option<SpaceSpec> = None;
    let mut members = Vec::new();
    let mut saw_other_embedder: Option<String> = None;
    for (i, view) in views.iter().enumerate() {
        let Some(spec) = view.eff.spaces.get(&stage.space) else {
            continue;
        };
        if stage.embedder.as_ref().is_some_and(|e| *e != spec.embedder) {
            saw_other_embedder = Some(spec.embedder.clone());
            continue;
        }
        match &chosen {
            Some(first) if first != spec => {
                return Err(VectorError::InvalidSpace(
                    "space differs across the queried subtree".into(),
                ));
            }
            Some(_) => {}
            None => chosen = Some(spec.clone()),
        }
        members.push(i);
    }
    let Some(spec) = chosen else {
        return Err(match (saw_other_embedder, &stage.embedder) {
            (Some(space), Some(query)) => VectorError::EmbedderMismatch {
                space,
                query: query.clone(),
            },
            _ => VectorError::UnknownSpace(stage.space.clone()),
        });
    };
    stage.vector.validate_against(&spec)?;
    if let Some(coarse) = stage.coarse_dim {
        let ok = matches!(&spec.kind, SpaceKind::Dense { levels, .. } if levels.contains(&coarse));
        if !ok {
            return Err(VectorError::InvalidSpace(
                "coarse_dim must be one of the space's levels".into(),
            ));
        }
    }
    Ok(Plan {
        stage,
        spec,
        members,
    })
}

fn keep_count(query: &Query, plan: &Plan<'_>) -> usize {
    query.k.saturating_mul(usize::from(plan.stage.oversample))
}

fn as_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// Multiply-adds to score ONE stored value against the stage vector. For a
/// multi-vector space this is query rows x dim x the space's largest document
/// row count (the old estimate assumed 8 document rows; spaces allow 64, so a
/// scan could do 8x the budgeted work).
fn stage_dim(plan: &Plan<'_>) -> u64 {
    match &plan.stage.vector {
        VectorValue::Dense(v) => as_u64(v.len()),
        VectorValue::Sparse { indices, .. } => as_u64(indices.len()).saturating_mul(2),
        VectorValue::Multi(vs) => {
            let doc_rows = match &plan.spec.kind {
                SpaceKind::Multi { max_vecs, .. } => u64::from(*max_vecs).max(1),
                _ => 1,
            };
            as_u64(vs.len())
                .saturating_mul(as_u64(vs.first().map_or(0, Vec::len)))
                .saturating_mul(doc_rows)
        }
    }
}

/// Exact scan of every member collection.
fn scan<'a>(
    views: &[View<'a>],
    plan: &Plan<'_>,
    query: &Query,
    budget: &mut Budget,
) -> Result<Vec<Cand<'a>>> {
    let records: usize = plan
        .members
        .iter()
        .filter_map(|&i| views.get(i))
        .map(|v| v.coll.records.len())
        .sum();
    if plan.is_multi() {
        let flat_max = plan
            .members
            .iter()
            .filter_map(|&i| views.get(i))
            .map(|v| v.coll.spec.index.flat_max)
            .min()
            .unwrap_or(0);
        if records > flat_max {
            return Err(VectorError::Unsupported(
                "multi-vector space cannot be scanned above flat_max; add another stage",
            ));
        }
    }
    let coarse = plan
        .stage
        .coarse_dim
        .and_then(|c| usize::try_from(c).ok())
        .filter(|&c| u64::try_from(c).unwrap_or(0) < stage_dim(plan));
    let first_dim = coarse.map_or(stage_dim(plan), as_u64);
    budget.spend(as_u64(records).saturating_mul(first_dim.max(1)))?;
    let n = keep_count(query, plan);
    let mut top = TopK::new(n);
    for &i in &plan.members {
        let Some(view) = views.get(i) else { continue };
        for stored in view.coll.records.values() {
            if !passes(&query.filter, stored, &view.eff.default_attrs) {
                continue;
            }
            let Some(value) = stored.body.vectors.get(&plan.stage.space) else {
                continue;
            };
            if let Some(score) = full_score(plan, value, coarse) {
                top.push(Cand {
                    key: to_nano(score),
                    view: i,
                    stored,
                });
            }
        }
    }
    let mut found = top.finish();
    if coarse.is_some() {
        budget.spend(as_u64(found.len()).saturating_mul(stage_dim(plan)))?;
        found = rescore_full(plan, found, n);
    }
    Ok(found)
}

fn rescore_full<'a>(plan: &Plan<'_>, found: Vec<Cand<'a>>, n: usize) -> Vec<Cand<'a>> {
    let mut top = TopK::new(n);
    for cand in found {
        if let Some(value) = cand.stored.body.vectors.get(&plan.stage.space)
            && let Some(score) = full_score(plan, value, None)
        {
            top.push(Cand {
                key: to_nano(score),
                ..cand
            });
        }
    }
    top.finish()
}

/// Union of the other stages' candidates, interleaved by rank, at most 1000.
fn rescore_pool<'a>(plans: &[Plan<'_>], lists: &[Vec<Cand<'a>>]) -> Option<Vec<Cand<'a>>> {
    let sources: Vec<&Vec<Cand<'a>>> = plans
        .iter()
        .zip(lists)
        .filter(|(p, _)| !p.is_multi())
        .map(|(_, l)| l)
        .collect();
    if sources.is_empty() {
        return None;
    }
    let longest = sources.iter().map(|l| l.len()).max().unwrap_or(0);
    let mut seen = BTreeSet::new();
    let mut pool = Vec::new();
    'outer: for rank in 0..longest {
        for list in &sources {
            if let Some(cand) = list.get(rank)
                && seen.insert((cand.view, cand.stored.id))
            {
                pool.push(*cand);
                if pool.len() >= MAX_RESCORE_CANDIDATES {
                    break 'outer;
                }
            }
        }
    }
    Some(pool)
}

fn rescore<'a>(
    views: &[View<'a>],
    plan: &Plan<'_>,
    query: &Query,
    pool: &[Cand<'a>],
    budget: &mut Budget,
) -> Result<Vec<Cand<'a>>> {
    budget.spend(as_u64(pool.len()).saturating_mul(stage_dim(plan)))?;
    let mut top = TopK::new(keep_count(query, plan));
    for cand in pool {
        if !plan.members.contains(&cand.view) {
            continue;
        }
        let Some(view) = views.get(cand.view) else {
            continue;
        };
        if !passes(&query.filter, cand.stored, &view.eff.default_attrs) {
            continue;
        }
        let Some(value) = cand.stored.body.vectors.get(&plan.stage.space) else {
            continue;
        };
        if let Some(score) = full_score(plan, value, None) {
            top.push(Cand {
                key: to_nano(score),
                ..*cand
            });
        }
    }
    Ok(top.finish())
}

/// Display conversion only (never hashed or ordered on).
fn nano_to_f32(key: i64) -> f32 {
    // SECURITY: `i64` to `f64` is exact up to 2^53 and merely rounds beyond;
    // `f64` to `f32` saturates to infinity rather than wrapping.
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    let display = (key as f64 / NANO) as f32;
    display
}

fn rrf_term(weight_milli: u16, k: u16, rank: usize) -> i64 {
    let denominator = i64::from(k).saturating_add(i64::try_from(rank).unwrap_or(i64::MAX));
    i64::from(weight_milli)
        .saturating_mul(1_000_000_000)
        .checked_div(denominator.max(1))
        .unwrap_or(0)
}

struct Fused<'a> {
    key: i64,
    cand: Cand<'a>,
    stage_scores: Vec<(String, f32)>,
}

fn fuse<'a>(
    views: &[View<'a>],
    plans: &[Plan<'_>],
    lists: &[Vec<Cand<'a>>],
    query: &Query,
) -> Vec<Hit> {
    let mut table: BTreeMap<(usize, RecordId), Fused<'a>> = BTreeMap::new();
    for (plan, list) in plans.iter().zip(lists) {
        for (rank0, cand) in list.iter().enumerate() {
            let term = match query.fusion {
                Fusion::SingleStage => cand.key,
                Fusion::Rrf { k } => rrf_term(plan.stage.weight_milli, k, rank0.saturating_add(1)),
            };
            let entry = table
                .entry((cand.view, cand.stored.id))
                .or_insert_with(|| Fused {
                    key: 0,
                    cand: *cand,
                    stage_scores: Vec::new(),
                });
            entry.key = entry.key.saturating_add(term);
            entry
                .stage_scores
                .push((plan.stage.space.clone(), nano_to_f32(cand.key)));
        }
    }
    let mut fused: Vec<Fused<'a>> = table.into_values().collect();
    fused.sort_by(|a, b| {
        cand_order(
            &Cand {
                key: a.key,
                ..a.cand
            },
            &Cand {
                key: b.key,
                ..b.cand
            },
        )
    });
    let floor = query.min_score.map(|m| to_nano(f64::from(m)));
    fused
        .into_iter()
        .filter(|f| floor.is_none_or(|m| f.key >= m))
        .take(query.k)
        .filter_map(|f| {
            let view = views.get(f.cand.view)?;
            let mut attrs = view.eff.default_attrs.clone();
            attrs.extend(f.cand.stored.body.attrs.clone());
            Some(Hit {
                collection: view.path.clone(),
                key: f.cand.stored.body.key.clone(),
                id: f.cand.stored.id,
                score: nano_to_f32(f.key),
                rank_key: f.key,
                payload: f.cand.stored.body.payload,
                attrs,
                stage_scores: f.stage_scores,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::space::SpaceSpec;

    #[test]
    fn multi_vector_work_estimate_uses_the_space_row_ceiling() {
        let spec = SpaceSpec {
            name: "tok".into(),
            embedder: "e".into(),
            kind: SpaceKind::Multi {
                dim: 8,
                max_vecs: 64,
            },
        };
        let stage = Stage {
            space: "tok".into(),
            vector: VectorValue::Multi(vec![vec![0.0; 8]; 4]),
            weight_milli: 1000,
            coarse_dim: None,
            oversample: 1,
            embedder: None,
        };
        let plan = Plan {
            stage: &stage,
            spec,
            members: Vec::new(),
        };
        // 4 query rows x 8 dims x up to 64 document rows. The former estimate
        // assumed 8 document rows and so under-counted by a factor of 8.
        assert_eq!(stage_dim(&plan), 4 * 8 * 64);
    }

    #[test]
    fn to_nano_saturates_and_maps_non_finite_to_zero() {
        assert_eq!(to_nano(f64::NAN), 0);
        assert_eq!(to_nano(f64::INFINITY), 0);
        assert_eq!(to_nano(1.0), 1_000_000_000);
        assert_eq!(to_nano(1.0e300), 9_000_000_000_000_000_000);
        assert_eq!(to_nano(-1.0e300), -9_000_000_000_000_000_000);
    }
}
