//! Shared runtime state of the context fabric: the store, replication state,
//! one cortex per namespace and the orchestrator.
//!
//! Lock order, everywhere: `SharedNode` first, then `SharedCtx`. No `std`
//! lock is ever held across an `.await`. A poisoned lock is an error
//! (fail closed), never a panic.

use crate::config::{CtxSyncMode, DarmConfig, FabricConfig};
use darm_context::{
    ContextLimits, ContextPolicy, ContextStore, CtxSync, MemoryEmbedder, NamespaceName, SyncConfig,
};
use darm_core::NodeId;
use darm_cortex::{AbuseLimits, Cortex, LearnParams, ReputationView};
use darm_orchestrator::{
    Budget, Capability, DefaultPolicy, FileJournal, Grants, MemoryJournal, OrchLimits, Orchestrator,
};
use darm_vector::{TextEmbedder, VectorDb, VectorLimits};
use mesh_llm_plugin::PluginError;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub type SharedCtx = Arc<Mutex<CtxRuntime>>;

/// Most namespaces that get their own cortex.
const MAX_CORTEXES: usize = 64;
/// Most mesh peers remembered for replication.
const MAX_PEERS: usize = 256;
const MAX_GRANTS_FILE_BYTES: usize = 64 * 1024;
const MAX_POLICY_FILE_BYTES: usize = 1024 * 1024;
const EMBED_DIMS: usize = 256;

/// Lock the shared runtime; a poisoned lock is reported, not unwrapped.
pub fn lock_ctx(ctx: &SharedCtx) -> Result<MutexGuard<'_, CtxRuntime>, PluginError> {
    ctx.lock()
        .map_err(|_| PluginError::internal("context state is unavailable"))
}

/// Only the local node's own observations are counted: nothing else feeds
/// the cortex in this plugin, so reputation is all-or-nothing.
pub struct LocalReputation(pub NodeId);

impl ReputationView for LocalReputation {
    fn reputation_milli(&self, node: &NodeId) -> u16 {
        if *node == self.0 { 1000 } else { 0 }
    }
}

/// Anchor rate limits: at most one head per namespace per 60 s and eight per
/// minute in total.
#[derive(Debug, Default)]
pub struct AnchorLimiter {
    per_ns: BTreeMap<NamespaceName, u64>,
    recent: Vec<u64>,
}

impl AnchorLimiter {
    pub const PER_NS_MS: u64 = 60_000;
    pub const PER_MINUTE: usize = 8;

    /// Record an attempt, or say why it is refused.
    pub fn allow(&mut self, ns: &NamespaceName, now_ms: u64) -> Result<(), &'static str> {
        self.recent.retain(|t| now_ms.saturating_sub(*t) < 60_000);
        if self.recent.len() >= Self::PER_MINUTE {
            return Err("anchor rate limit (8 per minute)");
        }
        if let Some(last) = self.per_ns.get(ns)
            && now_ms.saturating_sub(*last) < Self::PER_NS_MS
        {
            return Err("anchor rate limit (1 per namespace per 60 s)");
        }
        self.per_ns.insert(ns.clone(), now_ms);
        self.recent.push(now_ms);
        Ok(())
    }
}

/// Per-namespace head epoch counter, persisted BEFORE a head is signed so a
/// crash can never make an honest owner sign two heads for one epoch.
#[derive(Debug)]
pub struct EpochFile {
    path: Option<PathBuf>,
    epochs: BTreeMap<String, u64>,
}

impl EpochFile {
    pub fn open(path: Option<PathBuf>) -> Result<Self, String> {
        let epochs = match &path {
            Some(p) => match std::fs::read(p) {
                Ok(bytes) => {
                    darm_orchestrator::parse_bounded::<BTreeMap<String, u64>>(&bytes, 256 * 1024)
                        .map_err(|_| "epoch file is corrupt".to_string())?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(_) => return Err("epoch file is unreadable".to_string()),
            },
            None => BTreeMap::new(),
        };
        Ok(Self { path, epochs })
    }

    /// Reserve and persist the next epoch for `ns`.
    pub fn next(&mut self, ns: &NamespaceName) -> Result<u64, String> {
        let next = self
            .epochs
            .get(ns.as_str())
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        let mut updated = self.epochs.clone();
        updated.insert(ns.as_str().to_string(), next);
        if let Some(path) = &self.path {
            let bytes = serde_json::to_vec(&updated).map_err(|_| "epoch encode".to_string())?;
            write_private(path, &bytes).map_err(|_| "epoch file is not writable".to_string())?;
        }
        self.epochs = updated;
        Ok(next)
    }
}

/// Atomic, owner-only write: temp file in the same directory, then rename.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

pub struct CtxRuntime {
    pub store: ContextStore,
    pub sync: CtxSync,
    pub embedder: Arc<dyn TextEmbedder>,
    pub cortexes: BTreeMap<NamespaceName, Cortex>,
    pub orch: Option<Orchestrator>,
    pub cfg: FabricConfig,
    pub api_allowed: Vec<NamespaceName>,
    pub local: NodeId,
    pub epochs: EpochFile,
    pub anchors: AnchorLimiter,
    /// Latest anchor memory per namespace (the `parent` of the next one).
    pub last_anchor: BTreeMap<NamespaceName, darm_core::Hash32>,
    pub last_anchor_ms: BTreeMap<NamespaceName, u64>,
    pub peers: BTreeSet<String>,
    /// Counter mixed into run nonces.
    pub next_nonce: u64,
}

fn dir_private(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|_| "cannot create the data directory".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| "cannot restrict the data directory".to_string())?;
    }
    Ok(())
}

/// Read a small operator-supplied file, never more than `max` bytes.
///
/// SECURITY: the path comes from the environment (operator-trusted), but a
/// FIFO, `/dev/zero` or a huge file must not hang or exhaust memory at
/// startup: reading stops at `max + 1` bytes and anything longer is refused.
fn read_capped(path: &Path, max: usize) -> Result<Vec<u8>, ()> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| ())?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes).map_err(|_| ())?;
    if bytes.len() > max {
        Err(())
    } else {
        Ok(bytes)
    }
}

/// The operator grants of orchestrated runs: the file if configured, else
/// conservative defaults (orchestrator namespaces, read-only tools, any model).
pub fn operator_grants(cfg: &FabricConfig) -> Result<Grants, String> {
    if let Some(path) = &cfg.orch_grants_file {
        let bytes = read_capped(path, MAX_GRANTS_FILE_BYTES)
            .map_err(|_| "DARM_ORCH_GRANTS_FILE is unreadable or too large".to_string())?;
        let caps: Vec<Capability> = darm_orchestrator::parse_bounded(&bytes, MAX_GRANTS_FILE_BYTES)
            .map_err(|_| "DARM_ORCH_GRANTS_FILE must be a JSON list of capabilities".to_string())?;
        let grants = Grants::new(caps.clone());
        if grants.capabilities().count() != caps.len() {
            return Err("DARM_ORCH_GRANTS_FILE has an invalid capability".to_string());
        }
        return Ok(grants);
    }
    let mut caps = vec![
        Capability::ReadNs {
            ns: "orch.*".into(),
        },
        Capability::WriteNs {
            ns: "orch.*".into(),
        },
        Capability::Model {
            prefix: String::new(),
        },
        Capability::Spawn { max_tasks: 16 },
    ];
    for tool in [
        "darm_context_resolve",
        "darm_context_query",
        "darm_context_list",
        "darm_vector_search",
        "darm_memory_search",
    ] {
        caps.push(Capability::Tool { name: tool.into() });
    }
    Ok(Grants::new(caps))
}

/// The one policy used both by the orchestrator (layer 1) and by the tool
/// registry's re-check (layer 2), so the two can never disagree.
pub fn orch_policy(cfg: &FabricConfig) -> DefaultPolicy {
    let mut policy = DefaultPolicy::conservative();
    policy
        .approval_tools
        .extend(cfg.orch_tools_approval.iter().cloned());
    policy
}

fn build_orchestrator(
    cfg: &FabricConfig,
    dir: Option<&Path>,
    now_ms: u64,
) -> Result<Orchestrator, String> {
    let policy = orch_policy(cfg);
    let limits = OrchLimits {
        max_runs_active: cfg.orch_max_runs,
        max_inflight_per_run: cfg.orch_concurrency,
        ..OrchLimits::default()
    };
    let journal: Box<dyn darm_orchestrator::Journal> = match dir {
        Some(d) => Box::new(
            FileJournal::open(d.join("orch-journal.log"))
                .map_err(|_| "the orchestrator journal cannot be opened".to_string())?,
        ),
        None => Box::new(MemoryJournal::new()),
    };
    let mut orch = Orchestrator::new(
        limits,
        Box::new(policy),
        operator_grants(cfg)?,
        Budget::default(),
        journal,
    );
    orch.recover(now_ms)
        .map_err(|_| "the orchestrator journal cannot be replayed".to_string())?;
    Ok(orch)
}

impl CtxRuntime {
    /// Open the runtime under `<data_dir>/ctx` (in memory without a data
    /// directory). Failure names what to fix and never includes a path.
    pub fn open(config: &DarmConfig, local: NodeId, now_ms: u64) -> Result<Self, String> {
        let cfg = config.fabric.clone();
        let dir = config.data_dir.as_ref().map(|d| d.join("ctx"));
        if let Some(d) = &dir {
            dir_private(d)?;
        }
        let policy = match &cfg.ctx_policy_file {
            Some(path) => {
                let bytes = read_capped(path, MAX_POLICY_FILE_BYTES)
                    .map_err(|_| "DARM_CTX_POLICY_FILE is unreadable or too large".to_string())?;
                ContextPolicy::from_json(&bytes, local)
                    .map_err(|_| "DARM_CTX_POLICY_FILE is invalid".to_string())?
            }
            None => ContextPolicy::closed(local),
        };
        let vector_limits = VectorLimits {
            max_records_per_collection: usize::try_from(cfg.vector_max_records)
                .unwrap_or(usize::MAX),
            max_total_bytes: cfg.vector_max_mb.saturating_mul(1024 * 1024),
            ..VectorLimits::default()
        }
        .clamped();
        let vectors = VectorDb::open(dir.as_ref().map(|d| d.join("vector")), vector_limits)
            .map_err(|_| "the vector database cannot be opened".to_string())?;
        let limits = ContextLimits {
            max_blob_bytes: cfg.ctx_max_blob_bytes,
            max_total_bytes: cfg.ctx_max_total_mb.saturating_mul(1024 * 1024),
            max_resolve_chars: cfg.ctx_budget_chars.max(1),
            ..ContextLimits::default()
        };
        let mut store = ContextStore::open(dir.clone(), local, limits, policy, vectors)
            .map_err(|_| "the context store cannot be opened".to_string())?;
        let embedder: Arc<dyn TextEmbedder> = Arc::new(MemoryEmbedder::new(
            Arc::new(darm_memory::HashingEmbedder::new(EMBED_DIMS)),
            format!("darm-hash/{EMBED_DIMS}"),
        ));
        store.set_embedder(Arc::clone(&embedder));
        let sync_cfg = SyncConfig {
            replicas: cfg.ctx_replicas,
            ..SyncConfig::default()
        };
        let api_allowed = cfg
            .ctx_api_namespaces
            .iter()
            .filter_map(|n| NamespaceName::parse(n).ok())
            .collect();
        let orch = if cfg.orch {
            Some(build_orchestrator(&cfg, dir.as_deref(), now_ms)?)
        } else {
            None
        };
        let epochs = EpochFile::open(dir.as_ref().map(|d| d.join("epochs.json")))?;
        Ok(Self {
            store,
            sync: CtxSync::new(sync_cfg, local),
            embedder,
            cortexes: BTreeMap::new(),
            orch,
            cfg,
            api_allowed,
            local,
            epochs,
            anchors: AnchorLimiter::default(),
            last_anchor: BTreeMap::new(),
            last_anchor_ms: BTreeMap::new(),
            peers: BTreeSet::new(),
            next_nonce: now_ms,
        })
    }

    /// Whether replication is active at all.
    pub fn sync_enabled(&self) -> bool {
        match self.cfg.ctx_sync {
            CtxSyncMode::Off => false,
            CtxSyncMode::Mesh => true,
            CtxSyncMode::Auto => self
                .store
                .policy()
                .explicit_namespaces()
                .iter()
                .any(|ns| self.store.policy().policy(ns).is_mesh()),
        }
    }

    /// The cortex of `ns`, created on first use (bounded). `None` when
    /// cortex is off or the cap is reached.
    pub fn cortex_for(&mut self, ns: &NamespaceName) -> Option<&Cortex> {
        if !self.cfg.cortex {
            return None;
        }
        if !self.cortexes.contains_key(ns) {
            if self.cortexes.len() >= MAX_CORTEXES {
                return None;
            }
            let cortex =
                Cortex::try_new(self.local, LearnParams::default(), AbuseLimits::default()).ok()?;
            self.cortexes.insert(ns.clone(), cortex);
        }
        self.cortexes.get(ns)
    }

    pub fn note_peer(&mut self, peer: &str) {
        if self.peers.len() < MAX_PEERS && peer.len() <= 128 {
            self.peers.insert(peer.to_string());
        }
    }

    pub fn fresh_nonce(&mut self) -> u64 {
        self.next_nonce = self.next_nonce.wrapping_add(1);
        self.next_nonce
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ns(s: &str) -> NamespaceName {
        NamespaceName::parse(s).unwrap()
    }

    #[test]
    fn anchor_limiter_enforces_both_limits() {
        let mut l = AnchorLimiter::default();
        assert!(l.allow(&ns("a"), 0).is_ok());
        assert!(l.allow(&ns("a"), 59_999).is_err());
        assert!(l.allow(&ns("a"), 60_000).is_ok());
        let mut l = AnchorLimiter::default();
        for i in 0..8 {
            assert!(l.allow(&ns(&format!("n{i}")), 1_000 + i).is_ok());
        }
        assert!(l.allow(&ns("n9"), 2_000).is_err(), "9th in a minute");
        assert!(l.allow(&ns("n9"), 62_000).is_ok());
    }

    #[test]
    fn epochs_persist_before_use_and_never_repeat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("epochs.json");
        let mut f = EpochFile::open(Some(path.clone())).unwrap();
        assert_eq!(f.next(&ns("a")).unwrap(), 1);
        assert_eq!(f.next(&ns("a")).unwrap(), 2);
        assert_eq!(f.next(&ns("b")).unwrap(), 1);
        drop(f);
        let mut again = EpochFile::open(Some(path.clone())).unwrap();
        assert_eq!(
            again.next(&ns("a")).unwrap(),
            3,
            "a restart cannot reuse an epoch"
        );
        std::fs::write(&path, b"garbage").unwrap();
        assert!(EpochFile::open(Some(path)).is_err());
    }

    #[test]
    fn default_operator_grants_have_no_write_outside_orch() {
        let g = operator_grants(&FabricConfig::default()).unwrap();
        use darm_orchestrator::Action;
        assert!(g.allows(&Action::WriteNs("orch.run1")));
        assert!(!g.allows(&Action::WriteNs("notes")));
        assert!(!g.allows(&Action::ReadNs("notes")));
    }
}
