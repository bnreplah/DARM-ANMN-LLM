//! Tier 3: periodic checkpoints that the plugin anchors through the existing
//! signed-memory / `MemoryCommit` path. Roots only, never edges.
//!
//! Threat model: inputs are local roots; the checkpoint root is a pure
//! function of its fields, so any edit to any tier changes it.
//!
//! Security contract: nothing here verifies the roots it is given; it only
//! commits to them. The caller anchors [`Checkpoint::root`] through a signed
//! path and must itself check that each input root was computed from state it
//! trusts.

use crate::error::{CortexError, Result};
use darm_core::canonical::Canonical;
use darm_core::{Hash32, merkle};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Domains used elsewhere in this crate; [`named_root`] refuses them.
const RESERVED_DOMAINS: [&str; 9] = [
    "cortex-edge",
    "cortex-link",
    "cortex-delta",
    "cortex-delta-id",
    "cortex-signed-batch",
    "cortex-observation",
    "cortex-observation-id",
    "cortex-snapshot",
    "cortex-checkpoint",
];

/// Most entries accepted by [`named_root`].
pub const MAX_NAMED_ROOTS: usize = 65_536;

/// Roots of all tiers at one epoch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Snapshot epoch this checkpoint belongs to.
    pub epoch: u64,
    /// Snapshot root of the promoted pathway graph.
    pub graph_root: Hash32,
    /// Merkle root over the heads of all segment chains, ascending.
    pub chains_root: Hash32,
    /// Merkle root over vector collection `tree_root`s, ascending by path.
    pub vectors_root: Hash32,
}

impl Checkpoint {
    /// Domain `cortex-checkpoint`; this is the value placed in
    /// `NamespaceHead::cortex_root`.
    pub fn root(&self) -> Hash32 {
        let mut c = Canonical::new("cortex-checkpoint");
        c.u64(self.epoch)
            .fixed32(self.graph_root.as_bytes())
            .fixed32(self.chains_root.as_bytes())
            .fixed32(self.vectors_root.as_bytes());
        Hash32::digest("cortex-checkpoint", &c.finish())
    }
}

/// Merkle root over `(name, hash)` pairs in ascending name order, with the
/// name bound into each leaf. Used for `chains_root` (name = chain id) and
/// `vectors_root` (name = collection path). An empty map has the Merkle
/// empty root. Fails closed above [`MAX_NAMED_ROOTS`] entries.
///
/// SECURITY: `domain` must be a short label unique to the use (for example
/// `cortex-chains`); it is rejected when empty, longer than 64 bytes, or equal
/// to a domain this crate already uses for another structure, so a named leaf
/// can never be built to equal a graph, chain or batch hash.
pub fn named_root(domain: &str, items: &BTreeMap<String, Hash32>) -> Result<Hash32> {
    if domain.is_empty() || domain.len() > 64 || RESERVED_DOMAINS.contains(&domain) {
        return Err(CortexError::Rejected("invalid or reserved domain"));
    }
    if items.len() > MAX_NAMED_ROOTS {
        return Err(CortexError::LimitExceeded("too many named roots"));
    }
    let leaves: Vec<Hash32> = items
        .iter()
        .map(|(name, hash)| {
            let mut c = Canonical::new(domain);
            c.str(name).fixed32(hash.as_bytes());
            Hash32::digest(domain, &c.finish())
        })
        .collect();
    Ok(merkle::root(&leaves))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> Hash32 {
        Hash32::digest("t", &[n])
    }

    #[test]
    fn root_changes_with_every_field() {
        let base = Checkpoint {
            epoch: 1,
            graph_root: h(1),
            chains_root: h(2),
            vectors_root: h(3),
        };
        let r = base.root();
        assert_eq!(r, base.clone().root());
        let mut c = base.clone();
        c.epoch = 2;
        assert_ne!(c.root(), r);
        let mut c = base.clone();
        c.graph_root = h(9);
        assert_ne!(c.root(), r);
        let mut c = base.clone();
        c.chains_root = h(9);
        assert_ne!(c.root(), r);
        let mut c = base;
        c.vectors_root = h(9);
        assert_ne!(c.root(), r);
    }

    #[test]
    fn named_root_rejects_reserved_and_bad_domains() {
        let m = BTreeMap::new();
        for d in ["", "cortex-edge", "cortex-link", "cortex-checkpoint"] {
            assert!(named_root(d, &m).is_err(), "{d}");
        }
        assert!(named_root(&"d".repeat(65), &m).is_err());
        assert!(named_root("cortex-chains", &m).is_ok());
    }

    #[test]
    fn named_root_binds_names_and_values() {
        let mut m = BTreeMap::new();
        m.insert("a".to_string(), h(1));
        m.insert("b".to_string(), h(2));
        let r = named_root("cortex-chains", &m).unwrap();
        let mut m2 = m.clone();
        m2.insert("b".to_string(), h(3));
        assert_ne!(named_root("cortex-chains", &m2).unwrap(), r);
        let mut m3 = BTreeMap::new();
        m3.insert("a".to_string(), h(2));
        m3.insert("b".to_string(), h(1));
        assert_ne!(named_root("cortex-chains", &m3).unwrap(), r);
        assert_ne!(named_root("cortex-vectors", &m).unwrap(), r);
    }
}
