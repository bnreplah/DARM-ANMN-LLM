//! Append-only journal of orchestration events.
//!
//! Frames are `len(u32 BE) | checksum(16 bytes of keyed BLAKE3) | JSON`.
//! The file starts with a fixed magic line. A torn tail (a crash mid-write)
//! is dropped at open; a bad checksum anywhere before the tail is corruption
//! and fails closed. File mode is 0600, symlinks are refused, and the file is
//! capped (default 64 MiB; there is no compaction in v1).

use crate::budget::Cost;
use crate::engine::FailKind;
use crate::error::{OrchError, Result};
use crate::jsonguard::{is_bounded, parse_bounded};
use crate::plan::{Plan, TaskSpec};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;

/// One state-changing fact. Replaying the events in order rebuilds the state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum JournalEvent {
    Submitted {
        run: String,
        /// Short label of the submitter, never a secret.
        owner: String,
        nonce: u64,
        at_ms: u64,
        plan: Box<Plan>,
    },
    Dispatched {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
    },
    Completed {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
        /// `darm://ctx/...` of the stored output, if any.
        output: Option<String>,
        summary: String,
        cost: Cost,
    },
    Failed {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
        kind: FailKind,
        detail: String,
        cost: Cost,
    },
    Approved {
        run: String,
        task: String,
        allow: bool,
        at_ms: u64,
    },
    /// A supervisor's validated sub-plan was spliced under `task`.
    Spliced {
        run: String,
        task: String,
        attempt: u8,
        at_ms: u64,
        cost: Cost,
        new_tasks: Vec<TaskSpec>,
    },
    Cancelled {
        run: String,
        at_ms: u64,
    },
    /// The whole run failed outside any task (wall-clock budget).
    RunFailed {
        run: String,
        at_ms: u64,
        reason: String,
    },
}

pub trait Journal: Send {
    fn append(&mut self, event: &JournalEvent) -> Result<()>;
    fn replay(&mut self) -> Result<Vec<JournalEvent>>;
}

const MAGIC: &[u8] = b"darm-orch-journal/1\n";
const CHECKSUM_LEN: usize = 16;
const HEADER_LEN: usize = 4 + CHECKSUM_LEN;
/// Largest single frame payload (a plan of 64 tasks with 16 KiB args fits).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
/// Default file cap.
pub const DEFAULT_MAX_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;

fn io_err(error: &std::io::Error) -> OrchError {
    // Only the error kind: never a path.
    OrchError::Journal(format!("io: {:?}", error.kind()))
}

fn checksum(payload: &[u8]) -> [u8; CHECKSUM_LEN] {
    let digest = Hash32::digest("orch-journal-frame", payload);
    let mut out = [0u8; CHECKSUM_LEN];
    out.copy_from_slice(&digest.as_bytes()[..CHECKSUM_LEN]);
    out
}

fn encode_frame(event: &JournalEvent) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(event).map_err(|_| OrchError::Journal("encode".into()))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(OrchError::LimitExceeded("journal frame"));
    }
    let len =
        u32::try_from(payload.len()).map_err(|_| OrchError::LimitExceeded("journal frame"))?;
    let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&checksum(&payload));
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Result of scanning a journal image.
struct Scan {
    events: Vec<JournalEvent>,
    /// Length of the valid prefix (magic plus whole good frames).
    valid_len: usize,
}

fn scan(data: &[u8]) -> Result<Scan> {
    if data.is_empty() {
        return Ok(Scan {
            events: Vec::new(),
            valid_len: 0,
        });
    }
    if data.len() < MAGIC.len() {
        // A torn first write: nothing valid yet.
        return if MAGIC.starts_with(data) {
            Ok(Scan {
                events: Vec::new(),
                valid_len: 0,
            })
        } else {
            Err(OrchError::Journal("bad magic".into()))
        };
    }
    if !data.starts_with(MAGIC) {
        return Err(OrchError::Journal("bad magic".into()));
    }
    let mut events = Vec::new();
    let mut pos = MAGIC.len();
    loop {
        let rest = &data[pos..];
        if rest.is_empty() {
            break;
        }
        let Some(len_bytes) = rest.get(..4) else {
            break;
        };
        let len =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(OrchError::Journal("oversized frame".into()));
        }
        let Some(frame) = rest.get(..HEADER_LEN + len) else {
            break; // torn tail
        };
        let (header, payload) = frame.split_at(HEADER_LEN);
        let at_end = pos + HEADER_LEN + len == data.len();
        if header[4..] != checksum(payload) {
            if at_end {
                break; // torn last write
            }
            return Err(OrchError::Journal("checksum mismatch".into()));
        }
        let event: JournalEvent = parse_bounded(payload, MAX_FRAME_BYTES)
            .map_err(|_| OrchError::Journal("undecodable frame".into()))?;
        events.push(event);
        pos += HEADER_LEN + len;
    }
    Ok(Scan {
        events,
        valid_len: pos,
    })
}

/// Checksummed frames, file mode 0600, size-capped.
///
/// Threat model: the file is local and semi-trusted (same user), but a
/// crash, a full disk or a stray edit must not corrupt orchestration state:
/// every frame is checksummed, parsing is bounded, and nothing in an error
/// message contains a path.
#[derive(Debug)]
pub struct FileJournal {
    path: PathBuf,
    max_bytes: u64,
    file: Option<std::fs::File>,
    len: u64,
}

impl FileJournal {
    /// Open or create the journal. Refuses symlinks; drops a torn tail.
    pub fn open(path: PathBuf) -> Result<Self> {
        Self::with_cap(path, DEFAULT_MAX_JOURNAL_BYTES)
    }

    pub fn with_cap(path: PathBuf, max_bytes: u64) -> Result<Self> {
        let mut journal = Self {
            path,
            max_bytes,
            file: None,
            len: 0,
        };
        journal.reopen()?;
        Ok(journal)
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn reopen(&mut self) -> Result<()> {
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && !meta.file_type().is_file()
        {
            return Err(OrchError::Journal("not a regular file".into()));
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&self.path).map_err(|e| io_err(&e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| io_err(&e))?;
        }
        let size = file.metadata().map_err(|e| io_err(&e))?.len();
        if size > self.max_bytes.saturating_add(MAX_FRAME_BYTES as u64) {
            return Err(OrchError::Journal("file over cap".into()));
        }
        let mut data = Vec::new();
        (&mut file)
            .take(size)
            .read_to_end(&mut data)
            .map_err(|e| io_err(&e))?;
        let scanned = scan(&data)?;
        let mut valid = scanned.valid_len as u64;
        if valid == 0 {
            file.set_len(0).map_err(|e| io_err(&e))?;
            std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0)).map_err(|e| io_err(&e))?;
            file.write_all(MAGIC).map_err(|e| io_err(&e))?;
            valid = MAGIC.len() as u64;
        } else if valid < size {
            file.set_len(valid).map_err(|e| io_err(&e))?;
        }
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(valid)).map_err(|e| io_err(&e))?;
        self.len = valid;
        self.file = Some(file);
        Ok(())
    }
}

impl Journal for FileJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<()> {
        let frame = encode_frame(event)?;
        let new_len = self
            .len
            .checked_add(frame.len() as u64)
            .ok_or(OrchError::LimitExceeded("journal size"))?;
        if new_len > self.max_bytes {
            return Err(OrchError::LimitExceeded("journal size"));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| OrchError::Journal("closed".into()))?;
        file.write_all(&frame).map_err(|e| io_err(&e))?;
        file.sync_data().map_err(|e| io_err(&e))?;
        self.len = new_len;
        Ok(())
    }

    fn replay(&mut self) -> Result<Vec<JournalEvent>> {
        let mut file = std::fs::File::open(&self.path).map_err(|e| io_err(&e))?;
        let mut data = Vec::new();
        (&mut file)
            .take(self.len)
            .read_to_end(&mut data)
            .map_err(|e| io_err(&e))?;
        Ok(scan(&data)?.events)
    }
}

#[derive(Debug, Default)]
pub struct MemoryJournal {
    events: Vec<JournalEvent>,
}

impl MemoryJournal {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Journal for MemoryJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<()> {
        // Same frame limit as the file journal, so tests see the same limits.
        if !is_bounded(
            &serde_json::to_vec(event).unwrap_or_default(),
            MAX_FRAME_BYTES,
        ) {
            return Err(OrchError::LimitExceeded("journal frame"));
        }
        self.events.push(event.clone());
        Ok(())
    }
    fn replay(&mut self) -> Result<Vec<JournalEvent>> {
        Ok(self.events.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cancelled(n: u64) -> JournalEvent {
        JournalEvent::Cancelled {
            run: format!("r{n}"),
            at_ms: n,
        }
    }

    #[test]
    fn append_replay_roundtrip_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let mut j = FileJournal::open(path.clone()).unwrap();
        for n in 0..5 {
            j.append(&cancelled(n)).unwrap();
        }
        assert_eq!(j.replay().unwrap().len(), 5);
        drop(j);
        let mut again = FileJournal::open(path.clone()).unwrap();
        assert_eq!(
            again.replay().unwrap(),
            (0..5).map(cancelled).collect::<Vec<_>>()
        );
        again.append(&cancelled(9)).unwrap();
        assert_eq!(again.replay().unwrap().len(), 6);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn torn_tail_is_dropped_and_appends_continue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let mut j = FileJournal::open(path.clone()).unwrap();
        j.append(&cancelled(1)).unwrap();
        j.append(&cancelled(2)).unwrap();
        drop(j);
        let mut data = std::fs::read(&path).unwrap();
        data.truncate(data.len() - 7);
        std::fs::write(&path, &data).unwrap();
        let mut j = FileJournal::open(path.clone()).unwrap();
        assert_eq!(j.replay().unwrap(), vec![cancelled(1)]);
        j.append(&cancelled(3)).unwrap();
        drop(j);
        let mut j = FileJournal::open(path).unwrap();
        assert_eq!(j.replay().unwrap(), vec![cancelled(1), cancelled(3)]);
    }

    #[test]
    fn corruption_before_the_tail_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let mut j = FileJournal::open(path.clone()).unwrap();
        for n in 0..3 {
            j.append(&cancelled(n)).unwrap();
        }
        drop(j);
        let mut data = std::fs::read(&path).unwrap();
        data[MAGIC.len() + HEADER_LEN + 3] ^= 0x55;
        std::fs::write(&path, &data).unwrap();
        assert!(matches!(
            FileJournal::open(path),
            Err(OrchError::Journal(_))
        ));
    }

    #[test]
    fn size_cap_and_foreign_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = FileJournal::with_cap(dir.path().join("small.log"), 200).unwrap();
        let mut hit_cap = false;
        for n in 0..50 {
            if j.append(&cancelled(n)).is_err() {
                hit_cap = true;
                break;
            }
        }
        assert!(hit_cap);
        let foreign = dir.path().join("other.log");
        std::fs::write(&foreign, b"not a journal at all, definitely").unwrap();
        assert!(FileJournal::open(foreign).is_err());
        assert!(FileJournal::open(dir.path().to_path_buf()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.log");
        std::fs::write(&target, b"").unwrap();
        let link = dir.path().join("link.log");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(FileJournal::open(link).is_err());
    }

    #[test]
    fn random_bytes_never_panic_the_scanner() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        for round in 0..200 {
            let mut data = if round % 2 == 0 {
                MAGIC.to_vec()
            } else {
                Vec::new()
            };
            for _ in 0..(round * 3) {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                data.push((seed >> 33) as u8);
            }
            let _ = scan(&data);
        }
    }
}
