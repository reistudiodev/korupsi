//! Claude Code's saved chats (`~/.claude/projects/<slug>/<id>.jsonl`), as
//! the phone lists and replays them.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// A transcript file modified more recently than this whose last line starts a
/// turn (`user` or `tool_use`) is treated as actively running on disk.
const ACTIVE_TRANSCRIPT_SECS: f64 = 120.0;

/// Claude Code names a project's folder after its path: every character
/// other than an ASCII letter or digit becomes `-`.
pub fn slug(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

pub fn projects_root(home: &Path) -> PathBuf {
    home.join(".claude/projects")
}

/// The transcripts folder for `cwd`, if Claude Code has been used there.
pub fn project_dir(home: &Path, cwd: &Path) -> Option<PathBuf> {
    let real = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let path = real.to_string_lossy();
    let base = projects_root(home);
    [slug(&path), path.replace('/', "-")].into_iter().map(|s| base.join(s)).find(|d| d.is_dir())
}

fn modified(path: &Path) -> Option<f64> {
    Some(std::fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs_f64())
}

fn lines(data: &[u8]) -> impl Iterator<Item = Value> + '_ {
    data.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok())
}

fn user_text(obj: &Value) -> Option<String> {
    let content = &obj["message"]["content"];
    if let Some(t) = content.as_str() {
        return Some(t.to_owned());
    }
    content.as_array()?.iter().find(|b| b["type"] == "text")?["text"].as_str().map(str::to_owned)
}

/// Korupsi's plugin-data root (`<data>/plugin-data`), matching `korupsi_plugin_sdk::dirs`.
fn plugin_data_root(home: &Path) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Korupsi")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Korupsi")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("korupsi")
    };
    base.join("plugin-data")
}

/// Worktree directories created under `<cwd>/.claude/worktrees/*`.
fn worktree_dirs(cwd: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cwd.join(".claude/worktrees")) else {
        return Vec::new();
    };
    entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

/// Plugin session transcript folders (`sessions`, `agy-sessions`, `engine-sessions`).
fn plugin_session_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(plugin_data_root(home)).into_iter().flatten().flatten() {
        let base = entry.path();
        if !base.is_dir() {
            continue;
        }
        for sub in ["sessions", "agy-sessions", "engine-sessions"] {
            let dir = base.join(sub);
            if dir.is_dir() {
                dirs.push(dir);
            }
        }
    }
    dirs
}

fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Whether `data` represents a transcript whose turn appears to be actively running right now.
pub fn initial_busy(path: &Path, data: &[u8]) -> bool {
    let Some(mtime) = modified(path) else {
        return false;
    };
    if (now_secs() - mtime).abs() > ACTIVE_TRANSCRIPT_SECS {
        return false;
    }
    let mut running = false;
    for obj in lines(data) {
        if let Some(state) = turn_state(&obj) {
            running = state;
        }
    }
    running
}

/// `{id, title, timestamp, messages, running, status?}` for one transcript; `None` if empty.
pub fn summary(path: &Path) -> Option<Value> {
    let data = std::fs::read(path).ok()?;
    let mtime = modified(path)?;
    let (mut title, mut custom, mut count) = (None::<String>, None::<String>, 0);
    let mut last_turn_running = false;
    for obj in lines(&data) {
        let kind = obj["type"].as_str();
        if let Some(state) = turn_state(&obj) {
            last_turn_running = state;
        }
        if kind == Some("custom-title") {
            if let Some(t) = obj["customTitle"].as_str().filter(|t| !t.is_empty()) {
                custom = Some(t.to_owned());
            }
            continue;
        }
        if !matches!(kind, Some("user" | "assistant")) || obj["isSidechain"] == true {
            continue;
        }
        count += 1;
        if kind == Some("user") && title.is_none() && obj["isMeta"] != true {
            if let Some(text) = user_text(&obj).filter(|t| !t.starts_with('<')) {
                title = Some(text.lines().next().unwrap_or("").trim().to_owned());
            }
        }
    }
    if count == 0 {
        return None;
    }
    let id = path.file_stem()?.to_string_lossy().into_owned();
    let title: String = custom.or(title).unwrap_or_else(|| "Conversation".into()).chars().take(80).collect();
    let running = last_turn_running && (now_secs() - mtime).abs() <= ACTIVE_TRANSCRIPT_SECS;
    let mut obj = json!({
        "id": id,
        "title": title,
        "timestamp": mtime,
        "messages": count,
        "running": running,
        "waiting": false,
    });
    if running {
        obj["status"] = json!("Working…");
    }
    Some(obj)
}

/// Resolves a session transcript file across Claude Code projects, worktrees,
/// and Makelar Code plugin session folders (`sessions`, `agy-sessions`, `engine-sessions`).
pub fn find_session_file(home: &Path, cwd: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return None;
    }
    let file_name = format!("{id}.jsonl");
    if let Some(dir) = project_dir(home, cwd) {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for wt in worktree_dirs(cwd) {
        if let Some(dir) = project_dir(home, &wt) {
            let candidate = dir.join(&file_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in plugin_session_dirs(home) {
        let candidate = dir.join(&file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Lightweight fingerprint of `.jsonl` files relevant to `cwd` so a disk watcher
/// can push `sessions` updates without parsing transcripts on every tick.
pub fn dir_fingerprint(home: &Path, cwd: &Path) -> Vec<(String, u64, u64)> {
    let mut dirs = Vec::new();
    if let Some(dir) = project_dir(home, cwd) {
        dirs.push(dir);
    }
    for wt in worktree_dirs(cwd) {
        if let Some(dir) = project_dir(home, &wt) {
            dirs.push(dir);
        }
    }
    dirs.extend(plugin_session_dirs(home));

    let mut entries = Vec::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            entries.push((path.to_string_lossy().into_owned(), meta.len(), mtime_ms));
        }
    }
    entries.sort();
    entries
}

/// The chats saved for `cwd`, newest first (at most 200), across Claude Code,
/// its worktrees, and Korupsi plugin session folders.
pub fn list_sessions(home: &Path, cwd: &Path) -> Vec<Value> {
    let canonical_cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Value> = Vec::new();

    let mut push_from_dir = |dir: &Path, filter_cwd: Option<&Path>| {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            if let Some(target_cwd) = filter_cwd {
                let matches = recorded_cwd(&path)
                    .map(|c| {
                        let p = PathBuf::from(&c);
                        p.canonicalize().unwrap_or(p) == target_cwd
                    })
                    .unwrap_or(false);
                if !matches {
                    continue;
                }
            }
            if let Some(sum) = summary(&path) {
                if let Some(id) = sum["id"].as_str() {
                    if seen.insert(id.to_owned()) {
                        out.push(sum);
                    }
                }
            }
        }
    };

    if let Some(dir) = project_dir(home, cwd) {
        push_from_dir(&dir, None);
    }
    for wt in worktree_dirs(cwd) {
        if let Some(dir) = project_dir(home, &wt) {
            push_from_dir(&dir, None);
        }
    }
    for dir in plugin_session_dirs(home) {
        push_from_dir(&dir, Some(&canonical_cwd));
    }

    out.sort_by(|a, b| b["timestamp"].as_f64().unwrap_or(0.0).total_cmp(&a["timestamp"].as_f64().unwrap_or(0.0)));
    out.truncate(200);
    out
}

/// The folder a transcript was recorded in (its first lines say).
pub fn recorded_cwd(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = Vec::new();
    std::fs::File::open(path).ok()?.take(64 * 1024).read_to_end(&mut head).ok()?;
    let cwd = lines(&head).find_map(|o| o["cwd"].as_str().map(str::to_owned));
    cwd
}

/// Folders Claude Code was used in, most recent first (at most 30).
pub fn list_projects(home: &Path) -> Vec<Value> {
    let mut recent: Vec<(String, f64)> = Vec::new();
    for dir in std::fs::read_dir(projects_root(home)).into_iter().flatten().flatten() {
        let newest = std::fs::read_dir(dir.path())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .filter_map(|p| Some((modified(&p)?, p)))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        let Some((time, file)) = newest else { continue };
        let Some(cwd) = recorded_cwd(&file).filter(|c| Path::new(c).is_dir()) else { continue };
        recent.push((cwd, time));
    }
    recent.sort_by(|a, b| b.1.total_cmp(&a.1));
    recent.into_iter().take(30).map(|(path, t)| json!({ "path": path, "timestamp": t })).collect()
}

/// Whether a transcript line means a turn is running (a prompt, or a tool
/// call) or done (an answer that ends the turn).
pub fn turn_state(obj: &Value) -> Option<bool> {
    if obj["isSidechain"] == true || !obj["message"].is_object() {
        return None;
    }
    match obj["type"].as_str()? {
        "user" => Some(true),
        "assistant" => {
            let stop = obj["message"]["stop_reason"].as_str();
            Some(stop.is_none() || stop == Some("tool_use"))
        }
        _ => None,
    }
}

/// One transcript line as a stream event (tool output shortened), or
/// `None` if the phone skips it.
pub fn replay_event(obj: &Value) -> Option<Value> {
    let kind = obj["type"].as_str().filter(|k| *k == "user" || *k == "assistant")?;
    if obj["isSidechain"] == true || obj["isMeta"] == true || !obj["message"].is_object() {
        return None;
    }
    let content = &obj["message"]["content"];
    let raw: Vec<Value> = match content.as_str() {
        Some(t) => vec![json!({ "type": "text", "text": t })],
        None => content.as_array().cloned().unwrap_or_default(),
    };
    let blocks: Vec<Value> = raw
        .into_iter()
        .filter_map(|block| match block["type"].as_str()? {
            "text" => {
                let t = block["text"].as_str().filter(|t| !t.starts_with('<'))?;
                Some(json!({ "type": "text", "text": t }))
            }
            "tool_use" => Some(block),
            "tool_result" => {
                let text = match &block["content"] {
                    Value::String(s) => s.clone(),
                    Value::Array(a) => a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                let mut short = block.clone();
                short["content"] = Value::String(text.chars().take(2000).collect());
                Some(short)
            }
            "image" => Some(json!({ "type": "text", "text": "[image]" })),
            _ => None,
        })
        .collect();
    (!blocks.is_empty()).then(|| json!({ "type": kind, "message": { "role": kind, "content": blocks } }))
}

/// How many messages one page of a replayed chat holds.
pub const REPLAY_PAGE: usize = 400;

/// A transcript's messages as stream events (the last 400).
pub fn replay(data: &[u8]) -> Vec<Value> {
    replay_page(data, 0).0
}

/// The page of messages just before the newest `skip` (*Show more* on an old
/// chat), and whether there are earlier ones still.
pub fn replay_page(data: &[u8], skip: usize) -> (Vec<Value>, bool) {
    let mut events: Vec<Value> = lines(data).filter_map(|o| replay_event(&o)).collect();
    let end = events.len().saturating_sub(skip);
    let start = end.saturating_sub(REPLAY_PAGE);
    events.truncate(end);
    events.drain(..start);
    (events, start > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_replays_a_chat() {
        // A short base: slugs of long temp paths exceed file name limits.
        let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
        let home = base.join(format!("korupsi-phone-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let cwd = home.join("my project");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd_real = cwd.canonicalize().unwrap();
        let dir = projects_root(&home).join(slug(&cwd_real.to_string_lossy()));
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = [
            json!({"type": "user", "cwd": cwd_real, "message": {"role": "user", "content": "Fix the bug\nplease"}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done"}, {"type": "tool_use", "id": "t"}], "stop_reason": "tool_use"}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": [{"type": "text", "text": "x".repeat(5000)}]}]}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "meta"}}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        std::fs::write(dir.join("abc.jsonl"), &transcript).unwrap();

        let sessions = list_sessions(&home, &cwd);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "abc");
        assert_eq!(sessions[0]["title"], "Fix the bug");
        assert_eq!(list_projects(&home)[0]["path"], cwd_real.to_string_lossy().as_ref());

        let events = replay(transcript.as_bytes());
        assert_eq!(events.len(), 3, "meta line skipped");
        assert_eq!(events[2]["message"]["content"][0]["content"].as_str().unwrap().len(), 2000);
        assert_eq!(turn_state(&serde_json::from_str(transcript.lines().nth(1).unwrap()).unwrap()), Some(true));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn pages_back_through_a_long_chat() {
        let long = (0..REPLAY_PAGE + 50)
            .map(|i| json!({"type": "user", "message": {"role": "user", "content": format!("m{i}")}}).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let (newest, more) = replay_page(long.as_bytes(), 0);
        assert_eq!((newest.len(), more), (REPLAY_PAGE, true));
        assert_eq!(newest[0]["message"]["content"][0]["text"], "m50");
        let (older, more) = replay_page(long.as_bytes(), newest.len());
        assert_eq!((older.len(), more), (50, false));
        assert_eq!(older[49]["message"]["content"][0]["text"], "m49");
        assert!(replay_page(long.as_bytes(), 10_000).0.is_empty());
    }
}
