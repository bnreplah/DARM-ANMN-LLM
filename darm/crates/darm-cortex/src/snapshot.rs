//! Immutable epoch snapshots and the pure function that builds them.
//!
//! `build` maps (merged counters, epoch number, parameters) to a snapshot with
//! no clock, no randomness and no dependence on thread interleaving: raw
//! counters are sorted, caps are applied in ascending key order, and every
//! sum is integer. Caps are applied HERE (not at insert time) so the result
//! does not depend on the order in which events arrived.
//!
//! Threat model: the counters were already gated (signature, reputation,
//! per-key clamp, table caps) before they reach this module; this module is
//! the second, order-independent enforcement of the per-origin, per-edge and
//! per-epoch budgets and the only place weights are computed.
//!
//! Security contract: a [`Snapshot`] is immutable and `Send + Sync`; readers
//! need no lock. Public accessors are total (no panics) and bounded by the
//! snapshot size, which is bounded by the cortex table caps. `Debug` prints a
//! summary, never the edges.

use crate::delta::{Cause, EdgeKey, GraphNode, NodeKind, Weight};
use crate::policy::{AbuseLimits, LearnParams};
use darm_context::{PathwaySource, SegmentId};
use darm_core::canonical::Canonical;
use darm_core::{Hash32, NodeId, merkle};
use std::collections::BTreeMap;

/// One stored counter, as read from a shard.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RawCounter {
    pub origin: NodeId,
    pub epoch: u64,
    pub edge: EdgeKey,
    pub cause: Cause,
    pub raw: u32,
}

/// A counter after the budgets were applied (the audit view of a weight).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contribution {
    /// Node that supplied the counter.
    pub origin: NodeId,
    /// Counter epoch.
    pub epoch: u64,
    /// Counter cause.
    pub cause: Cause,
    /// What the origin's counter holds.
    pub raw_milli: u32,
    /// What survived the per-origin, per-edge and per-epoch budgets.
    pub accepted_milli: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EdgeInfo {
    weight: u32,
    promoted: bool,
}

/// Immutable view of the graph at one epoch.
pub struct Snapshot {
    epoch: u64,
    root: Hash32,
    promoted_root: Hash32,
    created_at_ms: u64,
    edges: BTreeMap<EdgeKey, EdgeInfo>,
    adjacency: BTreeMap<GraphNode, Vec<(GraphNode, u32)>>,
}

impl std::fmt::Debug for Snapshot {
    // SECURITY: summary only, so logging a snapshot cannot dump the graph.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snapshot")
            .field("epoch", &self.epoch)
            .field("root", &self.root)
            .field("edges", &self.edges.len())
            .finish()
    }
}

impl Snapshot {
    /// Epoch this snapshot was computed for.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Merkle root over canonical `(edge, weight)` leaves of every live edge,
    /// ascending. Recorded in the audit log with each query.
    pub fn root(&self) -> Hash32 {
        self.root
    }

    /// Merkle root over the promoted edges only: the value a checkpoint
    /// commits to as `graph_root`.
    pub fn promoted_root(&self) -> Hash32 {
        self.promoted_root
    }

    /// Caller-supplied time at which this snapshot was built (not hashed).
    pub fn created_at_ms(&self) -> u64 {
        self.created_at_ms
    }

    /// Weight of `edge` (zero when not live).
    pub fn weight(&self, edge: &EdgeKey) -> Weight {
        Weight(self.edges.get(edge).map_or(0, |i| i.weight))
    }

    /// True when `edge` is live and promoted.
    pub fn is_promoted(&self, edge: &EdgeKey) -> bool {
        self.edges.get(edge).is_some_and(|i| i.promoted)
    }

    /// Number of live edges.
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// Live edges and weights, ascending. Lazy; bounded by the edge count.
    pub fn edges(&self) -> impl Iterator<Item = (&EdgeKey, Weight)> {
        self.edges.iter().map(|(k, i)| (k, Weight(i.weight)))
    }

    /// Promoted edges, ascending.
    pub fn promoted(&self) -> impl Iterator<Item = &EdgeKey> {
        self.edges
            .iter()
            .filter(|(_, i)| i.promoted)
            .map(|(k, _)| k)
    }

    /// Neighbours of any node, ordered `(weight desc, id asc)`, at most `limit`
    /// (the result never exceeds the node's degree, so a huge `limit` is safe).
    pub fn neighbours_of(&self, node: &GraphNode, limit: usize) -> Vec<(GraphNode, u32)> {
        self.adjacency
            .get(node)
            .map(|v| v.iter().take(limit).copied().collect())
            .unwrap_or_default()
    }

    /// Canonical bytes of the whole snapshot (epoch, root, every leaf with its
    /// promoted flag); equal bytes means equal snapshots.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut c = Canonical::new("cortex-snapshot");
        c.u64(self.epoch)
            .fixed32(self.root.as_bytes())
            .u32(u32::try_from(self.edges.len()).unwrap_or(u32::MAX));
        for (k, i) in &self.edges {
            k.encode(&mut c);
            c.u32(i.weight).bool(i.promoted);
        }
        c.finish()
    }

    pub(crate) fn edge_map(&self) -> &BTreeMap<EdgeKey, EdgeInfo> {
        &self.edges
    }
}

impl EdgeInfo {
    pub(crate) fn weight(&self) -> u32 {
        self.weight
    }

    pub(crate) fn promoted(&self) -> bool {
        self.promoted
    }
}

impl PathwaySource for Snapshot {
    fn epoch(&self) -> u64 {
        self.epoch
    }

    fn root(&self) -> Hash32 {
        self.root
    }

    fn neighbours(&self, segment: &SegmentId, limit: usize) -> Vec<(SegmentId, u32)> {
        let node = GraphNode {
            kind: NodeKind::Segment,
            id: segment.0,
        };
        self.adjacency
            .get(&node)
            .map(|v| {
                v.iter()
                    .filter(|(n, _)| n.kind == NodeKind::Segment)
                    .take(limit)
                    .map(|(n, w)| (SegmentId(n.id), *w))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A raw counter with its accepted amount.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Accepted {
    pub raw: RawCounter,
    pub accepted: u32,
}

/// Apply the budgets. Stage 1 per `(origin, epoch)` in ascending
/// `(edge, cause)` order: at most `per_origin_edges_per_epoch` distinct edges,
/// `per_origin_epoch_milli` in total, `per_origin_edge_epoch_milli` per edge.
/// Stage 2 per `(edge, epoch)` in ascending origin order:
/// `per_edge_epoch_milli` across all origins.
pub(crate) fn apply_budgets(mut raws: Vec<RawCounter>, abuse: &AbuseLimits) -> Vec<Accepted> {
    raws.sort_by_key(|r| (r.origin, r.epoch, r.edge, r.cause));
    let mut out: Vec<Accepted> = Vec::with_capacity(raws.len());
    let mut group: Option<(NodeId, u64)> = None;
    let (mut remaining, mut distinct) = (0u32, 0u32);
    let mut edge: Option<EdgeKey> = None;
    let mut edge_remaining = 0u32;
    for r in raws {
        if group != Some((r.origin, r.epoch)) {
            group = Some((r.origin, r.epoch));
            remaining = abuse.per_origin_epoch_milli;
            distinct = 0;
            edge = None;
        }
        if edge != Some(r.edge) {
            edge = Some(r.edge);
            distinct = distinct.saturating_add(1);
            edge_remaining = abuse.per_origin_edge_epoch_milli;
        }
        let accepted = if distinct > abuse.per_origin_edges_per_epoch {
            0
        } else {
            r.raw.min(remaining).min(edge_remaining)
        };
        remaining = remaining.saturating_sub(accepted);
        edge_remaining = edge_remaining.saturating_sub(accepted);
        out.push(Accepted { raw: r, accepted });
    }
    out.sort_by_key(|a| (a.raw.edge, a.raw.epoch, a.raw.origin, a.raw.cause));
    let mut key: Option<(EdgeKey, u64)> = None;
    let mut rem = 0u32;
    for a in &mut out {
        if key != Some((a.raw.edge, a.raw.epoch)) {
            key = Some((a.raw.edge, a.raw.epoch));
            rem = abuse.per_edge_epoch_milli;
        }
        a.accepted = a.accepted.min(rem);
        rem = rem.saturating_sub(a.accepted);
    }
    out
}

/// Per-epoch aggregate for one edge.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EpochAgg {
    epoch: u64,
    sum: u64,
    keys: u32,
}

fn aggregate(accepted: &[Accepted]) -> BTreeMap<EdgeKey, Vec<EpochAgg>> {
    let mut map: BTreeMap<EdgeKey, Vec<EpochAgg>> = BTreeMap::new();
    for a in accepted.iter().filter(|a| a.accepted > 0) {
        let list = map.entry(a.raw.edge).or_default();
        match list.last_mut() {
            Some(last) if last.epoch == a.raw.epoch => {
                last.sum = last.sum.saturating_add(u64::from(a.accepted));
                last.keys = last.keys.saturating_add(1);
            }
            _ => list.push(EpochAgg {
                epoch: a.raw.epoch,
                sum: u64::from(a.accepted),
                keys: 1,
            }),
        }
    }
    map
}

/// Parameters and the decay table needed to evaluate weights.
pub(crate) struct Rules<'a> {
    pub learn: &'a LearnParams,
    pub decay: &'a [u64],
}

impl Rules<'_> {
    fn horizon(&self) -> u64 {
        u64::try_from(self.decay.len()).unwrap_or(u64::MAX)
    }

    /// Weight of an edge at epoch `e`: per-epoch sums decayed by the Q32
    /// table, added in ascending epoch order, saturating at the cap.
    pub(crate) fn weight_at(&self, aggs: &[EpochAgg], e: u64) -> u32 {
        let mut total: u64 = 0;
        for a in aggs.iter().filter(|a| a.epoch <= e) {
            let age = usize::try_from(e.saturating_sub(a.epoch)).unwrap_or(usize::MAX);
            let f = self.decay.get(age).copied().unwrap_or(0);
            total = total.saturating_add((a.sum.saturating_mul(f)) >> 32);
        }
        Weight::saturating(total).0
    }

    /// Epochs at which the creation rule held (enough events from at least
    /// two distinct counters inside the window).
    fn creations(&self, aggs: &[EpochAgg]) -> Vec<u64> {
        let window = u64::from(self.learn.window_epochs);
        let need = u64::from(self.learn.create_threshold);
        let unit = u64::from(self.learn.reinforce_milli.max(1));
        let mut out = Vec::new();
        // SECURITY: `aggs` is strictly ascending by epoch, so a sliding window
        // with running sums is O(n); the former nested scan was O(n^2) per
        // edge while every shard lock was held.
        let (mut lo, mut sum, mut keys) = (0usize, 0u64, 0u64);
        for (hi, c) in aggs.iter().enumerate() {
            sum = sum.saturating_add(c.sum);
            keys = keys.saturating_add(u64::from(c.keys));
            while let Some(old) = aggs.get(lo) {
                if old.epoch.saturating_add(window) > c.epoch || lo >= hi {
                    break;
                }
                sum = sum.saturating_sub(old.sum);
                keys = keys.saturating_sub(u64::from(old.keys));
                lo = lo.saturating_add(1);
            }
            if sum / unit >= need && keys >= 2 {
                out.push(c.epoch);
            }
        }
        out
    }

    #[cfg(test)]
    fn creations_naive(&self, aggs: &[EpochAgg]) -> Vec<u64> {
        let window = u64::from(self.learn.window_epochs);
        let need = u64::from(self.learn.create_threshold);
        let unit = u64::from(self.learn.reinforce_milli.max(1));
        let mut out = Vec::new();
        for c in aggs {
            let (mut sum, mut keys) = (0u64, 0u64);
            for a in aggs {
                if a.epoch <= c.epoch && a.epoch.saturating_add(window) > c.epoch {
                    sum += a.sum;
                    keys += u64::from(a.keys);
                }
            }
            if sum / unit >= need && keys >= 2 {
                out.push(c.epoch);
            }
        }
        out
    }

    fn created_by(&self, creations: &[u64], e: u64) -> bool {
        creations
            .iter()
            .any(|&c| c <= e && e.saturating_sub(c) < self.horizon())
    }

    fn promoted_at(&self, aggs: &[EpochAgg], creations: &[u64], e: u64) -> bool {
        let need = u64::from(self.learn.promote_epochs);
        let Some(first) = e.checked_add(1).and_then(|n| n.checked_sub(need)) else {
            return false;
        };
        (first..=e).all(|x| {
            self.created_by(creations, x) && self.weight_at(aggs, x) >= self.learn.promote_milli
        })
    }
}

fn leaf(edge: &EdgeKey, weight: u32) -> Hash32 {
    let mut c = Canonical::new("cortex-edge");
    edge.encode(&mut c);
    c.u32(weight);
    Hash32::digest("cortex-edge", &c.finish())
}

/// Build the snapshot for `epoch` from accepted counters.
pub(crate) fn build(
    accepted: &[Accepted],
    epoch: u64,
    created_at_ms: u64,
    rules: &Rules<'_>,
) -> Snapshot {
    let mut edges = BTreeMap::new();
    for (edge, aggs) in aggregate(accepted) {
        let creations = rules.creations(&aggs);
        let w = rules.weight_at(&aggs, epoch);
        if !rules.created_by(&creations, epoch) || w < rules.learn.prune_floor_milli || w == 0 {
            continue;
        }
        let promoted = rules.promoted_at(&aggs, &creations, epoch);
        edges.insert(
            edge,
            EdgeInfo {
                weight: w,
                promoted,
            },
        );
    }
    finish(epoch, created_at_ms, edges)
}

fn finish(epoch: u64, created_at_ms: u64, edges: BTreeMap<EdgeKey, EdgeInfo>) -> Snapshot {
    let all: Vec<Hash32> = edges.iter().map(|(k, i)| leaf(k, i.weight)).collect();
    let prom: Vec<Hash32> = edges
        .iter()
        .filter(|(_, i)| i.promoted)
        .map(|(k, i)| leaf(k, i.weight))
        .collect();
    let mut adjacency: BTreeMap<GraphNode, Vec<(GraphNode, u32)>> = BTreeMap::new();
    for (k, i) in &edges {
        adjacency.entry(k.a).or_default().push((k.b, i.weight));
        adjacency.entry(k.b).or_default().push((k.a, i.weight));
    }
    for list in adjacency.values_mut() {
        list.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(&y.0)));
    }
    Snapshot {
        epoch,
        root: merkle::root(&all),
        promoted_root: merkle::root(&prom),
        created_at_ms,
        edges,
        adjacency,
    }
}

/// Audit view: how each counter behind `edge` contributes at `epoch`.
pub(crate) fn contributions(accepted: &[Accepted], edge: &EdgeKey) -> Vec<Contribution> {
    accepted
        .iter()
        .filter(|a| &a.raw.edge == edge)
        .map(|a| Contribution {
            origin: a.raw.origin,
            epoch: a.raw.epoch,
            cause: a.raw.cause,
            raw_milli: a.raw.raw,
            accepted_milli: a.accepted,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_window_creations_match_the_naive_scan() {
        let decay = [1u64 << 32];
        let mut seed = 12345u64;
        for window in [1u16, 2, 3, 8, 50] {
            let learn = LearnParams {
                window_epochs: window,
                create_threshold: 3,
                ..LearnParams::default()
            };
            let rules = Rules {
                learn: &learn,
                decay: &decay,
            };
            for _ in 0..200 {
                let mut epoch = 0u64;
                let mut aggs = Vec::new();
                for _ in 0..40 {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    epoch += 1 + (seed >> 60) % 4;
                    aggs.push(EpochAgg {
                        epoch,
                        sum: (seed >> 20) % 400,
                        keys: 1 + u32::try_from((seed >> 40) % 3).unwrap_or(0),
                    });
                }
                assert_eq!(rules.creations(&aggs), rules.creations_naive(&aggs));
            }
        }
    }
}
