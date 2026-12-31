//! What the council remembers between turns, and how outcomes correct it.
//!
//! Two signals, deliberately unequal. Peers agreeing with each other is weak
//! evidence (small models can be wrong together), so it moves reputation a
//! little. What happened after the answer is strong evidence and moves it
//! four times as much. Nothing here changes membership, permissions or
//! configuration: the council can only re-weigh members it was already given.

use crate::ternary::{TernaryLayer, Trits};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The gate unit that answers "should the upper council look at this?".
pub const ESCALATE_UNIT: &str = "escalate";
const PEER_POINTS: u32 = 1;
const OUTCOME_POINTS: u32 = 4;
/// Above this many points both sides are halved, so recent behaviour counts.
const HISTORY_CAP: u32 = 200;
const MAX_MEMBERS: usize = 512;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub good: u32,
    pub bad: u32,
}

impl Record {
    fn add(&mut self, good: bool, points: u32) {
        if good {
            self.good = self.good.saturating_add(points);
        } else {
            self.bad = self.bad.saturating_add(points);
        }
        if self.good.saturating_add(self.bad) > HISTORY_CAP {
            self.good /= 2;
            self.bad /= 2;
        }
    }

    /// Ballot weight in 500..=1500 per mille; 1000 with no history. The range
    /// is narrow on purpose: no member can outvote two others.
    pub fn weight_milli(&self) -> u32 {
        let total = u64::from(self.good) + u64::from(self.bad) + 8;
        500 + u32::try_from((u64::from(self.good) + 4) * 1_000 / total).unwrap_or(500)
    }
}

/// What a finished deliberation needs to learn from a later outcome.
#[derive(Debug, Clone)]
pub struct Trace {
    pub input: Trits,
    /// Key of the member whose proposal was returned; `None` when the answer
    /// was synthesized from several.
    pub author: Option<String>,
    pub escalated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Learned {
    pub gate: TernaryLayer,
    members: BTreeMap<String, Record>,
}

impl Learned {
    pub fn record(&self, member: &str) -> Record {
        self.members.get(member).copied().unwrap_or_default()
    }

    pub fn members(&self) -> impl Iterator<Item = (&String, &Record)> {
        self.members.iter()
    }

    fn observe(&mut self, member: &str, good: bool, points: u32) {
        if !self.members.contains_key(member) && self.members.len() >= MAX_MEMBERS {
            return;
        }
        self.members
            .entry(member.to_string())
            .or_default()
            .add(good, points);
    }

    /// Seating preference for `member` on this input.
    pub fn standing(&self, member: &str, input: &Trits) -> i64 {
        i64::from(self.record(member).weight_milli())
            + i64::from(self.gate.score(member, input).clamp(-64, 64)) * 8
    }

    /// The gate's opinion that this input needs the upper council. It takes
    /// something in the input itself: failures elsewhere say nothing about it.
    pub fn wants_escalation(&self, input: &Trits) -> bool {
        let score = self.gate.score(ESCALATE_UNIT, input);
        score > 0 && score > self.gate.bias(ESCALATE_UNIT)
    }

    /// Peer review ranked `winner` first and `loser` last.
    pub fn peer_verdict(&mut self, winner: &str, loser: Option<&str>) {
        self.observe(winner, true, PEER_POINTS);
        if let Some(loser) = loser.filter(|l| *l != winner) {
            self.observe(loser, false, PEER_POINTS);
        }
    }

    /// The upper council was consulted: was it needed?
    pub fn escalation_taught(&mut self, input: &Trits, was_needed: bool) {
        self.gate.train(ESCALATE_UNIT, input, was_needed);
    }

    /// The answer helped or hurt.
    pub fn outcome(&mut self, trace: &Trace, helped: bool) {
        if let Some(author) = &trace.author {
            self.observe(author, helped, OUTCOME_POINTS);
            self.gate.train(author, &trace.input, helped);
        }
        // A bad answer the base settled alone should have gone up; a good one
        // shows it did not need to.
        if !trace.escalated {
            self.gate.train(ESCALATE_UNIT, &trace.input, !helped);
        }
    }

    /// Check bounds on deserialized state. False means: do not use it.
    pub fn restore(&mut self) -> bool {
        self.members.len() <= MAX_MEMBERS && self.gate.restore()
    }
}
