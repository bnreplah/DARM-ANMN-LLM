//! The fabric manifest: which models are nested inside `darm`, where every
//! model sits in the tree, and how the council starts.
//!
//! Children are files this node owns, checked by hash. Placements seat models
//! the mesh already serves, of any size. A child's file name is derived from
//! its validated name, so a manifest cannot point outside its directory.

use crate::roster::Rank;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const VERSION: u32 = 1;
pub const MAX_CHILDREN: usize = 32;
/// Deepest nesting, e.g. `code/rust/unsafe`.
pub const MAX_DEPTH: usize = 3;
pub const MAX_PLACEMENTS: usize = 64;
const MAX_NAME: usize = 64;
const MAX_MODEL_ID: usize = 256;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Child {
    /// Model id the child is served under.
    pub name: String,
    pub rank: Rank,
    /// Position in the tree; empty sits at the top.
    #[serde(default)]
    pub group: Vec<String>,
    /// Lowercase hex SHA-256 of `models/<name>.gguf`.
    pub sha256: String,
    /// Whether `models/<name>.jinja` overrides the embedded chat template.
    #[serde(default)]
    pub chat_template: bool,
    /// Repetition penalty in thousandths, when the model needs one.
    #[serde(default)]
    pub repeat_penalty_milli: Option<u32>,
}

/// Where a model that the mesh already serves sits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// Model id as listed by the node's `/v1/models`.
    pub model: String,
    pub rank: Rank,
    #[serde(default)]
    pub group: Vec<String>,
}

/// How the council starts. Each value is a default that the matching
/// `DARM_COUNCIL*` variable overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Startup {
    /// `off`, `opt-in` or `always`.
    pub mode: Option<String>,
    pub chamber_size: Option<u32>,
    pub max_members: Option<u32>,
    pub max_calls: Option<u32>,
    pub consensus_milli: Option<u32>,
    pub audit_milli: Option<u32>,
    /// Seat only the models this manifest names.
    pub placed_only: bool,
    /// Put the decision router in front of the council (`DARM_ROUTER`).
    pub router: Option<bool>,
    /// Hours a decision is recognized, 1 to 720.
    pub router_ttl_hours: Option<u32>,
    /// Different models that must approve an answer, 1 to 3.
    pub router_min_verifiers: Option<u32>,
    /// Odds the verifiers' evidence must reach, 2 to 100.
    pub router_confidence: Option<u32>,
    /// `middle` (middle and upper tiers may verify) or `upper`.
    pub router_verifier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub children: Vec<Child>,
    #[serde(default)]
    pub placements: Vec<Placement>,
    #[serde(default)]
    pub council: Startup,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: VERSION,
            children: Vec::new(),
            placements: Vec::new(),
            council: Startup::default(),
        }
    }
}

/// Names and group segments: they become file names and INI section headers.
pub fn name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    name.len() <= MAX_NAME
        && chars.next().is_some_and(plain)
        && chars.all(|c| plain(c) || matches!(c, '.' | '_' | '-'))
}

fn group_ok(group: &[String]) -> bool {
    group.len() <= MAX_DEPTH && group.iter().all(|g| name_ok(g))
}

fn placement_ok(placement: &Placement) -> Result<(), String> {
    let model = &placement.model;
    if model.is_empty() || model.len() > MAX_MODEL_ID || model.chars().any(char::is_control) {
        return Err("bad model id in placements".into());
    }
    if !group_ok(&placement.group) {
        return Err(format!("{model}: bad group path"));
    }
    Ok(())
}

fn child_ok(child: &Child) -> Result<(), String> {
    let name = &child.name;
    if !name_ok(name) {
        return Err(format!("bad child name {name:?}"));
    }
    if !group_ok(&child.group) {
        return Err(format!("{name}: bad group path"));
    }
    if child.sha256.len() != 64
        || !child
            .sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "{name}: sha256 must be 64 lowercase hex characters"
        ));
    }
    if child
        .repeat_penalty_milli
        .is_some_and(|p| !(1_000..=2_000).contains(&p))
    {
        return Err(format!("{name}: repeat penalty must be 1000..=2000"));
    }
    Ok(())
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err("manifest is too large".into());
        }
        let manifest: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("manifest does not parse: {e}"))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version != VERSION {
            return Err(format!("unsupported manifest version {}", self.version));
        }
        if self.children.len() > MAX_CHILDREN {
            return Err("too many children".into());
        }
        let mut names = BTreeSet::new();
        for child in &self.children {
            child_ok(child)?;
            if !names.insert(child.name.as_str()) {
                return Err(format!("{} is listed twice", child.name));
            }
        }
        if self.placements.len() > MAX_PLACEMENTS {
            return Err("too many placements".into());
        }
        for placement in &self.placements {
            placement_ok(placement)?;
            if !names.insert(placement.model.as_str()) {
                return Err(format!("{} is listed twice", placement.model));
            }
        }
        let mode = self.council.mode.as_deref();
        if !matches!(mode, None | Some("off" | "opt-in" | "always")) {
            return Err("council mode must be off, opt-in or always".into());
        }
        let council = &self.council;
        if council
            .router_ttl_hours
            .is_some_and(|h| !(1..=720).contains(&h))
        {
            return Err("router memory must be 1 to 720 hours".into());
        }
        if council
            .router_min_verifiers
            .is_some_and(|n| !(1..=3).contains(&n))
        {
            return Err("router verifiers must be 1 to 3".into());
        }
        if council
            .router_confidence
            .is_some_and(|n| !(2..=100).contains(&n))
        {
            return Err("router confidence must be 2 to 100".into());
        }
        if !matches!(
            council.router_verifier.as_deref(),
            None | Some("middle" | "upper")
        ) {
            return Err("router verifier must be middle or upper".into());
        }
        Ok(())
    }

    /// Rank and group of a model this manifest names.
    pub fn place(&self, model: &str) -> Option<(Rank, &[String])> {
        let child = self.children.iter().find(|c| c.name == model);
        let placed = self.placements.iter().find(|p| p.model == model);
        child
            .map(|c| (c.rank, c.group.as_slice()))
            .or_else(|| placed.map(|p| (p.rank, p.group.as_slice())))
    }
}
