//! Signed namespace heads (architecture B.5).

use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::reference::ContextId;
use crate::store::{CatalogEntry, ContextStore};
use darm_core::merkle::Proof;
use darm_core::{Hash32, NodeId, NodeIdentity, Signature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceHead {
    pub ns: NamespaceName,
    pub owner: NodeId,
    pub epoch: u64,
    pub blobs_root: Hash32,
    pub blob_count: u64,
    pub collections_root: Hash32,
    /// Merkle root over catalog row digests (the MOSS "map").
    pub catalog_root: Hash32,
    /// Head of the hash-chained audit log and its length.
    pub audit_head: Hash32,
    pub audit_len: u64,
    /// Checkpoint root of the tiered cortex (graph snapshot, chain heads,
    /// vector roots); `Hash32::ZERO` when no cortex is attached.
    pub cortex_root: Hash32,
    pub cortex_epoch: u64,
    pub created_ms: u64,
}

impl NamespaceHead {
    /// Canonical bytes, domain `ctx-head`.
    pub fn canonical(&self) -> Vec<u8> {
        Vec::new()
    }

    pub fn id(&self) -> Hash32 {
        Hash32::ZERO
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedHead {
    pub head: NamespaceHead,
    pub signature: Signature,
}

impl SignedHead {
    pub fn sign(_identity: &NodeIdentity, _head: NamespaceHead) -> Result<Self> {
        Err(ContextError::Unimplemented("SignedHead::sign"))
    }

    pub fn verify(&self) -> Result<()> {
        Err(ContextError::Unimplemented("SignedHead::verify"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobProof {
    pub entry: CatalogEntry,
    pub proof: Proof,
}

/// Must use `darm_vector::verify_indexed` (position and size bound).
pub fn verify_blob_proof(_head: &NamespaceHead, _proof: &BlobProof) -> bool {
    false
}

impl ContextStore {
    pub fn build_head(
        &self,
        _ns: &NamespaceName,
        _owner: NodeId,
        _epoch: u64,
        _now_ms: u64,
    ) -> Result<NamespaceHead> {
        Err(ContextError::Unimplemented("build_head"))
    }

    pub fn blob_proof(&self, _ns: &NamespaceName, _id: &ContextId) -> Result<BlobProof> {
        Err(ContextError::Unimplemented("blob_proof"))
    }
}
