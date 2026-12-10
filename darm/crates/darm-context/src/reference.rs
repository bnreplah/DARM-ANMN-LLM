//! `darm://ctx/<hex>[#range]` references (grammar: architecture B.2).

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use darm_core::canonical::Canonical;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const REF_PREFIX: &str = "darm://ctx/";
pub const MAX_REF_CHARS: usize = 128;

/// Blob id (`ctx-blob` hash). A hash is a name, never a capability: every read still goes through the namespace policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContextId(pub Hash32);

impl fmt::Display for ContextId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_hex())
    }
}

/// Sub-range of a blob; validated by the parser and `is_valid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefRange {
    /// Half-open byte range.
    Bytes {
        start: u64,
        end: u64,
    },
    /// 1-based inclusive line range.
    Lines {
        start: u32,
        end: u32,
    },
    Chunk(u32),
}

/// A reference to a blob or a range of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextRef {
    pub id: ContextId,
    pub range: Option<RefRange>,
}

impl ContextId {
    /// Parse exactly 64 lowercase hex characters.
    pub fn parse_hex(s: &str) -> Result<Self> {
        let ok = s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !ok {
            return Err(ContextError::BadRef("id".into()));
        }
        Hash32::from_hex(s)
            .map(Self)
            .map_err(|_| ContextError::BadRef("id".into()))
    }
}

fn parse_num(s: &str) -> Result<u64> {
    let ok = !s.is_empty()
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    if !ok {
        return Err(ContextError::BadRef("number".into()));
    }
    s.parse::<u64>()
        .map_err(|_| ContextError::BadRef("number".into()))
}

fn parse_pair(s: &str) -> Result<(u64, u64)> {
    let (a, b) = s
        .split_once('-')
        .ok_or_else(|| ContextError::BadRef("range".into()))?;
    Ok((parse_num(a)?, parse_num(b)?))
}

fn parse_range(frag: &str) -> Result<RefRange> {
    let bad = || ContextError::BadRef("range".into());
    if let Some(v) = frag.strip_prefix("bytes=") {
        let (start, end) = parse_pair(v)?;
        if start >= end {
            return Err(bad());
        }
        Ok(RefRange::Bytes { start, end })
    } else if let Some(v) = frag.strip_prefix("lines=") {
        let (start, end) = parse_pair(v)?;
        if start == 0 || start > end {
            return Err(bad());
        }
        let start = u32::try_from(start).map_err(|_| bad())?;
        let end = u32::try_from(end).map_err(|_| bad())?;
        Ok(RefRange::Lines { start, end })
    } else if let Some(v) = frag.strip_prefix("chunk=") {
        let n = u32::try_from(parse_num(v)?).map_err(|_| bad())?;
        Ok(RefRange::Chunk(n))
    } else {
        Err(bad())
    }
}

impl RefRange {
    /// Canonical encoding used inside hashed rows (domain separated by the caller).
    pub fn encode(&self, enc: &mut Canonical) {
        match *self {
            RefRange::Bytes { start, end } => {
                enc.u8(1).u64(start).u64(end);
            }
            RefRange::Lines { start, end } => {
                enc.u8(2).u32(start).u32(end);
            }
            RefRange::Chunk(n) => {
                enc.u8(3).u32(n);
            }
        }
    }

    /// Structural validity (same rules the parser enforces).
    pub fn is_valid(&self) -> bool {
        match *self {
            RefRange::Bytes { start, end } => start < end,
            RefRange::Lines { start, end } => start >= 1 && start <= end,
            RefRange::Chunk(_) => true,
        }
    }
}

impl ContextRef {
    pub fn encode(&self, enc: &mut Canonical) {
        enc.fixed32(self.id.0.as_bytes());
        match &self.range {
            None => {
                enc.u8(0);
            }
            Some(r) => {
                enc.u8(1);
                r.encode(enc);
            }
        }
    }
}

impl FromStr for ContextRef {
    type Err = ContextError;
    /// Strict: no whitespace, no percent-decoding, one fragment at most,
    /// at most [`MAX_REF_CHARS`] characters, canonical decimal numbers.
    /// Threat model: `s` is hostile; every branch returns `BadRef`, none panics.
    fn from_str(s: &str) -> Result<Self> {
        if s.len() > MAX_REF_CHARS {
            return Err(ContextError::BadRef("too long".into()));
        }
        let rest = s
            .strip_prefix(REF_PREFIX)
            .ok_or_else(|| ContextError::BadRef("prefix".into()))?;
        let (hex, frag) = match rest.split_once('#') {
            Some((h, f)) => (h, Some(f)),
            None => (rest, None),
        };
        let id = ContextId::parse_hex(hex)?;
        let range = match frag {
            None => None,
            Some(f) => Some(parse_range(f)?),
        };
        Ok(Self { id, range })
    }
}

impl fmt::Display for ContextRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{REF_PREFIX}{}", self.id)?;
        match self.range {
            None => Ok(()),
            Some(RefRange::Bytes { start, end }) => write!(f, "#bytes={start}-{end}"),
            Some(RefRange::Lines { start, end }) => write!(f, "#lines={start}-{end}"),
            Some(RefRange::Chunk(n)) => write!(f, "#chunk={n}"),
        }
    }
}

fn is_ref_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'#' | b'=' | b'-')
}

/// Byte ranges of at most `max` non-overlapping references, ascending.
/// Never recurses into anything it finds. A candidate is the maximal run of
/// reference characters after the prefix (so `...ab#bytes=5-2` is rejected as
/// a whole rather than truncated). Threat model: `text` is hostile; work is
/// linear in `text.len()` and the result is capped at `max`.
pub fn find_refs(text: &str, max: usize) -> Vec<(std::ops::Range<usize>, ContextRef)> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while out.len() < max {
        let Some(rel) = text.get(from..).and_then(|t| t.find(REF_PREFIX)) else {
            break;
        };
        let start = from.saturating_add(rel);
        let after = start.saturating_add(REF_PREFIX.len());
        let run = text
            .as_bytes()
            .get(after..)
            .map_or(0, |b| b.iter().take_while(|&&c| is_ref_char(c)).count());
        let end = after.saturating_add(run);
        from = end.max(start.saturating_add(1));
        let Some(candidate) = text.get(start..end) else {
            continue;
        };
        if let Ok(r) = candidate.parse::<ContextRef>() {
            out.push((start..end, r));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    #[test]
    fn valid_forms_roundtrip() {
        let h = hex('a');
        for s in [
            format!("darm://ctx/{h}"),
            format!("darm://ctx/{h}#bytes=0-10"),
            format!("darm://ctx/{h}#lines=1-3"),
            format!("darm://ctx/{h}#chunk=0"),
            format!("darm://ctx/{h}#chunk=4294967295"),
        ] {
            let r: ContextRef = s.parse().unwrap();
            assert_eq!(r.to_string(), s);
        }
    }

    #[test]
    fn invalid_forms_rejected() {
        let h = hex('b');
        let long = format!("darm://ctx/{h}#bytes=1-{}", "9".repeat(80));
        assert!(long.len() > MAX_REF_CHARS);
        for s in [
            format!("darm://ctx/{h} "),
            format!(" darm://ctx/{h}"),
            format!("darm://ctx/{h}#bytes=1-2#chunk=1"),
            format!("darm://ctx/{h}%23bytes=1-2"),
            format!("darm://ctx/{h}#bytes=2-2"),
            format!("darm://ctx/{h}#bytes=5-2"),
            format!("darm://ctx/{h}#lines=0-3"),
            format!("darm://ctx/{h}#lines=4-3"),
            format!("darm://ctx/{h}#bytes=01-3"),
            format!("darm://ctx/{h}#bytes=+1-3"),
            format!("darm://ctx/{h}#bytes=1-99999999999999999999999"),
            format!("darm://ctx/{h}#chunk=4294967296"),
            format!("darm://ctx/{h}#"),
            format!("darm://ctx/{}", hex('B')),
            format!("darm://ctx/{}", &h[..63]),
            format!("darm://ctx/{h}0"),
            format!("DARM://ctx/{h}"),
            long,
            String::new(),
        ] {
            assert!(s.parse::<ContextRef>().is_err(), "accepted {s:?}");
        }
        assert_eq!(format!("darm://ctx/{}", hex('c')).len(), 75);
        let exact = format!("darm://ctx/{}#bytes=1-{}", hex('c'), "9".repeat(20));
        assert!(exact.len() <= MAX_REF_CHARS);
        assert!(exact.parse::<ContextRef>().is_err()); // overflows u64
    }

    #[test]
    fn exactly_128_chars_boundary() {
        let h = hex('d');
        // 11 + 64 + "#bytes=1-" (9) = 84; pad end to reach 128 chars is impossible
        // with canonical numbers (max 20 digits), so just check 129+ fails.
        let s = format!("darm://ctx/{h}#bytes=1-{}", "1".repeat(54));
        assert_eq!(s.len(), 11 + 64 + 9 + 54);
        assert!(s.len() > MAX_REF_CHARS - 1);
        assert!(s.parse::<ContextRef>().is_err());
    }

    #[test]
    fn find_refs_bounded_non_overlapping() {
        let a = hex('1');
        let b = hex('2');
        let text = format!(
            "x darm://ctx/{a}#bytes=0-4, then darm://ctx/{b}. bad darm://ctx/zz and darm://ctx/{a}#bytes=9-1 end"
        );
        let found = find_refs(&text, 16);
        assert_eq!(found.len(), 2);
        assert!(found[0].0.end <= found[1].0.start);
        assert_eq!(
            &text[found[0].0.clone()],
            format!("darm://ctx/{a}#bytes=0-4")
        );
        assert_eq!(find_refs(&text, 1).len(), 1);
        assert!(find_refs(&text, 0).is_empty());
        let many = format!("darm://ctx/{a} ").repeat(1000);
        assert_eq!(find_refs(&many, 16).len(), 16);
        let hostile = "darm://ctx/".repeat(10_000);
        assert!(find_refs(&hostile, 16).is_empty());
        assert!(find_refs("é darm://ctx/é", 4).is_empty());
    }
}
