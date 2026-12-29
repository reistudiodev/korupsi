//! Unified Cross-Engine Memory.
//!
//! Reads and writes two standard memory layers shared across ALL engines
//! (Claude, Antigravity, Makelar/Grok, Codex, Direct API, ACP):
//! - User memory: `~/.korupsi/memory/user.md`
//! - Project memory: `<workspace>/.korupsi/memory/project.md`
//!
//! Plus compatible read-only fallback of workspace `AGENTS.md`, `CLAUDE.md`,
//! and `GEMINI.md` so project conventions are understood once by every engine.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const MAX_MEMORY_BYTES: usize = 6_000;

/// What "Draft for Me" asks the agent: the project's
/// instructions file, `CLAUDE.md` for Claude Code, `AGENTS.md` otherwise.
pub fn draft_prompt(claude: bool) -> String {
    let file = if claude { "CLAUDE.md" } else { "AGENTS.md" };
    format!(
        "Draft a `{file}` for this repository: the instructions an AI coding agent should read at the start of every session.\n\n         First look around: the README, the build and package files, the folder layout, the test setup, CI, and a few typical source files.\n\n         Then write it, under ~150 lines, covering:\n         - what the project is, in two or three sentences;\n         - how to build, run, test and lint (exact commands);\n         - the layout: which folder holds what;\n         - conventions to follow (naming, error handling, style) and traps you noticed.\n\n         Only what an agent can't easily infer from the code. If `{file}` already exists, read it and propose improvements as a diff instead of replacing it."
    )
}

pub fn user_memory_path() -> Option<PathBuf> {
    korupsi_plugin_sdk::home_dir().map(|h| h.join(".korupsi").join("memory").join("user.md"))
}

pub fn project_memory_path(workspace: &Path) -> PathBuf {
    workspace.join(".korupsi").join("memory").join("project.md")
}

pub fn load_user_memory() -> String {
    user_memory_path()
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn save_user_memory(content: &str) -> Result<PathBuf, String> {
    let path = user_memory_path().ok_or("No home folder for user memory.")?;
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    fs::write(&path, content).map_err(|e| format!("write user memory: {e}"))?;
    Ok(path)
}

pub fn load_project_memory(workspace: &Path) -> String {
    fs::read_to_string(project_memory_path(workspace))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn save_project_memory(workspace: &Path, content: &str) -> Result<PathBuf, String> {
    let path = project_memory_path(workspace);
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    fs::write(&path, content).map_err(|e| format!("write project memory: {e}"))?;
    Ok(path)
}

/// Builds a concise `<korupsi-memory>` preamble merging user memory,
/// `.korupsi/memory/project.md`, and (for non-Claude engines) workspace
/// `AGENTS.md` / `CLAUDE.md` / `GEMINI.md`, bounded to `MAX_MEMORY_BYTES`.
pub fn build_memory_preamble(workspace: Option<&Path>, include_repo_guides: bool) -> String {
    let mut sections: Vec<(String, String)> = Vec::new();
    let user = load_user_memory();
    if !user.is_empty() {
        sections.push(("User Preferences".into(), user));
    }
    if let Some(ws) = workspace {
        let proj = load_project_memory(ws);
        if !proj.is_empty() {
            sections.push(("Project Memory".into(), proj));
        }
        if include_repo_guides {
            for name in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
                if let Ok(raw) = fs::read_to_string(ws.join(name)) {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() && !sections.iter().any(|(_, b)| b == trimmed) {
                        sections.push((name.into(), trimmed.to_string()));
                    }
                }
            }
        }
    }
    if sections.is_empty() {
        return String::new();
    }
    let mut out = String::from("<korupsi-memory>\n");
    for (title, body) in sections {
        out.push_str(&format!("## {title}\n{body}\n\n"));
        if out.len() >= MAX_MEMORY_BYTES {
            break;
        }
    }
    if out.len() > MAX_MEMORY_BYTES {
        let mut end = MAX_MEMORY_BYTES;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str("\n… [truncated]\n");
    }
    out.push_str("</korupsi-memory>");
    out
}

/// Builds the complete cross-engine turn preamble combining `<korupsi-memory>`
/// with progressive disclosure `<available-skills>` and `<active-rules>`.
pub fn build_full_preamble(
    workspace: Option<&Path>,
    include_repo_guides: bool,
    active_paths: &[&str],
    disabled_skills: &HashSet<String>,
    disabled_rules: &HashSet<String>,
) -> String {
    let mut parts = Vec::new();
    let mem = build_memory_preamble(workspace, include_repo_guides);
    if !mem.is_empty() {
        parts.push(mem);
    }
    if include_repo_guides {
        let idx = agent_runtime::skills::CustomizationIndex::discover(workspace, disabled_skills, disabled_rules);
        let prog = idx.build_progressive_preamble(active_paths);
        if !prog.is_empty() {
            parts.push(prog);
        }
    }
    parts.join("\n\n")
}

/// Loads `(disabled_skills, disabled_rules)` persisted under `<data_dir>/disabled-customizations.json`.
pub fn load_disabled_customizations(data_dir: &Path) -> (HashSet<String>, HashSet<String>) {
    let path = data_dir.join("disabled-customizations.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return (HashSet::new(), HashSet::new());
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return (HashSet::new(), HashSet::new());
    };
    let read_set = |k: &str| -> HashSet<String> {
        v[k].as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    };
    (read_set("skills"), read_set("rules"))
}

/// Saves `(disabled_skills, disabled_rules)` under `<data_dir>/disabled-customizations.json`.
pub fn save_disabled_customizations(data_dir: &Path, skills: &HashSet<String>, rules: &HashSet<String>) -> Result<(), String> {
    let path = data_dir.join("disabled-customizations.json");
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut s_vec: Vec<&String> = skills.iter().collect();
    let mut r_vec: Vec<&String> = rules.iter().collect();
    s_vec.sort();
    r_vec.sort();
    let v = json!({ "skills": s_vec, "rules": r_vec });
    fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_merges_project_memory_with_guides() {
        let dir = std::env::temp_dir().join(format!("makelar-mem-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        save_project_memory(&dir, "Always run cargo test before committing.").unwrap();
        fs::write(dir.join("AGENTS.md"), "Use Rust 2021 idioms.").unwrap();

        let preamble = build_memory_preamble(Some(&dir), true);
        assert!(preamble.contains("<korupsi-memory>"));
        assert!(preamble.contains("Always run cargo test before committing."));
        assert!(preamble.contains("Use Rust 2021 idioms."));

        let without_guides = build_memory_preamble(Some(&dir), false);
        assert!(without_guides.contains("Always run cargo test before committing."));
        assert!(!without_guides.contains("Use Rust 2021 idioms."));
        let _ = fs::remove_dir_all(&dir);
    }
}
