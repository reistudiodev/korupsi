//! Prepares before vs after diffs for Claude Code's file modification tools:
//! `Edit`, `Write`, and `MultiEdit`.

use std::path::{Path, PathBuf};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct ProposedDiff {
    pub file_path: String,
    pub original: String,
    pub proposed: String,
}

/// Resolves `file_path` against `workspace`, reads `original`, and computes `proposed`.
pub fn prepare_diff(workspace: Option<&str>, tool_name: &str, input: &Value) -> Option<ProposedDiff> {
    let path_str = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str())?;
    let resolved = if path_str.starts_with('/') {
        PathBuf::from(path_str)
    } else if let Some(ws) = workspace {
        Path::new(ws).join(path_str)
    } else {
        PathBuf::from(path_str)
    };
    let original = crate::workfs::read(&resolved).unwrap_or_default();
    let proposed = compute_proposed(tool_name, input, &original)?;
    Some(ProposedDiff {
        file_path: path_str.to_string(),
        original,
        proposed,
    })
}

/// An edit already on disk, as before → after: the file now, and the file
/// with the edit undone (Edit and MultiEdit swapped back, in reverse
/// order; a Write's file as git's HEAD has it, empty when new). None when
/// the file no longer holds what the edit wrote.
pub fn applied_diff(workspace: Option<&str>, tool_name: &str, input: &Value) -> Option<ProposedDiff> {
    let path_str = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str())?;
    let resolved = match workspace {
        Some(ws) if !path_str.starts_with('/') => Path::new(ws).join(path_str),
        _ => PathBuf::from(path_str),
    };
    let now = crate::workfs::read(&resolved)?;
    let undo = |text: &str, edit: &Value| -> Option<String> {
        let (old, new) = (edit["old_string"].as_str().unwrap_or_default(), edit["new_string"].as_str().unwrap_or_default());
        if new.is_empty() || !text.contains(new) {
            return None;
        }
        Some(if edit["replace_all"].as_bool().unwrap_or(false) { text.replace(new, old) } else { text.replacen(new, old, 1) })
    };
    let before = match tool_name {
        "Edit" => undo(&now, input)?,
        "MultiEdit" => input["edits"].as_array()?.iter().rev().try_fold(now.clone(), |text, edit| undo(&text, edit))?,
        "Write" => crate::workfs::head_text(&resolved).unwrap_or_default(),
        _ => return None,
    };
    (before != now).then(|| ProposedDiff { file_path: path_str.to_string(), original: before, proposed: now })
}

/// Helper that computes proposed text from a known original text without reading disk.
pub fn compute_proposed(tool_name: &str, input: &Value, original: &str) -> Option<String> {
    match tool_name {
        "Write" => Some(input["content"].as_str().unwrap_or_default().to_string()),
        "Edit" => {
            let old_str = input["old_string"].as_str().unwrap_or_default();
            let new_str = input["new_string"].as_str().unwrap_or_default();
            let replace_all = input["replace_all"].as_bool().unwrap_or(false);
            if old_str.is_empty() {
                Some(original.to_string())
            } else if replace_all {
                Some(original.replace(old_str, new_str))
            } else {
                Some(original.replacen(old_str, new_str, 1))
            }
        }
        "MultiEdit" => {
            let mut text = original.to_string();
            if let Some(edits) = input["edits"].as_array() {
                for edit in edits {
                    let old_str = edit["old_string"].as_str().unwrap_or_default();
                    let new_str = edit["new_string"].as_str().unwrap_or_default();
                    let replace_all = edit["replace_all"].as_bool().unwrap_or(false);
                    if !old_str.is_empty() {
                        if replace_all {
                            text = text.replace(old_str, new_str);
                        } else {
                            text = text.replacen(old_str, new_str, 1);
                        }
                    }
                }
            }
            Some(text)
        }
        _ => None,
    }
}

/// The tool input that makes Claude Code write `merged` (the file with only
/// the hunks the user kept) instead of its own proposal: Write gets the new
/// content; Edit and MultiEdit replace the whole `original` file, which is
/// on disk unchanged since the review began. None when that can't be said
/// (an empty file has nothing for Edit to match).
pub fn partial_input(tool_name: &str, input: &Value, original: &str, merged: &str) -> Option<Value> {
    let mut out = input.clone();
    match tool_name {
        "Write" => out["content"] = Value::String(merged.to_string()),
        "Edit" if !original.is_empty() => {
            out["old_string"] = Value::String(original.to_string());
            out["new_string"] = Value::String(merged.to_string());
            out["replace_all"] = Value::Bool(false);
        }
        "MultiEdit" if !original.is_empty() => {
            out["edits"] = serde_json::json!([{ "old_string": original, "new_string": merged, "replace_all": false }]);
        }
        _ => return None,
    }
    Some(out)
}

/// The first line (1-based) of `proposed` that differs from `original`:
/// where an edit lands.
pub fn first_changed_line(original: &str, proposed: &str) -> u32 {
    let mut a = original.lines();
    let mut line = 1;
    for b in proposed.lines() {
        if a.next() != Some(b) {
            return line;
        }
        line += 1;
    }
    line.saturating_sub(1).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_applied_edit_is_undone_for_its_diff() {
        let dir = std::env::temp_dir().join(format!("korupsi-applied-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.rs");
        std::fs::write(&file, "one\nTWO\nthree\nFOUR\n").unwrap();
        let path = file.to_string_lossy();
        let edit = json!({ "file_path": path, "old_string": "two", "new_string": "TWO" });
        let d = applied_diff(None, "Edit", &edit).unwrap();
        assert_eq!((d.original.as_str(), d.proposed.as_str()), ("one\ntwo\nthree\nFOUR\n", "one\nTWO\nthree\nFOUR\n"));
        let multi = json!({ "file_path": path, "edits": [
            { "old_string": "two", "new_string": "TWO" },
            { "old_string": "four", "new_string": "FOUR" },
        ] });
        assert_eq!(applied_diff(None, "MultiEdit", &multi).unwrap().original, "one\ntwo\nthree\nfour\n");
        let not_yet = json!({ "file_path": path, "old_string": "three", "new_string": "3" });
        assert!(applied_diff(None, "Edit", &not_yet).is_none(), "an edit not on disk yet is left to prepare_diff");
        let written = applied_diff(None, "Write", &json!({ "file_path": path, "content": "x" })).unwrap();
        assert_eq!(written.original, "", "a new file was empty before");
    }

    #[test]
    fn the_changed_line_is_found() {
        assert_eq!(first_changed_line("a\nb\nc\n", "a\nB\nc\n"), 2);
        assert_eq!(first_changed_line("", "new\n"), 1);
        assert_eq!(first_changed_line("a\nb\n", "a\nb\nc\n"), 3, "added at the end");
        assert_eq!(first_changed_line("a\nb\nc\n", "a\nb\n"), 2, "removed at the end: the last line left");
    }

    #[test]
    fn partial_input_writes_only_the_kept_hunks() {
        let edit = json!({ "file_path": "a.rs", "old_string": "a", "new_string": "b" });
        let out = partial_input("Edit", &edit, "a\nx\n", "b\nx\n").unwrap();
        assert_eq!(out["old_string"], "a\nx\n");
        assert_eq!(out["new_string"], "b\nx\n");
        assert_eq!(compute_proposed("Edit", &out, "a\nx\n").unwrap(), "b\nx\n");

        let multi = json!({ "file_path": "a.rs", "edits": [{ "old_string": "a", "new_string": "b" }, { "old_string": "x", "new_string": "y" }] });
        let out = partial_input("MultiEdit", &multi, "a\nx\n", "a\ny\n").unwrap();
        assert_eq!(compute_proposed("MultiEdit", &out, "a\nx\n").unwrap(), "a\ny\n");

        let write = json!({ "file_path": "a.rs", "content": "new" });
        assert_eq!(partial_input("Write", &write, "old", "mixed").unwrap()["content"], "mixed");
        assert!(partial_input("Edit", &edit, "", "b").is_none(), "nothing to match in an empty file");
    }

    #[test]
    fn edit_replaces_target_substring() {
        let input = json!({
            "file_path": "src/main.rs",
            "old_string": "hello",
            "new_string": "world"
        });
        let proposed = compute_proposed("Edit", &input, "hello there").unwrap();
        assert_eq!(proposed, "world there");
    }

    #[test]
    fn write_uses_new_content() {
        let input = json!({
            "file_path": "README.md",
            "content": "# New Project\n"
        });
        let proposed = compute_proposed("Write", &input, "old content").unwrap();
        assert_eq!(proposed, "# New Project\n");
    }

    #[test]
    fn multi_edit_applies_all_edits_sequentially() {
        let input = json!({
            "file_path": "lib.rs",
            "edits": [
                { "old_string": "foo", "new_string": "bar" },
                { "old_string": "bar", "new_string": "baz" }
            ]
        });
        let proposed = compute_proposed("MultiEdit", &input, "foo").unwrap();
        assert_eq!(proposed, "baz");
    }
}
