//! A turn through the decision router: reuse a checked answer, let one member
//! answer and be checked, or convene the council. See [`darm_council::router`].

use crate::chat::{Routed, assistant_text, lock};
use crate::council_state::decision_id;
use crate::council_turn::{self, Turn};
use crate::node::DarmNode;
use crate::router_state::{Decision, Via};
use darm_core::Hash32;
use darm_core::time::now_ms;
use darm_council::approach;
use darm_council::deliberation::{Call, Prompt};
use darm_council::evidence::{self, Skills};
use darm_council::exact::{self, Exact};
use darm_council::learning::Trace;
use darm_council::roster::{Member, Plan, Rank};
use darm_council::router::{self, Judgement, Panel, Route};
use darm_council::ternary::Trits;
use darm_swarm::RouteKey;
use mesh_llm_plugin::{HostInferenceRequest, HostInferenceResponse};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Instant;

type SharedNode = Arc<Mutex<DarmNode>>;

/// What a shortcut spent before it answered or gave up.
#[derive(Default)]
struct Spent {
    responses: Vec<Option<HostInferenceResponse>>,
}

fn header(path: &str, verified: bool, calls: usize) -> String {
    format!("path={path};verified={verified};calls={calls}")
}

/// Ask the panel whether `answer` holds, a stage at a time.
async fn check<F, Fut>(
    turn: &Turn<'_>,
    answer: &str,
    (panel, skills, recalls): (&Panel, &Skills, u32),
    node: &SharedNode,
    deadline: Instant,
    spent: &mut Spent,
    infer: &mut F,
) -> bool
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    // Arithmetic is checked by doing it.
    if let Some(value) = exact::solve(turn.topic) {
        return value.agrees(answer);
    }
    let seed = lock(node).council.seed(turn.topic);
    let nonce: String = seed[..6].iter().map(|b| format!("{b:02x}")).collect();
    let question = council_turn::question_text(turn.request);
    let user = router::verify_prompt(&question, &nonce, answer);
    let knows = Judgement {
        checks: lock(node).config.council.router_checks,
        skills,
        kind: evidence::kind(turn.topic),
        recalls,
    };
    let mut asked: Vec<(Member, Option<bool>)> = Vec::new();
    let mut stages = panel.stages().into_iter().peekable();
    while let Some(stage) = stages.next() {
        let calls: Vec<Call> = stage
            .iter()
            .map(|member| Call {
                member: member.clone(),
                prompt: Prompt::Review {
                    system: router::VERIFY_SYSTEM.to_string(),
                    user: user.clone(),
                    max_tokens: router::VERDICT_TOKENS,
                },
            })
            .collect();
        let batch = council_turn::ask_all(turn.request, &calls, node, deadline, infer).await;
        for (member, response) in stage.into_iter().zip(batch) {
            let reply = response.as_ref().and_then(|r| assistant_text(&r.body));
            asked.push((member, reply.as_deref().and_then(router::verdict)));
            spent.responses.push(response);
        }
        if let Some(passed) = knows.settle(panel, &asked, stages.peek().is_none()) {
            return passed;
        }
    }
    false
}

/// Hold the decision for feedback, as council decisions are.
fn await_outcome(node: &mut DarmNode, turn: &Turn<'_>, answer: &str, author: &str) -> Hash32 {
    let id = decision_id(turn.namespace, answer);
    let trace = Trace {
        input: Trits::from_text(turn.topic),
        author: Some(author.to_string()),
        escalated: false,
    };
    node.council.await_outcome(id, turn.topic, trace, now_ms());
    id
}

/// The stored author as a member, so copies of it are recognized.
fn author_of(decision: &Decision) -> Member {
    let route = route_of(&decision.author);
    Member {
        model: route.model,
        node: route.node,
        rank: Rank::Reflex,
        standing: 0,
        group: Vec::new(),
        digest: decision.author_digest.clone(),
    }
}

fn route_of(author: &str) -> RouteKey {
    let (model, node) = author.rsplit_once('@').unwrap_or((author, ""));
    RouteKey {
        node: node.to_string(),
        model: model.to_string(),
    }
}

fn completion(text: &str) -> Value {
    json!({
        "object": "chat.completion",
        "created": now_ms() / 1_000,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
    })
}

/// The stored answer, as a completion.
fn replay(turn: &Turn<'_>, stored: &Decision, spent: &Spent, node: &SharedNode) -> Routed {
    let mut body = completion(&stored.answer);
    if let Some(usage) = council_turn::total_usage(&spent.responses) {
        body["usage"] = usage;
    }
    let mut node = lock(node);
    node.router.counters.recalled += 1;
    let id = await_outcome(&mut node, turn, &stored.answer, &stored.author);
    let calls = spent.responses.len();
    Routed {
        route: route_of(&stored.author),
        response: HostInferenceResponse {
            status_code: 200,
            body,
            served_by: None,
        },
        ok: true,
        council: None,
        router: Some(format!(
            "{};id={}",
            header("recall", true, calls),
            id.to_hex()
        )),
        replayed: true,
        settled: None,
    }
}

/// Nothing in the request asks for more than the value: no instructions to
/// follow, no output format, no tools.
fn plain(request: &Value) -> bool {
    let absent = |key: &str| request.get(key).is_none_or(Value::is_null);
    let instructed = |m: &Value| {
        let role = m.get("role").and_then(Value::as_str);
        !matches!(role, Some("user" | "assistant"))
    };
    let messages = request.get("messages").and_then(Value::as_array);
    [
        "response_format",
        "tools",
        "functions",
        "n",
        "logprobs",
        "stop",
    ]
    .iter()
    .all(|key| absent(key))
        && messages.is_some_and(|all| !all.iter().any(instructed))
}

/// Answer arithmetic without a model.
fn computed(turn: &Turn<'_>, value: Exact, node: &SharedNode) -> Routed {
    let mut node = lock(node);
    node.router.counters.exact += 1;
    let (namespace, topic) = (turn.namespace, turn.topic);
    node.router
        .learn(namespace, topic, approach::EXACT, true, now_ms());
    Routed {
        route: RouteKey {
            node: String::new(),
            model: "exact".into(),
        },
        response: HostInferenceResponse {
            status_code: 200,
            body: completion(&value.to_string()),
            served_by: None,
        },
        ok: true,
        council: None,
        router: Some(header("exact", true, 0)),
        // Cheaper to compute again than to remember.
        replayed: true,
        settled: None,
    }
}

fn cut_short(body: &Value) -> bool {
    body.pointer("/choices/0/finish_reason") == Some(&json!("length"))
}

/// One member answers; keep it only if the verifiers agree.
async fn alone<F, Fut>(
    turn: &Turn<'_>,
    key: Hash32,
    (author, panel, skills): (Member, &Panel, &Skills),
    node: &SharedNode,
    deadline: Instant,
    spent: &mut Spent,
    infer: &mut F,
) -> Option<Routed>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let call = Call {
        member: author.clone(),
        prompt: Prompt::Original,
    };
    let mut batch = council_turn::ask_all(turn.request, &[call], node, deadline, infer).await;
    let response = batch.pop().flatten();
    let answer = response.as_ref().and_then(|r| assistant_text(&r.body));
    spent.responses.push(response.clone());
    let (mut response, answer) = (response?, answer?);
    let passed = !cut_short(&response.body)
        && check(
            turn,
            &answer,
            (panel, skills, 0),
            node,
            deadline,
            spent,
            infer,
        )
        .await;
    let input = Trits::from_text(turn.topic);
    let mut node = lock(node);
    node.council.learned.escalation_taught(&input, !passed);
    node.council.save();
    let (namespace, topic) = (turn.namespace, turn.topic);
    node.router
        .learn(namespace, topic, &author.family(), passed, now_ms());
    if !passed {
        return None;
    }
    let calls = spent.responses.len();
    node.router.counters.solo += 1;
    node.router.record(
        key,
        Decision {
            namespace: turn.namespace.to_string(),
            question: turn.topic.to_string(),
            answer: answer.clone(),
            author: author.key(),
            author_digest: author.digest.clone(),
            path: Via::Solo,
            verified_by: panel.members.iter().map(Member::key).collect(),
            calls,
            levels: 1,
            escalated: false,
            parent: None,
            at_ms: now_ms(),
            recalls: 0,
        },
    );
    let id = await_outcome(&mut node, turn, &answer, &author.key());
    if let (Some(usage), true) = (
        council_turn::total_usage(&spent.responses),
        response.body.is_object(),
    ) {
        response.body["usage"] = usage;
    }
    Some(Routed {
        route: route_of(&author.key()),
        response,
        ok: true,
        council: None,
        router: Some(format!(
            "{};id={}",
            header("solo", true, calls),
            id.to_hex()
        )),
        replayed: false,
        settled: None,
    })
}

fn digest_of(node: &DarmNode, model: &str) -> Option<String> {
    let children = &node.config.council.fabric.children;
    children
        .iter()
        .find(|child| child.name == model)
        .map(|child| child.sha256.clone())
}

/// The full council, remembering its decision when it reached one.
async fn convene<F, Fut>(
    turn: Turn<'_>,
    key: Hash32,
    plan: Plan,
    node: &SharedNode,
    spent: Spent,
    infer: &mut F,
) -> Option<Routed>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let (namespace, question) = (turn.namespace.to_string(), turn.topic.to_string());
    let mut routed = council_turn::run(turn, plan, node, infer).await?;
    let extra = spent.responses.len();
    if extra > 0 {
        let mut all = spent.responses;
        all.push(Some(routed.response.clone()));
        if let (Some(usage), true) = (
            council_turn::total_usage(&all),
            routed.response.body.is_object(),
        ) {
            routed.response.body["usage"] = usage;
        }
    }
    let mut node = lock(node);
    node.router.counters.council += 1;
    let answer = assistant_text(&routed.response.body);
    // A council that got its sums wrong is not worth remembering.
    let wrong = exact::solve(&question)
        .zip(answer.as_deref())
        .is_some_and(|(value, answer)| !value.agrees(answer));
    if wrong {
        routed.settled = None;
    }
    if let (Some(settled), Some(answer), false) =
        (routed.settled, answer, cut_short(&routed.response.body))
    {
        let author_digest = digest_of(&node, &routed.route.model);
        node.router.record(
            key,
            Decision {
                namespace,
                question,
                answer,
                author: format!("{}@{}", routed.route.model, routed.route.node),
                author_digest,
                path: Via::Council,
                verified_by: Vec::new(),
                calls: settled.calls + extra,
                levels: settled.levels,
                escalated: settled.escalated,
                parent: None,
                at_ms: now_ms(),
                recalls: 0,
            },
        );
    }
    // `settled` is the council's own agreement, not a verifier's check.
    let settled = routed.settled.is_some();
    routed.router = Some(format!("path=council;settled={settled};calls={extra}"));
    Some(routed)
}

/// Route one turn that a council was convened for.
pub(crate) async fn run<F, Fut>(
    turn: Turn<'_>,
    key: Hash32,
    plan: Plan,
    node: &SharedNode,
    infer: &mut F,
) -> Option<Routed>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    if let Some(value) = exact::solve(turn.topic).filter(|_| plain(turn.request)) {
        return Some(computed(&turn, value, node));
    }
    let deadline = Instant::now() + council_turn::SHORTCUT_BUDGET;
    let (stored, route, skills) = {
        let node = lock(node);
        let settings = &node.config.council;
        let (ttl, now) = (settings.router_ttl_ms, now_ms());
        let stored = node.router.lookup(&key, ttl, now).cloned();
        let knows = Judgement {
            checks: settings.router_checks,
            skills: &node.router.skills,
            kind: evidence::kind(turn.topic),
            recalls: stored.as_ref().map_or(0, |d| d.recalls),
        };
        let route = match &stored {
            Some(decision) => router::recognized(&plan, &author_of(decision), knows),
            None => {
                let input = Trits::from_text(turn.topic);
                let doubted = node.council.learned.wants_escalation(&input);
                {
                    let habit = node.router.habit(turn.namespace, turn.topic, ttl, now);
                    router::judge(&plan, turn.topic, doubted, &habit, knows)
                }
            }
        };
        (stored, route, node.router.skills.clone())
    };
    let mut spent = Spent::default();
    match (route, stored) {
        (Route::Recall { panel }, Some(stored)) => {
            let (answer, judges) = (&stored.answer, (&panel, &skills, stored.recalls));
            let way = stored.author_family();
            if check(&turn, answer, judges, node, deadline, &mut spent, infer).await {
                let mut held = lock(node);
                held.router.recalled(key, now_ms());
                held.router
                    .learn(turn.namespace, turn.topic, &way, true, now_ms());
                drop(held);
                return Some(replay(&turn, &stored, &spent, node));
            }
            let mut node = lock(node);
            node.router.counters.refused += 1;
            node.router.revoke(key, now_ms());
            node.router
                .learn(turn.namespace, turn.topic, &way, false, now_ms());
        }
        (Route::Solo { author, panel }, _) => {
            let kept = alone(
                &turn,
                key,
                (author, &panel, &skills),
                node,
                deadline,
                &mut spent,
                infer,
            )
            .await;
            if kept.is_some() {
                return kept;
            }
            lock(node).router.counters.refused += 1;
        }
        _ => {}
    }
    convene(turn, key, plan, node, spent, infer).await
}
