//! Combining models that are weak in different ways.
//!
//! One small model is a poor judge: in tests one said yes to everything, and
//! another rejected most right answers. Each vote is still evidence, as much
//! as that model has shown it is, for this kind of question. The design
//! borrows from how nervous systems decide:
//!
//! - votes add up like excitatory and inhibitory inputs, to a threshold;
//! - the cheapest tier is asked first and higher tiers only while the
//!   evidence is inconclusive, as a reflex hands over to the cortex;
//! - weights come from experience (answers with a known truth), per kind of
//!   question, and old experience fades.
//!
//! The arithmetic is naive Bayes: each vote adds the log of how much likelier
//! that model is to say it about a right answer than a wrong one. Models are
//! not truly independent, so the threshold is a working rule, not a
//! probability of being right.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Right and wrong answers a model must have judged before its vote counts.
pub const MIN_TRIALS: u32 = 4;
/// No single vote outweighs odds of 8 to 1.
const MAX_WEIGHT: f64 = 2.079_441_541_679_835_7;
/// Above this, a record is halved so a changed model is re-learned.
const MAX_TRIALS: u32 = 200;
const MAX_MODELS: usize = 256;
/// Evidence one more doubling of validated recalls adds; see [`familiarity`].
const REHEARSAL: f64 = 0.3;
/// Records for every kind of question together.
pub const ANY: &str = "any";
const KINDS: [&str; 4] = ["math", "code", "general", ANY];

/// A coarse, deterministic kind of question: enough to tell that a model good
/// at sums may be poor at code.
pub fn kind(question: &str) -> &'static str {
    let lower = question.to_lowercase();
    let digits = lower.chars().filter(char::is_ascii_digit).count();
    let code = [
        "```", "fn ", "def ", "class ", "();", "{}", "compile", "function",
    ];
    let sums = [
        "+", "*", "=", " times ", "plus ", "minus ", "divided", "sum of",
    ];
    if code.iter().any(|c| lower.contains(c)) {
        "code"
    } else if digits > 1 && ["how many", "how much"].iter().any(|q| lower.contains(q))
        || digits > 0 && sums.iter().any(|s| lower.contains(s))
    {
        "math"
    } else {
        "general"
    }
}

/// Evidence for a stored answer from having resurfaced and passed its check
/// `recalls` times. Each repeat adds less, and all of them together at most
/// half of `threshold`: the same judges repeating themselves is weak news, and
/// asking often must not make a wrong answer true.
pub fn familiarity(recalls: u32, threshold: f64) -> f64 {
    (REHEARSAL * f64::from(recalls).ln_1p()).min(threshold / 2.0)
}

/// Evidence for an answer from how often its author has been right, per mille.
/// Never counts against it.
pub fn reputation(accuracy_milli: u32) -> f64 {
    let right = f64::from(accuracy_milli.min(999)) / 1_000.0;
    (right / (1.0 - right)).ln().max(0.0)
}

/// What one model has shown on one kind of question.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Skill {
    /// Verdicts on answers known to be right: approved, refused.
    pub right_yes: u32,
    pub right_no: u32,
    /// Verdicts on answers known to be wrong: approved, refused.
    pub wrong_yes: u32,
    pub wrong_no: u32,
    /// Its own answers: correct, given.
    pub solved: u32,
    pub asked: u32,
}

impl Skill {
    fn judged(&self) -> bool {
        self.right_yes + self.right_no >= MIN_TRIALS && self.wrong_yes + self.wrong_no >= MIN_TRIALS
    }

    /// What a yes or no from this model adds. A yes never counts against an
    /// answer and a no never for it: a contrary model is only ignored.
    fn weight(&self, approved: bool) -> f64 {
        let rate = |yes: u32, no: u32| (f64::from(yes) + 1.0) / (f64::from(yes + no) + 2.0);
        let right = rate(self.right_yes, self.right_no);
        let wrong = rate(self.wrong_yes, self.wrong_no);
        if approved {
            (right / wrong).ln().clamp(0.0, MAX_WEIGHT)
        } else {
            ((1.0 - right) / (1.0 - wrong)).ln().clamp(-MAX_WEIGHT, 0.0)
        }
    }

    fn fade(&mut self) {
        let verdicts = self.right_yes + self.right_no + self.wrong_yes + self.wrong_no;
        if verdicts <= MAX_TRIALS && self.asked <= MAX_TRIALS {
            return;
        }
        for count in [
            &mut self.right_yes,
            &mut self.right_no,
            &mut self.wrong_yes,
            &mut self.wrong_no,
            &mut self.solved,
            &mut self.asked,
        ] {
            *count /= 2;
        }
    }
}

/// One observation with a known truth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub model: String,
    pub kind: String,
    /// Whether the answer in question was right.
    pub correct: bool,
    /// The model's verdict on it; `None` when the answer was its own.
    #[serde(default)]
    pub approved: Option<bool>,
}

/// Every model's record, keyed by model family.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skills {
    pub models: BTreeMap<String, BTreeMap<String, Skill>>,
}

impl Skills {
    /// False if the trial is for an unknown kind or there is no room.
    pub fn record(&mut self, family: &str, trial: &Trial) -> bool {
        let full = self.models.len() >= MAX_MODELS && !self.models.contains_key(family);
        if full || !KINDS.contains(&trial.kind.as_str()) || family.is_empty() {
            return false;
        }
        let kinds = self.models.entry(family.to_string()).or_default();
        let mut names = vec![trial.kind.as_str()];
        if trial.kind != ANY {
            names.push(ANY);
        }
        for name in names {
            let skill = kinds.entry(name.to_string()).or_default();
            match (trial.approved, trial.correct) {
                (Some(true), true) => skill.right_yes += 1,
                (Some(false), true) => skill.right_no += 1,
                (Some(true), false) => skill.wrong_yes += 1,
                (Some(false), false) => skill.wrong_no += 1,
                (None, correct) => {
                    skill.asked += 1;
                    skill.solved += u32::from(correct);
                }
            }
            skill.fade();
        }
        true
    }

    pub fn forget(&mut self, family: &str) {
        self.models.remove(family);
    }

    /// The record to judge by: this kind if there is enough of it, else all.
    fn judge_record(&self, family: &str, kind: &str) -> Option<&Skill> {
        let kinds = self.models.get(family)?;
        kinds
            .get(kind)
            .filter(|s| s.judged())
            .or_else(|| kinds.get(ANY).filter(|s| s.judged()))
    }

    /// What this model's yes or no adds; `None` if it has not proven either
    /// way yet.
    pub fn weight(&self, family: &str, kind: &str, approved: bool) -> Option<f64> {
        self.judge_record(family, kind).map(|s| s.weight(approved))
    }

    /// How often this model's own answers were right, per mille; 500 unknown.
    pub fn accuracy_milli(&self, family: &str, kind: &str) -> u32 {
        let kinds = self.models.get(family);
        let skill = kinds.and_then(|k| {
            k.get(kind)
                .filter(|s| s.asked >= MIN_TRIALS)
                .or_else(|| k.get(ANY).filter(|s| s.asked >= MIN_TRIALS))
        });
        skill.map_or(500, |s| (s.solved + 1) * 1_000 / (s.asked + 2))
    }

    /// What this model's own record on such questions adds to its seating
    /// preference, in -1000..=1000; 0 while there is too little to go by.
    /// It decides who chairs, and whose answer stands when nobody agrees.
    pub fn standing(&self, family: &str, kind: &str) -> i64 {
        2 * (i64::from(self.accuracy_milli(family, kind)) - 500)
    }

    /// Check bounds on deserialized state. False means: do not use it.
    pub fn in_bounds(&self) -> bool {
        let small = |n: u32| n <= MAX_TRIALS * 2;
        self.models.len() <= MAX_MODELS
            && self.models.values().all(|kinds| {
                kinds.iter().all(|(name, s)| {
                    KINDS.contains(&name.as_str())
                        && [s.right_yes, s.right_no, s.wrong_yes, s.wrong_no, s.asked]
                            .into_iter()
                            .all(small)
                        && s.solved <= s.asked
                })
            })
    }
}
