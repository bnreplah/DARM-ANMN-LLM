//! Signed namespace heads (architecture B.5).

use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use crate::reference::ContextId;
use crate::store::{CatalogEntry, ContextStore};
use darm_core::canonical::Canonical;
use darm_core::merkle::{self, Proof};
use darm_core::{Hash32, NodeId, NodeIdentity, Signature};
use serde::{Deserialize, Serialize};

/// The state a namespace owner signs and anchors. `canonical` covers EVERY field (domain `ctx-head`), so a signature binds namespace, owner, epoch, all roots, counts, cortex checkpoint and time. Untrusted when received: call `SignedHead::verify` then `verify_head`.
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
        let mut e = Canonical::new("ctx-head");
        e.str(self.ns.as_str())
            .fixed32(self.owner.as_bytes())
            .u64(self.epoch)
            .fixed32(self.blobs_root.as_bytes())
            .u64(self.blob_count)
            .fixed32(self.collections_root.as_bytes())
            .fixed32(self.catalog_root.as_bytes())
            .fixed32(self.audit_head.as_bytes())
            .u64(self.audit_len)
            .fixed32(self.cortex_root.as_bytes())
            .u64(self.cortex_epoch)
            .u64(self.created_ms);
        e.finish()
    }

    /// `head_id`: what the anchor memory commits to.
    pub fn id(&self) -> Hash32 {
        Hash32::digest("ctx-head", &self.canonical())
    }
}

/// A head plus the owner's signature over `head.canonical()`. A valid signature proves only that the owner said it; anchoring (`verify_head`) proves it was published and finalized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedHead {
    pub head: NamespaceHead,
    pub signature: Signature,
}

impl SignedHead {
    /// Sign `head`; the identity must be the head's declared owner.
    pub fn sign(identity: &NodeIdentity, head: NamespaceHead) -> Result<Self> {
        if identity.node_id() != head.owner {
            return Err(ContextError::Verification("head owner is not the signer"));
        }
        let signature = identity.sign(&head.canonical());
        Ok(Self { head, signature })
    }

    /// Verify the owner's signature over the canonical head bytes.
    /// Threat model: the whole struct is hostile; fails closed.
    pub fn verify(&self) -> Result<()> {
        // SECURITY: the signature covers `canonical()`, which starts with the
        // `ctx-head` domain and includes the namespace, owner and epoch, so a
        // head cannot be replayed under another namespace, owner or epoch.
        self.head
            .owner
            .verify(&self.head.canonical(), &self.signature)
            .map_err(|_| ContextError::Verification("head signature"))
    }
}

/// Inclusion proof of one catalog entry in a head's `blobs_root`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobProof {
    pub entry: CatalogEntry,
    pub proof: Proof,
}

/// Verify that `proof.entry` is leaf `proof.proof.index` of exactly
/// `head.blob_count` entries under `head.blobs_root`. Uses
/// `darm_vector::verify_indexed` so position and size are bound; the count
/// comes from the (signature-checked) head, never from the proof.
pub fn verify_blob_proof(head: &NamespaceHead, proof: &BlobProof) -> bool {
    darm_vector::verify_indexed(
        &head.blobs_root,
        &proof.entry.digest(),
        &proof.proof,
        head.blob_count,
    )
}

impl ContextStore {
    /// Build an unsigned head from the current state of `ns`. `cortex_root`
    /// and `cortex_epoch` start at zero; the plugin may set them before signing.
    pub fn build_head(
        &self,
        ns: &NamespaceName,
        owner: NodeId,
        epoch: u64,
        now_ms: u64,
    ) -> Result<NamespaceHead> {
        let (blobs, catalog_root) = match self.nss.get(ns) {
            Some(s) => (s.entry_digests(), s.catalog_root()),
            None => (Vec::new(), self.catalog_root(ns)),
        };
        Ok(NamespaceHead {
            ns: ns.clone(),
            owner,
            epoch,
            blobs_root: merkle::root(&blobs),
            blob_count: blobs.len() as u64,
            collections_root: self.collections_root(ns)?,
            catalog_root,
            audit_head: self.audit_head(),
            audit_len: self.audit_len(),
            cortex_root: Hash32::ZERO,
            cortex_epoch: 0,
            created_ms: now_ms,
        })
    }

    fn collections_root(&self, ns: &NamespaceName) -> Result<Hash32> {
        let mut leaves: Vec<(String, Hash32)> = Vec::new();
        for path in self.vectors().collections() {
            if path.segments().next() != Some(ns.as_str()) {
                continue;
            }
            let c = self.vectors().commitment(&path)?;
            let mut e = Canonical::new("ctx-coll");
            e.str(path.as_str()).fixed32(c.tree_root.as_bytes());
            leaves.push((
                path.as_str().to_string(),
                Hash32::digest("ctx-coll", &e.finish()),
            ));
        }
        leaves.sort();
        let digests: Vec<Hash32> = leaves.into_iter().map(|(_, d)| d).collect();
        Ok(merkle::root(&digests))
    }

    /// Inclusion proof of one catalog entry in the namespace `blobs_root`.
    pub fn blob_proof(&self, ns: &NamespaceName, id: &ContextId) -> Result<BlobProof> {
        let state = self.nss.get(ns).ok_or(ContextError::NotFound)?;
        let index = state
            .entries
            .keys()
            .position(|k| k == id)
            .ok_or(ContextError::NotFound)?;
        let entry = state
            .entries
            .get(id)
            .ok_or(ContextError::NotFound)?
            .entry
            .clone();
        let proof = merkle::prove(&state.entry_digests(), index).ok_or(ContextError::NotFound)?;
        Ok(BlobProof { entry, proof })
    }
}
