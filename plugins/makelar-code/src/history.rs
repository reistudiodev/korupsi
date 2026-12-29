//! Conversation history for every engine: Claude Code's transcripts in
//! `~/.claude/projects/<slug>/*.jsonl`, Pi's in Makelar Code session folders,
//! and Makelar's in Grok's home (`grok/sessions/<cwd>/<id>/`). Each entry says
//! which engine ran it; opening one resumes it there.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agent::kind::EngineKind;
use crate::events::{self, ModelUsageStats};
use crate::state::{Item, ItemKind};

#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub timestamp: u64,
    pub message_count: usize,
    /// The transcript, or Grok's session folder.
    pub path: PathBuf,
    /// The title is the saved one (a rename; Grok names its conversations),
    /// not a first message to reuse.
    pub renamed: bool,
    /// The worktree folder it works in, when not the workspace itself.
    pub worktree: Option<String>,
    /// Which agent ran it: opening it resumes on that one.
    pub engine: EngineKind,
}

/// The transcript entry a rename appends (Claude Code's own format).
const CUSTOM_TITLE: &str = "custom-title";

/// Renames a saved conversation: appends a `custom-title` entry to its
/// transcript, which Claude Code and the extension read too.
pub fn append_custom_title(path: &Path, session_id: &str, title: &str) -> Result<(), String> {
    use std::io::Write as _;
    let title = title.trim();
    if title.is_empty() {
        return Err("Enter a title.".into());
    }
    let line = serde_json::json!({ "type": CUSTOM_TITLE, "sessionId": session_id, "customTitle": title });
    let mut file = std::fs::OpenOptions::new().append(true).open(path).map_err(|e| format!("Couldn't rename: {e}"))?;
    writeln!(file, "{line}").map_err(|e| format!("Couldn't rename: {e}"))
}

/// Renames a saved conversation whatever saved it: a transcript for Claude
/// Code, Grok's `summary.json` for a Makelar session.
pub fn rename_session(path: &Path, session_id: &str, title: &str) -> Result<(), String> {
    if path.is_dir() {
        rename_grok_session(path, title)
    } else {
        append_custom_title(path, session_id, title)
    }
}

/// Grok titles its conversations in `summary.json`; write ours there. A
/// temporary file and a rename keep a reader from seeing half a summary.
fn rename_grok_session(dir: &Path, title: &str) -> Result<(), String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Enter a title.".into());
    }
    let file = dir.join("summary.json");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("Couldn't rename: {e}"))?;
    let mut summary: Value = serde_json::from_str(&text).map_err(|e| format!("Couldn't rename: {e}"))?;
    summary["generated_title"] = Value::String(title.to_string());
    let body = serde_json::to_vec(&summary).map_err(|e| format!("Couldn't rename: {e}"))?;
    let temporary = dir.join(".summary.json.korupsi");
    std::fs::write(&temporary, body).map_err(|e| format!("Couldn't rename: {e}"))?;
    std::fs::rename(&temporary, &file).map_err(|e| format!("Couldn't rename: {e}"))
}

/// Saves an exported conversation in ~/Downloads under `name` (a free
/// name: "conversation (2).txt" if taken). Returns where.
pub fn save_export(text: &str, name: &str) -> Result<PathBuf, String> {
    let home = korupsi_plugin_sdk::home_dir().ok_or("No home folder.")?;
    let dir = home.join("Downloads");
    let name = Path::new(name).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "conversation.txt".into());
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem.to_string(), format!(".{ext}")),
        None => (name.clone(), String::new()),
    };
    let mut path = dir.join(&name);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("Couldn't save the export: {e}"))?;
    Ok(path)
}

/// The transcript of conversation `session_id` in `workspace`.
pub fn session_file(workspace: &Path, session_id: &str) -> Option<PathBuf> {
    let path = project_dir(workspace)?.join(format!("{session_id}.jsonl"));
    path.exists().then_some(path)
}

/// Where Claude Code keeps `workspace`'s transcripts, made or not yet.
pub fn project_dir_for(workspace: &Path) -> Option<PathBuf> {
    let canonical = korupsi_plugin_sdk::dirs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    Some(korupsi_plugin_sdk::home_dir()?.join(".claude/projects").join(project_slug(&canonical.to_string_lossy())))
}

/// The project directory under `~/.claude/projects/` for `workspace`.
pub fn project_dir(workspace: &Path) -> Option<PathBuf> {
    // As Claude Code sees its folder: `C:\Users\…`, never `\\?\C:\…`.
    let canonical = korupsi_plugin_sdk::dirs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let slug = project_slug(&canonical.to_string_lossy());
    let home = korupsi_plugin_sdk::home_dir()?;
    let dir = home.join(".claude/projects").join(slug);
    dir.exists().then_some(dir)
}

/// Claude Code's name for a folder's project: every character but ASCII
/// letters and digits becomes `-` (so `/.claude/` is `--claude-`).
fn project_slug(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The worktrees made in `workspace` (`.claude/worktrees/*`, and where
/// `makelarCode.worktree.location` puts them).
pub fn worktree_dirs(workspace: &Path) -> Vec<PathBuf> {
    crate::worktree::list(workspace, &crate::settings::worktree_config(workspace.to_str()))
}

/// Lists all sessions for `workspace`, sorted by most recent first.
pub fn list_sessions(workspace: &Path) -> Vec<SessionSummary> {
    let mut sessions = Vec::new();
    let canonical = korupsi_plugin_sdk::dirs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let canonical_str = canonical.to_string_lossy().to_string();
    // The ids listed so far: a scan for each would be quadratic.
    let mut seen = std::collections::HashSet::new();

    // 1. Check ~/.claude/projects/<slug>
    if let Some(dir) = project_dir(workspace) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    if let Some(summary) = read_session_summary(&path, Some(&canonical_str)) {
                        seen.insert(summary.id.clone());
                        sessions.push(summary);
                    }
                }
            }
        }
    }

    // 2. Conversations in the workspace's worktrees: each folder is a
    // project of its own to Claude Code.
    for dir in worktree_dirs(workspace) {
        let cwd = korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap_or_else(|_| dir.clone()).to_string_lossy().to_string();
        let Some(project) = project_dir(&dir) else { continue };
        let Ok(entries) = std::fs::read_dir(project) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(mut summary) = read_session_summary(&path, Some(&cwd)) {
                if seen.insert(summary.id.clone()) {
                    summary.worktree = Some(dir.to_string_lossy().to_string());
                    sessions.push(summary);
                }
            }
        }
    }

    // 3. Also check Makelar / Pi sessions in every plugin's data folder
    // (<data>/plugin-data/*/sessions; Application Support on macOS).
    if let Some(app_support) = korupsi_plugin_sdk::dirs::plugin_data_root() {
        if let Ok(entries) = std::fs::read_dir(app_support) {
            for entry in entries.flatten() {
                let sessions_dir = entry.path().join("sessions");
                if sessions_dir.is_dir() {
                    if let Ok(files) = std::fs::read_dir(sessions_dir) {
                        for file in files.flatten() {
                            let path = file.path();
                            if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                                if let Some(summary) = read_session_summary(&path, Some(&canonical_str)) {
                                    if seen.insert(summary.id.clone()) {
                                        sessions.push(summary);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Makelar's conversations, in Grok's home in each Makelar Code data
    // folder.
    if let Some(app_support) = korupsi_plugin_sdk::dirs::plugin_data_root() {
        let data_dirs = std::fs::read_dir(app_support).into_iter().flatten().flatten();
        for dir in data_dirs.filter(|d| is_makelar_data_dir(&d.file_name().to_string_lossy())) {
            for summary in list_grok_sessions(&dir.path().join("grok/sessions"), &canonical_str) {
                if seen.insert(summary.id.clone()) {
                    sessions.push(summary);
                }
            }
        }
    }

    // Codex's own conversations in this folder, from its CLI or editor:
    // they resume on Codex.
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        for summary in list_codex_sessions(&home.join(".codex/sessions"), &canonical_str, SystemTime::now()) {
            if seen.insert(summary.id.clone()) {
                sessions.push(summary);
            }
        }
    }

    // 5. Antigravity's conversations, in the transcripts Makelar Code saves
    // for them (`save_agy_session`): agy keeps its own in a binary store.
    if let Some(app_support) = korupsi_plugin_sdk::dirs::plugin_data_root() {
        let data_dirs = std::fs::read_dir(app_support).into_iter().flatten().flatten();
        for dir in data_dirs.filter(|d| is_makelar_data_dir(&d.file_name().to_string_lossy())) {
            for summary in list_agy_sessions(&dir.path().join(AGY_SESSIONS), &canonical_str) {
                if seen.insert(summary.id.clone()) {
                    sessions.push(summary);
                }
            }
        }
    }

    // 6. Codex, API-model and ACP conversations, saved the same way.
    if let Some(app_support) = korupsi_plugin_sdk::dirs::plugin_data_root() {
        let data_dirs = std::fs::read_dir(app_support).into_iter().flatten().flatten();
        for dir in data_dirs.filter(|d| is_makelar_data_dir(&d.file_name().to_string_lossy())) {
            for summary in list_engine_sessions(&dir.path().join(ENGINE_SESSIONS), &canonical_str) {
                if seen.insert(summary.id.clone()) {
                    sessions.push(summary);
                }
            }
        }
    }

    sessions.sort_by_key(|s| std::cmp::Reverse(s.timestamp));
    sessions
}

/// The folder in Makelar Code's data folder with the transcripts of the
/// engines `agent_runtime` runs (Codex, API model, ACP CLIs).
const ENGINE_SESSIONS: &str = "engine-sessions";

/// Like `list_agy_sessions`, each with the engine its header names.
fn list_engine_sessions(root: &Path, workspace: &str) -> Vec<SessionSummary> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .filter_map(|p| {
            let (engine, worktree) = header_engine(&p)?;
            // A worktree removed since: the conversation opens in the workspace.
            let worktree = worktree.filter(|w| Path::new(w).is_dir());
            read_session_summary(&p, Some(workspace)).map(|summary| SessionSummary { engine, worktree, ..summary })
        })
        .collect()
}

/// The engine a saved transcript's `session` header names, and the
/// worktree it worked in.
fn header_engine(path: &Path) -> Option<(EngineKind, Option<String>)> {
    let file = File::open(path).ok()?;
    let first = BufReader::new(file).lines().next()?.ok()?;
    let v: serde_json::Value = serde_json::from_str(&first).ok()?;
    let engine = v["engine"].as_str().and_then(EngineKind::from_id)?;
    Some((engine, v["worktree"].as_str().map(str::to_owned)))
}

/// Makelar Code's data folders, each with a per-install suffix.
fn is_makelar_data_dir(name: &str) -> bool {
    name.starts_with("makelar-code")
}

/// The folder in Makelar Code's data folder with Antigravity's transcripts.
const AGY_SESSIONS: &str = "agy-sessions";

fn list_agy_sessions(root: &Path, workspace: &str) -> Vec<SessionSummary> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .filter_map(|p| read_session_summary(&p, Some(workspace)))
        .map(|summary| SessionSummary { engine: EngineKind::Antigravity, ..summary })
        .collect()
}

/// Saves Antigravity conversation `session_id` as a transcript the history
/// reads like Claude Code's: a `session` header with the folder, then the
/// messages. Rewritten whole each time, keeping the renames it had.
#[cfg(test)]
pub fn save_agy_session(data_dir: &Path, session_id: &str, workspace: &Path, items: &[Item]) -> std::io::Result<()> {
    save_engine_session(data_dir, EngineKind::Antigravity, session_id, workspace, None, items)
}

/// Saves a conversation of an engine whose transcripts Makelar Code keeps
/// itself (Antigravity, Codex, the API model, ACP CLIs), its engine in the
/// header so reopening it goes back to that engine.
pub fn save_engine_session(data_dir: &Path, engine: EngineKind, session_id: &str, workspace: &Path, worktree: Option<&str>, items: &[Item]) -> std::io::Result<()> {
    use serde_json::json;
    use std::io::Write as _;
    let dir = data_dir.join(if engine == EngineKind::Antigravity { AGY_SESSIONS } else { ENGINE_SESSIONS });
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{session_id}.jsonl"));
    let renames: Vec<String> = std::fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains(CUSTOM_TITLE))
        .map(str::to_string)
        .collect();
    let cwd = korupsi_plugin_sdk::dirs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut header = json!({ "type": "session", "id": session_id, "cwd": cwd.to_string_lossy(), "engine": engine.id() });
    if let Some(w) = worktree {
        header["worktree"] = json!(w);
    }
    let mut lines = vec![header.to_string()];
    for item in items {
        let line = match &item.kind {
            ItemKind::User { text, at, .. } => json!({ "type": "user", "at": at, "message": { "role": "user", "content": text } }),
            ItemKind::Assistant { text, .. } if !text.is_empty() => {
                json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": text }] } })
            }
            ItemKind::Tool { tool_use_id, name, input, outcome } => {
                let call = json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "tool_use", "id": tool_use_id, "name": name, "input": input }] } });
                lines.push(call.to_string());
                let Some((text, is_error)) = outcome else { continue };
                json!({ "type": "user", "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": tool_use_id, "content": text, "is_error": is_error }] } })
            }
            _ => continue,
        };
        lines.push(line.to_string());
    }
    lines.extend(renames);
    // A temporary file and a rename keep the history from reading half of it.
    let temporary = dir.join(format!(".{session_id}.jsonl.korupsi"));
    let mut file = File::create(&temporary)?;
    file.write_all((lines.join("\n") + "\n").as_bytes())?;
    drop(file);
    std::fs::rename(&temporary, &path)
}

/// Grok keeps `<sessions>/<encoded cwd>/<id>/`. The folder name isn't the
/// path when that gets long, so `summary.json` says where a session belongs.
/// Codex keeps no more than this many days of rollouts worth listing.
const CODEX_DAYS: u64 = 90;

/// What a Codex rollout line's message says, as the user typed it: the
/// request under Codex's editor context, none for its own injected notes.
fn codex_user_text(text: &str) -> Option<String> {
    let t = text.trim();
    if let Some((_, request)) = t.split_once("## My request for Codex:") {
        return Some(request.trim().to_owned()).filter(|r| !r.is_empty());
    }
    if t.is_empty() || t.starts_with('<') || t.starts_with("# Context from my IDE") || t.starts_with("# AGENTS.md") {
        return None;
    }
    Some(t.to_owned())
}

/// The text parts of a Codex message.
fn codex_text(payload: &Value) -> String {
    payload["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n")
}

/// Codex's rollouts (`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`) of
/// the last [`CODEX_DAYS`] whose folder is `workspace` (or a worktree in it).
pub fn list_codex_sessions(root: &Path, workspace: &str, now: SystemTime) -> Vec<SessionSummary> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") {
                let recent = e.metadata().and_then(|m| m.modified()).ok().and_then(|m| now.duration_since(m).ok()).is_some_and(|age| age.as_secs() <= CODEX_DAYS * 86_400);
                if recent {
                    files.push(p);
                }
            }
        }
    }
    // Each rollout read once per change: (modified, its folder, id, title, messages).
    type Seen = (SystemTime, String, String, String, usize);
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<PathBuf, Seen>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut out = Vec::new();
    for path in files {
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
        let known = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&path).filter(|c| c.0 == modified).cloned();
        let (_, cwd, id, title, count) = match known {
            Some(c) => c,
            None => {
                let read = read_codex_summary(&path).unwrap_or_default();
                let entry = (modified, read.0, read.1, read.2, read.3);
                cache.lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone(), entry.clone());
                entry
            }
        };
        let inside = cwd == workspace || cwd.strip_prefix(workspace).is_some_and(|rest| rest.starts_with('/'));
        if !inside || id.is_empty() || count == 0 {
            continue;
        }
        let timestamp = modified.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        out.push(SessionSummary {
            id,
            title,
            timestamp,
            message_count: count,
            path,
            renamed: false,
            worktree: (cwd != workspace).then_some(cwd),
            engine: EngineKind::Codex,
        });
    }
    out
}

/// A rollout's folder, id, first request and message count.
fn read_codex_summary(path: &Path) -> Option<(String, String, String, usize)> {
    let file = File::open(path).ok()?;
    let mut lines = BufReader::new(file).lines().map_while(Result::ok);
    let meta = lines.next().and_then(|l| serde_json::from_str::<Value>(&l).ok())?;
    if meta["type"] != "session_meta" {
        return None;
    }
    let cwd = meta["payload"]["cwd"].as_str().unwrap_or_default().to_owned();
    let id = meta["payload"]["id"].as_str()?.to_owned();
    {
        let (mut title, mut count) = (String::new(), 0);
        for line in lines {
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let p = &v["payload"];
            if v["type"] != "response_item" || p["type"] != "message" {
                continue;
            }
            match p["role"].as_str() {
                Some("user") => {
                    if let Some(t) = codex_user_text(&codex_text(p)) {
                        count += 1;
                        if title.is_empty() {
                            title = t.lines().next().unwrap_or_default().chars().take(80).collect();
                        }
                    }
                }
                Some("assistant") => count += 1,
                _ => {}
            }
        }
        Some((cwd, id, title, count))
    }
}

/// A Codex rollout as chat items: the user's requests, Codex's replies,
/// and the commands it ran with what they printed.
fn load_codex_session(path: &Path) -> Result<Loaded, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open session: {e}"))?;
    let mut items: Vec<Item> = Vec::new();
    let mut session_id = String::new();
    let mut calls: HashMap<String, usize> = HashMap::new();
    let push = |items: &mut Vec<Item>, kind: ItemKind| {
        let id = format!("i{}", items.len());
        items.push(Item { id, kind });
    };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let p = &v["payload"];
        if v["type"] == "session_meta" {
            session_id = p["id"].as_str().unwrap_or_default().to_owned();
            continue;
        }
        if v["type"] != "response_item" {
            continue;
        }
        match p["type"].as_str() {
            Some("message") => match p["role"].as_str() {
                Some("user") => {
                    if let Some(text) = codex_user_text(&codex_text(p)) {
                        push(&mut items, ItemKind::User { text, images: Vec::new(), at: 0.0, checkpoint: None });
                    }
                }
                Some("assistant") => {
                    let text = codex_text(p);
                    if !text.trim().is_empty() {
                        push(&mut items, ItemKind::Assistant { text, streaming: false });
                    }
                }
                _ => {}
            },
            Some("function_call") => {
                let args: Value = p["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null);
                // Codex's shell takes its command as a list.
                let command = match &args["command"] {
                    Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "),
                    Value::String(c) => c.clone(),
                    _ => String::new(),
                };
                let name = p["name"].as_str().unwrap_or("tool").to_owned();
                let input = if command.is_empty() { args } else { serde_json::json!({ "command": command }) };
                let name = if input.get("command").is_some() { "Bash".to_owned() } else { name };
                let call_id = p["call_id"].as_str().unwrap_or_default().to_owned();
                push(&mut items, ItemKind::Tool { tool_use_id: call_id.clone(), name, input, outcome: None });
                calls.insert(call_id, items.len() - 1);
            }
            Some("function_call_output") => {
                let Some(&at) = p["call_id"].as_str().and_then(|c| calls.get(c)) else { continue };
                let out = match &p["output"] {
                    Value::String(s) => serde_json::from_str::<Value>(s).ok().and_then(|o| o["output"].as_str().map(str::to_owned)).unwrap_or_else(|| s.clone()),
                    other => other.to_string(),
                };
                if let ItemKind::Tool { outcome, .. } = &mut items[at].kind {
                    *outcome = Some((out, false));
                }
            }
            _ => {}
        }
    }
    if session_id.is_empty() {
        return Err("This Codex session has no id.".into());
    }
    Ok(Loaded { items, session_id, cost: 0.0, reply_uuids: Default::default() })
}

fn list_grok_sessions(root: &Path, workspace: &str) -> Vec<SessionSummary> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|group| std::fs::read_dir(group.path()).ok())
        .flatten()
        .flatten()
        .filter_map(|session| read_grok_summary(&session.path(), workspace))
        .collect()
}

fn read_grok_summary(path: &Path, workspace: &str) -> Option<SessionSummary> {
    let file = path.join("summary.json");
    let summary: Value = serde_json::from_str(&std::fs::read_to_string(&file).ok()?).ok()?;
    if summary["info"]["cwd"].as_str() != Some(workspace) {
        return None;
    }
    // A session opened and never spoken to.
    let message_count = summary["num_messages"].as_u64().unwrap_or(0) as usize;
    if message_count == 0 {
        return None;
    }
    let timestamp = std::fs::metadata(&file).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let title = ["generated_title", "session_summary"]
        .iter()
        .filter_map(|key| summary[key].as_str())
        .find(|t| !t.trim().is_empty());
    Some(SessionSummary {
        id: summary["info"]["id"].as_str()?.to_string(),
        renamed: title.is_some(),
        title: title.map_or_else(|| "Conversation".to_string(), |t| truncate_title(t, 80)),
        timestamp,
        message_count,
        path: path.to_path_buf(),
        worktree: None,
        engine: EngineKind::Makelar,
    })
}

/// A Grok session's `updates.jsonl`, the same stream the panel hears live,
/// as the panel's items. A prompt whose index comes back replaces everything
/// from there: that's a rewind.
fn load_grok_session(path: &Path) -> Result<(Vec<Item>, String, f64), String> {
    use agent_backends::acp;
    let text = std::fs::read_to_string(path.join("updates.jsonl")).map_err(|e| format!("Failed to open session: {e}"))?;
    let session_id = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    let mut items: Vec<Item> = Vec::new();
    // Prompt index → where its message is in `items`.
    let mut prompts: Vec<(u64, usize)> = Vec::new();
    let mut next_id = 0;
    let mut push = |items: &mut Vec<Item>, kind: ItemKind| {
        items.push(Item { id: format!("i{next_id}"), kind });
        next_id += 1;
    };
    for line in text.lines() {
        let Ok(record) = serde_json::from_str::<Value>(line) else { continue };
        if record["method"] != "session/update" {
            continue;
        }
        let update = &record["params"]["update"];
        let chunk = update["content"]["text"].as_str().unwrap_or_default();
        match update["sessionUpdate"].as_str().unwrap_or_default() {
            "user_message_chunk" => {
                let index = update["_meta"]["promptIndex"].as_u64();
                let continues = matches!(items.last(), Some(Item { kind: ItemKind::User { .. }, .. })) && index.is_some_and(|i| prompts.last().is_some_and(|p| p.0 == i));
                if continues {
                    if let Some(Item { kind: ItemKind::User { text, .. }, .. }) = items.last_mut() {
                        text.push_str(chunk);
                    }
                    continue;
                }
                if let Some(index) = index {
                    if let Some(at) = prompts.iter().position(|p| p.0 >= index) {
                        items.truncate(prompts[at].1);
                        prompts.truncate(at);
                    }
                    prompts.push((index, items.len()));
                }
                let at = record["timestamp"].as_f64().unwrap_or(0.0);
                push(&mut items, ItemKind::User { text: chunk.to_string(), images: Vec::new(), at, checkpoint: None });
            }
            "agent_message_chunk" => {
                if let Some(Item { kind: ItemKind::Assistant { text, .. }, .. }) = items.last_mut() {
                    text.push_str(chunk);
                } else if !chunk.is_empty() {
                    push(&mut items, ItemKind::Assistant { text: chunk.to_string(), streaming: false });
                }
            }
            "agent_thought_chunk"
                if !chunk.is_empty() && !matches!(items.last(), Some(Item { kind: ItemKind::Thought { .. }, .. })) => {
                    push(&mut items, ItemKind::Thought { secs: Some(0.0) });
                }
            "tool_call" => {
                let (name, args) = acp::translate(&acp::tool_name(update), &update["rawInput"]);
                let (name, input) = crate::engine::makelar::canonical_tool(&name, &args);
                let tool_use_id = update["toolCallId"].as_str().unwrap_or_default().to_string();
                if name != "ask_user" && name != crate::agent::event::ASK_TOOL {
                    push(&mut items, ItemKind::Tool { tool_use_id, name, input, outcome: None });
                }
            }
            "tool_call_update" if matches!(update["status"].as_str(), Some("completed" | "failed")) => {
                let id = update["toolCallId"].as_str().unwrap_or_default();
                let found = items.iter_mut().rev().find_map(|item| match &mut item.kind {
                    ItemKind::Tool { tool_use_id, outcome, .. } if tool_use_id == id => Some(outcome),
                    _ => None,
                });
                if let Some(outcome) = found {
                    *outcome = Some((acp::tool_output(update), acp::tool_failed(update)));
                }
            }
            _ => {}
        }
    }
    Ok((items, session_id, 0.0))
}

/// Summaries already read, by file and expected cwd, with the file's mtime
/// and size then: listing re-reads only the transcripts that changed (a
/// workspace's can be hundreds of MB).
type SummaryCache = HashMap<(PathBuf, Option<String>), (SystemTime, u64, Option<SessionSummary>)>;
static SUMMARIES: std::sync::Mutex<Option<SummaryCache>> = std::sync::Mutex::new(None);

/// Lazily reads the session file: extracts the first user message as title,
/// timestamp, and rough message count. Cached until the file changes.
pub fn read_session_summary(path: &Path, expected_cwd: Option<&str>) -> Option<SessionSummary> {
    let meta = std::fs::metadata(path).ok()?;
    let stamp = (meta.modified().ok()?, meta.len());
    let key = (path.to_path_buf(), expected_cwd.map(str::to_string));
    {
        let cache = SUMMARIES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((modified, len, summary)) = cache.as_ref().and_then(|c| c.get(&key)) {
            if (*modified, *len) == stamp {
                return summary.clone();
            }
        }
    }
    let summary = parse_session_summary(path, expected_cwd);
    let mut cache = SUMMARIES.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(HashMap::new).insert(key, (stamp.0, stamp.1, summary.clone()));
    summary
}

fn parse_session_summary(path: &Path, expected_cwd: Option<&str>) -> Option<SessionSummary> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());

    let id = path.file_stem()?.to_string_lossy().to_string();
    let reader = BufReader::new(file);

    let mut title = None;
    let mut custom_title: Option<String> = None;
    let mut message_count = 0;
    let session_timestamp = mtime;

    for line in reader.lines().map_while(Result::ok) {
        if line.is_empty() {
            continue;
        }

        // Fast check before full serde deserialization
        if !line.contains("\"user\"") && !line.contains("\"assistant\"") && !line.contains("\"session\"") && !line.contains(CUSTOM_TITLE) {
            continue;
        }

        let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };

        // A rename (the panel's, the CLI's or the extension's): the last wins.
        if val.get("type").and_then(Value::as_str) == Some(CUSTOM_TITLE) {
            if let Some(t) = val.get("customTitle").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                custom_title = Some(t.trim().to_string());
            }
            continue;
        }

        // Pi session header check
        if val.get("type").and_then(Value::as_str) == Some("session") {
            if let Some(expected) = expected_cwd {
                if let Some(cwd) = val.get("cwd").and_then(Value::as_str) {
                    if cwd != expected {
                        return None;
                    }
                }
            }
            continue;
        }

        let is_user = val.get("type").and_then(Value::as_str) == Some("user")
            || val.get("message").and_then(|m| m.get("role")).and_then(Value::as_str) == Some("user");
        let is_assistant = val.get("type").and_then(Value::as_str) == Some("assistant")
            || val.get("message").and_then(|m| m.get("role")).and_then(Value::as_str) == Some("assistant");

        if is_user || is_assistant {
            message_count += 1;
        }

        if is_user && title.is_none() {
            if let Some(content) = extract_user_text(&val) {
                if !content.trim().is_empty() {
                    title = Some(truncate_title(&content, 80));
                }
            }
        }
    }

    let renamed = custom_title.is_some();
    let title = custom_title.or(title).unwrap_or_else(|| "Conversation".to_string());
    Some(SessionSummary {
        id,
        title,
        renamed,
        timestamp: session_timestamp,
        message_count: message_count.max(1),
        path: path.to_path_buf(),
        worktree: None,
        engine: EngineKind::Claude,
    })
}

fn extract_user_text(val: &Value) -> Option<String> {
    // 1. val["message"]["content"] as string or array
    if let Some(msg) = val.get("message") {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            return Some(s.to_string());
        }
        if let Some(arr) = msg.get("content").and_then(Value::as_array) {
            for block in arr {
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        return Some(text.to_string());
                    }
                }
            }
        }
    }
    // 2. val["content"] as string (e.g. queue-operation or raw user content)
    if let Some(s) = val.get("content").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    None
}

/// A user-role line Claude Code wrote for the model, not something the user
/// typed: background-task notices, reminders, slash-command wrappers.
fn is_injected(val: &Value, text: &str) -> bool {
    const TAGS: [&str; 6] = [
        "<task-notification>",
        "<system-reminder>",
        "<command-name>",
        "<command-message>",
        "<local-command-stdout>",
        "<local-command-caveat>",
    ];
    let text = text.trim_start();
    val.get("isMeta").and_then(Value::as_bool).unwrap_or(false) || TAGS.iter().any(|t| text.starts_with(t))
}

fn truncate_title(s: &str, max_len: usize) -> String {
    let clean = s.lines().next().unwrap_or(s).trim();
    if clean.chars().count() > max_len {
        let mut truncated: String = clean.chars().take(max_len).collect();
        truncated.push('…');
        truncated
    } else {
        clean.to_string()
    }
}

/// Loads the entire transcript into `(items, session_id, cost_usd)`.
/// When a transcript line was written: Claude Code's ISO `timestamp`, or
/// the `at` (seconds) Makelar saves for Antigravity; 0 when it has none
/// (the chat then shows no time for it).
fn line_time(val: &Value) -> f64 {
    if let Some(at) = val.get("at").and_then(Value::as_f64).filter(|a| *a > 0.0) {
        return at;
    }
    val.get("timestamp").and_then(Value::as_str).and_then(agent_runtime::claude::parse_iso8601_epoch).map_or(0.0, |s| s as f64)
}

pub fn load_session_items(path: &Path) -> Result<(Vec<Item>, String, f64), String> {
    load_session(path).map(|l| (l.items, l.session_id, l.cost))
}

/// A conversation read back from its transcript.
pub struct Loaded {
    pub items: Vec<Item>,
    pub session_id: String,
    pub cost: f64,
    /// Each reply's message id in Claude Code's transcript, by item id:
    /// what rating and forking a reply need (live, `MessageUuid` gives it).
    pub reply_uuids: std::collections::HashMap<String, String>,
}

pub fn load_session(path: &Path) -> Result<Loaded, String> {
    if path.is_dir() {
        return load_grok_session(path).map(|(items, session_id, cost)| Loaded { items, session_id, cost, reply_uuids: Default::default() });
    }
    if path.starts_with(korupsi_plugin_sdk::home_dir().unwrap_or_default().join(".codex/sessions")) {
        return load_codex_session(path);
    }
    let mut reply_uuids = std::collections::HashMap::new();
    let file = File::open(path).map_err(|e| format!("Failed to open session: {e}"))?;
    let reader = BufReader::new(file);

    let mut items: Vec<Item> = Vec::new();
    let mut session_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let mut total_cost_usd = 0.0;
    let mut next_id = 0;

    for line in reader.lines().map_while(Result::ok) {
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };

        // Cost state
        if let Some(cost) = val.get("totalCostUSD").and_then(Value::as_f64) {
            total_cost_usd = cost;
        } else if let Some(cost) = val.get("total_cost_usd").and_then(Value::as_f64) {
            total_cost_usd = cost;
        }

        if let Some(sid) = val.get("sessionId").and_then(Value::as_str) {
            session_id = sid.to_string();
        } else if let Some(sid) = val.get("id").and_then(Value::as_str) {
            if val.get("type").and_then(Value::as_str) == Some("session") {
                session_id = sid.to_string();
            }
        }

        // 1. User message
        let is_user = val.get("type").and_then(Value::as_str) == Some("user")
            || val.get("message").and_then(|m| m.get("role")).and_then(Value::as_str) == Some("user");

        if is_user {
            // Check if it's a tool_result response
            if let Some(tool_results) = extract_tool_results(&val) {
                for (tool_use_id, result_text, is_error) in tool_results {
                    for item in items.iter_mut().rev() {
                        if let ItemKind::Tool { tool_use_id: ref id, ref mut outcome, .. } = item.kind {
                            if id == &tool_use_id && outcome.is_none() {
                                *outcome = Some((result_text.clone(), is_error));
                                break;
                            }
                        }
                    }
                }
                continue;
            }

            if let Some(text) = extract_user_text(&val) {
                if !text.trim().is_empty() && !is_injected(&val, &text) {
                    let id = format!("i{next_id}");
                    next_id += 1;
                    items.push(Item {
                        id,
                        kind: ItemKind::User { text, images: Vec::new(), at: line_time(&val), checkpoint: None },
                    });
                }
            }
            continue;
        }

        // 2. Assistant message
        let is_assistant = val.get("type").and_then(Value::as_str) == Some("assistant")
            || val.get("message").and_then(|m| m.get("role")).and_then(Value::as_str) == Some("assistant");

        if is_assistant {
            let content_blocks = val
                .get("message")
                .and_then(|m| m.get("content"))
                .or_else(|| val.get("content"));

            if let Some(blocks) = content_blocks.and_then(Value::as_array) {
                for block in blocks {
                    let block_type = block.get("type").and_then(Value::as_str).unwrap_or_default();
                    match block_type {
                        "text" => {
                            if let Some(t) = block.get("text").and_then(Value::as_str) {
                                if !t.is_empty() {
                                    let id = format!("i{next_id}");
                                    next_id += 1;
                                    if let Some(uuid) = val.get("uuid").and_then(Value::as_str) {
                                        reply_uuids.insert(id.clone(), uuid.to_string());
                                    }
                                    items.push(Item {
                                        id,
                                        kind: ItemKind::Assistant {
                                            text: t.to_string(),
                                            streaming: false,
                                        },
                                    });
                                }
                            }
                        }
                        "thinking" => {
                            let id = format!("i{next_id}");
                            next_id += 1;
                            let duration_secs = val.get("thinkingDurationMs").and_then(Value::as_f64).map(|ms| ms / 1000.0);
                            items.push(Item {
                                id,
                                kind: ItemKind::Thought { secs: duration_secs },
                            });
                        }
                        "tool_use" => {
                            let tool_id = block.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                            let name = block.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                            let input = block.get("input").cloned().unwrap_or(Value::Null);
                            let id = format!("i{next_id}");
                            next_id += 1;
                            items.push(Item {
                                id,
                                kind: ItemKind::Tool {
                                    tool_use_id: tool_id,
                                    name,
                                    input,
                                    outcome: None,
                                },
                            });
                        }
                        _ => {}
                    }
                }
            } else if let Some(t) = content_blocks.and_then(Value::as_str) {
                if !t.is_empty() {
                    let id = format!("i{next_id}");
                    next_id += 1;
                    items.push(Item {
                        id,
                        kind: ItemKind::Assistant {
                            text: t.to_string(),
                            streaming: false,
                        },
                    });
                }
            }
        }
    }

    Ok(Loaded { items, session_id, cost: total_cost_usd, reply_uuids })
}

/// Reads per-model token & cost usage for a single session JSONL file.
pub fn load_session_model_usage(path: &Path) -> Vec<ModelUsageStats> {
    // Grok's session folder: it has no per-model usage to read.
    if path.is_dir() {
        return Vec::new();
    }
    let Ok(file) = File::open(path) else { return Vec::new() };
    let reader = BufReader::new(file);

    let mut latest_result_usage: Option<Vec<ModelUsageStats>> = None;
    let mut assistant_map: HashMap<String, ModelUsageStats> = HashMap::new();

    for line in reader.lines().map_while(Result::ok) {
        if line.is_empty() || (!line.contains("\"modelUsage\"") && !line.contains("\"usage\"")) {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&line) else { continue };
        if val.get("type").and_then(Value::as_str) == Some("result") {
            let parsed = events::parse_model_usage_map(&val["modelUsage"]);
            if !parsed.is_empty() {
                latest_result_usage = Some(parsed);
            }
        } else if val.get("type").and_then(Value::as_str) == Some("assistant") {
            let msg = &val["message"];
            let Some(model) = msg["model"].as_str().filter(|s| !s.is_empty()) else { continue };
            let u = &msg["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            let input_tokens = n("input_tokens");
            let output_tokens = n("output_tokens");
            let cache_read_tokens = n("cache_read_input_tokens");
            let cache_creation_tokens = n("cache_creation_input_tokens");
            let thinking_tokens = n("thinking_tokens");
            if input_tokens + output_tokens + cache_read_tokens + cache_creation_tokens + thinking_tokens > 0 {
                let entry = assistant_map.entry(model.to_string()).or_insert_with(|| ModelUsageStats {
                    model: model.to_string(),
                    ..ModelUsageStats::default()
                });
                entry.input_tokens += input_tokens;
                entry.output_tokens += output_tokens;
                entry.cache_read_tokens += cache_read_tokens;
                entry.cache_creation_tokens += cache_creation_tokens;
                entry.thinking_tokens += thinking_tokens;
            }
        }
    }

    if let Some(res) = latest_result_usage {
        return res;
    }

    let mut list: Vec<ModelUsageStats> = assistant_map.into_values().collect();
    list.sort_by(|a, b| b.total_tokens().cmp(&a.total_tokens()).then_with(|| a.model.cmp(&b.model)));
    list
}

/// Aggregates per-model token & cost usage across all sessions in `workspace`.
pub fn aggregate_workspace_model_usage(workspace: &Path) -> Vec<ModelUsageStats> {
    let sessions = list_sessions(workspace);
    let mut totals: HashMap<String, ModelUsageStats> = HashMap::new();

    for sess in sessions.into_iter().take(50) {
        for stat in load_session_model_usage(&sess.path) {
            let entry = totals.entry(stat.model.clone()).or_insert_with(|| ModelUsageStats {
                model: stat.model.clone(),
                ..ModelUsageStats::default()
            });
            entry.input_tokens += stat.input_tokens;
            entry.output_tokens += stat.output_tokens;
            entry.cache_read_tokens += stat.cache_read_tokens;
            entry.cache_creation_tokens += stat.cache_creation_tokens;
            entry.thinking_tokens += stat.thinking_tokens;
            entry.cost_usd += stat.cost_usd;
            if stat.context_window > entry.context_window {
                entry.context_window = stat.context_window;
            }
        }
    }

    let mut list: Vec<ModelUsageStats> = totals.into_values().collect();
    list.sort_by(|a, b| b.total_tokens().cmp(&a.total_tokens()).then_with(|| a.model.cmp(&b.model)));
    list
}

fn extract_tool_results(val: &Value) -> Option<Vec<(String, String, bool)>> {
    let mut results = Vec::new();
    let msg = val.get("message")?;
    let content = msg.get("content")?.as_array()?;
    for block in content {
        if block.get("type").and_then(Value::as_str) == Some("tool_result") {
            let tool_use_id = block.get("tool_use_id").and_then(Value::as_str)?.to_string();
            let is_error = block.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let mut result_text = String::new();
            if let Some(s) = block.get("content").and_then(Value::as_str) {
                result_text = s.to_string();
            } else if let Some(arr) = block.get("content").and_then(Value::as_array) {
                for item in arr {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        result_text.push_str(t);
                    }
                }
            }
            results.push((tool_use_id, result_text, is_error));
        }
    }
    if results.is_empty() {
        None
    } else {
        Some(results)
    }
}

/// Moves the session file (and companion folder if present) to macOS Trash.
pub fn delete_session(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }

    // Try moving to ~/.Trash first
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        let trash_dir = home.join(".Trash");
        if let Some(file_name) = path.file_name().filter(|_| trash_dir.exists()) {
            let dest = trash_dir.join(file_name);
            if std::fs::rename(path, &dest).is_ok() {
                let companion = path.with_extension("");
                if let Some(name) = companion.file_name().filter(|_| companion.is_dir()) {
                    let _ = std::fs::rename(&companion, trash_dir.join(name));
                }
                return Ok(());
            }
        }
    }

    // No ~/.Trash (Windows, Linux): the system's trash, with its companion folder.
    if !cfg!(target_os = "macos") && korupsi_plugin_sdk::sys::move_to_trash(path).is_ok() {
        let companion = path.with_extension("");
        if companion.is_dir() {
            let _ = korupsi_plugin_sdk::sys::move_to_trash(&companion);
        }
        return Ok(());
    }

    // Fallback (no Trash, or it can't be written): unlink
    if path.is_dir() {
        return std::fs::remove_dir_all(path).map_err(|e| format!("Failed to delete session: {e}"));
    }
    std::fs::remove_file(path).map_err(|e| format!("Failed to delete session: {e}"))?;
    let companion = path.with_extension("");
    if companion.is_dir() {
        let _ = std::fs::remove_dir_all(&companion);
    }
    Ok(())
}

pub fn format_relative_time(epoch_secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if epoch_secs == 0 || epoch_secs > now {
        return "Recently".to_string();
    }
    let diff = now - epoch_secs;
    if diff < 60 {
        "Just now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86400 {
        format!("{}h ago", diff / 3600)
    } else if diff < 86400 * 2 {
        "Yesterday".to_string()
    } else {
        format!("{}d ago", diff / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_sessions_of_the_folder_are_listed_and_read() {
        let root = std::env::temp_dir().join(format!("korupsi-codex-{}", std::process::id()));
        let day = root.join("2026/12/12");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = |cwd: &str| {
            [
                serde_json::json!({ "type": "session_meta", "payload": { "id": format!("cx-{}", cwd.len()), "cwd": cwd } }),
                serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "<environment_context>x</environment_context>" }] } }),
                serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "# Context from my IDE setup:\n## Open tabs\n## My request for Codex:\nFix the login bug" }] } }),
                serde_json::json!({ "type": "response_item", "payload": { "type": "function_call", "name": "shell", "call_id": "c1", "arguments": "{\"command\":[\"cargo\",\"test\"]}" } }),
                serde_json::json!({ "type": "response_item", "payload": { "type": "function_call_output", "call_id": "c1", "output": "{\"output\":\"ok\"}" } }),
                serde_json::json!({ "type": "response_item", "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "Fixed." }] } }),
            ]
            .map(|v| v.to_string())
            .join("\n")
        };
        std::fs::write(day.join("rollout-a.jsonl"), rollout("/ws/app")).unwrap();
        std::fs::write(day.join("rollout-b.jsonl"), rollout("/elsewhere")).unwrap();
        let found = list_codex_sessions(&root, "/ws/app", SystemTime::now());
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].title.as_str(), found[0].message_count, found[0].engine), ("Fix the login bug", 2, EngineKind::Codex));
        let loaded = load_codex_session(&found[0].path).unwrap();
        assert_eq!(loaded.session_id, "cx-7");
        assert!(matches!(&loaded.items[0].kind, ItemKind::User { text, .. } if text == "Fix the login bug"));
        assert!(matches!(&loaded.items[1].kind, ItemKind::Tool { name, outcome: Some((out, false)), .. } if name == "Bash" && out == "ok"));
        assert!(matches!(&loaded.items[2].kind, ItemKind::Assistant { text, .. } if text == "Fixed."));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn project_slugs_match_claude_codes_folder_names() {
        assert_eq!(
            project_slug("/Users/me/coding/rust/Korupsi/.claude/worktrees/tes-worktree"),
            "-Users-me-coding-rust-Korupsi--claude-worktrees-tes-worktree"
        );
        assert_eq!(project_slug("/tmp/my_app v2"), "-tmp-my-app-v2");
    }

    #[test]
    fn worktrees_are_the_folders_under_claude_worktrees() {
        let ws = std::env::temp_dir().join(format!("korupsi_hist_wt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        std::fs::create_dir_all(ws.join(".claude/worktrees/login")).unwrap();
        std::fs::create_dir_all(ws.join(".claude/worktrees/register")).unwrap();
        std::fs::write(ws.join(".claude/worktrees/notes.txt"), "").unwrap();
        let names: Vec<String> = worktree_dirs(&ws).iter().map(|d| d.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["login", "register"]);
        let _ = std::fs::remove_dir_all(&ws);
        assert!(worktree_dirs(&ws).is_empty());
    }

    #[test]
    fn a_summary_is_read_again_only_when_its_file_changes() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("korupsi_summary_cache_{nanos}.jsonl"));
        let user = |text: &str| format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n");
        std::fs::write(&path, user("First title")).unwrap();
        assert_eq!(read_session_summary(&path, None).unwrap().title, "First title");
        // Same size and mtime: the cached summary, not the file.
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::fs::write(&path, user("Other title")).unwrap();
        File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
        assert_eq!(read_session_summary(&path, None).unwrap().title, "First title");
        // Appended to: read again.
        std::fs::write(&path, user("Other title") + &user("next")).unwrap();
        let summary = read_session_summary(&path, None).unwrap();
        assert_eq!((summary.title.as_str(), summary.message_count), ("Other title", 2));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn antigravity_conversations_are_saved_listed_and_read_back() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let data = std::env::temp_dir().join(format!("agy_history_{nanos}"));
        let ws = data.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let canonical = korupsi_plugin_sdk::dirs::canonicalize(&ws).unwrap().to_string_lossy().to_string();
        let item = |id: &str, kind| Item { id: id.into(), kind };
        let items = vec![
            item("i0", ItemKind::User { text: "Fix the sidebar".into(), images: Vec::new(), at: 1_765_180_800.0, checkpoint: None }),
            item("i1", ItemKind::Tool { tool_use_id: "t1".into(), name: "Read".into(), input: serde_json::json!({ "file_path": "a.rs" }), outcome: Some(("ok".into(), false)) }),
            item("i2", ItemKind::Assistant { text: "Done.".into(), streaming: false }),
        ];
        save_agy_session(&data, "c1", &ws, &items).unwrap();
        let path = data.join(AGY_SESSIONS).join("c1.jsonl");
        append_custom_title(&path, "c1", "Renamed").unwrap();
        // Saved again after the next turn: the rename stays.
        save_agy_session(&data, "c1", &ws, &items).unwrap();

        let listed = list_agy_sessions(&data.join(AGY_SESSIONS), &canonical);
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].id.as_str(), listed[0].title.as_str(), listed[0].engine), ("c1", "Renamed", EngineKind::Antigravity));
        assert!(list_agy_sessions(&data.join(AGY_SESSIONS), "/elsewhere").is_empty(), "another folder's conversation");

        let (loaded, id, _) = load_session_items(&path).unwrap();
        assert_eq!(id, "c1");
        assert!(matches!(&loaded[0].kind, ItemKind::User { text, at, .. } if text == "Fix the sidebar" && *at == 1_765_180_800.0), "its time kept");
        assert!(matches!(&loaded[1].kind, ItemKind::Tool { name, outcome: Some((out, false)), .. } if name == "Read" && out == "ok"));
        assert!(matches!(&loaded[2].kind, ItemKind::Assistant { text, .. } if text == "Done."));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn runtime_engine_conversations_list_with_their_engine() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let data = std::env::temp_dir().join(format!("makelar_engine_sessions_{nanos}"));
        let ws = data.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let canonical = korupsi_plugin_sdk::dirs::canonicalize(&ws).unwrap().to_string_lossy().to_string();
        let items = vec![Item { id: "i0".into(), kind: ItemKind::User { text: "Add tests".into(), images: Vec::new(), at: 1_765_180_800.0, checkpoint: None } }];
        let wt = ws.join(".claude/worktrees/x");
        std::fs::create_dir_all(&wt).unwrap();
        save_engine_session(&data, EngineKind::Codex, "thread-1", &ws, Some(&wt.to_string_lossy()), &items).unwrap();
        save_engine_session(&data, EngineKind::Api, "api-2", &ws, None, &items).unwrap();
        let mut listed = list_engine_sessions(&data.join(ENGINE_SESSIONS), &canonical);
        listed.sort_by(|a, b| a.id.cmp(&b.id));
        let got: Vec<(&str, EngineKind)> = listed.iter().map(|l| (l.id.as_str(), l.engine)).collect();
        assert_eq!(got, vec![("api-2", EngineKind::Api), ("thread-1", EngineKind::Codex)]);
        assert_eq!(listed[0].title, "Add tests");
        assert_eq!((listed[0].worktree.clone(), listed[1].worktree.clone()), (None, Some(wt.to_string_lossy().into_owned())), "reopens in its worktree");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn claude_transcripts_keep_each_messages_time() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("claude_times_{nanos}.jsonl"));
        let lines = [
            r#"{"type":"user","sessionId":"s1","timestamp":"2026-12-08T07:12:34.567Z","message":{"role":"user","content":"Why?"}}"#,
            r#"{"type":"user","sessionId":"s1","message":{"role":"user","content":"No time"}}"#,
            r#"{"type":"assistant","uuid":"m-42","message":{"role":"assistant","content":[{"type":"text","text":"Because."}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let (items, _, _) = load_session_items(&path).unwrap();
        // 2026-12-08 07:12:34 UTC.
        assert!(matches!(&items[0].kind, ItemKind::User { at, .. } if *at == 1_796_713_954.0), "{:?}", items[0].kind);
        assert!(matches!(&items[1].kind, ItemKind::User { at, .. } if *at == 0.0), "none known");
        let loaded = load_session(&path).unwrap();
        assert_eq!(loaded.reply_uuids.get(&loaded.items[2].id).map(String::as_str), Some("m-42"), "a reply keeps its id: 👍/👎 and Fork after a restart");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn makelar_sessions_list_and_read_back_from_groks_home() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("grok_history_{nanos}"));
        let session = |id: &str, cwd: &str, messages: u64| {
            let dir = root.join("%2Fws").join(id);
            std::fs::create_dir_all(&dir).unwrap();
            let summary = serde_json::json!({ "info": { "id": id, "cwd": cwd }, "num_messages": messages, "generated_title": "Fix the sidebar" });
            std::fs::write(dir.join("summary.json"), summary.to_string()).unwrap();
            dir
        };
        let dir = session("s1", "/ws", 4);
        session("s2", "/elsewhere", 4);
        session("s3", "/ws", 0);
        let update = |u: Value| serde_json::json!({ "timestamp": 10, "method": "session/update", "params": { "update": u } }).to_string();
        let lines = [
            update(serde_json::json!({ "sessionUpdate": "user_message_chunk", "content": { "text": "Why?" }, "_meta": { "promptIndex": 0 } })),
            update(serde_json::json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "Because" } })),
            update(serde_json::json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "." } })),
        ];
        std::fs::write(dir.join("updates.jsonl"), lines.join("\n")).unwrap();

        let listed = list_grok_sessions(&root, "/ws");
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!((listed[0].id.as_str(), listed[0].title.as_str(), listed[0].engine), ("s1", "Fix the sidebar", EngineKind::Makelar));

        let (items, id, _) = load_session_items(&dir).unwrap();
        assert_eq!(id, "s1");
        assert_eq!(items[0].kind, ItemKind::User { text: "Why?".into(), images: Vec::new(), at: 10.0, checkpoint: None });
        assert_eq!(items[1].kind, ItemKind::Assistant { text: "Because.".into(), streaming: false });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_time_formatting() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(format_relative_time(now), "Just now");
        assert_eq!(format_relative_time(now - 120), "2m ago");
        assert_eq!(format_relative_time(now - 7200), "2h ago");
        assert_eq!(format_relative_time(now - 100_000), "Yesterday");
        assert_eq!(format_relative_time(now - 300_000), "3d ago");
    }

    #[test]
    fn a_rename_is_the_title_and_the_last_one_wins() {
        let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("claude_rename_{nanos}.jsonl"));
        std::fs::write(&path, "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Fix the bug\"}}\n").unwrap();
        assert_eq!(read_session_summary(&path, None).unwrap().title, "Fix the bug");
        append_custom_title(&path, "s1", "Parser work").unwrap();
        append_custom_title(&path, "s1", "Parser rewrite").unwrap();
        let summary = read_session_summary(&path, None).unwrap();
        assert_eq!(summary.title, "Parser rewrite");
        assert!(summary.renamed);
        assert_eq!(summary.message_count, 1, "a title isn't a message");
        assert!(append_custom_title(&path, "s1", "  ").is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn injected_user_lines_are_not_shown() {
        let dir = std::env::temp_dir().join(format!("korupsi-hist-injected-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file_path = dir.join("s.jsonl");
        let content = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Hi\"}}\n\
{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"<task-notification>\\n<task-id>x</task-id>\\n</task-notification>\"}}\n\
{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"<system-reminder>\\nbackground task\\n</system-reminder>\"}]}}\n\
{\"type\":\"user\",\"isMeta\":true,\"message\":{\"role\":\"user\",\"content\":\"Caveat: generated by commands\"}}\n";
        std::fs::write(&file_path, content).unwrap();

        let (items, _, _) = load_session_items(&file_path).expect("items load");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, ItemKind::User { text: "Hi".into(), images: Vec::new(), at: 0.0, checkpoint: None });
    }

    #[test]
    fn reads_session_summary_and_loads_items() {
        let dir = std::env::temp_dir().join(format!("korupsi-hist-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let file_path = dir.join("test-sess-123.jsonl");

        let content = "{\"type\":\"queue-operation\",\"operation\":\"enqueue\",\"content\":\"Help me refactor the database\"}\n\
{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Help me refactor the database\"},\"timestamp\":\"2026-10-26T12:00:00.000Z\",\"sessionId\":\"test-sess-123\"}\n\
{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"Thinking...\"},{\"type\":\"text\",\"text\":\"Sure, I can help!\"},{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"Bash\",\"input\":{\"command\":\"ls\"}}]},\"thinkingDurationMs\":1500}\n\
{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"call_1\",\"content\":\"file1.rs\\nfile2.rs\"}]}}\n\
{\"type\":\"cost-state\",\"sessionId\":\"test-sess-123\",\"totalCostUSD\":0.042}\n";
        std::fs::write(&file_path, content).unwrap();

        let summary = read_session_summary(&file_path, None).expect("summary reads");
        assert_eq!(summary.id, "test-sess-123");
        assert_eq!(summary.title, "Help me refactor the database");
        assert_eq!(summary.message_count, 3);

        let (items, session_id, cost) = load_session_items(&file_path).expect("items load");
        assert_eq!(session_id, "test-sess-123");
        assert!((cost - 0.042).abs() < 1e-6);
        assert_eq!(items.len(), 4); // User, Thought, Assistant, Tool
        assert_eq!(items[0].kind, ItemKind::User { text: "Help me refactor the database".into(), images: Vec::new(), at: 1_793_016_000.0, checkpoint: None }, "the transcript's timestamp");
        assert_eq!(items[1].kind, ItemKind::Thought { secs: Some(1.5) });
        assert_eq!(items[2].kind, ItemKind::Assistant { text: "Sure, I can help!".into(), streaming: false });
        if let ItemKind::Tool { tool_use_id, outcome, .. } = &items[3].kind {
            assert_eq!(tool_use_id, "call_1");
            assert_eq!(outcome, &Some(("file1.rs\nfile2.rs".into(), false)));
        } else {
            panic!("expected Tool item");
        }

        // Test delete session
        delete_session(&file_path).expect("delete succeeds");
        assert!(!file_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// How the history scales: `SESSIONS=100000 cargo test -p makelar-code
    /// --release history_at_scale -- --ignored --nocapture`. Swaps HOME, so
    /// run it alone.
    #[test]
    #[ignore]
    fn history_at_scale() {
        use std::time::Instant;
        let n: usize = std::env::var("SESSIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(10_000);
        let root = std::env::temp_dir().join(format!("korupsi_hist_scale_{n}"));
        let home = root.join("home");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_canon = korupsi_plugin_sdk::dirs::canonicalize(&ws).unwrap();
        let project = home.join(".claude/projects").join(project_slug(&ws_canon.to_string_lossy()));
        if !project.join(format!("s{}.jsonl", n - 1)).exists() {
            std::fs::create_dir_all(&project).unwrap();
            let t = Instant::now();
            for i in 0..n {
                let mut body = String::new();
                for turn in 0..20 {
                    body.push_str(&format!("{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"Question {i} turn {turn} about the sidebar\"}}}}\n"));
                    body.push_str(&format!("{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}}]}}}}\n", "answer ".repeat(60)));
                }
                std::fs::write(project.join(format!("s{i}.jsonl")), body).unwrap();
            }
            eprintln!("wrote {n} transcripts in {:?}", t.elapsed());
        }
        std::env::set_var("HOME", &home);

        let t = Instant::now();
        let cold = list_sessions(&ws);
        eprintln!("list_sessions cold ({} found): {:?}", cold.len(), t.elapsed());
        assert_eq!(cold.len(), n);
        let t = Instant::now();
        let warm = list_sessions(&ws);
        eprintln!("list_sessions warm: {:?}", t.elapsed());
        assert_eq!(warm.len(), n);

        let mut s = crate::state::State::default();
        s.host_chrome = true;
        s.sessions = warm;
        let t = Instant::now();
        let value = crate::view::sessions_value(&s, &[]);
        let text = value.to_string();
        eprintln!("sessions_value + JSON: {:?}, {} KB published", t.elapsed(), text.len() / 1024);
    }
}
