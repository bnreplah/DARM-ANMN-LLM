use super::*;
use serde_json::json;

fn decision(answer: &str, at_ms: u64) -> Decision {
    Decision {
        namespace: "team".into(),
        question: "which port".into(),
        answer: answer.into(),
        author: "m@".into(),
        author_digest: None,
        recalls: 0,
        path: Via::Solo,
        verified_by: vec!["big@".into()],
        calls: 2,
        levels: 1,
        escalated: false,
        parent: None,
        at_ms,
    }
}

#[test]
fn only_an_exact_repeat_in_the_same_namespace_is_recognized() {
    let ask = |text: &str| json!({"messages": [{"role": "user", "content": text}], "n": 1});
    let reordered =
        serde_json::from_str(r#"{"n":1,"messages":[{"content":"rm -r","role":"user"}]}"#);
    assert_eq!(
        query_key("a", &ask("rm -r")),
        query_key("a", &reordered.unwrap())
    );
    assert_ne!(query_key("a", &ask("rm -r")), query_key("b", &ask("rm -r")));
    assert_ne!(query_key("a", &ask("rm -r")), query_key("a", &ask("rm -R")));
}

#[test]
fn decisions_persist_chain_back_and_can_be_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decisions.jsonl");
    let key = Hash32::digest("t", b"q");
    let mut state = RouterState::open(&path).unwrap();
    state.record(key, decision("9443", 10));
    state.record(key, decision("9443 over TLS", 20));
    let mut state = RouterState::open(&path).unwrap();
    let held = state.lookup(&key, 100, 50).unwrap();
    assert_eq!(held.answer, "9443 over TLS");
    assert!(held.parent.is_some(), "points at the decision it replaced");
    assert!(state.lookup(&key, 10, 50).is_none(), "expired");

    let id = decision_id("team", "9443 over TLS");
    state.follow_up(id, "thanks", 60);
    assert_eq!(state.len(), 1);
    state.follow_up(id, "that's wrong", 70);
    assert_eq!(state.len(), 0);
    assert_eq!(RouterState::open(&path).unwrap().len(), 0);
    state.record(key, decision("again", 80));
    assert_eq!(state.clear().unwrap(), 1);
    assert_eq!(RouterState::open(&path).unwrap().len(), 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn an_edited_log_is_refused_and_a_torn_line_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decisions.jsonl");
    let mut state = RouterState::open(&path).unwrap();
    state.record(Hash32::digest("t", b"1"), decision("alpha", 1));
    state.record(Hash32::digest("t", b"2"), decision("beta", 2));
    let good = std::fs::read_to_string(&path).unwrap();

    std::fs::write(&path, format!("{good}{{\"link\":")).unwrap();
    assert_eq!(RouterState::open(&path).unwrap().len(), 2);
    assert!(
        RouterState::open(&path).is_ok(),
        "and the file was repaired"
    );

    std::fs::write(&path, good.replace("alpha", "gamma")).unwrap();
    assert!(RouterState::open(&path).is_err(), "edited answer");
    let second = good.lines().nth(1).unwrap();
    std::fs::write(&path, format!("{second}\n")).unwrap();
    assert!(RouterState::open(&path).is_err(), "removed entry");
}

#[test]
fn model_scores_persist_and_bad_ones_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decisions.jsonl");
    let trial = |approved| Trial {
        model: "org/Judge-GGUF:Q4_K_M".into(),
        kind: "math".into(),
        correct: true,
        approved: Some(approved),
    };
    let mut state = RouterState::open(&path).unwrap();
    assert_eq!(state.calibrate(&[trial(true), trial(false)], true), 2);
    let again = RouterState::open(&path).unwrap();
    assert_eq!(again.skills, state.skills);
    assert_eq!(again.skills.models["judge"]["math"].right_yes, 1);
    state.calibrate(&[trial(true)], true);
    assert_eq!(state.skills.models["judge"]["math"].right_no, 0, "replaced");
    std::fs::write(
        dir.path().join("skills.json"),
        r#"{"models":{"m":{"odd":{}}}}"#,
    )
    .unwrap();
    assert!(RouterState::open(&path).is_err());
}

#[test]
fn recalls_and_approaches_survive_restarts_and_feedback_undoes_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("decisions.jsonl");
    let key = Hash32::digest("t", b"q");
    let mut state = RouterState::open(&path).unwrap();
    let stored = decision("answer", 10);
    let (ns, question) = (stored.namespace.clone(), stored.question.clone());
    let id = decision_id(&ns, &stored.answer);
    state.record(key, stored);
    state.recalled(key, 20);
    state.recalled(key, 30);
    state.learn(&ns, &question, "m", true, 30);
    let mut state = RouterState::open(&path).unwrap();
    let held = state.lookup(&key, 1_000, 40).unwrap();
    assert_eq!((held.recalls, held.at_ms), (2, 10), "its age is unchanged");
    state.compact().unwrap();
    let mut state = RouterState::open(&path).unwrap();
    assert_eq!(state.lookup(&key, 1_000, 40).unwrap().recalls, 2);
    assert_eq!(
        state.habit(&ns, &question, 1_000, 40),
        Habit::Author("m".into())
    );
    state.disown(id, 50);
    assert!(state.lookup(&key, 1_000, 60).is_none());
    assert_eq!(state.habit(&ns, &question, 1_000, 60), Habit::None);
}
