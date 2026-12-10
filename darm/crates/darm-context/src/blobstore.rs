//! Blob bytes on disk (`blobs/aa/bb/<hex>`) or in memory. Paths are built only
//! from the hex of a 32-byte hash, so no input can name another file.

use crate::error::{ContextError, Result};
use crate::reference::ContextId;
use crate::util::io_err;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) enum BlobBackend {
    Mem(BTreeMap<ContextId, Vec<u8>>),
    Disk(PathBuf),
}

/// Create a directory tree with mode 0700 (unix).
pub(crate) fn make_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(io_err)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path).map_err(io_err)
    }
}

fn blob_path(root: &Path, id: &ContextId) -> PathBuf {
    let hex = id.0.to_hex();
    let a = hex.get(0..2).unwrap_or("00");
    let b = hex.get(2..4).unwrap_or("00");
    root.join("blobs").join(a).join(b).join(&hex)
}

/// A regular file that is not a symbolic link.
fn is_plain_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

impl BlobBackend {
    pub fn has(&self, id: &ContextId) -> bool {
        match self {
            Self::Mem(m) => m.contains_key(id),
            Self::Disk(root) => is_plain_file(&blob_path(root, id)),
        }
    }

    /// Atomic write: temp file, fsync, rename.
    pub fn write(&mut self, id: &ContextId, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Mem(m) => {
                m.insert(*id, bytes.to_vec());
                Ok(())
            }
            Self::Disk(root) => {
                let path = blob_path(root, id);
                if let Some(parent) = path.parent() {
                    make_dir(parent)?;
                }
                let tmp = path.with_extension("tmp");
                let _ = fs::remove_file(&tmp);
                let mut opts = fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                let mut f = opts.open(&tmp).map_err(io_err)?;
                f.write_all(bytes).map_err(io_err)?;
                f.sync_all().map_err(io_err)?;
                drop(f);
                fs::rename(&tmp, &path).map_err(io_err)
            }
        }
    }

    /// Read at most `max_len` bytes; `Ok(None)` when absent. A longer file is `Corrupt`.
    pub fn read(&self, id: &ContextId, max_len: u64) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Mem(m) => Ok(m.get(id).cloned()),
            Self::Disk(root) => {
                let path = blob_path(root, id);
                // SECURITY: a link in the blob tree is treated as absent.
                if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                    return Ok(None);
                }
                let f = match fs::File::open(&path) {
                    Ok(f) => f,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(io_err(e)),
                };
                let mut buf = Vec::new();
                f.take(max_len.saturating_add(1))
                    .read_to_end(&mut buf)
                    .map_err(io_err)?;
                if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_len {
                    return Err(ContextError::Corrupt("blob larger than its entry".into()));
                }
                Ok(Some(buf))
            }
        }
    }

    pub fn delete(&mut self, id: &ContextId) {
        match self {
            Self::Mem(m) => {
                m.remove(id);
            }
            Self::Disk(root) => {
                let _ = fs::remove_file(blob_path(root, id));
            }
        }
    }
}
