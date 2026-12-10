//! Chunked blobs whose id commits to a Merkle root of chunk hashes.

use crate::error::{ContextError, Result};
use crate::reference::ContextId;
use darm_core::Hash32;
use darm_core::merkle::Proof;

pub const CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_CHUNKS: usize = 1024;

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

pub fn chunk(_bytes: &[u8], _max_chunks: usize) -> Result<ChunkedBlob> {
    Err(ContextError::Unimplemented("chunk"))
}

pub fn blob_id(_len: u64, _chunk_size: u32, _chunk_hashes: &[Hash32]) -> ContextId {
    ContextId(Hash32::ZERO)
}

/// Verify one chunk against the blob id. MUST use
/// `darm_vector::verify_indexed` with a chunk count derived from `len`
/// (never from the proof) and check the chunk's expected length.
pub fn verify_chunk(
    _id: &ContextId,
    _len: u64,
    _index: u32,
    _data: &[u8],
    _proof: &ChunkProof,
) -> Result<()> {
    Err(ContextError::Unimplemented("verify_chunk"))
}
