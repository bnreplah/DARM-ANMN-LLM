//! Tier 1: append-only hash-chained segment logs (per agent or session).
//! Each link commits to the previous link and to the content-addressed blob.

use crate::error::{CortexError, Result};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainLink {
    pub prev: Hash32,
    pub seq: u64,
    /// Segment id (darm-context catalog) this link records.
    pub segment: Hash32,
    /// Territory blob the segment points into.
    pub blob: Hash32,
    pub at_ms: u64,
}

impl ChainLink {
    /// Domain `cortex-link`; covers `prev`, so edits break the chain.
    pub fn hash(&self) -> Hash32 {
        Hash32::ZERO
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SegmentChain {
    head: Hash32,
    len: u64,
}

impl SegmentChain {
    pub fn head(&self) -> Hash32 {
        self.head
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn append(&mut self, _segment: Hash32, _blob: Hash32, _at_ms: u64) -> Result<ChainLink> {
        Err(CortexError::Unimplemented("SegmentChain::append"))
    }

    /// Verify links form an unbroken chain from `Hash32::ZERO`; returns the head.
    pub fn verify(_links: &[ChainLink]) -> Result<Hash32> {
        Err(CortexError::Unimplemented("SegmentChain::verify"))
    }
}
