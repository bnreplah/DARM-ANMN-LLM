//! Merkle commitments over stored data (never over indexes or scores).

use crate::db::{Coll, EffectiveSpec, VectorDb};
use crate::error::{Result, VectorError};
use crate::path::CollectionPath;
use crate::record::RecordId;
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use darm_core::merkle::{self, Proof, Side};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Commitment to one collection and its whole subtree.
///
/// SECURITY: a `Commitment` obtained from outside is only as trustworthy as
/// the channel that delivered it; anchor `tree_root` through a signed path and
/// pass the authenticated commitment to [`verify_record_in`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    /// Collection the commitment is for.
    pub path: CollectionPath,
    /// Hash of the effective spec (see [`spec_hash_of`]).
    pub spec_hash: Hash32,
    /// Records directly in this collection (not its children).
    pub record_count: u64,
    /// Merkle root over the record ids, ascending.
    pub records_root: Hash32,
    /// Root over path, spec, count, records root and child roots.
    pub tree_root: Hash32,
}

/// Inclusion proof for one record id. Untrusted when it comes from a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordProof {
    /// The record id being proved.
    pub id: RecordId,
    /// Merkle path with index and claimed leaf count (both unauthenticated).
    pub proof: Proof,
}

/// Longest accepted Merkle path (2^64 leaves is far beyond any limit).
pub const MAX_PROOF_PATH: usize = 64;

/// Verify that `proof` proves `id` is in `records_root` AT `proof.index` of
/// exactly `proof.leaf_count` leaves.
///
/// SECURITY: `proof.leaf_count` is attacker-supplied here, so this only shows
/// the proof is self-consistent with `records_root`. Where the true leaf count
/// is known from an authenticated source, use [`verify_record_in`] instead.
pub fn verify_record_proof(records_root: &Hash32, proof: &RecordProof) -> bool {
    verify_indexed(
        records_root,
        &proof.id.0,
        &proof.proof,
        proof.proof.leaf_count,
    )
}

/// Strict Merkle verification that also binds position and size.
///
/// `darm_core::merkle::verify` only recomputes the root: it never checks that
/// `proof.index` or `proof.leaf_count` match the path, so an attacker can
/// replay a valid path under a different index. This function replays the
/// exact path shape that `merkle::prove` produces for `(proof.index,
/// expected_count)` and requires the proof to match it step by step: the
/// sibling must be present exactly where the tree has one, and on the side the
/// index dictates.
///
/// Threat model: `proof` is hostile. `expected_count` MUST come from
/// authenticated data (a blob length, a signed head, a commitment), never from
/// the proof. Every size is checked before any hashing, the path is at most
/// [`MAX_PROOF_PATH`] long, nothing panics, and every mismatch returns `false`.
pub fn verify_indexed(root: &Hash32, leaf: &Hash32, proof: &Proof, expected_count: u64) -> bool {
    if expected_count == 0
        || proof.leaf_count != expected_count
        || proof.index >= expected_count
        || proof.path.len() > MAX_PROOF_PATH
    {
        return false;
    }
    let mut current = merkle_leaf_hash(leaf);
    let mut width = expected_count;
    let mut position = proof.index;
    let mut steps = proof.path.iter();
    while width > 1 {
        let sibling = position ^ 1;
        if sibling < width {
            let Some((side, hash)) = steps.next() else {
                return false;
            };
            let expected_side = if sibling < position {
                Side::Left
            } else {
                Side::Right
            };
            if *side != expected_side {
                return false;
            }
            current = match side {
                Side::Left => merkle_node_hash(hash, &current),
                Side::Right => merkle_node_hash(&current, hash),
            };
        }
        width = (width >> 1).saturating_add(width & 1);
        position >>= 1;
    }
    steps.next().is_none() && current == *root
}

/// Same hashing as `darm_core::merkle` (domain `merkle-leaf`).
fn merkle_leaf_hash(leaf: &Hash32) -> Hash32 {
    Hash32::digest("merkle-leaf", leaf.as_bytes())
}

/// Same hashing as `darm_core::merkle` (domain `merkle-node`).
fn merkle_node_hash(left: &Hash32, right: &Hash32) -> Hash32 {
    let mut data = [0u8; 64];
    data[..32].copy_from_slice(left.as_bytes());
    data[32..].copy_from_slice(right.as_bytes());
    Hash32::digest("merkle-node", &data)
}

/// Hash of a collection's effective spec (spaces by name, default attrs,
/// path). Index policy is derived data and is not committed.
pub fn spec_hash_of(spec: &EffectiveSpec) -> Hash32 {
    let mut c = Canonical::new("vector-spec-body");
    c.u32(u32::try_from(spec.spaces.len()).unwrap_or(u32::MAX));
    for space in spec.spaces.values() {
        c.bytes(&space.canonical());
    }
    c.u32(u32::try_from(spec.default_attrs.len()).unwrap_or(u32::MAX));
    for (k, v) in &spec.default_attrs {
        c.str(k).str(v);
    }
    c.str(spec.path.as_str());
    Hash32::digest("vector-spec", c.as_bytes())
}

/// `tree_root` of a collection node (architecture A.3). `children` may come
/// in any order; they are sorted by name so the result is canonical.
pub fn tree_root_of(
    path: &CollectionPath,
    spec_hash: &Hash32,
    record_count: u64,
    records_root: &Hash32,
    children: &[(String, Hash32)],
) -> Hash32 {
    let mut sorted: Vec<&(String, Hash32)> = children.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut c = Canonical::new("vector-tree-body");
    c.str(path.as_str())
        .fixed32(spec_hash.as_bytes())
        .u64(record_count)
        .fixed32(records_root.as_bytes())
        .u32(u32::try_from(sorted.len()).unwrap_or(u32::MAX));
    for (name, root) in sorted {
        c.str(name).fixed32(root.as_bytes());
    }
    Hash32::digest("vector-tree", c.as_bytes())
}

/// Verify a record proof against an AUTHENTICATED commitment: the position
/// and size are bound to `commitment.record_count`, not to the proof's claim.
pub fn verify_record_in(commitment: &Commitment, proof: &RecordProof) -> bool {
    verify_indexed(
        &commitment.records_root,
        &proof.id.0,
        &proof.proof,
        commitment.record_count,
    )
}

impl VectorDb {
    fn records_root_of(coll: &Coll) -> Hash32 {
        let leaves: Vec<Hash32> = coll.by_id.keys().map(|id| id.0).collect();
        merkle::root(&leaves)
    }

    /// Commitment of `path`, including the Merkle `tree_root` of its whole
    /// subtree. Depends on stored data only: not on indexes, restarts or
    /// compaction.
    ///
    /// Read only. Cost is O(records in the subtree) hashing on every call (no
    /// cache), so do not expose it to unauthenticated high-rate callers.
    pub fn commitment(&self, path: &CollectionPath) -> Result<Commitment> {
        if !self.colls.contains_key(path) {
            return Err(VectorError::NotFound(path.as_str().to_string()));
        }
        let mut pending: BTreeMap<CollectionPath, Vec<(String, Hash32)>> = BTreeMap::new();
        let mut result = None;
        // Descendants sort after ancestors, so the reverse pass sees every
        // child before its parent.
        for (node, coll) in self.colls.iter().rev() {
            if !path.is_ancestor_of(node) {
                continue;
            }
            let spec = self.effective_spec(node)?;
            let spec_hash = spec_hash_of(&spec);
            let records_root = Self::records_root_of(coll);
            let count = coll.records.len() as u64;
            let children = pending.remove(node).unwrap_or_default();
            let tree_root = tree_root_of(node, &spec_hash, count, &records_root, &children);
            if node == path {
                result = Some(Commitment {
                    path: node.clone(),
                    spec_hash,
                    record_count: count,
                    records_root,
                    tree_root,
                });
            } else if let Some(parent) = node.parent() {
                let name = node.segments().last().unwrap_or_default().to_string();
                pending.entry(parent).or_default().push((name, tree_root));
            }
        }
        result.ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))
    }

    /// Inclusion proof for `key` against the collection's `records_root`.
    /// Read only; O(records in the collection). The result is not secret.
    pub fn prove(&self, path: &CollectionPath, key: &str) -> Result<RecordProof> {
        let coll = self
            .colls
            .get(path)
            .ok_or_else(|| VectorError::NotFound(path.as_str().to_string()))?;
        let stored = coll
            .records
            .get(key)
            .ok_or_else(|| VectorError::NotFound(key.to_string()))?;
        let leaves: Vec<Hash32> = coll.by_id.keys().map(|id| id.0).collect();
        let index = coll
            .by_id
            .keys()
            .position(|id| *id == stored.id)
            .ok_or(VectorError::CommitmentMismatch)?;
        let proof = merkle::prove(&leaves, index).ok_or(VectorError::CommitmentMismatch)?;
        Ok(RecordProof {
            id: stored.id,
            proof,
        })
    }
}

#[cfg(test)]
mod verify_tests {
    use super::*;
    use darm_core::merkle;

    fn leaves(n: usize) -> Vec<Hash32> {
        (0..n)
            .map(|i| Hash32::digest("vt", &(i as u64).to_be_bytes()))
            .collect()
    }

    #[test]
    fn every_leaf_verifies_for_sizes_1_to_40() {
        for n in 1..=40usize {
            let items = leaves(n);
            let root = merkle::root(&items);
            for (i, leaf) in items.iter().enumerate() {
                let proof = merkle::prove(&items, i).expect("in range");
                assert!(verify_indexed(&root, leaf, &proof, n as u64), "n={n} i={i}");
            }
        }
    }

    #[test]
    fn wrong_index_count_or_shape_fails() {
        for n in 2..=40usize {
            let items = leaves(n);
            let root = merkle::root(&items);
            for (i, leaf) in items.iter().enumerate() {
                let good = merkle::prove(&items, i).expect("in range");
                let count = n as u64;
                // wrong index (replay under another position)
                for other in 0..count {
                    if other != good.index {
                        let mut p = good.clone();
                        p.index = other;
                        assert!(
                            !verify_indexed(&root, leaf, &p, count),
                            "n={n} i={i} o={other}"
                        );
                    }
                }
                // wrong leaf_count in proof or in expectation
                let mut p = good.clone();
                p.leaf_count = count + 1;
                assert!(!verify_indexed(&root, leaf, &p, count));
                assert!(!verify_indexed(&root, leaf, &good, count + 1));
                assert!(!verify_indexed(&root, leaf, &good, 0));
                // truncated and extended
                if !good.path.is_empty() {
                    let mut p = good.clone();
                    p.path.pop();
                    assert!(!verify_indexed(&root, leaf, &p, count));
                    let mut p = good.clone();
                    p.path.remove(0);
                    assert!(!verify_indexed(&root, leaf, &p, count));
                }
                let mut p = good.clone();
                p.path.push((Side::Left, Hash32::ZERO));
                assert!(!verify_indexed(&root, leaf, &p, count));
                // swapped sides
                for k in 0..good.path.len() {
                    let mut p = good.clone();
                    p.path[k].0 = match p.path[k].0 {
                        Side::Left => Side::Right,
                        Side::Right => Side::Left,
                    };
                    assert!(!verify_indexed(&root, leaf, &p, count));
                }
                // wrong leaf, wrong root
                assert!(!verify_indexed(&root, &Hash32::ZERO, &good, count));
                assert!(!verify_indexed(&Hash32::ZERO, leaf, &good, count));
            }
        }
    }

    #[test]
    fn core_verify_accepts_replayed_index_but_ours_does_not() {
        // Documents S4: darm_core::merkle::verify ignores the index.
        let items = leaves(8);
        let root = merkle::root(&items);
        let mut p = merkle::prove(&items, 3).expect("in range");
        p.index = 5;
        assert!(merkle::verify(&root, &items[3], &p));
        assert!(!verify_indexed(&root, &items[3], &p, 8));
    }

    #[test]
    fn path_longer_than_64_fails() {
        let items = leaves(3);
        let root = merkle::root(&items);
        let mut p = merkle::prove(&items, 0).expect("in range");
        p.path = vec![(Side::Right, Hash32::ZERO); 65];
        assert!(!verify_indexed(&root, &items[0], &p, 3));
        // huge claimed count with a short path also fails (shape mismatch)
        let mut q = merkle::prove(&items, 0).expect("in range");
        q.leaf_count = u64::MAX;
        assert!(!verify_indexed(&root, &items[0], &q, u64::MAX));
    }
}
