//! What a node's council has learned, and the decisions still awaiting an
//! outcome.
//!
//! The learned state is local: it is never gossiped, so a peer cannot vote
//! its own reputation up. It is stored owner-readable only. A file that is
//! oversized, unparsable or out of bounds is never trusted: it is set aside
//! and the council starts fresh.

use crate::auto_outcome::{FOLLOW_UP_WINDOW_MS, rejects};
use darm_core::{DarmError, Hash32, Result};
use darm_council::learning::{Learned, Trace};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_PENDING: usize = 256;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

struct Pending {
    id: Hash32,
    query: String,
    trace: Trace,
    at_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct CouncilCounters {
    pub turns: u64,
    pub calls: u64,
    pub escalated: u64,
    pub synthesized: u64,
    pub reported_helped: u64,
    pub reported_hurt: u64,
}

pub struct CouncilState {
    pub learned: Learned,
    pub counters: CouncilCounters,
    pending: VecDeque<Pending>,
    path: Option<PathBuf>,
    secret: [u8; 32],
    turn: u64,
}

impl Default for CouncilState {
    fn default() -> Self {
        let mut secret = [0u8; 32];
        // Without randomness audits become predictable, not unsafe.
        if getrandom::fill(&mut secret).is_err() {
            tracing::warn!("darm council: no randomness; audit choice is predictable");
        }
        Self {
            learned: Learned::default(),
            counters: CouncilCounters::default(),
            pending: VecDeque::new(),
            path: None,
            secret,
            turn: 0,
        }
    }
}

/// The id of a decision: its namespace and answer, whitespace-insensitive.
pub fn decision_id(namespace: &str, answer: &str) -> Hash32 {
    let mut bytes = namespace.as_bytes().to_vec();
    bytes.push(0);
    bytes.extend(
        answer
            .split_whitespace()
            .flat_map(|w| w.bytes().chain(*b" ")),
    );
    Hash32::digest("council-decision", &bytes)
}

pub(crate) fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(DarmError::Rejected("council state is too large".into()));
    }
    Ok(Some(bytes))
}

/// The learned state at `path`, or `None` when there is no file yet.
fn load_learned(path: &Path) -> Result<Option<Learned>> {
    let Some(bytes) = read_bounded(path)? else {
        return Ok(None);
    };
    let mut learned: Learned = serde_json::from_slice(&bytes)
        .map_err(|_| DarmError::Rejected("council state does not parse".into()))?;
    if !learned.restore() {
        return Err(DarmError::Rejected("council state is out of bounds".into()));
    }
    Ok(Some(learned))
}

/// Move a damaged file out of the way, so the next save starts clean and the
/// damaged copy stays available for inspection.
fn set_aside(path: &Path) {
    let aside = path.with_extension("damaged");
    if let Err(error) = std::fs::rename(path, &aside) {
        tracing::warn!(%error, "darm council could not set aside its damaged state");
    }
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    // A leftover or planted file at the temporary name is never written into.
    match std::fs::remove_file(&tmp) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(&tmp)?.write_all(bytes)?;
    std::fs::rename(&tmp, path)
}

impl CouncilState {
    /// Load the learned state at `path`. A missing file is a fresh council.
    /// A damaged one is moved aside (kept for inspection) and the council
    /// starts fresh, so a bad file never stops the node.
    pub fn open(path: &Path) -> Self {
        let mut state = Self {
            path: Some(path.to_path_buf()),
            ..Self::default()
        };
        match load_learned(path) {
            Ok(Some(learned)) => state.learned = learned,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "darm council state is damaged; starting fresh");
                set_aside(path);
            }
        }
        state
    }

    /// Best effort: a failed write loses learning, never a turn.
    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        let written = serde_json::to_vec(&self.learned)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private(path, &bytes));
        if let Err(error) = written {
            tracing::warn!(%error, "darm council could not save what it learned");
        }
    }

    /// A per-turn seed that models and callers cannot predict.
    pub fn seed(&mut self, query: &str) -> [u8; 32] {
        self.turn = self.turn.wrapping_add(1);
        let mut bytes = self.secret.to_vec();
        bytes.extend(self.turn.to_le_bytes());
        bytes.extend(query.as_bytes());
        Hash32::digest("council-seed", &bytes).0
    }

    /// Hold a decision until an outcome is reported or the window passes.
    pub fn await_outcome(&mut self, id: Hash32, query: &str, trace: Trace, now_ms: u64) {
        self.expire(now_ms);
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back(Pending {
            id,
            query: query.chars().take(2_000).collect(),
            trace,
            at_ms: now_ms,
        });
    }

    fn take(&mut self, id: Hash32, now_ms: u64) -> Option<Pending> {
        self.expire(now_ms);
        let position = self.pending.iter().position(|p| p.id == id)?;
        self.pending.remove(position)
    }

    fn apply(&mut self, pending: &Pending, helped: bool) {
        self.learned.outcome(&pending.trace, helped);
        if helped {
            self.counters.reported_helped += 1;
        } else {
            self.counters.reported_hurt += 1;
        }
        self.save();
    }

    /// Report once on a decision. False if it is unknown, expired or already
    /// reported.
    pub fn report(&mut self, id: Hash32, helped: bool, now_ms: u64) -> bool {
        let Some(pending) = self.take(id, now_ms) else {
            return false;
        };
        self.apply(&pending, helped);
        true
    }

    /// Judge an earlier answer by the message that followed it.
    pub fn follow_up(&mut self, id: Hash32, follow_up: &str, now_ms: u64) {
        if let Some(pending) = self.take(id, now_ms) {
            let helped = !rejects(&pending.query, follow_up);
            self.apply(&pending, helped);
        }
    }

    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    fn expire(&mut self, now_ms: u64) {
        while self
            .pending
            .front()
            .is_some_and(|p| now_ms.saturating_sub(p.at_ms) > FOLLOW_UP_WINDOW_MS)
        {
            self.pending.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use darm_council::ternary::Trits;

    fn trace() -> Trace {
        Trace {
            input: Trits::from_text("where is the runbook"),
            author: Some("m@".into()),
            escalated: false,
        }
    }

    #[test]
    fn a_decision_is_scored_once_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("council.json");
        let mut state = CouncilState::open(&path);
        let id = decision_id("team", "the  answer");
        assert_eq!(id, decision_id("team", "the answer"));
        state.await_outcome(id, "where is the runbook", trace(), 1_000);
        assert!(state.report(id, false, 2_000));
        assert!(!state.report(id, false, 2_000), "one report per decision");

        let reopened = CouncilState::open(&path);
        assert_eq!(reopened.learned.record("m@").bad, 4);
        assert!(reopened.learned.wants_escalation(&trace().input));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_damaged_state_file_is_set_aside_and_the_council_starts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("council.json");
        let aside = dir.path().join("council.damaged");
        for bytes in [
            &b"not json"[..],
            br#"{"gate":{"units":{"u":{"counters":[99],"bias":0}}},"members":{}}"#,
        ] {
            std::fs::write(&path, bytes).unwrap();
            let mut state = CouncilState::open(&path);
            assert_eq!(state.learned.record("m@").bad, 0, "nothing trusted");
            assert!(!path.exists(), "damaged file moved aside");
            assert_eq!(std::fs::read(&aside).unwrap(), bytes, "evidence kept");
            // The fresh council saves over the old path from now on.
            state.await_outcome(
                decision_id("team", "a"),
                "where is the runbook",
                trace(),
                1_000,
            );
            state.save();
            assert!(path.exists());
            std::fs::remove_file(&aside).unwrap();
            std::fs::remove_file(&path).unwrap();
        }
    }
}
