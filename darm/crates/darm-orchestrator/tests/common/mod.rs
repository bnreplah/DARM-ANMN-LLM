//! Shared helpers for the orchestrator tests.
// Each test binary uses a different subset of these helpers.
#![allow(dead_code)]

use darm_context::{ContextId, ContextRef, Principal};
use darm_core::Hash32;
use darm_orchestrator::*;
use std::sync::{Arc, Mutex};

pub fn cref(tag: &str) -> ContextRef {
    ContextRef {
        id: ContextId(Hash32::digest("test-ref", tag.as_bytes())),
        range: None,
    }
}

pub fn tid(s: &str) -> TaskId {
    TaskId::parse(s).unwrap()
}

pub fn operator_grants() -> Grants {
    Grants::new([
        Capability::ReadNs {
            ns: "orch.*".into(),
        },
        Capability::WriteNs {
            ns: "orch.*".into(),
        },
        Capability::ReadNs { ns: "notes".into() },
        Capability::Model {
            prefix: String::new(),
        },
        Capability::Spawn { max_tasks: 16 },
        Capability::Tool {
            name: "darm_context_resolve".into(),
        },
        Capability::Tool {
            name: "darm_context_put".into(),
        },
        Capability::Tool {
            name: "darm_memory_search".into(),
        },
    ])
}

pub fn plan_grants() -> Vec<Capability> {
    vec![
        Capability::ReadNs {
            ns: "orch.*".into(),
        },
        Capability::WriteNs {
            ns: "orch.*".into(),
        },
        Capability::Model {
            prefix: String::new(),
        },
        Capability::Tool {
            name: "darm_context_resolve".into(),
        },
        Capability::Tool {
            name: "darm_context_put".into(),
        },
        Capability::Spawn { max_tasks: 8 },
    ]
}

/// A journal tests can share with a second orchestrator (to simulate a restart).
#[derive(Clone, Default)]
pub struct SharedJournal(pub Arc<Mutex<MemoryJournal>>);

impl Journal for SharedJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<(), OrchError> {
        self.0.lock().unwrap().append(event)
    }
    fn replay(&mut self) -> Result<Vec<JournalEvent>, OrchError> {
        self.0.lock().unwrap().replay()
    }
}

pub fn orch_with(limits: OrchLimits, journal: Box<dyn Journal>) -> Orchestrator {
    Orchestrator::new(
        limits,
        Box::new(DefaultPolicy::conservative()),
        operator_grants(),
        Budget::default(),
        journal,
    )
}

pub fn orch() -> Orchestrator {
    orch_with(OrchLimits::default(), Box::new(MemoryJournal::new()))
}

pub fn llm(id: &str, deps: &[&str]) -> TaskSpec {
    TaskSpec {
        id: tid(id),
        kind: TaskKind::Llm {
            prompt: PromptSpec {
                template: cref("template"),
                inputs: Vec::new(),
            },
            route: RouteHint::default(),
            max_output_tokens: 256,
        },
        deps: deps.iter().map(|d| tid(d)).collect(),
        retry: None,
        timeout_ms: None,
        on_fail: None,
        grants: None,
    }
}

pub fn tool(id: &str, name: &str, deps: &[&str]) -> TaskSpec {
    TaskSpec {
        id: tid(id),
        kind: TaskKind::Tool {
            name: name.into(),
            args: serde_json::json!({}),
            idempotent: false,
        },
        deps: deps.iter().map(|d| tid(d)).collect(),
        retry: None,
        timeout_ms: None,
        on_fail: None,
        grants: None,
    }
}

pub fn plan(tasks: Vec<TaskSpec>) -> Plan {
    Plan {
        name: "test".into(),
        tasks,
        budget: None,
        grants: plan_grants(),
        namespace: None,
    }
}

pub fn ok_output(tag: &str) -> EffectResult {
    EffectResult::Output {
        output: cref(tag),
        summary: format!("done {tag}"),
        cost: Cost {
            llm_calls: 1,
            prompt_tokens: 10,
            completion_tokens: 5,
            ..Cost::default()
        },
    }
}

pub fn fail(kind: FailKind) -> EffectResult {
    EffectResult::Failed {
        kind,
        detail: "x".into(),
        cost: Cost::default(),
    }
}

pub fn task_state(o: &Orchestrator, run: RunId, id: &str) -> TaskState {
    o.status(&run)
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.id == tid(id))
        .unwrap()
        .state
}

pub fn attempt_of(effect: &Effect) -> u8 {
    match effect {
        Effect::Infer { attempt, .. }
        | Effect::CallTool { attempt, .. }
        | Effect::Query { attempt, .. }
        | Effect::Recall { attempt, .. }
        | Effect::Scribe { attempt, .. } => *attempt,
        Effect::AwaitApproval { .. } => 0,
    }
}

pub fn operator() -> Principal {
    Principal::Operator
}
