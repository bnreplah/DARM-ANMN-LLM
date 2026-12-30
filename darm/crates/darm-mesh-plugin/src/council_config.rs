//! `DARM_COUNCIL*` settings. A council multiplies the compute a request
//! costs and sends its prompt to more peers, so the operator turns it on.

use darm_core::{DarmError, Result};
use darm_council::children::{Manifest, Startup};
use darm_council::deliberation::{MAX_CALLS, Params};
use darm_council::roster::Shape;
use darm_council::router::{Checks, MAX_VERIFIERS};

const DEFAULT_CHILDREN_URL: &str = "http://127.0.0.1:8791/v1";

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
    /// Nested models and placements (`DARM_COUNCIL_CHILDREN`).
    pub fabric: Manifest,
    /// The children's OpenAI base URL on this machine
    /// (`DARM_COUNCIL_CHILDREN_URL`); `None` without children.
    pub children_url: Option<String>,
    /// Put the decision router in front of the council (`DARM_ROUTER=on`).
    pub router: bool,
    /// How long a stored decision is recognized (`DARM_ROUTER_TTL_HOURS`).
    pub router_ttl_ms: u64,
    /// Who may verify, and how many (`DARM_ROUTER_VERIFIER`,
    /// `DARM_ROUTER_MIN_VERIFIERS`).
    pub router_checks: Checks,
}

const HOUR_MS: u64 = 60 * 60 * 1_000;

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
            fabric: Manifest::default(),
            children_url: None,
            router: false,
            router_ttl_ms: 168 * HOUR_MS,
            router_checks: Checks::default(),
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
        return Ok(default.clamp(*range.start(), *range.end()));
    };
    value
        .trim()
        .parse::<usize>()
        .map(|n| n.clamp(*range.start(), *range.end()))
        .map_err(|_| DarmError::Rejected(format!("{key}: must be a non-negative integer")))
}

/// A manifest that is named but unreadable or invalid stops startup.
fn read_manifest(path: &str) -> Result<Manifest> {
    let reject = |why: String| DarmError::Rejected(format!("DARM_COUNCIL_CHILDREN: {why}"));
    let bytes = std::fs::read(path).map_err(|e| reject(e.kind().to_string()))?;
    Manifest::parse(&bytes).map_err(reject)
}

/// `DARM_ROUTER*`, over the manifest's values.
fn router_settings(
    get: &dyn Fn(&str) -> Option<String>,
    start: &Startup,
) -> Result<(bool, u64, Checks)> {
    let word = |key: &str| get(key).map(|v| v.trim().to_ascii_lowercase());
    let on = match word("DARM_ROUTER").as_deref() {
        None => start.router.unwrap_or(false),
        Some("off") => false,
        Some("on") => true,
        Some(_) => return Err(DarmError::Rejected("DARM_ROUTER must be off|on".into())),
    };
    let verifier = word("DARM_ROUTER_VERIFIER").or_else(|| start.router_verifier.clone());
    let upper_only = match verifier.as_deref() {
        None | Some("middle") => false,
        Some("upper") => true,
        Some(_) => {
            return Err(DarmError::Rejected(
                "DARM_ROUTER_VERIFIER must be middle|upper".into(),
            ));
        }
    };
    let or = |value: Option<u32>, usual: usize| value.map_or(usual, |v| v as usize);
    let ttl = or(start.router_ttl_hours, 168);
    let ttl = number(get, "DARM_ROUTER_TTL_HOURS", ttl, 1..=720)?;
    let checks = Checks {
        min_verifiers: number(
            get,
            "DARM_ROUTER_MIN_VERIFIERS",
            or(start.router_min_verifiers, 1),
            1..=MAX_VERIFIERS,
        )?,
        upper_only,
        confidence: u32::try_from(number(
            get,
            "DARM_ROUTER_CONFIDENCE",
            or(start.router_confidence, 4),
            2..=100,
        )?)
        .unwrap_or(100),
    };
    Ok((on, ttl as u64 * HOUR_MS, checks))
}

/// llama-server has no authentication, so children are reached on loopback
/// only; other devices get to them through the mesh.
fn children_url(get: &dyn Fn(&str) -> Option<String>, fabric: &Manifest) -> Result<Option<String>> {
    if fabric.children.is_empty() {
        return Ok(None);
    }
    let url = get("DARM_COUNCIL_CHILDREN_URL").unwrap_or_else(|| DEFAULT_CHILDREN_URL.into());
    let local = url
        .strip_prefix("http://")
        .and_then(|rest| rest.strip_suffix("/v1"))
        .and_then(|authority| authority.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|address| address.ip().is_loopback());
    if !local {
        return Err(DarmError::Rejected(
            "DARM_COUNCIL_CHILDREN_URL must look like http://127.0.0.1:8791/v1".into(),
        ));
    }
    Ok(Some(url))
}

impl CouncilSettings {
    /// Unparsable values stop startup; out-of-range numbers clamp.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let mut d = Self::default();
        let fabric = match get("DARM_COUNCIL_CHILDREN") {
            Some(path) if !path.trim().is_empty() => read_manifest(path.trim())?,
            _ => d.fabric,
        };
        let start = &fabric.council;
        let size = |value: Option<u32>, default: usize| value.map_or(default, |v| v as usize);
        d.chamber_size = size(start.chamber_size, d.chamber_size);
        d.max_members = size(start.max_members, d.max_members);
        d.max_calls = size(start.max_calls, d.max_calls);
        d.audit_milli = start.audit_milli.unwrap_or(d.audit_milli);
        d.consensus_milli = start.consensus_milli.unwrap_or(d.consensus_milli);
        let mode = get("DARM_COUNCIL").or_else(|| start.mode.clone());
        let mode = match mode.map(|v| v.trim().to_ascii_lowercase()) {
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
        let (router, router_ttl_ms, router_checks) = router_settings(get, start)?;
        Ok(Self {
            router,
            router_ttl_ms,
            router_checks,
            mode,
            chamber_size: number(get, "DARM_COUNCIL_CHAMBER_SIZE", d.chamber_size, 3..=5)?,
            max_members: number(get, "DARM_COUNCIL_MAX_MEMBERS", d.max_members, 2..=15)?,
            max_calls: number(get, "DARM_COUNCIL_MAX_CALLS", d.max_calls, 2..=MAX_CALLS)?,
            audit_milli: milli("DARM_COUNCIL_AUDIT_MILLI", d.audit_milli, 0)?,
            consensus_milli: milli("DARM_COUNCIL_CONSENSUS_MILLI", d.consensus_milli, 501)?,
            reflex_patterns,
            children_url: children_url(get, &fabric)?,
            fabric,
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
        assert!(!none.router, "the router is off unless asked for");
        assert!(set("DARM_ROUTER", "on").unwrap().router);
        assert!(set("DARM_ROUTER", "maybe").is_err());
        assert!(set("DARM_ROUTER_VERIFIER", "anyone").is_err());
        let two = set("DARM_ROUTER_MIN_VERIFIERS", "9").unwrap().router_checks;
        assert_eq!(two.min_verifiers, 3);
        assert!(set("DARM_COUNCIL_AUDIT_MILLI", "-1").is_err());
    }

    #[test]
    fn the_manifest_sets_defaults_that_the_environment_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("children.json");
        let manifest = format!(
            r#"{{"version":1,"council":{{"mode":"always","max_calls":9999,"chamber_size":4}},
                "children":[{{"name":"tiny","rank":"reflex","sha256":"{}"}}]}}"#,
            "a".repeat(64)
        );
        std::fs::write(&path, manifest).unwrap();
        let path = path.to_str().unwrap().to_string();
        let load = |mode: Option<&str>, url: Option<&str>| {
            CouncilSettings::from_lookup(&|key| match key {
                "DARM_COUNCIL_CHILDREN" => Some(path.clone()),
                "DARM_COUNCIL" => mode.map(str::to_string),
                "DARM_COUNCIL_CHILDREN_URL" => url.map(str::to_string),
                _ => None,
            })
        };
        let settings = load(None, None).unwrap();
        assert_eq!(settings.mode, CouncilMode::Always);
        assert_eq!((settings.chamber_size, settings.max_calls), (4, MAX_CALLS));
        assert_eq!(settings.children_url.as_deref(), Some(DEFAULT_CHILDREN_URL));
        assert_eq!(load(Some("off"), None).unwrap().mode, CouncilMode::Off);
        for url in [
            "http://10.0.0.5:8791/v1",
            "http://127.0.0.1:1@evil.example/v1",
            "https://127.0.0.1:8791/v1",
        ] {
            assert!(load(None, Some(url)).is_err(), "{url}");
        }
    }
}
