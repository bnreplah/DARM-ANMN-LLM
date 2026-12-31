//! Turns too hard for one small member, answered by the upper tier.

use super::tests::{Log, candidates, completion, header, host, shared};
use super::*;
use crate::chat::handle_with;
use darm_council::evidence::Trial;
use mesh_llm_plugin::VirtualModelInvocation;

const HARD: &str = "Which port is the gateway on? And which one is the archive on?";

fn node(best: &str) -> SharedNode {
    let node = shared(CouncilMode::Always);
    {
        let mut node = lock(&node);
        node.config.council.router = true;
        node.config.council.fabric = darm_council::children::Manifest::parse(
            br#"{"version":1,"placements":[
                {"model":"judge","rank":"deliberative"},
                {"model":"large","rank":"consolidator"}]}"#,
        )
        .unwrap();
        // Everyone judges perfectly; only `best` answers well itself.
        let mut trials = Vec::new();
        for model in ["bitnet-a", "bitnet-b", "judge", "large"] {
            for i in 0..12 {
                let trial = |correct, approved| Trial {
                    model: model.into(),
                    kind: "general".into(),
                    correct,
                    approved,
                };
                trials.push(trial(i < 6, Some(i < 6)));
                trials.push(trial(model == best, None));
            }
        }
        node.router.calibrate(&trials, true);
    }
    node
}

/// `verdict` is what every checker says. Nobody's ranking can be read, so the
/// council never agrees, and no chair settles it.
async fn ask(node: &SharedNode, verdict: &'static str) -> (VirtualModelResponse, Vec<String>) {
    ask_within(node, verdict, "stop").await
}

/// `ending` is why the large model stopped writing.
async fn ask_within(
    node: &SharedNode,
    verdict: &'static str,
    ending: &'static str,
) -> (VirtualModelResponse, Vec<String>) {
    let log: Log = Arc::default();
    let seen = Arc::clone(&log);
    let invocation = VirtualModelInvocation {
        turn_id: None,
        request: json!({
            "messages": [{"role": "user", "content": HARD}],
            "darm": {"recall": false},
        }),
        candidates: candidates(&["bitnet-a", "bitnet-b", "judge", "large"]),
        response_adapter: String::new(),
    };
    let (response, _) = handle_with(invocation, Arc::clone(node), None, move |attempt| {
        let text = attempt.request.to_string();
        let kind = if text.contains("YES or NO") {
            "check"
        } else if text.contains("RANKING") {
            "rank"
        } else {
            "ask"
        };
        // A chair that writes a final answer runs out of time.
        let chairing = kind == "ask" && !text.contains(&format!("\"{HARD}\""));
        let entry = format!("{kind} {}", attempt.model_id);
        seen.lock().unwrap().push(entry);
        let reply = match kind {
            "check" => completion(verdict),
            "rank" => completion("no idea"),
            _ if attempt.model_id == "large" => {
                let mut reply = completion("From the large model.");
                reply.body["choices"][0]["finish_reason"] = json!(ending);
                reply
            }
            _ => host(&attempt),
        };
        async move {
            anyhow::ensure!(!chairing, "timed out");
            Ok(reply)
        }
    })
    .await;
    let calls = log.lock().unwrap().clone();
    (response, calls)
}

fn answer(response: &VirtualModelResponse) -> String {
    assistant_text(&response.body).unwrap()
}

#[tokio::test]
async fn a_hard_question_is_answered_by_the_top_tier_and_checked_by_all_others_at_once() {
    let node = node("large");
    let (first, calls) = ask(&node, "YES").await;
    let path = header(&first, "x-darm-router").unwrap();
    assert!(
        path.starts_with("path=direct;verified=true;calls=4"),
        "{path}"
    );
    assert_eq!(header(&first, "x-darm-council"), None);
    assert_eq!(answer(&first), "From the large model.");
    assert_eq!(calls[0], "ask large");
    assert_eq!(calls.len(), 4, "every other model checks: {calls:?}");
    assert!(!calls.contains(&"check large".to_string()));

    let (again, calls) = ask(&node, "YES").await;
    let path = header(&again, "x-darm-router").unwrap();
    assert!(path.starts_with("path=recall;"), "{path}");
    assert!(calls.iter().all(|c| c.starts_with("check")), "{calls:?}");
}

#[tokio::test]
async fn checkers_that_do_not_answer_say_nothing_about_a_stored_answer() {
    let node = node("large");
    ask(&node, "YES").await;
    let (silent, _) = ask(&node, "").await;
    let path = header(&silent, "x-darm-router").unwrap();
    assert!(path.contains("verified=false"), "{path}");
    assert_eq!(lock(&node).router.counters.refused, 0);
    let (again, _) = ask(&node, "YES").await;
    let path = header(&again, "x-darm-router").unwrap();
    assert!(path.starts_with("path=recall;verified=true"), "{path}");
}

#[tokio::test]
async fn a_refused_answer_outlives_a_council_that_cannot_agree_but_is_not_remembered() {
    let node = node("large");
    let (response, calls) = ask(&node, "NO").await;
    let path = header(&response, "x-darm-router").unwrap();
    assert!(path.starts_with("path=direct;verified=false;"), "{path}");
    assert_eq!(answer(&response), "From the large model.");
    assert!(
        header(&response, "x-darm-council").is_some(),
        "it was asked"
    );
    assert!(calls.len() > 4, "{calls:?}");
    let node = lock(&node);
    assert_eq!(node.router.len(), 0);
    assert_eq!(node.memory().len(), 0, "nor recalled into later turns");
    assert_eq!(header(&response, "x-darm-memory-id"), None);
    assert_eq!(
        (node.router.counters.direct, node.router.counters.council),
        (0, 1)
    );
}

#[tokio::test]
async fn an_answer_cut_by_the_callers_limit_is_returned_unchecked_at_once() {
    let node = node("large");
    let (response, calls) = ask_within(&node, "YES", "length").await;
    let path = header(&response, "x-darm-router").unwrap();
    assert!(path.starts_with("path=direct;verified=false"), "{path}");
    assert_eq!(calls, ["ask large"]);
    assert_eq!(lock(&node).router.len(), 0);
}

#[tokio::test]
async fn the_top_tier_does_not_overrule_a_better_proven_model() {
    let node = node("judge");
    let (response, _) = ask(&node, "NO").await;
    let path = header(&response, "x-darm-router").unwrap();
    assert!(path.starts_with("path=council;settled=false"), "{path}");
    assert_ne!(answer(&response), "From the large model.");
}

#[tokio::test]
async fn councils_that_never_decide_are_soon_spared() {
    let node = node("large");
    let mut convened = 0;
    for _ in 0..6 {
        let (response, _) = ask(&node, "NO").await;
        convened += usize::from(header(&response, "x-darm-council").is_some());
        assert_eq!(answer(&response), "From the large model.");
        let path = header(&response, "x-darm-router").unwrap();
        assert!(path.contains("verified=false"), "{path}");
    }
    assert_eq!(convened, 3);
}
