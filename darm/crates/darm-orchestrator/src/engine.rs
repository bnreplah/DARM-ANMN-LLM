use crate::budget::{Budget, Cost, Usage};
use crate::error::{OrchError, Result};
use crate::journal::Journal;
use crate::plan::{Plan, RouteHint, RunId, TaskId};
use crate::policy::{Grants, Policy, Subject};
use darm_context::{ContextRef, Principal};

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
    AwaitApproval {
        run: RunId,
        task: TaskId,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailKind {
    Timeout,
    Transport,
    ModelError,
    Busy,
    PolicyDenied,
    Invalid,
    Cancelled,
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

pub struct Orchestrator {
    limits: OrchLimits,
    policy: Box<dyn Policy>,
    operator_grants: Grants,
    ceiling: Budget,
    journal: Box<dyn Journal>,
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
            ceiling,
            journal,
        }
    }

    pub fn limits(&self) -> &OrchLimits {
        &self.limits
    }

    pub fn submit(
        &mut self,
        _owner: Principal,
        _plan: Plan,
        _nonce: u64,
        _now_ms: u64,
    ) -> Result<RunId> {
        let _ = (
            &self.policy,
            &self.operator_grants,
            &self.ceiling,
            &self.journal,
        );
        Err(OrchError::Unimplemented("submit"))
    }

    /// Due retries and newly ready tasks; bounded by limits.
    pub fn poll(&mut self, _now_ms: u64) -> Vec<Effect> {
        Vec::new()
    }

    pub fn complete(
        &mut self,
        _run: RunId,
        _task: &TaskId,
        _attempt: u8,
        _result: EffectResult,
        _now_ms: u64,
    ) -> Result<Vec<Effect>> {
        Err(OrchError::Unimplemented("complete"))
    }

    /// Supervisor output: strict parse, attenuate, splice.
    pub fn complete_plan(
        &mut self,
        _run: RunId,
        _task: &TaskId,
        _attempt: u8,
        _sub_plan_json: &[u8],
        _cost: Cost,
        _now_ms: u64,
    ) -> Result<Vec<Effect>> {
        Err(OrchError::Unimplemented("complete_plan"))
    }

    pub fn approve(
        &mut self,
        _run: RunId,
        _task: &TaskId,
        _allow: bool,
        _now_ms: u64,
    ) -> Result<Vec<Effect>> {
        Err(OrchError::Unimplemented("approve"))
    }

    pub fn cancel(&mut self, _run: RunId, _now_ms: u64) -> Result<()> {
        Err(OrchError::Unimplemented("cancel"))
    }

    pub fn status(&self, _run: &RunId) -> Option<RunStatus> {
        None
    }

    pub fn list(&self, _limit: usize) -> Vec<(RunId, RunState)> {
        Vec::new()
    }

    pub fn recover(&mut self, _now_ms: u64) -> Result<usize> {
        Err(OrchError::Unimplemented("recover"))
    }
}
