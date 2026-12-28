//! Bookmarked replies, per conversation, in the plugin's data folder
//! (`bookmarks.json`: session id → reply keys). A key is a hash of the
//! reply's text (`state::bookmark_key`), so it survives reopening.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("bookmarks.json")
}

fn load_all(data_dir: &Path) -> Map<String, Value> {
    std::fs::read_to_string(file(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// The bookmarks of conversation `session_id`.
pub fn load(data_dir: &Path, session_id: &str) -> HashSet<String> {
    load_all(data_dir)
        .get(session_id)
        .and_then(Value::as_array)
        .map(|keys| keys.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

/// Saves the bookmarks of conversation `session_id` (none: forgets it).
pub fn save(data_dir: &Path, session_id: &str, keys: &HashSet<String>) {
    let mut all = load_all(data_dir);
    if keys.is_empty() {
        all.remove(session_id);
    } else {
        let mut sorted: Vec<&String> = keys.iter().collect();
        sorted.sort();
        all.insert(session_id.to_string(), sorted.into_iter().map(|k| Value::String(k.clone())).collect());
    }
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(file(data_dir), Value::Object(all).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_are_kept_per_conversation() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("claude_bookmarks_{nanos}"));
        save(&dir, "s1", &HashSet::from(["a".to_string(), "b".to_string()]));
        save(&dir, "s2", &HashSet::from(["c".to_string()]));
        assert_eq!(load(&dir, "s1").len(), 2);
        save(&dir, "s1", &HashSet::new());
        assert!(load(&dir, "s1").is_empty());
        assert_eq!(load(&dir, "s2"), HashSet::from(["c".to_string()]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
