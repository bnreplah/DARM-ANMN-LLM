//! Orchestrator tools (`darm_orch_{run,status,result,cancel,approve,list}`)
//! and the executor that turns `Effect`s into work.
//!
//! Three layers authorise every action: the orchestrator policy (before an
//! effect is emitted), [`FabricTools::invoke`] (the tool registry, which
//! re-checks policy and the namespace arguments against the task's grants),
//! and the context store's namespace policy. There is no shell, filesystem,
//! URL or network tool: the registry only knows the tools listed below.

use crate::ctx_glue::{Fabric, bad};
use crate::ctx_ops::{self, ListArgs, QueryArgs, ResolveArgs};
use crate::ctx_runtime::CtxRuntime;
use darm_context::{BlobMeta, ContextRef, NamespaceName, Principal};
use darm_core::Hash32;
use darm_orchestrator::{
    Action, Cost, Decision, Effect, EffectResult, FailKind, OrchError, Plan, Policy, RunId,
    RunState, Subject, TaskId, TaskState, ToolRegistry, ToolSpec, parse_bounded,
};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use mesh_llm_plugin::{
    HostInferenceRequest, HostInferenceResponse, ManifestEntry, OperationRouter, PluginContext,
    PluginError, json_schema_operation, operation,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::future::Future;
use std::time::{Duration, Instant};

const MAX_PLAN_BYTES: usize = 512 * 1024;
/// Below the 30 s after which the host takes a plugin for dead.
const MAX_WAIT_MS: u64 = 20_000;
const MAX_TOOL_OUTPUT: usize = 256 * 1024;
/// Largest prompt (template plus inputs) one orchestrated model call may send.
const MAX_PROMPT_BYTES: usize = 1024 * 1024;
/// Floor for token accounting: a model host that under-reports usage cannot
/// make a call cheaper than one token per four bytes.
const BYTES_PER_TOKEN_FLOOR: usize = 4;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunArgs {
    /// A `Plan` (strict JSON). Empty `grants` means the operator's defaults.
    pub plan: Value,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunIdArgs {
    pub run: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResultArgs {
    pub run: String,
    pub task: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveArgs {
    pub run: String,
    pub task: String,
    pub allow: bool,
}

#[derive(Debug, Deserialize, JsonSchema, Default)]
pub struct OrchListArgs {
    #[serde(default)]
    pub limit: Option<usize>,
}

const D_RUN: &str = "Submit an orchestration plan (a DAG of tasks with budgets and grants)";
const D_STATUS: &str = "Status of an orchestration run";
const D_RESULT: &str = "Output reference and content of one finished task";
const D_CANCEL: &str = "Cancel a run; later completions are ignored";
const D_APPROVE: &str = "Release or deny a task waiting for the operator";
const D_LIST: &str = "Recent orchestration runs";

pub fn manifest_entries() -> Vec<ManifestEntry> {
    vec![
        operation::<RunArgs>("darm_orch_run", D_RUN).into(),
        operation::<RunIdArgs>("darm_orch_status", D_STATUS).into(),
        operation::<ResultArgs>("darm_orch_result", D_RESULT).into(),
        operation::<RunIdArgs>("darm_orch_cancel", D_CANCEL).into(),
        operation::<ApproveArgs>("darm_orch_approve", D_APPROVE).into(),
        operation::<OrchListArgs>("darm_orch_list", D_LIST).into(),
    ]
}

fn parse_run(text: &str) -> Result<RunId, PluginError> {
    Hash32::from_hex(text)
        .map(RunId)
        .map_err(|_| bad("run must be 64 hex characters"))
}

fn parse_task(text: &str) -> Result<TaskId, PluginError> {
    TaskId::parse(text).map_err(|_| bad("task id"))
}

fn orch_err(error: OrchError) -> PluginError {
    match error {
        OrchError::Journal(_) => PluginError::internal("orchestrator journal error"),
        other => bad(other.to_string()),
    }
}

fn orch_mut(rt: &mut CtxRuntime) -> Result<&mut darm_orchestrator::Orchestrator, PluginError> {
    rt.orch
        .as_mut()
        .ok_or_else(|| bad("orchestration is disabled (DARM_ORCH=off)"))
}

fn state_name(state: &RunState) -> String {
    match state {
        RunState::Queued => "queued".into(),
        RunState::Running => "running".into(),
        RunState::AwaitingApproval => "awaiting_approval".into(),
        RunState::Succeeded => "succeeded".into(),
        RunState::Failed(why) => format!("failed: {why}"),
        RunState::Cancelled => "cancelled".into(),
    }
}

fn task_state_name(state: &TaskState) -> String {
    match state {
        TaskState::Pending => "pending".into(),
        TaskState::Ready => "ready".into(),
        TaskState::InFlight { attempt } => format!("in_flight:{attempt}"),
        TaskState::RetryAt(at) => format!("retry_at:{at}"),
        TaskState::AwaitingApproval => "awaiting_approval".into(),
        TaskState::Succeeded => "succeeded".into(),
        TaskState::Failed(why) => format!("failed: {why}"),
        TaskState::Skipped => "skipped".into(),
        TaskState::Cancelled => "cancelled".into(),
    }
}

/// JSON view of a run (no raw outputs: references and short summaries).
pub fn status_json(rt: &CtxRuntime, run: &RunId) -> Result<Value, PluginError> {
    let orch = rt
        .orch
        .as_ref()
        .ok_or_else(|| bad("orchestration is disabled"))?;
    let s = orch.status(run).ok_or_else(|| bad("unknown run"))?;
    let tasks: Vec<Value> = s
        .tasks
        .iter()
        .map(|t| {
            json!({
                "id": t.id.as_str(),
                "state": task_state_name(&t.state),
                "attempts": t.attempts,
                "output": t.output.map(|o| o.to_string()),
                "summary": t.summary,
            })
        })
        .collect();
    Ok(json!({
        "run": run.0.to_hex(),
        "state": state_name(&s.state),
        "tasks": tasks,
        "usage": s.usage,
        "namespace": orch.run_namespace(run),
        "started_ms": s.started_ms,
        "finished_ms": s.finished_ms,
    }))
}

/// Submit a plan (the operator is the submitter).
pub fn submit(rt: &mut CtxRuntime, args: RunArgs, now_ms: u64) -> Result<RunId, PluginError> {
    let bytes = serde_json::to_vec(&args.plan).map_err(|_| bad("plan is not JSON"))?;
    let mut plan: Plan = parse_bounded(&bytes, MAX_PLAN_BYTES).map_err(orch_err)?;
    if let Some(ns) = args.namespace {
        plan.namespace = Some(ns);
    }
    let nonce = rt.fresh_nonce();
    let orch = orch_mut(rt)?;
    if plan.grants.is_empty() {
        plan.grants = orch.operator_grants().capabilities().cloned().collect();
    }
    orch.submit(Principal::Operator, plan, nonce, now_ms)
        .map_err(orch_err)
}

/// The tool registry the orchestrator calls. Read tools only plus the three
/// approval-gated writers; everything else is unknown and denied.
pub struct FabricTools {
    pub fabric: Fabric,
}

const READ_TOOLS: [&str; 5] = [
    "darm_context_resolve",
    "darm_context_query",
    "darm_context_list",
    "darm_vector_search",
    "darm_memory_search",
];
const WRITE_TOOLS: [&str; 3] = [
    "darm_context_put",
    "darm_context_ingest",
    "darm_vector_upsert",
];

impl FabricTools {
    fn namespace_of(name: &str, args: &Value) -> Option<String> {
        match name {
            "darm_vector_search" | "darm_vector_upsert" => args
                .get("collection")
                .and_then(Value::as_str)
                .and_then(|c| c.split('/').next())
                .map(str::to_string),
            "darm_context_query" => args
                .pointer("/profile/ns")
                .and_then(Value::as_str)
                .map(str::to_string),
            "darm_memory_search" => Some(
                args.get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string(),
            ),
            _ => args
                .get("namespace")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }
}

impl ToolRegistry for FabricTools {
    fn specs(&self) -> Vec<ToolSpec> {
        READ_TOOLS
            .iter()
            .map(|n| (n, false))
            .chain(WRITE_TOOLS.iter().map(|n| (n, true)))
            .map(|(name, side_effects)| ToolSpec {
                name,
                side_effects,
                max_args_bytes: 16 * 1024,
            })
            .collect()
    }

    fn invoke(
        &self,
        subject: &Subject,
        policy: &dyn Policy,
        name: &str,
        args: &Value,
    ) -> Result<Value, OrchError> {
        let write = WRITE_TOOLS.contains(&name);
        if !write && !READ_TOOLS.contains(&name) {
            return Err(OrchError::Denied("unknown tool".into()));
        }
        // Layer 2: re-check the tool, then the namespace the arguments name.
        match policy.check(subject, &Action::CallTool { name, args }) {
            Decision::Deny(code) => return Err(OrchError::Denied(code.to_string())),
            Decision::Allow | Decision::RequireApproval => {}
        }
        let ns = Self::namespace_of(name, args)
            .ok_or_else(|| OrchError::Denied("namespace required".into()))?;
        let action = if write {
            Action::WriteNs(&ns)
        } else {
            Action::ReadNs(&ns)
        };
        if policy.check(subject, &action) != Decision::Allow {
            return Err(OrchError::Denied("namespace not granted".into()));
        }
        let now = darm_core::time::now_ms();
        let result = self.fabric.with_both(|node, rt| match name {
            "darm_context_resolve" => parse_args(args).and_then(|a: ResolveArgs| ctx_ops::resolve(rt, a, now)),
            "darm_context_query" => parse_args(args).and_then(|a: QueryArgs| ctx_ops::query(rt, a, now)),
            "darm_context_list" => parse_args(args).and_then(|a: ListArgs| ctx_ops::list(rt, a)),
            "darm_context_put" => parse_args(args).and_then(|a| ctx_ops::put(rt, node, a, now)),
            "darm_context_ingest" => parse_args(args).and_then(|a| ctx_ops::ingest(rt, node, a, now)),
            "darm_vector_search" => parse_args(args).and_then(|a| crate::vector_ops::search(rt, a)),
            "darm_vector_upsert" => parse_args(args).and_then(|a| crate::vector_ops::upsert(rt, a)),
            _ => {
                let q = args.get("query").and_then(Value::as_str).unwrap_or_default();
                let hits = node.recall(q, &ns, 5, now);
                Ok(json!({"hits": hits.iter().map(|h| json!({"id": h.id, "score": h.score, "content": h.record.content})).collect::<Vec<_>>()}))
            }
        });
        result.map_err(|e| OrchError::Denied(format!("tool failed: {e}")))
    }
}

fn parse_args<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T, PluginError> {
    serde_json::from_value(args.clone())
        .map_err(|_| bad("tool arguments do not match the tool schema"))
}

fn agent_for(subject: &Subject, run_ns: &NamespaceName) -> Principal {
    Principal::Agent {
        run: subject.run.0,
        task: subject.task.as_str().to_string(),
        read: vec![run_ns.clone()],
        write: vec![run_ns.clone()],
    }
}

fn store_output(
    f: &Fabric,
    subject: &Subject,
    namespace: &str,
    text: &str,
    summary: String,
    cost: Cost,
) -> EffectResult {
    let now = darm_core::time::now_ms();
    let outcome = NamespaceName::parse(namespace)
        .map_err(|_| "namespace")
        .and_then(|ns| {
            f.with_both(|node, rt| {
                let who = agent_for(subject, &ns);
                let meta = BlobMeta {
                    media: "text/plain".into(),
                    name: None,
                    ttl_ms: None,
                };
                rt.store
                    .put(&who, &ns, text.as_bytes(), meta, node.node_id(), now)
                    .map_err(crate::ctx_glue::ctx_err)
            })
            .map_err(|_| "store")
        });
    match outcome {
        Ok((reference, _)) => EffectResult::Output {
            output: reference,
            summary: summary.chars().take(512).collect(),
            cost: Cost {
                ctx_bytes: text.len() as u64,
                ..cost
            },
        },
        Err(code) => EffectResult::Failed {
            kind: FailKind::Invalid,
            detail: format!("cannot store output ({code})"),
            cost,
        },
    }
}

fn failed(kind: FailKind, detail: &str) -> EffectResult {
    EffectResult::Failed {
        kind,
        detail: detail.to_string(),
        cost: Cost::default(),
    }
}

fn run_namespace(f: &Fabric, run: &RunId) -> Option<String> {
    f.with_ctx(|rt| Ok(rt.orch.as_ref().and_then(|o| o.run_namespace(run))))
        .ok()
        .flatten()
}

fn execute_query(
    f: &Fabric,
    ns: &str,
    subject: &Subject,
    profile: &darm_context::QueryProfile,
) -> EffectResult {
    let now = darm_core::time::now_ms();
    let who = match NamespaceName::parse(profile.ns.as_str()) {
        Ok(profile_ns) => Principal::Agent {
            run: subject.run.0,
            task: subject.task.as_str().to_string(),
            read: vec![profile_ns],
            write: vec![],
        },
        Err(_) => return failed(FailKind::Invalid, "bad namespace"),
    };
    let result = f.with_ctx(|rt| ctx_ops::run_query(rt, &who, profile, now));
    match result {
        Ok(r) => {
            let text = json!({
                "profile_id": r.profile_id.to_hex(),
                "result_digest": r.digest().to_hex(),
                "hits": r.hits.iter().map(|h| json!({"ref": h.source.to_string(), "score_milli": h.score_milli, "summary": h.summary})).collect::<Vec<_>>(),
            })
            .to_string();
            store_output(
                f,
                subject,
                ns,
                &text,
                format!("{} hits", r.hits.len()),
                Cost::default(),
            )
        }
        Err(_) => failed(FailKind::PolicyDenied, "query denied or failed"),
    }
}

fn execute_scribe(
    f: &Fabric,
    ns: &str,
    subject: &Subject,
    source: &ContextRef,
    namespace: &str,
) -> EffectResult {
    let now = darm_core::time::now_ms();
    let Ok(target) = NamespaceName::parse(namespace) else {
        return failed(FailKind::Invalid, "bad namespace");
    };
    let Ok(run_ns) = NamespaceName::parse(ns) else {
        return failed(FailKind::Invalid, "bad namespace");
    };
    let outcome = f.with_both(|node, rt| {
        let reader = Principal::Agent {
            run: subject.run.0,
            task: subject.task.as_str().to_string(),
            read: vec![run_ns.clone()],
            write: vec![target.clone()],
        };
        let resolved = rt
            .store
            .resolve(&reader, &run_ns, source, now)
            .map_err(crate::ctx_glue::ctx_err)?;
        let text = String::from_utf8_lossy(&resolved.bytes).into_owned();
        let draft = darm_context::SegmentDraft {
            text,
            start_ms: now,
            participants: vec![],
            summary: String::new(),
            concepts: vec![],
            affect: None,
        };
        rt.store
            .scribe_ingest(&reader, &target, draft, node.node_id(), now)
            .map_err(crate::ctx_glue::ctx_err)
    });
    match outcome {
        Ok((segment, reference)) => store_output(
            f,
            subject,
            ns,
            &segment.0.to_hex(),
            format!("ingested {reference}"),
            Cost::default(),
        ),
        Err(_) => failed(FailKind::PolicyDenied, "scribe denied or failed"),
    }
}

/// The model's answer and its cost, or the failure to report.
async fn ask_model<F, Fut>(
    f: &Fabric,
    ns: &str,
    infer: &F,
    effect: &Effect,
) -> Result<(String, Cost), EffectResult>
where
    F: Fn(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let Effect::Infer {
        route,
        template,
        inputs,
        max_output_tokens,
        subject,
        timeout_ms,
        ..
    } = effect
    else {
        return Err(failed(FailKind::Invalid, "not an inference effect"));
    };
    let Some(model) = route.model_prefs.first().cloned() else {
        return Err(failed(
            FailKind::Invalid,
            "v1 needs route.model_prefs[0] to name a mesh model",
        ));
    };
    let Ok(run_ns) = NamespaceName::parse(ns) else {
        return Err(failed(FailKind::Invalid, "bad namespace"));
    };
    let now = darm_core::time::now_ms();
    let who = agent_for(subject, &run_ns);
    let prompt = f.with_ctx(|rt| {
        let mut text = String::new();
        let mut refs = vec![("template".to_string(), *template)];
        refs.extend(inputs.iter().cloned());
        for (name, reference) in refs {
            let r = rt
                .store
                .resolve(&who, &run_ns, &reference, now)
                .map_err(crate::ctx_glue::ctx_err)?;
            text.push_str(&format!(
                "{name}:\n{}\n\n",
                String::from_utf8_lossy(&r.bytes)
            ));
            if text.len() > MAX_PROMPT_BYTES {
                return Err(bad("prompt is too large"));
            }
        }
        Ok(text)
    });
    let Ok(prompt) = prompt else {
        return Err(failed(
            FailKind::Invalid,
            "input reference could not be resolved",
        ));
    };
    let prompt_len = prompt.len();
    let request = json!({
        "model": model,
        "max_tokens": max_output_tokens,
        "messages": [{"role": "user", "content": prompt}],
    });
    let attempt = HostInferenceRequest {
        turn_id: None,
        model_id: model,
        target_node_id: None,
        request,
        timeout_ms: Some(u64::from(*timeout_ms)),
    };
    let floor = |bytes: usize| u64::try_from(bytes / BYTES_PER_TOKEN_FLOOR).unwrap_or(u64::MAX);
    // A call that fails was still made, and may have used the model.
    let unanswered = |kind, detail: &str| EffectResult::Failed {
        kind,
        detail: detail.to_string(),
        cost: Cost {
            llm_calls: 1,
            prompt_tokens: floor(prompt_len),
            ..Cost::default()
        },
    };
    let response = match infer(attempt).await {
        Ok(r) => r,
        Err(_) => return Err(unanswered(FailKind::Transport, "inference failed")),
    };
    if !(200..300).contains(&response.status_code) {
        let kind = if response.status_code >= 500 {
            FailKind::ModelError
        } else {
            FailKind::Invalid
        };
        return Err(unanswered(kind, "model returned an error"));
    }
    let answer = response
        .body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let used = |p: &str| {
        response
            .body
            .pointer(p)
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    // SECURITY: usage numbers come from a (possibly remote) model host. Take
    // the larger of what it reports and a floor derived from the bytes we
    // actually sent and received, so under-reporting cannot dodge the budget.
    let cost = Cost {
        llm_calls: 1,
        prompt_tokens: used("/usage/prompt_tokens").max(floor(prompt_len)),
        completion_tokens: used("/usage/completion_tokens").max(floor(answer.len())),
        ..Cost::default()
    };
    Ok((answer, cost))
}

/// The JSON of a sub-plan, without the code fence models put around it.
/// Everything else about it is parsed strictly.
fn unfenced(answer: &str) -> &str {
    let text = answer.trim();
    let inner = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|rest| rest.strip_suffix("```"));
    inner.map_or(text, str::trim)
}

fn is_supervisor(f: &Fabric, run: &RunId, task: &TaskId) -> bool {
    f.with_ctx(|rt| Ok(rt.orch.as_ref().is_some_and(|o| o.is_supervisor(run, task))))
        .unwrap_or(false)
}

/// Execute one effect and report it back; returns the follow-up effects.
async fn execute<F, Fut>(f: &Fabric, infer: &F, effect: Effect) -> Vec<Effect>
where
    F: Fn(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let (run, task) = (effect.run(), effect.task().clone());
    let attempt = match &effect {
        Effect::Infer { attempt, .. }
        | Effect::CallTool { attempt, .. }
        | Effect::Query { attempt, .. }
        | Effect::Recall { attempt, .. }
        | Effect::Scribe { attempt, .. } => *attempt,
        Effect::AwaitApproval { .. } => return Vec::new(),
    };
    let Some(ns) = run_namespace(f, &run) else {
        return Vec::new();
    };
    let result = match &effect {
        Effect::Query {
            profile, subject, ..
        } => execute_query(f, &ns, subject, profile),
        Effect::Scribe {
            source,
            namespace,
            subject,
            ..
        } => execute_scribe(f, &ns, subject, source, namespace),
        Effect::Infer { subject, .. } => match ask_model(f, &ns, infer, &effect).await {
            Err(failure) => failure,
            Ok((plan, cost)) if is_supervisor(f, &run, &task) => {
                let now = darm_core::time::now_ms();
                let spliced = f.with_ctx(|rt| {
                    let json = unfenced(&plan).as_bytes();
                    // A rejected sub-plan is recorded as the task's failure.
                    let orch = rt.orch.as_mut();
                    Ok(orch
                        .and_then(|o| o.complete_plan(run, &task, attempt, json, cost, now).ok()))
                });
                return spliced.ok().flatten().unwrap_or_default();
            }
            Ok((answer, cost)) => {
                let summary = answer.chars().take(200).collect();
                store_output(f, subject, &ns, &answer, summary, cost)
            }
        },
        Effect::CallTool {
            name,
            args,
            subject,
            ..
        } => {
            let tools = FabricTools { fabric: f.clone() };
            match f.with_ctx(|rt| Ok(crate::ctx_runtime::orch_policy(&rt.cfg))) {
                Err(_) => failed(FailKind::Invalid, "orchestrator policy is unavailable"),
                Ok(policy) => match tools.invoke(subject, &policy, name, args) {
                    Ok(value) => {
                        let text = value.to_string();
                        if text.len() > MAX_TOOL_OUTPUT {
                            failed(FailKind::Invalid, "tool output too large")
                        } else {
                            store_output(
                                f,
                                subject,
                                &ns,
                                &text,
                                format!("{name} ok"),
                                Cost {
                                    tool_calls: 1,
                                    ..Cost::default()
                                },
                            )
                        }
                    }
                    Err(_) => failed(FailKind::PolicyDenied, "tool denied or failed"),
                },
            }
        }
        // Not wired in v1: the loop library is tested, the model-driven
        // executor is not (PLAN.md section 10 lists model behaviour as unverifiable).
        Effect::Recall { .. } => failed(FailKind::Invalid, "recall executor is not wired in v1"),
        Effect::AwaitApproval { .. } => return Vec::new(),
    };
    let now = darm_core::time::now_ms();
    f.with_ctx(|rt| {
        Ok(rt
            .orch
            .as_mut()
            .and_then(|o| o.complete(run, &task, attempt, result, now).ok()))
    })
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Execute what is due until nothing is left to do now. Effects run at the
/// same time; the orchestrator hands out no more than its limits allow.
pub async fn drive<F, Fut>(f: &Fabric, infer: &F)
where
    F: Fn(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    drive_from(f, infer, Vec::new()).await;
}

/// Like [`drive`], starting with effects a call already returned (the
/// orchestrator has recorded them as dispatched, so they must be executed).
pub async fn drive_from<F, Fut>(f: &Fabric, infer: &F, initial: Vec<Effect>)
where
    F: Fn(HostInferenceRequest) -> Fut,
    Fut: Future<Output = anyhow::Result<HostInferenceResponse>>,
{
    let mut running = FuturesUnordered::new();
    let mut due = initial;
    loop {
        let now = darm_core::time::now_ms();
        let polled = f.with_ctx(|rt| Ok(rt.orch.as_mut().map(|o| o.poll(now)).unwrap_or_default()));
        due.extend(polled.unwrap_or_default());
        for effect in due.drain(..) {
            running.push(execute(f, infer, effect));
        }
        match running.next().await {
            Some(follow_ups) => due = follow_ups,
            None => return,
        }
    }
}

/// Drive in the background: a run may take far longer than a request may.
pub fn spawn_drive(f: &Fabric, context: &PluginContext<'_>, initial: Vec<Effect>) {
    let (f, context) = (f.clone(), context.owned());
    tokio::spawn(async move {
        let infer = |request| context.infer(request);
        drive_from(&f, &infer, initial).await;
    });
}

/// Start `initial` and whatever is due, and report the run once it stops or
/// `wait` is over. It goes on in the background.
async fn follow(
    f: &Fabric,
    context: &PluginContext<'_>,
    run: &RunId,
    mut initial: Vec<Effect>,
    wait: Duration,
) -> Result<Value, PluginError> {
    let deadline = Instant::now() + wait;
    loop {
        spawn_drive(f, context, std::mem::take(&mut initial));
        let status = f.with_ctx(|rt| status_json(rt, run))?;
        let working = matches!(status["state"].as_str(), Some("queued" | "running"));
        if !working || Instant::now() >= deadline {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub fn register(router: &mut OperationRouter, fabric: &Fabric) {
    use darm_core::time::now_ms;
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<RunArgs>("darm_orch_run", D_RUN),
        move |args: RunArgs, context| {
            let f = f.clone();
            let infer_context = context.owned();
            Box::pin(async move {
                let wait = args.wait_ms.unwrap_or(0).min(MAX_WAIT_MS);
                let run = f.with_ctx(|rt| submit(rt, args, now_ms()))?;
                follow(
                    &f,
                    &infer_context,
                    &run,
                    Vec::new(),
                    Duration::from_millis(wait),
                )
                .await
            })
        },
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<RunIdArgs>("darm_orch_status", D_STATUS),
        move |a: RunIdArgs, _c| {
            let f = f.clone();
            Box::pin(async move { f.with_ctx(|rt| status_json(rt, &parse_run(&a.run)?)) })
        },
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<RunIdArgs>("darm_orch_cancel", D_CANCEL),
        move |a: RunIdArgs, _c| {
            let f = f.clone();
            Box::pin(async move {
                let run = parse_run(&a.run)?;
                f.with_ctx(|rt| orch_mut(rt)?.cancel(run, now_ms()).map_err(orch_err))?;
                Ok(json!({"cancelled": true}))
            })
        },
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<ApproveArgs>("darm_orch_approve", D_APPROVE),
        move |a: ApproveArgs, context| {
            let f = f.clone();
            let infer_context = context.owned();
            Box::pin(async move {
                let (run, task) = (parse_run(&a.run)?, parse_task(&a.task)?);
                let effects = f.with_ctx(|rt| {
                    orch_mut(rt)?
                        .approve(run, &task, a.allow, now_ms())
                        .map_err(orch_err)
                })?;
                let wait = Duration::from_millis(MAX_WAIT_MS);
                follow(&f, &infer_context, &run, effects, wait).await
            })
        },
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<OrchListArgs>("darm_orch_list", D_LIST),
        move |a: OrchListArgs, _c| {
            let f = f.clone();
            Box::pin(async move {
                f.with_ctx(|rt| {
                    let rows: Vec<Value> = orch_mut(rt)?
                        .list(a.limit.unwrap_or(20).clamp(1, 100))
                        .into_iter()
                        .map(|(id, st)| json!({"run": id.0.to_hex(), "state": state_name(&st)}))
                        .collect();
                    Ok(json!({"runs": rows}))
                })
            })
        },
    );
    let f = fabric.clone();
    router.add_json(
        json_schema_operation::<ResultArgs>("darm_orch_result", D_RESULT),
        move |a: ResultArgs, _c| {
            let f = f.clone();
            Box::pin(async move { f.with_ctx(|rt| task_result(rt, &a, now_ms())) })
        },
    );
}

/// `darm_orch_result`: the output reference, summary and (bounded) content.
pub fn task_result(rt: &mut CtxRuntime, a: &ResultArgs, now_ms: u64) -> Result<Value, PluginError> {
    let (run, task) = (parse_run(&a.run)?, parse_task(&a.task)?);
    let status = rt
        .orch
        .as_ref()
        .and_then(|o| o.status(&run))
        .ok_or_else(|| bad("unknown run"))?;
    let t = status
        .tasks
        .iter()
        .find(|t| t.id == task)
        .ok_or_else(|| bad("unknown task"))?;
    let ns = rt
        .orch
        .as_ref()
        .and_then(|o| o.run_namespace(&run))
        .ok_or_else(|| bad("unknown run"))?;
    let mut out = json!({"ref": t.output.map(|o| o.to_string()), "summary": t.summary});
    if let Some(reference) = t.output {
        let args = ResolveArgs {
            reference: reference.to_string(),
            namespace: ns,
            max_bytes: a.max_bytes,
        };
        let content = ctx_ops::resolve(rt, args, now_ms)?;
        out["content"] = content.get("content").cloned().unwrap_or(Value::Null);
    }
    Ok(out)
}
