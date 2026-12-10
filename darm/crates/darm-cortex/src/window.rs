//! Tier 0: bounded sliding window (a linked list in spirit: oldest out first).
//! The scribe drains what leaves it.

use crate::error::{CortexError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowItem {
    pub at_ms: u64,
    pub tokens: u32,
    pub text: String,
}

#[derive(Debug)]
pub struct WorkingWindow {
    capacity_tokens: u32,
}

impl WorkingWindow {
    pub const MAX_CAPACITY_TOKENS: u32 = 200_000;

    pub fn new(capacity_tokens: u32) -> Self {
        Self {
            capacity_tokens: capacity_tokens.clamp(1, Self::MAX_CAPACITY_TOKENS),
        }
    }

    pub fn capacity_tokens(&self) -> u32 {
        self.capacity_tokens
    }

    /// Push an item; returns the items evicted to stay within capacity,
    /// oldest first. Nothing is dropped silently: the caller must archive them.
    pub fn push(&mut self, _item: WindowItem) -> Result<Vec<WindowItem>> {
        Err(CortexError::Unimplemented("WorkingWindow::push"))
    }
}
