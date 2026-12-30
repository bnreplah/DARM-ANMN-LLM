//! Which way of answering has worked for questions of the same shape.
//!
//! The answer to one question rarely helps with the next, but how it was
//! reached does: "what is the capital of @" is one shape, whatever the
//! country. An approach enters only once an answer reached that way has been
//! validated, and every later answer is still checked. What this saves is
//! trying ways that do not work.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_SHAPES: usize = 2_048;
const MAX_WAYS: usize = 8;
const MAX_SHAPE_CHARS: usize = 400;
/// Older experience is halved past this, so habits can change.
const MAX_COUNT: u32 = 64;
/// Refusals, with nothing confirmed, before a shape goes to the council.
const GIVE_UP: u32 = 2;
/// The way of [`crate::exact`].
pub const EXACT: &str = "=exact";

/// The question with its particulars removed: numbers become `#`, names `@`.
pub fn shape(question: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for (i, word) in question.split_whitespace().enumerate() {
        let bare = word.trim_matches(|c: char| !c.is_alphanumeric());
        let slot = if bare.is_empty() {
            word.to_string()
        } else if bare.starts_with(|c: char| c.is_ascii_digit()) {
            "#".to_string()
        } else if i > 0 && bare.starts_with(char::is_uppercase) {
            "@".to_string()
        } else {
            bare.to_lowercase()
        };
        // "New South Wales" is one name.
        if slot != "@" || words.last().is_none_or(|last| last != "@") {
            words.push(slot);
        }
    }
    words.join(" ").chars().take(MAX_SHAPE_CHARS).collect()
}

/// How answers reached one way fared when they were checked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tried {
    pub confirmed: u32,
    pub refused: u32,
}

impl Tried {
    /// A refusal costs two confirmations.
    fn standing(self) -> i64 {
        i64::from(self.confirmed) - 2 * i64::from(self.refused)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    /// By model family, or [`EXACT`].
    ways: BTreeMap<String, Tried>,
    at_ms: u64,
}

/// What experience says about a question of a known shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Habit {
    #[default]
    None,
    /// This model family's answers were validated.
    Author(String),
    /// Answers by one model kept being refused.
    Council,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approaches {
    /// Keyed by a hash the caller makes, so no question text is kept.
    shapes: BTreeMap<String, Known>,
}

impl Approaches {
    /// Note that an answer reached by `way` was checked.
    pub fn learn(&mut self, key: &str, way: &str, confirmed: bool, now_ms: u64) {
        let known = self.shapes.entry(key.to_string()).or_default();
        known.at_ms = known.at_ms.max(now_ms);
        if known.ways.len() < MAX_WAYS || known.ways.contains_key(way) {
            let tried = known.ways.entry(way.to_string()).or_default();
            if confirmed {
                tried.confirmed += 1;
            } else {
                tried.refused += 1;
            }
            if tried.confirmed.max(tried.refused) > MAX_COUNT {
                tried.confirmed /= 2;
                tried.refused /= 2;
            }
        }
        if self.shapes.len() > MAX_SHAPES {
            let oldest = self.shapes.iter().min_by_key(|(k, v)| (v.at_ms, *k));
            if let Some(key) = oldest.map(|(k, _)| k.clone()) {
                self.shapes.remove(&key);
            }
        }
    }

    pub fn habit(&self, key: &str, ttl_ms: u64, now_ms: u64) -> Habit {
        let known = self.shapes.get(key);
        let Some(known) = known.filter(|k| now_ms.saturating_sub(k.at_ms) <= ttl_ms) else {
            return Habit::None;
        };
        let authors = || known.ways.iter().filter(|(way, _)| *way != EXACT);
        let best = authors().max_by_key(|(_, tried)| tried.standing());
        match best {
            Some((way, tried)) if tried.standing() > 0 => Habit::Author(way.clone()),
            Some(_) if authors().map(|(_, t)| t.refused).sum::<u32>() >= GIVE_UP => Habit::Council,
            _ => Habit::None,
        }
    }

    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }

    /// Check bounds on deserialized state. False means: do not use it.
    pub fn in_bounds(&self) -> bool {
        self.shapes.len() <= MAX_SHAPES
            && self.shapes.values().all(|k| {
                k.ways.len() <= MAX_WAYS
                    && k.ways
                        .values()
                        .all(|t| t.confirmed.max(t.refused) <= MAX_COUNT)
            })
    }
}
