//! One DARM-ANN node: identity, ledger replica, memory store, pheromone
//! field and lifecycle. Pure state machine: every method takes `now_ms` and
//! returns the gossip it wants sent, so it can be tested without a mesh.

use crate::compute::ComputeState;
use crate::config::{DarmConfig, SessionMode};
use crate::council_state::CouncilState;
use crate::router_state::RouterState;
use crate::sessions::Sessions;
use crate::wire::{MAX_BLOCKS_PER_SYNC, MAX_MEMORIES_PER_PUSH, Outbound, Wire};
use darm_core::ledger::{
    ChainConfig, EntryBody, Ledger, ProposalOutcome, SignedEntry, ValidatorSet,
    locking::Step,
    store::{BlockLog, VoteLog},
};
use darm_core::{DarmError, Hash32, NodeId, NodeIdentity, Result};
use darm_memory::{
    Hit, MemoryKind, MemoryLimits, MemoryLog, MemoryRecord, MemoryStore, Origin, Scope,
    SearchOptions, SignedMemory,
};
use darm_swarm::{
    Genome, Lifecycle, PheromoneField, ReplicationPolicy, ReplicationRecommendation, Role,
    RouteKey, Signals,
};
use serde_json::{Value, json};
use std::collections::HashMap;

const ANNOUNCE_INTERVAL_MS: u64 = 30_000;
const ROUND_TIMEOUT_MS: u64 = 10_000;
/// While a height is stuck, pending entries are offered again this often: an
/// entry is gossiped once, so a peer whose session was not up yet would
/// otherwise never see it and could not validate blocks that include it.
const REBROADCAST_MS: u64 = 5_000;
/// Most pending entries offered at once; bounds the traffic a stall causes.
const MAX_REBROADCAST_ENTRIES: usize = 32;
const MEMORIES_PER_PUSH: usize = 24;
const MAX_REQUEST_IDS: usize = 64;
const REPLICATION_COOLDOWN_MS: u64 = 60 * 60 * 1_000;
const REPLICATION_VOTING_MS: u64 = 60 * 60 * 1_000;
/// Per-peer token bucket for inbound gossip.
const BUCKET_CAPACITY: f64 = 200.0;
const BUCKET_REFILL_PER_SEC: f64 = 50.0;
/// Node-wide bucket. Source peer ids are unauthenticated, so per-peer
/// buckets alone can be sidestepped by rotating claimed ids.
const GLOBAL_BUCKET_CAPACITY: f64 = 2_000.0;
const GLOBAL_BUCKET_REFILL_PER_SEC: f64 = 500.0;
const MAX_TRACKED_PEERS: usize = 4_096;
const MAX_OUTSTANDING: usize = 4_096;
/// Attestations that arrived before their block (gossip reorders). Bounded
/// because they are unverified until the block is known.
const MAX_EARLY_BLOCKS: usize = 64;
const MAX_EARLY_PER_BLOCK: usize = 64;

/// One periodic duty of [`DarmNode::tick`].
type TickStep = fn(&mut DarmNode, u64) -> Result<Vec<Outbound>>;

#[derive(Debug, Default, Clone, Copy)]
struct Window {
    successes: u32,
    failures: u32,
    latency_sum_ms: f64,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated_ms: u64,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Counters {
    pub gossip_received: u64,
    pub gossip_rejected: u64,
    pub gossip_rate_limited: u64,
    pub memories_from_peers: u64,
    pub plaintext_refused: u64,
    pub sealed_received: u64,
    pub adverts_received: u64,
    pub turns: u64,
    pub turns_failed: u64,
    /// Validators caught signing two different votes in one round.
    pub equivocations: u64,
}

pub struct DarmNode {
    pub config: DarmConfig,
    identity: NodeIdentity,
    ledger: Ledger,
    block_log: Option<BlockLog>,
    persisted_height: u64,
    memory: MemoryStore,
    pub(crate) auto: crate::auto_outcome::AutoOutcomes,
    pheromones: PheromoneField,
    lifecycle: Lifecycle,
    genome: Genome,
    public_mesh: bool,
    round: u32,
    proposed_at: Option<(u64, u32)>,
    last_progress_ms: u64,
    last_rebroadcast_ms: u64,
    last_announce_ms: u64,
    window: Window,
    in_flight: u32,
    buckets: HashMap<String, Bucket>,
    global_bucket: Bucket,
    /// Peer -> when we sent it a request we expect an answer to (RTT).
    outstanding: HashMap<String, u64>,
    early_attestations: HashMap<Hash32, Vec<darm_core::ledger::Attestation>>,
    /// Lock-based BFT: this validator's durable votes for the open height.
    vote_log: Option<VoteLog>,
    /// Lock-based BFT: the `(height, round, step)` being timed and when it
    /// started.
    round_timer: Option<((u64, u32, Step), u64)>,
    pub compute: ComputeState,
    pub council: CouncilState,
    pub router: RouterState,
    pub sessions: Sessions,
    registration_submitted: bool,
    pq_bind_submitted: bool,
    last_replication_ms: u64,
    replication: Vec<(Hash32, ReplicationRecommendation)>,
    archived: std::collections::HashSet<Hash32>,
    pub counters: Counters,
}

impl DarmNode {
    /// Open (or create) the node's persistent state under the configured
    /// data directory. Without one, state is in-memory only.
    pub fn open(config: DarmConfig, now_ms: u64) -> Result<Self> {
        let Some(dir) = config.data_dir.clone() else {
            return Self::ephemeral(config, NodeIdentity::generate()?, now_ms);
        };
        std::fs::create_dir_all(&dir)?;
        restrict_dir(&dir)?;
        let identity = NodeIdentity::load_or_create(&dir.join("identity.key"))?;
        let chain = chain_config(&config, &identity)?;
        let chain_short = chain.chain_id().short();
        let log = BlockLog::new(dir.join(format!("ledger-{chain_short}.jsonl")));
        let ledger = log.load(chain)?;
        let memory = MemoryStore::open(
            MemoryLog::new(dir.join("memory.jsonl")),
            MemoryLimits::default(),
        )?;
        let votes = VoteLog::new(dir.join(format!("votes-{}.jsonl", chain_short)));
        let mut node = Self::assemble(config, identity, ledger, memory, now_ms)?;
        node.persisted_height = node.ledger.height();
        node.council = CouncilState::open(&dir.join("council.json"));
        node.router = RouterState::open(&dir.join("decisions.jsonl"))?;
        node.block_log = Some(log);
        node.vote_log = Some(votes);
        node.start_consensus()?;
        Ok(node)
    }

    pub fn ephemeral(config: DarmConfig, identity: NodeIdentity, now_ms: u64) -> Result<Self> {
        let ledger = Ledger::new(chain_config(&config, &identity)?);
        let memory = MemoryStore::new(MemoryLimits::default());
        let mut node = Self::assemble(config, identity, ledger, memory, now_ms)?;
        node.start_consensus()?;
        Ok(node)
    }

    fn assemble(
        config: DarmConfig,
        identity: NodeIdentity,
        ledger: Ledger,
        memory: MemoryStore,
        now_ms: u64,
    ) -> Result<Self> {
        let compute = ComputeState::new(&config, network_id(&config, &ledger), identity.node_id());
        let mut sessions = Sessions::new(config.sessions, config.post_quantum, compute.hints())?;
        // Sign session bindings with ML-DSA whenever the chain schedules the
        // feature, at any height: a node that waited to see its own binding
        // finalized could not sync from peers that already require the proof.
        if config
            .activations
            .contains_key(&darm_core::ledger::Feature::PqIdentity)
        {
            sessions.set_pq_identity(identity.pq_identity());
        }
        sessions.set_pq_keys(ledger.state().pq_keys().clone());
        let role = if ledger.is_validator(&identity.node_id()) {
            Role::Guard
        } else {
            Role::Worker
        };
        Ok(Self {
            config,
            identity,
            ledger,
            block_log: None,
            persisted_height: 0,
            memory,
            pheromones: PheromoneField::default(),
            lifecycle: Lifecycle::new(role, now_ms),
            genome: Genome::root(role, vec!["retrieval".into()]),
            auto: Default::default(),
            public_mesh: false,
            round: 0,
            proposed_at: None,
            last_progress_ms: now_ms,
            last_rebroadcast_ms: now_ms,
            last_announce_ms: 0,
            window: Window::default(),
            in_flight: 0,
            buckets: HashMap::new(),
            global_bucket: Bucket {
                tokens: GLOBAL_BUCKET_CAPACITY,
                updated_ms: now_ms,
            },
            outstanding: HashMap::new(),
            early_attestations: HashMap::new(),
            vote_log: None,
            round_timer: None,
            compute,
            council: CouncilState::default(),
            router: RouterState::default(),
            sessions,
            registration_submitted: false,
            pq_bind_submitted: false,
            last_replication_ms: 0,
            replication: Vec::new(),
            archived: std::collections::HashSet::new(),
            counters: Counters::default(),
        })
    }

    pub fn node_id(&self) -> NodeId {
        self.identity.node_id()
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn memory(&self) -> &MemoryStore {
        &self.memory
    }

    pub fn network(&self) -> Hash32 {
        network_id(&self.config, &self.ledger)
    }

    pub fn identity(&self) -> &NodeIdentity {
        &self.identity
    }

    /// Secure by default: on a public mesh that allows gossip at all, every
    /// message except a handshake must travel inside a session.
    pub fn set_public_mesh(&mut self, public: bool) {
        self.public_mesh = public;
        if public && self.sessions.mode == SessionMode::Preferred {
            self.sessions.mode = SessionMode::Required;
        }
    }

    /// Compute adverts are gossiped when pooling is on and the mesh allows.
    pub fn compute_gossip(&self) -> bool {
        self.compute.enabled && self.mesh_allows_gossip()
    }

    /// Final step for anything leaving this node: seal for sessions.
    pub fn finalize(&mut self, outbound: Vec<Outbound>, now_ms: u64) -> Vec<Outbound> {
        if self.outstanding.len() < MAX_OUTSTANDING {
            for item in &outbound {
                if !item.target.is_empty()
                    && matches!(
                        item.message,
                        Wire::MemoryRequest { .. } | Wire::SyncRequest { .. }
                    )
                {
                    self.outstanding
                        .entry(item.target.clone())
                        .or_insert(now_ms);
                }
            }
        }
        self.sessions.transform(outbound, now_ms)
    }

    /// Commit a verified pooled-compute result to the ledger as this node
    /// (proof of useful work). Returns the entry id and gossip.
    pub fn commit_compute(
        &mut self,
        body: EntryBody,
        now_ms: u64,
    ) -> Result<(Hash32, Vec<Outbound>)> {
        if !matches!(
            body,
            EntryBody::ComputeCommit { .. } | EntryBody::ComputeSettle { .. }
        ) {
            return Err(DarmError::Rejected(
                "not a compute commit or settlement".into(),
            ));
        }
        self.submit_signed(body, now_ms)
    }

    /// Sign and submit a governance entry (proposal, vote, validator-set
    /// change or credit grant) and gossip it.
    pub fn submit_governance(
        &mut self,
        body: EntryBody,
        now_ms: u64,
    ) -> Result<(Hash32, Vec<Outbound>)> {
        if !matches!(
            body,
            EntryBody::Proposal { .. }
                | EntryBody::Vote { .. }
                | EntryBody::ValidatorSetChange { .. }
                | EntryBody::CreditGrant { .. }
        ) {
            return Err(DarmError::Rejected("not a governance entry".into()));
        }
        self.submit_signed(body, now_ms)
    }

    fn submit_signed(&mut self, body: EntryBody, now_ms: u64) -> Result<(Hash32, Vec<Outbound>)> {
        let entry = self.sign_entry(body, now_ms)?;
        let id = entry.id();
        self.ledger.submit(entry.clone(), now_ms)?;
        let out = if self.ledger_gossip() {
            vec![Outbound::broadcast(Wire::LedgerEntry { entry })]
        } else {
            Vec::new()
        };
        Ok((id, out))
    }

    /// Routing multiplier for a mesh endpoint from the compute pool.
    pub fn route_factor(&self, mesh_peer: &str, now_ms: u64) -> f64 {
        self.compute.pool.route_factor(mesh_peer, now_ms)
    }

    fn mesh_allows_gossip(&self) -> bool {
        !self.public_mesh || self.config.allow_public_gossip
    }

    /// Memory gossip is on only when sharing is enabled.
    pub fn memory_gossip(&self) -> bool {
        self.config.share && self.mesh_allows_gossip()
    }

    /// Ledger gossip is on when the chain has more than one validator.
    /// Whether this node can reach a quorum of validators right now (itself
    /// included), judged by the sessions it has established with them.
    ///
    /// A vote is spent the moment it is cast. A validator that proposes or
    /// votes before it can reach a quorum can spend its vote on a block the
    /// others never see, and with three validators the votes then split with
    /// no way back. So proposing, voting and the round timer all wait for this.
    /// Where it cannot be judged (a single validator, no ledger gossip, or
    /// sessions switched off) there is nothing to wait for.
    pub(crate) fn quorum_reachable(&self) -> bool {
        if !self.ledger_gossip() || !self.sessions.enabled() {
            return true;
        }
        let mut reachable = self.sessions.proven_peers();
        reachable.push(self.node_id());
        self.ledger.validators().has_quorum(reachable.iter())
    }

    pub fn ledger_gossip(&self) -> bool {
        self.ledger.validators().len() > 1 && self.mesh_allows_gossip()
    }

    /// How much a memory author is trusted for prompt injection.
    pub fn trust(&self, author: &NodeId) -> f32 {
        if *author == self.node_id() {
            return 1.0;
        }
        if self.config.trusted_authors.contains(author) || self.ledger.is_validator(author) {
            let reputation = self.ledger.state().reputation(author) as f32 / 1_000.0;
            return (0.5 + reputation / 10.0).clamp(0.0, 1.0);
        }
        0.0
    }

    /// How much to trust a node with compute work. Unlike prompt injection
    /// (where unknown authors get zero), unknown workers may compute, since
    /// replicated, thresholded agreement checks them, but at reduced weight
    /// scaled by ledger reputation. The ceiling follows the bootstrap phase
    /// (Volume 1.1 §3.1): while the validator set is a small federated
    /// genesis, unsponsored nodes can barely influence placement; it rises
    /// as the network graduates. Public meshes stay lower still.
    pub fn compute_trust(&self, node: &NodeId) -> f64 {
        let explicit = f64::from(self.trust(node));
        if explicit > 0.0 {
            return explicit;
        }
        let reputation = self.ledger.state().reputation(node) as f64 / 2_000.0;
        let phase_ceiling: f64 = match self.ledger.validators().security_phase() {
            darm_core::ledger::SecurityPhase::FederatedGenesis => 0.1,
            darm_core::ledger::SecurityPhase::GraduatedOnboarding => 0.3,
            darm_core::ledger::SecurityPhase::PermissionlessBft => 0.5,
        };
        let ceiling = if self.public_mesh {
            phase_ceiling.min(0.2)
        } else {
            phase_ceiling
        };
        reputation.clamp(0.0, ceiling)
    }

    /// Measured RTT to a DARM node over its session, if any.
    pub fn rtt_to(&self, node: &NodeId) -> Option<f64> {
        self.sessions.rtt_to(node)
    }

    // ----- memory -------------------------------------------------------

    pub fn recall(&mut self, query: &str, namespace: &str, limit: usize, now_ms: u64) -> Vec<Hit> {
        let tag = namespace_tag(namespace);
        let trusted: Vec<(NodeId, f32)> = self
            .config
            .trusted_authors
            .iter()
            .chain(self.ledger.validators().members().map(|(n, _)| n))
            .map(|n| (*n, self.trust(n)))
            .chain(std::iter::once((self.node_id(), 1.0)))
            .collect();
        let trust = move |author: &NodeId| {
            trusted
                .iter()
                .find(|(n, _)| n == author)
                .map_or(0.0, |(_, t)| *t)
        };
        let options = SearchOptions {
            limit,
            trust: &trust,
            required_tag: Some(&tag),
            ..SearchOptions::default()
        };
        self.memory.search(query, &options, now_ms)
    }

    /// Write a memory as this node. Mesh-scoped memories are committed to
    /// the ledger and pushed to peers.
    pub fn remember(
        &mut self,
        mut record: MemoryRecord,
        namespace: &str,
        now_ms: u64,
    ) -> Result<(SignedMemory, Vec<Outbound>)> {
        let tag = namespace_tag(namespace);
        if !record.tags.contains(&tag) {
            record.tags.push(tag);
        }
        record.created_ms = now_ms;
        let signed = self.memory.remember(&self.identity, record)?;
        let mut out = Vec::new();
        if signed.record.scope == Scope::Mesh {
            let entry = self.sign_entry(
                EntryBody::MemoryCommit {
                    memory: signed.id(),
                    importance_milli: signed.record.importance_milli,
                },
                now_ms,
            )?;
            self.ledger.submit(entry.clone(), now_ms)?;
            if self.ledger_gossip() {
                out.push(Outbound::broadcast(Wire::LedgerEntry { entry }));
            }
            if self.memory_gossip() {
                out.push(Outbound::broadcast(Wire::MemoryPush {
                    memories: vec![signed.clone()],
                }));
            }
        }
        Ok((signed, out))
    }

    pub fn remember_exchange(
        &mut self,
        user: &str,
        assistant: &str,
        model: &str,
        namespace: &str,
        now_ms: u64,
    ) -> Result<(Hash32, Vec<Outbound>)> {
        let content = format!(
            "User: {}\nAssistant: {}",
            truncate_chars(user, 2_000),
            truncate_chars(assistant, 4_000)
        );
        let mut tags = vec!["chat".to_string()];
        let model_tag = sanitize_tag(&format!("model:{model}"));
        if !model_tag.is_empty() {
            tags.push(model_tag);
        }
        let record = MemoryRecord {
            author: self.node_id(),
            created_ms: now_ms,
            kind: MemoryKind::Episodic,
            scope: if self.config.share {
                Scope::Mesh
            } else {
                Scope::Local
            },
            importance_milli: 300,
            valence_milli: 0,
            tags,
            content,
            parent: None,
        };
        let (signed, out) = self.remember(record, namespace, now_ms)?;
        Ok((signed.id(), out))
    }

    pub fn forget(&mut self, id: &Hash32, now_ms: u64) -> Result<Vec<Outbound>> {
        let was_committed = self.ledger.state().is_committed(id);
        let tombstone = self.memory.forget(&self.identity, id, now_ms)?;
        let mut out = Vec::new();
        if self.memory_gossip() {
            out.push(Outbound::broadcast(Wire::Tombstone { tombstone }));
        }
        if was_committed {
            let entry = self.sign_entry(EntryBody::MemoryRevoke { memory: *id }, now_ms)?;
            self.ledger.submit(entry.clone(), now_ms)?;
            if self.ledger_gossip() {
                out.push(Outbound::broadcast(Wire::LedgerEntry { entry }));
            }
        }
        Ok(out)
    }

    // ----- routing ------------------------------------------------------

    /// Order candidate routes by pheromone desirability. `heuristic` > 0.
    pub fn rank_routes(&self, routes: &[(RouteKey, f64)], now_ms: u64, seed: u64) -> Vec<RouteKey> {
        self.pheromones.rank(routes, now_ms, seed)
    }

    pub fn begin_request(&mut self) {
        self.in_flight = self.in_flight.saturating_add(1);
    }

    pub fn end_request(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    pub fn record_outcome(
        &mut self,
        route: &RouteKey,
        success: bool,
        latency_ms: f64,
        now_ms: u64,
    ) {
        self.pheromones
            .record_outcome(route, success, latency_ms, now_ms);
        if success {
            self.window.successes += 1;
            self.window.latency_sum_ms += latency_ms;
        } else {
            self.window.failures += 1;
        }
    }

    // ----- ledger -------------------------------------------------------

    fn sign_entry(&self, body: EntryBody, now_ms: u64) -> Result<SignedEntry> {
        SignedEntry::sign(&self.identity, self.ledger.chain_id(), body, now_ms)
    }

    /// Persist newly finalized blocks and consolidate their memories.
    fn sync_effects(&mut self) -> Result<()> {
        while self.persisted_height < self.ledger.height() {
            let height = self.persisted_height + 1;
            let block = self
                .ledger
                .block(height)
                .expect("height is within the chain")
                .clone();
            if let Some(log) = &self.block_log {
                log.append(&block)?;
            }
            for entry in &block.entries {
                if let EntryBody::MemoryCommit { memory, .. } = &entry.entry.body {
                    self.memory
                        .mark_finalized(memory, block.header.timestamp_ms)?;
                }
            }
            self.persisted_height = height;
            self.early_attestations.clear();
            self.round = 0;
            self.proposed_at = None;
            self.last_progress_ms = block.header.timestamp_ms;
        }
        self.refresh_pq();
        Ok(())
    }

    fn try_propose(&mut self, now_ms: u64) -> Result<Vec<Outbound>> {
        if self.locking() {
            return self.try_propose_round(now_ms);
        }
        self.try_propose_one_vote(now_ms)
    }

    fn ensure_registered(&mut self, now_ms: u64) -> Result<Vec<Outbound>> {
        if self.registration_submitted
            || self.ledger.state().registration(&self.node_id()).is_some()
        {
            return Ok(Vec::new());
        }
        self.registration_submitted = true;
        let entry = self.sign_entry(
            EntryBody::NodeRegistration {
                role: self.lifecycle.role.as_str().into(),
                genome: self.genome.commitment(),
                generation: 0,
                parent: None,
            },
            now_ms,
        )?;
        self.ledger.submit(entry.clone(), now_ms)?;
        Ok(if self.ledger_gossip() {
            vec![Outbound::broadcast(Wire::LedgerEntry { entry })]
        } else {
            Vec::new()
        })
    }

    fn consider_replication(&mut self, now_ms: u64) -> Result<Vec<Outbound>> {
        if !self.config.propose_replication
            || now_ms.saturating_sub(self.last_replication_ms) < REPLICATION_COOLDOWN_MS
        {
            return Ok(Vec::new());
        }
        let population = self.ledger.state().registrations().count();
        let Some(recommendation) = ReplicationPolicy::default().evaluate(
            &self.lifecycle,
            &self.genome,
            population,
            now_ms,
            now_ms,
        ) else {
            return Ok(Vec::new());
        };
        self.last_replication_ms = now_ms;
        let entry = self.sign_entry(
            EntryBody::Proposal {
                kind: "replicate".into(),
                payload: recommendation.payload_hash(),
                deadline_ms: now_ms + REPLICATION_VOTING_MS,
            },
            now_ms,
        )?;
        let id = entry.id();
        self.ledger.submit(entry.clone(), now_ms)?;
        self.replication.push((id, recommendation));
        if self.replication.len() > 32 {
            self.replication.remove(0);
        }
        Ok(if self.ledger_gossip() {
            vec![Outbound::broadcast(Wire::LedgerEntry { entry })]
        } else {
            Vec::new()
        })
    }

    /// Periodic work: lifecycle, registration, block production, round
    /// changes, anti-entropy and governed replication.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Outbound> {
        let window = std::mem::take(&mut self.window);
        let completed = window.successes;
        let signals = Signals {
            successes: window.successes,
            failures: window.failures,
            mean_latency_ms: (completed > 0).then(|| window.latency_sum_ms / f64::from(completed)),
            target_latency_ms: self.config.target_latency_ms,
            in_flight: self.in_flight,
            capacity: self.config.capacity,
            reputation_milli: Some(self.ledger.state().reputation(&self.node_id())),
        };
        self.lifecycle.tick(&signals, now_ms);

        let mut out = Vec::new();
        let steps: [TickStep; 4] = [
            Self::ensure_registered,
            Self::ensure_pq_bound,
            Self::try_propose,
            Self::consider_replication,
        ];
        for step in steps {
            match step(self, now_ms) {
                Ok(mut messages) => out.append(&mut messages),
                Err(error) => tracing::debug!(%error, "darm tick step failed"),
            }
        }
        out.append(&mut self.advance_round(now_ms));
        if !self.locking() {
            out.append(&mut self.vote_for_held_candidate());
        }
        out.append(&mut self.rebroadcast_stalled_entries(now_ms));
        out.append(&mut self.adaptive_tick(now_ms));
        out.extend(self.announce_memory(now_ms));
        self.finalize(out, now_ms)
    }

    /// Change rounds when the current one has had its time.
    fn advance_round(&mut self, now_ms: u64) -> Vec<Outbound> {
        if self.locking() {
            return self.tick_round_timer(now_ms).unwrap_or_else(|error| {
                tracing::debug!(%error, "darm round timer failed");
                Vec::new()
            });
        }
        if !self.quorum_reachable() {
            // Rounds only count time a quorum could have acted in.
            self.last_progress_ms = now_ms;
        } else if self.ledger.pending_len() > 0
            && now_ms.saturating_sub(self.last_progress_ms)
                > ROUND_TIMEOUT_MS.saturating_mul(u64::from(self.round) + 1)
        {
            self.round = self.round.saturating_add(1);
            self.last_progress_ms = now_ms;
        }
        Vec::new()
    }

    fn announce_memory(&mut self, now_ms: u64) -> Option<Outbound> {
        let tuning = self.sessions.local_tuning();
        let interval = ANNOUNCE_INTERVAL_MS.saturating_mul(tuning.interval_factor);
        if !self.memory_gossip()
            || !tuning.announce
            || now_ms.saturating_sub(self.last_announce_ms) < interval
        {
            return None;
        }
        self.last_announce_ms = now_ms;
        let ids = self.memory.inventory(crate::wire::MAX_IDS);
        (!ids.is_empty()).then(|| Outbound::broadcast(Wire::MemoryAnnounce { ids }))
    }

    /// Offer pending entries again while a height is stuck (both consensus
    /// modes), so a validator that missed them can include and validate them.
    fn rebroadcast_stalled_entries(&mut self, now_ms: u64) -> Vec<Outbound> {
        if !self.ledger_gossip()
            || self.ledger.pending_len() == 0
            || now_ms.saturating_sub(self.last_progress_ms) < REBROADCAST_MS
            || now_ms.saturating_sub(self.last_rebroadcast_ms) < REBROADCAST_MS
        {
            return Vec::new();
        }
        self.last_rebroadcast_ms = now_ms;
        self.ledger
            .pending_entries(MAX_REBROADCAST_ENTRIES)
            .into_iter()
            .map(|entry| Outbound::broadcast(Wire::LedgerEntry { entry }))
            .collect()
    }

    /// A candidate arrived while this node could not yet reach a quorum, so it
    /// was stored but not voted for. Vote for the lowest-round one as soon as
    /// a quorum is reachable. Does nothing once this node has voted.
    fn vote_for_held_candidate(&mut self) -> Vec<Outbound> {
        let next = self.ledger.height() + 1;
        if !self.ledger.is_validator(&self.node_id())
            || self.ledger.has_voted_at(next)
            || !self.quorum_reachable()
        {
            return Vec::new();
        }
        let Some(block) = self.ledger.candidates_for_next(1).into_iter().next() else {
            return Vec::new();
        };
        let hash = block.hash();
        match self.ledger.attest(&self.identity, &hash) {
            Ok((attestation, _)) => {
                let _ = self.sync_effects();
                if self.ledger_gossip() {
                    vec![Outbound::broadcast(Wire::Attestation {
                        block_hash: hash,
                        attestation,
                    })]
                } else {
                    Vec::new()
                }
            }
            Err(error) => {
                tracing::debug!(%error, "darm held candidate not voted for");
                Vec::new()
            }
        }
    }

    /// Compute adverts, pool expiry, session upkeep and request timeouts.
    fn adaptive_tick(&mut self, now_ms: u64) -> Vec<Outbound> {
        let mut out = Vec::new();
        self.sessions.hints = self.compute.hints();
        let network = self.network();
        let slowdown = self.sessions.hints.slowdown();
        match self
            .compute
            .advert_due(&self.identity, &self.config, network, slowdown, now_ms)
        {
            Ok(Some(advert)) if self.compute_gossip() => {
                out.push(Outbound::broadcast(Wire::ComputeAdvert { advert }));
            }
            Ok(_) => {}
            Err(error) => tracing::debug!(%error, "darm compute advert failed"),
        }
        self.compute.pool.expire(now_ms);
        out.append(&mut self.sessions.tick(&self.identity, network, now_ms));
        let timed_out: Vec<String> = self
            .outstanding
            .iter()
            .filter(|(peer, sent)| {
                now_ms.saturating_sub(**sent) > self.sessions.tuning(peer).request_timeout_ms
            })
            .map(|(peer, _)| peer.clone())
            .collect();
        for peer in timed_out {
            self.outstanding.remove(&peer);
            self.sessions.link(&peer).on_timeout();
        }
        out
    }

    /// Update live device conditions (battery, charging, network, heat,
    /// load). Re-advertises on the next tick and re-tunes the protocol.
    pub fn set_conditions(&mut self, conditions: darm_compute::Conditions) {
        self.compute.set_conditions(conditions);
        self.sessions.hints = self.compute.hints();
    }

    pub fn on_peer_up(&mut self, peer: &str, now_ms: u64) -> Vec<Outbound> {
        let mut out = Vec::new();
        self.sessions.note_peer(peer);
        let network = self.network();
        out.append(
            &mut self
                .sessions
                .initiate(peer, &self.identity, network, now_ms),
        );
        if self.compute_gossip()
            && let Some(advert) = self.compute.last_advert.clone()
        {
            out.push(Outbound::to(peer, Wire::ComputeAdvert { advert }));
        }
        if self.ledger_gossip() && !self.locking() {
            // A proposal made before this peer connected (e.g. on the first
            // tick, before any peer was up) already holds this node's one
            // vote for the height; re-offer it or the height can stall.
            for block in self.ledger.own_candidates(&self.node_id()) {
                out.push(Outbound::to(peer, Wire::BlockProposal { block }));
            }
        }
        if self.ledger_gossip() {
            out.push(Outbound::to(
                peer,
                Wire::SyncRequest {
                    chain: self.ledger.chain_id(),
                    from_height: self.ledger.height(),
                },
            ));
        }
        if self.memory_gossip() {
            let ids = self.memory.inventory(crate::wire::MAX_IDS);
            if !ids.is_empty() {
                out.push(Outbound::to(peer, Wire::MemoryAnnounce { ids }));
            }
        }
        self.finalize(out, now_ms)
    }

    fn admit(&mut self, source: &str, now_ms: u64) -> bool {
        let global = &mut self.global_bucket;
        let elapsed = now_ms.saturating_sub(global.updated_ms) as f64 / 1_000.0;
        global.tokens =
            (global.tokens + elapsed * GLOBAL_BUCKET_REFILL_PER_SEC).min(GLOBAL_BUCKET_CAPACITY);
        global.updated_ms = now_ms;
        if global.tokens < 1.0 {
            return false;
        }
        if !self.buckets.contains_key(source) && self.buckets.len() >= MAX_TRACKED_PEERS {
            self.buckets
                .retain(|_, b| now_ms.saturating_sub(b.updated_ms) < 60_000);
            if self.buckets.len() >= MAX_TRACKED_PEERS {
                return false;
            }
        }
        let bucket = self.buckets.entry(source.to_string()).or_insert(Bucket {
            tokens: BUCKET_CAPACITY,
            updated_ms: now_ms,
        });
        let elapsed = now_ms.saturating_sub(bucket.updated_ms) as f64 / 1_000.0;
        bucket.tokens = (bucket.tokens + elapsed * BUCKET_REFILL_PER_SEC).min(BUCKET_CAPACITY);
        bucket.updated_ms = now_ms;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        self.global_bucket.tokens -= 1.0;
        true
    }

    /// Handle one inbound gossip message from `source` (an unauthenticated
    /// peer id used only for replies and rate limiting).
    pub fn handle(&mut self, source: &str, message: Wire, now_ms: u64) -> Vec<Outbound> {
        if !self.admit(source, now_ms) {
            self.counters.gossip_rate_limited += 1;
            return Vec::new();
        }
        self.counters.gossip_received += 1;
        self.sessions.note_peer(source);
        let network = self.network();
        let result = match message {
            Wire::Handshake { handshake } => {
                self.sessions
                    .on_handshake(source, handshake, &self.identity, network, now_ms)
            }
            Wire::Sealed { frame } => match self.sessions.open(source, &frame, now_ms) {
                Ok(Some((inner, proven))) => {
                    self.counters.sealed_received += 1;
                    self.handle_inner(source, inner, Some(proven), now_ms)
                }
                Ok(None) => Ok(Vec::new()),
                Err(error) => Err(error),
            },
            _ if self.sessions.mode == SessionMode::Required => {
                self.counters.plaintext_refused += 1;
                Err(DarmError::Rejected(
                    "plaintext gossip refused; sessions required".into(),
                ))
            }
            other => self.handle_inner(source, other, None, now_ms),
        };
        match result {
            Ok(out) => self.finalize(out, now_ms),
            Err(error) => {
                self.counters.gossip_rejected += 1;
                tracing::debug!(%error, source, "darm gossip rejected");
                Vec::new()
            }
        }
    }

    /// A peer's compute advert. Its endpoint mapping counts as proven when it
    /// came through a session with the advertising node (or carries a valid
    /// mesh-host binding, which the pool checks itself).
    fn admit_advert(
        &mut self,
        source: &str,
        advert: darm_compute::SignedAdvert,
        proven: Option<NodeId>,
        now_ms: u64,
    ) -> Result<()> {
        if advert.advert.node == self.node_id() {
            return Err(DarmError::Rejected("our own advert echoed back".into()));
        }
        let verified = proven == Some(advert.advert.node);
        self.compute
            .pool
            .upsert(advert, Some(source), verified, now_ms)?;
        self.counters.adverts_received += 1;
        Ok(())
    }

    /// Push the requested shareable memories in batches sized for this link.
    fn answer_memory_request(&self, source: &str, ids: Vec<Hash32>) -> Vec<Outbound> {
        let wanted: Vec<Hash32> = ids.into_iter().take(MAX_REQUEST_IDS).collect();
        let batch = self
            .sessions
            .tuning(source)
            .batch_items
            .clamp(1, MAX_MEMORIES_PER_PUSH.min(MEMORIES_PER_PUSH * 2));
        self.memory
            .export_shareable(&wanted)
            .chunks(batch)
            .map(|chunk| {
                Outbound::to(
                    source,
                    Wire::MemoryPush {
                        memories: chunk.to_vec(),
                    },
                )
            })
            .collect()
    }

    /// An answer to an outstanding request arrived: feed the RTT sample.
    fn answered(&mut self, source: &str, now_ms: u64) {
        if let Some(sent) = self.outstanding.remove(source) {
            self.sessions
                .link(source)
                .on_delivery(now_ms.saturating_sub(sent) as f64);
        }
    }

    /// `proven` is the DARM node a sealed frame came from, if any.
    fn handle_inner(
        &mut self,
        source: &str,
        message: Wire,
        proven: Option<NodeId>,
        now_ms: u64,
    ) -> Result<Vec<Outbound>> {
        let memory_gossip = self.memory_gossip();
        let ledger_gossip = self.ledger_gossip();
        let mut out = Vec::new();
        match message {
            Wire::MemoryAnnounce { ids } if memory_gossip => {
                // The peer was away when these were forgotten.
                for tombstone in self.memory.forgotten(&ids, MAX_REQUEST_IDS) {
                    out.push(Outbound::to(source, Wire::Tombstone { tombstone }));
                }
                let mut missing = self.memory.missing(&ids);
                missing.truncate(MAX_REQUEST_IDS);
                if !missing.is_empty() {
                    out.push(Outbound::to(source, Wire::MemoryRequest { ids: missing }));
                }
            }
            Wire::MemoryRequest { ids } if memory_gossip => {
                out.append(&mut self.answer_memory_request(source, ids));
            }
            Wire::MemoryPush { memories } if memory_gossip => {
                self.answered(source, now_ms);
                for memory in memories {
                    if self.memory.insert(memory, Origin::Peer, now_ms).is_ok() {
                        self.counters.memories_from_peers += 1;
                    }
                }
            }
            Wire::Tombstone { tombstone } => {
                self.memory.apply_tombstone(tombstone)?;
            }
            Wire::LedgerEntry { entry } if ledger_gossip => {
                self.ledger.submit(entry, now_ms)?;
            }
            message @ (Wire::RoundProposal { .. }
            | Wire::RoundVote { .. }
            | Wire::BlockProposal { .. }
            | Wire::Attestation { .. }) => {
                out.append(&mut self.on_consensus_message(
                    source,
                    message,
                    ledger_gossip,
                    now_ms,
                )?);
            }
            Wire::SyncRequest { chain, from_height } if ledger_gossip => {
                if chain != self.ledger.chain_id() {
                    return Err(DarmError::Rejected("sync for another chain".into()));
                }
                let blocks: Vec<_> = self
                    .ledger
                    .blocks()
                    .iter()
                    .skip(usize::try_from(from_height).unwrap_or(usize::MAX))
                    .take(MAX_BLOCKS_PER_SYNC)
                    .cloned()
                    .collect();
                if !blocks.is_empty() {
                    out.push(Outbound::to(source, Wire::SyncBlocks { blocks }));
                }
            }
            Wire::SyncBlocks { blocks } if ledger_gossip => {
                self.answered(source, now_ms);
                let full = blocks.len() == MAX_BLOCKS_PER_SYNC;
                for block in blocks {
                    if block.header.height == self.ledger.height() + 1 {
                        self.ledger.commit_finalized(block, Some(now_ms))?;
                    }
                }
                self.sync_effects()?;
                if full {
                    out.push(Outbound::to(
                        source,
                        Wire::SyncRequest {
                            chain: self.ledger.chain_id(),
                            from_height: self.ledger.height(),
                        },
                    ));
                }
            }
            Wire::ComputeAdvert { advert } if self.compute_gossip() => {
                self.admit_advert(source, advert, proven, now_ms)?;
            }
            // Gossip of a kind this node has disabled, or session control
            // that `handle` already dealt with.
            _ => {}
        }
        Ok(out)
    }

    /// Finalized blocks above `height`, for mirroring to an archive.
    pub fn blocks_after(&self, height: u64, limit: usize) -> Vec<darm_core::ledger::Block> {
        self.ledger
            .blocks()
            .iter()
            .skip(usize::try_from(height).unwrap_or(usize::MAX))
            .take(limit)
            .cloned()
            .collect()
    }

    /// Mesh-scoped memories not yet accepted by the archive.
    pub fn unarchived_memories(&self, limit: usize) -> Vec<SignedMemory> {
        let ids: Vec<Hash32> = self
            .memory
            .inventory(usize::MAX)
            .into_iter()
            .filter(|id| !self.archived.contains(id))
            .take(limit)
            .collect();
        self.memory.export_shareable(&ids)
    }

    pub fn mark_archived(&mut self, ids: impl IntoIterator<Item = Hash32>) {
        self.archived.extend(ids);
    }

    pub fn status(&self, now_ms: u64) -> Value {
        let ledger = &self.ledger;
        let validators = ledger.validators().clone();
        let proposals: Vec<Value> = ledger
            .state()
            .proposals()
            .map(|(id, p)| {
                let outcome: ProposalOutcome = p.outcome(&validators, now_ms);
                json!({
                    "id": id,
                    "kind": p.kind,
                    "payload": p.payload,
                    "author": p.author,
                    "deadline_ms": p.deadline_ms,
                    "yes": p.yes.len(),
                    "no": p.no.len(),
                    "outcome": outcome,
                })
            })
            .collect();
        let routes: Vec<Value> = self
            .pheromones
            .snapshot(now_ms)
            .into_iter()
            .take(16)
            .map(|(route, kind, intensity)| {
                json!({"node": route.node, "model": route.model, "kind": kind, "intensity": intensity})
            })
            .collect();
        json!({
            "node_id": self.node_id(),
            "role": self.lifecycle.role,
            "state": self.lifecycle.state,
            "vitals": self.lifecycle.vitals,
            "genome": {"commitment": self.genome.commitment(), "generation": self.genome.generation, "specializations": self.genome.specializations},
            "public_mesh": self.public_mesh,
            "memory_gossip": self.memory_gossip(),
            "ledger_gossip": self.ledger_gossip(),
            "ledger": {
                "chain": ledger.config().name,
                "chain_id": ledger.chain_id(),
                "height": ledger.height(),
                "head": ledger.head_hash(),
                "pending": ledger.pending_len(),
                "round": self.round,
                "validators": validators.members().map(|(n, w)| json!({"node": n, "weight": w})).collect::<Vec<_>>(),
                "validator_changes": ledger.state().validator_changes()
                    .map(|(height, set)| json!({
                        "effective_height": height,
                        "members": set.members().map(|(n, w)| json!({"node": n, "weight": w})).collect::<Vec<_>>(),
                    }))
                    .collect::<Vec<_>>(),
                "is_validator": ledger.is_validator(&self.node_id()),
                "security_phase": validators.security_phase(),
                "max_faulty_validators": validators.max_faulty(),
                "committed_memories": ledger.state().committed_memories(),
                "registered_nodes": ledger.state().registrations().count(),
                "post_quantum_keys": {
                    "bound": ledger.state().pq_keys().len(),
                    "mine_bound": ledger.state().pq_key(&self.node_id()).is_some(),
                },
                "activations": ledger.config().activations.iter()
                    .map(|(f, h)| (f.name().to_string(), json!({"height": h, "active": ledger.config().active(*f, ledger.height() + 1)})))
                    .collect::<serde_json::Map<_, _>>(),
                "activations_commitment": ledger.config().activations_commitment(),
                "credits": {
                    "mine": ledger.state().credit_balance(&self.node_id()),
                    "issued": ledger.state().credits_issued(),
                    "transferable": false,
                },
                "proposals": proposals,
            },
            "memory": self.memory.stats(),
            "auto_outcome": {
                "enabled": self.auto_outcome_enabled(),
                "waiting_for_follow_up": self.auto.waiting(),
                "reported_helped": self.auto.reported_helped,
                "reported_hurt": self.auto.reported_hurt,
            },
            "pheromones": routes,
            "compute": self.compute.status(&self.config, now_ms),
            "sessions": self.sessions.status(),
            "replication_recommendations": self.replication.iter().map(|(id, r)| json!({"proposal": id, "recommendation": r})).collect::<Vec<_>>(),
            "counters": self.counters,
        })
    }
}

/// The network sessions and the compute pool are bound to: the chain when
/// the operator named one (so separate DARM deployments stay separate), else
/// one shared default network so unconfigured nodes on a mesh still pool
/// their CPUs and GPUs (each still keeps its own private ledger).
fn network_id(config: &DarmConfig, ledger: &Ledger) -> Hash32 {
    if config.chain_name.is_some() {
        ledger.chain_id()
    } else {
        Hash32::digest("network", b"default")
    }
}

fn chain_config(config: &DarmConfig, identity: &NodeIdentity) -> Result<ChainConfig> {
    let validators = if config.validators.is_empty() {
        ValidatorSet::equal([identity.node_id()])?
    } else {
        ValidatorSet::equal(config.validators.iter().copied())?
    };
    Ok(ChainConfig {
        name: config
            .chain_name
            .clone()
            .unwrap_or_else(|| format!("darm-local-{}", identity.node_id().short())),
        validators,
        activations: config.activations.clone(),
    })
}

pub fn namespace_tag(namespace: &str) -> String {
    let cleaned = sanitize_tag(namespace);
    format!(
        "ns:{}",
        if cleaned.is_empty() {
            "default"
        } else {
            &cleaned
        }
    )
}

/// Map arbitrary text onto the memory tag alphabet `[A-Za-z0-9_.:-]`.
fn sanitize_tag(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect()
}

fn truncate_chars(value: &str, max: usize) -> String {
    let mut out: String = value.chars().take(max).collect();
    if value.chars().count() > max {
        out.push('…');
    }
    out
}

#[cfg(unix)]
fn restrict_dir(dir: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &std::path::Path) -> Result<()> {
    Ok(())
}

mod learning;
mod one_vote;
mod pq;
mod rounds;

#[cfg(test)]
mod tests;
