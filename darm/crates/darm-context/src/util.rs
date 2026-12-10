//! Small shared helpers: bounded JSON parsing, strict base64, checksummed
//! append-only log frames. Nothing here panics on hostile input.

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use serde::de::DeserializeOwned;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;

/// Deepest JSON nesting any parser in this crate accepts.
pub const MAX_JSON_DEPTH: usize = 32;

/// True when `bytes` never nests deeper than `max_depth` brackets. String
/// aware, linear time, no allocation. Used BEFORE any `serde_json` call
/// (PLAN.md S10: serde_json stack overflow advisory).
pub fn json_depth_ok(bytes: &[u8], max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// Parse untrusted JSON: byte cap first, then depth pre-scan, then serde.
/// Threat model: `bytes` is hostile. Fails closed with `LimitExceeded` or
/// `Invalid`; never panics.
pub fn parse_json<T: DeserializeOwned>(bytes: &[u8], max_bytes: usize) -> Result<T> {
    if bytes.len() > max_bytes {
        return Err(ContextError::LimitExceeded("json too large"));
    }
    if !json_depth_ok(bytes, MAX_JSON_DEPTH) {
        return Err(ContextError::LimitExceeded("json nesting too deep"));
    }
    serde_json::from_slice(bytes).map_err(|_| ContextError::Invalid("json"))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3).saturating_mul(4));
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        let sextet = |shift: u32| -> char {
            let idx = usize::try_from((n >> shift) & 63).unwrap_or(0);
            char::from(B64.get(idx).copied().unwrap_or(b'A'))
        };
        out.push(sextet(18));
        out.push(sextet(12));
        out.push(if chunk.len() > 1 { sextet(6) } else { '=' });
        out.push(if chunk.len() > 2 { sextet(0) } else { '=' });
    }
    out
}

fn b64_val(c: u8) -> Option<u32> {
    match c {
        b'A'..=b'Z' => Some(u32::from(c.saturating_sub(b'A'))),
        b'a'..=b'z' => Some(u32::from(c.saturating_sub(b'a')).saturating_add(26)),
        b'0'..=b'9' => Some(u32::from(c.saturating_sub(b'0')).saturating_add(52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict base64 decode: canonical padding, canonical trailing bits, and the
/// encoded length is bounded BEFORE any allocation.
pub fn b64_decode(text: &str, max_encoded: usize) -> Result<Vec<u8>> {
    let raw = text.as_bytes();
    if raw.len() > max_encoded {
        return Err(ContextError::LimitExceeded("base64 too long"));
    }
    if !raw.len().is_multiple_of(4) {
        return Err(ContextError::Invalid("base64 length"));
    }
    let mut out = Vec::with_capacity((raw.len() / 4).saturating_mul(3));
    let groups = raw.chunks(4).count();
    for (gi, group) in raw.chunks(4).enumerate() {
        let last = gi.saturating_add(1) == groups;
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        for (i, &c) in group.iter().enumerate() {
            if c == b'=' {
                if !last || i < 2 {
                    return Err(ContextError::Invalid("base64 padding"));
                }
                pad = pad.saturating_add(1);
            } else if pad > 0 {
                return Err(ContextError::Invalid("base64 padding"));
            } else if let (Some(v), Some(slot)) = (b64_val(c), vals.get_mut(i)) {
                *slot = v;
            } else {
                return Err(ContextError::Invalid("base64 alphabet"));
            }
        }
        let [v0, v1, v2, v3] = vals;
        let n = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        let [_, b0, b1, b2] = n.to_be_bytes();
        match pad {
            0 => out.extend_from_slice(&[b0, b1, b2]),
            1 => {
                if b2 != 0 {
                    return Err(ContextError::Invalid("base64 trailing bits"));
                }
                out.extend_from_slice(&[b0, b1]);
            }
            _ => {
                if b1 != 0 || b2 != 0 {
                    return Err(ContextError::Invalid("base64 trailing bits"));
                }
                out.push(b0);
            }
        }
    }
    Ok(out)
}

fn frame_check(payload: &[u8]) -> [u8; 8] {
    let [a, b, c, d, e, f, g, h, ..] = Hash32::digest("ctx-log", payload).0;
    [a, b, c, d, e, f, g, h]
}

/// Open an append-only log (created 0600). Threat model: local path chosen by
/// the operator; never derived from peer input.
pub fn open_log_append(path: &Path) -> Result<File> {
    refuse_symlink(path)?;
    let mut options = OpenOptions::new();
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(io_err)
}

/// Refuse to follow a symbolic link at `path` (a missing path is fine).
///
/// SECURITY: the store directory is operator-owned, but a link planted in it
/// would redirect a 0600 log or a blob read/write elsewhere. This is a
/// best-effort check (a link swapped in between check and open is not
/// caught); the store directory must not be writable by untrusted users.
pub fn refuse_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            Err(ContextError::Io("symbolic link refused".into()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// Convert an I/O error to the crate error WITHOUT the OS message or path
/// (only the error kind), so file paths never reach logs or peers.
pub fn io_err(e: std::io::Error) -> ContextError {
    ContextError::Io(e.kind().to_string())
}

/// Append one frame `len(u32 BE) | payload | check(8)` and fsync.
pub fn append_frame(file: &mut File, payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| ContextError::LimitExceeded("frame"))?;
    let mut frame = Vec::with_capacity(payload.len().saturating_add(12));
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&frame_check(payload));
    file.write_all(&frame).map_err(io_err)?;
    file.sync_data().map_err(io_err)
}

/// Read every frame of a log. A torn tail (incomplete last frame) is
/// truncated away; a complete frame with a bad checksum, an oversize length
/// or too many frames is `Corrupt` (fail closed).
pub fn read_frames(path: &Path, max_frame: usize, max_frames: usize) -> Result<Vec<Vec<u8>>> {
    refuse_symlink(path)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(io_err)?;
    let total = file.metadata().map_err(io_err)?.len();
    let mut frames = Vec::new();
    let mut good_end = 0u64;
    loop {
        let mut head = [0u8; 4];
        match read_full(&mut file, &mut head)? {
            0 => break,
            4 => {}
            _ => break,
        }
        let len = usize::try_from(u32::from_be_bytes(head))
            .map_err(|_| ContextError::Corrupt("frame length".into()))?;
        if len > max_frame {
            return Err(ContextError::Corrupt("frame too large".into()));
        }
        let mut body = vec![0u8; len];
        if read_full(&mut file, &mut body)? < len {
            break;
        }
        let mut check = [0u8; 8];
        if read_full(&mut file, &mut check)? < 8 {
            break;
        }
        if check != frame_check(&body) {
            return Err(ContextError::Corrupt("frame checksum".into()));
        }
        if frames.len() >= max_frames {
            return Err(ContextError::Corrupt("too many frames".into()));
        }
        good_end = good_end
            .saturating_add(12)
            .saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
        frames.push(body);
    }
    if good_end < total {
        file.set_len(good_end).map_err(io_err)?;
    }
    Ok(frames)
}

fn read_full(file: &mut File, buf: &mut [u8]) -> Result<usize> {
    let mut done = 0usize;
    while done < buf.len() {
        let Some(slot) = buf.get_mut(done..) else {
            break;
        };
        let n = file.read(slot).map_err(io_err)?;
        if n == 0 {
            break;
        }
        done = done.saturating_add(n);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_scan_ignores_brackets_in_strings() {
        assert!(json_depth_ok(br#"{"a":"[[[[[[[[["}"#, 2));
        assert!(!json_depth_ok(&b"[".repeat(40), 32));
    }

    #[test]
    fn b64_roundtrip_and_strict() {
        for n in 0..40usize {
            let data: Vec<u8> = (0..n).map(|i| (i * 7 + 3) as u8).collect();
            let enc = b64_encode(&data);
            assert_eq!(b64_decode(&enc, 1000).unwrap(), data);
        }
        assert!(b64_decode("QQ=", 100).is_err());
        assert!(b64_decode("Q===", 100).is_err());
        assert!(b64_decode("QR==", 100).is_err()); // non-canonical trailing bits
        assert!(b64_decode("QQ==QQ==", 100).is_err());
        assert!(b64_decode("QUJD", 3).is_err());
    }
}
