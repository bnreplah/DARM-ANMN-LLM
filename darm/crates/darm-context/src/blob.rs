//! Chunked blobs whose id commits to a Merkle root of chunk hashes.
//!
//! `ContextId = H("ctx-blob", canonical{len, chunk_size, merkle_root(chunk_hashes)})`.
//! A verifier holding only the id and `len` can check one chunk plus its proof:
//! the root is folded out of the proof, bound to the id by the hash, and the
//! proof shape is bound to `(index, chunk_count)` by `verify_indexed`.

use crate::error::{ContextError, Result};
use crate::reference::ContextId;
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use darm_core::merkle::{self, Proof, Side};

/// Chunk size, part of the blob id formula (changing it changes every id).
pub const CHUNK_BYTES: usize = 16 * 1024;
/// Most chunks per blob (so blobs are at most 16 MiB).
pub const MAX_CHUNKS: usize = 1024;
/// `CHUNK_BYTES` as it is hashed into the id.
const CHUNK_SIZE_U32: u32 = 16 * 1024;
/// A Merkle path never needs more than this many steps for `MAX_CHUNKS`
/// leaves (2^10); bounds the work done on a hostile proof before it is replayed.
const MAX_PATH_STEPS: usize = 64;
const _: () = assert!(CHUNK_SIZE_U32 as usize == CHUNK_BYTES);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkedBlob {
    pub id: ContextId,
    pub len: u64,
    pub chunk_hashes: Vec<Hash32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkProof {
    pub chunk_count: u32,
    pub proof: Proof,
}

/// Hash of one chunk, domain `ctx-chunk`.
pub fn chunk_hash(data: &[u8]) -> Hash32 {
    Hash32::digest("ctx-chunk", data)
}

/// Number of chunks for a blob of `len` bytes (0 for an empty blob).
pub fn chunk_count_for(len: u64) -> u64 {
    len.div_ceil(CHUNK_BYTES as u64)
}

/// Byte range of chunk `index` in a blob of `len` bytes, or `None` when out of range.
pub fn chunk_span(len: u64, index: u32) -> Option<(u64, u64)> {
    if u64::from(index) >= chunk_count_for(len) {
        return None;
    }
    let start = u64::from(index).checked_mul(CHUNK_BYTES as u64)?;
    let end = start.saturating_add(CHUNK_BYTES as u64).min(len);
    Some((start, end))
}

/// Split `bytes` into chunks and compute the id. Rejects empty blobs and blobs
/// needing more than `max_chunks` (hard cap [`MAX_CHUNKS`]) chunks.
/// Threat model: `bytes` may be attacker-chosen; allocation is bounded by the
/// chunk cap checked before hashing.
pub fn chunk(bytes: &[u8], max_chunks: usize) -> Result<ChunkedBlob> {
    if bytes.is_empty() {
        return Err(ContextError::Invalid("empty blob"));
    }
    let cap = max_chunks.min(MAX_CHUNKS);
    let count = bytes.len().div_ceil(CHUNK_BYTES);
    if count > cap {
        return Err(ContextError::LimitExceeded("blob chunk count"));
    }
    let chunk_hashes: Vec<Hash32> = bytes.chunks(CHUNK_BYTES).map(chunk_hash).collect();
    let len = u64::try_from(bytes.len()).map_err(|_| ContextError::LimitExceeded("blob len"))?;
    let id = blob_id(len, CHUNK_SIZE_U32, &chunk_hashes);
    Ok(ChunkedBlob {
        id,
        len,
        chunk_hashes,
    })
}

/// The blob id formula (identical for every size).
pub fn blob_id(len: u64, chunk_size: u32, chunk_hashes: &[Hash32]) -> ContextId {
    id_from_root(len, chunk_size, &merkle::root(chunk_hashes))
}

fn id_from_root(len: u64, chunk_size: u32, root: &Hash32) -> ContextId {
    let mut enc = Canonical::new("ctx-blob");
    enc.u64(len).u32(chunk_size).fixed32(root.as_bytes());
    ContextId(Hash32::digest("ctx-blob", &enc.finish()))
}

/// Inclusion proof for chunk `index` of `blob`.
pub fn prove_chunk(blob: &ChunkedBlob, index: u32) -> Result<ChunkProof> {
    let idx = usize::try_from(index).map_err(|_| ContextError::Invalid("chunk index"))?;
    let proof = merkle::prove(&blob.chunk_hashes, idx).ok_or(ContextError::NotFound)?;
    let chunk_count = u32::try_from(blob.chunk_hashes.len())
        .map_err(|_| ContextError::LimitExceeded("chunks"))?;
    Ok(ChunkProof { chunk_count, proof })
}

/// Fold a proof path from a chunk hash to the root it claims. Mirrors
/// `darm_core::merkle` (its helpers are private); a unit test pins the two.
fn fold_root(chunk_hash: &Hash32, path: &[(Side, Hash32)]) -> Hash32 {
    let mut current = Hash32::digest("merkle-leaf", chunk_hash.as_bytes());
    for (side, sibling) in path {
        let (l, r) = match side {
            Side::Left => (sibling, &current),
            Side::Right => (&current, sibling),
        };
        let mut data = [0u8; 64];
        let (lo, hi) = data.split_at_mut(32);
        lo.copy_from_slice(l.as_bytes());
        hi.copy_from_slice(r.as_bytes());
        current = Hash32::digest("merkle-node", &data);
    }
    current
}

/// Verify one chunk against the blob id.
///
/// Threat model: `data` and `proof` come from an untrusted peer; `id` and
/// `len` come from an authenticated catalog entry. The chunk count is derived
/// from `len`, never from the proof; the expected chunk length is checked; the
/// Merkle path is replayed by `darm_vector::verify_indexed` so it is bound to
/// `(index, count)`; and the root implied by the path must hash back to `id`.
/// Fails closed with `Verification`.
pub fn verify_chunk(
    id: &ContextId,
    len: u64,
    index: u32,
    data: &[u8],
    proof: &ChunkProof,
) -> Result<()> {
    let fail = |m: &'static str| Err(ContextError::Verification(m));
    let count = chunk_count_for(len);
    if count == 0 || count > MAX_CHUNKS as u64 {
        return fail("chunk count");
    }
    let Some((start, end)) = chunk_span(len, index) else {
        return fail("chunk index");
    };
    // SECURITY: bound the hostile path BEFORE folding it.
    if proof.proof.path.len() > MAX_PATH_STEPS {
        return fail("proof shape");
    }
    if u64::try_from(data.len()).ok() != Some(end.saturating_sub(start)) {
        return fail("chunk length");
    }
    if u64::from(proof.chunk_count) != count
        || proof.proof.index != u64::from(index)
        || proof.proof.leaf_count != count
    {
        return fail("proof shape");
    }
    let leaf = chunk_hash(data);
    let root = fold_root(&leaf, &proof.proof.path);
    if !darm_vector::verify_indexed(&root, &leaf, &proof.proof, count) {
        return fail("merkle path");
    }
    if id_from_root(len, CHUNK_SIZE_U32, &root) != *id {
        return fail("blob id");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn fold_matches_core_root() {
        for n in 1..=9usize {
            let leaves: Vec<Hash32> = (0..n).map(|i| chunk_hash(&[i as u8])).collect();
            let root = merkle::root(&leaves);
            for i in 0..n {
                let p = merkle::prove(&leaves, i).unwrap();
                assert_eq!(fold_root(&leaves[i], &p.path), root);
            }
        }
    }

    #[test]
    fn every_chunk_verifies_and_replay_under_other_index_fails() {
        let bytes = data(CHUNK_BYTES * 5 + 77);
        let blob = chunk(&bytes, MAX_CHUNKS).unwrap();
        assert_eq!(blob.chunk_hashes.len(), 6);
        for i in 0..6u32 {
            let (s, e) = chunk_span(blob.len, i).unwrap();
            let part = &bytes[s as usize..e as usize];
            let proof = prove_chunk(&blob, i).unwrap();
            verify_chunk(&blob.id, blob.len, i, part, &proof).unwrap();
            for j in 0..6u32 {
                if i != j {
                    let (s2, e2) = chunk_span(blob.len, j).unwrap();
                    if e2 - s2 == e - s {
                        assert!(verify_chunk(&blob.id, blob.len, j, part, &proof).is_err());
                        let mut forged = proof.clone();
                        forged.proof.index = u64::from(j);
                        assert!(verify_chunk(&blob.id, blob.len, j, part, &forged).is_err());
                    }
                }
            }
        }
    }

    #[test]
    fn tamper_detected() {
        let bytes = data(CHUNK_BYTES * 3);
        let blob = chunk(&bytes, MAX_CHUNKS).unwrap();
        let part = &bytes[CHUNK_BYTES..2 * CHUNK_BYTES];
        let proof = prove_chunk(&blob, 1).unwrap();
        verify_chunk(&blob.id, blob.len, 1, part, &proof).unwrap();
        let mut bad = part.to_vec();
        bad[5] ^= 1;
        assert!(verify_chunk(&blob.id, blob.len, 1, &bad, &proof).is_err());
        let mut p2 = proof.clone();
        p2.proof.path[0].1 = Hash32::ZERO;
        assert!(verify_chunk(&blob.id, blob.len, 1, part, &p2).is_err());
        let mut p3 = proof.clone();
        p3.chunk_count += 1;
        assert!(verify_chunk(&blob.id, blob.len, 1, part, &p3).is_err());
        let mut p4 = proof.clone();
        p4.proof.path.pop();
        assert!(verify_chunk(&blob.id, blob.len, 1, part, &p4).is_err());
        let other = ContextId(Hash32::ZERO);
        assert!(verify_chunk(&other, blob.len, 1, part, &proof).is_err());
        assert!(verify_chunk(&blob.id, blob.len + 1, 1, part, &proof).is_err());
        assert!(verify_chunk(&blob.id, blob.len, 1, &part[1..], &proof).is_err());
        assert!(verify_chunk(&blob.id, blob.len, 99, part, &proof).is_err());
        assert!(verify_chunk(&blob.id, 0, 0, part, &proof).is_err());
    }

    #[test]
    fn small_blob_single_chunk_and_limits() {
        let blob = chunk(b"hello", MAX_CHUNKS).unwrap();
        let proof = prove_chunk(&blob, 0).unwrap();
        verify_chunk(&blob.id, 5, 0, b"hello", &proof).unwrap();
        assert!(chunk(b"", MAX_CHUNKS).is_err());
        assert!(chunk(&data(CHUNK_BYTES * 3), 2).is_err());
        assert_eq!(blob.id, blob_id(5, CHUNK_SIZE_U32, &blob.chunk_hashes));
    }
}
