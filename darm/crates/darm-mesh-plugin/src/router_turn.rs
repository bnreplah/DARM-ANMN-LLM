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
use std::time::{Duration, Instant};

type SharedNode = Arc<Mutex<DarmNode>>;

/// What a shortcut spent before it answered or gave up.
#[derive(Default)]
struct Spent {
    responses: Vec<Option<HostInferenceResponse>>,
}

fn header(path: &str, verified: bool, calls: usize) -> String {
    format!("path={path};verified={verified};calls={calls}")
}

/// Who checks an answer, and what is known beforehand.
#[derive(Clone, Copy)]
struct Judges<'a> {
    panel: &'a Panel,
    skills: &'a Skills,
    recalls: u32,
    /// See [`Judgement::record`].
    record: u32,
    /// Ask everyone at once: worth it when the answer took long to write.
    together: bool,
}

/// Ask the panel whether `answer` holds, a stage at a time unless `together`.
async fn check<F, Fut>(
    turn: &Turn<'_>,
    answer: &str,
    judges: Judges<'_>,
    node: &SharedNode,
    deadline: Instant,
    spent: &mut Spent,
    infer: &mut F,
) -> Checked
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let Judges {
        panel,
        skills,
        recalls,
        record,
        together,
    } = judges;
    // Arithmetic is checked by doing it.
    if let Some(value) = exact::solve(turn.topic).filter(|_| stands_alone(turn.request)) {
        return if value.agrees(answer) {
            Checked::Approved(Vec::new())
        } else {
            Checked::Refused
        };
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
        record,
    };
    let mut asked: Vec<(Member, Option<bool>)> = Vec::new();
    let stages = if together {
        vec![panel.members.clone()]
    } else {
        panel.stages()
    };
    let mut stages = stages.into_iter().peekable();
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
            return Checked::from(passed, &asked);
        }
    }
    Checked::from(false, &asked)
}

/// What the verifiers made of an answer.
enum Checked {
    /// Approved, by these members.
    Approved(Vec<String>),
    /// At least one said no.
    Refused,
    /// Not approved, but nobody said no: they failed, ran out of time or the
    /// caller left. Says nothing about the answer.
    Unknown,
}

impl Checked {
    fn from(passed: bool, asked: &[(Member, Option<bool>)]) -> Self {
        let said = |wanted| asked.iter().filter(move |(_, v)| *v == Some(wanted));
        if passed {
            Self::Approved(said(true).map(|(member, _)| member.key()).collect())
        } else if said(false).next().is_some() {
            Self::Refused
        } else {
            Self::Unknown
        }
    }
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
        passing: true,
        settled: None,
    }
}

fn is_role(message: &Value, wanted: &[&str]) -> bool {
    let role = message.get("role").and_then(Value::as_str);
    role.is_some_and(|role| wanted.contains(&role))
}

/// Nobody has spoken before, so no earlier turn ("numbers are in base 8")
/// changes what the question means.
fn stands_alone(request: &Value) -> bool {
    let messages = request.get("messages").and_then(Value::as_array);
    messages.is_some_and(|all| {
        let spoken = |m: &&Value| !is_role(m, &["system", "developer"]);
        all.iter().filter(spoken).count() == 1
    })
}

/// Nothing in the request asks for more than the value: no instructions to
/// follow, no output format, no tools.
fn plain(request: &Value) -> bool {
    let absent = |key: &str| request.get(key).is_none_or(Value::is_null);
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
        && stands_alone(request)
        && request["messages"][0]["role"] == "user"
        && request["messages"][1].is_null()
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
        passing: true,
        settled: None,
    }
}

fn cut_short(body: &Value) -> bool {
    body.pointer("/choices/0/finish_reason") == Some(&json!("length"))
}

/// One member answering before any council meets.
struct Attempt<'a> {
    author: Member,
    panel: &'a Panel,
    skills: &'a Skills,
    via: Via,
}

/// An answer its verifiers did not approve.
struct Draft {
    author: Member,
    answer: String,
    response: HostInferenceResponse,
}

/// The author's call, and the time by which its check must end.
async fn draft<F, Fut>(
    turn: &Turn<'_>,
    attempt: &Attempt<'_>,
    node: &SharedNode,
    infer: &mut F,
) -> (Option<HostInferenceResponse>, Instant)
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let call = [Call {
        member: attempt.author.clone(),
        prompt: Prompt::Original,
    }];
    let deadline = Instant::now() + council_turn::SHORTCUT_BUDGET;
    let mut batch = if attempt.via == Via::Direct {
        let limit = council_turn::DIRECT_ANSWER;
        council_turn::ask_together(turn.request, &call, node, limit, infer).await
    } else {
        council_turn::ask_all(turn.request, &call, node, deadline, infer).await
    };
    let deadline = if attempt.via == Via::Direct {
        Instant::now() + council_turn::DIRECT_CHECK
    } else {
        deadline
    };
    (batch.pop().flatten(), deadline)
}

/// One member answers; the answer stands only if the verifiers agree.
/// `Err` holds what they did not approve, if the member answered at all.
async fn alone<F, Fut>(
    turn: &Turn<'_>,
    key: Hash32,
    attempt: Attempt<'_>,
    node: &SharedNode,
    spent: &mut Spent,
    infer: &mut F,
) -> Result<Routed, Option<Box<Draft>>>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let (response, deadline) = draft(turn, &attempt, node, infer).await;
    let answer = response.as_ref().and_then(|r| assistant_text(&r.body));
    spent.responses.push(response.clone());
    let (Some(mut response), Some(answer)) = (response, answer) else {
        return Err(None);
    };
    let record = match attempt.via {
        Via::Direct => attempt
            .skills
            .accuracy_milli(&attempt.author.family(), evidence::kind(turn.topic)),
        _ => 0,
    };
    let judges = Judges {
        panel: attempt.panel,
        skills: attempt.skills,
        recalls: 0,
        record,
        together: attempt.via == Via::Direct,
    };
    let checked = if cut_short(&response.body) {
        Checked::Unknown
    } else {
        check(turn, &answer, judges, node, deadline, spent, infer).await
    };
    let Attempt { author, via, .. } = attempt;
    let mut node = lock(node);
    let refused = |author, answer, response| {
        Err(Some(Box::new(Draft {
            author,
            answer,
            response,
        })))
    };
    if matches!(checked, Checked::Unknown) {
        return refused(author, answer, response);
    }
    let passed = matches!(checked, Checked::Approved(_));
    if via == Via::Solo {
        // The gate learns what one small member can handle.
        let input = Trits::from_text(turn.topic);
        node.council.learned.escalation_taught(&input, !passed);
        node.council.save();
    }
    let (namespace, topic) = (turn.namespace, turn.topic);
    node.router
        .learn(namespace, topic, &author.family(), passed, now_ms());
    let Checked::Approved(verified_by) = checked else {
        node.router.counters.refused += 1;
        return refused(author, answer, response);
    };
    let calls = spent.responses.len();
    let path = if via == Via::Direct {
        node.router.counters.direct += 1;
        "direct"
    } else {
        node.router.counters.solo += 1;
        "solo"
    };
    node.router.record(
        key,
        Decision {
            namespace: turn.namespace.to_string(),
            question: turn.topic.to_string(),
            answer: answer.clone(),
            author: author.key(),
            author_digest: author.digest.clone(),
            path: via,
            verified_by,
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
    Ok(Routed {
        route: route_of(&author.key()),
        response,
        ok: true,
        council: None,
        router: Some(format!("{};id={}", header(path, true, calls), id.to_hex())),
        passing: false,
        settled: None,
    })
}

/// The upper tier's own answer, unapproved, when no council could do better.
/// Never remembered.
fn unapproved(
    turn: &Turn<'_>,
    draft: Draft,
    council: Option<String>,
    spent: &[Option<HostInferenceResponse>],
    node: &SharedNode,
) -> Routed {
    let Draft {
        author,
        answer,
        mut response,
    } = draft;
    if let (Some(usage), true) = (council_turn::total_usage(spent), response.body.is_object()) {
        response.body["usage"] = usage;
    }
    let id = await_outcome(&mut lock(node), turn, &answer, &author.key());
    // Those of a council are in its own header.
    let calls = spent.len() - usize::from(council.is_some());
    Routed {
        route: route_of(&author.key()),
        response,
        ok: true,
        council,
        router: Some(format!(
            "{};id={}",
            header("direct", false, calls),
            id.to_hex()
        )),
        passing: true,
        settled: None,
    }
}

fn digest_of(node: &DarmNode, model: &str) -> Option<String> {
    let children = &node.config.council.fabric.children;
    children
        .iter()
        .find(|child| child.name == model)
        .map(|child| child.sha256.clone())
}

/// Turns in which less time than this is left do not convene a council if
/// there is already an answer.
const MIN_COUNCIL_TIME: Duration = Duration::from_secs(30);

/// What the router knows by the time it needs the council.
struct Handover<'a> {
    spent: Spent,
    /// The upper tier's answer, which its verifiers did not approve.
    draft: Option<Box<Draft>>,
    skills: &'a Skills,
    started: Instant,
}

/// The full council, remembering its decision when it reached one. Without
/// one, the upper tier's own answer stands if its author has the better
/// record.
async fn convene<F, Fut>(
    turn: Turn<'_>,
    key: Hash32,
    plan: Plan,
    node: &SharedNode,
    handover: Handover<'_>,
    infer: &mut F,
) -> Option<Routed>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let Handover {
        spent,
        mut draft,
        skills,
        started,
    } = handover;
    let left = council_turn::TURN_BUDGET.saturating_sub(started.elapsed());
    // An answer that ran into the caller's length limit would do so again.
    let cut = draft.as_ref().is_some_and(|d| cut_short(&d.response.body));
    if (cut
        || left < MIN_COUNCIL_TIME
        || (draft.is_some() && !lock(node).router.council_may_help()))
        && let Some(draft) = draft.take()
    {
        return Some(unapproved(&turn, *draft, None, &spent.responses, node));
    }
    let (namespace, question) = (turn.namespace.to_string(), turn.topic.to_string());
    let request = turn.request;
    let budget = left.min(council_turn::COUNCIL_BUDGET);
    let decided = council_turn::run(turn, plan, node, budget, infer).await;
    let turn = Turn {
        request,
        topic: &question,
        namespace: &namespace,
    };
    let settled = decided.as_ref().is_some_and(|r| r.settled.is_some());
    lock(node).router.council_ended(settled);
    let Some(mut routed) = decided else {
        return draft.map(|draft| unapproved(&turn, *draft, None, &spent.responses, node));
    };
    if routed.settled.is_none()
        && let Some(draft) = draft
    {
        let record = |family: &str| skills.accuracy_milli(family, evidence::kind(&question));
        let rival = darm_council::roster::family(&routed.route.model);
        if record(&draft.author.family()) >= record(&rival) {
            lock(node).router.counters.council += 1;
            let mut all = spent.responses;
            all.push(Some(routed.response));
            return Some(unapproved(&turn, *draft, routed.council, &all, node));
        }
    }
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
        .filter(|_| stands_alone(request))
        .zip(answer.as_deref())
        .is_some_and(|(value, answer)| !value.agrees(answer));
    if wrong {
        routed.settled = None;
        routed.passing = true;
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
    let started = Instant::now();
    let deadline = started + council_turn::SHORTCUT_BUDGET;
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
            record: 0,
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
            let answer = &stored.answer;
            let judges = Judges {
                panel: &panel,
                skills: &skills,
                recalls: stored.recalls,
                record: 0,
                together: false,
            };
            let way = stored.author_family();
            let checked = check(&turn, answer, judges, node, deadline, &mut spent, infer).await;
            if matches!(checked, Checked::Approved(_)) {
                let mut held = lock(node);
                held.router.recalled(key, now_ms());
                held.router
                    .learn(turn.namespace, turn.topic, &way, true, now_ms());
                drop(held);
                return Some(replay(&turn, &stored, &spent, node));
            }
            if matches!(checked, Checked::Refused) {
                let mut node = lock(node);
                node.router.counters.refused += 1;
                node.router.revoke(key, now_ms());
                node.router
                    .learn(turn.namespace, turn.topic, &way, false, now_ms());
            }
        }
        (Route::Solo { author, panel }, _) => {
            let attempt = Attempt {
                author,
                panel: &panel,
                skills: &skills,
                via: Via::Solo,
            };
            if let Ok(kept) = alone(&turn, key, attempt, node, &mut spent, infer).await {
                return Some(kept);
            }
        }
        (Route::Direct { .. } | Route::Council, _) | (Route::Recall { .. }, None) => {}
    }
    // Too hard, or refused: one strong model before the whole council.
    let best = {
        let node = lock(node);
        let knows = Judgement {
            checks: node.config.council.router_checks,
            skills: &skills,
            kind: evidence::kind(turn.topic),
            recalls: 0,
            record: 0,
        };
        router::direct(&plan, knows)
    };
    let mut draft = None;
    if let Route::Direct { author, panel } = best {
        let attempt = Attempt {
            author,
            panel: &panel,
            skills: &skills,
            via: Via::Direct,
        };
        match alone(&turn, key, attempt, node, &mut spent, infer).await {
            Ok(kept) => return Some(kept),
            Err(refused) => draft = refused,
        }
    }
    let handover = Handover {
        spent,
        draft,
        skills: &skills,
        started,
    };
    convene(turn, key, plan, node, handover, infer).await
}
