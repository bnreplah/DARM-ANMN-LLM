//! Tier 1: append-only hash-chained segment logs (per agent or session).
//! Each link commits to the previous link and to the content-addressed blob.
//!
//! Threat model: links read from disk or a peer are hostile. `verify` bounds
//! the length, recomputes every hash and fails closed on any gap, reorder,
//! edit or time regression.

use crate::error::{CortexError, Result};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};

/// Longest chain `verify` accepts in one call.
pub const MAX_CHAIN_LINKS: usize = 16_000_000;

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
        let mut c = Canonical::new("cortex-link");
        c.fixed32(self.prev.as_bytes())
            .u64(self.seq)
            .fixed32(self.segment.as_bytes())
            .fixed32(self.blob.as_bytes())
            .u64(self.at_ms);
        Hash32::digest("cortex-link", &c.finish())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SegmentChain {
    head: Hash32,
    len: u64,
    last_at_ms: u64,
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

    /// Append a link. `at_ms` is caller-supplied (no clock is read here) and
    /// must not go backwards; the link must be persisted by the caller.
    pub fn append(&mut self, segment: Hash32, blob: Hash32, at_ms: u64) -> Result<ChainLink> {
        if at_ms < self.last_at_ms {
            return Err(CortexError::Rejected("chain time went backwards"));
        }
        let seq = self.len;
        let next_len = seq
            .checked_add(1)
            .ok_or(CortexError::LimitExceeded("chain length"))?;
        let link = ChainLink {
            prev: self.head,
            seq,
            segment,
            blob,
            at_ms,
        };
        self.head = link.hash();
        self.len = next_len;
        self.last_at_ms = at_ms;
        Ok(link)
    }

    /// Verify links form an unbroken chain from `Hash32::ZERO`; returns the head.
    /// The caller must compare the returned head with the head it trusts
    /// (anchored in a checkpoint): an edit to the final link changes the head
    /// but cannot break a later `prev`.
    pub fn verify(links: &[ChainLink]) -> Result<Hash32> {
        Self::from_links(links).map(|c| c.head)
    }

    /// Verify `links` and return a chain positioned to continue after them.
    pub fn from_links(links: &[ChainLink]) -> Result<Self> {
        if links.len() > MAX_CHAIN_LINKS {
            return Err(CortexError::LimitExceeded("chain too long"));
        }
        let mut chain = Self::default();
        for (i, link) in links.iter().enumerate() {
            let want_seq = u64::try_from(i).map_err(|_| CortexError::Verification("index"))?;
            if link.seq != want_seq {
                return Err(CortexError::Verification("link sequence"));
            }
            if link.prev != chain.head {
                return Err(CortexError::Verification("link prev"));
            }
            if link.at_ms < chain.last_at_ms {
                return Err(CortexError::Verification("link time"));
            }
            chain.head = link.hash();
            chain.len = want_seq + 1;
            chain.last_at_ms = link.at_ms;
        }
        Ok(chain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: u8) -> Hash32 {
        Hash32::digest("t", &[n])
    }

    fn build(n: u8) -> Vec<ChainLink> {
        let mut c = SegmentChain::default();
        (0..n)
            .map(|i| c.append(h(i), h(i + 100), u64::from(i)).unwrap())
            .collect()
    }

    #[test]
    fn append_then_verify_roundtrip() {
        let links = build(6);
        let mut c = SegmentChain::default();
        for i in 0..6u8 {
            c.append(h(i), h(i + 100), u64::from(i)).unwrap();
        }
        assert_eq!(SegmentChain::verify(&links).unwrap(), c.head());
        assert_eq!(SegmentChain::verify(&[]).unwrap(), Hash32::ZERO);
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn every_tamper_is_detected() {
        let good = build(5);
        let want = SegmentChain::verify(&good).unwrap();
        // Editing the LAST link breaks no later `prev`, so it is caught by
        // comparing the returned head with the anchored head.
        let caught = |t: &[ChainLink]| SegmentChain::verify(t) != Ok(want);
        for i in 0..5 {
            let mut t = good.clone();
            t[i].segment = h(200);
            assert!(caught(&t), "segment edit {i}");
            let mut t = good.clone();
            t[i].blob = h(201);
            assert!(caught(&t), "blob edit {i}");
            let mut t = good.clone();
            t[i].prev = h(202);
            assert!(caught(&t), "prev edit {i}");
            let mut t = good.clone();
            t[i].at_ms += 1;
            assert!(caught(&t), "time edit {i}");
        }
        let mut t = good.clone();
        t.swap(1, 2);
        assert!(SegmentChain::verify(&t).is_err(), "reorder");
        let mut t = good.clone();
        t.remove(2);
        assert!(SegmentChain::verify(&t).is_err(), "gap");
        let mut t = good;
        t[3].seq = 9;
        assert!(SegmentChain::verify(&t).is_err(), "seq");
    }

    #[test]
    fn time_must_not_regress() {
        let mut c = SegmentChain::default();
        c.append(h(1), h(2), 10).unwrap();
        assert!(c.append(h(3), h(4), 9).is_err());
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn resume_continues_a_verified_chain() {
        let links = build(3);
        let mut c = SegmentChain::from_links(&links).unwrap();
        let next = c.append(h(9), h(9), 50).unwrap();
        assert_eq!(next.prev, links[2].hash());
        assert_eq!(next.seq, 3);
    }
}
