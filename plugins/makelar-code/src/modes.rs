//! The permission mode each conversation was last in, so resuming one
//! brings its mode back (the extension's `persist_session_permission_mode`).
//! Kept in the plugin's data folder as `session-modes.json`: a list of
//! `[session id, mode]`, most recent last.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Conversations remembered; the oldest are forgotten first.
const KEEP: usize = 500;

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("session-modes.json")
}

fn load(data_dir: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(file(data_dir)) else { return Vec::new() };
    let Ok(Value::Array(list)) = serde_json::from_str(&text) else { return Vec::new() };
    list.iter()
        .filter_map(|pair| Some((pair[0].as_str()?.to_string(), pair[1].as_str()?.to_string())))
        .collect()
}

/// The mode `session_id` was last in.
pub fn mode_for(data_dir: &Path, session_id: &str) -> Option<String> {
    load(data_dir).into_iter().rev().find(|(id, _)| id == session_id).map(|(_, mode)| mode)
}

/// Remembers `mode` for `session_id`.
pub fn remember(data_dir: &Path, session_id: &str, mode: &str) {
    if session_id.is_empty() {
        return;
    }
    let mut list = load(data_dir);
    if list.last().is_some_and(|(id, m)| id == session_id && m == mode) {
        return;
    }
    list.retain(|(id, _)| id != session_id);
    list.push((session_id.to_string(), mode.to_string()));
    let skip = list.len().saturating_sub(KEEP);
    let json: Vec<Value> = list[skip..].iter().map(|(id, m)| serde_json::json!([id, m])).collect();
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(file(data_dir), Value::Array(json).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversations_mode_comes_back() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("claude_modes_{nanos}"));
        assert_eq!(mode_for(&dir, "s1"), None);
        remember(&dir, "s1", "plan");
        remember(&dir, "s2", "acceptEdits");
        remember(&dir, "s1", "auto");
        assert_eq!(mode_for(&dir, "s1").as_deref(), Some("auto"));
        assert_eq!(mode_for(&dir, "s2").as_deref(), Some("acceptEdits"));
        assert_eq!(load(&dir).len(), 2, "one entry per conversation");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
