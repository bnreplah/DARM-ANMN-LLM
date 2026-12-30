//! Plugin configuration, read from `DARM_*` environment variables.
//!
//! Defaults are conservative: memories stay on the node (`share = false`),
//! peer memories are never injected into prompts unless their author is
//! explicitly trusted, nothing is gossiped on a public mesh without an
//! explicit opt-in, and replication is never proposed automatically.

use crate::council_config::CouncilSettings;
use darm_compute::{ContributionPolicy, Device, FormFactor, Threshold, WorkloadKind};
use darm_core::ledger::Feature;
use darm_core::{DarmError, NodeId, Result};
use darm_protocol::PostQuantum;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Which rule finalizes ledger blocks. Every validator of a chain must use
/// the same one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsensusMode {
    /// One attestation per height. Safe, but an equivocating proposer can
    /// stall a height.
    OneVote,
    /// Lock-based BFT rounds (prevote, precommit, locks). An equivocating
    /// proposer costs a round. Validators need a data directory so their
    /// votes survive a restart.
    Locking,
}

impl ConsensusMode {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "one-vote" | "one_vote" | "legacy" => Ok(Self::OneVote),
            "locking" | "bft" => Ok(Self::Locking),
            other => Err(DarmError::Rejected(format!(
                "DARM_CONSENSUS must be one-vote|locking, got {other:?}"
            ))),
        }
    }
}

/// Whether gossip runs inside authenticated Noise sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    /// Plaintext signed gossip only (pre-session behaviour).
    Off,
    /// Establish sessions with every peer and seal traffic to peers that
    /// have one; plaintext signed gossip still flows to peers that do not.
    Preferred,
    /// Only handshakes travel in the clear; everything else is sealed, and
    /// plaintext gossip from peers is dropped. Forced on public meshes.
    Required,
}

impl SessionMode {
    fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" => Ok(Self::Off),
            "preferred" | "on" | "1" | "true" => Ok(Self::Preferred),
            "required" | "strict" => Ok(Self::Required),
            other => Err(DarmError::Rejected(format!(
                "DARM_SESSIONS must be off|preferred|required, got {other:?}"
            ))),
        }
    }
}

/// `DARM_SESSION_PQ`: whether sessions offer the hybrid ML-KEM suites.
pub fn parse_post_quantum(value: &str) -> Result<PostQuantum> {
    match value.trim().to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => Ok(PostQuantum::Off),
        "preferred" | "on" | "1" | "true" => Ok(PostQuantum::Preferred),
        "required" | "strict" => Ok(PostQuantum::Required),
        other => Err(DarmError::Rejected(format!(
            "DARM_SESSION_PQ must be off|preferred|required, got {other:?}"
        ))),
    }
}

/// `DARM_ACTIVATE`: feature activation heights, e.g. `credits@1200`.
/// Every validator of a chain must use the same schedule.
pub fn parse_activations(value: &str) -> Result<BTreeMap<Feature, u64>> {
    let mut out = BTreeMap::new();
    for item in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (name, height) = item.split_once('@').ok_or_else(|| {
            DarmError::Rejected(format!(
                "DARM_ACTIVATE item {item:?} must be feature@height"
            ))
        })?;
        let feature = Feature::parse(name)
            .ok_or_else(|| DarmError::Rejected(format!("unknown feature {name:?}")))?;
        let height: u64 = height
            .trim()
            .parse()
            .map_err(|_| DarmError::Rejected(format!("bad activation height in {item:?}")))?;
        if out.insert(feature, height).is_some() {
            return Err(DarmError::Rejected(format!("{name} listed twice")));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct DarmConfig {
    pub data_dir: Option<PathBuf>,
    /// Ledger chain name. Every validator of one chain must use the same.
    pub chain_name: Option<String>,
    /// Ledger validators. Empty means "this node alone".
    pub validators: Vec<NodeId>,
    /// Authors whose mesh memories may be injected into prompts.
    pub trusted_authors: Vec<NodeId>,
    /// Store chat exchanges as (local) episodic memories.
    pub remember: bool,
    /// Infer outcome reports from conversations (`DARM_AUTO_OUTCOME`).
    /// `None`: on, except on a public mesh.
    pub auto_outcome: Option<bool>,
    /// Make new memories mesh-scoped and gossip them.
    pub share: bool,
    /// Allow memory/ledger gossip on a public mesh.
    pub allow_public_gossip: bool,
    /// Submit `replicate` proposals when the swarm policy recommends it.
    pub propose_replication: bool,
    /// Number of memories injected per turn.
    pub recall_top_k: usize,
    /// Character budget for injected memory context.
    pub recall_budget_chars: usize,
    /// Concurrent requests this node considers full capacity.
    pub capacity: u32,
    /// Latency the lifecycle considers healthy.
    pub target_latency_ms: f64,
    /// DARM-ANN archive node to mirror finalized blocks and shared memories to.
    pub archive_url: Option<String>,
    /// File holding the archive's write bearer token.
    pub archive_token_file: Option<PathBuf>,
    /// PEM root that alone vouches for the archive's HTTPS certificate
    /// (private CA for air-gapped networks). Unset uses the system roots.
    pub archive_ca_file: Option<PathBuf>,
    /// Join the compute pool (advertise this node's CPUs/GPUs).
    pub compute_pool: bool,
    pub form_factor: FormFactor,
    /// Operator-declared accelerators (`DARM_GPUS`).
    pub gpus: Vec<Device>,
    /// Workload kinds this node's operator agrees to serve.
    pub workloads: Vec<WorkloadKind>,
    /// What the device owner contributes, and under which conditions.
    pub policy: ContributionPolicy,
    /// Start in a metered-network state (phones on cellular).
    pub metered: bool,
    pub sessions: SessionMode,
    /// Hybrid ML-KEM-768 session suites: off, preferred or required.
    pub post_quantum: PostQuantum,
    /// Feature activation heights (`DARM_ACTIVATE`). Empty: none active.
    pub activations: BTreeMap<Feature, u64>,
    pub consensus: ConsensusMode,
    /// New-node weight ramp for the compute pool (Volume 1 §11 VoteWeight).
    pub pool_min_age_ms: u64,
    /// Default CDCP admission threshold τ_c for compute results.
    pub admission_threshold: Threshold,
    /// Assumed per-validator miss rate for *modeled* admission estimates
    /// (Paper 1: 0.01 conservative, 5e-4 optimistic). Not a measurement.
    pub assumed_p_node: f64,
    /// Context, vector, cortex and orchestration (`DARM_CTX*`, `DARM_ORCH*`).
    pub fabric: FabricConfig,
    /// Multi-model deliberation (`DARM_COUNCIL*`). Off by default.
    pub council: CouncilSettings,
}

impl Default for DarmConfig {
    fn default() -> Self {
        Self {
            data_dir: None,
            chain_name: None,
            validators: Vec::new(),
            trusted_authors: Vec::new(),
            remember: true,
            auto_outcome: None,
            share: false,
            allow_public_gossip: false,
            propose_replication: false,
            recall_top_k: 5,
            recall_budget_chars: 4_000,
            capacity: 8,
            target_latency_ms: 8_000.0,
            archive_url: None,
            archive_token_file: None,
            archive_ca_file: None,
            compute_pool: true,
            form_factor: FormFactor::Server,
            gpus: Vec::new(),
            workloads: vec![WorkloadKind::Inference, WorkloadKind::Embedding],
            policy: ContributionPolicy::for_form_factor(FormFactor::Server),
            metered: false,
            sessions: SessionMode::Preferred,
            post_quantum: PostQuantum::Off,
            activations: BTreeMap::new(),
            consensus: ConsensusMode::OneVote,
            pool_min_age_ms: darm_compute::pool::DEFAULT_MIN_AGE_MS,
            admission_threshold: Threshold::TWO_THIRDS,
            assumed_p_node: 0.01,
            fabric: FabricConfig::default(),
            council: CouncilSettings::default(),
        }
    }
}

/// How context blobs replicate between nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtxSyncMode {
    /// Replicate only namespaces whose policy says `Mesh`.
    Auto,
    Off,
    Mesh,
}

/// Fabric settings. Every numeric value is clamped to a hard ceiling; a
/// value that does not parse fails startup naming the key.
#[derive(Debug, Clone, PartialEq)]
pub struct FabricConfig {
    /// `DARM_CTX` (default on): context tools, `darm.ctx` expansion, anchoring.
    pub ctx: bool,
    pub ctx_max_blob_bytes: u64,
    pub ctx_max_total_mb: u64,
    pub ctx_policy_file: Option<PathBuf>,
    /// Namespaces chat callers (the OpenAI API) may reference.
    pub ctx_api_namespaces: Vec<String>,
    pub ctx_replicas: u8,
    pub ctx_sync: CtxSyncMode,
    pub ctx_anchor_interval_s: u64,
    pub ctx_budget_chars: usize,
    /// Archive every successful chat exchange here (off when `None`).
    pub ctx_scribe_namespace: Option<String>,
    pub vector_max_records: u64,
    pub vector_max_mb: u64,
    /// `DARM_CORTEX` (default on): learned pathways.
    pub cortex: bool,
    /// `DARM_ORCH` (default on): orchestrator tools.
    pub orch: bool,
    pub orch_max_runs: usize,
    pub orch_concurrency: usize,
    pub orch_grants_file: Option<PathBuf>,
    pub orch_tools_approval: Vec<String>,
}

impl Default for FabricConfig {
    fn default() -> Self {
        Self {
            ctx: true,
            ctx_max_blob_bytes: 4 * 1024 * 1024,
            ctx_max_total_mb: 512,
            ctx_policy_file: None,
            ctx_api_namespaces: Vec::new(),
            ctx_replicas: 2,
            ctx_sync: CtxSyncMode::Auto,
            ctx_anchor_interval_s: 300,
            ctx_budget_chars: 24_000,
            ctx_scribe_namespace: None,
            vector_max_records: 100_000,
            vector_max_mb: 256,
            cortex: true,
            orch: true,
            orch_max_runs: 2,
            orch_concurrency: 4,
            orch_grants_file: None,
            orch_tools_approval: Vec::new(),
        }
    }
}

fn reject(key: &str, why: &str) -> DarmError {
    DarmError::Rejected(format!("{key}: {why}"))
}

fn strict_flag(get: &dyn Fn(&str) -> Option<String>, key: &str, default: bool) -> Result<bool> {
    match get(key).map(|v| v.trim().to_ascii_lowercase()) {
        None => Ok(default),
        Some(v) if matches!(v.as_str(), "on" | "1" | "true" | "yes") => Ok(true),
        Some(v) if matches!(v.as_str(), "off" | "0" | "false" | "no") => Ok(false),
        Some(_) => Err(reject(key, "must be on|off")),
    }
}

/// Unparsable fails startup; out of range clamps.
fn strict_num(
    get: &dyn Fn(&str) -> Option<String>,
    key: &str,
    default: u64,
    range: std::ops::RangeInclusive<u64>,
) -> Result<u64> {
    match get(key) {
        None => Ok(default.clamp(*range.start(), *range.end())),
        Some(v) => v
            .trim()
            .parse::<u64>()
            .map(|n| n.clamp(*range.start(), *range.end()))
            .map_err(|_| reject(key, "must be a non-negative integer")),
    }
}

fn name_list(get: &dyn Fn(&str) -> Option<String>, key: &str, max: usize) -> Result<Vec<String>> {
    let Some(value) = get(key) else {
        return Ok(Vec::new());
    };
    let items: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if items.len() > max {
        return Err(reject(key, "too many entries"));
    }
    Ok(items)
}

fn valid_ns(name: &str) -> bool {
    darm_context::NamespaceName::parse(name).is_ok()
}

impl FabricConfig {
    /// Parse from any key lookup (the process environment in production).
    /// Never panics; every error names the offending key and never echoes a
    /// secret (none of these keys holds one).
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let d = Self::default();
        let ctx_api_namespaces = name_list(get, "DARM_CTX_API_NAMESPACES", 16)?;
        if let Some(bad) = ctx_api_namespaces.iter().find(|n| !valid_ns(n)) {
            return Err(reject(
                "DARM_CTX_API_NAMESPACES",
                &format!("invalid namespace {bad:?}"),
            ));
        }
        let scribe = get("DARM_CTX_SCRIBE_NAMESPACE")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if scribe.as_deref().is_some_and(|n| !valid_ns(n)) {
            return Err(reject("DARM_CTX_SCRIBE_NAMESPACE", "invalid namespace"));
        }
        let sync = match get("DARM_CTX_SYNC").map(|v| v.trim().to_ascii_lowercase()) {
            None => d.ctx_sync,
            Some(v) if v == "off" => CtxSyncMode::Off,
            Some(v) if v == "mesh" => CtxSyncMode::Mesh,
            Some(_) => return Err(reject("DARM_CTX_SYNC", "must be off|mesh")),
        };
        let tools = name_list(get, "DARM_ORCH_TOOLS_APPROVAL", 32)?;
        if tools
            .iter()
            .any(|t| !darm_orchestrator::policy::tool_name_ok(t))
        {
            return Err(reject("DARM_ORCH_TOOLS_APPROVAL", "invalid tool name"));
        }
        let path = |key: &str| {
            get(key)
                .map(|v| PathBuf::from(v.trim()))
                .filter(|p| !p.as_os_str().is_empty())
        };
        Ok(Self {
            ctx: strict_flag(get, "DARM_CTX", d.ctx)?,
            ctx_max_blob_bytes: strict_num(
                get,
                "DARM_CTX_MAX_BLOB_BYTES",
                d.ctx_max_blob_bytes,
                1..=16 * 1024 * 1024,
            )?,
            ctx_max_total_mb: strict_num(
                get,
                "DARM_CTX_MAX_TOTAL_MB",
                d.ctx_max_total_mb,
                1..=65_536,
            )?,
            ctx_policy_file: path("DARM_CTX_POLICY_FILE"),
            ctx_api_namespaces,
            ctx_replicas: strict_num(get, "DARM_CTX_REPLICAS", u64::from(d.ctx_replicas), 1..=5)?
                as u8,
            ctx_sync: sync,
            ctx_anchor_interval_s: strict_num(
                get,
                "DARM_CTX_ANCHOR_INTERVAL_S",
                d.ctx_anchor_interval_s,
                30..=86_400,
            )?,
            ctx_budget_chars: strict_num(
                get,
                "DARM_CTX_BUDGET_CHARS",
                d.ctx_budget_chars as u64,
                0..=200_000,
            )? as usize,
            ctx_scribe_namespace: scribe,
            vector_max_records: strict_num(
                get,
                "DARM_VECTOR_MAX_RECORDS",
                d.vector_max_records,
                1..=1_000_000,
            )?,
            vector_max_mb: strict_num(get, "DARM_VECTOR_MAX_MB", d.vector_max_mb, 1..=4096)?,
            cortex: strict_flag(get, "DARM_CORTEX", d.cortex)?,
            orch: strict_flag(get, "DARM_ORCH", d.orch)?,
            orch_max_runs: strict_num(get, "DARM_ORCH_MAX_RUNS", d.orch_max_runs as u64, 1..=8)?
                as usize,
            orch_concurrency: strict_num(
                get,
                "DARM_ORCH_CONCURRENCY",
                d.orch_concurrency as u64,
                1..=8,
            )? as usize,
            orch_grants_file: path("DARM_ORCH_GRANTS_FILE"),
            orch_tools_approval: tools,
        })
    }

    pub fn from_env() -> Result<Self> {
        Self::from_lookup(&|key| std::env::var(key).ok())
    }
}

fn flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn node_list(name: &str) -> Result<Vec<NodeId>> {
    let Ok(value) = std::env::var(name) else {
        return Ok(Vec::new());
    };
    value
        .split([',', ' ', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(NodeId::from_hex)
        .collect()
}

fn parse_list<T>(name: &str, parse: impl Fn(&str) -> Option<T>) -> Result<Option<Vec<T>>> {
    let Ok(value) = std::env::var(name) else {
        return Ok(None);
    };
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|item| {
            parse(item)
                .ok_or_else(|| DarmError::Rejected(format!("{name}: unknown value {item:?}")))
        })
        .collect::<Result<Vec<T>>>()
        .map(Some)
}

/// Parse an admission threshold: a fraction (`2/3`, `4/5`) or a decimal
/// (`0.8`, rounded to a thousandth). Must exceed one half.
pub fn parse_threshold(value: &str) -> Result<Threshold> {
    let value = value.trim();
    let threshold = if let Some((num, den)) = value.split_once('/') {
        let num = num.trim().parse::<u16>().ok();
        let den = den.trim().parse::<u16>().ok();
        match (num, den) {
            (Some(num), Some(den)) => Threshold { num, den },
            _ => return Err(DarmError::Rejected(format!("bad threshold {value:?}"))),
        }
    } else {
        let decimal: f64 = value
            .parse()
            .map_err(|_| DarmError::Rejected(format!("bad threshold {value:?}")))?;
        if !(0.0..=1.0).contains(&decimal) {
            return Err(DarmError::Rejected(format!("bad threshold {value:?}")));
        }
        Threshold {
            num: (decimal * 1_000.0).round() as u16,
            den: 1_000,
        }
    };
    threshold.validate()?;
    Ok(threshold)
}

/// Contribution policy: form-factor defaults, then explicit overrides.
fn policy_from_env(form_factor: FormFactor) -> Result<ContributionPolicy> {
    let mut policy = ContributionPolicy::for_form_factor(form_factor);
    policy.contribute = flag("DARM_CONTRIBUTE", policy.contribute);
    if let Some(devices) = parse_list("DARM_POOL_DEVICES", |d| {
        match d.to_ascii_lowercase().as_str() {
            "cpu" => Some(true),
            "gpu" => Some(false),
            _ => None,
        }
    })? {
        policy.allow_cpu = devices.contains(&true);
        policy.allow_gpu = devices.contains(&false);
    }
    policy.max_share_pct = number("DARM_POOL_SHARE_PCT", policy.max_share_pct).clamp(1, 100);
    policy.require_charging = flag("DARM_POOL_REQUIRE_CHARGING", policy.require_charging);
    policy.min_battery_pct = number("DARM_POOL_MIN_BATTERY_PCT", policy.min_battery_pct).min(100);
    policy.allow_metered = flag("DARM_POOL_ALLOW_METERED", policy.allow_metered);
    Ok(policy)
}

impl DarmConfig {
    pub fn from_env() -> Result<Self> {
        let defaults = Self::default();
        let form_factor = match std::env::var("DARM_FORM_FACTOR") {
            Ok(value) => FormFactor::parse(&value).ok_or_else(|| {
                DarmError::Rejected(format!("DARM_FORM_FACTOR: unknown form factor {value:?}"))
            })?,
            Err(_) => defaults.form_factor,
        };
        let gpus = match std::env::var("DARM_GPUS") {
            Ok(value) => value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(darm_compute::device::MAX_DEVICES - 1)
                .map(Device::parse_gpu)
                .collect::<Result<Vec<_>>>()?,
            Err(_) => Vec::new(),
        };
        let data_dir = std::env::var_os("DARM_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .map(|home| PathBuf::from(home).join(".mesh-llm").join("darm"))
            });
        Ok(Self {
            data_dir,
            chain_name: std::env::var("DARM_CHAIN_NAME")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            validators: node_list("DARM_VALIDATORS")?,
            trusted_authors: node_list("DARM_TRUSTED_AUTHORS")?,
            remember: flag("DARM_REMEMBER", defaults.remember),
            auto_outcome: match std::env::var("DARM_AUTO_OUTCOME") {
                Ok(_) => Some(flag("DARM_AUTO_OUTCOME", true)),
                Err(_) => defaults.auto_outcome,
            },
            share: flag("DARM_SHARE", defaults.share),
            allow_public_gossip: flag("DARM_ALLOW_PUBLIC_GOSSIP", defaults.allow_public_gossip),
            propose_replication: flag("DARM_PROPOSE_REPLICATION", defaults.propose_replication),
            recall_top_k: number("DARM_RECALL_TOP_K", defaults.recall_top_k).clamp(0, 20),
            recall_budget_chars: number("DARM_RECALL_BUDGET_CHARS", defaults.recall_budget_chars)
                .clamp(0, 32_000),
            capacity: number("DARM_CAPACITY", defaults.capacity).max(1),
            target_latency_ms: number("DARM_TARGET_LATENCY_MS", defaults.target_latency_ms)
                .max(1.0),
            archive_url: match std::env::var("DARM_ARCHIVE_URL") {
                Ok(url) if !url.trim().is_empty() => Some(validate_archive_url(url.trim())?),
                _ => None,
            },
            archive_token_file: std::env::var_os("DARM_ARCHIVE_TOKEN_FILE").map(PathBuf::from),
            archive_ca_file: std::env::var_os("DARM_ARCHIVE_CA_FILE").map(PathBuf::from),
            compute_pool: flag("DARM_COMPUTE_POOL", defaults.compute_pool),
            form_factor,
            gpus,
            workloads: parse_list("DARM_WORKLOADS", WorkloadKind::parse)?
                .filter(|w| !w.is_empty())
                .unwrap_or(defaults.workloads),
            policy: policy_from_env(form_factor)?,
            metered: flag("DARM_METERED", defaults.metered),
            sessions: match std::env::var("DARM_SESSIONS") {
                Ok(value) => SessionMode::parse(&value)?,
                Err(_) => defaults.sessions,
            },
            post_quantum: match std::env::var("DARM_SESSION_PQ") {
                Ok(value) => parse_post_quantum(&value)?,
                Err(_) => defaults.post_quantum,
            },
            activations: match std::env::var("DARM_ACTIVATE") {
                Ok(value) => parse_activations(&value)?,
                Err(_) => defaults.activations,
            },
            consensus: match std::env::var("DARM_CONSENSUS") {
                Ok(value) => ConsensusMode::parse(&value)?,
                Err(_) => defaults.consensus,
            },
            pool_min_age_ms: number("DARM_POOL_MIN_AGE_MS", defaults.pool_min_age_ms),
            admission_threshold: match std::env::var("DARM_ADMISSION_THRESHOLD") {
                Ok(value) => parse_threshold(&value)?,
                Err(_) => defaults.admission_threshold,
            },
            assumed_p_node: number("DARM_ASSUMED_P_NODE", defaults.assumed_p_node).clamp(1e-9, 0.5),
            fabric: FabricConfig::from_env()?,
            council: CouncilSettings::from_lookup(&|key| std::env::var(key).ok())?,
        })
    }
}

/// The archive receives the node's shared memories and its write token, so
/// plaintext HTTP is only allowed to the local machine.
pub fn validate_archive_url(url: &str) -> Result<String> {
    let url = url.trim_end_matches('/');
    let lower = url.to_ascii_lowercase();
    let loopback = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|prefix| {
            lower.strip_prefix(prefix).is_some_and(|rest| {
                rest.is_empty() || rest.starts_with(':') || rest.starts_with('/')
            })
        });
    if lower.starts_with("https://") || loopback {
        Ok(url.to_string())
    } else {
        Err(darm_core::DarmError::Rejected(
            "DARM_ARCHIVE_URL must be https:// (plain http only to loopback)".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_schedules_parse_and_reject_garbage() {
        let parsed = parse_activations(" credits@1200 ").unwrap();
        assert_eq!(parsed.get(&Feature::Credits), Some(&1200));
        assert!(parse_activations("").unwrap().is_empty());
        for bad in ["credits", "credits@x", "warp@5", "credits@1,credits@2"] {
            assert!(parse_activations(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn thresholds_parse_and_must_exceed_half() {
        assert_eq!(parse_threshold("2/3").unwrap(), Threshold::TWO_THIRDS);
        assert_eq!(
            parse_threshold("0.8").unwrap(),
            Threshold {
                num: 800,
                den: 1_000
            }
        );
        assert!(parse_threshold("1/2").is_err());
        assert!(parse_threshold("0.4").is_err());
        assert!(parse_threshold("3/0").is_err());
        assert!(parse_threshold("lots").is_err());
    }

    #[test]
    fn session_modes_parse_strictly() {
        assert_eq!(
            SessionMode::parse("Required").unwrap(),
            SessionMode::Required
        );
        assert_eq!(SessionMode::parse("off").unwrap(), SessionMode::Off);
        assert!(SessionMode::parse("maybe").is_err());
        assert_eq!(
            ConsensusMode::parse("Locking").unwrap(),
            ConsensusMode::Locking
        );
        assert_eq!(
            ConsensusMode::parse("one-vote").unwrap(),
            ConsensusMode::OneVote
        );
        assert!(ConsensusMode::parse("fast").is_err());
        assert_eq!(DarmConfig::default().consensus, ConsensusMode::OneVote);
    }

    #[test]
    fn darm_workloads_env_enables_harnessing() {
        // SAFETY: no other test in this crate reads or writes DARM_WORKLOADS.
        unsafe { std::env::set_var("DARM_WORKLOADS", "inference, Harnessing") };
        let parsed = DarmConfig::from_env().map(|c| c.workloads);
        unsafe { std::env::set_var("DARM_WORKLOADS", "inference,astrology") };
        let rejected = DarmConfig::from_env();
        unsafe { std::env::remove_var("DARM_WORKLOADS") };
        assert_eq!(
            parsed.unwrap(),
            vec![WorkloadKind::Inference, WorkloadKind::Harnessing]
        );
        assert!(rejected.is_err());
    }

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn fabric_defaults_are_safe() {
        let c = FabricConfig::from_lookup(&lookup(&[])).unwrap();
        assert_eq!(c, FabricConfig::default());
        assert!(
            c.ctx_api_namespaces.is_empty(),
            "no namespace exposed to API callers"
        );
        assert!(c.ctx_scribe_namespace.is_none(), "scribe is opt-in");
        assert!(c.ctx_policy_file.is_none());
        assert_eq!(c.ctx_sync, CtxSyncMode::Auto);
    }

    #[test]
    fn fabric_values_clamp_and_invalid_values_name_the_key() {
        let c = FabricConfig::from_lookup(&lookup(&[
            ("DARM_CTX_REPLICAS", "99"),
            ("DARM_CTX_ANCHOR_INTERVAL_S", "1"),
            ("DARM_CTX_MAX_BLOB_BYTES", "999999999999"),
            ("DARM_ORCH", "off"),
            ("DARM_CTX_API_NAMESPACES", "notes, docs"),
        ]))
        .unwrap();
        assert_eq!(c.ctx_replicas, 5);
        assert_eq!(c.ctx_anchor_interval_s, 30);
        assert_eq!(c.ctx_max_blob_bytes, 16 * 1024 * 1024);
        assert!(!c.orch);
        assert_eq!(c.ctx_api_namespaces, ["notes", "docs"]);
        for (key, value) in [
            ("DARM_CTX", "maybe"),
            ("DARM_CTX_REPLICAS", "many"),
            ("DARM_CTX_SYNC", "everywhere"),
            ("DARM_CTX_API_NAMESPACES", "ok,_ctx"),
            ("DARM_CTX_SCRIBE_NAMESPACE", "Bad Name"),
            ("DARM_ORCH_TOOLS_APPROVAL", "rm"),
            ("DARM_ORCH_MAX_RUNS", "-1"),
        ] {
            let err = FabricConfig::from_lookup(&lookup(&[(key, value)])).unwrap_err();
            assert!(err.to_string().contains(key), "{key}: {err}");
        }
    }

    #[test]
    fn archive_url_requires_tls_off_loopback() {
        assert!(validate_archive_url("https://archive.example/").is_ok());
        assert!(validate_archive_url("http://127.0.0.1:8088").is_ok());
        assert!(validate_archive_url("http://localhost").is_ok());
        assert!(validate_archive_url("http://archive.example").is_err());
        assert!(validate_archive_url("http://127.0.0.1.evil.example").is_err());
        assert!(validate_archive_url("http://localhost.evil.example:80").is_err());
        assert!(validate_archive_url("ftp://x").is_err());
    }
}
