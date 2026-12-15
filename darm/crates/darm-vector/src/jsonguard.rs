//! Bounded JSON parsing for untrusted bytes.
//!
//! `serde_json` has had stack-overflow advisories on deeply nested input, so
//! every parse of hostile bytes in the DARM fabric goes through
//! [`parse_bounded`]: the byte length is checked first, then a string-aware
//! scan rejects nesting deeper than the caller's limit, and only then is
//! `serde_json` invoked.

use serde::de::DeserializeOwned;

/// Reject `bytes` that are too long or nested deeper than `max_depth`.
///
/// Threat model: `bytes` is hostile. The scan is O(n), allocation free, and
/// never panics. It does not validate JSON; it only bounds what the real
/// parser will see. Strings and escapes are tracked so brackets inside string
/// literals do not count.
pub fn check_bounds(bytes: &[u8], max_bytes: usize, max_depth: usize) -> Result<(), &'static str> {
    if bytes.len() > max_bytes {
        return Err("json too large");
    }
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
                if depth > max_depth {
                    return Err("json nested too deeply");
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

/// Parse `bytes` into `T` after [`check_bounds`]. Errors are fixed strings by
/// category; serde's own messages are dropped because they can quote the
/// input (log injection).
pub fn parse_bounded<T: DeserializeOwned>(
    bytes: &[u8],
    max_bytes: usize,
    max_depth: usize,
) -> Result<T, String> {
    check_bounds(bytes, max_bytes, max_depth).map_err(str::to_string)?;
    serde_json::from_slice(bytes).map_err(|e| {
        match e.classify() {
            serde_json::error::Category::Syntax => "json syntax error",
            serde_json::error::Category::Data => "json does not match the schema",
            serde_json::error::Category::Eof => "json truncated",
            serde_json::error::Category::Io => "json read error",
        }
        .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_deep_nesting_and_size() {
        let deep = "[".repeat(100_000);
        assert!(check_bounds(deep.as_bytes(), 1 << 20, 32).is_err());
        assert!(check_bounds(b"[[[1]]]", 4, 32).is_err());
        assert!(check_bounds(b"[[[1]]]", 100, 3).is_ok());
        assert!(check_bounds(b"[[[[1]]]]", 100, 3).is_err());
    }

    #[test]
    fn brackets_in_strings_do_not_count() {
        let s = format!("{{\"a\":\"{}\\\"{}\"}}", "[".repeat(500), "{".repeat(500));
        assert!(check_bounds(s.as_bytes(), 1 << 20, 2).is_ok());
        let v: Result<serde_json::Value, _> = parse_bounded(s.as_bytes(), 1 << 20, 2);
        assert!(v.is_ok());
    }

    #[test]
    fn unbalanced_closers_do_not_panic() {
        assert!(check_bounds(b"]]]]}}}}", 100, 2).is_ok());
        assert!(parse_bounded::<serde_json::Value>(b"]]]]", 100, 2).is_err());
    }
}
