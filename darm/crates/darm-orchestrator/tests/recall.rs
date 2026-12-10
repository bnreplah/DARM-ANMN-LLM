//! The capped recall loop: strict model output, hard iteration cap.

mod common;

use common::cref;
use darm_context::{QueryProfile, QueryResult, ScoredSegment, SegmentId};
use darm_core::Hash32;
use darm_orchestrator::*;

const PROFILE: &str = r#"{"ns":"notes","intent":"thematic","weights":{"time_milli":0,"concept_milli":100,"affect_milli":0,"keyword_milli":900,"graph_milli":0},"order":"score_desc","k":5,"keywords":["rust"]}"#;
const YES: &str = r#"{"sufficient":true,"reason":"covers it"}"#;
const NO: &str = r#"{"sufficient":false}"#;

fn result_for(profile: &QueryProfile, hits: usize) -> Box<QueryResult> {
    Box::new(QueryResult {
        profile_id: profile.id(),
        state_root: Hash32::ZERO,
        vector_assisted: false,
        epoch: 0,
        hits: (0..hits)
            .map(|i| ScoredSegment {
                segment: SegmentId(Hash32::digest("seg", &[i as u8])),
                source: cref(&format!("hit{i}")),
                score_milli: 1000 - i as i64,
                breakdown: vec![],
                summary: format!("summary {i}"),
            })
            .collect(),
    })
}

/// Drive one full round: profile, execution with `hits`, verdict.
fn round(l: &mut RecallLoop, profile_json: &str, hits: usize, verdict: &str) -> RecallEffect {
    let RecallEffect::Execute { profile } = l
        .feed(RecallInput::Profile(profile_json.as_bytes().to_vec()))
        .unwrap()
    else {
        panic!("profile rejected");
    };
    let RecallEffect::Evaluate { .. } = l
        .feed(RecallInput::Executed(result_for(&profile, hits)))
        .unwrap()
    else {
        panic!("expected evaluate");
    };
    l.feed(RecallInput::Verdict(verdict.as_bytes().to_vec()))
        .unwrap()
}

#[test]
fn stops_after_a_valid_sufficient_verdict() {
    let mut l = RecallLoop::new("what did I decide about rust?".into(), 15);
    assert!(matches!(
        l.start().unwrap(),
        RecallEffect::Formulate {
            iteration: 1,
            previous: None,
            ..
        }
    ));
    match round(&mut l, PROFILE, 3, YES) {
        RecallEffect::Done {
            answer_basis,
            iterations,
            exhausted,
        } => {
            assert_eq!(iterations, 1);
            assert!(!exhausted);
            assert_eq!(answer_basis.len(), 3);
            assert!(answer_basis[0].starts_with("darm://ctx/"));
        }
        other => panic!("{other:?}"),
    }
    assert!(l.is_done());
    assert!(matches!(
        l.feed(RecallInput::Verdict(YES.into())),
        Err(OrchError::BadState(_))
    ));
}

#[test]
fn reformulates_until_the_cap_and_never_beyond() {
    for cap in [1u8, 3, 15] {
        let mut l = RecallLoop::new("q".into(), cap);
        l.start().unwrap();
        let mut rounds = 0u32;
        let last = loop {
            rounds += 1;
            match round(&mut l, PROFILE, 2, NO) {
                RecallEffect::Formulate {
                    iteration,
                    previous,
                    reason,
                    ..
                } => {
                    assert_eq!(u32::from(iteration), rounds + 1);
                    assert!(previous.is_some() && reason.is_some());
                }
                done => break done,
            }
            assert!(rounds < 100, "loop must terminate");
        };
        assert_eq!(rounds, u32::from(cap));
        match last {
            RecallEffect::Done {
                exhausted,
                iterations,
                answer_basis,
            } => {
                assert!(exhausted);
                assert_eq!(iterations, cap);
                assert_eq!(answer_basis.len(), 2, "best non-empty basis is kept");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_cap_is_clamped_to_the_hard_maximum() {
    assert_eq!(RecallLoop::new("q".into(), 0).max_iterations(), 1);
    assert_eq!(
        RecallLoop::new("q".into(), 200).max_iterations(),
        HARD_MAX_ITERATIONS
    );
    assert_eq!(DEFAULT_MAX_ITERATIONS, 15);
    let mut l = RecallLoop::new("q".into(), 255);
    l.start().unwrap();
    let mut n = 0u32;
    loop {
        n += 1;
        if let RecallEffect::Done { .. } = round(&mut l, PROFILE, 0, NO) {
            break;
        }
        assert!(n <= 32);
    }
    assert_eq!(n, 32);
}

#[test]
fn malformed_model_output_costs_an_iteration_and_cannot_loop_forever() {
    let mut l = RecallLoop::new("q".into(), 3);
    l.start().unwrap();
    let bad_profiles = [
        "not json",
        r#"{"ns":"notes"}"#,
        r#"{"unknown":1}"#,
        "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[",
    ];
    let mut effect = None;
    for bad in bad_profiles {
        effect = Some(
            l.feed(RecallInput::Profile(bad.as_bytes().to_vec()))
                .unwrap(),
        );
        if l.is_done() {
            break;
        }
        assert!(matches!(effect, Some(RecallEffect::Formulate { .. })));
    }
    match effect {
        Some(RecallEffect::Done {
            exhausted: true,
            iterations: 3,
            answer_basis,
        }) => assert!(answer_basis.is_empty()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn verdicts_are_strict() {
    for bad in [
        "",
        "yes",
        r#"{"sufficient":"true"}"#,
        r#"{"sufficient":true,"extra":1}"#,
        r#"{"reason":"x"}"#,
    ] {
        let mut l = RecallLoop::new("q".into(), 5);
        l.start().unwrap();
        let out = round(&mut l, PROFILE, 1, bad);
        assert!(
            matches!(out, RecallEffect::Formulate { iteration: 2, .. }),
            "{bad}: {out:?}"
        );
    }
    let long = format!(r#"{{"sufficient":true,"reason":"{}"}}"#, "x".repeat(600));
    let mut l = RecallLoop::new("q".into(), 5);
    l.start().unwrap();
    assert!(matches!(
        round(&mut l, PROFILE, 1, &long),
        RecallEffect::Formulate { .. }
    ));
}

#[test]
fn oversized_outputs_and_wrong_phase_inputs_are_rejected() {
    let mut l = RecallLoop::new("q".into(), 5);
    assert!(
        l.feed(RecallInput::Verdict(YES.into())).is_err(),
        "before start"
    );
    l.start().unwrap();
    assert!(l.start().is_err(), "twice");
    assert!(
        l.feed(RecallInput::Verdict(YES.into())).is_err(),
        "verdict before profile"
    );
    let huge = vec![b' '; MAX_RECALL_JSON_BYTES + 1];
    assert!(matches!(
        l.feed(RecallInput::Profile(huge)).unwrap(),
        RecallEffect::Formulate { iteration: 2, .. }
    ));
    let RecallEffect::Execute { profile } = l.feed(RecallInput::Profile(PROFILE.into())).unwrap()
    else {
        panic!()
    };
    // A result for some other profile is refused and does not advance.
    let mut other = *result_for(&profile, 1);
    other.profile_id = Hash32::digest("other", b"x");
    assert!(l.feed(RecallInput::Executed(Box::new(other))).is_err());
    assert!(matches!(
        l.feed(RecallInput::Executed(result_for(&profile, 1)))
            .unwrap(),
        RecallEffect::Evaluate { iteration: 2, .. }
    ));
}

#[test]
fn the_digest_is_bounded_and_carries_no_raw_text() {
    let mut l = RecallLoop::new("q".into(), 5);
    l.start().unwrap();
    let RecallEffect::Execute { profile } = l.feed(RecallInput::Profile(PROFILE.into())).unwrap()
    else {
        panic!()
    };
    let mut result = result_for(&profile, 40);
    result.hits[0].summary = "y".repeat(5_000);
    match l.feed(RecallInput::Executed(result)).unwrap() {
        RecallEffect::Evaluate { digest, .. } => {
            assert_eq!(digest.hit_summaries.len(), 20);
            assert_eq!(digest.hit_summaries[0].chars().count(), 200);
            assert_eq!(digest.profile_id, profile.id().to_hex());
        }
        other => panic!("{other:?}"),
    }
}
