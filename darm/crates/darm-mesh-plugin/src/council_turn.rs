//! Running a `darm` turn as a council: host inference for the calls that
//! `darm_council` asks for.
//!
//! The council only ever sees the candidates the turn was already allowed to
//! use (context policy and tier hints have been applied), has no tools, and
//! spends at most its call budget within the turn's time budget.

use crate::chat::{
    Routed, TurnOptions, append_user, assistant_text, contains_any_key, content_text,
    error_response, inject_memory, lock, route_key,
};
use crate::council_config::CouncilMode;
use crate::council_state::decision_id;
use crate::node::DarmNode;
use darm_core::time::now_ms;
use darm_council::deliberation::{Call, Deliberation, Prompt, Source, Verdict};
use darm_council::evidence;
use darm_council::roster::{self, Member, Plan, Rank};
use darm_council::ternary::Trits;
use darm_swarm::RouteKey;
use futures_util::future::join_all;
use mesh_llm_plugin::{
    HostInferenceRequest, HostInferenceResponse, VirtualModelCandidate, VirtualModelResponse,
};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type SharedNode = Arc<Mutex<DarmNode>>;

/// Time for the whole deliberation.
pub(crate) const COUNCIL_BUDGET: Duration = Duration::from_secs(120);
/// Time for a whole routed turn. A council called after shortcuts gets what
/// they left of it.
pub(crate) const TURN_BUDGET: Duration = Duration::from_secs(180);
/// Time for the upper tier's best model to answer directly: large models are
/// slow, and nothing else runs meanwhile.
pub(crate) const DIRECT_ANSWER: Duration = Duration::from_secs(80);
/// Time for the others to check a direct answer.
pub(crate) const DIRECT_CHECK: Duration = Duration::from_secs(40);
/// Time for the router's shortcut before it hands over to the council.
pub(crate) const SHORTCUT_BUDGET: Duration = Duration::from_secs(40);
/// Calls in flight at once.
const CONCURRENCY: usize = 4;
/// Below this a call is not worth splitting the remaining time for.
const MIN_CALL_TIME: Duration = Duration::from_secs(5);
/// Longest answer from a member when the caller set no limit.
const MAX_ANSWER_TOKENS: u32 = 2_048;
/// Conversation text shown to reviewers.
const MAX_QUESTION_CHARS: usize = 8_000;

/// Tool calls and media cannot be peer-reviewed as text.
fn reviewable(request: &Value) -> bool {
    let has_tools = request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    !has_tools
        && !contains_any_key(
            request,
            &["image_url", "input_image", "input_audio", "audio_url"],
        )
}

/// The council to convene for this turn, if any.
pub(crate) fn seats(
    request: &Value,
    candidates: &[VirtualModelCandidate],
    node: &SharedNode,
    options: &TurnOptions,
    query: Option<&str>,
) -> Result<Option<Plan>, VirtualModelResponse> {
    let node = lock(node);
    let settings = &node.config.council;
    let wanted = match settings.mode {
        CouncilMode::Off if options.council == Some(true) => {
            return Err(error_response(
                403,
                "the council is disabled on this node (DARM_COUNCIL=off)",
            ));
        }
        CouncilMode::Off => false,
        CouncilMode::OptIn => options.council == Some(true),
        CouncilMode::Always => options.council != Some(false),
    };
    let Some(topic) = query.filter(|_| wanted && reviewable(request)) else {
        return Ok(None);
    };
    let input = Trits::from_text(topic);
    let kind = evidence::kind(topic);
    let fabric = &settings.fabric;
    let members: Vec<Member> = candidates
        .iter()
        .filter(|c| !fabric.council.placed_only || fabric.place(&c.model_id).is_some())
        .map(|c| {
            let route = route_key(c);
            let place = fabric.place(&c.model_id);
            let mut member = Member {
                rank: place.map_or_else(
                    || Rank::classify(&c.model_id, c.parameter_count_b, &settings.reflex_patterns),
                    |(rank, _)| rank,
                ),
                group: place.map(|(_, group)| group.to_vec()).unwrap_or_default(),
                model: route.model,
                node: route.node,
                standing: 0,
                digest: fabric
                    .children
                    .iter()
                    .find(|child| child.name == c.model_id)
                    .map(|child| child.sha256.clone()),
            };
            member.standing = node.council.learned.standing(&member.key(), &input)
                + node.router.skills.standing(&member.family(), kind);
            member
        })
        .collect();
    Ok(roster::form(&members, settings.shape()))
}

/// System messages and the last few turns, bounded, newest kept.
pub(crate) fn question_text(request: &Value) -> String {
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return String::new();
    };
    let line = |m: &Value| -> Option<String> {
        let role = m.get("role")?.as_str()?;
        Some(format!("[{role}] {}", content_text(m.get("content")?)?))
    };
    let recent = messages.len().saturating_sub(6);
    let text: Vec<String> = messages
        .iter()
        .enumerate()
        .filter(|(i, m)| *i >= recent || m.get("role").and_then(Value::as_str) == Some("system"))
        .filter_map(|(_, m)| line(m))
        .collect();
    let text = text.join("\n");
    let skip = text.chars().count().saturating_sub(MAX_QUESTION_CHARS);
    text.chars().skip(skip).collect()
}

/// A member that never stops would go on using its machine after its call has
/// timed out, and slow down every later turn.
fn bounded(mut request: Value) -> Value {
    let capped = ["max_tokens", "max_completion_tokens"]
        .iter()
        .any(|key| request.get(key).is_some_and(Value::is_u64));
    if !capped && request.is_object() {
        request["max_tokens"] = json!(MAX_ANSWER_TOKENS);
    }
    request
}

/// The request body for one council call.
fn body(request: &Value, prompt: &Prompt) -> Value {
    match prompt {
        Prompt::Original => bounded(request.clone()),
        Prompt::Review {
            system,
            user,
            max_tokens,
        } => json!({
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "max_tokens": max_tokens,
            "temperature": 0,
        }),
        Prompt::Synthesis { system, user } => {
            let mut body = bounded(request.clone());
            // After the operator's system prompt, which keeps precedence.
            inject_memory(&mut body, system.clone());
            append_user(&mut body, user);
            body
        }
    }
}

fn succeeded(response: &HostInferenceResponse) -> bool {
    (200..300).contains(&response.status_code) && response.body.get("error").is_none()
}

/// Half of what is left, so a member that hangs costs its own answer and not
/// the vote that follows.
fn call_time(remaining: Duration) -> Duration {
    (remaining / 2).max(MIN_CALL_TIME).min(remaining)
}

/// One member call, timed. `None` on transport failure or timeout.
async fn ask<Fut>(call: Fut, limit: Duration) -> (Option<HostInferenceResponse>, f64)
where
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let started = Instant::now();
    let response = tokio::time::timeout(limit, call).await;
    let latency_ms = started.elapsed().as_secs_f64() * 1_000.0;
    (response.ok().and_then(Result::ok), latency_ms)
}

/// Run one batch of calls, laying pheromone for each.
pub(crate) async fn ask_all<F, Fut>(
    request: &Value,
    calls: &[Call],
    node: &SharedNode,
    deadline: Instant,
    infer: &mut F,
) -> Vec<Option<HostInferenceResponse>>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let mut responses = Vec::with_capacity(calls.len());
    for batch in calls.chunks(CONCURRENCY) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            responses.extend(batch.iter().map(|_| None));
            continue;
        }
        responses.extend(ask_together(request, batch, node, call_time(remaining), infer).await);
    }
    responses
}

/// Make these calls at once, each with this much time.
pub(crate) async fn ask_together<F, Fut>(
    request: &Value,
    calls: &[Call],
    node: &SharedNode,
    limit: Duration,
    infer: &mut F,
) -> Vec<Option<HostInferenceResponse>>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let asked: Vec<_> = calls
        .iter()
        .map(|call| {
            let member = &call.member;
            let attempt = HostInferenceRequest {
                turn_id: None,
                model_id: member.model.clone(),
                target_node_id: (!member.node.is_empty()).then(|| member.node.clone()),
                request: body(request, &call.prompt),
                timeout_ms: Some(limit.as_millis().min(u128::from(u64::MAX)) as u64),
            };
            ask(infer(attempt), limit)
        })
        .collect();
    let mut responses = Vec::with_capacity(calls.len());
    for (call, (response, latency_ms)) in calls.iter().zip(join_all(asked).await) {
        let ok = response.as_ref().is_some_and(succeeded);
        let route = RouteKey {
            node: call.member.node.clone(),
            model: call.member.model.clone(),
        };
        lock(node).record_outcome(&route, ok, latency_ms, now_ms());
        responses.push(response.filter(succeeded));
    }
    responses
}

/// Token counts across every call, so the caller sees the real cost.
pub(crate) fn total_usage(responses: &[Option<HostInferenceResponse>]) -> Option<Value> {
    let sum = |key: &str| -> u64 {
        responses
            .iter()
            .flatten()
            .filter_map(|r| r.body.pointer(&format!("/usage/{key}"))?.as_u64())
            .fold(0, u64::saturating_add)
    };
    let (prompt, completion) = (sum("prompt_tokens"), sum("completion_tokens"));
    (prompt > 0 || completion > 0).then(|| {
        json!({
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt.saturating_add(completion),
        })
    })
}

/// A decision clear enough to be worth remembering.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settled {
    pub calls: usize,
    pub levels: usize,
    pub escalated: bool,
}

pub(crate) struct Turn<'a> {
    pub request: &'a Value,
    pub topic: &'a str,
    pub namespace: &'a str,
}

/// Deliberate. `None` when the council produced no answer at all.
pub(crate) async fn run<F, Fut>(
    turn: Turn<'_>,
    plan: Plan,
    node: &SharedNode,
    budget: Duration,
    infer: &mut F,
) -> Option<Routed>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let deadline = Instant::now() + budget;
    let mut deliberation = {
        let mut node = lock(node);
        let params = node.config.council.params();
        let seed = node.council.seed(turn.topic);
        Deliberation::new(plan, question_text(turn.request), turn.topic, seed, params)
    };
    let mut responses = Vec::new();
    loop {
        let calls = deliberation.calls().to_vec();
        if calls.is_empty() {
            break;
        }
        let batch = ask_all(turn.request, &calls, node, deadline, infer).await;
        let texts = batch
            .iter()
            .map(|r| r.as_ref().and_then(|r| assistant_text(&r.body)))
            .collect();
        responses.extend(batch);
        if !deliberation.replies(texts, &mut lock(node).council.learned) {
            break;
        }
    }
    let verdict = deliberation.verdict()?.clone();
    finish(&turn, verdict, responses, node)
}

fn finish(
    turn: &Turn<'_>,
    verdict: Verdict,
    mut responses: Vec<Option<HostInferenceResponse>>,
    node: &SharedNode,
) -> Option<Routed> {
    let usage = total_usage(&responses);
    let (Source::Proposal(index) | Source::Synthesis(index)) = verdict.source;
    let mut response = responses.get_mut(index)?.take()?;
    if let (Some(usage), true) = (usage, response.body.is_object()) {
        response.body["usage"] = usage;
    }
    let synthesized = matches!(verdict.source, Source::Synthesis(_));
    let id = decision_id(turn.namespace, &verdict.text);
    let header = format!(
        "id={};levels={};calls={};escalated={};synthesized={synthesized};agreement={}",
        id.to_hex(),
        verdict.levels,
        verdict.calls,
        verdict.escalated,
        verdict.share_milli
    );
    let route = RouteKey {
        node: verdict.member.node.clone(),
        model: verdict.member.model.clone(),
    };
    let mut node = lock(node);
    let counters = &mut node.council.counters;
    counters.turns += 1;
    counters.calls += verdict.calls as u64;
    counters.escalated += u64::from(verdict.escalated);
    counters.synthesized += u64::from(synthesized);
    node.council
        .await_outcome(id, turn.topic, verdict.trace, now_ms());
    node.council.save();
    // Agreement with a quorum, or an answer written by a higher-ranked chair.
    let clear = synthesized || verdict.share_milli >= node.config.council.consensus_milli;
    let settled = clear.then_some(Settled {
        calls: verdict.calls,
        levels: verdict.levels,
        escalated: verdict.escalated,
    });
    Some(Routed {
        route,
        response,
        ok: true,
        council: Some(header),
        router: None,
        passing: settled.is_none(),
        settled,
    })
}

/// Score the council decision behind `previous_answer` by what came next.
pub(crate) fn follow_up(node: &SharedNode, namespace: &str, previous_answer: &str, next: &str) {
    let mut node = lock(node);
    if node.auto_outcome_enabled() {
        let id = decision_id(namespace, previous_answer);
        node.council.follow_up(id, next, now_ms());
        node.router.follow_up(id, next, now_ms());
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod direct_tests;
