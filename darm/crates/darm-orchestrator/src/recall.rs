//! The capped agentic recall loop. Only formulation (profile) and evaluation
//! are model steps; execution in between is the deterministic engine of
//! `darm-context`. Determinism covers execution only, not the loop.

use crate::error::{OrchError, Result};
use darm_context::{QueryProfile, QueryResult};

pub const DEFAULT_MAX_ITERATIONS: u8 = 15;
pub const HARD_MAX_ITERATIONS: u8 = 32;

#[derive(Debug, Clone, PartialEq)]
pub enum RecallEffect {
    /// Ask a model to analyse intent and emit a strict `QueryProfile` JSON.
    Formulate {
        question: String,
        iteration: u8,
        previous: Option<RecallDigest>,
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

#[derive(Debug)]
pub struct RecallLoop {
    question: String,
    max_iterations: u8,
}

impl RecallLoop {
    pub fn new(question: String, max_iterations: u8) -> Self {
        Self {
            question,
            max_iterations: max_iterations.clamp(1, HARD_MAX_ITERATIONS),
        }
    }

    pub fn question(&self) -> &str {
        &self.question
    }

    pub fn max_iterations(&self) -> u8 {
        self.max_iterations
    }

    pub fn start(&mut self) -> Result<RecallEffect> {
        Err(OrchError::Unimplemented("RecallLoop::start"))
    }

    pub fn feed(&mut self, _input: RecallInput) -> Result<RecallEffect> {
        Err(OrchError::Unimplemented("RecallLoop::feed"))
    }
}
