//! Browser step evidence: every browser step a bot takes leaves a log line and
//! a screenshot in `bots/<id>/evidence/<conversation>/`, so what it did can
//! be retraced. Typed text is never written (only its length), files are the
//! person's alone (0600), backups leave them out, and a conversation stops
//! keeping screenshots past 200 MB (its log past 50 MB), so a bot going in
//! circles can't fill the disk.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const MAX_SHOTS_BYTES: u64 = 200 * 1024 * 1024;
pub const MAX_LOG_BYTES: u64 = 50 * 1024 * 1024;
pub const LOG: &str = "steps.jsonl";

/// A conversation's evidence folder.
pub fn dir_for(bot_dir: &Path, tab_key: &str) -> PathBuf {
    bot_dir.join("evidence").join(crate::store::sanitize_slug(tab_key))
}

fn folder_bytes(dir: &Path, skip: &str) -> u64 {
    fs::read_dir(dir)
        .map(|r| r.flatten().filter(|e| e.file_name() != skip).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

#[cfg(unix)]
fn owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn owner_only(_: &Path) {}

/// The step's arguments as they may be kept: typed text and values become
/// their length.
pub fn safe_args(tool: &str, args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(obj) = out.as_object_mut() {
        for key in ["text", "value", "password", "secret", "code", "script"] {
            if let Some(v) = obj.get(key).and_then(Value::as_str).map(|s| s.chars().count()) {
                obj.insert(key.to_string(), json!(format!("<{v} characters>")));
            }
        }
        if tool == "browser_eval" {
            obj.remove("expression");
            obj.insert("expression".into(), json!("<script>"));
        }
    }
    out
}

/// Records one step. `shot` is a screenshot just taken (moved into the
/// folder, unless it is full). Returns the screenshot's path when kept.
pub fn record(dir: &Path, tool: &str, args: &Value, result: &Result<String, String>, url: &str, title: &str, shot: Option<&Path>) -> Option<PathBuf> {
    fs::create_dir_all(dir).ok()?;
    let log = dir.join(LOG);
    if fs::metadata(&log).map(|m| m.len()).unwrap_or(0) > MAX_LOG_BYTES {
        return None;
    }
    let at = crate::store::now_secs();
    let kept = shot.and_then(|src| {
        if folder_bytes(dir, LOG) > MAX_SHOTS_BYTES {
            return None;
        }
        let n = fs::read_dir(dir).map(|r| r.count()).unwrap_or(0);
        let dst = dir.join(format!("step-{at}-{n:05}.jpg"));
        fs::copy(src, &dst).ok()?;
        owner_only(&dst);
        Some(dst)
    });
    let line = json!({
        "at": at,
        "tool": tool,
        "args": safe_args(tool, args),
        "ok": result.is_ok(),
        "error": result.as_ref().err(),
        "url": url,
        "title": title,
        "shot": kept.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()),
    });
    let mut f = OpenOptions::new().create(true).append(true).open(&log).ok()?;
    let _ = writeln!(f, "{line}");
    owner_only(&log);
    kept
}

/// The last `n` steps (oldest first) and how many there are, reading only
/// the log's tail, which may be large.
pub fn recent(dir: &Path, n: usize) -> (Vec<Value>, usize) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(dir.join(LOG)) else { return (Vec::new(), 0) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(64 * 1024);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), 0);
    }
    let mut tail = String::new();
    let _ = f.read_to_string(&mut tail);
    let mut lines: Vec<&str> = tail.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // cut mid-line
    }
    // Counting every step would read the whole log: past the tail, "more".
    let total = if start == 0 { lines.len() } else { lines.len() + 1 };
    let parsed: Vec<Value> = lines.iter().rev().take(n).filter_map(|l| serde_json::from_str(l).ok()).collect::<Vec<_>>().into_iter().rev().collect();
    (parsed, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text_is_never_kept() {
        let a = safe_args("browser_type", &json!({ "selector": "#pw", "text": "hunter2" }));
        assert_eq!(a, json!({ "selector": "#pw", "text": "<7 characters>" }));
        assert_eq!(safe_args("browser_eval", &json!({ "expression": "document.cookie" }))["expression"], "<script>");
    }

    #[test]
    fn steps_are_logged_with_their_screenshots() {
        let root = std::env::temp_dir().join(format!("kbot-evidence-{}-{}", std::process::id(), crate::store::now_secs()));
        let dir = dir_for(&root, "chat:ada:main");
        let shot = root.join("frame.jpg");
        fs::create_dir_all(&root).unwrap();
        fs::write(&shot, b"jpeg").unwrap();
        let kept = record(&dir, "browser_open", &json!({ "url": "https://x.dev" }), &Ok("opened".into()), "https://x.dev/", "X", Some(&shot)).unwrap();
        assert!(kept.is_file());
        record(&dir, "browser_click", &json!({ "selector": "#go" }), &Err("No such element".into()), "https://x.dev/", "X", None);
        let (all, total) = recent(&dir, 20);
        assert_eq!((all.len(), total), (2, 2));
        assert_eq!((all[0]["tool"].as_str(), all[0]["ok"].as_bool()), (Some("browser_open"), Some(true)));
        assert_eq!(all[1]["error"], "No such element");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = fs::remove_dir_all(root);
    }
}
