//! Error type for `darm-vector`.

use thiserror::Error;

/// Every failure the crate reports. All fail closed (no partial state change
/// unless a method documents it).
///
/// SECURITY: some variants carry caller-supplied strings (a path, a key, a
/// space name), each already bounded by validation; none carries file
/// contents, vectors or key material.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum VectorError {
    /// The collection path is malformed or too deep.
    #[error("invalid collection path: {0}")]
    InvalidPath(String),
    /// A space or collection spec is invalid.
    #[error("invalid space: {0}")]
    InvalidSpace(String),
    /// A vector's length differs from the space's dimension.
    #[error("dimension mismatch: expected {expected}, got {got}")]
    DimensionMismatch {
        /// Dimension the space declares.
        expected: u32,
        /// Dimension supplied (saturated at `u32::MAX`).
        got: u32,
    },
    /// A NaN or infinity was supplied.
    #[error("non-finite value")]
    NonFinite,
    /// A hard ceiling would be exceeded.
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    /// The directory is open in another database, here or in another process.
    #[error("store is already open")]
    Busy,
    /// A collection or key does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// A record or query names a space the collection does not define.
    #[error("space {0:?} is not defined for this collection")]
    UnknownSpace(String),
    /// The query's embedder differs from the space's.
    #[error("embedder mismatch: space uses {space:?}, query used {query:?}")]
    EmbedderMismatch {
        /// Embedder the space declares.
        space: String,
        /// Embedder the query named.
        query: String,
    },
    /// The request is valid but not supported in this version.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// A record or filter is structurally invalid.
    #[error("invalid record: {0}")]
    InvalidRecord(String),
    /// A proof or commitment did not match.
    #[error("commitment mismatch")]
    CommitmentMismatch,
    /// The on-disk store is damaged in a way that is not a torn tail.
    #[error("corrupt store: {0}")]
    Corrupt(String),
    /// A file-system error (kind only, never a path).
    #[error("io: {0}")]
    Io(String),
    /// Reserved, kept for source compatibility. Never constructed here.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

/// Crate result alias.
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
            VectorError::NotFound(_)
            | VectorError::Unsupported(_)
            | VectorError::Unimplemented(_) => DarmError::Rejected(error.to_string()),
            other => DarmError::malformed("vector", other.to_string()),
        }
    }
}
