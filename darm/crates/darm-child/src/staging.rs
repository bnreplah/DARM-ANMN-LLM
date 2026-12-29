//! Safe hand-off of a downloaded model directory to the converter.
//!
//! llama.cpp's `convert_hf_to_gguf.py` loads tokenizers with
//! `trust_remote_code=True`, so a model directory can carry Python that runs
//! during conversion, and pickle weights can do the same when loaded. The
//! converter therefore never sees the original directory: an allowlist of
//! data files is copied out, and anything that refers to code is refused.

use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

const DATA_FILES: [&str; 12] = [
    "config.json",
    "generation_config.json",
    "tokenizer.json",
    "tokenizer_config.json",
    "tokenizer.model",
    "special_tokens_map.json",
    "added_tokens.json",
    "vocab.json",
    "vocab.txt",
    "merges.txt",
    "chat_template.jinja",
    INDEX,
];
const INDEX: &str = "model.safetensors.index.json";
const MAX_JSON_BYTES: u64 = 64 * 1024 * 1024;

fn is_weights(name: &str) -> bool {
    name.starts_with("model") && name.ends_with(".safetensors")
}

/// JSON keys through which transformers loads code.
fn refers_to_code(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            matches!(key.as_str(), "auto_map" | "custom_pipelines") || refers_to_code(value)
        }),
        Value::Array(items) => items.iter().any(refers_to_code),
        _ => false,
    }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let show = path.display();
    let file = std::fs::File::open(path).map_err(|e| format!("{show}: {e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{show}: {e}"))?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(format!("{show}: too large"));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("{show}: {e}"))
}

/// Every shard the index names must be one of the staged weight files.
fn check_index(index: &Value, staged: &BTreeSet<String>) -> Result<(), String> {
    let map = index
        .get("weight_map")
        .and_then(Value::as_object)
        .ok_or("the shard index has no weight_map")?;
    let known = |v: &Value| v.as_str().is_some_and(|name| staged.contains(name));
    if map.values().all(known) {
        Ok(())
    } else {
        Err("the shard index names a file that is not part of the model".into())
    }
}

/// Copy the model's data files from `source` into the empty `target`.
pub fn stage(source: &Path, target: &Path) -> Result<(), String> {
    let mut staged = BTreeSet::new();
    let entries = std::fs::read_dir(source).map_err(|e| format!("{}: {e}", source.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !DATA_FILES.contains(&name.as_str()) && !is_weights(&name) {
            continue;
        }
        // Links could pull in files from elsewhere on this machine.
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            return Err(format!(
                "{name} is not a regular file; download the model into a plain directory \
                 (huggingface-cli download --local-dir)"
            ));
        }
        std::fs::copy(entry.path(), target.join(&name)).map_err(|e| format!("{name}: {e}"))?;
        staged.insert(name);
    }
    if !staged.contains("config.json") {
        return Err("no config.json: not a model directory".into());
    }
    if !staged.iter().any(|n| is_weights(n)) {
        return Err(
            "no safetensors weights (pickle formats are refused: they can run code)".into(),
        );
    }
    // Checked on the copies, which nothing else writes to.
    for name in staged.iter().filter(|n| n.ends_with(".json")) {
        let value = read_json(&target.join(name))?;
        if refers_to_code(&value) {
            return Err(format!(
                "{name} asks for custom code (auto_map); refusing to convert"
            ));
        }
        if name == INDEX {
            check_index(&value, &staged)?;
        }
    }
    Ok(())
}
