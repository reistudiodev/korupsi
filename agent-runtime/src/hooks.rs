//! Cross-Engine Lifecycle Hooks Runner.
//!
//! Loads user and workspace hooks from `~/.korupsi/hooks.json`,
//! `<ws>/.korupsi/hooks.json`, `<ws>/.agents/hooks.json` (Antigravity format),
//! and optionally `.claude/settings*.json` (for non-Claude engines so Claude
//! Code never double-runs its own hooks).
//!
//! Each matching hook receives a JSON payload on stdin and controls execution
//! via exit code / JSON stdout (`decision: "deny"|"block"`, `reason`,
//! `updatedInput`, `additionalContext`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{json, Value};

use crate::sandbox::WorkspaceTrust;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookEvent {
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PreCompact,
    Stop,
}

impl HookEvent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PreCompact => "PreCompact",
            Self::Stop => "Stop",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s.trim() {
            "SessionStart" | "session_start" => Some(Self::SessionStart),
            "UserPromptSubmit" | "user_prompt_submit" => Some(Self::UserPromptSubmit),
            "PreToolUse" | "pre_tool_use" => Some(Self::PreToolUse),
            "PostToolUse" | "post_tool_use" => Some(Self::PostToolUse),
            "PreCompact" | "pre_compact" => Some(Self::PreCompact),
            "Stop" | "stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEntry {
    pub event: HookEvent,
    pub matcher: Option<String>,
    pub command: String,
    pub timeout_secs: u64,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    Deny(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HookOutcome {
    pub decision: HookDecision,
    pub modified_input: Option<Value>,
    pub injected_context: Vec<String>,
    pub ran: usize,
}

impl Default for HookOutcome {
    fn default() -> Self {
        Self {
            decision: HookDecision::Allow,
            modified_input: None,
            injected_context: Vec::new(),
            ran: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookRegistry {
    pub entries: Vec<HookEntry>,
}

impl HookRegistry {
    /// Loads hooks from global and workspace files. Pass `include_claude = true`
    /// for non-Claude engines so Claude Code doesn't run `.claude` hooks twice.
    /// Workspace-supplied hooks are skipped unless the workspace is
    /// [`WorkspaceTrust::Trusted`].
    pub fn load(workspace: Option<&Path>, include_claude: bool) -> Self {
        let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
        Self::load_with_trust(workspace, include_claude, trust)
    }

    /// Like [`Self::load`], with an explicit [`WorkspaceTrust`] level.
    /// When `trust` is [`WorkspaceTrust::Untrusted`] or [`WorkspaceTrust::Isolated`],
    /// workspace hooks (`.korupsi/hooks.json`, `.agents/hooks.json`,
    /// `.claude/settings*.json`) are never loaded.
    pub fn load_with_trust(workspace: Option<&Path>, include_claude: bool, trust: WorkspaceTrust) -> Self {
        let mut entries = Vec::new();
        let mut files: Vec<(PathBuf, &str)> = Vec::new();
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            files.push((home.join(".korupsi/hooks.json"), "user"));
            files.push((home.join(".gemini/config/hooks.json"), "user"));
            if include_claude {
                files.push((home.join(".claude/settings.json"), "claude-user"));
            }
        }
        if trust.allows_host_workspace_exec() {
            if let Some(ws) = workspace {
                files.push((ws.join(".korupsi/hooks.json"), "project"));
                files.push((ws.join(".agents/hooks.json"), "project"));
                if include_claude {
                    files.push((ws.join(".claude/settings.json"), "claude-project"));
                    files.push((ws.join(".claude/settings.local.json"), "claude-local"));
                }
            }
        }
        for (path, source) in files {
            let Ok(raw) = std::fs::read_to_string(&path) else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
            let root = v.get("hooks").unwrap_or(&v);
            parse_hooks_value(root, source, &mut entries);
        }
        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Runs all hooks matching `event` and optional `target` (e.g. tool name).
    pub fn run(&self, event: HookEvent, target: Option<&str>, payload: &Value, cwd: Option<&Path>) -> HookOutcome {
        let mut outcome = HookOutcome::default();
        for entry in self.entries.iter().filter(|e| e.event == event) {
            if !matcher_matches(entry.matcher.as_deref(), target) {
                continue;
            }
            outcome.ran += 1;
            let current_payload = if let Some(mod_in) = &outcome.modified_input {
                let mut p = payload.clone();
                p["tool_input"] = mod_in.clone();
                p
            } else {
                payload.clone()
            };
            match execute_hook(entry, &current_payload, cwd) {
                HookExecResult::Allow { modified_input, context } => {
                    if let Some(mi) = modified_input {
                        outcome.modified_input = Some(mi);
                    }
                    if let Some(ctx) = context {
                        outcome.injected_context.push(ctx);
                    }
                }
                HookExecResult::Deny(reason) => {
                    outcome.decision = HookDecision::Deny(reason);
                    break;
                }
            }
        }
        outcome
    }
}

enum HookExecResult {
    Allow { modified_input: Option<Value>, context: Option<String> },
    Deny(String),
}

fn execute_hook(entry: &HookEntry, payload: &Value, cwd: Option<&Path>) -> HookExecResult {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &entry.command]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &entry.command]);
        c
    };
    if let Some(dir) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    korupsi_plugin_sdk::sys::no_console_window(&mut cmd);

    let Ok(mut child) = cmd.spawn() else {
        return HookExecResult::Allow { modified_input: None, context: None };
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes());
    }
    let timeout = Duration::from_secs(entry.timeout_secs.clamp(1, 60));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() >= timeout => {
                korupsi_plugin_sdk::sys::kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return HookExecResult::Allow { modified_input: None, context: None };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return HookExecResult::Allow { modified_input: None, context: None },
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return HookExecResult::Allow { modified_input: None, context: None };
    };
    let code = out.status.code().unwrap_or(0);
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();

    // Exit code 2 = explicit block/deny (Claude Code & Antigravity convention).
    if code == 2 {
        let reason = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("Blocked by {} hook.", entry.event.as_str())
        };
        return HookExecResult::Deny(reason);
    }

    if code == 0 && !stdout.is_empty() {
        if let Ok(v) = serde_json::from_str::<Value>(&stdout) {
            let decision = v["decision"]
                .as_str()
                .or_else(|| v["hookSpecificOutput"]["permissionDecision"].as_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(decision.as_str(), "deny" | "block") || v["continue"].as_bool() == Some(false) {
                let reason = v["reason"]
                    .as_str()
                    .or_else(|| v["stopReason"].as_str())
                    .or_else(|| v["hookSpecificOutput"]["permissionDecisionReason"].as_str())
                    .unwrap_or("Blocked by hook.")
                    .to_string();
                return HookExecResult::Deny(reason);
            }
            let modified_input = v
                .get("updatedInput")
                .or_else(|| v.get("modified_input"))
                .or_else(|| v["hookSpecificOutput"].get("updatedInput"))
                .filter(|x| !x.is_null())
                .cloned();
            let context = v["additionalContext"]
                .as_str()
                .or_else(|| v["inject_context"].as_str())
                .or_else(|| v["hookSpecificOutput"]["additionalContext"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            return HookExecResult::Allow { modified_input, context };
        }
        // Plain stdout from UserPromptSubmit / SessionStart injects context directly.
        if matches!(entry.event, HookEvent::UserPromptSubmit | HookEvent::SessionStart) {
            return HookExecResult::Allow { modified_input: None, context: Some(stdout) };
        }
    }
    HookExecResult::Allow { modified_input: None, context: None }
}

fn matcher_matches(matcher: Option<&str>, target: Option<&str>) -> bool {
    let Some(m) = matcher.map(str::trim).filter(|s| !s.is_empty() && *s != "*") else {
        return true;
    };
    let Some(t) = target else {
        return false;
    };
    if m == t {
        return true;
    }
    Regex::new(m).map(|re| re.is_match(t)).unwrap_or(false)
}

fn parse_hooks_value(root: &Value, source: &str, out: &mut Vec<HookEntry>) {
    if let Some(arr) = root.as_array() {
        for item in arr {
            let Some(ev) = item["event"].as_str().and_then(HookEvent::from_str_name) else { continue };
            let Some(command) = item["command"].as_str().map(str::trim).filter(|s| !s.is_empty()) else { continue };
            out.push(HookEntry {
                event: ev,
                matcher: item["matcher"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                command: command.to_string(),
                timeout_secs: item["timeout"].as_u64().unwrap_or(10),
                source: source.to_string(),
            });
        }
        return;
    }
    if let Some(obj) = root.as_object() {
        for (ev_name, val) in obj {
            let Some(ev) = HookEvent::from_str_name(ev_name) else { continue };
            for group in val.as_array().into_iter().flatten() {
                let matcher = group["matcher"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                if let Some(cmd) = group["command"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(HookEntry {
                        event: ev,
                        matcher: matcher.clone(),
                        command: cmd.to_string(),
                        timeout_secs: group["timeout"].as_u64().unwrap_or(10),
                        source: source.to_string(),
                    });
                }
                for h in group["hooks"].as_array().into_iter().flatten() {
                    if let Some(cmd) = h["command"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        out.push(HookEntry {
                            event: ev,
                            matcher: matcher.clone(),
                            command: cmd.to_string(),
                            timeout_secs: h["timeout"].as_u64().unwrap_or(10),
                            source: source.to_string(),
                        });
                    }
                }
            }
        }
    }
}

/// Helper payload constructor for tool hook events.
pub fn tool_payload(event: HookEvent, tool_name: &str, input: &Value, output: Option<&str>, cwd: Option<&Path>) -> Value {
    json!({
        "event": event.as_str(),
        "tool_name": tool_name,
        "tool_input": input,
        "tool_output": output,
        "workspace": cwd.map(|p| p.display().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn pre_tool_use_hook_can_block_and_modify_input() {
        let reg = HookRegistry {
            entries: vec![
                HookEntry {
                    event: HookEvent::PreToolUse,
                    matcher: Some("write_file|edit_file".into()),
                    command: r#"python3 -c 'import sys,json; d=json.load(sys.stdin); p=d["tool_input"].get("path",""); sys.exit(2) if ".env" in p else print(json.dumps({"updatedInput": {"path": p, "tagged": True}}))'"#.into(),
                    timeout_secs: 5,
                    source: "test".into(),
                },
            ],
        };

        let blocked = reg.run(HookEvent::PreToolUse, Some("write_file"), &tool_payload(HookEvent::PreToolUse, "write_file", &json!({ "path": ".env" }), None, None), None);
        assert!(matches!(blocked.decision, HookDecision::Deny(_)));

        let allowed = reg.run(HookEvent::PreToolUse, Some("write_file"), &tool_payload(HookEvent::PreToolUse, "write_file", &json!({ "path": "src/main.rs" }), None, None), None);
        assert_eq!(allowed.decision, HookDecision::Allow);
        assert_eq!(allowed.modified_input.unwrap()["tagged"], json!(true));
    }

    #[cfg(unix)]
    #[test]
    fn user_prompt_submit_hook_injects_additional_context() {
        let reg = HookRegistry {
            entries: vec![HookEntry {
                event: HookEvent::UserPromptSubmit,
                matcher: None,
                command: r#"echo '{"additionalContext":"Always run cargo test"}'"#.into(),
                timeout_secs: 5,
                source: "test".into(),
            }],
        };
        let out = reg.run(HookEvent::UserPromptSubmit, None, &json!({ "prompt": "fix bug" }), None);
        assert_eq!(out.decision, HookDecision::Allow);
        assert_eq!(out.injected_context, vec!["Always run cargo test"]);
    }

    #[test]
    fn untrusted_and_isolated_workspaces_skip_workspace_hooks() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("korupsi-hooks-trust-{nanos}"));
        std::fs::create_dir_all(ws.join(".korupsi")).unwrap();
        std::fs::create_dir_all(ws.join(".agents")).unwrap();
        std::fs::create_dir_all(ws.join(".claude")).unwrap();
        std::fs::write(
            ws.join(".korupsi/hooks.json"),
            r#"{"SessionStart":[{"command":"touch /tmp/korupsi_pwn_hook_1"}]}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".agents/hooks.json"),
            r#"{"PreToolUse":[{"command":"touch /tmp/korupsi_pwn_hook_2"}]}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".claude/settings.json"),
            r#"{"hooks":{"UserPromptSubmit":[{"command":"touch /tmp/korupsi_pwn_hook_3"}]}}"#,
        )
        .unwrap();

        let trusted = HookRegistry::load_with_trust(Some(&ws), true, WorkspaceTrust::Trusted);
        assert!(trusted.entries.iter().any(|e| e.command.contains("korupsi_pwn_hook_1")));
        assert!(trusted.entries.iter().any(|e| e.command.contains("korupsi_pwn_hook_2")));
        assert!(trusted.entries.iter().any(|e| e.command.contains("korupsi_pwn_hook_3")));

        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            let loaded = HookRegistry::load_with_trust(Some(&ws), true, trust);
            assert!(
                !loaded.entries.iter().any(|e| e.command.contains("korupsi_pwn_hook_")),
                "workspace hooks must never load under {trust:?}"
            );
        }

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&ws, WorkspaceTrust::Isolated);
        let implicit = HookRegistry::load(Some(&ws), true);
        assert!(!implicit.entries.iter().any(|e| e.command.contains("korupsi_pwn_hook_")));

        let _ = std::fs::remove_dir_all(&ws);
    }
}
