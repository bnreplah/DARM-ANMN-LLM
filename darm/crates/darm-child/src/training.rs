//! Training the council on questions with known answers.
//!
//! What learns is the council, not the language models: which member to
//! trust, on what kind of question, and when to ask the upper council. The
//! models' own weights never change.
//!
//! With enough examples, every fourth is held out: it is asked and scored in
//! every round, but its result is never reported to the council.

use crate::node_api::Node;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

pub const MAX_EXAMPLES: usize = 200;
pub const MAX_ROUNDS: usize = 10;
const MAX_PROMPT: usize = 4_000;
const MAX_ACCEPTED: usize = 8;
const MAX_ACCEPTED_LEN: usize = 200;
const HOLD_OUT_FROM: usize = 8;
const RECENT: usize = 12;
/// Stop after this many questions in a row without an answer.
const MAX_FAILURES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Example {
    pub prompt: String,
    /// The answer is right if it contains any of these as whole words.
    pub accept: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Score {
    pub right: usize,
    pub asked: usize,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Round {
    pub practice: Score,
    pub held_out: Score,
    pub escalated: usize,
    pub calls: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Seen {
    pub prompt: String,
    pub answer: String,
    pub right: bool,
    pub held_out: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Idle,
    Running,
    Finished,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub state: State,
    pub rounds: Vec<Round>,
    pub planned_rounds: usize,
    pub examples: usize,
    /// Newest first.
    pub recent: Vec<Seen>,
    /// Outcomes the council accepted.
    pub taught: usize,
    /// Questions that got no council answer.
    pub unanswered: usize,
    pub message: String,
}

pub fn check(examples: &[Example]) -> Result<(), String> {
    if examples.len() > MAX_EXAMPLES {
        return Err(format!("at most {MAX_EXAMPLES} examples"));
    }
    for (i, example) in examples.iter().enumerate() {
        let accepted = &example.accept;
        let fine = !example.prompt.trim().is_empty()
            && example.prompt.len() <= MAX_PROMPT
            && (1..=MAX_ACCEPTED).contains(&accepted.len())
            && accepted
                .iter()
                .all(|a| !a.trim().is_empty() && a.len() <= MAX_ACCEPTED_LEN);
        if !fine {
            return Err(format!("example {} needs a question and an answer", i + 1));
        }
    }
    Ok(())
}

/// Whether `answer` contains an accepted answer as whole words.
pub fn is_right(answer: &str, accept: &[String]) -> bool {
    let answer = answer.to_lowercase();
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    accept.iter().any(|wanted| {
        let wanted = wanted.trim().to_lowercase();
        !wanted.is_empty()
            && answer.match_indices(&wanted).any(|(at, found)| {
                !word(answer[..at].chars().next_back())
                    && !word(answer[at + found.len()..].chars().next())
            })
    })
}

pub(crate) fn is_held_out(index: usize, total: usize) -> bool {
    total >= HOLD_OUT_FROM && index % 4 == 3
}

fn short(text: &str) -> String {
    text.chars().take(240).collect()
}

pub type Shared = Arc<Mutex<Progress>>;

fn with<T>(progress: &Shared, change: impl FnOnce(&mut Progress) -> T) -> T {
    change(&mut progress.lock().expect("training progress lock"))
}

pub fn finish(progress: &Shared, state: State, message: &str) {
    with(progress, |p| {
        p.state = state;
        p.message = message.to_string();
    });
}

/// Ask every question once per round and report what was right.
pub async fn run(node: Node, examples: Vec<Example>, rounds: usize, progress: Shared) {
    let total = examples.len();
    let mut failures = 0;
    for _ in 0..rounds {
        with(&progress, |p| p.rounds.push(Round::default()));
        for (index, example) in examples.iter().enumerate() {
            let answer = match node.ask(&example.prompt).await {
                Ok(answer) => answer,
                Err(why) => {
                    failures += 1;
                    with(&progress, |p| {
                        p.unanswered += 1;
                        p.message = why.clone();
                    });
                    if failures >= MAX_FAILURES {
                        return finish(&progress, State::Failed, &why);
                    }
                    continue;
                }
            };
            failures = 0;
            let held_out = is_held_out(index, total);
            let right = is_right(&answer.text, &example.accept);
            let taught = match &answer.decision {
                Some(id) if !held_out => node.report(id, right).await,
                _ => false,
            };
            with(&progress, |p| {
                p.taught += usize::from(taught);
                p.unanswered += usize::from(answer.decision.is_none());
                if let Some(round) = p.rounds.last_mut() {
                    let score = if held_out {
                        &mut round.held_out
                    } else {
                        &mut round.practice
                    };
                    score.asked += 1;
                    score.right += usize::from(right);
                    round.escalated += usize::from(answer.escalated);
                    round.calls += answer.calls;
                }
                let seen = Seen {
                    prompt: short(&example.prompt),
                    answer: short(&answer.text),
                    right,
                    held_out,
                };
                p.recent.insert(0, seen);
                p.recent.truncate(RECENT);
            });
        }
    }
    finish(&progress, State::Finished, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_match_on_whole_words() {
        let accept = |a: &str| vec![a.to_string()];
        assert!(is_right("The sum is 42.", &accept("42")));
        assert!(!is_right("The sum is 142.", &accept("42")));
        assert!(is_right("It is NEW  york? new york!", &accept("New York")));
        assert!(is_right("né à Zürich", &accept("zürich")));
        assert!(!is_right("anything", &accept(" ")));
    }

    #[test]
    fn small_sets_are_all_practice_and_bad_sets_are_refused() {
        assert_eq!((0..7).filter(|i| is_held_out(*i, 7)).count(), 0);
        assert_eq!((0..12).filter(|i| is_held_out(*i, 12)).count(), 3);
        let example = |prompt: &str, accept: &[&str]| Example {
            prompt: prompt.into(),
            accept: accept.iter().map(|a| a.to_string()).collect(),
        };
        assert!(check(&[example("2+2?", &["4"])]).is_ok());
        assert!(check(&[example("2+2?", &[])]).is_err());
        assert!(check(&[example(" ", &["4"])]).is_err());
    }
}
