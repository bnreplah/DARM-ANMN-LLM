use crate::plan::{RunId, TaskId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Wildcard only as a trailing `.*` on namespaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "cap", rename_all = "snake_case")]
pub enum Capability {
    ReadNs { ns: String },
    WriteNs { ns: String },
    Tool { name: String },
    Model { prefix: String },
    Spawn { max_tasks: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grants(BTreeSet<Capability>);

#[derive(Debug, Clone, PartialEq)]
pub enum Action<'a> {
    ReadNs(&'a str),
    WriteNs(&'a str),
    CallTool {
        name: &'a str,
        args: &'a serde_json::Value,
    },
    UseModel(&'a str),
    Spawn(u16),
    PutContext(u64),
}

impl Grants {
    pub fn new(caps: impl IntoIterator<Item = Capability>) -> Self {
        Self(caps.into_iter().collect())
    }

    /// Deny unless a grant clearly covers the action.
    pub fn allows(&self, _action: &Action<'_>) -> bool {
        false
    }

    /// `requested` must be a subset of `self`; authority never grows.
    pub fn attenuate(&self, _requested: &[Capability]) -> crate::error::Result<Grants> {
        Err(crate::error::OrchError::Unimplemented("Grants::attenuate"))
    }

    pub fn is_subset_of(&self, _other: &Grants) -> bool {
        false
    }

    pub fn capabilities(&self) -> impl Iterator<Item = &Capability> {
        self.0.iter()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Deny(&'static str),
    RequireApproval,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    pub run: RunId,
    pub task: TaskId,
    pub grants: Grants,
}

pub trait Policy: Send + Sync {
    fn check(&self, subject: &Subject, action: &Action<'_>) -> Decision;
}

/// Conservative: unknown tools denied, side-effecting tools need approval.
#[derive(Debug, Clone)]
pub struct DefaultPolicy {
    pub approval_tools: BTreeSet<String>,
    pub deny_tools: BTreeSet<String>,
    pub max_args_bytes: usize,
}

impl DefaultPolicy {
    pub fn conservative() -> Self {
        Self {
            approval_tools: BTreeSet::new(),
            deny_tools: BTreeSet::new(),
            max_args_bytes: 16 * 1024,
        }
    }
}

impl Policy for DefaultPolicy {
    fn check(&self, _subject: &Subject, _action: &Action<'_>) -> Decision {
        Decision::Deny("not_implemented")
    }
}
