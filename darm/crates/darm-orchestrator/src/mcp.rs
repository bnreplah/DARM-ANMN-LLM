//! Pure JSON-RPC 2.0 handling for exposing DARM memory as MCP tools. No
//! transport, no execution: `tools/call` is parsed into an [`McpCall`] that
//! the plugin dispatches through its normal (policy-checked) tool registry,
//! and the plugin turns the tool's output into a response with
//! [`call_response`]. Read-only tools only in v1.
//!
//! This is NOT verified against any real MCP client (PLAN.md section 10).

use crate::error::{OrchError, Result};
use crate::jsonguard::{is_bounded, value_within_depth};
use serde_json::{Value, json};

pub const MAX_MCP_REQUEST_BYTES: usize = 256 * 1024;
const PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_ID_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    pub name: &'static str,
    pub description: &'static str,
    pub read_only: bool,
}

/// Read-only tools only in v1.
pub fn tool_descriptors() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "darm_context_query",
            description: "Run a typed query profile against the structured memory",
            read_only: true,
        },
        McpTool {
            name: "darm_context_search",
            description: "Search stored context passages",
            read_only: true,
        },
        McpTool {
            name: "darm_context_resolve",
            description: "Resolve a darm://ctx reference to its content",
            read_only: true,
        },
        McpTool {
            name: "darm_memory_search",
            description: "Associative recall over the distributed memory",
            read_only: true,
        },
    ]
}

/// What `handle_request` decided.
#[derive(Debug, Clone, PartialEq)]
pub enum McpAction {
    /// A complete JSON-RPC response (initialize, ping, tools/list, errors).
    Respond(Vec<u8>),
    /// A tool call for the plugin to execute under its policy.
    Call(McpCall),
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpCall {
    /// JSON-RPC id, echoed back (string or integer only).
    pub id: Value,
    pub name: String,
    pub arguments: Value,
}

fn encode(value: &Value) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| OrchError::InvalidPlan("encode".into()))
}

fn error_body(id: &Value, code: i64, message: &str) -> Result<Vec<u8>> {
    encode(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
}

fn clean_id(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
        Some(Value::String(s)) if s.len() <= MAX_ID_BYTES => Value::String(s.clone()),
        _ => Value::Null,
    }
}

/// Bound the body before parsing; decide what to do with one request.
///
/// Threat model: the body is hostile. Size and depth are bounded before
/// parsing; unknown methods and non-read-only tools are refused; the id is
/// echoed only if it is a short string or an integer.
pub fn handle_request(body: &[u8]) -> Result<McpAction> {
    if !is_bounded(body, MAX_MCP_REQUEST_BYTES) {
        return Err(OrchError::LimitExceeded("mcp request"));
    }
    let request: Value = serde_json::from_slice(body)
        .map_err(|_| OrchError::InvalidPlan("malformed json".into()))?;
    let id = clean_id(request.get("id"));
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "initialize" => Ok(McpAction::Respond(encode(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "darm", "version": env!("CARGO_PKG_VERSION")},
            }
        }))?)),
        "ping" => Ok(McpAction::Respond(encode(
            &json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        )?)),
        "tools/list" => {
            let tools: Vec<Value> = tool_descriptors()
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": t.read_only},
                    })
                })
                .collect();
            Ok(McpAction::Respond(encode(
                &json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}),
            )?))
        }
        "tools/call" => parse_call(&request, id),
        _ => Ok(McpAction::Respond(error_body(
            &id,
            -32601,
            "method not found",
        )?)),
    }
}

fn parse_call(request: &Value, id: Value) -> Result<McpAction> {
    let params = request.get("params");
    let name = params.and_then(|p| p.get("name")).and_then(Value::as_str);
    let arguments = params
        .and_then(|p| p.get("arguments"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let allowed = |n: &str| {
        tool_descriptors()
            .iter()
            .any(|t| t.name == n && t.read_only)
    };
    match name {
        Some(n) if allowed(n) && arguments.is_object() && value_within_depth(&arguments, 16) => {
            Ok(McpAction::Call(McpCall {
                id,
                name: n.to_string(),
                arguments,
            }))
        }
        Some(n) if !allowed(n) => Ok(McpAction::Respond(error_body(&id, -32602, "unknown tool")?)),
        _ => Ok(McpAction::Respond(error_body(
            &id,
            -32602,
            "invalid params",
        )?)),
    }
}

/// JSON-RPC response for a finished tool call.
pub fn call_response(id: &Value, outcome: std::result::Result<&Value, &str>) -> Result<Vec<u8>> {
    let (text, is_error) = match outcome {
        Ok(value) => (value.to_string(), false),
        Err(message) => (message.to_string(), true),
    };
    encode(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {"content": [{"type": "text", "text": text}], "isError": is_error}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn respond(body: &str) -> Value {
        match handle_request(body.as_bytes()).unwrap() {
            McpAction::Respond(bytes) => serde_json::from_slice(&bytes).unwrap(),
            McpAction::Call(_) => Value::Null,
        }
    }

    #[test]
    fn lists_only_read_only_tools() {
        let v = respond(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        let tools = v["result"]["tools"].as_array().unwrap();
        assert!(!tools.is_empty());
        assert!(
            tools
                .iter()
                .all(|t| t["annotations"]["readOnlyHint"] == true)
        );
        assert!(tool_descriptors().iter().all(|t| t.read_only));
    }

    #[test]
    fn call_is_parsed_not_executed_and_unknown_tools_refused() {
        let call = r#"{"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"darm_context_search","arguments":{"query":"x"}}}"#;
        match handle_request(call.as_bytes()).unwrap() {
            McpAction::Call(c) => {
                assert_eq!(c.name, "darm_context_search");
                assert_eq!(c.id, "a");
            }
            other => panic!("{other:?}"),
        }
        let write = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"darm_memory_store","arguments":{}}}"#;
        assert_eq!(respond(write)["error"]["code"], -32602);
        let shell = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"shell","arguments":{}}}"#;
        assert_eq!(respond(shell)["error"]["code"], -32602);
        assert_eq!(respond(r#"{"id":4,"method":"x"}"#)["error"]["code"], -32601);
    }

    #[test]
    fn hostile_bodies_are_bounded() {
        assert!(handle_request(&vec![b' '; MAX_MCP_REQUEST_BYTES + 1]).is_err());
        let deep = "[".repeat(100) + &"]".repeat(100);
        assert!(handle_request(deep.as_bytes()).is_err());
        assert!(handle_request(b"not json").is_err());
        let weird_id = respond(r#"{"id":{"a":1},"method":"ping"}"#);
        assert_eq!(weird_id["id"], Value::Null);
    }

    #[test]
    fn response_envelope() {
        let out = call_response(&json!(7), Ok(&json!({"a": 1}))).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["result"]["isError"], false);
        let err = call_response(&json!(7), Err("boom")).unwrap();
        let v: Value = serde_json::from_slice(&err).unwrap();
        assert_eq!(v["result"]["isError"], true);
    }
}
