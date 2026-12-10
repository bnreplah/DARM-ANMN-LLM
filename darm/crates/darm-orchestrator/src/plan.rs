use crate::budget::Budget;
use crate::engine::OrchLimits;
use crate::error::{OrchError, Result};
use crate::policy::Capability;
use darm_context::{ContextRef, QueryProfile};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};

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
    pub distinct_from: Option<TaskId>,
    #[serde(default)]
    pub max_latency_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Source {
    Ref { r#ref: ContextRef },
    Task { task: TaskId },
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

impl Plan {
    pub fn validate(&self, _limits: &OrchLimits) -> Result<()> {
        Err(OrchError::Unimplemented("Plan::validate"))
    }

    /// Domain `orch-plan`; stable across JSON key order.
    pub fn id(&self) -> Hash32 {
        Hash32::ZERO
    }

    pub fn topo_order(&self) -> Result<Vec<TaskId>> {
        Err(OrchError::Unimplemented("Plan::topo_order"))
    }
}
