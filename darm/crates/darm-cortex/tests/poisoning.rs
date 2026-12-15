//! Acceptance test 4: poisoning controls. Inflation attempts are bounded and
//! attributable; quarantine and rebuild restore the root.

mod common;
use common::*;
use darm_core::{Hash32, NodeId};
use darm_cortex::{
    AbuseLimits, Cause, Cortex, CortexError, DeltaBatch, DeltaEntry, LearnParams, Observation,
    SignedDeltaBatch, SignedObservation, Snapshot,
};

fn accepted_for(c: &Cortex, e: &darm_cortex::EdgeKey, who: &NodeId, epoch: u64) -> u32 {
    c.explain(e)
        .unwrap()
        .iter()
        .filter(|x| &x.origin == who && x.epoch == epoch)
        .map(|x| x.accepted_milli)
        .sum()
}

#[test]
fn single_flooder_is_bounded_per_edge_and_per_epoch() {
    let abuse = AbuseLimits::default();
    let m = identity(5).node_id();
    let c = cortex(identity(0).node_id());
    let rep = Rep::all(1000);
    let hot = edge(1, 2);
    let mut limited = 0;
    for i in 0..20_000u32 {
        if let Err(CortexError::RateLimited) = c.observe(&obs(m, hot, cause(i)), &rep) {
            limited += 1;
        }
    }
    assert!(limited > 0, "flooder is told to slow down");
    let hot_accepted = accepted_for(&c, &hot, &m, 0);
    assert!(hot_accepted <= abuse.per_origin_edge_epoch_milli);
    assert_eq!(hot_accepted, abuse.per_origin_edge_epoch_milli);
    // spread over many edges: distinct-edge budget and per-origin epoch budget
    for i in 0..3000u32 {
        let _ = c.observe(&obs(m, edge(10 + i, 5000 + i), Cause::CoCited), &rep);
    }
    let total: u32 = (0..3000u32)
        .map(|i| accepted_for(&c, &edge(10 + i, 5000 + i), &m, 0))
        .sum::<u32>()
        + accepted_for(&c, &hot, &m, 0);
    assert!(total <= abuse.per_origin_epoch_milli, "{total}");
    assert!(c.edge_count() <= 1 + 3 * abuse.per_origin_edges_per_epoch as usize);
    let (s, _) = c.advance_epoch(0).unwrap();
    assert!(s.weight(&hot).0 <= abuse.per_origin_edge_epoch_milli);
    println!(
        "flooder: 20000 events on one edge -> accepted {hot_accepted} milli (cap {}); then 3000 more edges -> total accepted {total} (cap {})",
        abuse.per_origin_edge_epoch_milli, abuse.per_origin_epoch_milli
    );
}

#[test]
fn sybils_below_the_reputation_floor_change_nothing() {
    let c = cortex(identity(0).node_id());
    let honest = identity(1).node_id();
    let rep_ok = Rep::all(1000);
    let (clean, _) = {
        let c2 = cortex(identity(0).node_id());
        c2.observe(&obs(honest, edge(1, 2), Cause::CoCited), &rep_ok)
            .unwrap();
        c2.advance_epoch(0).unwrap()
    };
    let mut rep = Rep::all(299);
    rep.map.insert(honest, 1000);
    c.observe(&obs(honest, edge(1, 2), Cause::CoCited), &rep)
        .unwrap();
    for i in 0..1000u32 {
        let sybil = identity(10 + (i % 200) as u8).node_id();
        for k in 0..5 {
            let r = c.observe(&obs(sybil, edge(1, 2), cause(k)), &rep);
            assert!(matches!(r, Err(CortexError::Rejected(_))));
        }
    }
    let (s, _) = c.advance_epoch(0).unwrap();
    assert_eq!(
        s.root(),
        clean.root(),
        "sub-floor identities have zero effect"
    );
}

#[test]
fn many_admitted_sybils_are_capped_by_the_all_origin_edge_budget() {
    let abuse = AbuseLimits::default();
    let c = cortex(identity(0).node_id());
    let rep = Rep::all(400);
    let hot = edge(7, 8);
    for o in 0..200u32 {
        let who = identity(20 + (o % 200) as u8).node_id();
        for k in 0..30 {
            let _ = c.observe(&obs(who, hot, cause(k)), &rep);
        }
    }
    let (s, _) = c.advance_epoch(0).unwrap();
    // one epoch of input from 200 admitted origins: bounded by the edge budget
    assert!(
        s.weight(&hot).0 <= abuse.per_edge_epoch_milli,
        "{}",
        s.weight(&hot).0
    );
    let total: u32 = c
        .explain(&hot)
        .unwrap()
        .iter()
        .map(|x| x.accepted_milli)
        .sum();
    assert!(total <= abuse.per_edge_epoch_milli);
    println!(
        "200 admitted sybils on one edge -> accepted {total} milli (all-origin cap {})",
        abuse.per_edge_epoch_milli
    );
}

#[test]
fn quarantine_and_rebuild_restores_the_clean_root_and_attributes() {
    let honest = identity(1).node_id();
    let evil = identity(2).node_id();
    let rep = Rep::all(1000);
    let mk = |with_evil: bool| {
        let c = cortex(identity(0).node_id());
        let mut s = Script::new("honest");
        for _ in 0..60 {
            let (e, k) = s.event(8);
            c.observe(&obs(honest, e, k), &rep).unwrap();
        }
        if with_evil {
            let mut s = Script::new("evil");
            for _ in 0..60 {
                let (e, k) = s.event(8);
                c.observe(&obs(evil, e, k), &rep).unwrap();
            }
        }
        c
    };
    let dirty = mk(true);
    let clean = mk(false);
    let (d0, _) = dirty.advance_epoch(0).unwrap();
    let (c0, _) = clean.advance_epoch(0).unwrap();
    assert_ne!(d0.root(), c0.root(), "attacker moved the graph");
    // attributable: some edge lists the attacker among its contributions
    let e = d0
        .edges()
        .map(|(k, _)| *k)
        .find(|k| dirty.explain(k).unwrap().iter().any(|x| x.origin == evil));
    assert!(e.is_some());
    dirty.quarantine_and_rebuild(&evil).unwrap();
    let (d1, _) = (dirty.snapshot().unwrap(), ());
    let (c1, _) = clean.advance_epoch(0).unwrap();
    assert_eq!(d1.epoch(), c1.epoch());
    assert_eq!(
        d1.root(),
        c1.root(),
        "root equals the run without the attacker"
    );
    assert_eq!(
        d0.epoch() + 1,
        d1.epoch(),
        "history is not rewritten, a new epoch is built"
    );
    // the old snapshot is untouched
    assert_ne!(d0.root(), d1.root());
    // quarantined origin is barred from observing and from merging
    assert!(matches!(
        dirty.observe(&obs(evil, edge(1, 2), Cause::CoCited), &rep),
        Err(CortexError::Quarantined(_))
    ));
    assert!(
        dirty
            .explain(&e.unwrap())
            .unwrap()
            .iter()
            .all(|x| x.origin != evil)
    );
}

fn signed_batch(id: &darm_core::NodeIdentity, total: u32) -> SignedDeltaBatch {
    let batch = DeltaBatch {
        namespace: Hash32::ZERO,
        origin: id.node_id(),
        epoch: 0,
        entries: vec![DeltaEntry {
            edge: edge(1, 2),
            epoch: 0,
            cause: Cause::CoCited,
            total_milli: total,
        }],
    };
    SignedDeltaBatch::sign(id, batch).unwrap()
}

#[test]
fn forged_unsigned_or_inflated_peer_batches_are_bounded() {
    let abuse = AbuseLimits::default();
    let id = identity(3);
    let c = cortex(identity(0).node_id());
    let rep = Rep::all(1000);
    // tampered after signing
    let mut forged = signed_batch(&id, 100);
    forged.batch.entries[0].total_milli = 999;
    assert!(matches!(
        c.merge(&forged, &rep),
        Err(CortexError::Verification(_))
    ));
    // signed by another key but claiming this origin
    let mut other = signed_batch(&identity(4), 100);
    other.batch.origin = id.node_id();
    assert!(c.merge(&other, &rep).is_err());
    // low reputation: valid signature, still ignored
    assert!(c.merge(&signed_batch(&id, 100), &Rep::all(10)).is_err());
    assert_eq!(c.edge_count(), 0, "nothing merged from any rejected batch");
    // a huge claimed total is clamped to the per-origin-edge budget
    c.merge(&signed_batch(&id, 1_000_000), &rep).unwrap();
    assert!(accepted_for(&c, &edge(1, 2), &id.node_id(), 0) <= abuse.per_origin_edge_epoch_milli);
    // evidence: the batch digest is recorded for (origin, epoch)
    let ev = c.evidence(&id.node_id(), 0).unwrap();
    assert!(ev.contains(&signed_batch(&id, 1_000_000).digest()));
    // too far in the future
    let far = DeltaBatch {
        namespace: Hash32::ZERO,
        origin: id.node_id(),
        epoch: 50,
        entries: vec![],
    };
    let far = SignedDeltaBatch::sign(&id, far).unwrap();
    assert!(c.merge(&far, &rep).is_err());
}

#[test]
fn signed_observations_reject_replay_forgery_and_stale_epochs() {
    let id = identity(6);
    let c = cortex(identity(0).node_id());
    let rep = Rep::all(1000);
    let o = Observation {
        edge: edge(1, 2),
        cause: Cause::CoCited,
        author: id.node_id(),
    };
    let s = SignedObservation::sign(&id, Hash32::ZERO, o.clone(), 0).unwrap();
    c.observe_signed(&s, &rep).unwrap();
    assert!(matches!(
        c.observe_signed(&s, &rep),
        Err(CortexError::Rejected("replayed event"))
    ));
    let stale = SignedObservation::sign(&id, Hash32::ZERO, o.clone(), 7).unwrap();
    assert!(c.observe_signed(&stale, &rep).is_err());
    let mut forged = SignedObservation::sign(&id, Hash32::ZERO, o.clone(), 0).unwrap();
    forged.observation.cause = Cause::PositiveOutcome;
    assert!(c.observe_signed(&forged, &rep).is_err());
    assert!(SignedObservation::sign(&identity(7), Hash32::ZERO, o, 0).is_err());
    // the signed event is traceable: its digest is evidence for the counter
    assert!(c.evidence(&id.node_id(), 0).unwrap().contains(&s.digest()));
    let (snap, _): (std::sync::Arc<Snapshot>, _) = c.advance_epoch(0).unwrap();
    assert_eq!(
        snap.edge_count(),
        0,
        "one event is below the creation threshold"
    );
    let _ = LearnParams::default();
}

#[test]
fn records_signed_for_another_namespace_are_not_replayable() {
    let ns_a = Hash32::digest("test-ns", b"A");
    let ns_b = Hash32::digest("test-ns", b"B");
    let id = identity(6);
    let rep = Rep::all(1000);
    let a = cortex(identity(0).node_id()).with_namespace(ns_a);
    let b = cortex(identity(0).node_id()).with_namespace(ns_b);

    let o = Observation {
        edge: edge(1, 2),
        cause: Cause::CoCited,
        author: id.node_id(),
    };
    let signed = SignedObservation::sign(&id, ns_a, o, 0).unwrap();
    a.observe_signed(&signed, &rep).unwrap();
    assert_eq!(
        b.observe_signed(&signed, &rep),
        Err(CortexError::Rejected("namespace mismatch"))
    );
    // Relabelling the namespace breaks the signature instead.
    let mut relabelled = signed.clone();
    relabelled.namespace = ns_b;
    assert!(matches!(
        b.observe_signed(&relabelled, &rep),
        Err(CortexError::Verification(_))
    ));

    let batch = DeltaBatch {
        namespace: ns_a,
        origin: id.node_id(),
        epoch: 0,
        entries: vec![DeltaEntry {
            edge: edge(1, 2),
            epoch: 0,
            cause: Cause::CoCited,
            total_milli: 100,
        }],
    };
    let sb = SignedDeltaBatch::sign(&id, batch).unwrap();
    a.merge(&sb, &rep).unwrap();
    assert_eq!(
        b.merge(&sb, &rep),
        Err(CortexError::Rejected("namespace mismatch"))
    );
    let mut relabelled = sb.clone();
    relabelled.batch.namespace = ns_b;
    assert!(matches!(
        b.merge(&relabelled, &rep),
        Err(CortexError::Verification(_))
    ));
    assert_eq!(b.edge_count(), 0);
    // export_local stamps the cortex's own namespace.
    assert!(a.export_local(0).iter().all(|x| x.namespace == ns_a));
}
