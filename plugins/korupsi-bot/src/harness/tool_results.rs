//! Oversized tool results (`tool_result_read`): a result longer than [`LIMIT`]
//! characters reaches the model cut, with a notice; the whole of it is kept
//! under the bot's folder for a day, and the bot reads the rest with
//! `tool_result_read`, from the same conversation only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

use crate::store::atomic_write;

/// The most characters of a tool result a model gets at once.
pub const LIMIT: usize = 16_000;
/// How long a kept result can be read.
pub const KEEP_FOR: Duration = Duration::from_secs(24 * 60 * 60);

fn dir(bot_dir: &Path) -> PathBuf {
    bot_dir.join("tool-results")
}

/// `text` as the model gets it: whole when short, else its first [`LIMIT`]
/// characters and how to read on (the whole kept for `lane`).
pub fn cap(bot_dir: &Path, lane: &str, tool: &str, text: String) -> String {
    let total = text.chars().count();
    if total <= LIMIT {
        return text;
    }
    prune(bot_dir, SystemTime::now());
    let id = new_id();
    let kept = json!({ "lane": lane, "tool": tool, "text": text });
    let saved = fs::create_dir_all(dir(bot_dir)).is_ok() && atomic_write(&dir(bot_dir).join(format!("{id}.json")), kept.to_string().as_bytes()).is_ok();
    let head = &text[..byte_at(&text, LIMIT)];
    if saved {
        format!(
            "{head}\n\n[Result cut: showing {LIMIT} of {total} characters. Read the rest with tool_result_read(id: \"{id}\", offset: {LIMIT}).]"
        )
    } else {
        format!("{head}\n\n[Result cut: showing {LIMIT} of {total} characters; the rest couldn't be kept.]")
    }
}

/// Up to [`LIMIT`] characters of kept result `id` from character `offset`,
/// for the conversation `lane` that got it.
pub fn read(bot_dir: &Path, lane: &str, id: &str, offset: usize) -> Result<String, String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("Give the `id` from the result's notice.".into());
    }
    let path = dir(bot_dir).join(format!("{id}.json"));
    let expired = fs::metadata(&path)
        .and_then(|m| m.modified())
        .map(|t| SystemTime::now().duration_since(t).unwrap_or_default() > KEEP_FOR)
        .unwrap_or(true);
    let kept: Value = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|_| !expired)
        .ok_or_else(|| format!("Result `{id}` isn't stored any more: full results are only kept for 24 hours."))?;
    let owner = kept["lane"].as_str().unwrap_or_default();
    if !owner.is_empty() && !lane.is_empty() && owner != lane {
        return Err(format!("Result `{id}` belongs to another conversation."));
    }
    let text = kept["text"].as_str().unwrap_or_default();
    let total = text.chars().count();
    if offset >= total {
        return Err(format!("Offset {offset} is past the end ({total} characters)."));
    }
    let from = byte_at(text, offset);
    let to = byte_at(text, offset + LIMIT);
    let mut out = text[from..to].to_string();
    let end = (offset + LIMIT).min(total);
    if end < total {
        out.push_str(&format!("\n\n[Characters {offset}–{end} of {total}. Continue with tool_result_read(id: \"{id}\", offset: {end}).]"));
    } else {
        out.push_str(&format!("\n\n[Characters {offset}–{end} of {total}: the end.]"));
    }
    Ok(out)
}

/// Kept results older than [`KEEP_FOR`] go.
pub fn prune(bot_dir: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(dir(bot_dir)) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).unwrap_or_default() > KEEP_FOR);
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// The byte where character `n` starts (the end when there are fewer).
fn byte_at(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map_or(s.len(), |(i, _)| i)
}

fn new_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kbot-tool-results-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn id_in(notice: &str) -> String {
        let at = notice.rfind("id: \"").unwrap() + 5;
        notice[at..].split('"').next().unwrap().to_string()
    }

    #[test]
    fn a_short_result_is_left_alone() {
        let d = scratch("short");
        assert_eq!(cap(&d, "lane", "t", "hello".into()), "hello");
        assert!(!dir(&d).exists());
    }

    #[test]
    fn a_long_result_is_cut_and_read_on_to_its_end() {
        let d = scratch("long");
        // Multi-byte characters: cut on characters, not bytes.
        let text: String = "é".repeat(LIMIT * 2 + 10);
        let shown = cap(&d, "chat:a:t1", "session_search", text.clone());
        assert!(shown.starts_with(&"é".repeat(LIMIT)));
        assert!(shown.contains(&format!("showing {LIMIT} of {}", LIMIT * 2 + 10)));
        let id = id_in(&shown);
        let second = read(&d, "chat:a:t1", &id, LIMIT).unwrap();
        assert!(second.starts_with(&"é".repeat(LIMIT)));
        assert!(second.contains(&format!("offset: {}", LIMIT * 2)));
        let last = read(&d, "chat:a:t1", &id, LIMIT * 2).unwrap();
        assert!(last.starts_with(&"é".repeat(10)));
        assert!(last.contains("the end"));
        assert!(read(&d, "chat:a:t1", &id, LIMIT * 3).is_err());
    }

    #[test]
    fn another_conversation_or_a_made_up_id_cannot_read_it() {
        let d = scratch("owner");
        let shown = cap(&d, "chat:a:t1", "t", "x".repeat(LIMIT + 1));
        let id = id_in(&shown);
        assert!(read(&d, "chat:a:t2", &id, 0).is_err());
        assert!(read(&d, "chat:a:t1", "../secrets", 0).is_err());
        assert!(read(&d, "chat:a:t1", "0000", 0).is_err());
    }

    #[test]
    fn kept_results_go_after_a_day() {
        let d = scratch("prune");
        let id = id_in(&cap(&d, "l", "t", "x".repeat(LIMIT + 1)));
        prune(&d, SystemTime::now() + KEEP_FOR + Duration::from_secs(60));
        assert!(read(&d, "l", &id, 0).is_err());
    }
}
