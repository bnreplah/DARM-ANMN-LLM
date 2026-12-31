//! A ternary layer: weights in {-1, 0, +1}, learned online with integers.
//!
//! The idea follows BitNet b1.58's `BitLinear`: keep a higher-precision
//! value for learning, and use its ternary form for inference. Here each
//! unit holds one small saturating counter per input, and two bit planes
//! (`plus`, `minus`) that are its ternary weights. Scoring is a handful of
//! `AND` and `popcount` operations, with no floating point, so it is cheap on
//! a phone and gives the same result on every machine.
//!
//! Learning is a perceptron update on a mistake or a thin margin. Counters
//! saturate at [`CLAMP`], which bounds how long an old habit survives: at
//! most `CLAMP + 1` contrary examples flip a weight.
//!
//! This is a single linear layer used as a gate. It is not a language model
//! and it does not replace one.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Input width of every unit.
pub const DIMENSIONS: usize = 1_024;
const WORDS: usize = DIMENSIONS / 64;
/// Counter saturation.
pub const CLAMP: i8 = 7;
/// Scores closer to zero than this are still trained on when correct.
const MARGIN: i32 = 4;
/// Longest unit name accepted.
const MAX_NAME: usize = 256;
/// Units per layer.
pub const MAX_UNITS: usize = 256;

/// A sparse ternary input vector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trits {
    plus: [u64; WORDS],
    minus: [u64; WORDS],
}

impl Trits {
    pub const ZERO: Self = Self {
        plus: [0; WORDS],
        minus: [0; WORDS],
    };

    /// The sign of each of the first [`DIMENSIONS`] values; zero and NaN
    /// stay zero.
    pub fn from_signs(values: &[f32]) -> Self {
        let mut trits = Self::ZERO;
        for (i, value) in values.iter().take(DIMENSIONS).enumerate() {
            let bit = 1u64 << (i % 64);
            if *value > 0.0 {
                trits.plus[i / 64] |= bit;
            } else if *value < 0.0 {
                trits.minus[i / 64] |= bit;
            }
        }
        trits
    }

    /// Feature-hash words and adjacent word pairs into signed positions.
    pub fn from_text(text: &str) -> Self {
        let words: Vec<String> = text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
            .take(512)
            .map(str::to_lowercase)
            .collect();
        let mut sums = vec![0f32; DIMENSIONS];
        let mut add = |feature: &str| {
            let hash = blake3::hash(feature.as_bytes());
            let b = hash.as_bytes();
            let index = usize::from(u16::from_le_bytes([b[0], b[1]])) % DIMENSIONS;
            sums[index] += if b[2] & 1 == 0 { 1.0 } else { -1.0 };
        };
        for word in &words {
            add(word);
        }
        for pair in words.windows(2) {
            add(&format!("{} {}", pair[0], pair[1]));
        }
        Self::from_signs(&sums)
    }

    fn sign(&self, i: usize) -> i8 {
        let bit = 1u64 << (i % 64);
        i8::from(self.plus[i / 64] & bit != 0) - i8::from(self.minus[i / 64] & bit != 0)
    }
}

/// One ternary output unit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unit {
    counters: Vec<i8>,
    bias: i8,
    #[serde(skip)]
    planes: Option<Trits>,
}

impl Default for Unit {
    fn default() -> Self {
        Self {
            counters: vec![0; DIMENSIONS],
            bias: 0,
            planes: Some(Trits::ZERO),
        }
    }
}

impl Unit {
    fn rebuild(&mut self) {
        let signs: Vec<f32> = self.counters.iter().map(|c| f32::from(*c)).collect();
        self.planes = Some(Trits::from_signs(&signs));
    }

    /// Positive means yes. An untrained unit scores 0.
    pub fn score(&self, input: &Trits) -> i32 {
        let Some(w) = &self.planes else { return 0 };
        let mut score = i32::from(self.bias);
        for i in 0..WORDS {
            let agree = (input.plus[i] & w.plus[i]).count_ones()
                + (input.minus[i] & w.minus[i]).count_ones();
            let differ = (input.plus[i] & w.minus[i]).count_ones()
                + (input.minus[i] & w.plus[i]).count_ones();
            score += agree as i32 - differ as i32;
        }
        score
    }

    /// Move toward `yes` if the unit is wrong or barely right.
    pub fn train(&mut self, input: &Trits, yes: bool) {
        let target: i8 = if yes { 1 } else { -1 };
        if self.score(input) * i32::from(target) > MARGIN {
            return;
        }
        for (i, counter) in self.counters.iter_mut().enumerate() {
            *counter = counter
                .saturating_add(target * input.sign(i))
                .clamp(-CLAMP, CLAMP);
        }
        self.bias = self.bias.saturating_add(target).clamp(-CLAMP, CLAMP);
        self.rebuild();
    }

    fn valid(&self) -> bool {
        self.counters.len() == DIMENSIONS
            && self.counters.iter().all(|c| (-CLAMP..=CLAMP).contains(c))
            && (-CLAMP..=CLAMP).contains(&self.bias)
    }
}

/// Named units over one input space.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TernaryLayer {
    units: BTreeMap<String, Unit>,
}

impl TernaryLayer {
    pub fn score(&self, name: &str, input: &Trits) -> i32 {
        self.units.get(name).map_or(0, |u| u.score(input))
    }

    /// What `name` scores for an input it recognizes nothing in.
    pub fn bias(&self, name: &str) -> i32 {
        self.units.get(name).map_or(0, |u| i32::from(u.bias))
    }

    /// Train `name`, creating it if there is room. Returns false when the
    /// layer is full or the name is too long.
    pub fn train(&mut self, name: &str, input: &Trits, yes: bool) -> bool {
        if !self.units.contains_key(name)
            && (self.units.len() >= MAX_UNITS || name.len() > MAX_NAME)
        {
            return false;
        }
        self.units
            .entry(name.to_string())
            .or_default()
            .train(input, yes);
        true
    }

    pub fn len(&self) -> usize {
        self.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// Check bounds on a deserialized layer and rebuild its bit planes.
    pub fn restore(&mut self) -> bool {
        if self.units.len() > MAX_UNITS
            || !self
                .units
                .iter()
                .all(|(n, u)| n.len() <= MAX_NAME && u.valid())
        {
            return false;
        }
        self.units.values_mut().for_each(Unit::rebuild);
        true
    }
}
