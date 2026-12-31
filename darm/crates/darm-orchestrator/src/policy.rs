//! Capability grants and the policy that checks every effect.
//!
//! No ambient authority: a run only holds what the operator granted AND the
//! plan requested, a task only holds what its run holds, and a sub-plan only
//! what its supervisor holds. Grants can narrow, never widen. There is no
//! shell, filesystem, URL or network capability in the vocabulary.

use crate::error::{OrchError, Result};
use crate::jsonguard::value_within_depth;
use crate::plan::{RunId, TaskId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Wildcard only as a trailing `.*` on namespaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "cap", rename_all = "snake_case", deny_unknown_fields)]
pub enum Capability {
    ReadNs { ns: String },
    WriteNs { ns: String },
    Tool { name: String },
    Model { prefix: String },
    Spawn { max_tasks: u16 },
}

/// Maximum capabilities in one grant set.
pub const MAX_GRANTS: usize = 64;
const MAX_NS_PATTERN: usize = 42;
const MAX_MODEL_PREFIX: usize = 128;
const MAX_TOOL_NAME: usize = 52;
const MAX_ARG_DEPTH: usize = 16;

fn ns_chars_ok(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// Namespace pattern: an exact namespace name, or `<base>.*`.
fn ns_pattern_ok(ns: &str) -> bool {
    if ns.len() > MAX_NS_PATTERN || ns == "_ctx" {
        return false;
    }
    match ns.strip_suffix(".*") {
        // SECURITY: `_ctx.*` would name children of the reserved anchor
        // namespace, so any base that is or starts with `_ctx` is refused.
        Some(base) => {
            ns_chars_ok(base)
                && !base.ends_with('.')
                && base != "_ctx"
                && !base.starts_with("_ctx.")
        }
        None => ns_chars_ok(ns),
    }
}

/// `^darm_[a-z][a-z_]{0,47}$`, the plugin tool-name alphabet.
pub fn tool_name_ok(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("darm_") else {
        return false;
    };
    name.len() <= MAX_TOOL_NAME
        && rest.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

impl Capability {
    /// Whether the capability is well formed (patterns, names, bounds).
    pub fn is_valid(&self) -> bool {
        match self {
            Self::ReadNs { ns } | Self::WriteNs { ns } => ns_pattern_ok(ns),
            Self::Tool { name } => tool_name_ok(name),
            Self::Model { prefix } => prefix.len() <= MAX_MODEL_PREFIX,
            Self::Spawn { max_tasks } => *max_tasks <= 64,
        }
    }

    /// Whether `self` grants at least everything `other` does.
    fn covers(&self, other: &Capability) -> bool {
        match (self, other) {
            (Self::ReadNs { ns: a }, Self::ReadNs { ns: b })
            | (Self::WriteNs { ns: a }, Self::WriteNs { ns: b }) => ns_covers(a, b),
            (Self::Tool { name: a }, Self::Tool { name: b }) => a == b,
            (Self::Model { prefix: a }, Self::Model { prefix: b }) => b.starts_with(a.as_str()),
            (Self::Spawn { max_tasks: a }, Self::Spawn { max_tasks: b }) => b <= a,
            _ => false,
        }
    }
}

/// Pattern `granted` covers pattern `wanted` (`wanted` may itself be `x.*`).
fn ns_covers(granted: &str, wanted: &str) -> bool {
    if granted == wanted {
        return true;
    }
    let Some(base) = granted.strip_suffix(".*") else {
        return false;
    };
    // `wanted` as a prefix path: `x.*` ranges over `x.<anything>`.
    let inner = wanted.strip_suffix(".*").unwrap_or(wanted);
    let under = |candidate: &str| {
        candidate.len() > base.len()
            && candidate.starts_with(base)
            && candidate.as_bytes().get(base.len()) == Some(&b'.')
    };
    under(inner)
}

/// Concrete namespace `ns` matches pattern `granted`.
///
/// SECURITY: `ns` often comes straight from tool arguments, so it is checked
/// against the namespace alphabet and the reserved `_ctx` namespace here too
/// (defence in depth; the store validates again). Anything odd matches nothing.
fn ns_matches(granted: &str, ns: &str) -> bool {
    if ns.len() > MAX_NS_PATTERN || ns == "_ctx" || ns.starts_with("_ctx.") || !ns_chars_ok(ns) {
        return false;
    }
    match granted.strip_suffix(".*") {
        Some(base) => {
            ns.len() > base.len().saturating_add(1)
                && ns.starts_with(base)
                && ns.as_bytes().get(base.len()) == Some(&b'.')
        }
        None => granted == ns,
    }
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
    /// An empty model id asks "may any model be used" (no preference named).
    UseModel(&'a str),
    Spawn(u16),
    PutContext(u64),
}

impl Grants {
    /// Invalid capabilities are dropped, and at most [`MAX_GRANTS`] are kept:
    /// a malformed grant can never be what gives authority.
    pub fn new(caps: impl IntoIterator<Item = Capability>) -> Self {
        Self(
            caps.into_iter()
                .filter(Capability::is_valid)
                .take(MAX_GRANTS)
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Deny unless a grant clearly covers the action.
    pub fn allows(&self, action: &Action<'_>) -> bool {
        match action {
            Action::ReadNs(ns) => self
                .0
                .iter()
                .any(|c| matches!(c, Capability::ReadNs { ns: g } if ns_matches(g, ns))),
            Action::WriteNs(ns) => self
                .0
                .iter()
                .any(|c| matches!(c, Capability::WriteNs { ns: g } if ns_matches(g, ns))),
            Action::CallTool { name, .. } => self
                .0
                .iter()
                .any(|c| matches!(c, Capability::Tool { name: g } if g == name)),
            Action::UseModel(model) => self.0.iter().any(|c| match c {
                Capability::Model { prefix } => model.is_empty() || model.starts_with(prefix),
                _ => false,
            }),
            Action::Spawn(n) => self
                .0
                .iter()
                .any(|c| matches!(c, Capability::Spawn { max_tasks } if n <= max_tasks)),
            Action::PutContext(_) => self
                .0
                .iter()
                .any(|c| matches!(c, Capability::WriteNs { .. })),
        }
    }

    /// `requested` must be a subset of `self`; authority never grows.
    /// An invalid or uncovered capability fails the whole request.
    pub fn attenuate(&self, requested: &[Capability]) -> Result<Grants> {
        if requested.len() > MAX_GRANTS {
            return Err(OrchError::Denied("too many grants".into()));
        }
        for cap in requested {
            if !cap.is_valid() {
                return Err(OrchError::Denied("invalid grant".into()));
            }
            if !self.0.iter().any(|mine| mine.covers(cap)) {
                return Err(OrchError::Denied("grant not held".into()));
            }
        }
        Ok(Grants(requested.iter().cloned().collect()))
    }

    /// The part of `requested` that `self` covers. For work that was granted
    /// its authority earlier: what the operator has withdrawn since is lost.
    pub(crate) fn still_granted(&self, requested: &[Capability]) -> Grants {
        let held = |cap: &&Capability| cap.is_valid() && self.0.iter().any(|m| m.covers(cap));
        Grants(
            requested
                .iter()
                .take(MAX_GRANTS)
                .filter(held)
                .cloned()
                .collect(),
        )
    }

    /// Every capability of `self` is covered by `other`.
    pub fn is_subset_of(&self, other: &Grants) -> bool {
        self.0
            .iter()
            .all(|cap| other.0.iter().any(|theirs| theirs.covers(cap)))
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

/// Read-only plugin tools the conservative policy knows.
const READ_TOOLS: [&str; 9] = [
    "darm_context_resolve",
    "darm_context_query",
    "darm_context_list",
    "darm_context_audit",
    "darm_context_status",
    "darm_vector_search",
    "darm_vector_status",
    "darm_memory_search",
    "darm_cortex_status",
];

/// Tools that change shared state: known, but approval-gated by default.
const EFFECT_TOOLS: [&str; 10] = [
    "darm_memory_store",
    "darm_context_put",
    "darm_context_ingest",
    "darm_context_forget",
    "darm_context_anchor",
    "darm_vector_create",
    "darm_vector_upsert",
    "darm_vector_remove",
    "darm_vector_commit",
    "darm_compute_plan",
];

/// Effect tools that are safe to run twice (content-addressed or keyed
/// replace/remove). Only these may be retried or re-run after a restart,
/// whatever a plan claims; every other effect tool runs at most once.
const REPEATABLE_EFFECT_TOOLS: [&str; 4] = [
    "darm_context_put",
    "darm_context_forget",
    "darm_vector_upsert",
    "darm_vector_remove",
];

/// Whether a plan's `idempotent: true` claim is believed for `name`: true
/// for known read-only tools and the repeatable effect tools above.
pub fn tool_may_repeat(name: &str) -> bool {
    READ_TOOLS.contains(&name) || REPEATABLE_EFFECT_TOOLS.contains(&name)
}

/// Conservative: unknown tools denied, side-effecting tools need approval.
#[derive(Debug, Clone)]
pub struct DefaultPolicy {
    pub approval_tools: BTreeSet<String>,
    pub deny_tools: BTreeSet<String>,
    pub max_args_bytes: usize,
    /// Known read-only tools (allowed when granted).
    pub read_tools: BTreeSet<String>,
    /// Largest single context write an agent may request.
    pub max_put_bytes: u64,
}

impl DefaultPolicy {
    pub fn conservative() -> Self {
        Self {
            approval_tools: EFFECT_TOOLS.iter().map(|s| (*s).to_string()).collect(),
            deny_tools: BTreeSet::new(),
            max_args_bytes: 16 * 1024,
            read_tools: READ_TOOLS.iter().map(|s| (*s).to_string()).collect(),
            max_put_bytes: 8 * 1024 * 1024,
        }
    }

    fn check_tool(&self, subject: &Subject, name: &str, args: &serde_json::Value) -> Decision {
        if self.deny_tools.contains(name) {
            return Decision::Deny("tool_denied");
        }
        let known = self.read_tools.contains(name) || self.approval_tools.contains(name);
        if !known || !tool_name_ok(name) {
            return Decision::Deny("unknown_tool");
        }
        if !value_within_depth(args, MAX_ARG_DEPTH) {
            return Decision::Deny("args_too_deep");
        }
        let size = serde_json::to_vec(args).map_or(usize::MAX, |v| v.len());
        if size > self.max_args_bytes {
            return Decision::Deny("args_too_large");
        }
        if !subject.grants.allows(&Action::CallTool { name, args }) {
            return Decision::Deny("tool_not_granted");
        }
        if self.approval_tools.contains(name) {
            Decision::RequireApproval
        } else {
            Decision::Allow
        }
    }
}

impl Policy for DefaultPolicy {
    fn check(&self, subject: &Subject, action: &Action<'_>) -> Decision {
        let granted = |ok: bool, code: &'static str| {
            if ok {
                Decision::Allow
            } else {
                Decision::Deny(code)
            }
        };
        match action {
            Action::CallTool { name, args } => self.check_tool(subject, name, args),
            Action::ReadNs(_) => granted(subject.grants.allows(action), "namespace_not_granted"),
            Action::WriteNs(_) => granted(subject.grants.allows(action), "namespace_not_granted"),
            Action::UseModel(_) => granted(subject.grants.allows(action), "model_not_granted"),
            Action::Spawn(_) => granted(subject.grants.allows(action), "spawn_not_granted"),
            Action::PutContext(bytes) => {
                if *bytes > self.max_put_bytes {
                    Decision::Deny("put_too_large")
                } else {
                    granted(subject.grants.allows(action), "namespace_not_granted")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use darm_core::Hash32;
    use serde_json::json;

    fn cap_ns(ns: &str) -> Capability {
        Capability::ReadNs { ns: ns.into() }
    }

    fn tool(name: &str) -> Capability {
        Capability::Tool { name: name.into() }
    }

    fn subject(grants: Grants) -> Subject {
        Subject {
            run: RunId(Hash32::ZERO),
            task: TaskId::parse("t").unwrap(),
            grants,
        }
    }

    #[test]
    fn attenuation_only_narrows() {
        let op = Grants::new([
            cap_ns("orch.*"),
            tool("darm_context_resolve"),
            Capability::Model {
                prefix: "qwen".into(),
            },
            Capability::Spawn { max_tasks: 8 },
        ]);
        // Narrower requests succeed.
        assert!(op.attenuate(&[cap_ns("orch.run1")]).is_ok());
        assert!(op.attenuate(&[cap_ns("orch.a.*")]).is_ok());
        assert!(
            op.attenuate(&[Capability::Model {
                prefix: "qwen3".into()
            }])
            .is_ok()
        );
        assert!(op.attenuate(&[Capability::Spawn { max_tasks: 2 }]).is_ok());
        assert!(op.attenuate(&[]).unwrap().is_empty());
        // Wider or different requests are denied whole.
        for bad in [
            cap_ns("*"),
            cap_ns("orch"),
            cap_ns("other.x"),
            cap_ns("orch.*.*"),
            cap_ns("orch.*x"),
            Capability::WriteNs {
                ns: "orch.run1".into(),
            },
            tool("darm_memory_store"),
            Capability::Model { prefix: "".into() },
            Capability::Model {
                prefix: "llama".into(),
            },
            Capability::Spawn { max_tasks: 9 },
        ] {
            assert!(
                matches!(
                    op.attenuate(std::slice::from_ref(&bad)),
                    Err(OrchError::Denied(_))
                ),
                "{bad:?}"
            );
        }
        // One bad entry fails the whole set.
        assert!(op.attenuate(&[cap_ns("orch.ok"), cap_ns("other")]).is_err());
    }

    #[test]
    fn attenuation_is_transitive_and_subset_consistent() {
        let op = Grants::new([cap_ns("orch.*"), tool("darm_context_search")]);
        let run = op
            .attenuate(&[cap_ns("orch.a.*"), tool("darm_context_search")])
            .unwrap();
        let task = run.attenuate(&[cap_ns("orch.a.b")]).unwrap();
        assert!(task.is_subset_of(&run));
        assert!(run.is_subset_of(&op));
        assert!(!op.is_subset_of(&run));
        assert!(run.attenuate(&[cap_ns("orch.c")]).is_err());
    }

    #[test]
    fn wildcard_only_as_trailing_dot_star() {
        for ns in ["*", "a*", "*.a", "a.*.b", ".*", "a..*", "_ctx", "A.b"] {
            assert!(!cap_ns(ns).is_valid(), "{ns}");
        }
        assert!(cap_ns("orch.*").is_valid());
        assert!(cap_ns("orch.run-1").is_valid());
        // Invalid capabilities are dropped from a grant set.
        assert!(Grants::new([cap_ns("*")]).is_empty());
    }

    #[test]
    fn allows_matches_namespaces_exactly() {
        let g = Grants::new([cap_ns("orch.*"), cap_ns("notes")]);
        assert!(g.allows(&Action::ReadNs("orch.abc")));
        assert!(g.allows(&Action::ReadNs("notes")));
        assert!(!g.allows(&Action::ReadNs("orch")));
        assert!(!g.allows(&Action::ReadNs("orchestra")));
        assert!(!g.allows(&Action::ReadNs("notes2")));
        assert!(!g.allows(&Action::WriteNs("notes")));
        assert!(!g.allows(&Action::Spawn(1)));
    }

    #[test]
    fn default_policy_denies_unknown_and_gates_effects() {
        let policy = DefaultPolicy::conservative();
        let grants = Grants::new([
            tool("darm_context_resolve"),
            tool("darm_context_put"),
            tool("darm_shell_exec"),
            tool("darm_orch_run"),
        ]);
        let s = subject(grants);
        let args = json!({});
        let call = |name: &str| policy.check(&s, &Action::CallTool { name, args: &args });
        assert_eq!(call("darm_context_resolve"), Decision::Allow);
        assert_eq!(call("darm_context_put"), Decision::RequireApproval);
        // Granted but unknown to the policy: denied (no shell, no recursion).
        assert_eq!(call("darm_shell_exec"), Decision::Deny("unknown_tool"));
        assert_eq!(call("darm_orch_run"), Decision::Deny("unknown_tool"));
        // Known but not granted.
        assert_eq!(
            call("darm_memory_search"),
            Decision::Deny("tool_not_granted")
        );
        assert_eq!(call("rm"), Decision::Deny("unknown_tool"));
    }

    #[test]
    fn default_policy_bounds_args_and_deny_list() {
        let mut policy = DefaultPolicy::conservative();
        let s = subject(Grants::new([tool("darm_context_resolve")]));
        let big = json!({"x": "a".repeat(20_000)});
        assert_eq!(
            policy.check(
                &s,
                &Action::CallTool {
                    name: "darm_context_resolve",
                    args: &big
                }
            ),
            Decision::Deny("args_too_large")
        );
        let mut deep = json!(1);
        for _ in 0..30 {
            deep = json!([deep]);
        }
        assert_eq!(
            policy.check(
                &s,
                &Action::CallTool {
                    name: "darm_context_resolve",
                    args: &deep
                }
            ),
            Decision::Deny("args_too_deep")
        );
        policy.deny_tools.insert("darm_context_resolve".into());
        assert_eq!(
            policy.check(
                &s,
                &Action::CallTool {
                    name: "darm_context_resolve",
                    args: &json!({})
                }
            ),
            Decision::Deny("tool_denied")
        );
    }

    #[test]
    fn model_and_put_checks() {
        let policy = DefaultPolicy::conservative();
        let s = subject(Grants::new([
            Capability::Model {
                prefix: "qwen".into(),
            },
            Capability::WriteNs {
                ns: "orch.*".into(),
            },
        ]));
        assert_eq!(
            policy.check(&s, &Action::UseModel("qwen3-8b")),
            Decision::Allow
        );
        assert_eq!(policy.check(&s, &Action::UseModel("")), Decision::Allow);
        assert_eq!(
            policy.check(&s, &Action::UseModel("llama")),
            Decision::Deny("model_not_granted")
        );
        assert_eq!(policy.check(&s, &Action::PutContext(10)), Decision::Allow);
        assert_eq!(
            policy.check(&s, &Action::PutContext(u64::MAX)),
            Decision::Deny("put_too_large")
        );
        let none = subject(Grants::default());
        assert_eq!(
            policy.check(&none, &Action::UseModel("")),
            Decision::Deny("model_not_granted")
        );
        assert_eq!(
            policy.check(&none, &Action::ReadNs("orch.x")),
            Decision::Deny("namespace_not_granted")
        );
    }
}
