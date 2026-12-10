use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CortexError {
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    #[error("rejected: {0}")]
    Rejected(&'static str),
    #[error("verification failed: {0}")]
    Verification(&'static str),
    #[error("rate limited")]
    RateLimited,
    #[error("quarantined: {0}")]
    Quarantined(String),
    #[error("corrupt: {0}")]
    Corrupt(String),
    /// Step 0 placeholder: the body has not been written yet.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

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
