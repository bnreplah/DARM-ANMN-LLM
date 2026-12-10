//! Append-only journal of orchestration events.
//!
//! Frames are `len(u32 BE) | chain(16 bytes) | JSON`, where
//! `chain = BLAKE3-derive("orch-journal-frame", previous chain || JSON)[..16]`
//! and the first frame chains from 16 zero bytes. The file starts with a fixed
//! magic line. A torn tail (a crash mid-write) is dropped at open and its size
//! is reported by [`FileJournal::recovered_tail_bytes`]; a bad chain value
//! anywhere before the tail is corruption and fails closed, so deleting,
//! reordering or duplicating a frame in the middle is detected. File mode is
//! 0600, symlinks are refused, the file is locked against a second opener,
//! and it is capped (default 64 MiB; there is no compaction in v1).
//!
//! SECURITY: the chain is an integrity check against crashes and accidents,
//! NOT authentication. It uses no secret key, so anyone who can write the file
//! can forge a consistent journal, and truncating the file at a frame boundary
//! (dropping the newest events, for example a cancellation) is not detectable
//! without an external anchor. Protect the data directory (mode 0700, same
//! user) as you would the signing key; replay re-applies the CURRENT operator
//! grants and limits to every submitted plan, so a forged journal can never
//! hold more authority than the operator grants today.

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
/// Chain value in front of the first frame.
const CHAIN_START: [u8; CHECKSUM_LEN] = [0u8; CHECKSUM_LEN];
const HEADER_LEN: usize = 4 + CHECKSUM_LEN;
/// Largest single frame payload (a plan of 64 tasks with 16 KiB args fits).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
/// Default file cap.
pub const DEFAULT_MAX_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;

fn io_err(error: &std::io::Error) -> OrchError {
    // Only the error kind: never a path.
    OrchError::Journal(format!("io: {:?}", error.kind()))
}

/// Chain value of a frame: binds the payload to everything before it.
fn checksum(previous: &[u8; CHECKSUM_LEN], payload: &[u8]) -> [u8; CHECKSUM_LEN] {
    let mut input = Vec::with_capacity(CHECKSUM_LEN.saturating_add(payload.len()));
    input.extend_from_slice(previous);
    input.extend_from_slice(payload);
    let digest = Hash32::digest("orch-journal-frame", &input);
    let mut out = [0u8; CHECKSUM_LEN];
    for (slot, byte) in out.iter_mut().zip(digest.as_bytes()) {
        *slot = *byte;
    }
    out
}

fn encode_frame(previous: &[u8; CHECKSUM_LEN], event: &JournalEvent) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(event).map_err(|_| OrchError::Journal("encode".into()))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(OrchError::LimitExceeded("journal frame"));
    }
    let len =
        u32::try_from(payload.len()).map_err(|_| OrchError::LimitExceeded("journal frame"))?;
    let mut frame = Vec::with_capacity(HEADER_LEN.saturating_add(payload.len()));
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&checksum(previous, &payload));
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Result of scanning a journal image.
struct Scan {
    events: Vec<JournalEvent>,
    /// Length of the valid prefix (magic plus whole good frames).
    valid_len: usize,
    /// Chain value of the last good frame.
    chain: [u8; CHECKSUM_LEN],
}

fn scan(data: &[u8]) -> Result<Scan> {
    if data.is_empty() {
        return Ok(Scan {
            events: Vec::new(),
            valid_len: 0,
            chain: CHAIN_START,
        });
    }
    if data.len() < MAGIC.len() {
        // A torn first write: nothing valid yet.
        return if MAGIC.starts_with(data) {
            Ok(Scan {
                events: Vec::new(),
                valid_len: 0,
                chain: CHAIN_START,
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
    let mut chain = CHAIN_START;
    loop {
        let rest = data.get(pos..).unwrap_or_default();
        if rest.is_empty() {
            break;
        }
        let Some(&[b0, b1, b2, b3]) = rest.get(..4).and_then(|s| <&[u8; 4]>::try_from(s).ok())
        else {
            break;
        };
        let len = u32::from_be_bytes([b0, b1, b2, b3]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(OrchError::Journal("oversized frame".into()));
        }
        let frame_len = HEADER_LEN.saturating_add(len);
        let Some(frame) = rest.get(..frame_len) else {
            break; // torn tail
        };
        let (header, payload) = frame.split_at(HEADER_LEN);
        let at_end = pos.saturating_add(frame_len) == data.len();
        let expected = checksum(&chain, payload);
        if header.get(4..) != Some(&expected[..]) {
            if at_end {
                break; // torn last write
            }
            return Err(OrchError::Journal("checksum mismatch".into()));
        }
        let event: JournalEvent = parse_bounded(payload, MAX_FRAME_BYTES)
            .map_err(|_| OrchError::Journal("undecodable frame".into()))?;
        events.push(event);
        chain = expected;
        pos = pos.saturating_add(frame_len);
    }
    Ok(Scan {
        events,
        valid_len: pos,
        chain,
    })
}

/// Hash-chained frames, file mode 0600, size-capped, single opener.
///
/// Threat model: the file is local and semi-trusted (same user), but a
/// crash, a full disk or a stray edit must not corrupt orchestration state:
/// every frame is chained to its predecessor, parsing is bounded, the file
/// must be a regular file (not a symlink) and nothing in an error message
/// contains a path. It is not protected against a writer who can recompute
/// the chain (see the module docs).
#[derive(Debug)]
pub struct FileJournal {
    path: PathBuf,
    max_bytes: u64,
    file: Option<std::fs::File>,
    len: u64,
    chain: [u8; CHECKSUM_LEN],
    recovered_tail: u64,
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
            chain: CHAIN_START,
            recovered_tail: 0,
        };
        journal.reopen()?;
        Ok(journal)
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Bytes of a torn or corrupt final frame that were dropped when the
    /// journal was opened (0 when the file ended cleanly). Callers should
    /// log a non-zero value: it is the only trace of a lost last event.
    pub fn recovered_tail_bytes(&self) -> u64 {
        self.recovered_tail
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
        // SECURITY: the symlink check above races with `open`, so confirm
        // that the path still names the very file we hold (same device and
        // inode) before trusting or modifying it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let held = file.metadata().map_err(|e| io_err(&e))?;
            let named = std::fs::symlink_metadata(&self.path).map_err(|e| io_err(&e))?;
            if !named.file_type().is_file()
                || held.dev() != named.dev()
                || held.ino() != named.ino()
            {
                return Err(OrchError::Journal("not a regular file".into()));
            }
        }
        // A second process appending to the same journal would interleave
        // frames and break the chain: allow one opener.
        file.try_lock()
            .map_err(|_| OrchError::Journal("journal is in use".into()))?;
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
        self.recovered_tail = if valid == 0 {
            0
        } else {
            size.saturating_sub(valid)
        };
        if valid == 0 {
            file.set_len(0).map_err(|e| io_err(&e))?;
            std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(0)).map_err(|e| io_err(&e))?;
            file.write_all(MAGIC).map_err(|e| io_err(&e))?;
            valid = MAGIC.len() as u64;
        } else if valid < size {
            file.set_len(valid).map_err(|e| io_err(&e))?;
        }
        self.chain = scanned.chain;
        std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(valid)).map_err(|e| io_err(&e))?;
        self.len = valid;
        self.file = Some(file);
        Ok(())
    }
}

impl Journal for FileJournal {
    fn append(&mut self, event: &JournalEvent) -> Result<()> {
        let frame = encode_frame(&self.chain, event)?;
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
        // The chain value is the 16 bytes after the 4-byte length.
        if let Some(value) = frame
            .get(4..HEADER_LEN)
            .and_then(|s| <[u8; CHECKSUM_LEN]>::try_from(s).ok())
        {
            self.chain = value;
        }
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

    /// Split a journal image into its frames (test helper).
    fn frames(data: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut pos = MAGIC.len();
        while pos < data.len() {
            let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                as usize;
            let end = pos + HEADER_LEN + len;
            out.push(data[pos..end].to_vec());
            pos = end;
        }
        out
    }

    fn rebuild(parts: &[Vec<u8>]) -> Vec<u8> {
        let mut data = MAGIC.to_vec();
        for part in parts {
            data.extend_from_slice(part);
        }
        data
    }

    #[test]
    fn deleting_or_reordering_a_middle_frame_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let mut j = FileJournal::open(path.clone()).unwrap();
        for n in 0..5 {
            j.append(&cancelled(n)).unwrap();
        }
        drop(j);
        let original = std::fs::read(&path).unwrap();
        let parts = frames(&original);
        assert_eq!(parts.len(), 5);
        // Whole frames removed from the middle.
        let mut cut = parts.clone();
        cut.remove(2);
        std::fs::write(&path, rebuild(&cut)).unwrap();
        assert!(matches!(
            FileJournal::open(path.clone()),
            Err(OrchError::Journal(_))
        ));
        // Two frames swapped.
        let mut swapped = parts.clone();
        swapped.swap(1, 3);
        std::fs::write(&path, rebuild(&swapped)).unwrap();
        assert!(FileJournal::open(path.clone()).is_err());
        // A frame replayed in the middle (duplicated).
        let mut dup = parts.clone();
        dup.insert(2, parts[1].clone());
        std::fs::write(&path, rebuild(&dup)).unwrap();
        assert!(FileJournal::open(path.clone()).is_err());
        // The untouched image still opens.
        std::fs::write(&path, &original).unwrap();
        let mut ok = FileJournal::open(path).unwrap();
        assert_eq!(ok.replay().unwrap().len(), 5);
        assert_eq!(ok.recovered_tail_bytes(), 0);
    }

    #[test]
    fn a_dropped_tail_is_reported_not_silent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let mut j = FileJournal::open(path.clone()).unwrap();
        j.append(&cancelled(1)).unwrap();
        j.append(&cancelled(2)).unwrap();
        drop(j);
        let mut data = std::fs::read(&path).unwrap();
        let cut = data.len() - 5;
        data.truncate(cut);
        std::fs::write(&path, &data).unwrap();
        let j = FileJournal::open(path.clone()).unwrap();
        assert!(j.recovered_tail_bytes() > 0);
        drop(j);
        // Appends after recovery chain from the last good frame.
        let mut j = FileJournal::open(path.clone()).unwrap();
        assert_eq!(j.recovered_tail_bytes(), 0);
        j.append(&cancelled(3)).unwrap();
        drop(j);
        let mut j = FileJournal::open(path).unwrap();
        assert_eq!(j.replay().unwrap(), vec![cancelled(1), cancelled(3)]);
    }

    #[test]
    fn a_second_opener_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.log");
        let first = FileJournal::open(path.clone()).unwrap();
        assert!(FileJournal::open(path.clone()).is_err());
        drop(first);
        assert!(FileJournal::open(path).is_ok());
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
