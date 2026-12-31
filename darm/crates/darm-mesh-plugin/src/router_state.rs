//! The router's memory: decisions keyed by the hash of the query, kept in a
//! hash-chained log.
//!
//! Each entry records how an answer was reached and points to the entry it
//! supersedes, so the decisions behind a query can be followed back. The
//! chain detects damage, reordering and edits; it cannot stop someone who can
//! rewrite the whole file, who could equally replace the node's keys. The
//! file is local, owner-readable only and never gossiped: a peer cannot plant
//! an answer.

use crate::auto_outcome::rejects;
use crate::council_state::{decision_id, read_bounded, write_private};
use darm_core::{DarmError, Hash32, Result};
use darm_cortex::chain::{ChainLink, SegmentChain};
use darm_council::approach::{self, Approaches, Habit};
use darm_council::evidence::{Skills, Trial};
use darm_council::roster;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Queries remembered at once; old, seldom recalled ones are forgotten first.
const MAX_LIVE: usize = 1_024;
const DAY_MS: u64 = 86_400_000;
/// Log lines before superseded entries are dropped.
const MAX_LINES: usize = 4_096;
const MAX_ANSWER_BYTES: usize = 32 * 1024;
const MAX_QUESTION_CHARS: usize = 2_000;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Solo,
    Direct,
    Council,
    Recall,
}

/// How one answer was reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub namespace: String,
    pub question: String,
    pub answer: String,
    /// `model@node` of the member that wrote the answer.
    pub author: String,
    /// The author's model file, when known, so a renamed copy of it cannot
    /// verify the answer.
    #[serde(default)]
    pub author_digest: Option<String>,
    pub path: Via,
    /// Members that checked a solo or recalled answer.
    pub verified_by: Vec<String>,
    pub calls: usize,
    pub levels: usize,
    pub escalated: bool,
    /// Hex digest of the entry this one supersedes.
    pub parent: Option<String>,
    pub at_ms: u64,
    /// Times it has resurfaced and passed its check again.
    #[serde(default)]
    pub recalls: u32,
}

impl Decision {
    pub fn author_family(&self) -> String {
        let model = self.author.rsplit_once('@').map_or("", |(model, _)| model);
        roster::family(model)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Entry {
    Decided { key: Hash32, decision: Decision },
    Revoked { key: Hash32 },
    Recalled { key: Hash32 },
}

impl Entry {
    fn key(&self) -> Hash32 {
        match self {
            Self::Decided { key, .. } | Self::Revoked { key } | Self::Recalled { key } => *key,
        }
    }
}

/// One log line. The entry is kept as text so the chain covers exact bytes.
#[derive(Serialize, Deserialize)]
struct Line {
    link: ChainLink,
    entry: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct RouterCounters {
    /// Computed, without a model.
    pub exact: u64,
    pub recalled: u64,
    pub solo: u64,
    /// Answered by the upper tier's best model and checked.
    pub direct: u64,
    pub council: u64,
    /// Stored, solo or direct answers the verifiers turned down.
    pub refused: u64,
}

struct Live {
    decision: Decision,
    digest: Hash32,
}

#[derive(Default)]
pub struct RouterState {
    live: HashMap<Hash32, Live>,
    chain: SegmentChain,
    last_ms: u64,
    lines: usize,
    path: Option<PathBuf>,
    /// What each model has proven, from answers with a known truth.
    pub skills: Skills,
    /// Which way of answering was validated, per namespace and question shape.
    pub approaches: Approaches,
    pub counters: RouterCounters,
    /// Councils in a row that ended without a decision.
    undecided: u32,
}

/// Hash of everything that determines the answer: the namespace and the
/// whole request, with object keys in a fixed order. Only an exact repeat is
/// recognized, so an answer never crosses conversations or namespaces.
pub fn query_key(namespace: &str, request: &serde_json::Value) -> Hash32 {
    fn write(value: &serde_json::Value, out: &mut Vec<u8>) {
        match value {
            serde_json::Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push(b'{');
                for key in keys {
                    out.extend(serde_json::Value::from(key.as_str()).to_string().bytes());
                    out.push(b':');
                    write(&map[key], out);
                    out.push(b',');
                }
                out.push(b'}');
            }
            serde_json::Value::Array(items) => {
                out.push(b'[');
                for item in items {
                    write(item, out);
                    out.push(b',');
                }
                out.push(b']');
            }
            scalar => out.extend(scalar.to_string().bytes()),
        }
    }
    let mut bytes = namespace.as_bytes().to_vec();
    bytes.push(0);
    write(request, &mut bytes);
    Hash32::digest("router-query", &bytes)
}

const SKILLS: &str = "skills.json";
const APPROACHES: &str = "approaches.json";

/// Namespaces never share approaches: one tenant cannot steer another.
fn shape_key(namespace: &str, question: &str) -> String {
    let text = format!("{namespace}\0{}", approach::shape(question));
    Hash32::digest("router-shape", text.as_bytes()).to_hex()
}

/// A state file next to the log; `ok` checks its bounds.
fn load<T: Default + serde::de::DeserializeOwned>(
    log: &Path,
    name: &str,
    ok: impl Fn(&T) -> bool,
) -> Result<T> {
    let Some(bytes) = read_bounded(&log.with_file_name(name))? else {
        return Ok(T::default());
    };
    let state: T = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
    if ok(&state) {
        Ok(state)
    } else {
        Err(damaged())
    }
}

/// Best effort: a failed write loses learning, never a turn.
fn save<T: Serialize>(log: Option<&Path>, name: &str, state: &T) {
    let Some(log) = log else { return };
    let written = serde_json::to_vec(state)
        .map_err(std::io::Error::other)
        .and_then(|bytes| write_private(&log.with_file_name(name), &bytes));
    if let Err(error) = written {
        tracing::warn!(%error, name, "darm router could not save its state");
    }
}

fn damaged() -> DarmError {
    DarmError::Rejected("router decision log is damaged".into())
}

/// After this many councils in a row without a decision, a turn that already
/// has an answer usually does without one.
const FRUITLESS: u32 = 3;
/// How often it is tried again all the same, in case things have changed.
const RETRY_EVERY: u32 = 8;

impl RouterState {
    /// Whether to convene a council for a turn that already has an answer.
    pub fn council_may_help(&mut self) -> bool {
        if self.undecided < FRUITLESS {
            return true;
        }
        self.undecided = self.undecided.saturating_add(1);
        self.undecided.is_multiple_of(RETRY_EVERY)
    }

    pub fn council_ended(&mut self, decided: bool) {
        self.undecided = if decided {
            0
        } else {
            self.undecided.saturating_add(1)
        };
    }

    /// Load the log at `path`; a missing file is an empty memory. A last line
    /// cut short by a crash is dropped; any other damage stops startup.
    pub fn open(path: &Path) -> Result<Self> {
        let mut state = Self {
            path: Some(path.to_path_buf()),
            ..Self::default()
        };
        state.skills = load(path, SKILLS, Skills::in_bounds)?;
        state.approaches = load(path, APPROACHES, Approaches::in_bounds)?;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(state),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(damaged());
        }
        let complete = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let mut links = Vec::new();
        for line in bytes[..complete].split(|b| *b == b'\n') {
            if line.is_empty() {
                continue;
            }
            let line: Line = serde_json::from_slice(line).map_err(|_| damaged())?;
            let digest = Hash32::digest("router-entry", line.entry.as_bytes());
            let entry: Entry = serde_json::from_str(&line.entry).map_err(|_| damaged())?;
            if line.link.blob != digest || line.link.segment != entry.key() {
                return Err(damaged());
            }
            state.last_ms = line.link.at_ms;
            links.push(line.link);
            state.apply(entry, digest);
        }
        state.lines = links.len();
        state.chain = SegmentChain::from_links(&links).map_err(|_| damaged())?;
        if complete < bytes.len() {
            state.compact()?;
        }
        Ok(state)
    }

    fn apply(&mut self, entry: Entry, digest: Hash32) {
        match entry {
            Entry::Decided { key, decision } => {
                self.live.insert(key, Live { decision, digest });
                if self.live.len() > MAX_LIVE {
                    // Each doubling of recalls is worth a day of youth.
                    let kept_until =
                        |d: &Decision| d.at_ms + u64::from((d.recalls + 1).ilog2()) * DAY_MS;
                    let oldest = self
                        .live
                        .iter()
                        .min_by_key(|(k, l)| (kept_until(&l.decision), **k))
                        .map(|(k, _)| *k);
                    oldest.map(|k| self.live.remove(&k));
                }
            }
            Entry::Revoked { key } => {
                self.live.remove(&key);
            }
            Entry::Recalled { key } => {
                if let Some(live) = self.live.get_mut(&key) {
                    live.decision.recalls = live.decision.recalls.saturating_add(1);
                }
            }
        }
    }

    fn link(&mut self, entry: &Entry, at_ms: u64) -> Result<(String, Hash32)> {
        let text = serde_json::to_string(entry)
            .map_err(|e| DarmError::malformed("router entry", e.to_string()))?;
        let digest = Hash32::digest("router-entry", text.as_bytes());
        self.last_ms = self.last_ms.max(at_ms);
        let link = self
            .chain
            .append(entry.key(), digest, self.last_ms)
            .map_err(|_| damaged())?;
        let mut line = serde_json::to_string(&Line { link, entry: text })
            .map_err(|e| DarmError::malformed("router line", e.to_string()))?;
        line.push('\n');
        self.lines += 1;
        Ok((line, digest))
    }

    /// Rewrite the log with live entries only, as a fresh chain.
    fn compact(&mut self) -> Result<()> {
        let mut live: Vec<(Hash32, Decision)> = self
            .live
            .iter()
            .map(|(k, l)| (*k, l.decision.clone()))
            .collect();
        live.sort_by_key(|(k, d)| (d.at_ms, *k));
        self.chain = SegmentChain::default();
        self.last_ms = 0;
        self.lines = 0;
        let mut log = String::new();
        for (key, decision) in live {
            let at_ms = decision.at_ms;
            let entry = Entry::Decided { key, decision };
            let (line, digest) = self.link(&entry, at_ms)?;
            log.push_str(&line);
            self.apply(entry, digest);
        }
        if let Some(path) = &self.path {
            write_private(path, log.as_bytes())?;
        }
        Ok(())
    }

    /// Best effort: a failed write loses memory, never a turn.
    fn append(&mut self, entry: Entry, at_ms: u64) {
        let written = self.link(&entry, at_ms).and_then(|(line, digest)| {
            self.apply(entry, digest);
            if self.lines > MAX_LINES {
                return self.compact();
            }
            let Some(path) = &self.path else {
                return Ok(());
            };
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(path)?.write_all(line.as_bytes())?;
            Ok(())
        });
        if let Err(error) = written {
            tracing::warn!(%error, "darm router could not save a decision");
        }
    }

    pub fn lookup(&self, key: &Hash32, ttl_ms: u64, now_ms: u64) -> Option<&Decision> {
        self.live
            .get(key)
            .map(|l| &l.decision)
            .filter(|d| now_ms.saturating_sub(d.at_ms) <= ttl_ms)
    }

    /// Remember a checked decision, linked to the one it replaces.
    pub fn record(&mut self, key: Hash32, mut decision: Decision) {
        if decision.answer.len() > MAX_ANSWER_BYTES {
            return;
        }
        decision.question = decision.question.chars().take(MAX_QUESTION_CHARS).collect();
        decision.parent = self.live.get(&key).map(|l| l.digest.to_hex());
        let at_ms = decision.at_ms;
        self.append(Entry::Decided { key, decision }, at_ms);
    }

    pub fn revoke(&mut self, key: Hash32, now_ms: u64) {
        if self.live.contains_key(&key) {
            self.append(Entry::Revoked { key }, now_ms);
        }
    }

    /// A stored answer resurfaced and passed its check. Its age is unchanged:
    /// being asked often does not keep an answer past its time.
    pub fn recalled(&mut self, key: Hash32, now_ms: u64) {
        if self.live.contains_key(&key) {
            self.append(Entry::Recalled { key }, now_ms);
        }
    }

    pub fn habit(&self, namespace: &str, question: &str, ttl_ms: u64, now_ms: u64) -> Habit {
        let key = shape_key(namespace, question);
        self.approaches.habit(&key, ttl_ms, now_ms)
    }

    /// An answer reached by `way` was validated, or refused.
    pub fn learn(&mut self, namespace: &str, question: &str, way: &str, ok: bool, now_ms: u64) {
        let key = shape_key(namespace, question);
        self.approaches.learn(&key, way, ok, now_ms);
        save(self.path.as_deref(), APPROACHES, &self.approaches);
    }

    /// Drop an answer someone rejected, and hold it against its author.
    fn reject(&mut self, key: Hash32, now_ms: u64) {
        let Some(decision) = self.live.get(&key).map(|l| l.decision.clone()) else {
            return;
        };
        self.revoke(key, now_ms);
        let way = decision.author_family();
        self.learn(&decision.namespace, &decision.question, &way, false, now_ms);
    }

    fn matching(&self, id: Hash32) -> Vec<(Hash32, String)> {
        self.live
            .iter()
            .filter(|(_, l)| decision_id(&l.decision.namespace, &l.decision.answer) == id)
            .map(|(k, l)| (*k, l.decision.question.clone()))
            .collect()
    }

    /// Forget the answer a caller reported as unhelpful (by decision id).
    pub fn disown(&mut self, id: Hash32, now_ms: u64) {
        for (key, _) in self.matching(id) {
            self.reject(key, now_ms);
        }
    }

    /// Forget an answer the user's next message rejects.
    pub fn follow_up(&mut self, id: Hash32, next: &str, now_ms: u64) {
        for (key, question) in self.matching(id) {
            if rejects(&question, next) {
                self.reject(key, now_ms);
            }
        }
    }

    /// Forget every decision. Returns how many there were.
    pub fn clear(&mut self) -> Result<usize> {
        let held = self.live.len();
        self.live.clear();
        self.approaches = Approaches::default();
        save(self.path.as_deref(), APPROACHES, &self.approaches);
        self.compact()?;
        Ok(held)
    }

    /// Score models on answers of known truth. With `replace`, a model in
    /// `trials` starts over. Returns how many trials were taken.
    pub fn calibrate(&mut self, trials: &[Trial], replace: bool) -> usize {
        if replace {
            for trial in trials {
                self.skills.forget(&roster::family(&trial.model));
            }
        }
        let taken = trials
            .iter()
            .filter(|t| self.skills.record(&roster::family(&t.model), t))
            .count();
        save(self.path.as_deref(), SKILLS, &self.skills);
        taken
    }

    pub fn len(&self) -> usize {
        self.live.len()
    }
}

#[cfg(test)]
mod tests;
