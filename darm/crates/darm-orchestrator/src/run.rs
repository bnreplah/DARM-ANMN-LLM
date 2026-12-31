//! Internal run state and the deterministic state machine.
//!
//! Every state change is a [`JournalEvent`] applied by [`Orchestrator::apply`].
//! Live operations validate, journal the event, then apply it; recovery just
//! applies the journal. Decisions that need the clock or the policy (what to
//! dispatch, when a retry becomes due) happen outside `apply` and only
//! produce events.

use crate::budget::{Cost, Ledger, Reservation};
use crate::engine::{FailKind, Orchestrator, RunState, TaskState};
use crate::error::{OrchError, Result};
use crate::journal::JournalEvent;
use crate::plan::{OnFail, Plan, RetryPolicy, RunId, TaskId, TaskKind, TaskSpec};
use crate::policy::Grants;
use darm_context::{ContextRef, Principal};
use darm_core::Hash32;
use std::str::FromStr;

/// Reserved prompt tokens per LLM call before expansion is known.
pub(crate) const PROMPT_BASE: u64 = 2_048;
pub(crate) const PROMPT_PER_INPUT: u64 = 2_048;
/// Tokens reserved per recall-loop model step (profile or verdict).
const RECALL_STEP_COMPLETION: u64 = 1_024;
/// Bytes reserved for a scribe ingest.
const SCRIBE_RESERVE_BYTES: u64 = 1024 * 1024;
const SUPERVISOR_COMPLETION: u64 = 8_192;
const SUPERVISOR_OUTPUT_BYTES: u64 = 64 * 1024;
/// Hard cap on attempts a task can ever consume (retry policy max is 5).
pub(crate) const HARD_MAX_ATTEMPTS: u8 = 5;
const MAX_SUMMARY_CHARS: usize = 512;

#[derive(Debug, Clone)]
pub(crate) struct TaskRt {
    pub spec: TaskSpec,
    pub grants: Grants,
    pub state: TaskState,
    pub attempts: u8,
    pub output: Option<ContextRef>,
    pub summary: Option<String>,
    pub reservation: Option<Reservation>,
    pub approved: bool,
    pub approval_deadline: Option<u64>,
    pub spawn_depth: u8,
}

impl TaskRt {
    pub fn terminal(&self) -> bool {
        matches!(
            self.state,
            TaskState::Succeeded | TaskState::Failed(_) | TaskState::Skipped | TaskState::Cancelled
        )
    }

    pub fn on_fail(&self) -> OnFail {
        self.spec.on_fail.unwrap_or(OnFail::FailRun)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunBase {
    Queued,
    Running,
    Succeeded,
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
pub(crate) struct RunRt {
    pub id: RunId,
    pub seq: u64,
    pub owner: String,
    pub namespace: String,
    pub grants: Grants,
    pub ledger: Ledger,
    pub tasks: Vec<TaskRt>,
    pub base: RunBase,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
}

impl RunRt {
    pub fn terminal(&self) -> bool {
        matches!(
            self.base,
            RunBase::Succeeded | RunBase::Failed(_) | RunBase::Cancelled
        )
    }

    pub fn task_index(&self, id: &TaskId) -> Option<usize> {
        self.tasks.iter().position(|t| &t.spec.id == id)
    }

    pub fn inflight(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| matches!(t.state, TaskState::InFlight { .. }))
            .count()
    }

    pub fn public_state(&self) -> RunState {
        match &self.base {
            RunBase::Queued => RunState::Queued,
            RunBase::Succeeded => RunState::Succeeded,
            RunBase::Failed(why) => RunState::Failed(why.clone()),
            RunBase::Cancelled => RunState::Cancelled,
            RunBase::Running => {
                let waiting = self
                    .tasks
                    .iter()
                    .any(|t| t.state == TaskState::AwaitingApproval);
                let busy = self
                    .tasks
                    .iter()
                    .any(|t| matches!(t.state, TaskState::InFlight { .. } | TaskState::Ready));
                if waiting && !busy {
                    RunState::AwaitingApproval
                } else {
                    RunState::Running
                }
            }
        }
    }
}

/// Short label of a submitter. Never contains a secret.
pub(crate) fn owner_label(owner: &Principal) -> Result<String> {
    match owner {
        Principal::Operator => Ok("operator".to_string()),
        Principal::Api { .. } => Ok("api".to_string()),
        Principal::Agent { .. } | Principal::Peer(_) => Err(OrchError::Denied(
            "only the operator or the API may submit runs".into(),
        )),
    }
}

pub(crate) fn run_id_for(plan: &Plan, owner: &str, nonce: u64) -> RunId {
    let mut bytes = Vec::with_capacity(owner.len().saturating_add(64));
    bytes.extend_from_slice(plan.id().as_bytes());
    bytes.extend_from_slice(owner.as_bytes());
    bytes.extend_from_slice(&nonce.to_be_bytes());
    RunId(Hash32::digest("orch-run", &bytes))
}

pub(crate) fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Worst-case cost set aside before an effect is emitted.
pub(crate) fn reserve_cost(kind: &TaskKind) -> Cost {
    match kind {
        TaskKind::Llm {
            prompt,
            max_output_tokens,
            ..
        } => {
            let out = u64::from(*max_output_tokens);
            Cost {
                llm_calls: 1,
                tool_calls: 0,
                prompt_tokens: PROMPT_BASE
                    .saturating_add(PROMPT_PER_INPUT.saturating_mul(prompt.inputs.len() as u64)),
                completion_tokens: out,
                ctx_bytes: out.saturating_mul(4),
            }
        }
        TaskKind::Tool { args, .. } => Cost {
            tool_calls: 1,
            ctx_bytes: serde_json::to_vec(args).map_or(u64::MAX, |v| v.len() as u64),
            ..Cost::default()
        },
        TaskKind::Recall { max_iterations, .. } => {
            let steps = u64::from(*max_iterations).saturating_mul(2);
            Cost {
                llm_calls: u32::from(*max_iterations).saturating_mul(2),
                prompt_tokens: steps.saturating_mul(PROMPT_BASE),
                completion_tokens: steps.saturating_mul(RECALL_STEP_COMPLETION),
                ..Cost::default()
            }
        }
        TaskKind::Scribe { .. } => Cost {
            ctx_bytes: SCRIBE_RESERVE_BYTES,
            ..Cost::default()
        },
        TaskKind::Plan { prompt, .. } => Cost {
            llm_calls: 1,
            prompt_tokens: PROMPT_BASE
                .saturating_add(PROMPT_PER_INPUT.saturating_mul(prompt.inputs.len() as u64)),
            completion_tokens: SUPERVISOR_COMPLETION,
            ctx_bytes: SUPERVISOR_OUTPUT_BYTES,
            ..Cost::default()
        },
        TaskKind::Query { .. } | TaskKind::Approval { .. } => Cost::default(),
    }
}

/// Whether re-running an interrupted attempt is safe.
///
/// SECURITY: a plan's own `idempotent: true` is only honoured for tools that
/// really are safe to repeat ([`crate::policy::tool_may_repeat`]); a plan
/// cannot make a second `darm_memory_store` look harmless.
pub(crate) fn is_idempotent(kind: &TaskKind) -> bool {
    match kind {
        TaskKind::Tool {
            idempotent, name, ..
        } => *idempotent && crate::policy::tool_may_repeat(name),
        TaskKind::Approval { .. } => false,
        _ => true,
    }
}

/// Retry rule. `Some(delay_ms)` = retry after that delay, `None` = final.
/// `PolicyDenied`, `Invalid`, `BudgetExceeded` and `Cancelled` are never
/// retried. A side-effecting tool is only retried when it could not have
/// run (`Busy`).
pub(crate) fn retry_delay(run: &RunId, task: &TaskRt, kind: FailKind, attempt: u8) -> Option<u64> {
    if kind == FailKind::Interrupted {
        let ok = is_idempotent(&task.spec.kind) && attempt < HARD_MAX_ATTEMPTS;
        return ok.then_some(0);
    }
    let retryable = matches!(
        kind,
        FailKind::Timeout | FailKind::Transport | FailKind::ModelError | FailKind::Busy
    );
    let safe = is_idempotent(&task.spec.kind) || kind == FailKind::Busy;
    let policy = task.spec.retry?;
    if !retryable || !safe || attempt >= policy.max_attempts.min(HARD_MAX_ATTEMPTS) {
        return None;
    }
    Some(backoff_ms(run, &task.spec.id, attempt, &policy))
}

/// Exponential backoff with deterministic jitter `hash(run, task, attempt)
/// mod base`, never above `cap_ms`.
pub fn backoff_ms(run: &RunId, task: &TaskId, attempt: u8, policy: &RetryPolicy) -> u64 {
    let base = u64::from(policy.base_ms.max(1));
    let shift = u32::from(attempt.saturating_sub(1)).min(20);
    let exp = base.saturating_mul(1u64 << shift);
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(run.0.as_bytes());
    bytes.extend_from_slice(task.as_str().as_bytes());
    bytes.push(attempt);
    let digest = Hash32::digest("orch-jitter", &bytes);
    let mut word = [0u8; 8];
    word.copy_from_slice(&digest.as_bytes()[..8]);
    let jitter = u64::from_be_bytes(word).checked_rem(base).unwrap_or(0);
    exp.saturating_add(jitter).min(u64::from(policy.cap_ms))
}

/// Arguments of a replayed `Completed` event.
#[derive(Clone, Copy)]
struct Finish<'a> {
    attempt: u8,
    at_ms: u64,
    output: Option<ContextRef>,
    summary: &'a str,
    cost: &'a Cost,
}

/// Arguments of a replayed `Failed` event.
#[derive(Clone, Copy)]
struct Failure<'a> {
    attempt: u8,
    at_ms: u64,
    kind: FailKind,
    detail: &'a str,
    cost: &'a Cost,
}

fn parse_run(hex: &str) -> Result<RunId> {
    Hash32::from_hex(hex)
        .map(RunId)
        .map_err(|_| OrchError::Journal("bad run id".into()))
}

fn parse_task(text: &str) -> Result<TaskId> {
    TaskId::parse(text).map_err(|_| OrchError::Journal("bad task id".into()))
}

impl Orchestrator {
    pub(crate) fn run_index(&self, id: &RunId) -> Option<usize> {
        self.runs.iter().position(|r| &r.id == id)
    }

    /// Validate a submission and build its run state (no side effects).
    pub(crate) fn build_run(
        &self,
        owner: &str,
        plan: &Plan,
        nonce: u64,
        at_ms: u64,
    ) -> Result<RunRt> {
        plan.validate(&self.limits)?;
        let grants = self.operator_grants.attenuate(&plan.grants)?;
        self.build_with(owner, plan, nonce, at_ms, grants)
    }

    /// Rebuild a journaled run. Its plan was accepted once, so grants the
    /// operator has withdrawn since are dropped and do not make the journal
    /// unreadable; work that still needs them is denied.
    fn rebuild_run(&self, owner: &str, plan: &Plan, nonce: u64, at_ms: u64) -> Result<RunRt> {
        plan.validate(&self.limits)?;
        let grants = self.operator_grants.still_granted(&plan.grants);
        let mut plan = plan.clone();
        let id = run_id_for(&plan, owner, nonce);
        for task in &mut plan.tasks {
            if let Some(requested) = &task.grants {
                let kept = grants.still_granted(requested);
                task.grants = Some(kept.capabilities().cloned().collect());
            }
        }
        let mut run = self.build_with(owner, &plan, nonce, at_ms, grants)?;
        // The id covers the plan as it was submitted.
        run.id = id;
        Ok(run)
    }

    fn build_with(
        &self,
        owner: &str,
        plan: &Plan,
        nonce: u64,
        at_ms: u64,
        grants: Grants,
    ) -> Result<RunRt> {
        let budget = plan.budget.unwrap_or_default().clamped(&self.ceiling);
        if plan.tasks.len() > budget.max_tasks as usize {
            return Err(OrchError::BudgetExceeded("tasks"));
        }
        let id = run_id_for(plan, owner, nonce);
        let namespace = plan
            .namespace
            .clone()
            .unwrap_or_else(|| format!("orch.{}", &id.0.to_hex()[..8]));
        let order = plan.topo_order()?;
        let mut tasks = Vec::with_capacity(order.len());
        for tid in &order {
            let spec = plan
                .tasks
                .iter()
                .find(|t| &t.id == tid)
                .ok_or_else(|| OrchError::InvalidPlan("task vanished".into()))?;
            let task_grants = match &spec.grants {
                Some(requested) => grants.attenuate(requested)?,
                None => grants.clone(),
            };
            tasks.push(TaskRt {
                spec: spec.clone(),
                grants: task_grants,
                state: TaskState::Pending,
                attempts: 0,
                output: None,
                summary: None,
                reservation: None,
                approved: false,
                approval_deadline: None,
                spawn_depth: 0,
            });
        }
        Ok(RunRt {
            id,
            seq: 0,
            owner: owner.to_string(),
            namespace,
            grants,
            ledger: Ledger::new(budget, at_ms),
            tasks,
            base: RunBase::Queued,
            started_ms: at_ms,
            finished_ms: None,
        })
    }

    /// Add a built run; it starts at once if a slot is free, else queues.
    pub(crate) fn install(&mut self, mut run: RunRt) {
        self.next_seq = self.next_seq.saturating_add(1);
        run.seq = self.next_seq;
        self.runs.push(run);
        self.promote_queued();
    }

    pub(crate) fn active_runs(&self) -> usize {
        self.runs
            .iter()
            .filter(|r| r.base == RunBase::Running)
            .count()
    }

    pub(crate) fn queued_runs(&self) -> usize {
        self.runs
            .iter()
            .filter(|r| r.base == RunBase::Queued)
            .count()
    }

    /// Start queued runs (oldest first) while slots are free.
    pub(crate) fn promote_queued(&mut self) {
        let mut active = self.active_runs();
        for run in &mut self.runs {
            if active >= self.limits.max_runs_active {
                break;
            }
            if run.base == RunBase::Queued {
                run.base = RunBase::Running;
                active = active.saturating_add(1);
            }
        }
    }

    /// Drop the oldest finished runs beyond the retention cap.
    ///
    /// SECURITY: this shifts run indices, so it must only be called where no
    /// run index is held across the call: at the start of `submit` and
    /// `poll`, and after replay. It used to run inside `end_run`, which left
    /// callers (`refresh`, `dispatch_run`, `poll`) indexing a stale position
    /// and panicking once retention kicked in.
    pub(crate) fn evict_finished(&mut self) {
        let finished = self.runs.iter().filter(|r| r.terminal()).count();
        let mut excess = finished.saturating_sub(self.limits.retain_runs);
        if excess == 0 {
            return;
        }
        self.runs.retain(|r| {
            if excess > 0 && r.terminal() {
                excess = excess.saturating_sub(1);
                false
            } else {
                true
            }
        });
    }

    /// Apply one journal event to the state. Deterministic; the only place
    /// state changes after a run is installed.
    pub(crate) fn apply(&mut self, event: &JournalEvent) -> Result<()> {
        match event {
            JournalEvent::Submitted {
                run,
                owner,
                nonce,
                at_ms,
                plan,
            } => {
                // SECURITY: only these labels exist; a journal naming any other
                // owner was not written by this orchestrator.
                if owner != "operator" && owner != "api" {
                    return Err(OrchError::Journal("bad owner".into()));
                }
                let built = self.rebuild_run(owner, plan, *nonce, *at_ms)?;
                if parse_run(run)? != built.id {
                    return Err(OrchError::Journal("run id mismatch".into()));
                }
                self.install(built);
                Ok(())
            }
            JournalEvent::Dispatched {
                run,
                task,
                attempt,
                at_ms,
            } => self.on_dispatched(run, task, *attempt, *at_ms),
            JournalEvent::Completed {
                run,
                task,
                attempt,
                at_ms,
                output,
                summary,
                cost,
            } => {
                let output = match output {
                    Some(text) => Some(
                        ContextRef::from_str(text)
                            .map_err(|_| OrchError::Journal("bad output ref".into()))?,
                    ),
                    None => None,
                };
                let done = Finish {
                    attempt: *attempt,
                    at_ms: *at_ms,
                    output,
                    summary,
                    cost,
                };
                self.on_completed(run, task, &done)
            }
            JournalEvent::Failed {
                run,
                task,
                attempt,
                at_ms,
                kind,
                detail,
                cost,
            } => {
                let failure = Failure {
                    attempt: *attempt,
                    at_ms: *at_ms,
                    kind: *kind,
                    detail,
                    cost,
                };
                self.on_failed(run, task, &failure)
            }
            JournalEvent::Approved {
                run,
                task,
                allow,
                at_ms,
            } => self.on_approved(run, task, *allow, *at_ms),
            JournalEvent::Spliced {
                run,
                task,
                attempt,
                at_ms,
                cost,
                new_tasks,
            } => self.on_spliced(run, task, *attempt, *at_ms, cost, new_tasks),
            JournalEvent::Cancelled { run, at_ms } => {
                let idx = self.event_run(run)?;
                self.end_run(idx, RunBase::Cancelled, *at_ms);
                Ok(())
            }
            JournalEvent::RunFailed { run, at_ms, reason } => {
                let idx = self.event_run(run)?;
                self.end_run(idx, RunBase::Failed(truncate_chars(reason, 200)), *at_ms);
                Ok(())
            }
        }
    }

    pub(crate) fn event_run(&self, run: &str) -> Result<usize> {
        let id = parse_run(run)?;
        self.run_index(&id)
            .ok_or_else(|| OrchError::Journal("event for unknown run".into()))
    }

    pub(crate) fn event_task(&self, run: &str, task: &str) -> Result<(usize, usize)> {
        let ridx = self.event_run(run)?;
        let tid = parse_task(task)?;
        let tidx = self.runs[ridx]
            .task_index(&tid)
            .ok_or_else(|| OrchError::Journal("event for unknown task".into()))?;
        Ok((ridx, tidx))
    }

    fn on_dispatched(&mut self, run: &str, task: &str, attempt: u8, at_ms: u64) -> Result<()> {
        let (ri, ti) = self.event_task(run, task)?;
        // A dispatch while an older attempt is still in flight means that
        // attempt was interrupted by a restart: close it first.
        if let TaskState::InFlight { .. } = self.runs[ri].tasks[ti].state {
            self.close_interrupted(ri, ti);
        }
        let r = &mut self.runs[ri];
        let cost = reserve_cost(&r.tasks[ti].spec.kind);
        let reservation = r.ledger.reserve(&cost, at_ms).ok();
        let t = &mut r.tasks[ti];
        t.attempts = attempt;
        t.state = TaskState::InFlight { attempt };
        t.reservation = reservation;
        t.approval_deadline = None;
        Ok(())
    }

    /// Replay-only: a newer dispatch supersedes an attempt that never completed.
    fn close_interrupted(&mut self, ri: usize, ti: usize) {
        let r = &mut self.runs[ri];
        if let Some(res) = r.tasks[ti].reservation.take() {
            r.ledger.refund(res);
        }
        r.tasks[ti].state = TaskState::Ready;
    }

    fn on_completed(&mut self, run: &str, task: &str, done: &Finish<'_>) -> Result<()> {
        let Finish {
            attempt,
            at_ms,
            output,
            summary,
            cost,
        } = *done;
        let (ri, ti) = self.event_task(run, task)?;
        let r = &mut self.runs[ri];
        let t = &mut r.tasks[ti];
        if t.state != (TaskState::InFlight { attempt }) {
            return Ok(());
        }
        match t.reservation.take() {
            Some(res) => r.ledger.settle(res, cost),
            None => r.ledger.settle(Reservation(Cost::default()), cost),
        }
        t.state = TaskState::Succeeded;
        t.output = output;
        t.summary = Some(truncate_chars(summary, MAX_SUMMARY_CHARS));
        self.refresh(ri, at_ms);
        Ok(())
    }

    fn on_failed(&mut self, run: &str, task: &str, failure: &Failure<'_>) -> Result<()> {
        let Failure {
            attempt,
            at_ms,
            kind,
            detail,
            cost,
        } = *failure;
        let (ri, ti) = self.event_task(run, task)?;
        let r = &mut self.runs[ri];
        let run_id = r.id;
        let t = &mut r.tasks[ti];
        match t.state {
            TaskState::InFlight { attempt: a } if a == attempt => match t.reservation.take() {
                Some(res) => r.ledger.settle(res, cost),
                None => r.ledger.settle(Reservation(Cost::default()), cost),
            },
            // Dispatch-time failure (policy, budget, input) or approval expiry.
            TaskState::Ready | TaskState::AwaitingApproval | TaskState::Pending => {}
            _ => return Ok(()),
        }
        let t = &mut r.tasks[ti];
        let delay = retry_delay(&run_id, t, kind, attempt.max(t.attempts));
        match delay {
            Some(wait) => {
                t.state = TaskState::RetryAt(at_ms.saturating_add(wait));
                t.summary = Some(truncate_chars(detail, MAX_SUMMARY_CHARS));
            }
            None => {
                t.state = TaskState::Failed(truncate_chars(detail, 200));
                t.summary = Some(truncate_chars(detail, MAX_SUMMARY_CHARS));
                self.after_final_failure(ri, ti, at_ms);
            }
        }
        self.refresh(ri, at_ms);
        Ok(())
    }

    fn after_final_failure(&mut self, ri: usize, ti: usize, at_ms: u64) {
        let policy = self.runs[ri].tasks[ti].on_fail();
        match policy {
            OnFail::FailRun => {
                let reason = format!("task {} failed", self.runs[ri].tasks[ti].spec.id.as_str());
                self.end_run(ri, RunBase::Failed(reason), at_ms);
            }
            OnFail::SkipDependents | OnFail::Continue => {}
        }
    }

    fn on_approved(&mut self, run: &str, task: &str, allow: bool, at_ms: u64) -> Result<()> {
        let (ri, ti) = self.event_task(run, task)?;
        let t = &mut self.runs[ri].tasks[ti];
        if !matches!(
            t.state,
            TaskState::AwaitingApproval | TaskState::Ready | TaskState::Pending
        ) {
            return Ok(());
        }
        t.approval_deadline = None;
        if allow {
            t.approved = true;
            if t.state == TaskState::AwaitingApproval {
                t.state = TaskState::Ready;
            }
            // Approval gates are tasks too: approving one completes it.
            if matches!(t.spec.kind, TaskKind::Approval { .. }) {
                t.state = TaskState::Succeeded;
                t.summary = Some("approved".to_string());
            }
        } else {
            t.state = TaskState::Failed("denied by operator".to_string());
            t.summary = Some("denied by operator".to_string());
            self.after_final_failure(ri, ti, at_ms);
        }
        self.refresh(ri, at_ms);
        Ok(())
    }

    /// End a run: cancel everything still open, refund reservations.
    pub(crate) fn end_run(&mut self, ri: usize, base: RunBase, at_ms: u64) {
        let r = &mut self.runs[ri];
        if r.terminal() {
            return;
        }
        for t in &mut r.tasks {
            if !t.terminal() {
                if let Some(res) = t.reservation.take() {
                    r.ledger.refund(res);
                }
                t.state = TaskState::Cancelled;
                t.approval_deadline = None;
            }
        }
        r.base = base;
        r.finished_ms = Some(at_ms);
        // No eviction here: callers still hold `ri` (see `evict_finished`).
        self.promote_queued();
    }

    /// Derived transitions: skip propagation and run completion.
    pub(crate) fn refresh(&mut self, ri: usize, at_ms: u64) {
        if self.runs[ri].terminal() {
            return;
        }
        loop {
            let mut changed = false;
            let states: Vec<(TaskId, TaskState, OnFail)> = self.runs[ri]
                .tasks
                .iter()
                .map(|t| (t.spec.id.clone(), t.state.clone(), t.on_fail()))
                .collect();
            for t in &mut self.runs[ri].tasks {
                if t.state != TaskState::Pending {
                    continue;
                }
                let blocked = t.spec.deps.iter().any(|dep| {
                    states.iter().any(|(id, st, on_fail)| {
                        id == dep
                            && match st {
                                TaskState::Skipped | TaskState::Cancelled => true,
                                TaskState::Failed(_) => *on_fail != OnFail::Continue,
                                _ => false,
                            }
                    })
                });
                if blocked {
                    t.state = TaskState::Skipped;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if self.runs[ri].tasks.iter().all(TaskRt::terminal) {
            // The last task has no later reservation to fail on an overrun.
            let base = match self.runs[ri].ledger.overrun() {
                Some(what) => RunBase::Failed(format!("budget exceeded: {what}")),
                None => RunBase::Succeeded,
            };
            self.end_run(ri, base, at_ms);
        }
    }
}
