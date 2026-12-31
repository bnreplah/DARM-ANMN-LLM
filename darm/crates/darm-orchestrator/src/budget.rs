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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cost {
    pub llm_calls: u32,
    pub tool_calls: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub ctx_bytes: u64,
}

impl Cost {
    /// Component-wise checked sum; `None` on overflow.
    fn checked_add(&self, other: &Cost) -> Option<Cost> {
        Some(Cost {
            llm_calls: self.llm_calls.checked_add(other.llm_calls)?,
            tool_calls: self.tool_calls.checked_add(other.tool_calls)?,
            prompt_tokens: self.prompt_tokens.checked_add(other.prompt_tokens)?,
            completion_tokens: self
                .completion_tokens
                .checked_add(other.completion_tokens)?,
            ctx_bytes: self.ctx_bytes.checked_add(other.ctx_bytes)?,
        })
    }

    fn saturating_sub(&self, other: &Cost) -> Cost {
        Cost {
            llm_calls: self.llm_calls.saturating_sub(other.llm_calls),
            tool_calls: self.tool_calls.saturating_sub(other.tool_calls),
            prompt_tokens: self.prompt_tokens.saturating_sub(other.prompt_tokens),
            completion_tokens: self
                .completion_tokens
                .saturating_sub(other.completion_tokens),
            ctx_bytes: self.ctx_bytes.saturating_sub(other.ctx_bytes),
        }
    }

    fn saturating_add(&self, other: &Cost) -> Cost {
        Cost {
            llm_calls: self.llm_calls.saturating_add(other.llm_calls),
            tool_calls: self.tool_calls.saturating_add(other.tool_calls),
            prompt_tokens: self.prompt_tokens.saturating_add(other.prompt_tokens),
            completion_tokens: self
                .completion_tokens
                .saturating_add(other.completion_tokens),
            ctx_bytes: self.ctx_bytes.saturating_add(other.ctx_bytes),
        }
    }

    /// The first dimension of `self` that exceeds `budget`, if any.
    fn exceeds(&self, budget: &Budget) -> Option<&'static str> {
        if self.llm_calls > budget.max_llm_calls {
            Some("llm calls")
        } else if self.tool_calls > budget.max_tool_calls {
            Some("tool calls")
        } else if self.prompt_tokens > budget.max_prompt_tokens {
            Some("prompt tokens")
        } else if self.completion_tokens > budget.max_completion_tokens {
            Some("completion tokens")
        } else if self.ctx_bytes > budget.max_ctx_bytes_written {
            Some("context bytes")
        } else {
            None
        }
    }
}

pub type Usage = Cost;

/// Proof that a worst-case cost was set aside; settle or refund it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation(pub Cost);

/// Reserve-then-settle accounting; fails closed before an effect is emitted.
///
/// Threat model: costs come from plan data and from effect results (both
/// untrusted). All arithmetic is checked; overflow counts as exhaustion.
#[derive(Debug, Clone)]
pub struct Ledger {
    budget: Budget,
    started_ms: u64,
    used: Cost,
    reserved: Cost,
}

impl Ledger {
    pub fn new(budget: Budget, started_ms: u64) -> Self {
        Self {
            budget,
            started_ms,
            used: Cost::default(),
            reserved: Cost::default(),
        }
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Whether `cost` would fit right now (no state change).
    pub fn check(&self, cost: &Cost, now_ms: u64) -> Result<()> {
        if now_ms.saturating_sub(self.started_ms) > self.budget.max_wall_ms {
            return Err(OrchError::BudgetExceeded("wall time"));
        }
        let total = self
            .used
            .checked_add(&self.reserved)
            .and_then(|t| t.checked_add(cost))
            .ok_or(OrchError::BudgetExceeded("overflow"))?;
        match total.exceeds(&self.budget) {
            Some(what) => Err(OrchError::BudgetExceeded(what)),
            None => Ok(()),
        }
    }

    /// Set aside the worst-case `cost`; `BudgetExceeded` leaves the ledger
    /// untouched.
    pub fn reserve(&mut self, cost: &Cost, now_ms: u64) -> Result<Reservation> {
        self.check(cost, now_ms)?;
        self.reserved = self.reserved.saturating_add(cost);
        Ok(Reservation(*cost))
    }

    /// Replace the reservation by the actual cost. The actual cost is always
    /// recorded, even above the reservation, so the next `reserve` fails
    /// closed instead of the overrun being forgotten.
    pub fn settle(&mut self, r: Reservation, actual: &Cost) {
        self.reserved = self.reserved.saturating_sub(&r.0);
        self.used = self.used.saturating_add(actual);
    }

    /// Release a reservation without charging.
    pub fn refund(&mut self, r: Reservation) {
        self.reserved = self.reserved.saturating_sub(&r.0);
    }

    /// What was actually spent beyond the budget, if anything.
    pub(crate) fn overrun(&self) -> Option<&'static str> {
        self.used.exceeds(&self.budget)
    }

    pub fn usage(&self) -> Usage {
        self.used
    }

    pub fn reserved(&self) -> Cost {
        self.reserved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> Budget {
        Budget {
            max_llm_calls: 2,
            max_tool_calls: 1,
            max_prompt_tokens: 100,
            max_completion_tokens: 100,
            max_ctx_bytes_written: 1000,
            max_wall_ms: 1000,
            max_tasks: 4,
        }
    }

    fn llm(n: u32, tokens: u64) -> Cost {
        Cost {
            llm_calls: n,
            prompt_tokens: tokens,
            ..Cost::default()
        }
    }

    #[test]
    fn reserve_fails_closed_and_leaves_state_untouched() {
        let mut ledger = Ledger::new(tiny(), 0);
        let first = ledger.reserve(&llm(1, 60), 0).unwrap();
        assert_eq!(
            ledger.reserve(&llm(1, 60), 0),
            Err(OrchError::BudgetExceeded("prompt tokens"))
        );
        assert_eq!(ledger.reserved(), llm(1, 60));
        ledger.refund(first);
        assert_eq!(ledger.reserved(), Cost::default());
        assert!(ledger.reserve(&llm(1, 60), 0).is_ok());
    }

    #[test]
    fn dimensions_each_enforced() {
        let mut ledger = Ledger::new(tiny(), 0);
        assert!(ledger.reserve(&llm(3, 1), 0).is_err());
        let tools = Cost {
            tool_calls: 2,
            ..Cost::default()
        };
        assert!(ledger.reserve(&tools, 0).is_err());
        let bytes = Cost {
            ctx_bytes: 1001,
            ..Cost::default()
        };
        assert!(ledger.reserve(&bytes, 0).is_err());
    }

    #[test]
    fn wall_clock_expiry_fails_closed() {
        let mut ledger = Ledger::new(tiny(), 100);
        assert!(ledger.reserve(&Cost::default(), 1100).is_ok());
        assert_eq!(
            ledger.reserve(&Cost::default(), 1101),
            Err(OrchError::BudgetExceeded("wall time"))
        );
    }

    #[test]
    fn settle_records_actual_even_when_it_overruns() {
        let mut ledger = Ledger::new(tiny(), 0);
        let r = ledger.reserve(&llm(1, 50), 0).unwrap();
        ledger.settle(r, &llm(1, 90));
        assert_eq!(ledger.usage(), llm(1, 90));
        assert_eq!(ledger.reserved(), Cost::default());
        assert!(ledger.reserve(&llm(1, 20), 0).is_err());
    }

    #[test]
    fn overflow_is_exhaustion_not_panic() {
        let mut ledger = Ledger::new(Budget::HARD, 0);
        let huge = Cost {
            prompt_tokens: u64::MAX,
            ..Cost::default()
        };
        assert!(ledger.reserve(&huge, 0).is_err());
        ledger.settle(Reservation(huge), &huge);
        let more = Cost {
            prompt_tokens: 1,
            ..Cost::default()
        };
        assert!(ledger.reserve(&more, 0).is_err());
    }

    #[test]
    fn clamped_never_exceeds_ceiling_or_hard() {
        let wide = Budget {
            max_llm_calls: u32::MAX,
            max_tool_calls: u32::MAX,
            max_prompt_tokens: u64::MAX,
            max_completion_tokens: u64::MAX,
            max_ctx_bytes_written: u64::MAX,
            max_wall_ms: u64::MAX,
            max_tasks: u32::MAX,
        };
        assert_eq!(wide.clamped(&Budget::default()), Budget::default());
        assert_eq!(wide.clamped(&wide), Budget::HARD);
    }
}
