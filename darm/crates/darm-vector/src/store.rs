//! Persistence: one append-only, checksummed log with replay.
//!
//! File `vector.log` in the data directory (dir mode 0700, file mode 0600):
//!
//! ```text
//! "DARMVEC1" || u32 BE version
//! frame*: u32 BE len || u32 BE len_check || kind(u8) || body
//!         || 32-byte BLAKE3(kind || body)
//!         (len counts kind and body; len_check is the first 4 bytes of
//!         BLAKE3(len bytes), so a flipped length is never mistaken for a
//!         torn tail)
//! ```
//!
//! Kinds: 1 Upsert, 2 Remove, 3 Drop, 4 Create. Replay verifies every frame.
//! A torn tail (an incomplete last frame, a last frame whose checksum is
//! wrong and which ends exactly at end of file, or a tail of zero bytes) is
//! truncated. Any other bad
//! frame is `Corrupt` and nothing is skipped. `compact` rewrites live data to
//! a temporary file, fsyncs, and renames over the log.
//!
//! Durability: appended frames reach the OS but are not fsynced one by one;
//! call [`VectorDb::sync`]. `compact` always fsyncs.

use crate::db::{CollectionSpec, Op, VectorDb};
use crate::error::{Result, VectorError};
use crate::jsonguard;
use crate::limits::VectorLimits;
use crate::path::CollectionPath;
use crate::record::RecordBody;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"DARMVEC1";
const VERSION: u32 = 1;
const HEADER_LEN: u64 = 12;
const MAX_FRAME: usize = 1024 * 1024;
const MAX_SPEC_JSON: usize = 64 * 1024;
const LOG_NAME: &str = "vector.log";
const TMP_NAME: &str = "vector.log.tmp";
const LOCK_NAME: &str = "vector.lock";

const KIND_UPSERT: u8 = 1;
const KIND_REMOVE: u8 = 2;
const KIND_DROP: u8 = 3;
const KIND_CREATE: u8 = 4;

fn io(error: &std::io::Error) -> VectorError {
    VectorError::Io(error.kind().to_string())
}

fn corrupt(msg: &str) -> VectorError {
    VectorError::Corrupt(msg.to_string())
}

/// Open append handle plus bookkeeping.
#[derive(Debug)]
pub(crate) struct Log {
    file: File,
    dir: PathBuf,
    len: u64,
    max_len: u64,
    broken: bool,
    _lock: File,
}

impl Log {
    /// Append one already-encoded frame. On a failed write the file is cut
    /// back to its previous length; if even that fails the log refuses all
    /// further writes (fail closed) until the database is reopened.
    pub(crate) fn append(&mut self, frame: &[u8]) -> Result<()> {
        if self.broken {
            return Err(VectorError::Io("log is in a failed state; reopen".into()));
        }
        let new_len = self
            .len
            .saturating_add(u64::try_from(frame.len()).unwrap_or(u64::MAX));
        if new_len > self.max_len {
            return Err(VectorError::LimitExceeded("log size (run compact)"));
        }
        if let Err(error) = self.file.write_all(frame) {
            // SECURITY: cut the partial frame off AND move the write cursor
            // back. Truncating alone leaves the cursor past the end, so the
            // next append would leave a zero-filled hole in the middle of
            // the log, which replay rejects as corruption.
            let restored = self.file.set_len(self.len).is_ok()
                && self.file.seek(SeekFrom::Start(self.len)).is_ok();
            if !restored {
                self.broken = true;
            }
            return Err(io(&error));
        }
        self.len = new_len;
        Ok(())
    }
}

fn frame(kind: u8, body: &[u8]) -> Result<Vec<u8>> {
    let inner = body.len().saturating_add(1);
    if inner > MAX_FRAME {
        return Err(VectorError::LimitExceeded("log frame"));
    }
    let len = u32::try_from(inner).map_err(|_| VectorError::LimitExceeded("log frame"))?;
    let mut out = Vec::with_capacity(inner.saturating_add(40));
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&len_check(&len.to_be_bytes()));
    out.push(kind);
    out.extend_from_slice(body);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[kind]);
    hasher.update(body);
    out.extend_from_slice(hasher.finalize().as_bytes());
    Ok(out)
}

fn len_check(len_bytes: &[u8; 4]) -> [u8; 4] {
    let digest = blake3::hash(len_bytes);
    let mut out = [0u8; 4];
    out.copy_from_slice(digest.as_bytes().get(..4).unwrap_or(&[0; 4]));
    out
}

fn put_str16(out: &mut Vec<u8>, text: &str) -> Result<()> {
    let len = u16::try_from(text.len()).map_err(|_| VectorError::LimitExceeded("string"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(text.as_bytes());
    Ok(())
}

/// Encode a validated op as a log frame.
pub(crate) fn encode_op(op: &Op) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    match op {
        Op::Create { path, spec } => {
            put_str16(&mut body, path.as_str())?;
            body.extend_from_slice(
                &serde_json::to_vec(spec).map_err(|e| VectorError::Io(e.to_string()))?,
            );
            frame(KIND_CREATE, &body)
        }
        Op::Drop { path } => {
            put_str16(&mut body, path.as_str())?;
            frame(KIND_DROP, &body)
        }
        Op::Upsert {
            path, body: record, ..
        } => {
            put_str16(&mut body, path.as_str())?;
            body.extend_from_slice(&record.canonical()?);
            frame(KIND_UPSERT, &body)
        }
        Op::Remove { path, key } => {
            put_str16(&mut body, path.as_str())?;
            put_str16(&mut body, key)?;
            frame(KIND_REMOVE, &body)
        }
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn str16(&mut self) -> Result<&'a str> {
        let (head, rest) = self.0.split_at_checked(2).ok_or_else(|| corrupt("frame"))?;
        let len = usize::from(u16::from_be_bytes([
            *head.first().ok_or_else(|| corrupt("frame"))?,
            *head.get(1).ok_or_else(|| corrupt("frame"))?,
        ]));
        let (text, rest) = rest.split_at_checked(len).ok_or_else(|| corrupt("frame"))?;
        self.0 = rest;
        std::str::from_utf8(text).map_err(|_| corrupt("utf8"))
    }
}

/// Decode a verified frame into a validated op for `db`.
fn decode_op(db: &VectorDb, kind: u8, body: &[u8]) -> Result<Option<Op>> {
    let mut cursor = Cursor(body);
    let path = CollectionPath::parse(cursor.str16()?)?;
    match kind {
        KIND_CREATE => {
            let spec: CollectionSpec = jsonguard::parse_bounded(cursor.0, MAX_SPEC_JSON, 8)
                .map_err(VectorError::Corrupt)?;
            db.prepare_create(&path, spec)
        }
        KIND_DROP => {
            if cursor.0.is_empty() {
                Ok(Some(Op::Drop { path }))
            } else {
                Err(corrupt("trailing bytes"))
            }
        }
        KIND_UPSERT => {
            let record = RecordBody::from_canonical(cursor.0)?;
            Ok(db.prepare_upsert(&path, record)?.0)
        }
        KIND_REMOVE => {
            let key = cursor.str16()?.to_string();
            if cursor.0.is_empty() {
                Ok(Some(Op::Remove { path, key }))
            } else {
                Err(corrupt("trailing bytes"))
            }
        }
        _ => Err(corrupt("unknown frame kind")),
    }
}

fn header() -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&VERSION.to_be_bytes());
    out
}

#[cfg(unix)]
fn create_dir_private(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| io(&e))?;
    let meta = std::fs::metadata(dir).map_err(|e| io(&e))?;
    if !meta.is_dir() {
        return Err(VectorError::Io("not a directory".into()));
    }
    // SECURITY: only tighten a directory that is (or is about to be) ours:
    // empty, or already holding a store. A foreign populated directory (for
    // example a shared data dir) keeps its mode; our files are 0600 anyway.
    if meta.permissions().mode() & 0o077 != 0 && is_empty_or_store(dir) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io(&e))?;
    }
    Ok(())
}

/// True when `dir` is empty or contains this crate's log or lock file.
#[cfg(unix)]
fn is_empty_or_store(dir: &Path) -> bool {
    if dir.join(LOG_NAME).exists() || dir.join(LOCK_NAME).exists() {
        return true;
    }
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none())
}

/// Refuse to open `path` through a symbolic link (a planted link in the data
/// directory could redirect the log or lock to another file).
fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(VectorError::Io("refusing to follow a symbolic link".into()))
        }
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn create_dir_private(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| io(&e))
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn sync_dir(dir: &Path) {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
}

enum FrameRead {
    Frame { kind: u8, body: Vec<u8>, end: u64 },
    Torn,
}

/// True when everything from the reader to the end is zero bytes (a crash
/// on some filesystems leaves a zero-filled tail).
fn rest_is_zero(reader: &mut impl Read, mut remaining: u64) -> Result<bool> {
    let mut chunk = [0u8; 4096];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(4096)).unwrap_or(4096);
        let Some(buf) = chunk.get_mut(..want) else {
            return Ok(false);
        };
        reader.read_exact(buf).map_err(|e| io(&e))?;
        if buf.iter().any(|b| *b != 0) {
            return Ok(false);
        }
        remaining = remaining.saturating_sub(u64::try_from(want).unwrap_or(4096));
    }
    Ok(true)
}

fn read_frame(reader: &mut impl Read, offset: u64, file_len: u64) -> Result<FrameRead> {
    let remaining = file_len.saturating_sub(offset);
    if remaining < 8 {
        return Ok(FrameRead::Torn);
    }
    let mut prefix = [0u8; 8];
    reader.read_exact(&mut prefix).map_err(|e| io(&e))?;
    let (len_bytes, check) = prefix.split_at(4);
    let len_arr: [u8; 4] = len_bytes.try_into().map_err(|_| corrupt("frame"))?;
    if check != len_check(&len_arr) {
        return if rest_is_zero_after(&prefix, reader, remaining)? {
            Ok(FrameRead::Torn)
        } else {
            Err(corrupt("frame length check"))
        };
    }
    let len = usize::try_from(u32::from_be_bytes(len_arr)).unwrap_or(usize::MAX);
    if len == 0 || len > MAX_FRAME {
        return Err(corrupt("frame length"));
    }
    let total = 8u64.saturating_add(len as u64).saturating_add(32);
    if total > remaining {
        return Ok(FrameRead::Torn);
    }
    let mut inner = vec![0u8; len];
    reader.read_exact(&mut inner).map_err(|e| io(&e))?;
    let mut checksum = [0u8; 32];
    reader.read_exact(&mut checksum).map_err(|e| io(&e))?;
    let end = offset.saturating_add(total);
    if blake3::hash(&inner).as_bytes() != &checksum {
        return if end == file_len {
            Ok(FrameRead::Torn)
        } else {
            Err(corrupt("checksum mismatch before end of log"))
        };
    }
    let kind = inner.first().copied().ok_or_else(|| corrupt("frame"))?;
    let body = inner.get(1..).unwrap_or_default().to_vec();
    Ok(FrameRead::Frame { kind, body, end })
}

fn rest_is_zero_after(prefix: &[u8; 8], reader: &mut impl Read, remaining: u64) -> Result<bool> {
    if prefix.iter().any(|b| *b != 0) {
        return Ok(false);
    }
    rest_is_zero(reader, remaining.saturating_sub(8))
}

/// Consume frames from `reader` (positioned after the header) into `db`.
/// Returns the offset of the end of the last valid frame; a torn tail stops
/// the loop, anything else bad is `Corrupt`.
fn replay_frames(db: &mut VectorDb, reader: &mut impl Read, file_len: u64) -> Result<u64> {
    let mut offset = HEADER_LEN;
    while offset < file_len {
        match read_frame(reader, offset, file_len)? {
            FrameRead::Frame { kind, body, end } => {
                if let Some(op) = decode_op(db, kind, &body)
                    .map_err(|e| VectorError::Corrupt(format!("replay: {e}")))?
                {
                    db.apply(op);
                }
                offset = end;
            }
            FrameRead::Torn => break,
        }
    }
    Ok(offset)
}

fn check_header(reader: &mut impl Read) -> Result<()> {
    let want = header();
    let mut seen = vec![0u8; want.len()];
    reader.read_exact(&mut seen).map_err(|e| io(&e))?;
    if seen.get(..8) != want.get(..8) {
        return Err(corrupt("bad magic"));
    }
    if seen != want {
        return Err(corrupt("unsupported store version"));
    }
    Ok(())
}

/// Replay `file` into `db`; returns the valid length (after truncation).
fn replay(db: &mut VectorDb, file: &mut File) -> Result<u64> {
    let file_len = file.metadata().map_err(|e| io(&e))?.len();
    let want = header();
    if file_len < HEADER_LEN {
        let mut have = Vec::new();
        file.seek(SeekFrom::Start(0)).map_err(|e| io(&e))?;
        file.read_to_end(&mut have).map_err(|e| io(&e))?;
        if !want.starts_with(&have) {
            return Err(corrupt("bad header"));
        }
        file.set_len(0).map_err(|e| io(&e))?;
        file.seek(SeekFrom::Start(0)).map_err(|e| io(&e))?;
        file.write_all(&want).map_err(|e| io(&e))?;
        file.sync_all().map_err(|e| io(&e))?;
        return Ok(HEADER_LEN);
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| io(&e))?;
    let mut reader = BufReader::new(&*file);
    check_header(&mut reader)?;
    let offset = replay_frames(db, &mut reader, file_len)?;
    drop(reader);
    if offset < file_len {
        file.set_len(offset).map_err(|e| io(&e))?;
        file.sync_all().map_err(|e| io(&e))?;
    }
    Ok(offset)
}

fn acquire_lock(dir: &Path) -> Result<File> {
    reject_symlink(&dir.join(LOCK_NAME))?;
    let lock = private_options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_NAME))
        .map_err(|e| io(&e))?;
    lock.try_lock()
        .map_err(|_| VectorError::Io("store is open in another process".into()))?;
    Ok(lock)
}

impl VectorDb {
    /// Open (or create) a database. `None` is in-memory.
    ///
    /// With a directory: creates it with mode 0700, takes an exclusive lock,
    /// replays the log (see module docs for torn-tail rules), and keeps the
    /// log open for appends. A newer on-disk version fails without touching
    /// the files. Limits are clamped to the hard ceilings; replay re-validates
    /// every record, so a limit lowered below existing data fails closed with
    /// `Corrupt("replay: ...")` instead of loading oversized data.
    ///
    /// Threat model: the directory content is semi-trusted (checksummed, not
    /// authenticated) and is fully re-validated; the path is operator input.
    ///
    /// SECURITY: an empty directory or an existing store is tightened to mode
    /// 0700; any other populated directory keeps its mode. `vector.log` and
    /// `vector.lock` are created 0600 and are refused if they are symbolic
    /// links. Do not point this at a directory shared with other programs.
    pub fn open(dir: Option<PathBuf>, limits: VectorLimits) -> Result<VectorDb> {
        let limits = limits.clamped();
        let mut db = VectorDb::empty(limits);
        let Some(dir) = dir else {
            return Ok(db);
        };
        create_dir_private(&dir)?;
        let lock = acquire_lock(&dir)?;
        let log_path = dir.join(LOG_NAME);
        reject_symlink(&log_path)?;
        let mut file = private_options()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&log_path)
            .map_err(|e| io(&e))?;
        let len = replay(&mut db, &mut file)?;
        file.seek(SeekFrom::Start(len)).map_err(|e| io(&e))?;
        let max_len = limits
            .max_total_bytes
            .saturating_mul(2)
            .saturating_add(64 * 1024 * 1024);
        db.log = Some(Log {
            file,
            dir: dir.clone(),
            len,
            max_len,
            broken: false,
            _lock: lock,
        });
        db.dir = Some(dir);
        Ok(db)
    }

    /// fsync the log (no-op in memory).
    pub fn sync(&mut self) -> Result<()> {
        match self.log.as_mut() {
            Some(log) => log.file.sync_data().map_err(|e| io(&e)),
            None => Ok(()),
        }
    }

    /// Rewrite live data into a fresh log (parents before children, records
    /// in key order), fsync, rename over the old log, fsync the directory.
    /// Commitments are unchanged by this. No-op in memory.
    pub fn compact(&mut self) -> Result<()> {
        let Some(log) = self.log.as_ref() else {
            return Ok(());
        };
        let dir = log.dir.clone();
        let tmp_path = dir.join(TMP_NAME);
        let _ = std::fs::remove_file(&tmp_path);
        let mut tmp = private_options()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|e| io(&e))?;
        let written = self.write_snapshot(&mut tmp).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp_path);
        })?;
        tmp.sync_all().map_err(|e| io(&e))?;
        drop(tmp);
        std::fs::rename(&tmp_path, dir.join(LOG_NAME)).map_err(|e| io(&e))?;
        sync_dir(&dir);
        let reopened = OpenOptions::new()
            .append(true)
            .read(true)
            .open(dir.join(LOG_NAME));
        let file = match reopened {
            Ok(file) => file,
            Err(error) => {
                // SECURITY: the old handle now points at the replaced (unlinked)
                // log; appending to it would silently lose data. Fail closed
                // until the database is reopened.
                if let Some(log) = self.log.as_mut() {
                    log.broken = true;
                }
                return Err(io(&error));
            }
        };
        if let Some(log) = self.log.as_mut() {
            log.file = file;
            log.len = written;
            log.broken = false;
        }
        Ok(())
    }

    fn write_snapshot(&self, out: &mut File) -> Result<u64> {
        let mut written = 0u64;
        let mut put = |bytes: &[u8]| -> Result<()> {
            out.write_all(bytes).map_err(|e| io(&e))?;
            written = written.saturating_add(bytes.len() as u64);
            Ok(())
        };
        put(&header())?;
        for (path, coll) in &self.colls {
            put(&encode_op(&Op::Create {
                path: path.clone(),
                spec: coll.spec.clone(),
            })?)?;
            for stored in coll.records.values() {
                put(&encode_op(&Op::Upsert {
                    path: path.clone(),
                    body: stored.body.clone(),
                    id: stored.id,
                    size: stored.size,
                })?)?;
            }
        }
        Ok(written)
    }

    /// Replay arbitrary log bytes into a fresh in-memory database (used by
    /// tests and tools). Never panics; torn tails are tolerated as on open.
    pub fn replay_bytes(bytes: &[u8], limits: VectorLimits) -> Result<VectorDb> {
        let mut db = VectorDb::empty(limits.clamped());
        let len = bytes.len() as u64;
        let mut cursor = std::io::Cursor::new(bytes);
        if len < HEADER_LEN {
            return if header().starts_with(bytes) {
                Ok(db)
            } else {
                Err(corrupt("bad header"))
            };
        }
        check_header(&mut cursor)?;
        replay_frames(&mut db, &mut cursor, len)?;
        Ok(db)
    }
}
