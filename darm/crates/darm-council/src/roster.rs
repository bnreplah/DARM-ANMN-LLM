//! Who sits on the council, and in what shape.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Rank by capability. A higher tier reviews what a lower one decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rank {
    /// 1-bit and other very small models: cheap, CPU-only, many.
    Reflex,
    /// Mid-size models, and models of unknown size.
    Deliberative,
    /// The largest models on the mesh.
    Consolidator,
}

impl Rank {
    /// `reflex_patterns` are lowercase substrings of model ids that mark a
    /// reflex model whatever size it reports (external endpoints often
    /// report none).
    pub fn classify(model: &str, billions: Option<f64>, reflex_patterns: &[String]) -> Self {
        let lower = model.to_lowercase();
        if reflex_patterns.iter().any(|p| lower.contains(p.as_str())) {
            return Self::Reflex;
        }
        match billions {
            Some(b) if b <= 3.5 => Self::Reflex,
            Some(b) if b > 35.0 => Self::Consolidator,
            _ => Self::Deliberative,
        }
    }
}

/// One model instance that may be asked.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Model id as the host knows it.
    pub model: String,
    /// Mesh peer serving it; empty for "host decides".
    pub node: String,
    pub rank: Rank,
    /// Preference within a rank (reputation and gate score); higher first.
    pub standing: i64,
    /// Nesting path of a child model; empty for everything else.
    pub group: Vec<String>,
    /// SHA-256 of the model file, where it is known (child models).
    pub digest: Option<String>,
}

impl Member {
    /// The model this is, without publisher, format or quantization.
    pub fn family(&self) -> String {
        family(&self.model)
    }

    /// Whether two members are the same model, wherever each one runs and
    /// however it is quantized. A model must never check its own answer, so
    /// this errs toward "same": equal files, or equal names once the
    /// publisher, format and quantization are removed. A renamed or
    /// fine-tuned copy cannot be recognized.
    pub fn same_model(&self, other: &Member) -> bool {
        family(&self.model) == family(&other.model)
            || (self.digest.is_some() && self.digest == other.digest)
    }

    pub fn key(&self) -> String {
        format!("{}@{}", self.model, self.node)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Members per chamber (3..=5).
    pub chamber_size: usize,
    /// Most members asked for proposals in one turn (2..=15).
    pub max_members: usize,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            chamber_size: 3,
            max_members: 9,
        }
    }
}

/// The council for one turn.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Base chambers; each decides among its own proposals.
    pub chambers: Vec<Vec<Member>>,
    /// Higher-ranked members consulted on escalation; may be empty.
    pub upper: Vec<Member>,
    pub chamber_size: usize,
}

/// Seat the best-standing members, preferring models not yet seated so one
/// model replicated on many nodes does not agree with itself into a majority.
fn seat(mut pool: Vec<Member>, limit: usize) -> Vec<Member> {
    pool.sort_by(|a, b| {
        b.standing
            .cmp(&a.standing)
            .then_with(|| a.key().cmp(&b.key()))
    });
    let mut seated: Vec<Member> = Vec::new();
    let mut spare = Vec::new();
    for member in pool {
        if seated.iter().any(|m| m.same_model(&member)) {
            spare.push(member);
        } else {
            seated.push(member);
        }
    }
    seated.extend(spare);
    seated.truncate(limit);
    seated
}

/// `org/Name-GGUF:Q4_K_M` and `name-q8_0.gguf` are both `name`.
pub fn family(model: &str) -> String {
    let lower = model.to_ascii_lowercase();
    let mut name = lower.rsplit('/').next().unwrap_or_default();
    loop {
        let shorter = name
            .strip_suffix(".gguf")
            .or_else(|| name.strip_suffix("-gguf"))
            .or_else(|| {
                let at = name.rfind([':', '-', '.'])?;
                quantization(&name[at + 1..]).then_some(&name[..at])
            });
        match shorter {
            Some(shorter) if !shorter.is_empty() => name = shorter,
            _ => return name.to_string(),
        }
    }
}

/// `q4_k_m`, `q8_0`, `iq3_xs`, `i2_s`, `f16`, `bf16`.
fn quantization(tag: &str) -> bool {
    let digit_after = |prefix: &str| {
        tag.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    matches!(tag, "f16" | "f32" | "bf16")
        || digit_after("q")
        || digit_after("iq")
        || (digit_after("i") && tag.contains('_'))
}

/// Split into chambers of at least `size`, spreading any remainder, so that
/// no chamber is too small to vote unless the whole base is.
pub(crate) fn chambers<T>(members: Vec<T>, size: usize) -> Vec<Vec<T>> {
    let count = (members.len() / size).max(1);
    let mut out: Vec<Vec<T>> = (0..count).map(|_| Vec::new()).collect();
    for (i, member) in members.into_iter().enumerate() {
        out[i % count].push(member);
    }
    out
}

/// One or more chambers per group, so children deliberate among their own.
fn grouped(base: Vec<Member>, size: usize) -> Vec<Vec<Member>> {
    let mut groups: BTreeMap<Vec<String>, Vec<Member>> = BTreeMap::new();
    for member in base {
        groups.entry(member.group.clone()).or_default().push(member);
    }
    groups
        .into_values()
        .flat_map(|members| chambers(members, size))
        .collect()
}

/// Shape a council from what is available. `None` when fewer than two models
/// are on offer: there is nobody to deliberate with.
///
/// Where ranks differ, the lowest-ranked members form the base and the
/// highest rank present is held back as the upper council, so large models
/// are only spent when the base cannot settle a question. A rank in between
/// joins the base. Base members that carry a group path sit with their group.
pub fn form(members: &[Member], shape: Shape) -> Option<Plan> {
    if members.len() < 2 {
        return None;
    }
    let chamber_size = shape.chamber_size.clamp(3, 5);
    let limit = shape.max_members.clamp(2, 15);
    let top = members.iter().map(|m| m.rank).max()?;
    let (mut upper, mut base): (Vec<Member>, Vec<Member>) =
        members.iter().cloned().partition(|m| m.rank == top);
    // A base of one cannot deliberate: move the upper council down with it.
    if base.len() < 2 {
        base.append(&mut upper);
    }
    let base = seat(base, limit);
    let upper = seat(upper, chamber_size);
    Some(Plan {
        chambers: grouped(base, chamber_size),
        upper,
        chamber_size,
    })
}
