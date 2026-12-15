use crate::error::Result;
use crate::policy::{Policy, Subject};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub side_effects: bool,
    pub max_args_bytes: usize,
}

/// Implemented in the plugin; it MUST re-check `policy` (defence in depth).
pub trait ToolRegistry: Send + Sync {
    fn specs(&self) -> Vec<ToolSpec>;
    fn invoke(
        &self,
        subject: &Subject,
        policy: &dyn Policy,
        name: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value>;
}
