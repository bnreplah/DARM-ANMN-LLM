//! Bounded JSON parsing for untrusted input (architecture S10): the byte
//! length is checked first, then the nesting depth is pre-scanned without
//! recursion, and only then does `serde_json` see the bytes.

use crate::error::{OrchError, Result};
use serde::de::DeserializeOwned;

/// Maximum nesting depth accepted anywhere in this crate.
pub const MAX_JSON_DEPTH: usize = 32;

/// Highest object/array nesting depth of `bytes`, counted without recursion.
/// Brackets inside string literals are ignored. Returns `None` if the depth
/// exceeds `limit` (scanning stops at once).
fn depth_within(bytes: &[u8], limit: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > limit {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// True when `bytes` is within `max_bytes` and `MAX_JSON_DEPTH`.
pub fn is_bounded(bytes: &[u8], max_bytes: usize) -> bool {
    bytes.len() <= max_bytes && depth_within(bytes, MAX_JSON_DEPTH)
}

/// Parse untrusted JSON into a typed value. Errors never echo the input.
///
/// Threat model: `bytes` is hostile. Size and depth are bounded before
/// parsing; the typed target (with `deny_unknown_fields` where the type sets
/// it) rejects unexpected shapes.
pub fn parse_bounded<T: DeserializeOwned>(bytes: &[u8], max_bytes: usize) -> Result<T> {
    if bytes.len() > max_bytes {
        return Err(OrchError::LimitExceeded("json bytes"));
    }
    if !depth_within(bytes, MAX_JSON_DEPTH) {
        return Err(OrchError::LimitExceeded("json depth"));
    }
    serde_json::from_slice(bytes).map_err(|_| OrchError::InvalidPlan("malformed json".into()))
}

/// Nesting depth of an already parsed value (iterative; used for tool args
/// that arrive as `serde_json::Value`).
pub fn value_within_depth(value: &serde_json::Value, limit: usize) -> bool {
    let mut stack = vec![(value, 1usize)];
    while let Some((current, depth)) = stack.pop() {
        if depth > limit {
            return false;
        }
        match current {
            serde_json::Value::Array(items) => {
                stack.extend(items.iter().map(|item| (item, depth.saturating_add(1))));
            }
            serde_json::Value::Object(map) => {
                stack.extend(map.values().map(|item| (item, depth.saturating_add(1))));
            }
            _ => {}
        }
    }
    true
}

/// Canonical JSON text of a value: object keys sorted, no whitespace. Used
/// for hashed plans so the id does not depend on key order.
pub fn canonical_json(value: &serde_json::Value, out: &mut String) {
    // Iterative to keep stack use independent of nesting.
    enum Item<'a> {
        Value(&'a serde_json::Value),
        Raw(&'static str),
        Key(&'a str),
    }
    let mut stack = vec![Item::Value(value)];
    while let Some(item) = stack.pop() {
        match item {
            Item::Raw(text) => out.push_str(text),
            Item::Key(key) => {
                out.push_str(&serde_json::Value::String(key.to_string()).to_string());
                out.push(':');
            }
            Item::Value(serde_json::Value::Array(items)) => {
                out.push('[');
                stack.push(Item::Raw("]"));
                for (index, entry) in items.iter().enumerate().rev() {
                    stack.push(Item::Value(entry));
                    if index > 0 {
                        stack.push(Item::Raw(","));
                    }
                }
            }
            Item::Value(serde_json::Value::Object(map)) => {
                out.push('{');
                stack.push(Item::Raw("}"));
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for (index, key) in keys.iter().enumerate().rev() {
                    if let Some(entry) = map.get(key.as_str()) {
                        stack.push(Item::Value(entry));
                        stack.push(Item::Key(key.as_str()));
                        if index > 0 {
                            stack.push(Item::Raw(","));
                        }
                    }
                }
            }
            Item::Value(other) => out.push_str(&other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_is_bounded_and_strings_ignored() {
        let deep = "[".repeat(40) + &"]".repeat(40);
        assert!(!is_bounded(deep.as_bytes(), 1 << 20));
        let in_string = r#"{"a":"[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[["}"#;
        assert!(is_bounded(in_string.as_bytes(), 1 << 20));
        assert!(!is_bounded(b"{}", 1));
    }

    #[test]
    fn canonical_is_key_order_independent() {
        let a: serde_json::Value =
            serde_json::from_str(r#"{"b":1,"a":{"y":[1,2],"x":null}}"#).unwrap();
        let b: serde_json::Value =
            serde_json::from_str(r#"{"a":{"x":null,"y":[1,2]},"b":1}"#).unwrap();
        let (mut sa, mut sb) = (String::new(), String::new());
        canonical_json(&a, &mut sa);
        canonical_json(&b, &mut sb);
        assert_eq!(sa, sb);
        assert_eq!(sa, r#"{"a":{"x":null,"y":[1,2]},"b":1}"#);
    }

    #[test]
    fn value_depth_check() {
        let mut v = serde_json::Value::Null;
        for _ in 0..40 {
            v = serde_json::Value::Array(vec![v]);
        }
        assert!(!value_within_depth(&v, 32));
        assert!(value_within_depth(&serde_json::json!({"a":[1]}), 32));
    }
}
