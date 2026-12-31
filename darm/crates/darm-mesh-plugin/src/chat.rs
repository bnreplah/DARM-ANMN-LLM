//! The `darm` virtual model turn.
//!
//! 1. **Recall**: the latest user message queries the distributed memory;
//!    trusted hits are rendered into a fenced, injection-hardened system
//!    message.
//! 2. **Route**: concrete mesh models are ranked by pheromone trails
//!    (ant-colony optimization), weighted by each endpoint's CPU/GPU
//!    capacity from the compute pool, and tried in order with fallback.
//! 3. **Learn**: every attempt lays trail or danger pheromone and feeds the
//!    node's lifecycle; a successful exchange is remembered (locally unless
//!    sharing is enabled) and, when mesh-scoped, committed to the ledger.
//!
//! Callers can steer a turn with an optional `darm` object in the request,
//! which is removed before the request reaches any concrete model:
//! `{"darm": {"recall": true, "remember": true, "namespace": "team-a", "top_k": 5, "tier": "tiny"}}`.
//!
//! When the operator enables it (`DARM_COUNCIL`), step 2 can be a council
//! of several models instead of one route (see [`crate::council_turn`]).

use crate::council_turn;
use crate::ctx_runtime::{SharedCtx, lock_ctx};
use crate::node::DarmNode;
use crate::router_state::query_key;
use crate::router_turn;
use crate::wire::Outbound;
use darm_core::time::now_ms;
use darm_memory::render_context;
use darm_swarm::RouteKey;
use mesh_llm_plugin::{
    HostInferenceRequest, HostInferenceResponse, VirtualModelCandidate, VirtualModelInvocation,
    VirtualModelResponse,
};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const VIRTUAL_MODEL: &str = "darm";
const TURN_BUDGET: Duration = Duration::from_secs(120);
static TURN_SEED: AtomicU64 = AtomicU64::new(0);

/// Model tier hint (Paper 3: TinyLM 0.5–3B, Mid-Scale 7–30B, Consolidator
/// 70B+). Routing to the smallest capable tier saves compute; the hint
/// narrows candidates by advertised parameter count when any match and is
/// ignored otherwise, so it can never make a turn unservable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Tiny,
    Mid,
    Consolidator,
}

impl Tier {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "tiny" => Self::Tiny,
            "mid" => Self::Mid,
            "consolidator" => Self::Consolidator,
            _ => return None,
        })
    }

    fn contains(self, billions: f64) -> bool {
        match self {
            Self::Tiny => billions <= 3.5,
            Self::Mid => billions > 3.5 && billions <= 35.0,
            Self::Consolidator => billions > 35.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnOptions {
    pub recall: bool,
    pub remember: bool,
    pub namespace: String,
    pub top_k: usize,
    pub tier: Option<Tier>,
    /// Ask for (or refuse) a council; `None` leaves it to the operator.
    pub council: Option<bool>,
    /// `false` asks the decision router for a fresh council.
    pub router: bool,
}

/// Remove and parse the `darm` request extension.
pub fn take_options(
    request: &mut Value,
    remember_default: bool,
    top_k_default: usize,
) -> Result<TurnOptions, String> {
    let extension = request
        .as_object_mut()
        .and_then(|object| object.remove("darm"))
        .unwrap_or(Value::Null);
    let get_bool = |key: &str, default: bool| -> Result<bool, String> {
        match extension.get(key) {
            None | Some(Value::Null) => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(format!("darm.{key} must be a boolean")),
        }
    };
    if !(extension.is_null() || extension.is_object()) {
        return Err("`darm` must be an object".into());
    }
    let namespace = match extension.get("namespace") {
        None | Some(Value::Null) => "default".to_string(),
        Some(Value::String(ns)) if crate::ctx_glue::is_reserved_namespace(ns) => {
            return Err("darm.namespace `_ctx` is reserved for context anchors".into());
        }
        Some(Value::String(ns)) if !ns.is_empty() && ns.len() <= 40 => ns.clone(),
        Some(_) => return Err("darm.namespace must be a 1..=40 character string".into()),
    };
    let top_k = match extension.get("top_k") {
        None | Some(Value::Null) => top_k_default,
        Some(value) => value
            .as_u64()
            .filter(|k| *k <= 20)
            .ok_or("darm.top_k must be an integer in 0..=20")? as usize,
    };
    let tier = match extension.get("tier") {
        None | Some(Value::Null) => None,
        Some(Value::String(t)) if t == "auto" => None,
        Some(Value::String(t)) => {
            Some(Tier::parse(t).ok_or("darm.tier must be auto|tiny|mid|consolidator")?)
        }
        Some(_) => return Err("darm.tier must be a string".into()),
    };
    let council = match extension.get("council") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("darm.council must be a boolean".into()),
    };
    Ok(TurnOptions {
        council,
        router: get_bool("router", true)?,
        recall: get_bool("recall", true)?,
        remember: get_bool("remember", remember_default)?,
        namespace,
        top_k,
        tier,
    })
}

pub(crate) fn content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let text: Vec<&str> = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect();
            (!text.is_empty()).then(|| text.join("\n"))
        }
        _ => None,
    }
}

pub fn last_user_text(request: &Value) -> Option<String> {
    request
        .get("messages")?
        .as_array()?
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|m| m.get("content"))
        .and_then(content_text)
}

/// The assistant message just before the latest user message, if any: the
/// answer the user is now reacting to.
fn previous_assistant_text(request: &Value) -> Option<String> {
    let messages = request.get("messages")?.as_array()?;
    let role = |m: &Value| m.get("role").and_then(Value::as_str).map(str::to_owned);
    let last_user = messages
        .iter()
        .rposition(|m| role(m).as_deref() == Some("user"))?;
    messages[..last_user]
        .iter()
        .rev()
        .find(|m| role(m).as_deref() == Some("assistant"))
        .and_then(|m| m.get("content"))
        .and_then(content_text)
}

/// Add `text` to `message` if that is plain text from `role`. Some chat
/// templates (Gemma, Mistral) refuse two messages in a row from one role, so
/// added text joins its neighbour instead of following it.
fn joined(message: Option<&mut Value>, role: &str, text: &str) -> bool {
    let Some(message) = message.filter(|m| m.get("role").and_then(Value::as_str) == Some(role))
    else {
        return false;
    };
    let Some(before) = message.get("content").and_then(Value::as_str) else {
        return false;
    };
    message["content"] = json!(format!("{before}\n\n{text}"));
    true
}

/// Put the memory block after any leading system messages so the operator's
/// own system prompt keeps precedence. The block carries its own warning and
/// markers, so it stays distinct inside the operator's message.
pub fn inject_memory(request: &mut Value, context: String) {
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let position = messages
        .iter()
        .take_while(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .count();
    let operator = position.checked_sub(1).and_then(|i| messages.get_mut(i));
    if !joined(operator, "system", &context) {
        messages.insert(position, json!({"role": "system", "content": context}));
    }
}

/// Add an instruction as the user's last word.
pub(crate) fn append_user(request: &mut Value, text: &str) {
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    if !joined(messages.last_mut(), "user", text) {
        messages.push(json!({"role": "user", "content": text}));
    }
}

pub(crate) fn assistant_text(body: &Value) -> Option<String> {
    body.pointer("/choices/0/message/content")
        .and_then(content_text)
        .filter(|text| !text.trim().is_empty())
}

pub(crate) fn contains_any_key(value: &Value, keys: &[&str]) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, value)| keys.contains(&key.as_str()) || contains_any_key(value, keys)),
        Value::Array(values) => values.iter().any(|value| contains_any_key(value, keys)),
        _ => false,
    }
}

/// Drop candidates that cannot serve the request's modalities; prefer
/// tool-capable and non-deprioritized ones without emptying the pool.
fn eligible(
    request: &Value,
    candidates: Vec<VirtualModelCandidate>,
    tier: Option<Tier>,
) -> Vec<VirtualModelCandidate> {
    let needs_vision = contains_any_key(request, &["image_url", "input_image"]);
    let needs_audio = contains_any_key(request, &["input_audio", "audio_url"]);
    let needs_tools = request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    let mut pool: Vec<_> = candidates
        .into_iter()
        .filter(|c| (!needs_vision || c.supports_vision) && (!needs_audio || c.supports_audio))
        .collect();
    if needs_tools && pool.iter().any(|c| c.supports_tools) {
        pool.retain(|c| c.supports_tools);
    }
    if pool.iter().any(|c| !c.deprioritized) {
        pool.retain(|c| !c.deprioritized);
    }
    if let Some(tier) = tier {
        let in_tier =
            |c: &VirtualModelCandidate| c.parameter_count_b.is_some_and(|b| tier.contains(b));
        if pool.iter().any(in_tier) {
            pool.retain(in_tier);
        }
    }
    pool
}

pub(crate) fn route_key(candidate: &VirtualModelCandidate) -> RouteKey {
    RouteKey {
        node: candidate.target_node_id.clone().unwrap_or_default(),
        model: candidate.model_id.clone(),
    }
}

pub fn error_response(status_code: u16, message: &str) -> VirtualModelResponse {
    VirtualModelResponse {
        status_code,
        body: json!({"error": {"message": message, "type": "darm_error"}}),
        headers: Vec::new(),
        event_stream: false,
    }
}

type SharedNode = Arc<Mutex<DarmNode>>;

pub(crate) fn lock(node: &SharedNode) -> std::sync::MutexGuard<'_, DarmNode> {
    node.lock().expect("darm node lock")
}

/// What a turn prepared before routing.
struct Prepared {
    options: TurnOptions,
    requested_stream: bool,
    budget_chars: usize,
}

/// A route that produced a final (non-retryable) response.
pub(crate) struct Routed {
    pub(crate) route: RouteKey,
    pub(crate) response: HostInferenceResponse,
    pub(crate) ok: bool,
    /// `x-darm-council` header value when a council produced the answer.
    pub(crate) council: Option<String>,
    /// `x-darm-router` header value when the decision router chose the path.
    pub(crate) router: Option<String>,
    /// Not to be remembered: stored or computed already, or nobody approved it.
    pub(crate) passing: bool,
    /// Set by a council that reached a clear decision.
    pub(crate) settled: Option<council_turn::Settled>,
}

/// Validate the request and strip the `darm` and `stream` fields.
fn prepare(request: &mut Value, node: &SharedNode) -> Result<Prepared, VirtualModelResponse> {
    match request.get("messages") {
        Some(Value::Array(messages)) if !messages.is_empty() => {}
        _ => {
            return Err(error_response(
                400,
                "darm requires a non-empty `messages` array",
            ));
        }
    }
    let (remember_default, top_k_default, budget_chars) = {
        let node = lock(node);
        (
            node.config.remember,
            node.config.recall_top_k,
            node.config.recall_budget_chars,
        )
    };
    let options = take_options(request, remember_default, top_k_default)
        .map_err(|message| error_response(400, &message))?;
    let requested_stream = request
        .as_object_mut()
        .and_then(|o| o.remove("stream"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(Prepared {
        options,
        requested_stream,
        budget_chars,
    })
}

/// Phase 1: inject recalled memories. Returns their ids and contents.
fn recall_into(
    request: &mut Value,
    query: Option<&str>,
    node: &SharedNode,
    prepared: &Prepared,
) -> Vec<(darm_core::Hash32, String)> {
    let options = &prepared.options;
    let Some(query) = query.filter(|_| options.recall && options.top_k > 0) else {
        return Vec::new();
    };
    let now = now_ms();
    let mut node = lock(node);
    // The user's message is also their reaction to the previous answer.
    if let Some(previous) = previous_assistant_text(request) {
        node.auto_follow_up(&options.namespace, &previous, query, now);
    }
    let hits = node.recall(query, &options.namespace, options.top_k, now);
    if let Some(context) = render_context(&hits, prepared.budget_chars) {
        inject_memory(request, context);
    }
    hits.into_iter().map(|h| (h.id, h.record.content)).collect()
}

/// Phase 2a: order candidate routes by pheromone desirability.
///
/// The heuristic combines model size with the serving endpoint's place in
/// the compute pool: faster, idler hardware scores higher, and phones on
/// battery score lower so the mesh spares them.
fn rank(node: &SharedNode, candidates: &[VirtualModelCandidate]) -> Vec<RouteKey> {
    let now = now_ms();
    let node = lock(node);
    let routes: Vec<(RouteKey, f64)> = candidates
        .iter()
        .map(|c| {
            let size = c.parameter_count_b.map_or(1.0, |b| b.max(0.5).sqrt());
            let compute = c
                .target_node_id
                .as_deref()
                .map_or(1.0, |peer| node.route_factor(peer, now));
            (route_key(c), size * compute)
        })
        .collect();
    let seed = now ^ TURN_SEED.fetch_add(1, Ordering::Relaxed).rotate_left(32);
    node.rank_routes(&routes, now, seed)
}

/// Phase 2b: try routes in order, laying pheromone for every attempt.
async fn route_turn<F, Fut>(
    request: &Value,
    order: Vec<RouteKey>,
    node: &SharedNode,
    infer: &mut F,
) -> Result<Routed, VirtualModelResponse>
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let deadline = Instant::now() + TURN_BUDGET;
    let mut last_failure = error_response(504, "darm turn timed out");
    for route in order {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let started = Instant::now();
        let attempt = HostInferenceRequest {
            turn_id: None,
            model_id: route.model.clone(),
            target_node_id: (!route.node.is_empty()).then(|| route.node.clone()),
            request: request.clone(),
            timeout_ms: Some(remaining.as_millis().min(u128::from(u64::MAX)) as u64),
        };
        let outcome = tokio::time::timeout(remaining, infer(attempt)).await;
        let latency_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let response = match outcome {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                lock(node).record_outcome(&route, false, latency_ms, now_ms());
                last_failure =
                    error_response(502, &format!("route {} failed: {error}", route.model));
                continue;
            }
            Err(_) => {
                lock(node).record_outcome(&route, false, latency_ms, now_ms());
                break;
            }
        };
        let ok = (200..300).contains(&response.status_code) && response.body.get("error").is_none();
        lock(node).record_outcome(&route, ok, latency_ms, now_ms());
        if matches!(response.status_code, 502..=504) {
            last_failure = VirtualModelResponse {
                status_code: response.status_code,
                body: response.body,
                headers: Vec::new(),
                event_stream: false,
            };
            continue;
        }
        return Ok(Routed {
            route,
            response,
            ok,
            council: None,
            router: None,
            passing: false,
            settled: None,
        });
    }
    Err(last_failure)
}

/// Phase 3: remember a successful exchange and frame the response.
fn learn(
    node: &SharedNode,
    routed: Routed,
    query: Option<&str>,
    recalled: &[(darm_core::Hash32, String)],
    prepared: &Prepared,
) -> (VirtualModelResponse, Vec<Outbound>) {
    let Routed {
        route,
        response,
        ok,
        council,
        router,
        passing,
        settled: _,
    } = routed;
    let mut node = lock(node);
    let mut headers = vec![
        ("x-darm-memories".to_string(), recalled.len().to_string()),
        ("x-darm-route".to_string(), route.model.clone()),
        ("x-darm-node".to_string(), node.node_id().short()),
    ];
    if let Some(council) = council {
        headers.push(("x-darm-council".into(), council));
    }
    if let Some(router) = router {
        headers.push(("x-darm-router".into(), router));
    }
    if let Some(served_by) = &response.served_by {
        headers.push(("x-mesh-served-by".into(), served_by.clone()));
    }
    let mut outbound = Vec::new();
    let options = &prepared.options;
    if ok && let (Some(user), Some(answer)) = (query, assistant_text(&response.body)) {
        node.auto_after_turn(&options.namespace, user, &answer, recalled, now_ms());
    }
    if ok
        && options.remember
        && !passing
        && let (Some(user), Some(answer)) = (query, assistant_text(&response.body))
    {
        match node.remember_exchange(user, &answer, &route.model, &options.namespace, now_ms()) {
            Ok((id, out)) => {
                headers.push(("x-darm-memory-id".into(), id.to_hex()));
                outbound = out;
            }
            Err(error) => tracing::debug!(%error, "darm could not remember exchange"),
        }
    }
    let mut body = response.body;
    if body.is_object() {
        body["model"] = Value::String(VIRTUAL_MODEL.into());
    }
    (
        VirtualModelResponse {
            status_code: response.status_code,
            body,
            headers,
            event_stream: prepared.requested_stream,
        },
        outbound,
    )
}

/// Run one turn without the context fabric (see [`handle_with`]).
pub async fn handle<F, Fut>(
    invocation: VirtualModelInvocation,
    node: SharedNode,
    infer: F,
) -> (VirtualModelResponse, Vec<Outbound>)
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    handle_with(invocation, node, None, infer).await
}

/// Context options of a turn: `{"darm": {"ctx": ["ns"], "ctx_required": false}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CtxOptions {
    pub namespaces: Vec<String>,
    pub required: bool,
}

/// Read (without removing) the context options of a request.
pub fn peek_ctx_options(request: &Value) -> Result<CtxOptions, String> {
    let Some(extension) = request.get("darm").filter(|v| v.is_object()) else {
        return Ok(CtxOptions::default());
    };
    let namespaces = match extension.get("ctx") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.len() <= 8 => items
            .iter()
            .map(|item| match item.as_str() {
                Some(name) if darm_context::NamespaceName::parse(name).is_ok() => {
                    Ok(name.to_string())
                }
                _ => Err("darm.ctx must list valid namespace names (never _ctx)".to_string()),
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("darm.ctx must be an array of at most 8 namespaces".into()),
    };
    let required = match extension.get("ctx_required") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("darm.ctx_required must be a boolean".into()),
    };
    Ok(CtxOptions {
        namespaces,
        required,
    })
}

fn is_local(candidate: &VirtualModelCandidate, mesh_peer: Option<&str>) -> bool {
    match candidate.target_node_id.as_deref() {
        None | Some("") => true,
        Some(target) => mesh_peer == Some(target),
    }
}

/// Expand `darm://ctx/` references in `user` messages only. Returns the
/// `x-darm-ctx` header value. Fails closed: an unauthorised namespace is
/// 403, an unresolved reference with `ctx_required` is 424, and namespaces
/// that forbid remote inference restrict the turn to local models.
fn expand_ctx_phase(
    request: &mut Value,
    candidates: &mut Vec<VirtualModelCandidate>,
    node: &SharedNode,
    ctx: &SharedCtx,
    opts: &CtxOptions,
) -> Result<String, VirtualModelResponse> {
    let mesh_peer = lock(node).compute.mesh_peer.clone();
    let mut rt = lock_ctx(ctx).map_err(|_| error_response(500, "context state is unavailable"))?;
    let names: Vec<darm_context::NamespaceName> = opts
        .namespaces
        .iter()
        .filter_map(|n| darm_context::NamespaceName::parse(n).ok())
        .collect();
    if names.iter().any(|n| !rt.api_allowed.contains(n)) {
        return Err(error_response(
            403,
            "a requested context namespace is not available to API callers",
        ));
    }
    let local_only = names
        .iter()
        .any(|n| !rt.store.policy().policy(n).remote_inference);
    if local_only {
        candidates.retain(|c| is_local(c, mesh_peer.as_deref()));
        if candidates.is_empty() {
            return Err(error_response(
                403,
                "the requested context may not be sent to a remote model",
            ));
        }
    }
    let remote = !local_only
        && candidates
            .iter()
            .any(|c| !is_local(c, mesh_peer.as_deref()));
    let who = darm_context::Principal::Api {
        allowed: names.clone(),
    };
    let mut expand = darm_context::ExpandOptions {
        namespaces: names,
        budget_chars: rt.cfg.ctx_budget_chars,
        max_refs: rt.store.limits().max_refs_per_turn,
        remote_inference: remote,
        require_all: opts.required,
    };
    let mut total = darm_context::ExpandReport::default();
    let now = now_ms();
    let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) else {
        return Ok(String::new());
    };
    for message in messages
        .iter_mut()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
    {
        let Some(content) = message.get_mut("content") else {
            continue;
        };
        let slots: Vec<&mut Value> = match content {
            Value::String(_) => vec![content],
            Value::Array(parts) => parts.iter_mut().filter_map(|p| p.get_mut("text")).collect(),
            _ => Vec::new(),
        };
        for slot in slots {
            let Some(text) = slot.as_str() else { continue };
            let (expanded, report) =
                darm_context::expand_text(text, &mut rt.store, &who, &expand, now);
            total.found += report.found;
            total.resolved += report.resolved;
            total.denied += report.denied;
            total.missing.extend(report.missing);
            total.failed |= report.failed;
            expand.max_refs = expand.max_refs.saturating_sub(report.found);
            expand.budget_chars = expand.budget_chars.saturating_sub(
                expanded
                    .chars()
                    .count()
                    .saturating_sub(text.chars().count()),
            );
            *slot = Value::String(expanded);
        }
    }
    if total.failed {
        let code = if total.denied > 0 { 403 } else { 424 };
        return Err(error_response(code, "required context is unavailable"));
    }
    Ok(format!(
        "found={};resolved={};denied={};missing={}",
        total.found,
        total.resolved,
        total.denied,
        total.missing.len()
    ))
}

/// Archive a finished exchange in the configured scribe namespace. Best
/// effort and model-free; never fails the turn.
fn scribe_exchange(ctx: &SharedCtx, user: &str, answer: &str) {
    let Ok(mut rt) = lock_ctx(ctx) else { return };
    let Some(name) = rt.cfg.ctx_scribe_namespace.clone() else {
        return;
    };
    let Ok(ns) = darm_context::NamespaceName::parse(&name) else {
        return;
    };
    let now = now_ms();
    let draft = darm_context::SegmentDraft {
        text: format!(
            "User: {}\nAssistant: {}",
            truncate_chars(user, 4_000),
            truncate_chars(answer, 8_000)
        ),
        start_ms: now,
        participants: vec!["assistant".into(), "user".into()],
        summary: String::new(),
        concepts: Vec::new(),
        affect: None,
    };
    let local = rt.local;
    if let Err(error) =
        rt.store
            .scribe_ingest(&darm_context::Principal::Operator, &ns, draft, local, now)
    {
        tracing::debug!(%error, "darm scribe skipped");
    }
}

fn truncate_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// Run one turn. `infer` performs host inference (injected for tests).
/// With a context runtime, `darm.ctx` references are expanded before the
/// model sees the prompt (phase 1b), and a successful exchange is archived
/// when a scribe namespace is configured.
pub async fn handle_with<F, Fut>(
    mut invocation: VirtualModelInvocation,
    node: SharedNode,
    ctx: Option<SharedCtx>,
    mut infer: F,
) -> (VirtualModelResponse, Vec<Outbound>)
where
    F: FnMut(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let ctx_opts = match peek_ctx_options(&invocation.request) {
        Ok(o) => o,
        Err(message) => return (error_response(400, &message), Vec::new()),
    };
    let prepared = match prepare(&mut invocation.request, &node) {
        Ok(prepared) => prepared,
        Err(response) => return (response, Vec::new()),
    };
    // The query (and what gets remembered) is the user's text as written:
    // references, never their expansion.
    let query = last_user_text(&invocation.request);
    // The new message is also a reaction to any council answer before it.
    if let (Some(previous), Some(follow_up)) =
        (previous_assistant_text(&invocation.request), &query)
    {
        council_turn::follow_up(&node, &prepared.options.namespace, &previous, follow_up);
    }
    let mut candidates = std::mem::take(&mut invocation.candidates);
    let mut ctx_header = None;
    if !ctx_opts.namespaces.is_empty() {
        let Some(ctx_ref) = &ctx else {
            return (
                error_response(400, "the context fabric is disabled (DARM_CTX=off)"),
                Vec::new(),
            );
        };
        match expand_ctx_phase(
            &mut invocation.request,
            &mut candidates,
            &node,
            ctx_ref,
            &ctx_opts,
        ) {
            Ok(header) => ctx_header = Some(header),
            Err(response) => return (response, Vec::new()),
        }
    }
    // Hashed before recalled memories are added, which differ turn to turn.
    // Requests with expanded context are never stored or replayed.
    let routable =
        prepared.options.router && ctx_header.is_none() && lock(&node).config.council.router;
    let key = routable.then(|| query_key(&prepared.options.namespace, &invocation.request));
    let recalled = recall_into(&mut invocation.request, query.as_deref(), &node, &prepared);
    let candidates = eligible(&invocation.request, candidates, prepared.options.tier);
    if candidates.is_empty() {
        return (
            error_response(503, "no concrete model can serve this request"),
            Vec::new(),
        );
    }
    let council = match council_turn::seats(
        &invocation.request,
        &candidates,
        &node,
        &prepared.options,
        query.as_deref(),
    ) {
        Ok(plan) => plan,
        Err(response) => return (response, Vec::new()),
    };
    let order = rank(&node, &candidates);
    lock(&node).begin_request();
    let mut deliberated = None;
    if let Some(plan) = council {
        let turn = council_turn::Turn {
            request: &invocation.request,
            topic: query.as_deref().unwrap_or_default(),
            namespace: &prepared.options.namespace,
        };
        deliberated = match key {
            Some(key) => router_turn::run(turn, key, plan, &node, &mut infer).await,
            None => {
                council_turn::run(turn, plan, &node, council_turn::COUNCIL_BUDGET, &mut infer).await
            }
        };
    }
    // A council that produced nothing falls back to a single route.
    let routed = match deliberated {
        Some(routed) => Ok(routed),
        None => route_turn(&invocation.request, order, &node, &mut infer).await,
    };
    {
        let mut guard = lock(&node);
        guard.end_request();
        guard.counters.turns += 1;
        if routed.is_err() {
            guard.counters.turns_failed += 1;
        }
    }
    match routed {
        Ok(routed) => {
            let (mut response, outbound) =
                learn(&node, routed, query.as_deref(), &recalled, &prepared);
            if let Some(header) = ctx_header {
                response.headers.push(("x-darm-ctx".into(), header));
            }
            if let (Some(ctx), Some(user), Some(answer)) =
                (&ctx, &query, assistant_text(&response.body))
                && prepared.options.remember
                && (200..300).contains(&response.status_code)
            {
                scribe_exchange(ctx, user, &answer);
            }
            (response, outbound)
        }
        Err(mut failure) => {
            failure.event_stream = prepared.requested_stream && failure.status_code < 400;
            (failure, Vec::new())
        }
    }
}

#[cfg(test)]
mod tests;
