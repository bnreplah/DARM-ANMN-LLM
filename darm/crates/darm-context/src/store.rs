//! The local store: blobs, catalog, vector collections. Never touches the network.

use crate::audit::{AuditEvent, AuditKind, AuditLog};
use crate::blob::{self, ChunkProof, MAX_CHUNKS};
use crate::catalog::{DocumentRow, SegmentId, SegmentRow, clean_text};
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::ns_state::{EntryRec, NsState};
use crate::policy::{ContextPolicy, Op, Principal};
use crate::reference::{ContextId, ContextRef, RefRange};
use crate::util;
use darm_core::canonical::Canonical;
use darm_core::{Hash32, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Largest frame of the catalog log (a document with a full outline fits).
const MAX_LOG_FRAME: usize = 512 * 1024;
const MAX_LOG_FRAMES: usize = 4_000_000;
/// Most namespaces one store tracks.
pub const MAX_NAMESPACES: usize = 1024;
/// Most partially received blobs held at once, and their total bytes.
pub const MAX_PARTIALS: usize = 64;
pub const MAX_PARTIAL_BYTES: u64 = 64 * 1024 * 1024;

/// Resource ceilings for one store. Every value is clamped to [`ContextLimits::HARD`] by `clamped` (called in `open`), so a config typo cannot lift a bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextLimits {
    pub max_blob_bytes: u64,
    pub max_total_bytes: u64,
    pub max_refs_per_turn: usize,
    pub max_range_bytes: usize,
    pub max_resolve_chars: usize,
    pub max_catalog_entries: usize,
}

impl Default for ContextLimits {
    fn default() -> Self {
        Self {
            max_blob_bytes: 4 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
            max_refs_per_turn: 16,
            max_range_bytes: 256 * 1024,
            max_resolve_chars: 24_000,
            max_catalog_entries: 100_000,
        }
    }
}

impl ContextLimits {
    pub const HARD: ContextLimits = ContextLimits {
        max_blob_bytes: 16 * 1024 * 1024,
        max_total_bytes: 64 * 1024 * 1024 * 1024,
        max_refs_per_turn: 64,
        max_range_bytes: 1024 * 1024,
        max_resolve_chars: 200_000,
        max_catalog_entries: 1_000_000,
    };

    #[must_use]
    pub fn clamped(self) -> Self {
        let h = Self::HARD;
        Self {
            max_blob_bytes: self.max_blob_bytes.clamp(1, h.max_blob_bytes),
            max_total_bytes: self.max_total_bytes.clamp(1, h.max_total_bytes),
            max_refs_per_turn: self.max_refs_per_turn.clamp(1, h.max_refs_per_turn),
            max_range_bytes: self.max_range_bytes.clamp(1, h.max_range_bytes),
            max_resolve_chars: self.max_resolve_chars.clamp(1, h.max_resolve_chars),
            max_catalog_entries: self.max_catalog_entries.clamp(1, h.max_catalog_entries),
        }
    }
}

/// Caller-supplied metadata for `put`. Untrusted: `media` and `name` are validated by `CatalogEntry::validate`, the TTL is clamped to the namespace policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    pub media: String,
    pub name: Option<String>,
    pub ttl_ms: Option<u64>,
}

/// Where a blob came from. `Peer(id)` is attribution, not proof: only `anchored == true` entries are covered by a verified head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Local,
    Peer(NodeId),
}

/// Catalog entry of one blob. Every field is hashed into `digest`, which is the leaf of the signed `blobs_root`. Peer-supplied entries are untrusted until `validate` and, for anchored namespaces, a blob proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub id: ContextId,
    pub len: u64,
    pub media: String,
    pub name: Option<String>,
    pub created_ms: u64,
    pub expires_ms: Option<u64>,
    pub author: NodeId,
}

impl CatalogEntry {
    /// Leaf of the namespace catalog tree, domain `ctx-entry`.
    pub fn digest(&self) -> Hash32 {
        let mut enc = Canonical::new("ctx-entry");
        enc.fixed32(self.id.0.as_bytes())
            .u64(self.len)
            .str(&self.media);
        match &self.name {
            None => enc.u8(0),
            Some(n) => enc.u8(1).str(n),
        };
        enc.u64(self.created_ms);
        match self.expires_ms {
            None => enc.u8(0),
            Some(e) => enc.u8(1).u64(e),
        };
        enc.fixed32(self.author.as_bytes());
        Hash32::digest("ctx-entry", &enc.finish())
    }

    /// Bounds on peer-supplied entries: media `[A-Za-z0-9/.+-]{1,64}`, name
    /// printable <= 96 bytes, non-empty length <= 16 MiB.
    pub fn validate(&self) -> Result<()> {
        let media_ok = !self.media.is_empty()
            && self.media.len() <= 64
            && self
                .media
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'+' | b'-'));
        let name_ok = self.name.as_ref().is_none_or(|n| clean_text(n, 96, false));
        if !media_ok || !name_ok {
            return Err(ContextError::Invalid("catalog entry"));
        }
        if self.len == 0 || self.len > ContextLimits::HARD.max_blob_bytes {
            return Err(ContextError::LimitExceeded("entry len"));
        }
        Ok(())
    }
}

/// Result of a local `resolve`: bytes already re-hashed against the blob id. `anchored` says whether a verified head covers the entry; `origin` is attribution only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub bytes: Vec<u8>,
    pub truncated: bool,
    pub origin: Origin,
    pub anchored: bool,
    pub media: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub expired: u64,
    pub evicted: u64,
    pub freed_bytes: u64,
}

/// Counters for monitoring. No secrets, no content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ContextStats {
    pub blobs: u64,
    pub bytes: u64,
    pub namespaces: usize,
    pub collections: usize,
    pub pending_fetch: usize,
}

/// One search hit; `passage` is plain text, at most 1 KiB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtxHit {
    pub reference: ContextRef,
    pub score_milli: i64,
    /// At most 1 KiB of plain text.
    pub passage: String,
}

/// One peer-supplied chunk to ingest (grouped to keep call sites readable).
#[derive(Debug, Clone)]
pub struct IngestChunk<'a> {
    pub entry: &'a CatalogEntry,
    pub index: u32,
    pub data: &'a [u8],
    pub proof: &'a ChunkProof,
    pub origin: Origin,
    /// Set by the caller only after `verify_head` + `verify_blob_proof` passed.
    pub anchored: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum LogRec {
    Entry {
        ns: NamespaceName,
        entry: CatalogEntry,
        origin: Origin,
        anchored: bool,
    },
    Forget {
        ns: NamespaceName,
        id: ContextId,
    },
    Segment {
        ns: NamespaceName,
        row: SegmentRow,
    },
    Doc {
        ns: NamespaceName,
        row: DocumentRow,
    },
}

#[derive(Debug)]
struct Partial {
    entry: CatalogEntry,
    chunks: BTreeMap<u32, Vec<u8>>,
    bytes: u64,
}

/// Optional text embedder used only by an explicit vector overlay.
#[derive(Default)]
pub(crate) struct EmbedderSlot(pub Option<Arc<dyn darm_vector::TextEmbedder>>);

impl std::fmt::Debug for EmbedderSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Embedder(set)"
        } else {
            "Embedder(none)"
        })
    }
}

#[derive(Debug)]
pub struct ContextStore {
    node: NodeId,
    limits: ContextLimits,
    policy: ContextPolicy,
    dir: Option<PathBuf>,
    vectors: darm_vector::VectorDb,
    pub(crate) nss: BTreeMap<NamespaceName, NsState>,
    blobs: crate::blobstore::BlobBackend,
    refs: BTreeMap<ContextId, (u64, u32)>,
    total_bytes: u64,
    pub(crate) audit: AuditLog,
    catalog_file: Option<File>,
    audit_file: Option<File>,
    partials: BTreeMap<(NamespaceName, ContextId), Partial>,
    pub(crate) embedder: EmbedderSlot,
    /// Denials that were NOT written to the audit log (log near its cap).
    dropped_denials: u64,
}

fn expired(entry: &CatalogEntry, now_ms: u64) -> bool {
    entry.expires_ms.is_some_and(|e| now_ms >= e)
}

impl ContextStore {
    /// Open (and replay) a store. `dir = None` is a purely in-memory store.
    /// Threat model: the directory is trusted local storage but its content may
    /// be damaged: logs are checksummed, replay validates every row, the audit
    /// chain is re-verified, and any mismatch is `Corrupt` (fail closed).
    pub fn open(
        dir: Option<PathBuf>,
        node: NodeId,
        limits: ContextLimits,
        policy: ContextPolicy,
        vectors: darm_vector::VectorDb,
    ) -> Result<Self> {
        let blobs = match &dir {
            Some(d) => {
                crate::blobstore::make_dir(&d.join("blobs"))?;
                crate::blobstore::BlobBackend::Disk(d.clone())
            }
            None => crate::blobstore::BlobBackend::Mem(BTreeMap::new()),
        };
        let mut store = Self {
            node,
            limits: limits.clamped(),
            policy,
            dir: dir.clone(),
            vectors,
            nss: BTreeMap::new(),
            blobs,
            refs: BTreeMap::new(),
            total_bytes: 0,
            audit: AuditLog::default(),
            catalog_file: None,
            audit_file: None,
            partials: BTreeMap::new(),
            embedder: EmbedderSlot::default(),
            dropped_denials: 0,
        };
        if let Some(d) = dir {
            store.replay(&d)?;
        }
        Ok(store)
    }

    fn replay(&mut self, dir: &Path) -> Result<()> {
        let cat = dir.join("catalog.log");
        let aud = dir.join("audit.log");
        // SECURITY: take the exclusive advisory lock BEFORE reading (reading
        // may truncate a torn tail) and keep it for the life of the store. Two
        // writers on one directory would fork the audit chain and corrupt the
        // catalog log.
        let catalog_file = util::open_log_append(&cat)?;
        catalog_file
            .try_lock()
            .map_err(|_| ContextError::Io("store directory is open elsewhere".into()))?;
        let audit_file = util::open_log_append(&aud)?;
        for frame in util::read_frames(&cat, MAX_LOG_FRAME, MAX_LOG_FRAMES)? {
            let rec: LogRec = util::parse_json(&frame, MAX_LOG_FRAME)
                .map_err(|_| ContextError::Corrupt("catalog record".into()))?;
            self.apply(rec)
                .map_err(|_| ContextError::Corrupt("catalog replay".into()))?;
        }
        let mut events = Vec::new();
        for frame in util::read_frames(&aud, MAX_LOG_FRAME, crate::audit::MAX_AUDIT_EVENTS)? {
            let ev: AuditEvent = util::parse_json(&frame, MAX_LOG_FRAME)
                .map_err(|_| ContextError::Corrupt("audit record".into()))?;
            events.push(ev);
        }
        self.audit = AuditLog::from_events(events)?;
        self.catalog_file = Some(catalog_file);
        self.audit_file = Some(audit_file);
        Ok(())
    }

    fn apply(&mut self, rec: LogRec) -> Result<()> {
        match rec {
            LogRec::Entry {
                ns,
                entry,
                origin,
                anchored,
            } => {
                entry.validate()?;
                self.insert_entry(&ns, EntryRec::new(entry, origin, anchored))
            }
            LogRec::Forget { ns, id } => {
                self.drop_entry(&ns, &id);
                Ok(())
            }
            LogRec::Segment { ns, row } => {
                row.validate()?;
                let id = row.id();
                self.ns_mut(&ns)?.insert_segment(id, row);
                Ok(())
            }
            LogRec::Doc { ns, row } => {
                row.validate()?;
                self.ns_mut(&ns)?.insert_document(row);
                Ok(())
            }
        }
    }

    pub(crate) fn ns_mut(&mut self, ns: &NamespaceName) -> Result<&mut NsState> {
        if !self.nss.contains_key(ns) && self.nss.len() >= MAX_NAMESPACES {
            return Err(ContextError::LimitExceeded("namespaces"));
        }
        Ok(self.nss.entry(ns.clone()).or_default())
    }

    fn insert_entry(&mut self, ns: &NamespaceName, rec: EntryRec) -> Result<()> {
        let max = self.limits.max_catalog_entries;
        let (id, len) = (rec.entry.id, rec.entry.len);
        let state = self.ns_mut(ns)?;
        if state.entries.len() >= max && !state.entries.contains_key(&id) {
            return Err(ContextError::LimitExceeded("catalog entries"));
        }
        if state.entries.insert(id, rec).is_none() {
            let slot = self.refs.entry(id).or_insert((len, 0));
            if slot.1 == 0 {
                self.total_bytes = self.total_bytes.saturating_add(len);
            }
            slot.1 = slot.1.saturating_add(1);
        }
        Ok(())
    }

    /// Remove an entry (and rows derived from it); delete the blob when no
    /// namespace references it any more.
    fn drop_entry(&mut self, ns: &NamespaceName, id: &ContextId) -> Option<EntryRec> {
        let rec = self.nss.get_mut(ns)?.remove_entry(id)?;
        let gone = match self.refs.get_mut(id) {
            Some(slot) => {
                slot.1 = slot.1.saturating_sub(1);
                slot.1 == 0
            }
            None => false,
        };
        if gone {
            self.refs.remove(id);
            self.total_bytes = self.total_bytes.saturating_sub(rec.entry.len);
            self.blobs.delete(id);
        }
        Some(rec)
    }

    pub(crate) fn log_rec(&mut self, rec: &LogRec) -> Result<()> {
        let Some(file) = self.catalog_file.as_mut() else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(rec).map_err(|_| ContextError::Invalid("log record"))?;
        util::append_frame(file, &bytes)
    }

    pub(crate) fn log_segment(&mut self, ns: &NamespaceName, row: &SegmentRow) -> Result<()> {
        self.log_rec(&LogRec::Segment {
            ns: ns.clone(),
            row: row.clone(),
        })
    }

    pub(crate) fn log_document(&mut self, ns: &NamespaceName, row: &DocumentRow) -> Result<()> {
        self.log_rec(&LogRec::Doc {
            ns: ns.clone(),
            row: row.clone(),
        })
    }

    /// Append one audit event (persisted before it joins the chain).
    pub(crate) fn audit_event(
        &mut self,
        who: &Principal,
        now_ms: u64,
        kind: AuditKind,
    ) -> Result<()> {
        let ev = self.audit.next_event(now_ms, who.label(), kind)?;
        if let Some(file) = self.audit_file.as_mut() {
            let bytes = serde_json::to_vec(&ev).map_err(|_| ContextError::Invalid("audit"))?;
            util::append_frame(file, &bytes)?;
        }
        self.audit.commit(ev);
        Ok(())
    }

    /// Policy check that logs a denial (best effort) before returning it.
    ///
    /// SECURITY: on success the audit log is guaranteed to have room for the
    /// event the caller is about to append, so an operation never changes
    /// state and then fails to record it (fail closed BEFORE side effects).
    /// A denial is recorded unless the log is within its deny reserve; the
    /// request is refused either way and the drop is counted.
    pub(crate) fn authorize(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        op: Op,
        bytes: u64,
        now_ms: u64,
    ) -> Result<()> {
        if let Err(e) = self.policy.check(who, ns, op, bytes) {
            let label = format!("{}:{}", op.name(), ns.as_str());
            if self
                .audit_event(who, now_ms, AuditKind::Deny { op: label })
                .is_err()
            {
                self.dropped_denials = self.dropped_denials.saturating_add(1);
            }
            return Err(e);
        }
        if self.audit.is_full() {
            return Err(ContextError::LimitExceeded("audit log full"));
        }
        Ok(())
    }

    /// Denials refused and not logged because the audit log was near its cap.
    pub fn dropped_denials(&self) -> u64 {
        self.dropped_denials
    }

    /// Compare the audit log held by this store with the `audit_head` /
    /// `audit_len` of a head the caller has ALREADY verified and anchored
    /// (`verify_head`). Catches an edit of the last audit event and tail
    /// truncation, which the chain alone cannot (see `audit` module docs).
    /// Threat model: the on-disk log may have been modified while the node
    /// was down; the head is trusted only because the caller verified it.
    pub fn verify_audit_against_head(&self, head: &crate::head::NamespaceHead) -> Result<()> {
        crate::audit::verify_log_against_anchor(
            self.audit.events(),
            &head.audit_head,
            head.audit_len,
        )
    }

    /// Active (clamped) limits.
    pub fn limits(&self) -> &ContextLimits {
        &self.limits
    }

    /// This node's id (public).
    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// Store directory, `None` for an in-memory store.
    pub fn dir(&self) -> Option<&PathBuf> {
        self.dir.as_ref()
    }

    /// The namespace policy this store enforces. Read-only.
    pub fn policy(&self) -> &ContextPolicy {
        &self.policy
    }

    /// Install the embedder used by an explicit vector overlay (additive API).
    pub fn set_embedder(&mut self, embedder: Arc<dyn darm_vector::TextEmbedder>) {
        self.embedder = EmbedderSlot(Some(embedder));
    }

    /// Names of namespaces holding any entry or row.
    pub fn namespaces(&self) -> Vec<NamespaceName> {
        self.nss.keys().cloned().collect()
    }

    /// Merkle root of the catalog (rows and documents) of one namespace.
    pub fn catalog_root(&self, ns: &NamespaceName) -> Hash32 {
        self.nss
            .get(ns)
            .map_or_else(|| NsState::default().catalog_root(), NsState::catalog_root)
    }

    /// Catalog row by id. NO policy check: the caller must have authorized `Read` on `ns` (the query path does).
    pub fn segment(&self, ns: &NamespaceName, id: &SegmentId) -> Option<&SegmentRow> {
        self.nss.get(ns)?.segments.get(id)
    }

    /// Number of catalog rows in `ns` (no policy check; a count only).
    pub fn segment_count(&self, ns: &NamespaceName) -> usize {
        self.nss.get(ns).map_or(0, |s| s.segments.len())
    }

    /// Typed neighbours of a segment, woven deterministically from the rows.
    pub fn relations(
        &self,
        ns: &NamespaceName,
        seg: &SegmentId,
        kind: crate::catalog::RelationKind,
        limit: usize,
    ) -> Vec<crate::catalog::Relation> {
        self.nss
            .get(ns)
            .map(|s| s.relations_of(seg, kind, limit.min(64)))
            .unwrap_or_default()
    }

    /// Bounded tail of the audit log (operator view; <= 1000 events).
    pub fn audit_tail(&self, n: usize) -> Vec<AuditEvent> {
        self.audit.tail(n).to_vec()
    }

    /// Current audit chain head (a public hash).
    pub fn audit_head(&self) -> Hash32 {
        self.audit.head()
    }

    /// Number of audit events.
    pub fn audit_len(&self) -> u64 {
        self.audit.len()
    }

    /// Mark an entry as covered by a verified finalized head (sync only).
    pub fn set_anchored(&mut self, ns: &NamespaceName, id: &ContextId, anchored: bool) {
        if let Some(rec) = self.nss.get_mut(ns).and_then(|s| s.entries.get_mut(id)) {
            rec.anchored = anchored;
        }
    }

    /// Add a document row for a blob already in the namespace. Requires Write.
    /// Threat model: row content is agent-supplied and validated.
    pub fn add_document(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        row: DocumentRow,
        now_ms: u64,
    ) -> Result<()> {
        self.authorize(who, ns, Op::Write, 0, now_ms)?;
        row.validate()?;
        let known = self
            .nss
            .get(ns)
            .is_some_and(|s| s.entries.contains_key(&row.id));
        if !known {
            return Err(ContextError::NotFound);
        }
        self.log_document(ns, &row)?;
        self.ns_mut(ns)?.insert_document(row);
        Ok(())
    }

    /// Store `bytes` in `ns`. Threat model: `bytes` and `meta` are caller
    /// supplied; size, count, TTL and quota limits are enforced before any
    /// write; denial is audited.
    pub fn put(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        bytes: &[u8],
        meta: BlobMeta,
        author: NodeId,
        now_ms: u64,
    ) -> Result<(ContextRef, CatalogEntry)> {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.authorize(who, ns, Op::Write, len, now_ms)?;
        let p = self.policy.policy(ns);
        if len > self.limits.max_blob_bytes {
            return Err(ContextError::LimitExceeded("blob bytes"));
        }
        let blob = blob::chunk(bytes, MAX_CHUNKS)?;
        let ttl = meta.ttl_ms.unwrap_or(p.default_ttl_ms).min(p.max_ttl_ms);
        if ttl == 0 {
            return Err(ContextError::Invalid("ttl"));
        }
        let entry = CatalogEntry {
            id: blob.id,
            len: blob.len,
            media: meta.media,
            name: meta.name,
            created_ms: now_ms,
            expires_ms: Some(now_ms.saturating_add(ttl)),
            author,
        };
        entry.validate()?;
        let existing = self
            .nss
            .get(ns)
            .and_then(|s| s.entries.get(&entry.id))
            .map(|r| r.entry.clone());
        let entry = match existing {
            Some(e) if self.blobs.has(&e.id) => e,
            Some(e) => {
                self.blobs.write(&e.id, bytes)?;
                e
            }
            None => {
                self.commit_entry(ns, entry.clone(), bytes, Origin::Local, true, now_ms)?;
                entry
            }
        };
        self.audit_event(
            who,
            now_ms,
            AuditKind::Put {
                id: entry.id.0,
                bytes: len,
            },
        )?;
        Ok((
            ContextRef {
                id: entry.id,
                range: None,
            },
            entry,
        ))
    }

    /// Quota-checked insertion of a verified blob (local put or completed peer fetch).
    fn commit_entry(
        &mut self,
        ns: &NamespaceName,
        entry: CatalogEntry,
        bytes: &[u8],
        origin: Origin,
        anchored: bool,
        now_ms: u64,
    ) -> Result<()> {
        let p = self.policy.policy(ns);
        if entry.len > p.max_blob_bytes || entry.len > self.limits.max_blob_bytes {
            return Err(ContextError::LimitExceeded("blob bytes"));
        }
        let Some(exp) = entry.expires_ms else {
            return Err(ContextError::Invalid("entry needs a ttl"));
        };
        if exp <= now_ms {
            return Err(ContextError::Expired);
        }
        if exp > entry.created_ms.saturating_add(p.max_ttl_ms) {
            return Err(ContextError::LimitExceeded("ttl"));
        }
        let ns_total = self.nss.get(ns).map_or(0, NsState::total_bytes);
        if ns_total.saturating_add(entry.len) > p.max_total_bytes {
            return Err(ContextError::Denied(crate::error::DenyCode::Quota));
        }
        let new_blob = !self.refs.contains_key(&entry.id);
        if new_blob && self.total_bytes.saturating_add(entry.len) > self.limits.max_total_bytes {
            return Err(ContextError::Denied(crate::error::DenyCode::Quota));
        }
        if !self.blobs.has(&entry.id) {
            self.blobs.write(&entry.id, bytes)?;
        }
        self.log_rec(&LogRec::Entry {
            ns: ns.clone(),
            entry: entry.clone(),
            origin,
            anchored,
        })?;
        self.insert_entry(ns, EntryRec::new(entry, origin, anchored))
    }

    /// Local only. Returns `Missing` instead of blocking. Every call verifies
    /// the chunk hashes of the whole blob against its id before any byte is
    /// returned. Threat model: caller principal and reference are hostile;
    /// knowing a hash is not a capability (the namespace catalog must list it).
    pub fn resolve(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        r: &ContextRef,
        now_ms: u64,
    ) -> Result<Resolved> {
        self.authorize(who, ns, Op::Read, 0, now_ms)?;
        let rec = self
            .nss
            .get(ns)
            .and_then(|s| s.entries.get(&r.id))
            .cloned()
            .ok_or(ContextError::NotFound)?;
        if expired(&rec.entry, now_ms) {
            return Err(ContextError::Expired);
        }
        let Some(bytes) = self.blobs.read(&r.id, rec.entry.len)? else {
            return Err(ContextError::Missing(r.id));
        };
        // SECURITY: the whole blob is re-hashed on EVERY resolve (disk is not
        // trusted, and a range read must not skip verification). Cost is
        // bounded by `max_blob_bytes`; callers that expose resolve to many
        // principals should rate-limit it.
        let check = blob::chunk(&bytes, MAX_CHUNKS)
            .map_err(|_| ContextError::Verification("blob chunks"))?;
        if check.id != r.id || check.len != rec.entry.len {
            return Err(ContextError::Verification("blob hash mismatch"));
        }
        let (out, truncated) = slice_range(&bytes, r.range, self.limits.max_range_bytes)?;
        self.audit_event(who, now_ms, AuditKind::Resolve { id: r.id.0 })?;
        Ok(Resolved {
            bytes: out,
            truncated,
            origin: rec.origin,
            anchored: rec.anchored,
            media: rec.entry.media,
        })
    }

    /// True when `ns` lists `id`. NO policy check: do not expose this to a principal that cannot read `ns` (existence oracle).
    pub fn contains(&self, ns: &NamespaceName, id: &ContextId) -> bool {
        self.nss.get(ns).is_some_and(|s| s.entries.contains_key(id))
    }

    /// Catalog entry of `id` in `ns`. NO policy check (see `contains`).
    pub fn entry(&self, ns: &NamespaceName, id: &ContextId) -> Option<&CatalogEntry> {
        self.nss.get(ns)?.entries.get(id).map(|r| &r.entry)
    }

    /// True when the blob bytes are present locally.
    pub fn has_blob(&self, id: &ContextId) -> bool {
        self.blobs.has(id)
    }

    /// Raw verified chunk for serving a peer. Policy is the caller's job
    /// (`CtxSync` checks `Op::Serve`); the chunk is re-hashed before it leaves.
    pub fn read_chunk(
        &self,
        ns: &NamespaceName,
        id: &ContextId,
        index: u32,
    ) -> Result<(CatalogEntry, Vec<u8>, ChunkProof)> {
        let mut v = self.read_chunks(ns, id, &[index])?;
        v.pop().ok_or(ContextError::NotFound)
    }

    /// Several chunks of one blob with ONE read and ONE whole-blob re-hash.
    /// `indexes` is de-duplicated (first occurrence wins) and capped at
    /// [`MAX_CHUNKS`], so a peer cannot multiply disk and CPU work by
    /// repeating or over-requesting indexes. Fails with `NotFound` if any
    /// index is out of range. Policy is the caller's job.
    pub fn read_chunks(
        &self,
        ns: &NamespaceName,
        id: &ContextId,
        indexes: &[u32],
    ) -> Result<Vec<(CatalogEntry, Vec<u8>, ChunkProof)>> {
        let rec = self
            .nss
            .get(ns)
            .and_then(|s| s.entries.get(id))
            .ok_or(ContextError::NotFound)?;
        let mut wanted: Vec<u32> = Vec::new();
        for i in indexes.iter().take(MAX_CHUNKS) {
            if !wanted.contains(i) {
                wanted.push(*i);
            }
        }
        let bytes = self
            .blobs
            .read(id, rec.entry.len)?
            .ok_or(ContextError::Missing(*id))?;
        let b = blob::chunk(&bytes, MAX_CHUNKS)?;
        if b.id != *id {
            return Err(ContextError::Verification("blob hash mismatch"));
        }
        let mut out = Vec::with_capacity(wanted.len());
        for index in wanted {
            let (s, e) = blob::chunk_span(b.len, index).ok_or(ContextError::NotFound)?;
            let part = bytes
                .get(usize::try_from(s).unwrap_or(usize::MAX)..usize::try_from(e).unwrap_or(0))
                .ok_or(ContextError::NotFound)?;
            out.push((
                rec.entry.clone(),
                part.to_vec(),
                blob::prove_chunk(&b, index)?,
            ));
        }
        Ok(out)
    }

    /// `limit <= 200`. Policy-checked; cannot append to the audit log (`&self`).
    pub fn list(
        &self,
        who: &Principal,
        ns: &NamespaceName,
        after: Option<ContextId>,
        limit: usize,
    ) -> Result<Vec<CatalogEntry>> {
        if limit > 200 {
            return Err(ContextError::LimitExceeded("list limit"));
        }
        self.policy.check(who, ns, Op::List, 0)?;
        let Some(state) = self.nss.get(ns) else {
            return Ok(Vec::new());
        };
        let lo = after.map_or(Bound::Unbounded, Bound::Excluded);
        Ok(state
            .entries
            .range((lo, Bound::Unbounded))
            .take(limit)
            .map(|(_, r)| r.entry.clone())
            .collect())
    }

    /// Remove an entry and the rows derived from it; delete the blob when no namespace references it. Needs `Delete`; the denial or success is audited. Fails closed before any change when the audit log is full.
    pub fn forget(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
        id: &ContextId,
        now_ms: u64,
    ) -> Result<bool> {
        self.authorize(who, ns, Op::Delete, 0, now_ms)?;
        if !self.contains(ns, id) {
            return Ok(false);
        }
        self.log_rec(&LogRec::Forget {
            ns: ns.clone(),
            id: *id,
        })?;
        self.drop_entry(ns, id);
        self.audit_event(who, now_ms, AuditKind::Forget { id: id.0 })?;
        Ok(true)
    }

    /// Drop expired entries, then evict oldest entries while over the global quota.
    pub fn sweep(&mut self, now_ms: u64) -> SweepReport {
        let mut report = SweepReport::default();
        let mut doomed: Vec<(NamespaceName, ContextId)> = Vec::new();
        for (ns, state) in &self.nss {
            for (id, rec) in &state.entries {
                if expired(&rec.entry, now_ms) {
                    doomed.push((ns.clone(), *id));
                }
            }
        }
        for (ns, id) in doomed {
            if self.sweep_one(&ns, &id, &mut report) {
                report.expired = report.expired.saturating_add(1);
            }
        }
        while self.total_bytes > self.limits.max_total_bytes {
            let oldest = self
                .nss
                .iter()
                .flat_map(|(ns, s)| {
                    s.entries
                        .iter()
                        .map(move |(id, r)| (r.entry.created_ms, *id, ns.clone()))
                })
                .min();
            let Some((_, id, ns)) = oldest else { break };
            if self.sweep_one(&ns, &id, &mut report) {
                report.evicted = report.evicted.saturating_add(1);
            } else {
                break;
            }
        }
        report
    }

    fn sweep_one(&mut self, ns: &NamespaceName, id: &ContextId, report: &mut SweepReport) -> bool {
        let _ = self.log_rec(&LogRec::Forget {
            ns: ns.clone(),
            id: *id,
        });
        match self.drop_entry(ns, id) {
            Some(rec) => {
                report.freed_bytes = report.freed_bytes.saturating_add(rec.entry.len);
                true
            }
            None => false,
        }
    }

    /// Not part of v1 (vector search is an explicit overlay in `execute`).
    pub fn index_text(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _id: &ContextId,
        _embedder: &dyn darm_vector::TextEmbedder,
        _now_ms: u64,
    ) -> Result<u32> {
        Err(ContextError::Unsupported(
            "index_text is deferred; use the vector overlay",
        ))
    }

    /// Not part of v1 (vector search is an explicit overlay in `execute`).
    pub fn search(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _query: &str,
        _embedder: &dyn darm_vector::TextEmbedder,
        _k: usize,
        _now_ms: u64,
    ) -> Result<Vec<CtxHit>> {
        Err(ContextError::Unsupported(
            "search is deferred; use the vector overlay",
        ))
    }

    /// Read access to the vector database. NO policy check: a holder can read every namespace's collections; callers must scope to the principal's namespaces.
    pub fn vectors(&self) -> &darm_vector::VectorDb {
        &self.vectors
    }

    /// Policy-checked write access to the vector database (needs `Write` on `ns`).
    pub fn vectors_mut(
        &mut self,
        who: &Principal,
        ns: &NamespaceName,
    ) -> Result<&mut darm_vector::VectorDb> {
        self.authorize(who, ns, Op::Write, 0, 0)?;
        Ok(&mut self.vectors)
    }

    /// Aggregate counters only (no ids, no content).
    pub fn stats(&self) -> ContextStats {
        ContextStats {
            blobs: self.refs.len() as u64,
            bytes: self.total_bytes,
            namespaces: self.nss.len(),
            collections: self.vectors.collections().len(),
            pending_fetch: self.partials.len(),
        }
    }

    /// Chunk indexes still needed for a partially received blob (<= `MAX_CHUNKS`), or `[0]` when nothing was received yet. Empty when the blob is complete.
    pub fn missing_chunks(&self, ns: &NamespaceName, id: &ContextId) -> Vec<u32> {
        if self.contains(ns, id) {
            return Vec::new();
        }
        match self.partials.get(&(ns.clone(), *id)) {
            None => vec![0],
            Some(p) => {
                let n = u32::try_from(blob::chunk_count_for(p.entry.len)).unwrap_or(0);
                (0..n)
                    .filter(|i| !p.chunks.contains_key(i))
                    .take(MAX_CHUNKS)
                    .collect()
            }
        }
    }

    /// Accept one peer chunk. It is verified (`verify_chunk`) before it is
    /// stored; partial state is bounded (64 blobs, 64 MiB). Returns whether the
    /// blob is now complete and committed. Threat model: everything in `chunk`
    /// is hostile; the caller has already checked policy and anchoring.
    pub fn ingest_chunk(
        &mut self,
        ns: &NamespaceName,
        chunk: &IngestChunk<'_>,
        now_ms: u64,
    ) -> Result<bool> {
        chunk.entry.validate()?;
        let id = chunk.entry.id;
        if self.contains(ns, &id) {
            return Ok(true);
        }
        // SECURITY: refuse oversize blobs on the FIRST chunk, before any
        // memory is reserved. `commit_entry` repeats these checks at the end,
        // but by then a peer could already have made us buffer the blob.
        let p = self.policy.policy(ns);
        if chunk.entry.len > p.max_blob_bytes || chunk.entry.len > self.limits.max_blob_bytes {
            return Err(ContextError::LimitExceeded("blob bytes"));
        }
        blob::verify_chunk(&id, chunk.entry.len, chunk.index, chunk.data, chunk.proof)?;
        let key = (ns.clone(), id);
        if !self.partials.contains_key(&key) {
            self.admit_partial(&key, chunk.entry)?;
        }
        let complete = self.add_to_partial(&key, chunk)?;
        if !complete {
            return Ok(false);
        }
        let Some(p) = self.partials.remove(&key) else {
            return Ok(false);
        };
        let mut bytes = Vec::with_capacity(usize::try_from(p.entry.len).unwrap_or(0));
        for part in p.chunks.values() {
            bytes.extend_from_slice(part);
        }
        let check = blob::chunk(&bytes, MAX_CHUNKS)?;
        if check.id != id {
            return Err(ContextError::Verification("assembled blob id"));
        }
        self.commit_entry(ns, p.entry, &bytes, chunk.origin, chunk.anchored, now_ms)?;
        Ok(true)
    }

    fn admit_partial(
        &mut self,
        key: &(NamespaceName, ContextId),
        entry: &CatalogEntry,
    ) -> Result<()> {
        // SECURITY: reserve the DECLARED length of every partial, not the
        // bytes received so far; otherwise 64 partials could each grow to
        // their full declared size and exceed MAX_PARTIAL_BYTES many times over.
        let held: u64 = self
            .partials
            .values()
            .fold(0u64, |acc, p| acc.saturating_add(p.entry.len));
        if self.partials.len() >= MAX_PARTIALS || held.saturating_add(entry.len) > MAX_PARTIAL_BYTES
        {
            return Err(ContextError::LimitExceeded("partial blobs"));
        }
        self.partials.insert(
            key.clone(),
            Partial {
                entry: entry.clone(),
                chunks: BTreeMap::new(),
                bytes: 0,
            },
        );
        Ok(())
    }

    fn add_to_partial(
        &mut self,
        key: &(NamespaceName, ContextId),
        chunk: &IngestChunk<'_>,
    ) -> Result<bool> {
        let p = self.partials.get_mut(key).ok_or(ContextError::NotFound)?;
        if p.entry != *chunk.entry {
            return Err(ContextError::Verification("entry mismatch"));
        }
        if !p.chunks.contains_key(&chunk.index) {
            p.bytes = p
                .bytes
                .saturating_add(u64::try_from(chunk.data.len()).unwrap_or(u64::MAX));
            p.chunks.insert(chunk.index, chunk.data.to_vec());
        }
        Ok(u64::try_from(p.chunks.len()).unwrap_or(0) == blob::chunk_count_for(p.entry.len))
    }

    /// Drop a partial fetch (called by sync on timeout).
    pub fn abort_partial(&mut self, ns: &NamespaceName, id: &ContextId) {
        self.partials.remove(&(ns.clone(), *id));
    }

    /// Number of blob entries in one namespace.
    pub fn entry_count(&self, ns: &NamespaceName) -> usize {
        self.nss.get(ns).map_or(0, |s| s.entries.len())
    }

    /// 256 buckets by first byte of id; empty buckets omitted.
    pub fn bucket_digests(&self, ns: &NamespaceName) -> Vec<(u8, Hash32)> {
        let Some(state) = self.nss.get(ns) else {
            return Vec::new();
        };
        let mut buckets: BTreeMap<u8, Vec<u8>> = BTreeMap::new();
        for rec in state.entries.values() {
            let b = rec.entry.id.0.as_bytes().first().copied().unwrap_or(0);
            buckets
                .entry(b)
                .or_default()
                .extend_from_slice(rec.digest.as_bytes());
        }
        buckets
            .into_iter()
            .map(|(b, data)| (b, Hash32::digest("ctx-bucket", &data)))
            .collect()
    }

    /// Up to `limit` ids whose first byte is `bucket`. No policy check; `CtxSync` checks `Op::Serve` first.
    pub fn ids_in_bucket(&self, ns: &NamespaceName, bucket: u8, limit: usize) -> Vec<ContextId> {
        let Some(state) = self.nss.get(ns) else {
            return Vec::new();
        };
        state
            .entries
            .keys()
            .filter(|id| id.0.as_bytes().first() == Some(&bucket))
            .take(limit)
            .copied()
            .collect()
    }
}

fn line_span(bytes: &[u8], start: u32, end: u32) -> Option<(usize, usize)> {
    let mut offset = 0usize;
    let mut s = None;
    let mut e = bytes.len();
    for (i, line) in bytes.split_inclusive(|&b| b == b'\n').enumerate() {
        let n = u32::try_from(i.saturating_add(1)).ok()?;
        if n == start {
            s = Some(offset);
        }
        offset = offset.checked_add(line.len())?;
        if n == end {
            e = offset;
            break;
        }
    }
    s.map(|s| (s, e))
}

fn slice_range(bytes: &[u8], range: Option<RefRange>, cap: usize) -> Result<(Vec<u8>, bool)> {
    let len = bytes.len();
    let oob = || ContextError::BadRef("range out of bounds".into());
    let (s, e) = match range {
        None => (0, len),
        Some(RefRange::Bytes { start, end }) => {
            let s = usize::try_from(start).map_err(|_| oob())?;
            if s >= len {
                return Err(oob());
            }
            (s, usize::try_from(end).unwrap_or(usize::MAX).min(len))
        }
        Some(RefRange::Lines { start, end }) => line_span(bytes, start, end).ok_or_else(oob)?,
        Some(RefRange::Chunk(n)) => {
            let (s, e) = blob::chunk_span(u64::try_from(len).unwrap_or(0), n).ok_or_else(oob)?;
            (
                usize::try_from(s).map_err(|_| oob())?,
                usize::try_from(e).map_err(|_| oob())?,
            )
        }
    };
    let part = bytes.get(s..e).ok_or_else(oob)?;
    let truncated = part.len() > cap;
    Ok((part.iter().take(cap).copied().collect(), truncated))
}
