//! Collection paths: `a/b/c`, at most 8 segments of `[a-z0-9_-]{1,32}`.

use crate::error::{Result, VectorError};
use serde::{Deserialize, Serialize};

/// A validated collection path. Deserialisation goes through
/// [`CollectionPath::parse`], so an instance is always well formed (ASCII
/// `[a-z0-9_-]` segments, bounded depth and length).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CollectionPath(String);

impl CollectionPath {
    /// Most segments.
    pub const MAX_DEPTH: usize = 8;
    /// Most bytes in a whole path.
    pub const MAX_BYTES: usize = 128;
    /// Most direct children of one collection.
    pub const MAX_CHILDREN: usize = 64;
    /// Most bytes in one segment.
    pub const MAX_SEGMENT: usize = 32;

    /// Parse an untrusted path. No leading/trailing slash, no empty segment.
    pub fn parse(s: &str) -> Result<Self> {
        if s.is_empty() || s.len() > Self::MAX_BYTES {
            return Err(VectorError::InvalidPath("length".into()));
        }
        let mut depth = 0usize;
        for segment in s.split('/') {
            depth = depth.saturating_add(1);
            let ok = !segment.is_empty()
                && segment.len() <= Self::MAX_SEGMENT
                && segment.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                });
            if !ok || depth > Self::MAX_DEPTH {
                return Err(VectorError::InvalidPath("segment".into()));
            }
        }
        Ok(Self(s.to_string()))
    }

    /// The path text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Segments in order.
    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Number of segments (at least 1).
    pub fn depth(&self) -> usize {
        self.segments().count()
    }

    /// Parent path, `None` for a root collection.
    pub fn parent(&self) -> Option<CollectionPath> {
        self.0.rsplit_once('/').map(|(p, _)| Self(p.to_string()))
    }

    /// Child path; `name` is validated like any untrusted segment.
    pub fn child(&self, name: &str) -> Result<CollectionPath> {
        Self::parse(&format!("{}/{}", self.0, name))
    }

    /// True when `self` equals `other` or is a strict ancestor of it.
    pub fn is_ancestor_of(&self, other: &CollectionPath) -> bool {
        other.0 == self.0
            || other
                .0
                .strip_prefix(self.0.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

impl TryFrom<String> for CollectionPath {
    type Error = VectorError;
    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<CollectionPath> for String {
    fn from(value: CollectionPath) -> Self {
        value.0
    }
}
