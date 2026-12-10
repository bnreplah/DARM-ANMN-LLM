//! Sans-IO replication engine: no sockets, no timers. The caller supplies
//! time and the peer list and sends the returned messages.

use crate::anchor::AnchorView;
use crate::namespace::NamespaceName;
use crate::reference::ContextId;
use crate::store::ContextStore;
use crate::wire::CtxWire;
use darm_core::NodeId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncConfig {
    pub replicas: u8,
    pub max_inflight_per_peer: usize,
    pub bucket_burst: u32,
    pub bucket_per_sec: u32,
    pub max_pending_fetch: usize,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            replicas: 2,
            max_inflight_per_peer: 8,
            bucket_burst: 200,
            bucket_per_sec: 50,
            max_pending_fetch: 256,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerInfo {
    /// Mesh peer id (transport identity).
    pub peer: String,
    /// DARM node id, only when proven by a session or binding.
    pub node: Option<NodeId>,
    pub rtt_ms: Option<f64>,
    pub trust: f64,
    pub session: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxOut {
    /// Empty string = direct peers.
    pub target: String,
    pub message: CtxWire,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchState {
    Pending { attempts: u8 },
    Done,
    Failed(String),
    Unknown,
}

#[derive(Debug)]
pub struct CtxSync {
    cfg: SyncConfig,
    local: NodeId,
}

impl CtxSync {
    pub fn new(cfg: SyncConfig, local: NodeId) -> Self {
        Self { cfg, local }
    }

    pub fn config(&self) -> &SyncConfig {
        &self.cfg
    }

    pub fn local(&self) -> &NodeId {
        &self.local
    }

    pub fn handle(
        &mut self,
        _store: &mut ContextStore,
        _view: &dyn AnchorView,
        _peer: &PeerInfo,
        _msg: CtxWire,
        _now_ms: u64,
    ) -> Vec<CtxOut> {
        Vec::new()
    }

    pub fn tick(
        &mut self,
        _store: &mut ContextStore,
        _peers: &[PeerInfo],
        _now_ms: u64,
    ) -> Vec<CtxOut> {
        Vec::new()
    }

    /// Start a bounded fetch for a `Missing` reference.
    pub fn request(
        &mut self,
        _ns: &NamespaceName,
        _id: ContextId,
        _peers: &[PeerInfo],
        _now_ms: u64,
    ) -> Vec<CtxOut> {
        Vec::new()
    }

    pub fn fetch_state(&self, _id: &ContextId) -> FetchState {
        FetchState::Unknown
    }

    /// The plugin forwards this to the pheromone field.
    pub fn note_outcome(&mut self, _peer: &str, _ok: bool, _latency_ms: f64) {}
}
