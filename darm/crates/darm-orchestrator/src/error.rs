use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum OrchError {
    #[error("invalid plan: {0}")]
    InvalidPlan(String),
    #[error("cycle in task graph")]
    Cycle,
    #[error("limit exceeded: {0}")]
    LimitExceeded(&'static str),
    #[error("denied: {0}")]
    Denied(String),
    #[error("budget exceeded: {0}")]
    BudgetExceeded(&'static str),
    #[error("unknown run")]
    UnknownRun,
    #[error("unknown task")]
    UnknownTask,
    #[error("busy")]
    Busy,
    #[error("bad state: {0}")]
    BadState(&'static str),
    #[error("journal: {0}")]
    Journal(String),
    /// Step 0 placeholder: the body has not been written yet.
    #[error("not implemented: {0}")]
    Unimplemented(&'static str),
}

impl From<OrchError> for darm_core::DarmError {
    fn from(error: OrchError) -> Self {
        use darm_core::DarmError;
        match error {
            OrchError::LimitExceeded(w) | OrchError::BudgetExceeded(w) => {
                DarmError::LimitExceeded(w.to_string())
            }
            OrchError::Denied(d) => DarmError::Unauthorized(d),
            OrchError::InvalidPlan(d) => DarmError::malformed("plan", d),
            other => DarmError::Rejected(other.to_string()),
        }
    }
}

pub type Result<T, E = OrchError> = std::result::Result<T, E>;
