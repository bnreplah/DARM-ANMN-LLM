//! Acceptance test 3: weight function, decay, create / prune / promote at the
//! exact thresholds. Expected values are computed here by an independent
//! integer recurrence, not by calling the library's table.

mod common;
use common::*;
use darm_cortex::{AbuseLimits, Cortex, LearnParams, Weight};

fn learn() -> LearnParams {
    LearnParams {
        create_threshold: 3,
        window_epochs: 8,
        reinforce_milli: 100,
        decay_per_epoch_1024: 1000,
        prune_floor_milli: 20,
        promote_milli: 300,
        promote_epochs: 2,
    }
}

/// Independent Q32 factor for age `k` with u128 arithmetic.
fn factor(k: u32) -> u128 {
    let mut f: u128 = 1 << 32;
    for _ in 0..k {
        f = (f * 1000) >> 10;
    }
    f
}

fn expect(events: &[(u32, u128)], at: u32) -> u128 {
    // (epoch, milli) pairs; per-epoch sum decayed once.
    events
        .iter()
        .filter(|(e, _)| *e <= at)
        .map(|(e, m)| (m * factor(at - e)) >> 32)
        .sum()
}

/// Advance with no new events until the edge is pruned, checking every epoch
/// against the independent recurrence. Returns the epoch it disappeared at.
fn decay_until_pruned(c: &Cortex, e: &darm_cortex::EdgeKey, ev: &[(u32, u128)]) -> u32 {
    let mut demoted_seen = false;
    for epoch in 4..400u32 {
        let (s, r) = c.advance_epoch(0).unwrap();
        let want = expect(ev, epoch);
        assert_eq!(u128::from(s.weight(e).0), if want >= 20 { want } else { 0 });
        let promoted_want = want >= 300 && expect(ev, epoch - 1) >= 300;
        assert_eq!(s.is_promoted(e), promoted_want, "epoch {epoch}");
        demoted_seen |= r.demoted == 1;
        if want < 20 {
            assert_eq!(r.pruned, 1, "pruned exactly when the weight drops below 20");
            assert!(demoted_seen, "demotion reported");
            assert!(expect(ev, epoch - 1) >= 20);
            return epoch;
        }
    }
    panic!("edge never pruned");
}

#[test]
fn decay_is_monotone_and_ends() {
    let c = cortex(identity(0).node_id());
    let mut prev = u64::MAX;
    let mut age = 0;
    while c.decay_factor_q32(age) > 0 {
        let f = c.decay_factor_q32(age);
        assert!(f < prev || age == 0);
        assert_eq!(u128::from(f), factor(u32::try_from(age).unwrap()));
        prev = f;
        age += 1;
    }
    assert_eq!(age, c.horizon());
    assert_eq!(c.decay_factor_q32(age + 1000), 0);
}

#[test]
fn create_reinforce_promote_at_exact_thresholds() {
    let a = identity(1).node_id();
    let c = Cortex::try_new(identity(0).node_id(), learn(), AbuseLimits::default()).unwrap();
    let rep = Rep::all(1000);
    let e = edge(1, 2);
    // epoch 0: two events of one cause: 200 milli, one counter, not enough.
    for _ in 0..2 {
        c.observe(&obs(a, e, cause(0)), &rep).unwrap();
    }
    let (s0, r0) = c.advance_epoch(0).unwrap();
    assert_eq!(
        s0.weight(&e),
        Weight(0),
        "2 events and 1 counter: not created"
    );
    assert_eq!(r0.created, 0);
    // epoch 1: a third event from a second counter: created at threshold.
    c.observe(&obs(a, e, cause(1)), &rep).unwrap();
    let (s1, r1) = c.advance_epoch(0).unwrap();
    let w1 = expect(&[(0, 200), (1, 100)], 1);
    assert_eq!(w1, 295);
    assert_eq!(u128::from(s1.weight(&e).0), w1);
    assert_eq!(r1.created, 1);
    assert!(!s1.is_promoted(&e));
    // epoch 2: another event: 387, but epoch 1 was 295 < 300: not yet promoted.
    c.observe(&obs(a, e, cause(2)), &rep).unwrap();
    let (s2, _) = c.advance_epoch(0).unwrap();
    let ev = [(0, 200), (1, 100), (2, 100)];
    assert_eq!(u128::from(s2.weight(&e).0), expect(&ev, 2));
    assert!(expect(&ev, 2) >= 300);
    assert!(!s2.is_promoted(&e), "needs 2 consecutive epochs >= 300");
    // epoch 3, no new events: still >= 300 for the 2nd epoch in a row.
    let (s3, r3) = c.advance_epoch(0).unwrap();
    assert_eq!(u128::from(s3.weight(&e).0), expect(&ev, 3));
    assert!(expect(&ev, 3) >= 300);
    assert!(s3.is_promoted(&e));
    assert_eq!(r3.promoted, 1);
    assert_ne!(s3.promoted_root(), s2.promoted_root());
    let gone = decay_until_pruned(&c, &e, &ev);
    println!(
        "transitions: created@1 promoted@3 demoted<300 pruned@{gone} (weights match the independent recurrence)"
    );
}

#[test]
fn weight_saturates_at_the_cap_and_extra_is_discarded() {
    let a = identity(1);
    let abuse = AbuseLimits {
        per_edge_epoch_milli: 2_000,
        ..AbuseLimits::default()
    };
    let c = Cortex::try_new(identity(0).node_id(), learn(), abuse).unwrap();
    let rep = Rep::all(1000);
    let e = edge(3, 4);
    let mut max = 0;
    for _ in 0..40 {
        // 4 distinct origins each add their per-edge budget every epoch
        for o in 1..=4u8 {
            for i in 0..5 {
                let _ = c.observe(&obs(identity(o).node_id(), e, cause(i)), &rep);
            }
        }
        let (s, _) = c.advance_epoch(0).unwrap();
        max = max.max(s.weight(&e).0);
        assert!(s.weight(&e).0 <= Weight::CAP);
    }
    assert_eq!(max, Weight::CAP, "weight reaches and holds the cap");
    // saturated edge: counters per epoch stay bounded by the per-edge budget
    let contrib = c.explain(&e).unwrap();
    let last = contrib.iter().map(|x| x.epoch).max().unwrap();
    let in_last: u32 = contrib
        .iter()
        .filter(|x| x.epoch == last)
        .map(|x| x.accepted_milli)
        .sum();
    assert!(in_last <= 2_000);
    let _ = a;
}
