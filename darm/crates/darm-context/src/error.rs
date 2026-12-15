use crate::reference::ContextId;
use darm_core::NodeId;
use thiserror::Error;

/// Errors never carry content, secrets or file paths: I/O errors keep only their kind, verification errors a fixed label.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ContextError {
    #[error("malformed reference: {0}")]
    BadRef(String),
    #[error("not found")]
    NotFound,
    /// Not held locally; may be fetchable from peers.
    #[error("missing locally: {0}")]
    Missing(ContextId),
    #[error("expired")]
    Expired,
    #[error("denied: {0:?}")]
    Denied(DenyCode),
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    /// Hash, Merkle, signature or anchor check failed.
    #[error("verification failed: {0}")]
    Verification(&'static str),
    #[error("unanchored: peer data in namespace requires a finalized head")]
    Unanchored,
    #[error("equivocation by {0}")]
    Equivocation(NodeId),
    #[error("vector: {0}")]
    Vector(darm_vector::VectorError),
    #[error("corrupt store: {0}")]
    Corrupt(String),
    #[error("io: {0}")]
    Io(String),
    /// Input rejected by validation (size, charset, range). Fails closed.
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    /// Valid request for something this build does not provide.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// Step 0 placeholder: the body has not been written yet.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenyCode {
    Namespace,
    Principal,
    Operation,
    Size,
    Quota,
    Remote,
}

pub type Result<T, E = ContextError> = std::result::Result<T, E>;

impl From<darm_vector::VectorError> for ContextError {
    fn from(error: darm_vector::VectorError) -> Self {
        Self::Vector(error)
    }
}

impl From<ContextError> for darm_core::DarmError {
    fn from(error: ContextError) -> Self {
        use darm_core::DarmError;
        match error {
            ContextError::LimitExceeded(what) => DarmError::LimitExceeded(what.to_string()),
            ContextError::Denied(_) => DarmError::Unauthorized(error.to_string()),
            ContextError::Io(detail) => DarmError::Io(detail),
            ContextError::BadRef(_) => DarmError::malformed("context reference", error.to_string()),
            other => DarmError::Rejected(other.to_string()),
        }
    }
}
