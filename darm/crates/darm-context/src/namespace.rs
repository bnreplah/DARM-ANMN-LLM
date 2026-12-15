use crate::error::{ContextError, Result};
use serde::{Deserialize, Serialize};

/// `[a-z0-9_.-]{1,40}`. `_ctx` is reserved for anchors.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NamespaceName(String);

impl NamespaceName {
    pub const MAX_BYTES: usize = 40;

    /// Strict parse; the reserved name `_ctx` is refused so no principal can name the anchor namespace.
    pub fn parse(s: &str) -> Result<Self> {
        let ok = !s.is_empty()
            && s.len() <= Self::MAX_BYTES
            && s != "_ctx"
            && s.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
            });
        if ok {
            Ok(Self(s.to_string()))
        } else {
            Err(ContextError::BadRef("namespace".into()))
        }
    }

    /// The validated name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `ns:<name>`, the memory tag used by the plugin.
    pub fn tag(&self) -> String {
        format!("ns:{}", self.0)
    }
}

impl TryFrom<String> for NamespaceName {
    type Error = ContextError;
    fn try_from(value: String) -> Result<Self> {
        Self::parse(&value)
    }
}

impl From<NamespaceName> for String {
    fn from(value: NamespaceName) -> Self {
        value.0
    }
}
