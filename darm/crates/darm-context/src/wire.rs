//! Channel `darm.ctx.v1` messages (JSON). Adverts are deferred (PLAN.md):
//! the plugin supplies the peer list.

use crate::head::{BlobProof, SignedHead};
use crate::namespace::NamespaceName;
use crate::reference::ContextId;
use crate::store::CatalogEntry;
use darm_core::Hash32;
use darm_core::merkle::Proof;
use serde::{Deserialize, Serialize};

pub const CTX_CHANNEL: &str = "darm.ctx.v1";
pub const MAX_CTX_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_WANT_CHUNKS: usize = 8;
pub const MAX_HAVE_IDS: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofWire {
    pub chunk_count: u32,
    pub proof: Proof,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobProofWire {
    pub entry: CatalogEntry,
    pub proof: Proof,
}

impl From<BlobProof> for BlobProofWire {
    fn from(value: BlobProof) -> Self {
        Self {
            entry: value.entry,
            proof: value.proof,
        }
    }
}

/// One verified-on-receipt chunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkMsg {
    pub ns: NamespaceName,
    pub entry: CatalogEntry,
    pub index: u32,
    /// Base64, at most 22 KiB.
    pub data_b64: String,
    pub proof: ProofWire,
    pub head: Option<SignedHead>,
    pub blob_proof: Option<BlobProofWire>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CtxWire {
    Head {
        head: Box<SignedHead>,
    },
    /// At most 256 buckets.
    Digest {
        ns: NamespaceName,
        buckets: Vec<(u8, Hash32)>,
    },
    /// At most [`MAX_HAVE_IDS`].
    Have {
        ns: NamespaceName,
        ids: Vec<ContextId>,
    },
    /// At most [`MAX_WANT_CHUNKS`] chunks.
    Want {
        ns: NamespaceName,
        id: ContextId,
        chunks: Vec<u32>,
    },
    Chunk(Box<ChunkMsg>),
    Busy {
        retry_after_ms: u32,
    },
    Deny {
        code: u8,
    },
}

impl CtxWire {
    /// Bound the body size BEFORE parsing JSON.
    pub fn decode(_body: &[u8]) -> Result<Self, String> {
        Err("not implemented".to_string())
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Head { .. } => "head",
            Self::Digest { .. } => "digest",
            Self::Have { .. } => "have",
            Self::Want { .. } => "want",
            Self::Chunk { .. } => "chunk",
            Self::Busy { .. } => "busy",
            Self::Deny { .. } => "deny",
        }
    }
}
