//! Who may do what to which namespace. Fail closed: absent policy = closed default.

use crate::error::{ContextError, Result};
use crate::namespace::NamespaceName;
use darm_core::{Hash32, NodeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    Operator,
    Api {
        allowed: Vec<NamespaceName>,
    },
    Agent {
        run: Hash32,
        task: String,
        read: Vec<NamespaceName>,
        write: Vec<NamespaceName>,
    },
    Peer(NodeId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
    Delete,
    List,
    Anchor,
    Serve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Readers {
    Owners,
    Api,
    MeshMembers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Replication {
    LocalOnly,
    Mesh { factor: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamespacePolicy {
    pub owners: Vec<NodeId>,
    pub readers: Readers,
    pub max_blob_bytes: u64,
    pub max_total_bytes: u64,
    pub default_ttl_ms: u64,
    pub max_ttl_ms: u64,
    pub replicate: Replication,
    pub require_anchor: bool,
    pub remote_inference: bool,
}

impl NamespacePolicy {
    /// Operator only, local only, 1 MiB/blob, 64 MiB total, 7 day TTL.
    pub fn closed_default(local: NodeId) -> Self {
        Self {
            owners: vec![local],
            readers: Readers::Owners,
            max_blob_bytes: 1024 * 1024,
            max_total_bytes: 64 * 1024 * 1024,
            default_ttl_ms: 7 * 24 * 3600 * 1000,
            max_ttl_ms: 7 * 24 * 3600 * 1000,
            replicate: Replication::LocalOnly,
            require_anchor: true,
            remote_inference: false,
        }
    }

    pub fn validate(&self) -> Result<()> {
        Err(ContextError::Unimplemented("NamespacePolicy::validate"))
    }
}

#[derive(Debug, Clone)]
pub struct ContextPolicy {
    local: NodeId,
    namespaces: BTreeMap<NamespaceName, NamespacePolicy>,
}

impl ContextPolicy {
    /// All-closed policy: every namespace gets the closed default.
    pub fn closed(local: NodeId) -> Self {
        Self {
            local,
            namespaces: BTreeMap::new(),
        }
    }

    /// At most 64 namespaces, at most 256 KiB, `deny_unknown_fields`.
    pub fn from_json(_bytes: &[u8], _local: NodeId) -> Result<Self> {
        Err(ContextError::Unimplemented("ContextPolicy::from_json"))
    }

    pub fn policy(&self, ns: &NamespaceName) -> NamespacePolicy {
        self.namespaces
            .get(ns)
            .cloned()
            .unwrap_or_else(|| NamespacePolicy::closed_default(self.local))
    }

    /// Every store operation calls this first.
    pub fn check(
        &self,
        _who: &Principal,
        _ns: &NamespaceName,
        _op: Op,
        _bytes: u64,
    ) -> Result<()> {
        Err(ContextError::Unimplemented("ContextPolicy::check"))
    }
}
