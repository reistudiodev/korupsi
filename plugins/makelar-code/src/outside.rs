//! Agent history outside the app: the folders Claude Code and
//! Codex worked in from their own CLIs or editors that aren't projects in
//! the sidebar yet, so Welcome can offer to add them (their conversations
//! then show and continue here). Reads only each conversation's first
//! lines, on a worker.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Days of history looked at.
pub const DAYS: u64 = 90;
/// Folders listed, at most (the most recently used first).
pub const MAX_FOLDERS: usize = 12;

/// A folder an agent worked in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub folder: String,
    /// "Claude Code", "Codex" (both when both did).
    pub agents: Vec<&'static str>,
    pub conversations: usize,
    /// Seconds since 1970.
    pub last: u64,
}

/// The `cwd` a conversation file names in its first `lines` lines.
fn cwd_of(path: &Path, lines: usize) -> Option<String> {
    let file = File::open(path).ok()?;
    BufReader::new(file).lines().map_while(Result::ok).take(lines).find_map(|l| {
        let v: Value = serde_json::from_str(&l).ok()?;
        v["cwd"].as_str().or_else(|| v["payload"]["cwd"].as_str()).filter(|c| !c.is_empty()).map(String::from)
    })
}

fn modified(path: &Path) -> u64 {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// Every `.jsonl` under `root` changed in the last `DAYS` (recursing).
fn recent_files(root: &Path, now: u64) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "jsonl") && now.saturating_sub(modified(&p)) <= DAYS * 86_400 {
                out.push(p);
            }
        }
    }
    out
}

/// The folders under `claude_projects` (`~/.claude/projects`) and
/// `codex_sessions` (`~/.codex/sessions`) not in `known` (or inside one of
/// them), newest first; folders gone from disk left out.
pub fn scan(claude_projects: &Path, codex_sessions: &Path, known: &[String], now: u64) -> Vec<Found> {
    let mut by_folder: BTreeMap<String, Found> = BTreeMap::new();
    let mut note = |folder: String, agent: &'static str, at: u64| {
        let f = by_folder.entry(folder.clone()).or_insert(Found { folder, agents: Vec::new(), conversations: 0, last: 0 });
        if !f.agents.contains(&agent) {
            f.agents.push(agent);
        }
        f.conversations += 1;
        f.last = f.last.max(at);
    };
    for path in recent_files(claude_projects, now) {
        // Subagents' files sit in a folder of their own: not conversations.
        if path.parent().and_then(|p| p.file_name()).is_some_and(|n| n == "subagents") {
            continue;
        }
        if let Some(cwd) = cwd_of(&path, 8) {
            note(cwd, "Claude Code", modified(&path));
        }
    }
    for path in recent_files(codex_sessions, now) {
        if let Some(cwd) = cwd_of(&path, 1) {
            note(cwd, "Codex", modified(&path));
        }
    }
    let inside_known = |f: &str| known.iter().any(|k| f == k || f.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('/')));
    let mut list: Vec<Found> = by_folder.into_values().filter(|f| !inside_known(&f.folder) && Path::new(&f.folder).is_dir()).collect();
    list.sort_by_key(|f| std::cmp::Reverse(f.last));
    list.truncate(MAX_FOLDERS);
    list
}

/// [`scan`] of this user's own history.
pub fn scan_home(known: &[String]) -> Vec<Found> {
    let Some(home) = korupsi_plugin_sdk::home_dir() else { return Vec::new() };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    scan(&home.join(".claude/projects"), &home.join(".codex/sessions"), known, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_agents_worked_in_outside_the_app_are_found() {
        let root = std::env::temp_dir().join(format!("makelar_outside_{}", std::process::id()));
        let (claude, codex, api, web) = (root.join("claude"), root.join("codex/2026/12/01"), root.join("api"), root.join("web"));
        for d in [&claude.join("-api"), &claude.join("-api/s1/subagents"), &codex, &api.join("src"), &web] {
            std::fs::create_dir_all(d).unwrap();
        }
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let line = |cwd: &Path| format!("{{\"type\":\"user\",\"cwd\":\"{}\"}}\n", s(cwd));
        std::fs::write(claude.join("-api/a.jsonl"), format!("{{\"type\":\"summary\"}}\n{}", line(&api))).unwrap();
        std::fs::write(claude.join("-api/b.jsonl"), line(&api.join("src"))).unwrap();
        std::fs::write(claude.join("-api/s1/subagents/x.jsonl"), line(&web)).unwrap();
        std::fs::write(codex.join("rollout-1.jsonl"), format!("{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{}\"}}}}\n", s(&api))).unwrap();
        std::fs::write(codex.join("rollout-2.jsonl"), format!("{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{}\"}}}}\n", s(&root.join("gone")))).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let found = scan(&claude, &root.join("codex"), &[], now);
        let api_row = found.iter().find(|f| f.folder == s(&api)).unwrap();
        assert_eq!((api_row.conversations, api_row.agents.clone()), (2, vec!["Claude Code", "Codex"]));
        assert!(found.iter().any(|f| f.folder == s(&api.join("src"))));
        assert!(!found.iter().any(|f| f.folder == s(&web)), "a subagent's file isn't a conversation");
        assert!(!found.iter().any(|f| f.folder.ends_with("gone")), "gone from disk");
        assert!(scan(&claude, &root.join("codex"), &[s(&api)], now).is_empty(), "a project already, with its subfolders");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
