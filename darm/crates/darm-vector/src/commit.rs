//! Merkle commitments over stored data (never over indexes or scores).

use crate::path::CollectionPath;
use crate::record::RecordId;
use darm_core::Hash32;
use darm_core::merkle::{Proof, Side};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commitment {
    pub path: CollectionPath,
    pub spec_hash: Hash32,
    pub record_count: u64,
    pub records_root: Hash32,
    pub tree_root: Hash32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordProof {
    pub id: RecordId,
    pub proof: Proof,
}

/// Longest accepted Merkle path (2^64 leaves is far beyond any limit).
pub const MAX_PROOF_PATH: usize = 64;

/// Verify that `proof` proves `id` is in `records_root` AT `proof.index` of
/// exactly `proof.leaf_count` leaves.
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
/// exact path shape that `merkle::prove` would produce for `(index,
/// expected_count)` and requires the proof to match it. Package P1 implements
/// it; darm-context uses it for chunk proofs (the expected count is derived
/// from the blob length, never taken from the proof).
pub fn verify_indexed(
    _root: &Hash32,
    _leaf: &Hash32,
    _proof: &Proof,
    _expected_count: u64,
) -> bool {
    // Fail closed until implemented.
    let _ = Side::Left;
    false
}

/// `tree_root` of a collection node (architecture A.3).
pub fn tree_root_of(
    _path: &CollectionPath,
    _spec_hash: &Hash32,
    _record_count: u64,
    _records_root: &Hash32,
    _children: &[(String, Hash32)],
) -> Hash32 {
    Hash32::ZERO
}
