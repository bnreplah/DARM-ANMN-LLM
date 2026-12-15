//! Error type for the crate.
//!
//! SECURITY: messages are static strings or a 12-hex-character node-id prefix;
//! they never embed input bytes, keys or signatures, so they are safe to log
//! and to return to a peer.

use thiserror::Error;

/// Every failure this crate reports. All variants fail closed: the operation
/// had no (or, for a documented partial `merge`, only monotone) effect.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CortexError {
    /// A hard ceiling (size, count, table cap) would be exceeded.
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    /// Input was structurally or semantically invalid, or not authorised.
    #[error("rejected: {0}")]
    Rejected(&'static str),
    /// A signature or hash did not verify.
    #[error("verification failed: {0}")]
    Verification(&'static str),
    /// A per-origin or per-key budget is used up for this epoch.
    #[error("rate limited")]
    RateLimited,
    /// The origin (short hex id) has been quarantined and is barred.
    #[error("quarantined: {0}")]
    Quarantined(String),
    /// Internal state is unusable (a lock was poisoned). Stop using the value.
    #[error("corrupt: {0}")]
    Corrupt(String),
    /// Reserved, kept for source compatibility with the skeleton. This crate
    /// never constructs it.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

/// Crate result alias.
pub type Result<T, E = CortexError> = std::result::Result<T, E>;

impl From<CortexError> for darm_core::DarmError {
    fn from(error: CortexError) -> Self {
        use darm_core::DarmError;
        match error {
            CortexError::LimitExceeded(w) => DarmError::LimitExceeded(w.to_string()),
            other => DarmError::Rejected(other.to_string()),
        }
    }
}
