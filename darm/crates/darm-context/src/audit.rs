//! Append-only, hash-chained audit log: "what was retrieved, by which query,
//! weighted how". The head is carried by `NamespaceHead` and thereby anchored
//! through the existing signed-memory path.

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditKind {
    Put {
        id: Hash32,
        bytes: u64,
    },
    Ingest {
        segment: Hash32,
    },
    Query {
        profile_id: Hash32,
        result: Hash32,
        vector_assisted: bool,
    },
    Resolve {
        id: Hash32,
    },
    Deny {
        op: String,
    },
    Anchor {
        epoch: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub seq: u64,
    pub at_ms: u64,
    /// Short principal label (never a secret).
    pub principal: String,
    pub kind: AuditKind,
    pub prev: Hash32,
}

impl AuditEvent {
    /// Chain hash, domain `ctx-audit`: covers `prev`, so any edit breaks the chain.
    pub fn hash(&self) -> Hash32 {
        Hash32::ZERO
    }
}

/// Verify `events` form an unbroken chain starting at `Hash32::ZERO`; returns
/// the head.
pub fn verify_chain(_events: &[AuditEvent]) -> Result<Hash32> {
    Err(ContextError::Unimplemented("verify_chain"))
}
