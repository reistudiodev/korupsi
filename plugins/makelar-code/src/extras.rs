//! Settings and helpers of phases 9–11: the sandbox, `/status`, the
//! context breakdown and Claude in Chrome as Claude Code reports them; a
//! check of Claude Code's settings files; the workspace's Python
//! environment; the log; browser tabs and Terminal.app through AppleScript.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
}

// ── Sandbox ──────────────────────────────────────────────────────────────

/// The sandbox's modes (`edit-sandbox-settings`), as the panel words them.
pub const SANDBOX_MODES: &[(&str, &str)] = &[
    ("disabled", "Off"),
    ("regular", "On: commands ask as usual"),
    ("auto-allow", "On: sandboxed commands run without asking"),
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sandbox {
    pub supported: bool,
    /// Set by a managed policy: can't be changed here.
    pub locked: bool,
    pub mode: String,
    /// Commands that can't run sandboxed may run outside it (asking).
    pub unsandboxed_fallback: bool,
    pub excluded: Vec<String>,
    pub problems: Vec<String>,
}

/// `get_sandbox_dialog`.
pub fn parse_sandbox(r: &Value) -> Sandbox {
    let mut problems = strings(&r["dependencies"]["errors"]);
    problems.extend(strings(&r["dependencies"]["warnings"]));
    Sandbox {
        supported: r["supported"].as_bool().unwrap_or(false),
        locked: r["locked"].as_bool().unwrap_or(false) || r["overrides_locked"].as_bool().unwrap_or(false),
        mode: r["mode"].as_str().unwrap_or("disabled").to_string(),
        unsandboxed_fallback: r["unsandboxed_fallback"].as_bool().unwrap_or(true),
        excluded: strings(&r["excluded_commands"]),
        problems,
    }
}

/// `edit-sandbox-settings` input: one change.
pub fn sandbox_edit(mode: Option<&str>, allow_unsandboxed: Option<bool>, exclude: Option<&str>) -> Result<Value, String> {
    let mut edit = serde_json::Map::new();
    if let Some(mode) = mode {
        if !SANDBOX_MODES.iter().any(|(m, _)| *m == mode) {
            return Err(format!("Unknown sandbox mode “{mode}”."));
        }
        edit.insert("mode".into(), mode.into());
    }
    if let Some(allow) = allow_unsandboxed {
        edit.insert("allowUnsandboxedCommands".into(), allow.into());
    }
    if let Some(cmd) = exclude.map(str::trim).filter(|c| !c.is_empty()) {
        edit.insert("excludeCommand".into(), cmd.into());
    }
    if edit.is_empty() {
        return Err("Nothing to change.".into());
    }
    Ok(Value::Object(edit))
}

// ── Status, context, Chrome ──────────────────────────────────────────────

/// `get_status`: (section, [(label, value)]).
pub fn parse_status(r: &Value) -> Vec<(String, Vec<(String, String)>)> {
    r["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let rows = s["rows"].as_array().into_iter().flatten().map(|row| (text(&row["label"]), text(&row["value"]))).collect();
            (text(&s["title"]), rows)
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextUsage {
    /// (name, tokens, "used" | "deferred" | "buffer" | "free").
    pub categories: Vec<(String, u64, String)>,
    pub total: u64,
    pub max: u64,
}

/// `get_context_usage`.
pub fn parse_context(r: &Value) -> ContextUsage {
    ContextUsage {
        categories: r["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| (text(&c["name"]), c["tokens"].as_u64().unwrap_or(0), c["kind"].as_str().unwrap_or("used").to_string()))
            .collect(),
        total: r["totalTokens"].as_u64().unwrap_or(0),
        max: r["maxTokens"].as_u64().unwrap_or(0),
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chrome {
    pub allowed: bool,
    pub installed: bool,
    pub connected: bool,
    pub enabled_by_default: bool,
    pub install_url: String,
    pub reconnect_url: String,
}

/// `get_chrome_dialog`.
pub fn parse_chrome(r: &Value) -> Chrome {
    Chrome {
        allowed: r["allowed"].as_bool().unwrap_or(false),
        installed: r["installed"].as_bool().unwrap_or(false),
        connected: r["connected"].as_bool().unwrap_or(false),
        enabled_by_default: r["enabled_by_default"].as_bool().unwrap_or(false),
        install_url: r["urls"]["install"].as_str().unwrap_or("https://claude.ai/chrome").to_string(),
        reconnect_url: text(&r["urls"]["reconnect"]),
    }
}

// ── Settings files ───────────────────────────────────────────────────────

/// Claude Code's settings files for `workspace`: (label, path).
pub fn settings_files(workspace: Option<&Path>) -> Vec<(&'static str, PathBuf)> {
    let mut files = Vec::new();
    if let Some(ws) = workspace {
        files.push(("Project", ws.join(".claude/settings.json")));
        files.push(("Local", ws.join(".claude/settings.local.json")));
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        files.push(("User", home.join(".claude/settings.json")));
    }
    files
}

/// Is `path` one of Claude Code's settings files?
pub fn is_claude_settings(path: &str) -> bool {
    path.ends_with("/.claude/settings.json") || path.ends_with("/.claude/settings.local.json")
}

/// A JSON syntax error: (0-based line, message).
pub fn syntax_problem(text: &str) -> Option<(usize, String)> {
    serde_json::from_str::<Value>(text).err().map(|e| (e.line().saturating_sub(1), e.to_string()))
}

/// The 0-based line of a setting's key ("permissions.allow"), found by
/// following its parts through the text.
pub fn line_of_path(text: &str, path: &str) -> Option<usize> {
    let mut at = 0;
    for part in path.split('.').filter(|p| !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit())) {
        at += text[at..].find(&format!("\"{part}\""))?;
    }
    (at > 0 || path.is_empty()).then(|| text[..at].matches('\n').count())
}

/// Claude Code's own findings about settings files (`get_settings`'s
/// `errors`): (file, setting, message).
pub fn settings_errors(response: &Value) -> Vec<(String, String, String)> {
    response["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| (text(&e["file"]), text(&e["path"]), text(&e["message"])))
        .collect()
}

/// What's wrong with a settings file's text: JSON errors (with the line),
/// and settings of the wrong kind. Empty when fine.
pub fn check_settings(text: &str) -> Vec<String> {
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return vec![format!("Line {}, column {}: {e}", e.line(), e.column())],
    };
    let Some(root) = value.as_object() else { return vec!["The file must hold one JSON object ({ … }).".into()] };
    let mut problems = Vec::new();
    let expect = |key: &str, ok: bool, kind: &str, problems: &mut Vec<String>| {
        if !ok {
            problems.push(format!("“{key}” should be {kind}."));
        }
    };
    for (key, v) in root {
        match key.as_str() {
            "permissions" => {
                expect(key, v.is_object(), "an object", &mut problems);
                for list in ["allow", "ask", "deny", "additionalDirectories"] {
                    if let Some(entry) = v.get(list) {
                        let ok = entry.as_array().is_some_and(|a| a.iter().all(Value::is_string));
                        expect(&format!("permissions.{list}"), ok, "a list of strings", &mut problems);
                    }
                }
                if let Some(mode) = v.get("defaultMode") {
                    let ok = mode.as_str().is_some_and(|m| ["default", "manual", "acceptEdits", "plan", "auto", "bypassPermissions", "dontAsk"].contains(&m));
                    expect("permissions.defaultMode", ok, "a permission mode (manual, acceptEdits, plan, auto…)", &mut problems);
                }
            }
            "env" => expect(key, v.as_object().is_some_and(|o| o.values().all(Value::is_string)), "an object of strings", &mut problems),
            "hooks" => expect(key, v.is_object(), "an object of hook events", &mut problems),
            "model" | "outputStyle" | "apiKeyHelper" | "language" => expect(key, v.is_string(), "a string", &mut problems),
            "includeCoAuthoredBy" | "fastMode" | "autoMemoryEnabled" | "showThinkingSummaries" | "respectGitignore" => {
                expect(key, v.is_boolean(), "true or false", &mut problems)
            }
            "cleanupPeriodDays" => expect(key, v.as_u64().is_some(), "a whole number", &mut problems),
            "enabledPlugins" => expect(key, v.is_object(), "an object", &mut problems),
            _ => {}
        }
    }
    problems
}

// ── Python, log, Terminal, browser ───────────────────────────────────────

/// The workspace's virtual environment (`.venv`, `venv`, `env`), if any.
#[cfg(test)]
pub fn python_env(workspace: &Path) -> Option<PathBuf> {
    // A Windows venv keeps its programs in Scripts, as .exe files.
    let python = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
    [".venv", "venv", "env"].iter().map(|d| workspace.join(d)).find(|d| d.join(python).exists() && d.join("pyvenv.cfg").exists())
}

/// The plugin's log of Claude Code's errors (stderr), next to its data.
pub fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join("claude-code.log")
}

/// Appends lines to the log, starting it over past 1 MB.
pub fn append_log(path: &Path, lines: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(lines.as_bytes());
    }
}

/// A string as an AppleScript literal.
fn apple_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A shell word (single-quoted).
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Opens Terminal.app running `command` in `cwd`.
pub fn open_in_terminal(cwd: &str, command: &str) -> Result<(), String> {
    if !cfg!(target_os = "macos") {
        return korupsi_plugin_sdk::sys::open_terminal(cwd, command);
    }
    let line = format!("cd {} && {command}", shell_quote(cwd));
    let script = format!("tell application \"Terminal\"\n  activate\n  do script {}\nend tell", apple_string(&line));
    let status = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).status().map_err(|e| e.to_string())?;
    if status.success() { Ok(()) } else { Err("Terminal didn't open (allow Korupsi to control Terminal in System Settings ▸ Privacy & Security ▸ Automation).".into()) }
}

/// The front window's tabs of the browser running (Safari, Chrome, Arc,
/// Brave, Edge): (title, URL). Asks macOS for permission the first time.
pub fn browser_tabs() -> Result<Vec<(String, String)>, String> {
    if !cfg!(target_os = "macos") {
        return Err("Reading the browser's tabs works on macOS only.".into());
    }
    let running = |app: &str| {
        std::process::Command::new("/usr/bin/pgrep").args(["-xq", app]).status().is_ok_and(|s| s.success())
    };
    let chromium = ["Google Chrome", "Arc", "Brave Browser", "Microsoft Edge"];
    let script = if let Some(app) = chromium.iter().find(|a| running(a)) {
        format!("set out to \"\"\ntell application \"{app}\"\n  repeat with t in tabs of front window\n    set out to out & (title of t) & tab & (URL of t) & linefeed\n  end repeat\nend tell\nreturn out")
    } else if running("Safari") {
        "set out to \"\"\ntell application \"Safari\"\n  repeat with t in tabs of front window\n    set out to out & (name of t) & tab & (URL of t) & linefeed\n  end repeat\nend tell\nreturn out".to_string()
    } else {
        return Err("No browser window is open (Safari, Chrome, Arc, Brave or Edge).".into());
    };
    let out = std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(if err.contains("-1743") || err.contains("Not authorized") {
            "Allow Korupsi to control your browser in System Settings ▸ Privacy & Security ▸ Automation.".into()
        } else {
            format!("The browser didn't answer: {}", err.trim())
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, url)| url.starts_with("http"))
        .map(|(t, u)| (t.trim().to_string(), u.trim().to_string()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Shapes from Claude Code 2.1.310.
    #[test]
    fn dialogs_are_read() {
        let sandbox = parse_sandbox(&json!({ "supported": true, "locked": false, "overrides_locked": false, "mode": "disabled", "unsandboxed_fallback": true,
            "excluded_commands": ["docker"], "dependencies": { "errors": [], "warnings": ["ripgrep missing"] } }));
        assert!(sandbox.supported && !sandbox.locked);
        assert_eq!(sandbox.excluded, ["docker"]);
        assert_eq!(sandbox.problems, ["ripgrep missing"]);
        let status = parse_status(&json!({ "sections": [{ "title": "Session", "rows": [{ "label": "Version", "value": "2.1.310" }] }] }));
        assert_eq!(status[0].1[0], ("Version".to_string(), "2.1.310".to_string()));
        let context = parse_context(&json!({ "categories": [{ "name": "System prompt", "tokens": 2878, "kind": "used" }, { "name": "Free space", "tokens": 9, "kind": "free" }],
            "totalTokens": 25856, "maxTokens": 1000000 }));
        assert_eq!((context.categories.len(), context.total, context.max), (2, 25_856, 1_000_000));
        let chrome = parse_chrome(&json!({ "allowed": true, "installed": true, "connected": false, "enabled_by_default": false, "urls": { "install": "https://claude.ai/chrome", "reconnect": "https://clau.de/chrome/reconnect" } }));
        assert!(chrome.installed && !chrome.connected);
    }

    #[test]
    fn sandbox_edits_have_the_extensions_shape() {
        assert_eq!(sandbox_edit(Some("auto-allow"), None, None).unwrap(), json!({ "mode": "auto-allow" }));
        assert_eq!(sandbox_edit(None, Some(false), Some(" docker ")).unwrap(), json!({ "allowUnsandboxedCommands": false, "excludeCommand": "docker" }));
        assert!(sandbox_edit(Some("strict"), None, None).is_err());
        assert!(sandbox_edit(None, None, Some(" ")).is_err());
    }

    #[test]
    fn settings_files_are_checked() {
        assert!(check_settings(r#"{ "permissions": { "allow": ["Read"] }, "env": { "A": "1" } }"#).is_empty());
        let broken = check_settings("{ \"model\": \"opus\",\n  }");
        assert!(broken[0].starts_with("Line 2"), "{broken:?}");
        let wrong = check_settings(r#"{ "permissions": { "allow": "Read", "defaultMode": "yolo" }, "env": { "A": 1 }, "fastMode": "yes" }"#);
        assert_eq!(wrong.len(), 4, "{wrong:?}");
        assert_eq!(check_settings("[]"), ["The file must hold one JSON object ({ … })."]);
    }

    #[test]
    fn settings_errors_point_at_their_line() {
        let text = "{\n  \"env\": {},\n  \"permissions\": {\n    \"allow\": \"Read\"\n  }\n}";
        assert_eq!(line_of_path(text, "permissions.allow"), Some(3));
        assert_eq!(line_of_path(text, "hooks.Stop"), None);
        assert_eq!(syntax_problem("{\n \"a\": 1,\n}").map(|p| p.0), Some(2));
        assert!(syntax_problem("{}").is_none());
        let errors = settings_errors(&json!({ "errors": [{ "file": "/w/.claude/settings.json", "path": "permissions.allow", "message": "Expected array, but received string" }] }));
        assert_eq!(errors[0].1, "permissions.allow");
        assert!(is_claude_settings("/w/.claude/settings.local.json") && !is_claude_settings("/w/settings.json"));
    }

    #[test]
    fn quoting_survives_quotes() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(apple_string(r#"say "hi" \ there"#), r#""say \"hi\" \\ there""#);
    }

    #[test]
    fn a_virtualenv_is_found() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("claude_venv_{nanos}"));
        assert_eq!(python_env(&ws), None);
        std::fs::create_dir_all(ws.join(".venv/bin")).unwrap();
        std::fs::write(ws.join(".venv/bin/python"), "").unwrap();
        std::fs::write(ws.join(".venv/pyvenv.cfg"), "").unwrap();
        assert_eq!(python_env(&ws), Some(ws.join(".venv")));
        let _ = std::fs::remove_dir_all(&ws);
    }
}
