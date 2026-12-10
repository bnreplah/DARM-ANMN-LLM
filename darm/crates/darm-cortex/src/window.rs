//! Tier 0: bounded sliding window (oldest out first). The scribe drains what
//! leaves it.
//!
//! Threat model: items are produced by the local session; text is still
//! bounded so a single huge item, or many large ones, cannot exhaust memory.
//!
//! Security contract: single-owner, not internally synchronised (wrap in a
//! `Mutex` to share). Bounds: tokens ([`WorkingWindow::MAX_CAPACITY_TOKENS`]),
//! one item's bytes ([`WorkingWindow::MAX_ITEM_BYTES`]), item count
//! ([`WorkingWindow::MAX_ITEMS`]) and total retained bytes
//! ([`WorkingWindow::MAX_TOTAL_BYTES`]). It never drops an item silently, never
//! reads a clock, never panics.

use crate::error::{CortexError, Result};
use std::collections::VecDeque;

/// One entry in the working window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowItem {
    /// Caller-supplied timestamp (never compared or trusted here).
    pub at_ms: u64,
    /// Caller-counted tokens; only used for the capacity bound.
    pub tokens: u32,
    /// Item text, at most [`WorkingWindow::MAX_ITEM_BYTES`] bytes.
    pub text: String,
}

/// Tier 0: bounded sliding window; oldest items leave first.
#[derive(Debug)]
pub struct WorkingWindow {
    capacity_tokens: u32,
    used_tokens: u64,
    used_bytes: usize,
    items: VecDeque<WindowItem>,
}

impl WorkingWindow {
    /// Ceiling for the token capacity requested in [`WorkingWindow::new`].
    pub const MAX_CAPACITY_TOKENS: u32 = 200_000;
    /// Maximum bytes of text in one item.
    pub const MAX_ITEM_BYTES: usize = 1 << 20;
    /// Maximum items held at once (zero-token items cannot grow the list).
    pub const MAX_ITEMS: usize = 100_000;
    /// Maximum total text bytes retained (64 MiB). Without this the item and
    /// count bounds alone would allow 100 GiB.
    pub const MAX_TOTAL_BYTES: usize = 64 << 20;

    /// Create a window; `capacity_tokens` is clamped to
    /// `1..=MAX_CAPACITY_TOKENS`.
    pub fn new(capacity_tokens: u32) -> Self {
        Self {
            capacity_tokens: capacity_tokens.clamp(1, Self::MAX_CAPACITY_TOKENS),
            used_tokens: 0,
            used_bytes: 0,
            items: VecDeque::new(),
        }
    }

    /// Effective (clamped) token capacity.
    pub fn capacity_tokens(&self) -> u32 {
        self.capacity_tokens
    }

    /// Tokens currently held.
    pub fn used_tokens(&self) -> u64 {
        self.used_tokens
    }

    /// Text bytes currently held (always `<= MAX_TOTAL_BYTES`).
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// Number of items held.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when no item is held.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Items currently in the window, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &WindowItem> {
        self.items.iter()
    }

    /// Push an item; returns the items evicted to stay within capacity,
    /// oldest first. Nothing is dropped silently: the caller must archive
    /// them. An item larger than the whole window evicts everything older and
    /// is itself returned (it can never fit).
    pub fn push(&mut self, item: WindowItem) -> Result<Vec<WindowItem>> {
        if item.text.len() > Self::MAX_ITEM_BYTES {
            return Err(CortexError::LimitExceeded("window item too large"));
        }
        let mut evicted = Vec::new();
        if item.tokens > self.capacity_tokens {
            evicted.extend(self.items.drain(..));
            self.used_tokens = 0;
            self.used_bytes = 0;
            evicted.push(item);
            return Ok(evicted);
        }
        // SECURITY: the byte bound is enforced by eviction, like the token
        // bound, so memory stays under MAX_TOTAL_BYTES whatever the item mix.
        while self
            .used_tokens
            .saturating_add(u64::from(item.tokens))
            > u64::from(self.capacity_tokens)
            || self.items.len() >= Self::MAX_ITEMS
            || self.used_bytes.saturating_add(item.text.len()) > Self::MAX_TOTAL_BYTES
        {
            let Some(old) = self.items.pop_front() else {
                break;
            };
            self.used_tokens = self.used_tokens.saturating_sub(u64::from(old.tokens));
            self.used_bytes = self.used_bytes.saturating_sub(old.text.len());
            evicted.push(old);
        }
        self.used_tokens = self.used_tokens.saturating_add(u64::from(item.tokens));
        self.used_bytes = self.used_bytes.saturating_add(item.text.len());
        self.items.push_back(item);
        Ok(evicted)
    }

    /// Remove and return everything, oldest first (end of session).
    pub fn drain_all(&mut self) -> Vec<WindowItem> {
        self.used_tokens = 0;
        self.used_bytes = 0;
        self.items.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(t: u32, at: u64) -> WindowItem {
        WindowItem {
            at_ms: at,
            tokens: t,
            text: format!("i{at}"),
        }
    }

    #[test]
    fn evicts_oldest_first_and_never_loses_items() {
        let mut w = WorkingWindow::new(10);
        assert!(w.push(item(4, 1)).unwrap().is_empty());
        assert!(w.push(item(4, 2)).unwrap().is_empty());
        let ev = w.push(item(4, 3)).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].at_ms, 1);
        assert_eq!(w.used_tokens(), 8);
        let ev = w.push(item(10, 4)).unwrap();
        assert_eq!(ev.iter().map(|i| i.at_ms).collect::<Vec<_>>(), vec![2, 3]);
        assert_eq!(w.used_tokens(), 10);
    }

    #[test]
    fn oversized_item_is_returned_not_kept() {
        let mut w = WorkingWindow::new(5);
        w.push(item(2, 1)).unwrap();
        let ev = w.push(item(6, 2)).unwrap();
        assert_eq!(ev.len(), 2);
        assert!(w.is_empty());
        assert_eq!(w.used_tokens(), 0);
    }

    #[test]
    fn total_bytes_are_bounded_by_eviction() {
        // 100 000 zero-token items of 1 MiB would be 100 GiB without the bound.
        let mut w = WorkingWindow::new(5);
        let text = "x".repeat(WorkingWindow::MAX_ITEM_BYTES);
        let mut evicted = 0usize;
        for i in 0..200u64 {
            let ev = w
                .push(WindowItem {
                    at_ms: i,
                    tokens: 0,
                    text: text.clone(),
                })
                .unwrap();
            evicted += ev.len();
            assert!(w.used_bytes() <= WorkingWindow::MAX_TOTAL_BYTES);
        }
        assert_eq!(w.len(), WorkingWindow::MAX_TOTAL_BYTES / text.len());
        assert_eq!(evicted + w.len(), 200);
        let all = w.drain_all();
        assert_eq!(all.first().map(|i| i.at_ms), Some(200 - all.len() as u64));
        assert_eq!(w.used_bytes(), 0);
    }

    #[test]
    fn bounds_enforced() {
        let mut w = WorkingWindow::new(u32::MAX);
        assert_eq!(w.capacity_tokens(), WorkingWindow::MAX_CAPACITY_TOKENS);
        let big = WindowItem {
            at_ms: 0,
            tokens: 1,
            text: "x".repeat(WorkingWindow::MAX_ITEM_BYTES + 1),
        };
        assert_eq!(
            w.push(big),
            Err(CortexError::LimitExceeded("window item too large"))
        );
        let mut z = WorkingWindow::new(5);
        for i in 0..(WorkingWindow::MAX_ITEMS as u64 + 10) {
            z.push(item(0, i)).unwrap();
        }
        assert_eq!(z.len(), WorkingWindow::MAX_ITEMS);
        assert_eq!(z.drain_all().len(), WorkingWindow::MAX_ITEMS);
        assert!(z.is_empty());
    }
}
