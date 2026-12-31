use crate::budget::{Budget, Cost, Usage};
use crate::error::{OrchError, Result};
use crate::journal::{Journal, JournalEvent};
use crate::plan::{Plan, RouteHint, RunId, TaskId, TaskKind, TaskSpec};
use crate::policy::{Action, Decision, Grants, Policy, Subject};
use crate::run::{RunBase, RunRt, TaskRt, owner_label, truncate_chars};
use darm_context::{ContextRef, Principal};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrchLimits {
    pub max_runs_active: usize,
    pub max_pending: usize,
    pub max_inflight_per_run: usize,
    pub max_tasks: usize,
    pub max_deps: usize,
    pub max_depth: usize,
    pub max_spawn_depth: u8,
    pub max_spawn_tasks: usize,
    pub approval_ttl_ms: u64,
    pub retain_runs: usize,
}

impl Default for OrchLimits {
    fn default() -> Self {
        Self {
            max_runs_active: 2,
            max_pending: 64,
            max_inflight_per_run: 8,
            max_tasks: 64,
            max_deps: 16,
            max_depth: 16,
            max_spawn_depth: 2,
            max_spawn_tasks: 32,
            approval_ttl_ms: 600_000,
            retain_runs: 256,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    AwaitingApproval,
    Succeeded,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    Pending,
    Ready,
    InFlight { attempt: u8 },
    RetryAt(u64),
    AwaitingApproval,
    Succeeded,
    Failed(String),
    Skipped,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskStatus {
    pub id: TaskId,
    pub state: TaskState,
    pub attempts: u8,
    pub output: Option<ContextRef>,
    /// At most 512 chars.
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunStatus {
    pub run: RunId,
    pub state: RunState,
    pub tasks: Vec<TaskStatus>,
    pub usage: Usage,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Infer {
        run: RunId,
        task: TaskId,
        attempt: u8,
        route: RouteHint,
        template: ContextRef,
        inputs: Vec<(String, ContextRef)>,
        max_output_tokens: u32,
        subject: Subject,
        timeout_ms: u32,
    },
    CallTool {
        run: RunId,
        task: TaskId,
        attempt: u8,
        name: String,
        args: serde_json::Value,
        subject: Subject,
        timeout_ms: u32,
    },
    /// Deterministic structured query (profile JSON validated by the plugin).
    Query {
        run: RunId,
        task: TaskId,
        attempt: u8,
        profile: Box<darm_context::QueryProfile>,
        subject: Subject,
    },
    /// Capped recall loop (intent, profile, execute, evaluate), driven by
    /// the plugin with [`crate::RecallLoop`].
    Recall {
        run: RunId,
        task: TaskId,
        attempt: u8,
        question: String,
        namespace: String,
        max_iterations: u8,
        route: RouteHint,
        subject: Subject,
        timeout_ms: u32,
    },
    /// Index a stored blob into the structured memory (scribe role).
    Scribe {
        run: RunId,
        task: TaskId,
        attempt: u8,
        source: ContextRef,
        namespace: String,
        subject: Subject,
    },
    AwaitApproval {
        run: RunId,
        task: TaskId,
        message: String,
    },
}

impl Effect {
    pub fn run(&self) -> RunId {
        match self {
            Self::Infer { run, .. }
            | Self::CallTool { run, .. }
            | Self::Query { run, .. }
            | Self::Recall { run, .. }
            | Self::Scribe { run, .. }
            | Self::AwaitApproval { run, .. } => *run,
        }
    }

    pub fn task(&self) -> &TaskId {
        match self {
            Self::Infer { task, .. }
            | Self::CallTool { task, .. }
            | Self::Query { task, .. }
            | Self::Recall { task, .. }
            | Self::Scribe { task, .. }
            | Self::AwaitApproval { task, .. } => task,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailKind {
    Timeout,
    Transport,
    ModelError,
    Busy,
    PolicyDenied,
    Invalid,
    Cancelled,
    /// Reserved cost did not fit; never retried.
    BudgetExceeded,
    /// The attempt was in flight when the process stopped.
    Interrupted,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EffectResult {
    Output {
        output: ContextRef,
        summary: String,
        cost: Cost,
    },
    Failed {
        kind: FailKind,
        detail: String,
        cost: Cost,
    },
}

/// Largest sub-plan JSON a supervisor may return.
pub const MAX_SUBPLAN_BYTES: usize = 64 * 1024;
const DEFAULT_TASK_TIMEOUT_MS: u32 = 120_000;
const MAX_LIST: usize = 256;

/// What a supervisor (`TaskKind::Plan`) must return, strictly.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubPlan {
    pub tasks: Vec<TaskSpec>,
}

/// Outcome of the policy check for one task.
enum Verdict {
    Allow,
    Deny(&'static str),
    Approval(String),
}

/// The sans-IO orchestration engine.
///
/// Security contract (threat model: plans, sub-plans and effect results are
/// hostile; the journal file is semi-trusted local state):
/// - authority only narrows: operator grants, then the plan's grants, then a
///   task's grants, then a sub-plan's, each checked by `Grants::attenuate`;
/// - every effect passes the [`Policy`] before it is emitted, and an unknown
///   tool is denied; there is no shell, filesystem, URL or network capability;
/// - cost is reserved before an effect is emitted and every overrun is kept,
///   so budgets fail closed; retries are capped at 5 attempts and never apply
///   to denied, invalid or over-budget failures or to non-idempotent effects;
/// - every state change is journaled first and applied by one deterministic
///   function, so replay cannot reach a state live operation could not.
///
/// SECURITY: `runs` and each run's `tasks` are only ever appended to, except
/// by `evict_finished`, which is called only where no index is held. Indexing
/// by a position obtained from `run_index`/`task_index` inside one `&mut self`
/// operation is therefore in range; none of these indices come from peers.
pub struct Orchestrator {
    pub(crate) limits: OrchLimits,
    pub(crate) policy: Box<dyn Policy>,
    pub(crate) operator_grants: Grants,
    pub(crate) ceiling: Budget,
    pub(crate) journal: Box<dyn Journal>,
    pub(crate) runs: Vec<RunRt>,
    pub(crate) next_seq: u64,
}

impl Orchestrator {
    pub fn new(
        limits: OrchLimits,
        policy: Box<dyn Policy>,
        operator_grants: Grants,
        ceiling: Budget,
        journal: Box<dyn Journal>,
    ) -> Self {
        Self {
            limits,
            policy,
            operator_grants,
            ceiling: ceiling.clamped(&Budget::HARD),
            journal,
            runs: Vec::new(),
            next_seq: 0,
        }
    }

    pub fn limits(&self) -> &OrchLimits {
        &self.limits
    }

    pub fn operator_grants(&self) -> &Grants {
        &self.operator_grants
    }

    /// Journal first, then apply: nothing changes that was not recorded.
    pub(crate) fn record(&mut self, event: &JournalEvent) -> Result<()> {
        self.journal.append(event)?;
        self.apply(event)
    }

    /// Submit a plan. Only the operator or the API may submit.
    ///
    /// Threat model: the plan is hostile. It is validated whole (counts,
    /// graph, bounds), its grants must be covered by the operator's, and its
    /// budget is clamped to the ceiling. Fails closed; nothing is journaled
    /// unless the whole submission is valid.
    pub fn submit(
        &mut self,
        owner: Principal,
        plan: Plan,
        nonce: u64,
        now_ms: u64,
    ) -> Result<RunId> {
        let label = owner_label(&owner)?;
        // No run index is held yet, so retention may shift positions here.
        self.evict_finished();
        let built = self.build_run(&label, &plan, nonce, now_ms)?;
        let id = built.id;
        if self.run_index(&id).is_some() {
            return Err(OrchError::BadState("duplicate run"));
        }
        if self.active_runs() >= self.limits.max_runs_active
            && self.queued_runs() >= self.limits.max_pending
        {
            return Err(OrchError::Busy);
        }
        let event = JournalEvent::Submitted {
            run: id.0.to_hex(),
            owner: label,
            nonce,
            at_ms: now_ms,
            plan: Box::new(plan),
        };
        self.journal.append(&event)?;
        self.install(built);
        Ok(id)
    }

    /// Due retries and newly ready tasks; bounded by limits.
    pub fn poll(&mut self, now_ms: u64) -> Vec<Effect> {
        self.evict_finished();
        let mut effects = Vec::new();
        for ri in 0..self.runs.len() {
            if self.runs[ri].base == RunBase::Running {
                effects.extend(self.dispatch_run(ri, now_ms));
            }
        }
        effects
    }

    fn dispatch_run(&mut self, ri: usize, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.runs[ri].base != RunBase::Running {
            return effects;
        }
        if now_ms.saturating_sub(self.runs[ri].started_ms)
            > self.runs[ri].ledger.budget().max_wall_ms
        {
            let event = JournalEvent::RunFailed {
                run: self.runs[ri].id.0.to_hex(),
                at_ms: now_ms,
                reason: "budget exceeded: wall time".to_string(),
            };
            let _ = self.record(&event);
            return effects;
        }
        self.expire_approvals(ri, now_ms);
        self.promote_due(ri, now_ms);
        for ti in 0..self.runs[ri].tasks.len() {
            if self.runs[ri].base != RunBase::Running
                || self.runs[ri].inflight() >= self.limits.max_inflight_per_run
            {
                break;
            }
            if self.runs[ri].tasks[ti].state == TaskState::Ready
                && let Some(effect) = self.try_dispatch(ri, ti, now_ms)
            {
                effects.push(effect);
            }
        }
        effects
    }

    fn expire_approvals(&mut self, ri: usize, now_ms: u64) {
        let expired: Vec<usize> = self.runs[ri]
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.state == TaskState::AwaitingApproval
                    && t.approval_deadline.is_some_and(|d| now_ms >= d)
            })
            .map(|(i, _)| i)
            .collect();
        for ti in expired {
            self.fail_task(ri, ti, now_ms, FailKind::PolicyDenied, "approval expired");
        }
    }

    /// Pending tasks whose dependencies are met, and retries that are due.
    fn promote_due(&mut self, ri: usize, now_ms: u64) {
        self.refresh(ri, now_ms);
        let satisfied: Vec<TaskId> = self.runs[ri]
            .tasks
            .iter()
            .filter(|t| match &t.state {
                TaskState::Succeeded => true,
                TaskState::Failed(_) => t.on_fail() == crate::plan::OnFail::Continue,
                _ => false,
            })
            .map(|t| t.spec.id.clone())
            .collect();
        for t in &mut self.runs[ri].tasks {
            match t.state {
                TaskState::Pending if t.spec.deps.iter().all(|d| satisfied.contains(d)) => {
                    t.state = TaskState::Ready;
                }
                TaskState::RetryAt(due) if due <= now_ms => t.state = TaskState::Ready,
                _ => {}
            }
        }
    }

    fn fail_task(&mut self, ri: usize, ti: usize, now_ms: u64, kind: FailKind, detail: &str) {
        let r = &self.runs[ri];
        let event = JournalEvent::Failed {
            run: r.id.0.to_hex(),
            task: r.tasks[ti].spec.id.as_str().to_string(),
            attempt: r.tasks[ti].attempts,
            at_ms: now_ms,
            kind,
            detail: truncate_chars(detail, 200),
            cost: Cost::default(),
        };
        let _ = self.record(&event);
    }

    fn evaluate(&self, r: &RunRt, t: &TaskRt, subject: &Subject) -> Verdict {
        let mut approval: Option<String> = None;
        let mut actions: Vec<Action<'_>> = Vec::new();
        if !matches!(t.spec.kind, TaskKind::Approval { .. }) {
            actions.push(Action::WriteNs(&r.namespace));
        }
        match &t.spec.kind {
            TaskKind::Llm { route, .. } => push_models(&mut actions, route),
            TaskKind::Plan {
                route,
                max_new_tasks,
                ..
            } => {
                push_models(&mut actions, route);
                actions.push(Action::Spawn(*max_new_tasks));
            }
            TaskKind::Tool { name, args, .. } => {
                actions.push(Action::CallTool { name, args });
                approval = Some(format!("tool {name}"));
            }
            TaskKind::Query { profile } => actions.push(Action::ReadNs(profile.ns.as_str())),
            TaskKind::Recall {
                namespace, route, ..
            } => {
                actions.push(Action::ReadNs(namespace));
                push_models(&mut actions, route);
            }
            TaskKind::Scribe { namespace, .. } => actions.push(Action::WriteNs(namespace)),
            TaskKind::Approval { message } => {
                return Verdict::Approval(truncate_chars(message, 512));
            }
        }
        let mut needs_approval = false;
        for action in &actions {
            match self.policy.check(subject, action) {
                Decision::Allow => {}
                Decision::Deny(code) => return Verdict::Deny(code),
                Decision::RequireApproval => needs_approval = true,
            }
        }
        match (needs_approval, approval) {
            (true, Some(msg)) => Verdict::Approval(msg),
            (true, None) => Verdict::Approval("approval required".to_string()),
            _ => Verdict::Allow,
        }
    }

    fn try_dispatch(&mut self, ri: usize, ti: usize, now_ms: u64) -> Option<Effect> {
        let r = &self.runs[ri];
        let t = &r.tasks[ti];
        let subject = Subject {
            run: r.id,
            task: t.spec.id.clone(),
            grants: t.grants.clone(),
        };
        match self.evaluate(r, t, &subject) {
            Verdict::Deny(code) => {
                self.fail_task(ri, ti, now_ms, FailKind::PolicyDenied, code);
                return None;
            }
            Verdict::Approval(message) if !t.approved => {
                let ttl = self.limits.approval_ttl_ms;
                let t = &mut self.runs[ri].tasks[ti];
                t.state = TaskState::AwaitingApproval;
                t.approval_deadline = Some(now_ms.saturating_add(ttl));
                return Some(Effect::AwaitApproval {
                    run: subject.run,
                    task: subject.task,
                    message,
                });
            }
            _ => {}
        }
        let cost = crate::run::reserve_cost(&t.spec.kind);
        if let Err(OrchError::BudgetExceeded(what)) = r.ledger.check(&cost, now_ms) {
            self.fail_task(ri, ti, now_ms, FailKind::BudgetExceeded, what);
            return None;
        }
        let attempt = t.attempts.saturating_add(1);
        let effect =
            match self.build_effect(&self.runs[ri], &self.runs[ri].tasks[ti], attempt, subject) {
                Ok(effect) => effect,
                Err(detail) => {
                    self.fail_task(ri, ti, now_ms, FailKind::Invalid, detail);
                    return None;
                }
            };
        let event = JournalEvent::Dispatched {
            run: self.runs[ri].id.0.to_hex(),
            task: self.runs[ri].tasks[ti].spec.id.as_str().to_string(),
            attempt,
            at_ms: now_ms,
        };
        // Not journaled means not dispatched: nothing runs unrecorded.
        self.record(&event).ok()?;
        Some(effect)
    }

    fn build_effect(
        &self,
        r: &RunRt,
        t: &TaskRt,
        attempt: u8,
        subject: Subject,
    ) -> std::result::Result<Effect, &'static str> {
        let (run, task) = (r.id, t.spec.id.clone());
        let timeout_ms = t.spec.timeout_ms.unwrap_or(DEFAULT_TASK_TIMEOUT_MS);
        Ok(match &t.spec.kind {
            TaskKind::Llm {
                prompt,
                route,
                max_output_tokens,
            } => Effect::Infer {
                run,
                task,
                attempt,
                route: route.clone(),
                template: prompt.template,
                inputs: resolve_inputs(r, prompt)?,
                max_output_tokens: *max_output_tokens,
                subject,
                timeout_ms,
            },
            TaskKind::Plan { prompt, route, .. } => Effect::Infer {
                run,
                task,
                attempt,
                route: route.clone(),
                template: prompt.template,
                inputs: resolve_inputs(r, prompt)?,
                max_output_tokens: SUPERVISOR_MAX_OUTPUT_TOKENS,
                subject,
                timeout_ms,
            },
            TaskKind::Tool { name, args, .. } => Effect::CallTool {
                run,
                task,
                attempt,
                name: name.clone(),
                args: args.clone(),
                subject,
                timeout_ms,
            },
            TaskKind::Query { profile } => Effect::Query {
                run,
                task,
                attempt,
                profile: Box::new(profile.clone()),
                subject,
            },
            TaskKind::Recall {
                question,
                namespace,
                max_iterations,
                route,
            } => Effect::Recall {
                run,
                task,
                attempt,
                question: question.clone(),
                namespace: namespace.clone(),
                max_iterations: *max_iterations,
                route: route.clone(),
                subject,
                timeout_ms,
            },
            TaskKind::Scribe { source, namespace } => Effect::Scribe {
                run,
                task,
                attempt,
                source: *source,
                namespace: namespace.clone(),
                subject,
            },
            TaskKind::Approval { .. } => return Err("approval is not an effect"),
        })
    }
}

const SUPERVISOR_MAX_OUTPUT_TOKENS: u32 = 8_192;

fn resolve_inputs(
    r: &RunRt,
    prompt: &crate::plan::PromptSpec,
) -> std::result::Result<Vec<(String, ContextRef)>, &'static str> {
    let mut inputs = Vec::with_capacity(prompt.inputs.len());
    for input in &prompt.inputs {
        let reference = match &input.source {
            crate::plan::Source::Ref { r#ref } => *r#ref,
            crate::plan::Source::Task { task } => r
                .task_index(task)
                .and_then(|i| r.tasks.get(i))
                .and_then(|t| t.output)
                .ok_or("input task has no output")?,
        };
        inputs.push((input.name.clone(), reference));
    }
    Ok(inputs)
}

fn push_models<'a>(actions: &mut Vec<Action<'a>>, route: &'a RouteHint) {
    if route.model_prefs.is_empty() {
        actions.push(Action::UseModel(""));
    }
    for pref in &route.model_prefs {
        actions.push(Action::UseModel(pref));
    }
}

impl Orchestrator {
    /// Report the result of an effect. A result for a cancelled run, a
    /// finished task or a stale attempt is a no-op (`Ok` with no effects).
    pub fn complete(
        &mut self,
        run: RunId,
        task: &TaskId,
        attempt: u8,
        result: EffectResult,
        now_ms: u64,
    ) -> Result<Vec<Effect>> {
        let ri = self.run_index(&run).ok_or(OrchError::UnknownRun)?;
        let ti = self.runs[ri]
            .task_index(task)
            .ok_or(OrchError::UnknownTask)?;
        if self.runs[ri].base != RunBase::Running
            || self.runs[ri].tasks[ti].state != (TaskState::InFlight { attempt })
        {
            return Ok(Vec::new());
        }
        let (run_hex, task_name) = (run.0.to_hex(), task.as_str().to_string());
        let event = match result {
            EffectResult::Output {
                output,
                summary,
                cost,
            } => JournalEvent::Completed {
                run: run_hex,
                task: task_name,
                attempt,
                at_ms: now_ms,
                output: Some(output.to_string()),
                summary: truncate_chars(&summary, 512),
                cost,
            },
            EffectResult::Failed { kind, detail, cost } => JournalEvent::Failed {
                run: run_hex,
                task: task_name,
                attempt,
                at_ms: now_ms,
                kind,
                detail: truncate_chars(&detail, 200),
                cost,
            },
        };
        self.record(&event)?;
        Ok(self.dispatch_run(ri, now_ms))
    }

    /// Supervisor output: strict parse, attenuate, splice. Any violation
    /// rejects the whole sub-plan: the supervisor task fails (`Invalid`, not
    /// retried) and nothing is added.
    pub fn complete_plan(
        &mut self,
        run: RunId,
        task: &TaskId,
        attempt: u8,
        sub_plan_json: &[u8],
        cost: Cost,
        now_ms: u64,
    ) -> Result<Vec<Effect>> {
        let ri = self.run_index(&run).ok_or(OrchError::UnknownRun)?;
        let ti = self.runs[ri]
            .task_index(task)
            .ok_or(OrchError::UnknownTask)?;
        if self.runs[ri].base != RunBase::Running
            || self.runs[ri].tasks[ti].state != (TaskState::InFlight { attempt })
        {
            return Ok(Vec::new());
        }
        if !matches!(self.runs[ri].tasks[ti].spec.kind, TaskKind::Plan { .. }) {
            return Err(OrchError::BadState("not a supervisor task"));
        }
        match self.plan_splice(ri, ti, sub_plan_json) {
            Ok(new_tasks) => {
                let event = JournalEvent::Spliced {
                    run: run.0.to_hex(),
                    task: task.as_str().to_string(),
                    attempt,
                    at_ms: now_ms,
                    cost,
                    new_tasks,
                };
                self.record(&event)?;
                Ok(self.dispatch_run(ri, now_ms))
            }
            Err(reason) => {
                let event = JournalEvent::Failed {
                    run: run.0.to_hex(),
                    task: task.as_str().to_string(),
                    attempt,
                    at_ms: now_ms,
                    kind: FailKind::Invalid,
                    detail: truncate_chars(&format!("sub-plan rejected: {reason}"), 200),
                    cost,
                };
                self.record(&event)?;
                Err(reason)
            }
        }
    }

    /// Release (or deny) a task that is waiting for the operator.
    pub fn approve(
        &mut self,
        run: RunId,
        task: &TaskId,
        allow: bool,
        now_ms: u64,
    ) -> Result<Vec<Effect>> {
        let ri = self.run_index(&run).ok_or(OrchError::UnknownRun)?;
        let ti = self.runs[ri]
            .task_index(task)
            .ok_or(OrchError::UnknownTask)?;
        let t = &self.runs[ri].tasks[ti];
        if self.runs[ri].base != RunBase::Running || t.state != TaskState::AwaitingApproval {
            return Err(OrchError::BadState("task is not awaiting approval"));
        }
        if t.approval_deadline.is_some_and(|d| now_ms >= d) {
            self.fail_task(ri, ti, now_ms, FailKind::PolicyDenied, "approval expired");
            return Err(OrchError::Denied("approval expired".into()));
        }
        let event = JournalEvent::Approved {
            run: run.0.to_hex(),
            task: task.as_str().to_string(),
            allow,
            at_ms: now_ms,
        };
        self.record(&event)?;
        Ok(self.dispatch_run(ri, now_ms))
    }

    /// Cancel a run. Idempotent; later `complete` calls are no-ops.
    pub fn cancel(&mut self, run: RunId, now_ms: u64) -> Result<()> {
        let ri = self.run_index(&run).ok_or(OrchError::UnknownRun)?;
        if self.runs[ri].terminal() {
            return Ok(());
        }
        let event = JournalEvent::Cancelled {
            run: run.0.to_hex(),
            at_ms: now_ms,
        };
        self.record(&event)
    }

    pub fn status(&self, run: &RunId) -> Option<RunStatus> {
        let r = self.runs.get(self.run_index(run)?)?;
        Some(RunStatus {
            run: r.id,
            state: r.public_state(),
            tasks: r
                .tasks
                .iter()
                .map(|t| TaskStatus {
                    id: t.spec.id.clone(),
                    state: t.state.clone(),
                    attempts: t.attempts,
                    output: t.output,
                    summary: t.summary.clone(),
                })
                .collect(),
            usage: r.ledger.usage(),
            started_ms: r.started_ms,
            finished_ms: r.finished_ms,
        })
    }

    /// Newest first, at most `limit` (and 256).
    pub fn list(&self, limit: usize) -> Vec<(RunId, RunState)> {
        let mut rows: Vec<&RunRt> = self.runs.iter().collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.seq));
        rows.into_iter()
            .take(limit.min(MAX_LIST))
            .map(|r| (r.id, r.public_state()))
            .collect()
    }

    /// The grants a run holds (operator grants narrowed by the plan).
    pub fn run_grants(&self, run: &RunId) -> Option<Grants> {
        self.runs
            .get(self.run_index(run)?)
            .map(|r| r.grants.clone())
    }

    /// Short label of who submitted the run.
    pub fn run_owner(&self, run: &RunId) -> Option<String> {
        self.runs.get(self.run_index(run)?).map(|r| r.owner.clone())
    }

    /// Namespace a run stores its outputs in.
    /// Whether this task's output is a sub-plan ([`Self::complete_plan`]).
    pub fn is_supervisor(&self, run: &RunId, task: &TaskId) -> bool {
        let found = self.run_index(run).map(|i| &self.runs[i]);
        found
            .and_then(|r| r.tasks.get(r.task_index(task)?))
            .is_some_and(|t| matches!(t.spec.kind, TaskKind::Plan { .. }))
    }

    pub fn run_namespace(&self, run: &RunId) -> Option<String> {
        self.runs
            .get(self.run_index(run)?)
            .map(|r| r.namespace.clone())
    }

    /// Replay the journal into an empty orchestrator. Attempts that were in
    /// flight when the process stopped are interrupted: idempotent ones are
    /// re-queued (bounded by the attempt cap), side-effecting ones fail.
    /// Returns the number of interrupted attempts.
    pub fn recover(&mut self, now_ms: u64) -> Result<usize> {
        if !self.runs.is_empty() {
            return Err(OrchError::BadState("recover needs an empty orchestrator"));
        }
        let events = self.journal.replay()?;
        for event in &events {
            if let Err(error) = self.apply(event) {
                self.runs.clear();
                self.next_seq = 0;
                return Err(error);
            }
        }
        self.evict_finished();
        let mut interrupted = Vec::new();
        for (ri, r) in self.runs.iter().enumerate() {
            if r.base != RunBase::Running {
                continue;
            }
            for (ti, t) in r.tasks.iter().enumerate() {
                if matches!(t.state, TaskState::InFlight { .. }) {
                    interrupted.push((ri, ti));
                }
            }
        }
        for (ri, ti) in &interrupted {
            let r = &self.runs[*ri];
            let t = &r.tasks[*ti];
            let event = JournalEvent::Failed {
                run: r.id.0.to_hex(),
                task: t.spec.id.as_str().to_string(),
                attempt: t.attempts,
                at_ms: now_ms,
                kind: FailKind::Interrupted,
                detail: "interrupted by restart".to_string(),
                cost: Cost::default(),
            };
            self.record(&event)?;
        }
        Ok(interrupted.len())
    }
}
