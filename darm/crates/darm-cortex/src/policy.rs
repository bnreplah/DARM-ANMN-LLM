//! Anti-poisoning and learning parameters. Every number is bounded; nothing
//! here can be raised past its hard ceiling by configuration.
//!
//! Threat model: parameters come from operator configuration (trusted but
//! fallible). `validate` fails closed on anything outside the ceilings, so a
//! typo cannot switch a cap off.
//!
//! Security contract: [`validate`] is the single gate; `Cortex::try_new` calls
//! it, and `Cortex::new` stays fail-closed (every mutator rejects) when it
//! fails. Nothing here reads input from the network.

use crate::error::{CortexError, Result};
use darm_core::NodeId;

/// Hard ceiling for any per-epoch milli budget.
pub const MAX_BUDGET_MILLI: u32 = 100_000;
/// Longest decay table we will build (epochs until a contribution reaches 0).
pub const MAX_HORIZON: usize = 16_384;
/// Smallest allowed decay factor (x0.5 per epoch).
pub const MIN_DECAY_1024: u16 = 512;
/// Hard ceiling for table sizes configured through [`AbuseLimits`].
pub const MAX_TABLE_ENTRIES: usize = 16_000_000;

/// How edges are created, reinforced, decayed, pruned and promoted. Validated
/// ranges are listed on [`validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnParams {
    /// Co-retrieval count within `window_epochs` before a pathway is created.
    pub create_threshold: u16,
    /// Width, in epochs, of the creation window (`1..=256`).
    pub window_epochs: u16,
    /// Milli units added per accepted event.
    pub reinforce_milli: u32,
    /// Per-epoch multiplicative decay in 1/1024 units (e.g. 1000 = x0.977).
    pub decay_per_epoch_1024: u16,
    /// Below this the edge is pruned.
    pub prune_floor_milli: u32,
    /// At or above this for `promote_epochs` epochs an edge is promoted.
    pub promote_milli: u32,
    /// Consecutive epochs the edge must stay above `promote_milli` (`1..=256`).
    pub promote_epochs: u16,
}

impl Default for LearnParams {
    fn default() -> Self {
        Self {
            create_threshold: 3,
            window_epochs: 8,
            reinforce_milli: 100,
            decay_per_epoch_1024: 1000,
            prune_floor_milli: 20,
            promote_milli: 2_000,
            promote_epochs: 4,
        }
    }
}

/// Hard budgets against flooding and Sybils. Every value is range checked by
/// [`validate`]; none can be set to "unlimited".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbuseLimits {
    /// Per origin, per epoch, total accepted milli units.
    pub per_origin_epoch_milli: u32,
    /// Per origin, per epoch, per edge (all causes together).
    pub per_origin_edge_epoch_milli: u32,
    /// Per edge, all origins, per epoch.
    pub per_edge_epoch_milli: u32,
    /// Maximum distinct edges one origin may touch per epoch.
    pub per_origin_edges_per_epoch: u32,
    /// Reputation (0..=1000) an origin needs before its events count.
    pub min_reputation_milli: u16,
    /// Most distinct edges stored (`1..=MAX_TABLE_ENTRIES`).
    pub max_edges_total: usize,
    /// Most distinct nodes stored (`1..=MAX_TABLE_ENTRIES`), counted per shard.
    pub max_nodes_total: usize,
}

impl Default for AbuseLimits {
    fn default() -> Self {
        Self {
            per_origin_epoch_milli: 5_000,
            per_origin_edge_epoch_milli: 500,
            per_edge_epoch_milli: 2_000,
            per_origin_edges_per_epoch: 256,
            min_reputation_milli: 300,
            max_edges_total: 1_000_000,
            max_nodes_total: 500_000,
        }
    }
}

/// Supplies reputation from the existing DARM reputation system.
///
/// SECURITY: this is the reputation gate. It is trusted: a view that returns
/// high values for unknown nodes defeats it. It is called with NO crate lock
/// held, so a slow or re-entrant implementation cannot deadlock the cortex,
/// but it is called on every `observe`, `observe_signed` and `merge` with an
/// attacker-chosen node id, so it must be cheap and must not panic.
pub trait ReputationView: Send + Sync {
    /// Reputation of `node` in `0..=1000`; unknown nodes should return a low
    /// value.
    fn reputation_milli(&self, node: &NodeId) -> u16;
}

fn ensure(ok: bool, what: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(CortexError::Rejected(what))
    }
}

/// Check every parameter against its range. Fails closed; never panics.
///
/// Ranges: `create_threshold` 1..=64, `window_epochs` and `promote_epochs`
/// 1..=256, `decay_per_epoch_1024` 512..=1023, `reinforce_milli` in
/// `1..=per_origin_edge_epoch_milli`, `prune_floor_milli < promote_milli <=
/// Weight::CAP`, budgets `1..=`[`MAX_BUDGET_MILLI`] with the per-origin-edge
/// budget not above the other two, `per_origin_edges_per_epoch` 1..=4096,
/// `min_reputation_milli <= 1000`, table caps `1..=`[`MAX_TABLE_ENTRIES`].
pub fn validate(learn: &LearnParams, abuse: &AbuseLimits) -> Result<()> {
    ensure(
        (1..=64).contains(&learn.create_threshold),
        "create_threshold out of 1..=64",
    )?;
    ensure(
        (1..=256).contains(&learn.window_epochs),
        "window_epochs out of 1..=256",
    )?;
    ensure(
        (1..=256).contains(&learn.promote_epochs),
        "promote_epochs out of 1..=256",
    )?;
    ensure(
        (MIN_DECAY_1024..1024).contains(&learn.decay_per_epoch_1024),
        "decay_per_epoch_1024 out of 512..=1023",
    )?;
    ensure(
        learn.reinforce_milli >= 1 && learn.reinforce_milli <= abuse.per_origin_edge_epoch_milli,
        "reinforce_milli must be in 1..=per_origin_edge_epoch_milli",
    )?;
    ensure(
        learn.prune_floor_milli < learn.promote_milli,
        "prune_floor_milli must be below promote_milli",
    )?;
    ensure(
        learn.promote_milli <= crate::delta::Weight::CAP,
        "promote_milli above the weight cap",
    )?;
    validate_abuse(abuse)
}

fn validate_abuse(abuse: &AbuseLimits) -> Result<()> {
    let b = [
        abuse.per_origin_epoch_milli,
        abuse.per_origin_edge_epoch_milli,
        abuse.per_edge_epoch_milli,
    ];
    ensure(
        b.iter().all(|v| (1..=MAX_BUDGET_MILLI).contains(v)),
        "per-epoch budgets must be in 1..=100000",
    )?;
    ensure(
        abuse.per_origin_edge_epoch_milli <= abuse.per_origin_epoch_milli
            && abuse.per_origin_edge_epoch_milli <= abuse.per_edge_epoch_milli,
        "per-origin-edge budget must not exceed the origin or edge budget",
    )?;
    ensure(
        (1..=4096).contains(&abuse.per_origin_edges_per_epoch),
        "per_origin_edges_per_epoch out of 1..=4096",
    )?;
    ensure(
        abuse.min_reputation_milli <= 1000,
        "min_reputation_milli above 1000",
    )?;
    ensure(
        (1..=MAX_TABLE_ENTRIES).contains(&abuse.max_edges_total)
            && (1..=MAX_TABLE_ENTRIES).contains(&abuse.max_nodes_total),
        "table caps out of range",
    )
}

/// Decay factors in Q32 fixed point: `table[k]` is the factor applied to a
/// contribution that is `k` epochs old, computed by repeated integer
/// multiplication by `decay/1024` (floor). The table ends at the first `k`
/// where `max_total * factor` rounds to zero, so its length is the horizon:
/// anything older contributes exactly 0 and may be dropped.
///
/// Bounded: at most [`MAX_HORIZON`] entries (128 KiB); errors beyond that.
/// All arithmetic is saturating, so no `max_total` can overflow it.
pub fn decay_table(decay_per_epoch_1024: u16, max_total: u32) -> Result<Vec<u64>> {
    ensure(
        (MIN_DECAY_1024..1024).contains(&decay_per_epoch_1024),
        "decay_per_epoch_1024 out of 512..=1023",
    )?;
    let mut table = Vec::new();
    let mut f: u64 = 1u64 << 32;
    while u64::from(max_total).saturating_mul(f) >> 32 > 0 {
        if table.len() >= MAX_HORIZON {
            return Err(CortexError::Rejected("decay horizon too long"));
        }
        table.push(f);
        f = f.saturating_mul(u64::from(decay_per_epoch_1024)) >> 10;
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        assert!(validate(&LearnParams::default(), &AbuseLimits::default()).is_ok());
    }

    #[test]
    fn out_of_range_rejected() {
        let l = LearnParams {
            decay_per_epoch_1024: 1024,
            ..LearnParams::default()
        };
        assert!(validate(&l, &AbuseLimits::default()).is_err());
        let mut a = AbuseLimits {
            per_edge_epoch_milli: 0,
            ..AbuseLimits::default()
        };
        assert!(validate(&LearnParams::default(), &a).is_err());
        a = AbuseLimits::default();
        a.per_origin_edge_epoch_milli = a.per_origin_epoch_milli + 1;
        assert!(validate(&LearnParams::default(), &a).is_err());
        a = AbuseLimits::default();
        a.max_edges_total = usize::MAX;
        assert!(validate(&LearnParams::default(), &a).is_err());
    }

    #[test]
    fn decay_table_is_strictly_decreasing_and_ends() {
        let t = decay_table(1000, 2_000).unwrap();
        assert_eq!(t[0], 1u64 << 32);
        assert!(t.windows(2).all(|w| w[0] > w[1]));
        let last = *t.last().unwrap();
        assert!((u64::from(2_000u32) * last) >> 32 > 0);
        assert!(decay_table(1023, 100_000).unwrap().len() <= MAX_HORIZON);
        assert!(decay_table(1024, 10).is_err());
    }
}
