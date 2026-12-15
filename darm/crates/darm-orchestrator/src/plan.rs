use crate::budget::Budget;
use crate::engine::OrchLimits;
use crate::error::{OrchError, Result};
use crate::jsonguard::{canonical_json, value_within_depth};
use crate::policy::Capability;
use darm_context::{ContextRef, NamespaceName, QueryProfile};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// References travel in plans as `darm://ctx/<hash>[#range]` strings.
mod refstr {
    use darm_context::ContextRef;
    use serde::{Deserialize, Deserializer, Serializer};
    use std::str::FromStr;

    pub fn serialize<S: Serializer>(value: &ContextRef, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<ContextRef, D::Error> {
        let text = String::deserialize(d)?;
        ContextRef::from_str(&text)
            .map_err(|_| serde::de::Error::custom("malformed darm://ctx reference"))
    }
}

/// `[a-z0-9_-]{1,32}`
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TaskId(String);

impl TaskId {
    pub fn parse(s: &str) -> Result<Self> {
        let ok = !s.is_empty()
            && s.len() <= 32
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if ok {
            Ok(Self(s.to_string()))
        } else {
            Err(OrchError::InvalidPlan("task id".into()))
        }
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for TaskId {
    type Error = OrchError;
    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<TaskId> for String {
    fn from(value: TaskId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunId(pub Hash32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Tiny,
    Mid,
    Consolidator,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteHint {
    #[serde(default)]
    pub tier: Option<Tier>,
    #[serde(default)]
    pub model_prefs: Vec<String>,
    #[serde(default)]
    pub avoid_models: Vec<String>,
    #[serde(default)]
    pub prefer_local: bool,
    #[serde(default)]
    pub needs_tools: bool,
    #[serde(default)]
    pub needs_vision: bool,
    #[serde(default)]
    pub distinct_from: Option<TaskId>,
    #[serde(default)]
    pub max_latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Source {
    Ref {
        #[serde(with = "refstr")]
        r#ref: ContextRef,
    },
    Task {
        task: TaskId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub name: String,
    pub source: Source,
}

/// Prompts carry references: template and inputs are `darm://ctx/...` refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptSpec {
    #[serde(with = "refstr")]
    pub template: ContextRef,
    #[serde(default)]
    pub inputs: Vec<Input>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskKind {
    Llm {
        prompt: PromptSpec,
        #[serde(default)]
        route: RouteHint,
        max_output_tokens: u32,
    },
    Tool {
        name: String,
        args: serde_json::Value,
        #[serde(default)]
        idempotent: bool,
    },
    /// Deterministic query over the structured memory (no model).
    Query {
        profile: QueryProfile,
    },
    /// Capped agentic recall loop (intent, profile, execute, evaluate).
    Recall {
        question: String,
        namespace: String,
        max_iterations: u8,
        #[serde(default)]
        route: RouteHint,
    },
    /// Index content into the memory (scribe role).
    Scribe {
        #[serde(with = "refstr")]
        source: ContextRef,
        namespace: String,
    },
    Plan {
        prompt: PromptSpec,
        #[serde(default)]
        route: RouteHint,
        max_new_tasks: u16,
    },
    Approval {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnFail {
    FailRun,
    SkipDependents,
    Continue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    /// 1..=5
    pub max_attempts: u8,
    pub base_ms: u32,
    pub cap_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSpec {
    pub id: TaskId,
    pub kind: TaskKind,
    #[serde(default)]
    pub deps: Vec<TaskId>,
    #[serde(default)]
    pub retry: Option<RetryPolicy>,
    #[serde(default)]
    pub timeout_ms: Option<u32>,
    #[serde(default)]
    pub on_fail: Option<OnFail>,
    #[serde(default)]
    pub grants: Option<Vec<Capability>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub name: String,
    pub tasks: Vec<TaskSpec>,
    #[serde(default)]
    pub budget: Option<Budget>,
    #[serde(default)]
    pub grants: Vec<Capability>,
    #[serde(default)]
    pub namespace: Option<String>,
}

/// Limits that are not part of [`OrchLimits`] (they are format limits).
pub const MAX_PLAN_NAME: usize = 64;
pub const MAX_INPUTS: usize = 16;
pub const MAX_TOOL_ARGS_BYTES: usize = 16 * 1024;
pub const MAX_QUESTION_CHARS: usize = 4_000;
pub const MAX_APPROVAL_MESSAGE: usize = 512;
pub const MAX_OUTPUT_TOKENS: u32 = 32_768;
pub const MAX_TASK_TIMEOUT_MS: u32 = 600_000;
const MAX_ROUTE_ITEMS: usize = 8;
const MAX_ROUTE_STR: usize = 128;
const MAX_ARG_DEPTH: usize = 16;

fn bad(what: &str) -> OrchError {
    OrchError::InvalidPlan(what.to_string())
}

fn validate_route(route: &RouteHint, known: &BTreeSet<&TaskId>) -> Result<()> {
    if route.model_prefs.len() > MAX_ROUTE_ITEMS || route.avoid_models.len() > MAX_ROUTE_ITEMS {
        return Err(OrchError::LimitExceeded("route hint entries"));
    }
    let long = route
        .model_prefs
        .iter()
        .chain(&route.avoid_models)
        .any(|m| m.len() > MAX_ROUTE_STR || m.chars().any(char::is_control));
    if long {
        return Err(bad("route model name"));
    }
    if let Some(other) = &route.distinct_from
        && !known.contains(other)
    {
        return Err(bad("distinct_from names an unknown task"));
    }
    Ok(())
}

fn validate_prompt(prompt: &PromptSpec, deps: &[TaskId]) -> Result<()> {
    if prompt.inputs.len() > MAX_INPUTS {
        return Err(OrchError::LimitExceeded("prompt inputs"));
    }
    let mut names = BTreeSet::new();
    for input in &prompt.inputs {
        let ok = !input.name.is_empty()
            && input.name.len() <= 24
            && input
                .name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !ok || !names.insert(input.name.as_str()) {
            return Err(bad("input name"));
        }
        if let Source::Task { task } = &input.source
            && !deps.contains(task)
        {
            return Err(bad("input from a task that is not a dependency"));
        }
    }
    Ok(())
}

fn validate_kind(
    kind: &TaskKind,
    task: &TaskSpec,
    known: &BTreeSet<&TaskId>,
    limits: &OrchLimits,
) -> Result<()> {
    match kind {
        TaskKind::Llm {
            prompt,
            route,
            max_output_tokens,
        } => {
            if *max_output_tokens == 0 || *max_output_tokens > MAX_OUTPUT_TOKENS {
                return Err(bad("max_output_tokens"));
            }
            validate_prompt(prompt, &task.deps)?;
            validate_route(route, known)
        }
        TaskKind::Tool { name, args, .. } => {
            if !crate::policy::tool_name_ok(name) {
                return Err(bad("tool name"));
            }
            if !value_within_depth(args, MAX_ARG_DEPTH) {
                return Err(OrchError::LimitExceeded("tool args depth"));
            }
            let size = serde_json::to_vec(args).map_or(usize::MAX, |v| v.len());
            if size > MAX_TOOL_ARGS_BYTES {
                return Err(OrchError::LimitExceeded("tool args bytes"));
            }
            Ok(())
        }
        TaskKind::Query { profile } => profile.validate().map_err(|_| bad("query profile")),
        TaskKind::Recall {
            question,
            namespace,
            max_iterations,
            route,
        } => {
            let chars = question.chars().count();
            if chars == 0 || chars > MAX_QUESTION_CHARS {
                return Err(bad("recall question"));
            }
            if *max_iterations == 0 || *max_iterations > crate::recall::HARD_MAX_ITERATIONS {
                return Err(bad("recall max_iterations"));
            }
            NamespaceName::parse(namespace).map_err(|_| bad("namespace"))?;
            validate_route(route, known)
        }
        TaskKind::Scribe { namespace, .. } => NamespaceName::parse(namespace)
            .map(|_| ())
            .map_err(|_| bad("namespace")),
        TaskKind::Plan {
            prompt,
            route,
            max_new_tasks,
        } => {
            if *max_new_tasks == 0 || usize::from(*max_new_tasks) > limits.max_spawn_tasks {
                return Err(bad("max_new_tasks"));
            }
            validate_prompt(prompt, &task.deps)?;
            validate_route(route, known)
        }
        TaskKind::Approval { message } => {
            if message.chars().count() > MAX_APPROVAL_MESSAGE {
                return Err(bad("approval message"));
            }
            Ok(())
        }
    }
}

pub(crate) fn validate_task(
    task: &TaskSpec,
    known: &BTreeSet<&TaskId>,
    limits: &OrchLimits,
) -> Result<()> {
    if task.deps.len() > limits.max_deps {
        return Err(OrchError::LimitExceeded("dependencies per task"));
    }
    let mut seen = BTreeSet::new();
    for dep in &task.deps {
        if dep == &task.id || !known.contains(dep) {
            return Err(bad("dependency is unknown or the task itself"));
        }
        if !seen.insert(dep) {
            return Err(bad("duplicate dependency"));
        }
    }
    if let Some(retry) = &task.retry
        && (retry.max_attempts == 0
            || retry.max_attempts > 5
            || retry.base_ms == 0
            || retry.cap_ms < retry.base_ms
            || retry.cap_ms > 3_600_000)
    {
        return Err(bad("retry policy"));
    }
    if task
        .timeout_ms
        .is_some_and(|t| t == 0 || t > MAX_TASK_TIMEOUT_MS)
    {
        return Err(bad("timeout"));
    }
    if let Some(grants) = &task.grants
        && (grants.len() > crate::policy::MAX_GRANTS || !grants.iter().all(|g| g.is_valid()))
    {
        return Err(bad("task grants"));
    }
    validate_kind(&task.kind, task, known, limits)
}

impl Plan {
    /// Structural validation of an untrusted plan: counts, ids, references,
    /// acyclicity, depth and every per-kind bound. Fails closed.
    pub fn validate(&self, limits: &OrchLimits) -> Result<()> {
        if self.name.is_empty()
            || self.name.chars().count() > MAX_PLAN_NAME
            || self.name.chars().any(char::is_control)
        {
            return Err(bad("plan name"));
        }
        if self.tasks.is_empty() {
            return Err(bad("plan has no tasks"));
        }
        if self.tasks.len() > limits.max_tasks.min(64) {
            return Err(OrchError::LimitExceeded("tasks per plan"));
        }
        if self.grants.len() > crate::policy::MAX_GRANTS
            || !self.grants.iter().all(|g| g.is_valid())
        {
            return Err(bad("plan grants"));
        }
        if let Some(ns) = &self.namespace {
            NamespaceName::parse(ns).map_err(|_| bad("namespace"))?;
        }
        let mut known = BTreeSet::new();
        for task in &self.tasks {
            if !known.insert(&task.id) {
                return Err(bad("duplicate task id"));
            }
        }
        for task in &self.tasks {
            validate_task(task, &known, limits)?;
        }
        let depth = self.depth()?;
        if depth > limits.max_depth {
            return Err(OrchError::LimitExceeded("dependency depth"));
        }
        Ok(())
    }

    /// Number of tasks on the longest dependency chain.
    fn depth(&self) -> Result<usize> {
        let order = self.topo_order()?;
        let mut depth: BTreeMap<&TaskId, usize> = BTreeMap::new();
        let by_id: BTreeMap<&TaskId, &TaskSpec> = self.tasks.iter().map(|t| (&t.id, t)).collect();
        let mut longest = 0;
        for id in &order {
            let Some(task) = by_id.get(id) else { continue };
            let d = task
                .deps
                .iter()
                .filter_map(|dep| depth.get(dep).copied())
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            depth.insert(&task.id, d);
            longest = longest.max(d);
        }
        Ok(longest)
    }

    /// Canonical JSON bytes of the plan (keys sorted, domain-free).
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let Ok(value) = serde_json::to_value(self) else {
            return Vec::new();
        };
        let mut out = String::new();
        canonical_json(&value, &mut out);
        out.into_bytes()
    }

    /// Domain `orch-plan`; stable across JSON key order of the input text
    /// (the plan is typed, then re-serialised with sorted keys).
    pub fn id(&self) -> Hash32 {
        Hash32::digest("orch-plan", &self.canonical_bytes())
    }

    /// Kahn's algorithm with a sorted ready set, so the order is
    /// deterministic. `Cycle` if the graph has one, `InvalidPlan` for an
    /// unknown dependency.
    pub fn topo_order(&self) -> Result<Vec<TaskId>> {
        topo_order(&self.tasks)
    }
}

/// Kahn's algorithm over a task list (shared with sub-plan splicing).
pub fn topo_order(tasks: &[TaskSpec]) -> Result<Vec<TaskId>> {
    let ids: BTreeSet<&TaskId> = tasks.iter().map(|t| &t.id).collect();
    let mut remaining: BTreeMap<&TaskId, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&TaskId, Vec<&TaskId>> = BTreeMap::new();
    for task in tasks {
        let mut unique = BTreeSet::new();
        for dep in &task.deps {
            if !ids.contains(dep) {
                return Err(bad("unknown dependency"));
            }
            if unique.insert(dep) {
                dependents.entry(dep).or_default().push(&task.id);
            }
        }
        remaining.insert(&task.id, unique.len());
    }
    if remaining.len() != tasks.len() {
        return Err(bad("duplicate task id"));
    }
    let mut ready: BTreeSet<&TaskId> = remaining
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order = Vec::with_capacity(tasks.len());
    while let Some(next) = ready.pop_first() {
        order.push(next.clone());
        for child in dependents.get(next).into_iter().flatten() {
            if let Some(n) = remaining.get_mut(child) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    ready.insert(child);
                }
            }
        }
    }
    if order.len() == tasks.len() {
        Ok(order)
    } else {
        Err(OrchError::Cycle)
    }
}
