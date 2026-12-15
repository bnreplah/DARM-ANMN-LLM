#![allow(dead_code)]
//! Shared helpers: deterministic scripts from a hash counter (no RNG, no clock).

use darm_core::{Hash32, NodeId, NodeIdentity};
use darm_cortex::{
    AbuseLimits, Cause, Cortex, EdgeKey, GraphNode, LearnParams, NodeKind, Observation,
    ReputationView,
};
use std::collections::BTreeMap;

pub struct Rep {
    pub default: u16,
    pub map: BTreeMap<NodeId, u16>,
}

impl Rep {
    pub fn all(v: u16) -> Self {
        Self {
            default: v,
            map: BTreeMap::new(),
        }
    }
}

impl ReputationView for Rep {
    fn reputation_milli(&self, node: &NodeId) -> u16 {
        self.map.get(node).copied().unwrap_or(self.default)
    }
}

pub fn identity(n: u8) -> NodeIdentity {
    NodeIdentity::from_secret_bytes(&[n.wrapping_add(1); 32])
}

pub fn gnode(n: u32) -> GraphNode {
    GraphNode {
        kind: NodeKind::Segment,
        id: Hash32::digest("test-node", &n.to_be_bytes()),
    }
}

pub fn edge(a: u32, b: u32) -> EdgeKey {
    EdgeKey::new(gnode(a), gnode(b)).expect("distinct nodes")
}

pub fn cause(n: u32) -> Cause {
    match n % 3 {
        0 => Cause::CoRetrieved,
        1 => Cause::CoCited,
        _ => Cause::PositiveOutcome,
    }
}

/// Deterministic stream of values from a hash counter.
pub struct Script {
    state: Hash32,
}

impl Script {
    pub fn new(seed: &str) -> Self {
        Self {
            state: Hash32::digest("script", seed.as_bytes()),
        }
    }

    pub fn next_u32(&mut self) -> u32 {
        self.state = Hash32::digest("script-step", self.state.as_bytes());
        let b = self.state.as_bytes();
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    }

    pub fn event(&mut self, nodes: u32) -> (EdgeKey, Cause) {
        let x = self.next_u32();
        let a = x % nodes;
        let b = (a + 1 + (x >> 8) % (nodes - 1)) % nodes;
        (edge(a, b), cause(x >> 16))
    }
}

pub fn obs(author: NodeId, e: EdgeKey, c: Cause) -> Observation {
    Observation {
        edge: e,
        cause: c,
        author,
    }
}

pub fn cortex(local: NodeId) -> Cortex {
    Cortex::try_new(local, LearnParams::default(), AbuseLimits::default()).expect("params")
}

pub fn empty_root() -> Hash32 {
    darm_core::merkle::root(&[])
}
