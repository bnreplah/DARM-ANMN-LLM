use crate::error::{OrchError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub max_llm_calls: u32,
    pub max_tool_calls: u32,
    pub max_prompt_tokens: u64,
    pub max_completion_tokens: u64,
    pub max_ctx_bytes_written: u64,
    pub max_wall_ms: u64,
    pub max_tasks: u32,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            max_llm_calls: 32,
            max_tool_calls: 64,
            max_prompt_tokens: 200_000,
            max_completion_tokens: 50_000,
            max_ctx_bytes_written: 8 * 1024 * 1024,
            max_wall_ms: 600_000,
            max_tasks: 64,
        }
    }
}

impl Budget {
    pub const HARD: Budget = Budget {
        max_llm_calls: 256,
        max_tool_calls: 512,
        max_prompt_tokens: 4_000_000,
        max_completion_tokens: 1_000_000,
        max_ctx_bytes_written: 64 * 1024 * 1024,
        max_wall_ms: 3_600_000,
        max_tasks: 64,
    };

    /// Every field limited to `ceiling` (and the hard ceiling).
    #[must_use]
    pub fn clamped(self, ceiling: &Budget) -> Budget {
        let h = Self::HARD;
        Budget {
            max_llm_calls: self
                .max_llm_calls
                .min(ceiling.max_llm_calls)
                .min(h.max_llm_calls),
            max_tool_calls: self
                .max_tool_calls
                .min(ceiling.max_tool_calls)
                .min(h.max_tool_calls),
            max_prompt_tokens: self
                .max_prompt_tokens
                .min(ceiling.max_prompt_tokens)
                .min(h.max_prompt_tokens),
            max_completion_tokens: self
                .max_completion_tokens
                .min(ceiling.max_completion_tokens)
                .min(h.max_completion_tokens),
            max_ctx_bytes_written: self
                .max_ctx_bytes_written
                .min(ceiling.max_ctx_bytes_written)
                .min(h.max_ctx_bytes_written),
            max_wall_ms: self.max_wall_ms.min(ceiling.max_wall_ms).min(h.max_wall_ms),
            max_tasks: self.max_tasks.min(ceiling.max_tasks).min(h.max_tasks),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Cost {
    pub llm_calls: u32,
    pub tool_calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub ctx_bytes: u64,
}

pub type Usage = Cost;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation(pub Cost);

/// Reserve-then-settle accounting; fails closed before an effect is emitted.
#[derive(Debug, Clone)]
pub struct Ledger {
    budget: Budget,
    started_ms: u64,
    used: Cost,
}

impl Ledger {
    pub fn new(budget: Budget, started_ms: u64) -> Self {
        Self {
            budget,
            started_ms,
            used: Cost::default(),
        }
    }

    pub fn reserve(&mut self, _cost: &Cost, _now_ms: u64) -> Result<Reservation> {
        let _ = (&self.budget, self.started_ms);
        Err(OrchError::Unimplemented("Ledger::reserve"))
    }

    pub fn settle(&mut self, _r: Reservation, _actual: &Cost) {}

    pub fn refund(&mut self, _r: Reservation) {}

    pub fn usage(&self) -> Usage {
        self.used
    }
}
