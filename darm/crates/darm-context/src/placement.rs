//! Integer-only weighted rendezvous hashing (identical on every platform).
//!
//! Each node gets a score for an id and the `replicas` highest scores hold
//! it. The score follows weighted rendezvous hashing, `w / -ln(u)` with `u`
//! uniform in (0, 1], so a node with weight class `w` wins about `w / sum(w)`
//! of the ids. It is computed with a fixed-point `log2` (Q32, bit-by-bit
//! squaring) and 128-bit integer division: no floats, no libm, no platform
//! dependence. When a node joins or leaves only the ids it wins or held move.

use crate::reference::ContextId;
use darm_core::{Hash32, NodeId};
use std::collections::BTreeMap;

/// At most this many distinct nodes are considered (lowest `NodeId`s first).
pub const MAX_PLACEMENT_NODES: usize = 4096;
/// At most this many holders are returned.
pub const MAX_REPLICAS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacementNode {
    pub node: NodeId,
    /// 1..=8
    pub weight_class: u8,
}

/// `-ln(u) / ln(2)` for `u = value / 2^64`, as Q32 fixed point, `value > 0`.
fn neg_log2_q32(value: u64) -> u64 {
    let value = value.max(1);
    let leading = value.leading_zeros();
    let int_part = u64::from(63 - leading);
    // Mantissa in [1, 2) as Q63: top bit set.
    let mut mantissa: u128 = u128::from(value << leading);
    let mut frac: u64 = 0;
    for _ in 0..32 {
        mantissa = (mantissa * mantissa) >> 63;
        frac <<= 1;
        if mantissa >= (2u128 << 63) {
            mantissa >>= 1;
            frac |= 1;
        }
    }
    // log2(value / 2^64) = int_part + frac/2^32 - 64, so its negation is:
    ((64 - int_part) << 32) - frac
}

fn rendezvous_score(id: &ContextId, node: &PlacementNode) -> u128 {
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(id.0.as_bytes());
    data[32..].copy_from_slice(node.node.as_bytes());
    let digest = Hash32::digest("ctx-placement", &data);
    let mut head = [0u8; 8];
    head.copy_from_slice(&digest.as_bytes()[..8]);
    let cost = neg_log2_q32(u64::from_be_bytes(head)).max(1);
    let weight = u128::from(node.weight_class.clamp(1, 8));
    (weight << 96) / u128::from(cost)
}

/// Top `replicas` (at most 5) holders. `nodes` may be unsorted or contain
/// duplicates (a duplicated node keeps its highest weight class).
///
/// Threat model: `nodes` comes from the plugin's peer list and is treated as
/// untrusted in size only: at most [`MAX_PLACEMENT_NODES`] distinct nodes are
/// scored. The result depends only on the SET of nodes (never on input order),
/// ties break by ascending `NodeId`, and nothing panics.
pub fn holders(id: &ContextId, nodes: &[PlacementNode], replicas: usize) -> Vec<NodeId> {
    let replicas = replicas.min(MAX_REPLICAS);
    if replicas == 0 {
        return Vec::new();
    }
    let mut unique: BTreeMap<NodeId, u8> = BTreeMap::new();
    for node in nodes {
        let class = node.weight_class.clamp(1, 8);
        let slot = unique.entry(node.node).or_insert(class);
        *slot = (*slot).max(class);
    }
    let mut scored: Vec<(u128, NodeId)> = unique
        .into_iter()
        .take(MAX_PLACEMENT_NODES)
        .map(|(node, weight_class)| {
            let n = PlacementNode { node, weight_class };
            (rendezvous_score(id, &n), node)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(replicas).map(|(_, n)| n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(i: u32, w: u8) -> PlacementNode {
        let mut raw = [0u8; 32];
        raw[..4].copy_from_slice(&i.to_be_bytes());
        raw[4] = 0xA5;
        PlacementNode {
            node: NodeId(raw),
            weight_class: w,
        }
    }

    fn id(i: u64) -> ContextId {
        ContextId(Hash32::digest("test-id", &i.to_be_bytes()))
    }

    #[test]
    fn log_is_monotone_and_exact_on_powers_of_two() {
        assert_eq!(neg_log2_q32(1u64 << 63), 1u64 << 32);
        assert_eq!(neg_log2_q32(1u64 << 62), 2u64 << 32);
        assert_eq!(neg_log2_q32(1), 64u64 << 32);
        assert_eq!(neg_log2_q32(0), 64u64 << 32);
        let mut x = u64::MAX;
        let mut previous = neg_log2_q32(x);
        for _ in 0..500 {
            x -= x / 5 + 1;
            let now = neg_log2_q32(x);
            assert!(now >= previous, "monotone at {x}");
            previous = now;
        }
        // 0.75 -> -log2(0.75) = 0.415037...
        let q = neg_log2_q32(u64::MAX / 4 * 3);
        let approx = q as f64 / (1u64 << 32) as f64;
        assert!((approx - 0.415_037).abs() < 1e-4, "{approx}");
    }

    #[test]
    fn deterministic_across_order_and_duplicates() {
        let nodes: Vec<PlacementNode> = (0..20).map(|i| node(i, 1 + (i % 8) as u8)).collect();
        for n in 0..50 {
            let want = holders(&id(n), &nodes, 3);
            assert_eq!(want.len(), 3);
            let mut shuffled = nodes.clone();
            shuffled.reverse();
            shuffled.rotate_left(7);
            let mut dup = shuffled.clone();
            dup.extend(nodes.iter().copied());
            dup.push(PlacementNode {
                weight_class: 1,
                ..nodes[3]
            });
            assert_eq!(holders(&id(n), &shuffled, 3), want);
            assert_eq!(holders(&id(n), &dup, 3), want);
            let distinct: std::collections::BTreeSet<_> = want.iter().collect();
            assert_eq!(distinct.len(), 3);
        }
    }

    #[test]
    fn edge_cases_never_panic() {
        assert!(holders(&id(0), &[], 3).is_empty());
        assert!(holders(&id(0), &[node(1, 1)], 0).is_empty());
        assert_eq!(holders(&id(0), &[node(1, 1)], 5).len(), 1);
        assert_eq!(holders(&id(0), &[node(1, 0), node(2, 255)], 99).len(), 2);
        let many: Vec<PlacementNode> = (0..10_000).map(|i| node(i, 3)).collect();
        assert_eq!(holders(&id(1), &many, 5).len(), 5);
    }

    #[test]
    fn adding_a_node_moves_few_ids() {
        const N: u32 = 20;
        const R: usize = 3;
        const IDS: u64 = 4000;
        let before: Vec<PlacementNode> = (0..N).map(|i| node(i, 4)).collect();
        let mut after = before.clone();
        after.push(node(N, 4));
        let (mut changed_sets, mut moved_slots) = (0u64, 0u64);
        for n in 0..IDS {
            let a = holders(&id(n), &before, R);
            let b = holders(&id(n), &after, R);
            if a != b {
                changed_sets += 1;
            }
            moved_slots += b.iter().filter(|h| !a.contains(h)).count() as u64;
        }
        let frac = changed_sets as f64 / IDS as f64;
        let bound = 2.0 * R as f64 / f64::from(N);
        println!(
            "MEASURED placement: N={N} R={R} ids={IDS}: ids whose holder set changed = {changed_sets} ({frac:.3}); bound 2R/N = {bound:.3}; replica slots moved = {moved_slots}"
        );
        assert!(frac < bound, "{frac} >= {bound}");
        // every move is TO the new node (rendezvous property), never between old nodes
        for n in 0..IDS {
            let a = holders(&id(n), &before, R);
            let b = holders(&id(n), &after, R);
            for h in &b {
                assert!(a.contains(h) || *h == after[N as usize].node);
            }
        }
    }

    #[test]
    fn weights_bias_the_winner_proportionally() {
        let nodes = vec![node(1, 1), node(2, 1), node(3, 4), node(4, 2)];
        let mut wins = BTreeMap::new();
        const IDS: u64 = 8000;
        for n in 0..IDS {
            let top = holders(&id(n), &nodes, 1);
            *wins.entry(top[0]).or_insert(0u64) += 1;
        }
        let share = |i: u32| *wins.get(&node(i, 1).node).unwrap_or(&0) as f64 / IDS as f64;
        println!(
            "MEASURED placement weight shares (weights 1,1,4,2; expected .125,.125,.5,.25): {:.3} {:.3} {:.3} {:.3}",
            share(1),
            share(2),
            share(3),
            share(4)
        );
        assert!(share(3) > share(4) && share(4) > share(1));
        assert!((share(3) - 0.5).abs() < 0.05);
        assert!((share(1) - 0.125).abs() < 0.04);
    }

    #[test]
    fn removing_a_node_only_reassigns_its_ids() {
        let before: Vec<PlacementNode> = (0..15).map(|i| node(i, 2)).collect();
        let gone = before[6].node;
        let after: Vec<PlacementNode> = before.iter().copied().filter(|n| n.node != gone).collect();
        for n in 0..1000 {
            let a = holders(&id(n), &before, 3);
            let b = holders(&id(n), &after, 3);
            if !a.contains(&gone) {
                assert_eq!(a, b);
            }
        }
    }
}
