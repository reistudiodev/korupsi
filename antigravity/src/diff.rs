//! Prepares unified or side-by-side diffs for Antigravity code edit proposals.

use std::path::{Path, PathBuf};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedDiff {
    pub file_path: String,
    pub original: String,
    pub proposed: String,
}

/// Prepares the original text and proposed text for an edit or write tool call.
pub fn prepare_diff(workspace: Option<&str>, tool_name: &str, input: &Value) -> Option<PreparedDiff> {
    let raw_path = input.get("TargetFile")
        .or_else(|| input.get("path"))
        .or_else(|| input.get("file_path"))
        .or_else(|| input.get("filePath"))
        .and_then(Value::as_str)?;

    let full_path = if Path::new(raw_path).is_absolute() {
        PathBuf::from(raw_path)
    } else if let Some(ws) = workspace {
        Path::new(ws).join(raw_path)
    } else {
        PathBuf::from(raw_path)
    };

    let original = std::fs::read_to_string(&full_path).unwrap_or_default();
    let proposed = match tool_name.to_lowercase().as_str() {
        "write_to_file" | "write" => {
            input.get("CodeContent")
                .or_else(|| input.get("content"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_default()
        }
        "replace_file_content" | "edit" => {
            let target = input.get("TargetContent").or_else(|| input.get("old_string")).and_then(Value::as_str)?;
            let replacement = input.get("ReplacementContent").or_else(|| input.get("new_string")).and_then(Value::as_str)?;
            if target.is_empty() {
                original.clone()
            } else {
                original.replacen(target, replacement, 1)
            }
        }
        "multi_replace_file_content" => {
            let chunks = input.get("ReplacementChunks").and_then(Value::as_array)?;
            let mut current = original.clone();
            for chunk in chunks {
                if let (Some(target), Some(replacement)) = (
                    chunk.get("TargetContent").and_then(Value::as_str),
                    chunk.get("ReplacementContent").and_then(Value::as_str),
                ) {
                    if !target.is_empty() {
                        current = current.replacen(target, replacement, 1);
                    }
                }
            }
            current
        }
        _ => return None,
    };

    Some(PreparedDiff {
        file_path: full_path.to_string_lossy().into_owned(),
        original,
        proposed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replaces_content_single() {
        let input = json!({
            "TargetFile": "/tmp/test.rs",
            "TargetContent": "fn old()",
            "ReplacementContent": "fn new()"
        });
        // Non-existent file defaults to empty original
        let diff = prepare_diff(None, "replace_file_content", &input).unwrap();
        assert_eq!(diff.file_path, "/tmp/test.rs");
    }
}
