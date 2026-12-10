//! Error type for `darm-vector`.

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VectorError {
    #[error("invalid collection path: {0}")]
    InvalidPath(String),
    #[error("invalid space: {0}")]
    InvalidSpace(String),
    #[error("dimension mismatch: expected {expected}, got {got}")]
    DimensionMismatch { expected: u32, got: u32 },
    #[error("non-finite value")]
    NonFinite,
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("space {0:?} is not defined for this collection")]
    UnknownSpace(String),
    #[error("embedder mismatch: space uses {space:?}, query used {query:?}")]
    EmbedderMismatch { space: String, query: String },
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    #[error("invalid record: {0}")]
    InvalidRecord(String),
    #[error("commitment mismatch")]
    CommitmentMismatch,
    #[error("corrupt store: {0}")]
    Corrupt(String),
    #[error("io: {0}")]
    Io(String),
    /// Step 0 placeholder: the body has not been written yet.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

pub type Result<T, E = VectorError> = std::result::Result<T, E>;

impl From<VectorError> for darm_core::DarmError {
    fn from(error: VectorError) -> Self {
        use darm_core::DarmError;
        match error {
            VectorError::LimitExceeded(what) => DarmError::LimitExceeded(what.to_string()),
            VectorError::Io(detail) => DarmError::Io(detail),
            VectorError::CommitmentMismatch | VectorError::Corrupt(_) => {
                DarmError::Rejected(error.to_string())
            }
            VectorError::NotFound(_) | VectorError::Unsupported(_) | VectorError::Unimplemented(_) => {
                DarmError::Rejected(error.to_string())
            }
            other => DarmError::malformed("vector", other.to_string()),
        }
    }
}
