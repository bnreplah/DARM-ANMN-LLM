//! `darm://ctx/<hex>[#range]` references (grammar: architecture B.2).

use crate::error::{ContextError, Result};
use darm_core::Hash32;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const REF_PREFIX: &str = "darm://ctx/";
pub const MAX_REF_CHARS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ContextId(pub Hash32);

impl fmt::Display for ContextId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.to_hex())
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextRef {
    pub id: ContextId,
    pub range: Option<RefRange>,
}

impl FromStr for ContextRef {
    type Err = ContextError;
    /// Strict: no whitespace, no percent-decoding, one fragment at most.
    fn from_str(_s: &str) -> Result<Self> {
        Err(ContextError::Unimplemented("ContextRef::from_str"))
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

/// Byte ranges of at most `max` non-overlapping references, ascending.
/// Never recurses into anything it finds.
pub fn find_refs(_text: &str, _max: usize) -> Vec<(std::ops::Range<usize>, ContextRef)> {
    Vec::new()
}
