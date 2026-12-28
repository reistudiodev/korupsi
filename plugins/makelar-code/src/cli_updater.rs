//! Auto-update CLI providers when no agent turns are running.
//! Checks installed CLIs (Claude Code, Codex, Gemini CLI, Copilot, OpenCode, Pi)
//! and runs their official upgrade command only while idle.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliUpdateResult {
    pub provider: String,
    pub binary: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Default)]
pub struct CliUpdateState {
    pub last_check: u64,
    pub enabled: bool,
    pub results: Vec<CliUpdateResult>,
}

/// Known CLI providers and their safe upgrade commands: (label, binary, cmd, args).
pub const PROVIDERS: &[(&str, &str, &str, &[&str])] = &[
    ("Claude Code", "claude", "claude", &["update"]),
    ("Codex", "codex", "npm", &["install", "-g", "@openai/codex@latest"]),
    ("Gemini CLI", "gemini", "npm", &["install", "-g", "@google/gemini-cli@latest"]),
    ("Copilot", "copilot", "npm", &["install", "-g", "@github/copilot@latest"]),
    ("OpenCode", "opencode", "opencode", &["upgrade"]),
    ("Pi", "pi", "npm", &["install", "-g", "@mariozechner/pi-coding-agent@latest"]),
];

pub fn state_path() -> PathBuf {
    korupsi_plugin_sdk::home_dir().unwrap_or_default().join(".korupsi").join("cli-updates.json")
}

pub fn load_state() -> CliUpdateState {
    let Some(v) = std::fs::read_to_string(state_path()).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) else {
        return CliUpdateState::default();
    };
    let results = v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| CliUpdateResult {
            provider: r["provider"].as_str().unwrap_or("").to_string(),
            binary: r["binary"].as_str().unwrap_or("").to_string(),
            ok: r["ok"].as_bool().unwrap_or(false),
            detail: r["detail"].as_str().unwrap_or("").to_string(),
        })
        .collect();
    CliUpdateState {
        last_check: v["last_check"].as_u64().unwrap_or(0),
        enabled: v["enabled"].as_bool().unwrap_or(false),
        results,
    }
}

pub fn save_state(state: &CliUpdateState) {
    let path = state_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let v = json!({
        "last_check": state.last_check,
        "enabled": state.enabled,
        "results": state.results.iter().map(|r| json!({
            "provider": r.provider,
            "binary": r.binary,
            "ok": r.ok,
            "detail": r.detail,
        })).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default());
}

/// Returns true only when idle (`active_turns == 0`), auto-update is enabled,
/// and at least 24 hours have passed since `last_check`.
pub fn should_auto_update(last_check: u64, now_secs: u64, active_turns: usize, enabled: bool) -> bool {
    enabled && active_turns == 0 && now_secs.saturating_sub(last_check) >= 86_400
}

/// Lists which known provider CLIs are currently installed on PATH.
pub fn installed_providers() -> Vec<&'static (&'static str, &'static str, &'static str, &'static [&'static str])> {
    PROVIDERS
        .iter()
        .filter(|(_, bin, _, _)| korupsi_plugin_sdk::exe::find_in_path(bin, None).is_some())
        .collect()
}

/// Runs the upgrade command for every installed provider CLI (blocking — run on
/// a background thread while no agent turns are active).
pub fn update_installed() -> Vec<CliUpdateResult> {
    let mut results = Vec::new();
    for &&(label, bin, cmd, args) in &installed_providers() {
        let Some(runner) = korupsi_plugin_sdk::exe::find_in_path(cmd, None) else {
            results.push(CliUpdateResult {
                provider: label.into(),
                binary: bin.into(),
                ok: false,
                detail: format!("`{cmd}` not found on PATH"),
            });
            continue;
        };
        match Command::new(runner).args(args).stdin(Stdio::null()).output() {
            Ok(out) => {
                let msg = if out.status.success() {
                    String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("Up to date").trim().to_string()
                } else {
                    String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("Upgrade failed").trim().to_string()
                };
                results.push(CliUpdateResult {
                    provider: label.into(),
                    binary: bin.into(),
                    ok: out.status.success(),
                    detail: if msg.is_empty() { "Done".into() } else { msg },
                });
            }
            Err(e) => {
                results.push(CliUpdateResult {
                    provider: label.into(),
                    binary: bin.into(),
                    ok: false,
                    detail: e.to_string(),
                });
            }
        }
    }
    let mut st = load_state();
    st.last_check = crate::session_meta::now();
    st.results = results.clone();
    save_state(&st);
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_update_respects_idle_and_cooldown() {
        assert!(!should_auto_update(0, 100_000, 0, false), "disabled");
        assert!(!should_auto_update(0, 100_000, 1, true), "agent busy");
        assert!(!should_auto_update(50_000, 100_000, 0, true), "checked < 24h ago");
        assert!(should_auto_update(10_000, 100_000, 0, true), "idle & >= 24h");
    }
}
