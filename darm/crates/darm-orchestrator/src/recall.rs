//! The capped agentic recall loop. Only formulation (profile) and evaluation
//! are model steps; execution in between is the deterministic engine of
//! `darm-context`. Determinism covers execution only, not the loop.
//!
//! Sans-IO: [`RecallLoop`] returns the next [`RecallEffect`] and is fed the
//! outcome. Every model output is parsed strictly (size cap 64 KiB, depth
//! cap, `deny_unknown_fields`); a malformed output costs one iteration and
//! never panics or loops: the iteration cap is a hard bound.

use crate::error::{OrchError, Result};
use crate::jsonguard::parse_bounded;
use darm_context::{QueryProfile, QueryResult};
use serde::Deserialize;

pub const DEFAULT_MAX_ITERATIONS: u8 = 15;
pub const HARD_MAX_ITERATIONS: u8 = 32;
/// Largest model output (profile or verdict) the loop will parse.
pub const MAX_RECALL_JSON_BYTES: usize = 64 * 1024;
const MAX_DIGEST_HITS: usize = 20;
const MAX_DIGEST_SUMMARY_CHARS: usize = 200;
const MAX_BASIS: usize = 50;
const MAX_REASON_CHARS: usize = 512;

#[derive(Debug, Clone, PartialEq)]
pub enum RecallEffect {
    /// Ask a model to analyse intent and emit a strict `QueryProfile` JSON.
    Formulate {
        question: String,
        iteration: u8,
        previous: Option<RecallDigest>,
        /// Why the previous round did not conclude (shown to the model).
        reason: Option<&'static str>,
    },
    /// Run the profile through the deterministic engine.
    Execute { profile: Box<QueryProfile> },
    /// Ask a model whether the digest suffices (strict JSON verdict).
    Evaluate {
        question: String,
        iteration: u8,
        digest: RecallDigest,
    },
    Done {
        answer_basis: Vec<String>,
        iterations: u8,
        exhausted: bool,
    },
}

/// Bounded summary shown to the model: ids and short summaries, no raw text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallDigest {
    pub profile_id: String,
    pub hit_summaries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RecallInput {
    Profile(Vec<u8>),
    Executed(Box<QueryResult>),
    Verdict(Vec<u8>),
}

/// The evaluator's strict answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub sufficient: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug)]
enum Phase {
    Fresh,
    AwaitProfile,
    AwaitExecution(Box<QueryProfile>),
    AwaitVerdict,
    Done,
}

#[derive(Debug)]
pub struct RecallLoop {
    question: String,
    max_iterations: u8,
    iteration: u8,
    phase: Phase,
    last_digest: Option<RecallDigest>,
    last_basis: Vec<String>,
    best_basis: Vec<String>,
}

impl RecallLoop {
    pub fn new(question: String, max_iterations: u8) -> Self {
        Self {
            question,
            max_iterations: max_iterations.clamp(1, HARD_MAX_ITERATIONS),
            iteration: 0,
            phase: Phase::Fresh,
            last_digest: None,
            last_basis: Vec::new(),
            best_basis: Vec::new(),
        }
    }

    pub fn question(&self) -> &str {
        &self.question
    }

    pub fn max_iterations(&self) -> u8 {
        self.max_iterations
    }

    /// Iterations started so far.
    pub fn iteration(&self) -> u8 {
        self.iteration
    }

    pub fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    /// First step: ask for a profile.
    pub fn start(&mut self) -> Result<RecallEffect> {
        if !matches!(self.phase, Phase::Fresh) {
            return Err(OrchError::BadState("recall loop already started"));
        }
        self.iteration = 1;
        self.phase = Phase::AwaitProfile;
        Ok(self.formulate(None))
    }

    /// Feed the outcome of the previous effect. Wrong-phase input is an
    /// error and changes nothing; bad model output costs an iteration.
    pub fn feed(&mut self, input: RecallInput) -> Result<RecallEffect> {
        match (std::mem::replace(&mut self.phase, Phase::Done), input) {
            (Phase::AwaitProfile, RecallInput::Profile(bytes)) => Ok(self.on_profile(&bytes)),
            (Phase::AwaitExecution(profile), RecallInput::Executed(result)) => {
                self.on_executed(profile, &result)
            }
            (Phase::AwaitVerdict, RecallInput::Verdict(bytes)) => Ok(self.on_verdict(&bytes)),
            (previous, _) => {
                let error = if matches!(previous, Phase::Done) {
                    OrchError::BadState("recall loop is finished")
                } else {
                    OrchError::BadState("unexpected recall input")
                };
                self.phase = previous;
                Err(error)
            }
        }
    }

    fn formulate(&self, reason: Option<&'static str>) -> RecallEffect {
        RecallEffect::Formulate {
            question: self.question.clone(),
            iteration: self.iteration,
            previous: self.last_digest.clone(),
            reason,
        }
    }

    /// Next round, or stop at the cap.
    fn next_round(&mut self, reason: &'static str) -> RecallEffect {
        if self.iteration >= self.max_iterations {
            self.phase = Phase::Done;
            return RecallEffect::Done {
                answer_basis: self.best_basis.clone(),
                iterations: self.iteration,
                exhausted: true,
            };
        }
        self.iteration = self.iteration.saturating_add(1);
        self.phase = Phase::AwaitProfile;
        self.formulate(Some(reason))
    }

    fn on_profile(&mut self, bytes: &[u8]) -> RecallEffect {
        let parsed = if bytes.len() <= MAX_RECALL_JSON_BYTES {
            QueryProfile::from_json(bytes).ok()
        } else {
            None
        };
        match parsed {
            Some(profile) => {
                self.phase = Phase::AwaitExecution(Box::new(profile.clone()));
                RecallEffect::Execute {
                    profile: Box::new(profile),
                }
            }
            None => self.next_round("the profile was not valid strict JSON for a query profile"),
        }
    }

    fn on_executed(
        &mut self,
        profile: Box<QueryProfile>,
        result: &QueryResult,
    ) -> Result<RecallEffect> {
        if result.profile_id != profile.id() {
            self.phase = Phase::AwaitExecution(profile);
            return Err(OrchError::BadState("result is for a different profile"));
        }
        self.last_basis = result
            .hits
            .iter()
            .take(MAX_BASIS)
            .map(|hit| hit.source.to_string())
            .collect();
        if !self.last_basis.is_empty() {
            self.best_basis = self.last_basis.clone();
        }
        let digest = RecallDigest {
            profile_id: result.profile_id.to_hex(),
            hit_summaries: result
                .hits
                .iter()
                .take(MAX_DIGEST_HITS)
                .map(|hit| hit.summary.chars().take(MAX_DIGEST_SUMMARY_CHARS).collect())
                .collect(),
        };
        self.last_digest = Some(digest.clone());
        self.phase = Phase::AwaitVerdict;
        Ok(RecallEffect::Evaluate {
            question: self.question.clone(),
            iteration: self.iteration,
            digest,
        })
    }

    fn on_verdict(&mut self, bytes: &[u8]) -> RecallEffect {
        let verdict = parse_bounded::<Verdict>(bytes, MAX_RECALL_JSON_BYTES)
            .ok()
            .filter(|v| v.reason.chars().count() <= MAX_REASON_CHARS);
        match verdict {
            Some(v) if v.sufficient => {
                self.phase = Phase::Done;
                RecallEffect::Done {
                    answer_basis: self.last_basis.clone(),
                    iterations: self.iteration,
                    exhausted: false,
                }
            }
            Some(_) => self.next_round("the previous results were judged insufficient"),
            None => self.next_round("the verdict was not valid strict JSON"),
        }
    }
}
