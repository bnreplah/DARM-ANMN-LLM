//! The local store: blobs, catalog, vector collections. Never touches the network.

use crate::blob::ChunkProof;
use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::policy::{ContextPolicy, Principal};
use crate::reference::{ContextId, ContextRef};
use darm_core::{Hash32, NodeId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobMeta {
    pub media: String,
    pub name: Option<String>,
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Local,
    Peer(NodeId),
}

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
        Hash32::ZERO
    }
}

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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ContextStats {
    pub blobs: u64,
    pub bytes: u64,
    pub namespaces: usize,
    pub collections: usize,
    pub pending_fetch: usize,
}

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
}

#[derive(Debug)]
pub struct ContextStore {
    node: NodeId,
    limits: ContextLimits,
    policy: ContextPolicy,
    dir: Option<PathBuf>,
    vectors: darm_vector::VectorDb,
}

impl ContextStore {
    pub fn open(
        dir: Option<PathBuf>,
        node: NodeId,
        limits: ContextLimits,
        policy: ContextPolicy,
        vectors: darm_vector::VectorDb,
    ) -> Result<Self> {
        let _ = (&dir, &node, &limits, &policy, &vectors);
        Err(ContextError::Unimplemented("ContextStore::open"))
    }

    pub fn limits(&self) -> &ContextLimits {
        &self.limits
    }

    pub fn node(&self) -> &NodeId {
        &self.node
    }

    pub fn dir(&self) -> Option<&PathBuf> {
        self.dir.as_ref()
    }

    pub fn policy(&self) -> &ContextPolicy {
        &self.policy
    }

    pub fn put(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _bytes: &[u8],
        _meta: BlobMeta,
        _author: NodeId,
        _now_ms: u64,
    ) -> Result<(ContextRef, CatalogEntry)> {
        Err(ContextError::Unimplemented("put"))
    }

    /// Local only. Returns `Missing` instead of blocking.
    pub fn resolve(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _r: &ContextRef,
        _now_ms: u64,
    ) -> Result<Resolved> {
        Err(ContextError::Unimplemented("resolve"))
    }

    pub fn contains(&self, _ns: &NamespaceName, _id: &ContextId) -> bool {
        false
    }

    pub fn entry(&self, _ns: &NamespaceName, _id: &ContextId) -> Option<&CatalogEntry> {
        None
    }

    /// `limit <= 200`.
    pub fn list(
        &self,
        _who: &Principal,
        _ns: &NamespaceName,
        _after: Option<ContextId>,
        _limit: usize,
    ) -> Result<Vec<CatalogEntry>> {
        Err(ContextError::Unimplemented("list"))
    }

    pub fn forget(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _id: &ContextId,
        _now_ms: u64,
    ) -> Result<bool> {
        Err(ContextError::Unimplemented("forget"))
    }

    pub fn sweep(&mut self, _now_ms: u64) -> SweepReport {
        SweepReport::default()
    }

    /// Chunk a text blob into passages of at most 1 KiB and embed them.
    pub fn index_text(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _id: &ContextId,
        _embedder: &dyn darm_vector::TextEmbedder,
        _now_ms: u64,
    ) -> Result<u32> {
        Err(ContextError::Unimplemented("index_text"))
    }

    pub fn search(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
        _query: &str,
        _embedder: &dyn darm_vector::TextEmbedder,
        _k: usize,
        _now_ms: u64,
    ) -> Result<Vec<CtxHit>> {
        Err(ContextError::Unimplemented("search"))
    }

    pub fn vectors(&self) -> &darm_vector::VectorDb {
        &self.vectors
    }

    /// Policy-checked write access to the vector database.
    pub fn vectors_mut(
        &mut self,
        _who: &Principal,
        _ns: &NamespaceName,
    ) -> Result<&mut darm_vector::VectorDb> {
        Err(ContextError::Unimplemented("vectors_mut"))
    }

    pub fn stats(&self) -> ContextStats {
        ContextStats::default()
    }

    pub fn missing_chunks(&self, _ns: &NamespaceName, _id: &ContextId) -> Vec<u32> {
        Vec::new()
    }

    /// Returns whether the blob is now complete.
    pub fn ingest_chunk(
        &mut self,
        _ns: &NamespaceName,
        _chunk: &IngestChunk<'_>,
        _now_ms: u64,
    ) -> Result<bool> {
        Err(ContextError::Unimplemented("ingest_chunk"))
    }

    /// 256 buckets by first byte of id; empty buckets omitted.
    pub fn bucket_digests(&self, _ns: &NamespaceName) -> Vec<(u8, Hash32)> {
        Vec::new()
    }

    pub fn ids_in_bucket(&self, _ns: &NamespaceName, _bucket: u8, _limit: usize) -> Vec<ContextId> {
        Vec::new()
    }
}
