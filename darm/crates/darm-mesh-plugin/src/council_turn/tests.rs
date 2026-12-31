//! Whole `darm` turns with a council, driven by a fake host.

use super::*;
use crate::chat::handle_with;
use crate::config::DarmConfig;
use darm_core::NodeIdentity;
use darm_council::approach::Habit;
use darm_council::evidence::Trial;
use mesh_llm_plugin::VirtualModelInvocation;
use std::sync::Mutex as StdMutex;

pub(super) fn shared(mode: CouncilMode) -> SharedNode {
    let mut config = DarmConfig::default();
    config.council.mode = mode;
    config.council.audit_milli = 0;
    let identity = NodeIdentity::from_secret_bytes(&[5; 32]);
    Arc::new(Mutex::new(
        DarmNode::ephemeral(config, identity, now_ms()).unwrap(),
    ))
}

pub(super) fn candidates(models: &[&str]) -> Vec<VirtualModelCandidate> {
    models
        .iter()
        .map(|m| serde_json::from_value(json!({"model_id": m})).unwrap())
        .collect()
}

pub(super) fn completion(text: &str) -> HostInferenceResponse {
    HostInferenceResponse {
        status_code: 200,
        body: json!({
            "choices": [{"message": {"role": "assistant", "content": text}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 5},
        }),
        served_by: None,
    }
}

/// Answers by model; reviews by putting the answer mentioning 9443 first.
pub(super) fn host(request: &HostInferenceRequest) -> HostInferenceResponse {
    let last = request.request["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    if last.contains("FINAL RANKING") {
        let mut labels: Vec<(bool, char)> = last
            .split("Response ")
            .skip(1)
            .filter_map(|part| {
                let (label, body) = part.split_once(">>>")?;
                let body = body.split("<<<").next()?;
                Some((!body.contains("9443"), label.chars().next()?))
            })
            .collect();
        labels.sort_unstable();
        let lines: Vec<String> = labels
            .iter()
            .enumerate()
            .map(|(i, (_, l))| format!("{}. Response {l}", i + 1))
            .collect();
        return completion(&format!("FINAL RANKING:\n{}", lines.join("\n")));
    }
    if request.model_id == "bitnet-b" {
        completion("The staging gateway listens on 9443.")
    } else {
        completion("I believe it is port 80.")
    }
}

pub(super) type Log = Arc<StdMutex<Vec<String>>>;

async fn turn(node: &SharedNode, request: Value, models: &[&str]) -> (VirtualModelResponse, Log) {
    let log: Log = Arc::default();
    let seen = Arc::clone(&log);
    let invocation = VirtualModelInvocation {
        turn_id: None,
        request,
        candidates: candidates(models),
        response_adapter: String::new(),
    };
    let (response, _) = handle_with(invocation, Arc::clone(node), None, move |attempt| {
        seen.lock().unwrap().push(attempt.model_id.clone());
        let reply = host(&attempt);
        async move { Ok(reply) }
    })
    .await;
    (response, log)
}

fn ask_port(council: Option<bool>) -> Value {
    let mut request =
        json!({"messages": [{"role": "user", "content": "which port is the staging gateway?"}]});
    if let Some(council) = council {
        request["darm"] = json!({"council": council});
    }
    request
}

pub(super) fn header<'a>(response: &'a VirtualModelResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

const MODELS: [&str; 3] = ["bitnet-a", "bitnet-b", "bitnet-c"];

#[tokio::test]
async fn an_opted_in_turn_is_decided_by_the_council_and_learns_from_the_follow_up() {
    let node = shared(CouncilMode::OptIn);
    let (response, log) = turn(&node, ask_port(Some(true)), &MODELS).await;
    assert_eq!(response.status_code, 200);
    let answer = assistant_text(&response.body).unwrap();
    assert!(answer.contains("9443"), "{answer}");
    assert_eq!(log.lock().unwrap().len(), 6, "3 proposals, 3 ballots");
    assert_eq!(response.body["usage"]["total_tokens"], 90);
    assert_eq!(header(&response, "x-darm-route"), Some("bitnet-b"));
    let council = header(&response, "x-darm-council").unwrap();
    assert!(council.contains("calls=6"), "{council}");

    let before = lock(&node).council.learned.record("bitnet-b@");
    let follow_up = json!({"messages": [
        {"role": "user", "content": "which port is the staging gateway?"},
        {"role": "assistant", "content": answer},
        {"role": "user", "content": "that's wrong"},
    ]});
    turn(&node, follow_up, &MODELS).await;
    let after = lock(&node).council.learned.record("bitnet-b@");
    assert_eq!(after.bad, before.bad + 4);
}

#[tokio::test]
async fn the_operator_decides_whether_councils_run() {
    let off = shared(CouncilMode::Off);
    let (response, log) = turn(&off, ask_port(Some(true)), &MODELS).await;
    assert_eq!(response.status_code, 403);
    assert!(log.lock().unwrap().is_empty());

    let opt_in = shared(CouncilMode::OptIn);
    let (_, log) = turn(&opt_in, ask_port(None), &MODELS).await;
    assert_eq!(log.lock().unwrap().len(), 1);

    let always = shared(CouncilMode::Always);
    let (_, log) = turn(&always, ask_port(Some(false)), &MODELS).await;
    assert_eq!(log.lock().unwrap().len(), 1);
    let (_, log) = turn(&always, ask_port(None), &MODELS).await;
    assert!(log.lock().unwrap().len() > 1);
}

#[tokio::test]
async fn one_model_or_a_tool_request_takes_a_single_route() {
    let node = shared(CouncilMode::Always);
    let (response, log) = turn(&node, ask_port(None), &["bitnet-a"]).await;
    assert_eq!(log.lock().unwrap().len(), 1);
    assert_eq!(header(&response, "x-darm-council"), None);

    let mut with_tools = ask_port(None);
    with_tools["tools"] = json!([{"type": "function", "function": {"name": "f"}}]);
    let (_, log) = turn(&node, with_tools, &MODELS).await;
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn reviewers_see_system_and_recent_turns_only_within_bounds() {
    let mut messages = vec![json!({"role": "system", "content": "be brief"})];
    for i in 0..20 {
        messages.push(json!({"role": "user", "content": format!("turn {i} {}", "x".repeat(900))}));
    }
    let text = question_text(&json!({"messages": messages}));
    assert!(text.chars().count() <= MAX_QUESTION_CHARS);
    assert!(text.contains("turn 19") && !text.contains("turn 3 "));
}

/// Gemma's template rejects a request with two messages in a row from one
/// role, which silently cost the council its chair.
#[test]
fn the_chair_is_never_sent_two_messages_in_a_row_from_one_role() {
    let request = json!({"messages": [
        {"role": "system", "content": "operator"},
        {"role": "user", "content": "question"},
    ]});
    let prompt = Prompt::Synthesis {
        system: "rules".into(),
        user: "candidates".into(),
    };
    let body = body(&request, &prompt);
    let messages = body["messages"].as_array().unwrap();
    let texts: Vec<_> = messages
        .iter()
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["operator\n\nrules", "question\n\ncandidates"]);
}

#[test]
fn a_member_that_hangs_leaves_time_for_the_vote() {
    let secs = Duration::from_secs;
    assert_eq!(call_time(secs(120)), secs(60));
    assert_eq!(call_time(secs(6)), secs(5));
    assert_eq!(call_time(secs(2)), secs(2));
}

#[test]
fn every_council_call_has_a_token_limit() {
    let open_ended = json!({"messages": []});
    let limited = json!({"messages": [], "max_completion_tokens": 7});
    let review = Prompt::Review {
        system: String::new(),
        user: String::new(),
        max_tokens: 36,
    };
    assert_eq!(
        body(&open_ended, &Prompt::Original)["max_tokens"],
        MAX_ANSWER_TOKENS
    );
    assert!(
        body(&limited, &Prompt::Original)
            .get("max_tokens")
            .is_none()
    );
    assert_eq!(body(&open_ended, &review)["max_tokens"], 36);
}

fn routed_node() -> SharedNode {
    let node = shared(CouncilMode::Always);
    {
        let mut node = node.lock().unwrap();
        node.config.council.router = true;
        node.config.council.fabric = darm_council::children::Manifest::parse(
            br#"{"version":1,"placements":[{"model":"judge","rank":"consolidator"}]}"#,
        )
        .unwrap();
    }
    node
}

/// A tiny model answers; the judge says `verdict` when asked to check.
async fn routed(
    node: &SharedNode,
    verdict: &'static str,
    namespace: &str,
) -> (VirtualModelResponse, Vec<String>) {
    let log: Log = Arc::default();
    let seen = Arc::clone(&log);
    let invocation = VirtualModelInvocation {
        turn_id: None,
        request: json!({
            "messages": [{"role": "user", "content": "which port is the gateway on?"}],
            "darm": {"namespace": namespace, "recall": false},
        }),
        candidates: candidates(&["bitnet-a", "bitnet-b", "judge"]),
        response_adapter: String::new(),
    };
    let (response, _) = handle_with(invocation, Arc::clone(node), None, move |attempt| {
        let last = attempt.request["messages"]
            .as_array()
            .and_then(|m| m.last())
            .and_then(|m| m["content"].as_str())
            .unwrap_or_default();
        let checking = last.contains("YES or NO");
        let kind = if checking { "check" } else { "ask" };
        seen.lock()
            .unwrap()
            .push(format!("{kind} {}", attempt.model_id));
        let reply = if checking {
            completion(verdict)
        } else {
            host(&attempt)
        };
        async move { Ok(reply) }
    })
    .await;
    let calls = log.lock().unwrap().clone();
    (response, calls)
}

#[tokio::test]
async fn a_checked_answer_is_recognized_and_only_revalidated() {
    let node = routed_node();
    let (first, calls) = routed(&node, "YES", "team").await;
    assert!(
        header(&first, "x-darm-router")
            .unwrap()
            .starts_with("path=solo;")
    );
    assert_eq!(calls.len(), 2, "one answer, one check: {calls:?}");

    let (again, calls) = routed(&node, "YES", "team").await;
    assert!(
        header(&again, "x-darm-router")
            .unwrap()
            .starts_with("path=recall;")
    );
    assert_eq!(calls, ["check judge"]);
    assert_eq!(
        again.body["choices"][0]["message"]["content"],
        first.body["choices"][0]["message"]["content"]
    );

    let (other, calls) = routed(&node, "YES", "elsewhere").await;
    assert!(
        header(&other, "x-darm-router")
            .unwrap()
            .starts_with("path=solo;")
    );
    assert_eq!(calls.len(), 2, "namespaces do not share answers");
}

#[tokio::test]
async fn a_refused_check_goes_to_the_council() {
    let node = routed_node();
    let (_, calls) = routed(&node, "YES", "team").await;
    assert_eq!(calls.len(), 2);
    let (refused, calls) = routed(&node, "NO", "team").await;
    assert!(
        header(&refused, "x-darm-router")
            .unwrap()
            .starts_with("path=council;")
    );
    assert_eq!(calls[0], "check judge");
    assert!(calls.len() > 3, "then the full council: {calls:?}");
    let status = node.lock().unwrap().router.counters;
    assert_eq!((status.recalled, status.refused), (0, 1));
}

#[tokio::test]
async fn scored_models_are_asked_a_tier_at_a_time() {
    let node = routed_node();
    let trials: Vec<Trial> = ["judge", "bitnet-a", "bitnet-b"]
        .iter()
        .flat_map(|model| {
            (0..12).map(move |i| Trial {
                model: (*model).into(),
                kind: "general".into(),
                correct: i < 6,
                approved: Some(i < 6),
            })
        })
        .collect();
    node.lock().unwrap().router.calibrate(&trials, true);
    let (first, calls) = routed(&node, "YES", "team").await;
    assert!(
        header(&first, "x-darm-router")
            .unwrap()
            .starts_with("path=solo;verified=true"),
        "{:?}",
        header(&first, "x-darm-router")
    );
    // The only other tiny model is not enough alone, so the large one follows.
    assert_eq!(calls[1..], ["check bitnet-a", "check judge"]);
}

async fn sum(node: &SharedNode, messages: Value) -> (VirtualModelResponse, usize) {
    let calls = Arc::new(StdMutex::new(0));
    let seen = Arc::clone(&calls);
    let invocation = VirtualModelInvocation {
        turn_id: None,
        request: json!({"messages": messages, "darm": {"recall": false}}),
        candidates: candidates(&["bitnet-a", "bitnet-b", "judge"]),
        response_adapter: String::new(),
    };
    let (response, _) = handle_with(invocation, Arc::clone(node), None, move |attempt| {
        *seen.lock().unwrap() += 1;
        let reply = host(&attempt);
        async move { Ok(reply) }
    })
    .await;
    let calls = *calls.lock().unwrap();
    (response, calls)
}

#[tokio::test]
async fn arithmetic_is_computed_unless_the_request_asks_for_more() {
    let node = routed_node();
    let ask = json!({"role": "user", "content": "What is 33 + 48?"});
    let (response, calls) = sum(&node, json!([ask])).await;
    assert_eq!(response.body["choices"][0]["message"]["content"], "81");
    assert_eq!(calls, 0);
    let told = json!([{"role": "system", "content": "Answer in French."}, ask]);
    let (response, calls) = sum(&node, told).await;
    assert!(calls > 0);
    // The models here never say 81, so nothing wrong is remembered.
    assert!(
        !header(&response, "x-darm-router")
            .unwrap()
            .contains("exact")
    );
    assert_eq!(node.lock().unwrap().router.len(), 0);
    let earlier = json!([
        {"role": "user", "content": "All numbers are in base 8."},
        {"role": "assistant", "content": "Understood."},
        ask,
    ]);
    let (_, calls) = sum(&node, earlier).await;
    assert!(calls > 0, "81 would be wrong here");
}

#[tokio::test]
async fn validation_teaches_the_approach_and_each_recall_counts() {
    let node = routed_node();
    routed(&node, "YES", "team").await;
    let question = "which port is the gateway on?";
    let habit = |ns: &str| {
        let node = node.lock().unwrap();
        node.router.habit(ns, question, u64::MAX, now_ms())
    };
    assert!(matches!(habit("team"), Habit::Author(_)));
    assert_eq!(habit("elsewhere"), Habit::None, "not shared");
    routed(&node, "YES", "team").await;
    routed(&node, "YES", "team").await;
    assert_eq!(node.lock().unwrap().router.counters.recalled, 2);
    routed(&node, "NO", "team").await;
    assert!(!matches!(habit("team"), Habit::Council));
}
