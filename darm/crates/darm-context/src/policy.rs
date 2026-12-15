//! Who may do what to which namespace. Fail closed: absent policy = closed default.

use crate::error::{ContextError, DenyCode, Result};
use crate::namespace::NamespaceName;
use darm_core::{Hash32, NodeId};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Largest accepted policy file.
pub const MAX_POLICY_BYTES: usize = 256 * 1024;
/// Most namespaces a policy file may define.
pub const MAX_POLICY_NAMESPACES: usize = 64;
/// Most owners per namespace.
pub const MAX_OWNERS: usize = 16;
const HARD_BLOB: u64 = 16 * 1024 * 1024;
const HARD_TOTAL: u64 = 64 * 1024 * 1024 * 1024;
const HARD_TTL_MS: u64 = 366 * 24 * 3600 * 1000;

/// Who is asking. Built by TRUSTED plugin code from an authenticated session, never from request content. `Agent` authority is the operator-attenuated lists it carries; no variant can name the reserved `_ctx` namespace.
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

/// Operation classes checked by `ContextPolicy::check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
    Delete,
    List,
    Anchor,
    Serve,
}

impl Op {
    /// Short stable name for audit text.
    pub fn name(self) -> &'static str {
        match self {
            Op::Read => "read",
            Op::Write => "write",
            Op::Delete => "delete",
            Op::List => "list",
            Op::Anchor => "anchor",
            Op::Serve => "serve",
        }
    }
}

impl Principal {
    /// Short label for audit records. Never contains a secret.
    pub fn label(&self) -> String {
        match self {
            Principal::Operator => "operator".to_string(),
            Principal::Api { .. } => "api".to_string(),
            Principal::Agent { run, .. } => format!("agent:{}", run.short()),
            Principal::Peer(node) => format!("peer:{}", node.short()),
        }
    }
}

/// Who may read a namespace besides its owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Readers {
    Owners,
    Api,
    MeshMembers,
}

/// Whether a namespace leaves this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Replication {
    LocalOnly,
    Mesh { factor: u8 },
}

/// Per-namespace policy. `deny_unknown_fields`; every number is bounded by `validate`.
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

    /// Bounds every number and list; fails closed. Threat model: the policy
    /// file is operator-supplied but still treated as hostile (typos must not
    /// silently open a namespace).
    pub fn validate(&self) -> Result<()> {
        let bad = |m: &'static str| Err(ContextError::Invalid(m));
        if self.owners.is_empty() || self.owners.len() > MAX_OWNERS {
            return bad("owners count");
        }
        for (i, o) in self.owners.iter().enumerate() {
            if self.owners.iter().skip(i.saturating_add(1)).any(|p| p == o) {
                return bad("duplicate owner");
            }
        }
        if self.max_blob_bytes == 0 || self.max_blob_bytes > HARD_BLOB {
            return bad("max_blob_bytes");
        }
        if self.max_total_bytes < self.max_blob_bytes || self.max_total_bytes > HARD_TOTAL {
            return bad("max_total_bytes");
        }
        if self.max_ttl_ms == 0 || self.max_ttl_ms > HARD_TTL_MS {
            return bad("max_ttl_ms");
        }
        if self.default_ttl_ms == 0 || self.default_ttl_ms > self.max_ttl_ms {
            return bad("default_ttl_ms");
        }
        if let Replication::Mesh { factor } = self.replicate
            && !(1..=5).contains(&factor)
        {
            return bad("replication factor");
        }
        Ok(())
    }

    /// True when the namespace replicates over the mesh.
    pub fn is_mesh(&self) -> bool {
        matches!(self.replicate, Replication::Mesh { .. })
    }
}

/// The whole policy table; absent namespaces get `NamespacePolicy::closed_default` (fail closed).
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

    /// Parse a policy file: `{"namespaces": {"<name>": NamespacePolicy, ...}}`.
    /// At most 256 KiB, JSON depth <= 32 (pre-scanned), at most 64 namespaces,
    /// `deny_unknown_fields`, duplicate namespace keys rejected, every entry
    /// validated. Threat model: `bytes` is hostile; nothing panics; any
    /// error leaves the caller with the closed default.
    pub fn from_json(bytes: &[u8], local: NodeId) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File {
            namespaces: PolicyMap,
        }
        let file: File = crate::util::parse_json(bytes, MAX_POLICY_BYTES)?;
        let mut namespaces = BTreeMap::new();
        for (name, policy) in file.namespaces.0 {
            policy.validate()?;
            if namespaces.insert(name, policy).is_some() {
                return Err(ContextError::Invalid("duplicate namespace"));
            }
        }
        Ok(Self { local, namespaces })
    }

    /// Namespaces with an explicit (non-default) policy.
    pub fn explicit_namespaces(&self) -> Vec<NamespaceName> {
        self.namespaces.keys().cloned().collect()
    }

    /// The local node id.
    pub fn local(&self) -> &NodeId {
        &self.local
    }

    /// Effective policy of `ns` (closed default when not listed).
    pub fn policy(&self, ns: &NamespaceName) -> NamespacePolicy {
        self.namespaces
            .get(ns)
            .cloned()
            .unwrap_or_else(|| NamespacePolicy::closed_default(self.local))
    }

    /// Authorization decision. Every store operation calls this first.
    ///
    /// Matrix (closed by default, absent policy = `closed_default`):
    /// - `Operator`: Read/Write/Delete/List on any namespace; Anchor only if
    ///   the local node is an owner and the namespace is `Mesh`; never Serve.
    /// - `Api{allowed}`: only namespaces in `allowed`; Read/List only when
    ///   `readers` is `Api` or `MeshMembers`; never Write/Delete/Anchor/Serve.
    /// - `Agent`: Read/List on its `read` list, Write/Delete on its `write`
    ///   list (operator-attenuated authority); never Anchor/Serve.
    /// - `Peer`: only Serve, only on `Mesh` namespaces, only when `readers`
    ///   is `MeshMembers` or the peer is an owner.
    ///
    /// Write also enforces the namespace per-blob byte limit.
    /// Threat model: principal and namespace are caller-built; knowing a hash
    /// is never a capability; fails closed.
    pub fn check(&self, who: &Principal, ns: &NamespaceName, op: Op, bytes: u64) -> Result<()> {
        let p = self.policy(ns);
        let deny = |c: DenyCode| Err(ContextError::Denied(c));
        match who {
            Principal::Operator => match op {
                Op::Serve => return deny(DenyCode::Principal),
                Op::Anchor if !(p.owners.contains(&self.local) && p.is_mesh()) => {
                    return deny(DenyCode::Operation);
                }
                _ => {}
            },
            Principal::Api { allowed } => {
                if !allowed.contains(ns) {
                    return deny(DenyCode::Namespace);
                }
                match op {
                    Op::Read | Op::List if p.readers != Readers::Owners => {}
                    Op::Read | Op::List => return deny(DenyCode::Principal),
                    _ => return deny(DenyCode::Operation),
                }
            }
            Principal::Agent { read, write, .. } => {
                let ok = match op {
                    Op::Read | Op::List => read.contains(ns),
                    Op::Write | Op::Delete => write.contains(ns),
                    Op::Anchor | Op::Serve => return deny(DenyCode::Operation),
                };
                if !ok {
                    return deny(DenyCode::Namespace);
                }
            }
            Principal::Peer(node) => {
                if op != Op::Serve {
                    return deny(DenyCode::Operation);
                }
                if !p.is_mesh() {
                    return deny(DenyCode::Remote);
                }
                if p.readers != Readers::MeshMembers && !p.owners.contains(node) {
                    return deny(DenyCode::Principal);
                }
            }
        }
        if op == Op::Write && bytes > p.max_blob_bytes {
            return deny(DenyCode::Size);
        }
        Ok(())
    }
}

/// Map of namespace name to policy that keeps duplicates visible.
struct PolicyMap(Vec<(NamespaceName, NamespacePolicy)>);

impl<'de> Deserialize<'de> for PolicyMap {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = PolicyMap;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a map of namespace policies")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut m: A,
            ) -> std::result::Result<PolicyMap, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = m.next_entry::<NamespaceName, NamespacePolicy>()? {
                    if out.len() >= MAX_POLICY_NAMESPACES {
                        return Err(serde::de::Error::custom("too many namespaces"));
                    }
                    out.push((k, v));
                }
                Ok(PolicyMap(out))
            }
        }
        d.deserialize_map(V)
    }
}
