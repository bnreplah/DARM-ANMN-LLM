//! Pure JSON-RPC handling for exposing DARM memory as MCP tools. No transport.

use crate::error::{OrchError, Result};

pub const MAX_MCP_REQUEST_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    pub name: &'static str,
    pub description: &'static str,
    pub read_only: bool,
}

/// Read-only tools only in v1.
pub fn tool_descriptors() -> Vec<McpTool> {
    Vec::new()
}

/// Bound the body before parsing; returns the JSON-RPC response bytes.
pub fn handle_request(_body: &[u8]) -> Result<Vec<u8>> {
    Err(OrchError::Unimplemented("mcp::handle_request"))
}
