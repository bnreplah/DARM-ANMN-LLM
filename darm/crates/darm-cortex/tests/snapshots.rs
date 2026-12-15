//! Acceptance tests 5 to 8: epoch snapshot reproducibility, `PathwaySource`
//! contract, chains and checkpoints end to end, no wall clock, bounds.

mod common;
use common::*;
use darm_context::{PathwaySource, SegmentId};
use darm_core::{Hash32, NodeIdentity};
use darm_cortex::{
    AbuseLimits, Cortex, CortexError, DeltaBatch, LearnParams, SegmentChain, WindowItem,
    WorkingWindow, named_root,
};
use std::collections::BTreeMap;

fn feed(c: &Cortex, who: darm_core::NodeId, seed: &str, n: usize) {
    let rep = Rep::all(1000);
    let mut s = Script::new(seed);
    for _ in 0..n {
        let (e, k) = s.event(10);
        let _ = c.observe(&obs(who, e, k), &rep);
    }
}

#[test]
fn pinned_epoch_is_reproducible_and_unchanged_by_later_epochs() {
    let who = identity(1).node_id();
    let a = cortex(identity(0).node_id()).with_retention(4);
    let b = cortex(identity(9).node_id());
    for epoch in 0..3 {
        feed(&a, who, &format!("e{epoch}"), 60);
        feed(&b, who, &format!("e{epoch}"), 60);
        let (sa, _) = a.advance_epoch(111).unwrap();
        let (sb, _) = b.advance_epoch(222).unwrap();
        // same inputs on two nodes: identical bytes, whatever the timestamps
        assert_eq!(sa.canonical_bytes(), sb.canonical_bytes());
        assert_ne!(sa.created_at_ms(), sb.created_at_ms());
    }
    let pinned = a.snapshot().unwrap();
    let bytes = pinned.canonical_bytes();
    let segs: Vec<SegmentId> = (0..10).map(|i| SegmentId(gnode(i).id)).collect();
    let before: Vec<_> = segs.iter().map(|s| pinned.neighbours(s, 100)).collect();
    feed(&a, who, "later", 200);
    let (next, _) = a.advance_epoch(0).unwrap();
    assert_eq!(next.epoch(), pinned.epoch() + 1);
    assert_ne!(
        next.root(),
        pinned.root(),
        "learning continues in the next epoch"
    );
    assert_eq!(pinned.canonical_bytes(), bytes, "pinned epoch is immutable");
    let after: Vec<_> = segs.iter().map(|s| pinned.neighbours(s, 100)).collect();
    assert_eq!(before, after);
    let again = a.snapshot_at(pinned.epoch()).unwrap();
    assert_eq!(again.canonical_bytes(), bytes);
    // retention: only the last 4 epochs are kept
    for _ in 0..6 {
        a.advance_epoch(0).unwrap();
    }
    assert!(a.snapshot_at(pinned.epoch()).is_none());
    assert!(a.snapshot_at(a.snapshot().unwrap().epoch()).is_some());
}

#[test]
fn pathway_source_orders_by_weight_desc_then_id_asc() {
    let who = identity(1).node_id();
    let c = cortex(identity(0).node_id());
    let rep = Rep::all(1000);
    // hub 0 linked to 1..=6; edges 1,2 equal weight, 3 heavier, others lighter
    for (n, events) in [(1u32, 3), (2, 3), (3, 5), (4, 2), (5, 2), (6, 4)] {
        for i in 0..events {
            c.observe(&obs(who, edge(0, n), cause(i)), &rep).unwrap();
        }
    }
    let (s, _) = c.advance_epoch(0).unwrap();
    let hub = SegmentId(gnode(0).id);
    let all = PathwaySource::neighbours(&*s, &hub, 100);
    assert!(all.len() >= 4);
    for w in all.windows(2) {
        assert!(
            w[0].1 > w[1].1 || (w[0].1 == w[1].1 && w[0].0 < w[1].0),
            "{w:?}"
        );
    }
    assert_eq!(PathwaySource::neighbours(&*s, &hub, 2), all[..2].to_vec());
    assert_eq!(PathwaySource::root(&*s), s.root());
    assert_eq!(PathwaySource::epoch(&*s), s.epoch());
    assert!(PathwaySource::neighbours(&*s, &SegmentId(Hash32::ZERO), 5).is_empty());
}

#[test]
fn tiers_commit_to_each_other_end_to_end() {
    // tier 0 -> tier 1: evicted window items are archived on a chain
    let mut w = WorkingWindow::new(10);
    let mut chain = SegmentChain::default();
    let mut links = Vec::new();
    for i in 0..6u64 {
        let ev = w
            .push(WindowItem {
                at_ms: i,
                tokens: 4,
                text: format!("turn {i}"),
            })
            .unwrap();
        for item in ev {
            let seg = Hash32::digest("seg", item.text.as_bytes());
            let blob = Hash32::digest("blob", item.text.as_bytes());
            links.push(chain.append(seg, blob, item.at_ms).unwrap());
        }
    }
    assert!(!links.is_empty());
    assert_eq!(SegmentChain::verify(&links).unwrap(), chain.head());
    // tier 2 + 3: checkpoint over graph, chains and vectors
    let who = identity(1).node_id();
    let c = cortex(identity(0).node_id());
    assert!(
        c.checkpoint(Hash32::ZERO, Hash32::ZERO).is_none(),
        "no snapshot yet"
    );
    feed(&c, who, "x", 120);
    c.advance_epoch(0).unwrap();
    let mut heads = BTreeMap::new();
    heads.insert("session-1".to_string(), chain.head());
    let chains_root = named_root("cortex-chains", &heads).unwrap();
    let vectors_root = named_root("cortex-vectors", &BTreeMap::new()).unwrap();
    let cp = c.checkpoint(chains_root, vectors_root).unwrap();
    let r1 = cp.root();
    // the chain grows -> chains_root -> checkpoint root changes
    chain.append(Hash32::ZERO, Hash32::ZERO, 99).unwrap();
    heads.insert("session-1".to_string(), chain.head());
    let cp2 = c
        .checkpoint(named_root("cortex-chains", &heads).unwrap(), vectors_root)
        .unwrap();
    assert_ne!(cp2.root(), r1);
    assert_eq!(cp.graph_root, c.snapshot().unwrap().promoted_root());
}

#[test]
fn no_wall_clock_or_randomness_in_library_sources() {
    for (name, src) in [
        ("chain", include_str!("../src/chain.rs")),
        ("checkpoint", include_str!("../src/checkpoint.rs")),
        ("delta", include_str!("../src/delta.rs")),
        ("graph", include_str!("../src/graph.rs")),
        ("policy", include_str!("../src/policy.rs")),
        ("snapshot", include_str!("../src/snapshot.rs")),
        ("window", include_str!("../src/window.rs")),
    ] {
        let code = src.split("#[cfg(test)]").next().unwrap_or(src);
        for banned in [
            "SystemTime",
            "Instant",
            "getrandom",
            "rand::",
            "unsafe ",
            ".unwrap()",
            ".expect(",
        ] {
            assert!(!code.contains(banned), "{name}: {banned}");
        }
    }
}

#[test]
fn caps_return_limit_errors_and_bad_params_fail_closed() {
    let who = identity(1).node_id();
    let rep = Rep::all(1000);
    let abuse = AbuseLimits {
        max_edges_total: 3,
        ..AbuseLimits::default()
    };
    let c = Cortex::try_new(identity(0).node_id(), LearnParams::default(), abuse).unwrap();
    for i in 0..3 {
        c.observe(&obs(who, edge(100 + i, 200 + i), cause(0)), &rep)
            .unwrap();
    }
    assert_eq!(
        c.observe(&obs(who, edge(1, 2), cause(0)), &rep),
        Err(CortexError::LimitExceeded("edges"))
    );
    assert_eq!(c.edge_count(), 3);
    // existing edges can still be reinforced at the cap
    c.observe(&obs(who, edge(100, 200), cause(1)), &rep)
        .unwrap();

    let abuse = AbuseLimits {
        max_nodes_total: 5,
        ..AbuseLimits::default()
    };
    let c = Cortex::try_new(identity(0).node_id(), LearnParams::default(), abuse).unwrap();
    c.observe(&obs(who, edge(1, 2), cause(0)), &rep).unwrap();
    c.observe(&obs(who, edge(3, 4), cause(0)), &rep).unwrap();
    assert_eq!(
        c.observe(&obs(who, edge(5, 6), cause(0)), &rep),
        Err(CortexError::LimitExceeded("nodes"))
    );
    assert!(c.node_count() <= 5);

    // per-origin distinct-key budget -> RateLimited
    let abuse = AbuseLimits {
        per_origin_edges_per_epoch: 2,
        ..AbuseLimits::default()
    };
    let c = Cortex::try_new(identity(0).node_id(), LearnParams::default(), abuse).unwrap();
    let mut seen = 0;
    for i in 0..50 {
        if c.observe(&obs(who, edge(i, 1000 + i), cause(0)), &rep) == Err(CortexError::RateLimited)
        {
            seen += 1;
        }
    }
    assert_eq!(seen, 50 - 6);

    // invalid parameters
    let bad = LearnParams {
        decay_per_epoch_1024: 2000,
        ..LearnParams::default()
    };
    assert!(Cortex::try_new(identity(0).node_id(), bad, AbuseLimits::default()).is_err());
    let closed = Cortex::new(identity(0).node_id(), bad, AbuseLimits::default());
    assert!(matches!(
        closed.observe(&obs(who, edge(1, 2), cause(0)), &rep),
        Err(CortexError::Rejected(_))
    ));
    assert!(closed.advance_epoch(0).is_err());
    // self loops and non-canonical edges
    assert!(darm_cortex::EdgeKey::new(gnode(1), gnode(1)).is_err());
    let e = edge(1, 2);
    let flipped = darm_cortex::EdgeKey { a: e.b, b: e.a };
    let c = cortex(identity(0).node_id());
    assert!(c.observe(&obs(who, flipped, cause(0)), &rep).is_err());
}

#[test]
fn old_epochs_are_garbage_collected_after_the_horizon() {
    let who = identity(1).node_id();
    let c = cortex(identity(0).node_id());
    feed(&c, who, "gc", 50);
    assert!(c.edge_count() > 0);
    for _ in 0..(c.horizon() + 2) {
        c.advance_epoch(0).unwrap();
    }
    assert_eq!(
        c.edge_count(),
        0,
        "counters past the horizon contribute 0 and are dropped"
    );
    assert_eq!(c.node_count(), 0);
    assert_eq!(c.snapshot().unwrap().edge_count(), 0);
    assert_eq!(c.snapshot().unwrap().root(), empty_root());
}

#[test]
fn old_batches_after_gc_do_not_resurrect_weight() {
    let id = NodeIdentity::from_secret_bytes(&[42; 32]);
    let src = cortex(id.node_id());
    feed(&src, id.node_id(), "old", 80);
    let batches: Vec<DeltaBatch> = src.export_local(0);
    let signed: Vec<_> = batches
        .into_iter()
        .map(|b| darm_cortex::SignedDeltaBatch::sign(&id, b).unwrap())
        .collect();
    let dst = cortex(identity(0).node_id());
    for _ in 0..(dst.horizon() + 5) {
        dst.advance_epoch(0).unwrap();
    }
    let rep = Rep::all(1000);
    for b in &signed {
        dst.merge(b, &rep).unwrap();
    }
    assert_eq!(dst.edge_count(), 0, "stale entries are skipped, not stored");
}
