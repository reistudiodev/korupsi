//! Prepares before vs after diffs for Makelar Code's file modification tools:
//! `edit` and `write`.

use std::path::{Path, PathBuf};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ProposedDiff {
    pub file_path: String,
    pub original: String,
    pub proposed: String,
}

/// Resolves the file path against `workspace`, reads `original`, and computes `proposed`.
pub fn prepare_diff(workspace: Option<&str>, tool_name: &str, input: &Value) -> Option<ProposedDiff> {
    let path_str = input["path"].as_str()
        .or_else(|| input["file_path"].as_str())
        .or_else(|| input["filePath"].as_str())?;

    let resolved = if path_str.starts_with('/') {
        PathBuf::from(path_str)
    } else if let Some(ws) = workspace {
        Path::new(ws).join(path_str)
    } else {
        PathBuf::from(path_str)
    };

    let original = std::fs::read_to_string(&resolved).unwrap_or_default();
    let proposed = compute_proposed(tool_name, input, &original)?;
    Some(ProposedDiff {
        file_path: path_str.to_string(),
        original,
        proposed,
    })
}

/// Helper that computes proposed text from a known original text without reading disk.
pub fn compute_proposed(tool_name: &str, input: &Value, original: &str) -> Option<String> {
    let normalized = tool_name.to_lowercase();
    match normalized.as_str() {
        "write" => Some(input["content"].as_str().unwrap_or_default().to_string()),
        "edit" => {
            if let Some(edits) = input["edits"].as_array() {
                let mut text = original.to_string();
                for edit in edits {
                    let old_str = edit["oldText"].as_str()
                        .or_else(|| edit["old_string"].as_str())
                        .unwrap_or_default();
                    let new_str = edit["newText"].as_str()
                        .or_else(|| edit["new_string"].as_str())
                        .unwrap_or_default();
                    if !old_str.is_empty() {
                        text = text.replacen(old_str, new_str, 1);
                    }
                }
                Some(text)
            } else {
                let old_str = input["oldText"].as_str()
                    .or_else(|| input["old_string"].as_str())
                    .unwrap_or_default();
                let new_str = input["newText"].as_str()
                    .or_else(|| input["new_string"].as_str())
                    .unwrap_or_default();
                if old_str.is_empty() {
                    Some(original.to_string())
                } else {
                    Some(original.replacen(old_str, new_str, 1))
                }
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn edit_replaces_target_substring_single() {
        let input = json!({
            "path": "src/main.rs",
            "oldText": "hello",
            "newText": "world"
        });
        let proposed = compute_proposed("edit", &input, "hello there").unwrap();
        assert_eq!(proposed, "world there");
    }

    #[test]
    fn edit_applies_multiple_edits_sequentially() {
        let input = json!({
            "path": "src/main.rs",
            "edits": [
                { "oldText": "foo", "newText": "bar" },
                { "oldText": "bar", "newText": "baz" }
            ]
        });
        let proposed = compute_proposed("edit", &input, "foo").unwrap();
        assert_eq!(proposed, "baz");
    }

    #[test]
    fn write_uses_new_content() {
        let input = json!({
            "path": "README.md",
            "content": "# New Project\n"
        });
        let proposed = compute_proposed("write", &input, "old content").unwrap();
        assert_eq!(proposed, "# New Project\n");
    }
}
