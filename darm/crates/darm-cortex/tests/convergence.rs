//! Acceptance test 1: merge convergence in every order, with duplicates.

mod common;
use common::*;
use darm_core::NodeIdentity;
use darm_cortex::{Cortex, SignedDeltaBatch};

fn permutations(n: usize) -> Vec<Vec<usize>> {
    fn go(items: &mut Vec<usize>, k: usize, out: &mut Vec<Vec<usize>>) {
        if k == items.len() {
            out.push(items.clone());
            return;
        }
        for i in k..items.len() {
            items.swap(k, i);
            go(items, k + 1, out);
            items.swap(k, i);
        }
    }
    let mut out = Vec::new();
    go(&mut (0..n).collect(), 0, &mut out);
    out
}

fn origin_batches(idx: u8) -> Vec<SignedDeltaBatch> {
    let id = identity(idx);
    let c = cortex(id.node_id());
    let rep = Rep::all(1000);
    let mut script = Script::new(&format!("origin-{idx}"));
    for epoch in 0..4u32 {
        for _ in 0..40 {
            let (e, cause) = script.event(12);
            c.observe(&obs(id.node_id(), e, cause), &rep)
                .expect("observe");
        }
        if epoch < 3 {
            c.advance_epoch(0).expect("advance");
        }
    }
    c.export_local(3)
        .into_iter()
        .map(|b| SignedDeltaBatch::sign(&id, b).expect("sign"))
        .collect()
}

fn replica(batches: &[&SignedDeltaBatch]) -> (darm_core::Hash32, usize) {
    let me = NodeIdentity::from_secret_bytes(&[200; 32]);
    let r: Cortex = cortex(me.node_id());
    for _ in 0..3 {
        r.advance_epoch(0).expect("advance");
    }
    let rep = Rep::all(1000);
    for b in batches {
        r.merge(b, &rep).expect("merge");
    }
    let (snap, _) = r.advance_epoch(0).expect("advance");
    (snap.root(), snap.edge_count())
}

#[test]
fn every_merge_order_gives_the_same_root() {
    let all: Vec<SignedDeltaBatch> = (0..4u8).flat_map(origin_batches).collect();
    // 4 origins, each fits in one batch (<= 512 entries).
    assert_eq!(all.len(), 4);
    let refs: Vec<&SignedDeltaBatch> = all.iter().collect();
    let (want, edges) = replica(&refs);
    assert!(edges > 0, "script must create pathways");
    let perms = permutations(4);
    assert_eq!(perms.len(), 24);
    for p in &perms {
        let ordered: Vec<&SignedDeltaBatch> = p.iter().map(|&i| &all[i]).collect();
        assert_eq!(replica(&ordered).0, want, "order {p:?}");
        // duplicates and replays: every batch twice, interleaved
        let dup: Vec<&SignedDeltaBatch> = ordered
            .iter()
            .chain(ordered.iter().rev())
            .copied()
            .collect();
        assert_eq!(replica(&dup).0, want, "dup order {p:?}");
    }
    println!(
        "merge-order test: 24 permutations x 2 (with duplicates), {edges} live edges, same root"
    );
}

#[test]
fn merging_is_a_per_key_max_not_a_sum() {
    let all = origin_batches(1);
    let b = all.first().expect("batch");
    let once = replica(&[b]).0;
    let thrice = replica(&[b, b, b]).0;
    assert_eq!(once, thrice);
}
