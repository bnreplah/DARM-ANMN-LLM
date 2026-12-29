//! `DARM_COUNCIL*` settings. A council multiplies the compute a request
//! costs and sends its prompt to more peers, so the operator turns it on.

use darm_core::{DarmError, Result};
use darm_council::deliberation::{MAX_CALLS, Params};
use darm_council::roster::Shape;

/// When a turn may convene a council.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CouncilMode {
    #[default]
    Off,
    /// Only for requests carrying `"darm": {"council": true}`.
    OptIn,
    /// Every eligible turn, unless the request says `"council": false`.
    Always,
}

#[derive(Debug, Clone)]
pub struct CouncilSettings {
    pub mode: CouncilMode,
    pub chamber_size: usize,
    pub max_members: usize,
    pub max_calls: usize,
    /// Share of clear decisions the upper council re-checks, per mille.
    pub audit_milli: u32,
    /// Winner's share of ballot points that counts as agreement, per mille.
    pub consensus_milli: u32,
    /// Lowercase model-id substrings that mark 1-bit and other reflex models.
    pub reflex_patterns: Vec<String>,
}

impl Default for CouncilSettings {
    fn default() -> Self {
        let params = Params::default();
        let shape = Shape::default();
        Self {
            mode: CouncilMode::Off,
            chamber_size: shape.chamber_size,
            max_members: shape.max_members,
            max_calls: params.max_calls,
            audit_milli: params.audit_milli,
            consensus_milli: params.consensus_milli,
            reflex_patterns: vec!["bitnet".into(), "1.58".into()],
        }
    }
}

fn number(
    get: &dyn Fn(&str) -> Option<String>,
    key: &str,
    default: usize,
    range: std::ops::RangeInclusive<usize>,
) -> Result<usize> {
    let Some(value) = get(key) else {
        return Ok(default);
    };
    value
        .trim()
        .parse::<usize>()
        .map(|n| n.clamp(*range.start(), *range.end()))
        .map_err(|_| DarmError::Rejected(format!("{key}: must be a non-negative integer")))
}

impl CouncilSettings {
    /// Unparsable values stop startup; out-of-range numbers clamp.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let d = Self::default();
        let mode = match get("DARM_COUNCIL").map(|v| v.trim().to_ascii_lowercase()) {
            None => d.mode,
            Some(v) if v == "off" => CouncilMode::Off,
            Some(v) if v == "opt-in" => CouncilMode::OptIn,
            Some(v) if v == "always" => CouncilMode::Always,
            Some(_) => {
                return Err(DarmError::Rejected(
                    "DARM_COUNCIL must be off|opt-in|always".into(),
                ));
            }
        };
        let reflex_patterns = match get("DARM_COUNCIL_REFLEX") {
            None => d.reflex_patterns,
            Some(value) => value
                .split(',')
                .map(|p| p.trim().to_lowercase())
                .filter(|p| !p.is_empty())
                .take(16)
                .collect(),
        };
        let milli = |key: &str, default: u32, low: usize| -> Result<u32> {
            let n = number(get, key, default as usize, low..=1_000)?;
            Ok(u32::try_from(n).unwrap_or(default))
        };
        Ok(Self {
            mode,
            chamber_size: number(get, "DARM_COUNCIL_CHAMBER_SIZE", d.chamber_size, 3..=5)?,
            max_members: number(get, "DARM_COUNCIL_MAX_MEMBERS", d.max_members, 2..=15)?,
            max_calls: number(get, "DARM_COUNCIL_MAX_CALLS", d.max_calls, 2..=MAX_CALLS)?,
            audit_milli: milli("DARM_COUNCIL_AUDIT_MILLI", d.audit_milli, 0)?,
            consensus_milli: milli("DARM_COUNCIL_CONSENSUS_MILLI", d.consensus_milli, 501)?,
            reflex_patterns,
        })
    }

    pub fn shape(&self) -> Shape {
        Shape {
            chamber_size: self.chamber_size,
            max_members: self.max_members,
        }
    }

    pub fn params(&self) -> Params {
        Params {
            consensus_milli: self.consensus_milli,
            audit_milli: self.audit_milli,
            max_calls: self.max_calls,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_asked_and_bad_values_stop_startup() {
        let none = CouncilSettings::from_lookup(&|_| None).unwrap();
        assert_eq!(none.mode, CouncilMode::Off);
        let set = |k: &'static str, v: &'static str| {
            CouncilSettings::from_lookup(&move |key| (key == k).then(|| v.to_string()))
        };
        assert_eq!(
            set("DARM_COUNCIL", "opt-in").unwrap().mode,
            CouncilMode::OptIn
        );
        assert_eq!(set("DARM_COUNCIL_MAX_CALLS", "9999").unwrap().max_calls, 48);
        assert!(set("DARM_COUNCIL", "yes please").is_err());
        assert!(set("DARM_COUNCIL_AUDIT_MILLI", "-1").is_err());
    }
}
