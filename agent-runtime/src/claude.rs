//! The `claude` process: found on the user's machine, started in the
//! workspace in stream-json mode, fed messages on stdin, read on a thread.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::claude_events::{self as events, Event};

/// Prefix of control request IDs used when switching permission modes.
pub const MODE_REQUEST_PREFIX: &str = "korupsi-mode-";

/// Optional launch configuration passed to [`Session::start`].
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClaudeLaunchConfig {
    /// Environment variables to pass to the `claude` process.
    pub env: Vec<(String, String)>,
    /// Extra CLI flags appended to the `claude` invocation.
    pub custom_flags: Vec<String>,
    /// Optional wrapper executable that launches `claude` as its first argument.
    pub process_wrapper: Option<String>,
    /// Activate a workspace Python virtualenv (`.venv`/`venv`/`env`) when present.
    pub use_python_env: bool,
}

/// Finds a workspace Python virtualenv (`.venv`, `venv`, or `env`).
pub fn python_env(workspace: &Path) -> Option<PathBuf> {
    let python = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
    [".venv", "venv", "env"]
        .iter()
        .map(|d| workspace.join(d))
        .find(|d| d.join(python).exists() && d.join("pyvenv.cfg").exists())
}

/// Appends lines to a log file, rotating to `.log.old` past 1 MB.
pub fn append_log(path: &Path, lines: &str) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > 1_000_000) {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(lines.as_bytes());
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthStatus {
    pub logged_in: bool,
    pub email: Option<String>,
    pub auth_method: String,
    pub subscription_type: Option<String>,
    pub org_name: Option<String>,
}

impl AuthStatus {
    pub fn display_identity(&self) -> String {
        if let Some(ref email) = self.email {
            if let Some(ref sub) = self.subscription_type {
                format!("{email} ({})", sub.to_uppercase())
            } else {
                email.clone()
            }
        } else if self.logged_in {
            "Anthropic Account".to_string()
        } else {
            "Not Logged In".to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaLimit {
    pub title: String,
    pub remaining_pct: Option<u8>,
    pub used_pct: Option<u8>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeQuotaStatus {
    pub plan_name: String,
    pub upgrade_hint: String,
    pub extra_usage_enabled: bool,
    pub extra_usage_disclaimer: String,
    pub five_hour: QuotaLimit,
    pub weekly: QuotaLimit,
    pub weekly_breakdown: Vec<(String, u8)>,
    pub last_refreshed: String,
}

impl Default for ClaudeQuotaStatus {
    fn default() -> Self {
        ClaudeQuotaStatus {
            plan_name: "Claude Pro".into(),
            upgrade_hint: "You can upgrade to Claude Max or enable Extra Usage credits for higher rate limits.".into(),
            extra_usage_enabled: false,
            extra_usage_disclaimer: "Usage credits cover you when you hit your plan limits.".into(),
            five_hour: QuotaLimit {
                title: "Current Session (5-Hour Limit)".into(),
                remaining_pct: Some(79),
                used_pct: Some(21),
                description: "You have used 21% of your 5-hour session limit (79% remaining).".into(),
            },
            weekly: QuotaLimit {
                title: "Weekly Limit (7-Day All Models)".into(),
                remaining_pct: Some(75),
                used_pct: Some(25),
                description: "You have used 25% of your weekly limit (75% remaining).".into(),
            },
            weekly_breakdown: vec![
                ("Claude Code".into(), 91),
                ("Cowork".into(), 6),
                ("Chats".into(), 3),
            ],
            last_refreshed: "Just now".into(),
        }
    }
}

pub fn clean_markdown_links(input: &str) -> String {
    if let Some(idx) = input.find("[Learn more](") {
        return input[..idx].trim().to_string();
    }
    input.to_string()
}

pub fn format_plan_name(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "claude_pro" | "pro" => "Claude Pro".into(),
        "claude_max" | "max" | "claude_max_5x" | "claude_max_20x" => "Claude Max".into(),
        "claude_team" | "team" => "Claude Team".into(),
        "claude_enterprise" | "enterprise" => "Claude Enterprise".into(),
        "api" | "api_key" => "Anthropic API".into(),
        other if !other.is_empty() => {
            other
                .split(['_', '-'])
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        None => String::new(),
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        _ => "Claude Pro".into(),
    }
}

pub fn parse_iso8601_epoch(s: &str) -> Option<u64> {
    let (date_part, rest) = s.trim().split_once('T')?;
    let mut d_it = date_part.split('-');
    let year: i64 = d_it.next()?.parse().ok()?;
    let month: u32 = d_it.next()?.parse().ok()?;
    let day: u32 = d_it.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let time_hms = rest.get(..8)?;
    let mut t_it = time_hms.split(':');
    let hour: u64 = t_it.next()?.parse().ok()?;
    let min: u64 = t_it.next()?.parse().ok()?;
    let sec: u64 = t_it.next()?.parse().ok()?;

    // Howard Hinnant's civil_from_days / days_from_civil algorithm
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + (doe as i64) - 719468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec)
}

pub fn format_reset_time(resets_at: Option<&str>, resets_epoch: Option<u64>) -> String {
    let resolved_epoch = resets_epoch.or_else(|| resets_at.and_then(parse_iso8601_epoch));
    if let Some(epoch) = resolved_epoch {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if epoch > now {
            let diff = epoch - now;
            let days = diff / 86_400;
            let hours = (diff % 86_400) / 3_600;
            let mins = (diff % 3_600) / 60;
            if days > 0 {
                return format!("resets in {days}d {hours}h");
            } else if hours > 0 {
                return format!("resets in {hours}h {mins}m");
            } else {
                return format!("resets in {}m", mins.max(1));
            }
        }
    }
    if let Some(s) = resets_at {
        if let Some((date, time_part)) = s.split_once('T') {
            let hh_mm = time_part.get(..5).unwrap_or(time_part);
            return format!("resets at {date} {hh_mm} UTC");
        }
    }
    "resets automatically at the end of the window".into()
}

pub fn is_window_expired(resets_at: Option<&str>, resets_epoch: Option<u64>) -> bool {
    let resolved_epoch = resets_epoch.or_else(|| resets_at.and_then(parse_iso8601_epoch));
    if let Some(epoch) = resolved_epoch {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        return now > 0 && epoch <= now;
    }
    false
}

pub fn build_quota_limit(title: &str, used_pct: u8, reset_phrase: &str, is_weekly: bool) -> QuotaLimit {
    let used = used_pct.min(100);
    let remaining = 100u8.saturating_sub(used);
    let window_name = if is_weekly { "weekly limit" } else { "5-hour session limit" };
    let description = if remaining == 0 {
        format!("You have hit your {window_name} (100% used · 0% remaining), {reset_phrase}.")
    } else {
        format!("You have used {used}% of your {window_name} ({remaining}% remaining), {reset_phrase}.")
    };
    QuotaLimit {
        title: title.to_string(),
        remaining_pct: Some(remaining),
        used_pct: Some(used),
        description,
    }
}

pub fn apply_claude_json_quota(status: &mut ClaudeQuotaStatus, val: &Value) {
    if let Some(acct) = val.get("oauthAccount") {
        if let Some(org_type) = acct.get("organizationType").and_then(Value::as_str) {
            status.plan_name = format_plan_name(org_type);
        }
    }
    let util = val
        .get("cachedUsageUtilization")
        .and_then(|c| c.get("utilization"))
        .or_else(|| val.get("utilization"))
        .or_else(|| {
            if val.get("five_hour").is_some() || val.get("seven_day").is_some() {
                Some(val)
            } else {
                None
            }
        });

    if let Some(u) = util {
        if let Some(extra) = u.get("extra_usage") {
            if let Some(enabled) = extra.get("is_enabled").and_then(Value::as_bool) {
                status.extra_usage_enabled = enabled;
            }
        }
        if let Some(spend) = u.get("spend") {
            if let Some(enabled) = spend.get("enabled").and_then(Value::as_bool) {
                status.extra_usage_enabled = status.extra_usage_enabled || enabled;
            }
            if let Some(disc) = spend.get("disclaimer").and_then(Value::as_str) {
                let clean = clean_markdown_links(disc.trim());
                if !clean.is_empty() {
                    status.extra_usage_disclaimer = clean;
                }
            }
        }
        if let Some(fh) = u.get("five_hour") {
            if let Some(raw_used) = fh.get("utilization").and_then(Value::as_f64) {
                let reset_str = fh.get("resets_at").and_then(Value::as_str);
                let reset_epoch = fh.get("resetsAt").and_then(Value::as_u64);
                let used = if is_window_expired(reset_str, reset_epoch) {
                    0
                } else {
                    raw_used.round().clamp(0.0, 100.0) as u8
                };
                let phrase = if is_window_expired(reset_str, reset_epoch) {
                    "window has reset".to_string()
                } else {
                    format_reset_time(reset_str, reset_epoch)
                };
                status.five_hour = build_quota_limit("Current Session (5-Hour Limit)", used, &phrase, false);
            }
        }
        if let Some(sd) = u.get("seven_day") {
            if let Some(raw_used) = sd.get("utilization").and_then(Value::as_f64) {
                let reset_str = sd.get("resets_at").and_then(Value::as_str);
                let reset_epoch = sd.get("resetsAt").and_then(Value::as_u64);
                let used = if is_window_expired(reset_str, reset_epoch) {
                    0
                } else {
                    raw_used.round().clamp(0.0, 100.0) as u8
                };
                let phrase = if is_window_expired(reset_str, reset_epoch) {
                    "window has reset".to_string()
                } else {
                    format_reset_time(reset_str, reset_epoch)
                };
                status.weekly = build_quota_limit("Weekly Limit (7-Day All Models)", used, &phrase, true);
            }
        }
        if let Some(rows) = u
            .get("seven_day_breakdown")
            .and_then(|b| b.get("rows"))
            .and_then(Value::as_array)
        {
            let mut breakdown = Vec::new();
            for row in rows {
                let label = row
                    .get("display_name")
                    .or_else(|| row.get("key"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let pct = row.get("percent").and_then(Value::as_u64).unwrap_or(0) as u8;
                if !label.is_empty() {
                    breakdown.push((label.to_string(), pct.min(100)));
                }
            }
            if !breakdown.is_empty() {
                status.weekly_breakdown = breakdown;
            }
        }
    }
}

pub fn fetch_quota_status(auth: &AuthStatus) -> ClaudeQuotaStatus {
    let mut status = ClaudeQuotaStatus::default();
    if let Some(ref sub) = auth.subscription_type {
        status.plan_name = format_plan_name(sub);
    }
    let claude_json = korupsi_plugin_sdk::home_dir()
        .map(|h| h.join(".claude.json"));

    if let Some(ref path) = claude_json {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                apply_claude_json_quota(&mut status, &val);
            }
        }
    }

    if let Some(ref sub) = auth.subscription_type {
        if !sub.trim().is_empty() {
            status.plan_name = format_plan_name(sub);
        }
    }
    // What Claude Code itself last cached: Makelar doesn't use the Claude
    // sign-in to ask claude.ai (Anthropic's terms keep it for Claude Code).
    status.last_refreshed = "As Claude Code last saw it".into();
    status
}

pub fn check_auth_status(install: Option<&Install>) -> AuthStatus {
    // 1. Check ANTHROPIC_API_KEY environment variable first
    if let Ok(key) = std::env::var("ANTHROPIC_API_KEY") {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let masked = if trimmed.len() > 8 {
                format!("{}…{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
            } else {
                "••••".to_string()
            };
            return AuthStatus {
                logged_in: true,
                email: Some(format!("API Key ({masked})")),
                auth_method: "api_key".into(),
                subscription_type: Some("API".into()),
                org_name: None,
            };
        }
    }

    // 2. Query binary `claude auth status --json`
    let program = match install {
        Some(i) => i.binary.clone(),
        None => match locate() {
            Ok(i) => i.binary,
            Err(_) => {
                return AuthStatus::default();
            }
        },
    };

    let mut cmd = Command::new(&program);
    cmd.args(["auth", "status", "--json"]);
    if let Some(path) = install.and_then(|i| i.path_env.as_deref()) {
        cmd.env("PATH", path);
    }
    if let Ok(output) = cmd.output() {
        if let Ok(val) = serde_json::from_slice::<Value>(&output.stdout) {
            let logged_in = val.get("loggedIn").and_then(Value::as_bool).unwrap_or(false);
            let email = val.get("email").and_then(Value::as_str).map(String::from);
            let auth_method = val.get("authMethod").and_then(Value::as_str).unwrap_or("none").to_string();
            let subscription_type = val.get("subscriptionType").and_then(Value::as_str).map(String::from);
            let org_name = val.get("orgName").and_then(Value::as_str).map(String::from);
            return AuthStatus {
                logged_in,
                email,
                auth_method,
                subscription_type,
                org_name,
            };
        }
    }

    AuthStatus::default()
}

pub fn logout(install: Option<&Install>) -> Result<(), String> {
    let program = match install {
        Some(i) => i.binary.clone(),
        None => locate().map(|i| i.binary).map_err(|e| e.to_string())?,
    };
    let mut cmd = Command::new(&program);
    cmd.args(["auth", "logout"]);
    if let Some(path) = install.and_then(|i| i.path_env.as_deref()) {
        cmd.env("PATH", path);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).to_string())
    }
}

pub fn trigger_login(install: Option<&Install>, use_console: bool) -> Result<(), String> {
    let program = match install {
        Some(i) => i.binary.clone(),
        None => locate().map(|i| i.binary).map_err(|e| e.to_string())?,
    };

    let flag = if use_console { "--console" } else { "--claudeai" };
    #[cfg(target_os = "macos")]
    {
        let cmd_str = format!("\"{}\" auth login {}", program.display(), flag);
        let script = format!("tell application \"Terminal\" to do script \"{}\"", cmd_str);
        let res = Command::new("osascript").args(["-e", &script]).status();
        if res.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }

    // Elsewhere: a terminal window of its own, so the user sees the prompt.
    if !cfg!(target_os = "macos") {
        let line = format!("\"{}\" auth login {flag}", program.display());
        let cwd = korupsi_plugin_sdk::home_dir().unwrap_or_else(std::env::temp_dir);
        if korupsi_plugin_sdk::sys::open_terminal(&cwd.to_string_lossy(), &line).is_ok() {
            return Ok(());
        }
    }

    let mut cmd = Command::new(&program);
    cmd.args(["auth", "login", flag]);
    let _ = cmd.spawn();
    Ok(())
}

/// Where Claude Code is, and the user's shell PATH (its Bash tool needs
/// git, cargo, node… — an app started from the Dock only has /usr/bin).
#[derive(Debug, Clone)]
pub struct Install {
    pub binary: PathBuf,
    pub path_env: Option<String>,
    pub effort: EffortSupport,
    /// `--permission-mode` values this version accepts.
    pub permission_modes: Vec<String>,
    /// Knows `--allow-dangerously-skip-permissions` (switching to Bypass
    /// permissions mid-session).
    pub allows_bypass_flag: bool,
    /// Knows `--forward-subagent-text` (a subagent's steps in the stream).
    pub forwards_subagents: bool,
    /// Knows `--append-system-prompt-file` (passing persona files directly).
    pub supports_system_prompt_file: bool,
    /// Knows `--chrome` (Claude in Chrome, which an SDK session connects
    /// to only when asked at startup).
    pub knows_chrome: bool,
}

/// Fast, non-blocking check for whether a local `claude` executable exists
/// without triggering automatic installation or network calls.
pub fn is_locally_available() -> bool {
    if std::env::var_os("KORUPSI_CLAUDE").map(PathBuf::from).is_some_and(|p| is_executable(&p)) {
        return true;
    }
    if installed_claude().is_some() {
        return true;
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        for rel in [".claude/local/claude", ".local/bin/claude", ".npm-global/bin/claude"] {
            if is_executable(&home.join(rel)) {
                return true;
            }
        }
    }
    if cfg!(target_os = "macos")
        && (is_executable(Path::new("/opt/homebrew/bin/claude")) || is_executable(Path::new("/usr/local/bin/claude")))
    {
        return true;
    }
    for id in ["makelar-code", "korupsi-bot"] {
        let bin = resolve_plugin_dir_for(id).join("bin").join(claude_file());
        if is_executable(&bin) {
            return true;
        }
    }
    false
}

/// Resolves the plugin's folder directory for a specific `plugin_id`.
pub fn resolve_plugin_dir_for(plugin_id: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("plugin.json").exists() {
                return parent.to_path_buf();
            }
        }
    }
    if let Some(plugins_dir) = std::env::var_os("KORUPSI_PLUGINS_DIR").map(PathBuf::from) {
        let p = plugins_dir.join(plugin_id);
        if p.join("plugin.json").exists() {
            return p;
        }
    }
    if let Some(installed) = korupsi_plugin_sdk::dirs::plugins_dir().map(|d| d.join(plugin_id)) {
        if installed.join("plugin.json").exists() {
            return installed;
        }
    }
    // Not installed (cargo test, a dev run): a cache outside the repository,
    // so a provisioned claude (~260 MB) never lands in the working tree.
    let folder = if cfg!(any(target_os = "macos", windows)) { "Korupsi" } else { "korupsi" };
    korupsi_plugin_sdk::dirs::cache_root().unwrap_or_else(std::env::temp_dir).join(folder).join("plugins").join(plugin_id)
}

/// Resolves the plugin's folder directory (defaults to `"makelar-code"` when
/// not running next to a `plugin.json`).
pub fn resolve_plugin_dir() -> PathBuf {
    resolve_plugin_dir_for("makelar-code")
}

/// The claude program's file name: `claude.exe` on Windows, where a file
/// runs by its extension.
fn claude_file() -> &'static str {
    if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    }
}

/// Whether `path` is a program a copy of can run elsewhere: on Windows only
/// an `.exe` (npm's `claude.cmd` finds its files beside itself).
fn copyable(path: &Path) -> bool {
    !cfg!(windows) || path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

/// Claude Code on PATH or where its installer puts it (`~/.local/bin`),
/// for Windows, which has no login shell to ask.
fn installed_claude() -> Option<PathBuf> {
    korupsi_plugin_sdk::exe::find_in_path("claude", None).or_else(|| {
        let local = korupsi_plugin_sdk::home_dir()?.join(".local").join("bin");
        korupsi_plugin_sdk::exe::executable_in(&local, "claude")
    })
}

/// Target version specified in plugin.json, or default fallback (2.1.310).
pub fn target_claude_version(plugin_dir: &Path) -> String {
    manifest_string(plugin_dir, "claudeVersion").unwrap_or_else(|| "2.1.310".to_string())
}

/// The newest Claude Code plugin.json allows (`claudeMaxVersion`): "2.2"
/// takes every 2.2.x, "2.2.5" stops there. None: the target's major.
pub fn max_claude_version(plugin_dir: &Path) -> Option<String> {
    manifest_string(plugin_dir, "claudeMaxVersion")
}

pub fn manifest_string(plugin_dir: &Path, key: &str) -> Option<String> {
    let data = std::fs::read_to_string(plugin_dir.join("plugin.json")).ok()?;
    let val: Value = serde_json::from_str(&data).ok()?;
    val.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Runs `<binary> --version` with a timeout and extracts the semantic version number (e.g. "2.1.310").
pub fn read_binary_version(binary: &Path, path_env: Option<&str>) -> Option<String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(path) = path_env {
        cmd.env("PATH", path);
    }
    let out = run_with_timeout(cmd, Duration::from_secs(5))?;
    parse_version_string(&out)
}

pub fn parse_version_string(s: &str) -> Option<String> {
    for token in s.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit());
        if !trimmed.is_empty() && trimmed.contains('.') {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Searches `path_env` and current environment PATH for an executable binary.
fn find_in_path(cmd: &str, path_env: Option<&str>) -> Option<PathBuf> {
    if let Some(path_str) = path_env {
        for dir in std::env::split_paths(path_str) {
            if let Some(candidate) = korupsi_plugin_sdk::exe::executable_in(&dir, cmd) {
                return Some(candidate);
            }
        }
    }
    if let Some(path_str) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_str) {
            if let Some(candidate) = korupsi_plugin_sdk::exe::executable_in(&dir, cmd) {
                return Some(candidate);
            }
        }
    }
    None
}

fn set_executable(path: &Path) {
    let _ = korupsi_plugin_sdk::exe::make_executable(path);
}

fn copy_and_set_executable(src: &Path, dst: &Path) -> bool {
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Remove old destination file first to prevent 'text file busy' errors
    let _ = std::fs::remove_file(dst);
    if std::fs::copy(src, dst).is_ok() {
        set_executable(dst);
        true
    } else {
        false
    }
}

/// Auto-provisions the exact target version into `<plugin_dir>/bin/claude`:
/// 1. Scans existing installed IDE extension directories (Antigravity, VS Code, Cursor).
/// 2. If not found, runs isolated `npm install --no-save --prefix <plugin_dir>/vendor @anthropic-ai/claude-code@<version>`.
fn auto_install_exact_binary(plugin_dir: &Path, target_version: &str, path_env: Option<&str>) -> Option<PathBuf> {
    let target_bin = plugin_dir.join("bin").join(claude_file());

    // 1. Check local extension directories for pre-existing standalone binary matching version
    let home = korupsi_plugin_sdk::home_dir().unwrap_or_default();
    let ext_dirs = [
        home.join(".antigravity-ide/extensions"),
        home.join(".vscode/extensions"),
        home.join(".vscode-insiders/extensions"),
        home.join(".cursor/extensions"),
    ];
    for ext_root in &ext_dirs {
        if let Ok(entries) = std::fs::read_dir(ext_root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("anthropic.claude-code-") && name.contains(target_version) {
                    let candidate = entry.path().join("resources/native-binary").join(claude_file());
                    if is_executable(&candidate) {
                        if let Some(ver) = read_binary_version(&candidate, path_env) {
                            if ver == target_version && copy_and_set_executable(&candidate, &target_bin) {
                                return Some(target_bin);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Install isolated via npm into `<plugin_dir>/vendor`
    if let Some(npm_bin) = find_in_path("npm", path_env) {
        let vendor_dir = plugin_dir.join("vendor");
        let _ = std::fs::create_dir_all(&vendor_dir);
        let pkg_spec = format!("@anthropic-ai/claude-code@{target_version}");
        let mut npm_cmd = Command::new(npm_bin);
        npm_cmd.args(["install", "--no-save", "--prefix", vendor_dir.to_str().unwrap_or_default(), &pkg_spec]);
        if let Some(p) = path_env {
            npm_cmd.env("PATH", p);
        }
        // Not the plugin's stdin/stdout: they're the host's pipe. npm (node)
        // makes its stdin non-blocking, and the panel's next read then fails
        // and the plugin quits; anything it prints would break the protocol.
        npm_cmd.stdin(Stdio::null()).stdout(Stdio::null());
        if let Ok(status) = npm_cmd.status() {
            if status.success() {
                let candidates = [
                    vendor_dir.join("node_modules/@anthropic-ai/claude-code/bin/claude.exe"),
                    vendor_dir.join("node_modules/@anthropic-ai/claude-code/bin/claude"),
                    vendor_dir.join("node_modules/.bin/claude"),
                    vendor_dir.join("node_modules/.bin/claude.cmd"),
                ];
                for candidate in candidates {
                    if is_executable(&candidate) {
                        if let Some(ver) = read_binary_version(&candidate, path_env) {
                            if ver == target_version {
                                if !copyable(&candidate) {
                                    return Some(candidate);
                                }
                                if copy_and_set_executable(&candidate, &target_bin) {
                                    return Some(target_bin);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

/// Whether a Claude Code `version` can run in place of the tested
/// `target` from plugin.json: the same or newer, and no newer than `max`
/// (compared over as many parts as `max` has), or the target's major
/// without one. Newer releases may change the stream-json the panel reads.
pub fn compatible_version(version: &str, target: &str, max: Option<&str>) -> bool {
    let parts = |v: &str| -> Option<Vec<u64>> {
        v.split(['-', '+']).next()?.split('.').map(|n| n.parse().ok()).collect()
    };
    let (Some(v), Some(t)) = (parts(version), parts(target)) else { return false };
    let Some(m) = max.map_or_else(|| t.first().map(|major| vec![*major]), parts) else { return false };
    v >= t && v[..m.len().min(v.len())] <= m[..]
}

/// Finds `claude`:
/// 1. Custom path override or $KORUPSI_CLAUDE
/// 2. The user's own (login shell) binary, if between `claudeVersion` and
///    `claudeMaxVersion` in plugin.json, so updating it updates the panel too
/// 3. Isolated binary `<plugin_dir>/bin/claude`, if compatible
/// 4. Auto-installs exactly `claudeVersion` into `<plugin_dir>/bin/claude`
pub fn locate() -> Result<Install, String> {
    locate_with_custom(None)
}

pub fn locate_with_custom(custom: Option<&Path>) -> Result<Install, String> {
    let shell = login_shell_lookup();
    let path_env = shell.as_ref().map(|(path, _)| path.clone());

    let plugin_dir = resolve_plugin_dir();
    let target_version = target_claude_version(&plugin_dir);
    let max_version = max_claude_version(&plugin_dir);
    let usable = |bin: &Path| is_executable(bin) && read_binary_version(bin, path_env.as_deref()).is_some_and(|v| compatible_version(&v, &target_version, max_version.as_deref()));

    // 1. Explicit custom path or $KORUPSI_CLAUDE override
    let from_custom = custom.filter(|p| is_executable(p)).map(PathBuf::from);
    let from_env = std::env::var_os("KORUPSI_CLAUDE").map(PathBuf::from).filter(|p| is_executable(p));
    // 2. Global binary from login shell (Windows has none: PATH, then the
    // installer's folder)
    let global_bin = || shell.as_ref().and_then(|(_, bin)| bin.as_ref()).map(PathBuf::from).or_else(|| if cfg!(windows) { installed_claude() } else { None }).filter(|g| usable(g));
    // 3. The plugin's own copy
    let plugin_bin = plugin_dir.join("bin").join(claude_file());

    let binary = from_custom
        .or(from_env)
        .or_else(global_bin)
        .or_else(|| usable(&plugin_bin).then(|| plugin_bin.clone()))
        // 4. Missing, or an older or other-major version everywhere
        .or_else(|| auto_install_exact_binary(&plugin_dir, &target_version, path_env.as_deref()));

    let binary = binary.ok_or_else(|| {
        format!(
            "Claude Code v{target_version} is required by plugin.json. No matching binary found, and automatic installation into {:?} could not be completed. Please ensure npm or internet access is available.",
            plugin_dir.join("bin").join(claude_file())
        )
    })?;

    let mut install = Install {
        binary,
        path_env,
        effort: EffortSupport::ThinkingTokens,
        permission_modes: Vec::new(),
        allows_bypass_flag: false,
        forwards_subagents: false,
        supports_system_prompt_file: false,
        knows_chrome: false,
    };
    let help = read_help(&install);
    install.effort = EffortSupport::from_help(&help);
    install.permission_modes = permission_modes(&help);
    install.allows_bypass_flag = has_flag(&help, ALLOW_BYPASS_FLAG);
    install.forwards_subagents = has_flag(&help, "--forward-subagent-text");
    install.supports_system_prompt_file = has_flag(&help, "--append-system-prompt-file");
    install.knows_chrome = has_flag(&help, "--chrome");
    Ok(install)
}

fn is_executable(path: &Path) -> bool {
    korupsi_plugin_sdk::exe::is_executable(path)
}

/// Asks the user's login shell for its PATH and `claude`, with a timeout:
/// a slow shell config must not hang the panel.
fn login_shell_lookup() -> Option<(String, Option<String>)> {
    // The shared PATH (one shell per process), searched here.
    let path = korupsi_plugin_sdk::sys::login_shell_path(Duration::from_secs(5))?;
    let claude = korupsi_plugin_sdk::exe::find_in_path("claude", Some(&path)).map(|p| p.display().to_string());
    Some((path, claude))
}

/// A running `claude`. Dropping it stops the process.
pub struct Session {
    /// Tells this process from the one a restart replaced.
    pub generation: u64,
    child: Arc<Mutex<Child>>,
    stdin: Mutex<ChildStdin>,
    next_request: AtomicU64,
}

/// Rewrites the `claude` command to run somewhere else (a container).
pub type RehostFn<'a> = dyn Fn(&Command) -> std::io::Result<Command> + Sync + 'a;

pub struct StartOptions<'a> {
    pub install: &'a Install,
    pub workspace: Option<&'a str>,
    /// "default" keeps Claude Code's own choice.
    pub model: &'a str,
    /// One of `state::PERMISSION_MODES`.
    pub permission_mode: &'a str,
    /// "default" or one of `Install::effort.levels()`.
    pub effort: &'a str,
    /// Continue an earlier conversation (after a model or mode switch).
    pub resume: Option<&'a str>,
    /// Resume into a copy with a new id (`--fork-session`): a forked tab.
    pub fork: bool,
    /// Resume cut at this message (`--resume-session-at`): Fork from Here.
    pub resume_at: Option<&'a str>,
    /// Go on with the turn the last process was in when it stopped (a
    /// restored tab after the app restarted).
    pub continue_interrupted: bool,
    /// Work in a new git worktree of this name (`--worktree`).
    pub worktree: Option<&'a str>,
    /// Claude Code's error output goes here too (Show Logs).
    pub log: Option<PathBuf>,
    /// Bring a cloud session here (`--teleport <id>`).
    pub teleport: Option<&'a str>,
    /// Custom settings (env vars, extra CLI flags, process wrapper, python venv).
    pub launch: Option<&'a ClaudeLaunchConfig>,
    /// The user turned on Bypass permissions (`claudeCode.allowDangerouslySkipPermissions`).
    pub allow_bypass: bool,
    /// Optional persona/memory text appended to Claude Code's system prompt
    /// (`--append-system-prompt`).
    pub append_system_prompt: Option<&'a str>,
    /// Optional path to a file appended to Claude Code's system prompt
    /// (`--append-system-prompt-file`). Preferred over inline text when large.
    pub append_system_prompt_file: Option<&'a Path>,
    /// Optional MCP configuration JSON file (`--mcp-config`).
    pub mcp_config: Option<&'a Path>,
    /// Isolation Mode: the command as it would start here, turned into the
    /// one that starts it inside the container (`korupsi_isolation::rehost_claude`).
    pub rehost: Option<&'a RehostFn<'a>>,
}

const ALLOW_BYPASS_FLAG: &str = "--allow-dangerously-skip-permissions";

/// How this Claude Code takes an effort level.
#[derive(Debug, Clone, PartialEq)]
pub enum EffortSupport {
    /// `--effort <level>` with these choices.
    Flag(Vec<String>),
    /// No `--effort`: map levels to `--max-thinking-tokens` (what editors
    /// pass today).
    ThinkingTokens,
}

impl EffortSupport {
    pub fn levels(&self) -> Vec<String> {
        match self {
            EffortSupport::Flag(levels) => levels.clone(),
            EffortSupport::ThinkingTokens => vec!["low".into(), "medium".into(), "high".into()],
        }
    }

    /// Arguments for `level` ("default" adds none).
    fn args(&self, level: &str) -> Vec<String> {
        if level == "default" {
            return Vec::new();
        }
        match self {
            EffortSupport::Flag(levels) if levels.iter().any(|l| l == level) => vec!["--effort".into(), level.into()],
            EffortSupport::Flag(_) => Vec::new(),
            EffortSupport::ThinkingTokens => {
                let tokens = match level {
                    "low" => 4_000,
                    "medium" => 16_000,
                    _ => 31_999,
                };
                vec![format!("--max-thinking-tokens={tokens}")]
            }
        }
    }

    fn from_help(help: &str) -> EffortSupport {
        match flag_choices(help, "--effort") {
            None => EffortSupport::ThinkingTokens,
            Some(levels) if levels.is_empty() => EffortSupport::Flag(vec!["low".into(), "medium".into(), "high".into()]),
            Some(levels) => EffortSupport::Flag(levels),
        }
    }
}

/// Permission modes this Claude Code accepts. Older versions without the
/// list get the classic three.
fn permission_modes(help: &str) -> Vec<String> {
    flag_choices(help, "--permission-mode")
        .filter(|modes| !modes.is_empty())
        .unwrap_or_else(|| vec!["default".into(), "acceptEdits".into(), "plan".into()])
}

/// `claude --help`, run once with a timeout, so the plugin never passes a
/// flag or value this version doesn't know.
fn read_help(install: &Install) -> String {
    let mut cmd = Command::new(&install.binary);
    cmd.arg("--help").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    run_with_timeout(cmd, Duration::from_secs(5)).unwrap_or_default()
}

/// The values a flag accepts, read from its help entry. `None`: the flag
/// doesn't exist; empty: it exists without a readable list. Commander wraps
/// descriptions onto indented lines and writes the list either way:
/// ```text
///   --effort <level>          Effort level for the current session
///                             (low, medium, high, xhigh, max)
///   --permission-mode <mode>  Permission mode … (choices: "acceptEdits",
///                             "auto", "plan")
/// ```
fn flag_choices(help: &str, flag: &str) -> Option<Vec<String>> {
    let lines: Vec<&str> = help.lines().collect();
    let start = lines.iter().position(|l| {
        let t = l.trim_start();
        t.starts_with(flag) && t[flag.len()..].starts_with([' ', '='])
    })?;
    let mut entry = lines[start].to_string();
    for line in &lines[start + 1..] {
        let t = line.trim_start();
        // A continuation is indented and isn't the next option.
        if t.is_empty() || t.starts_with('-') || t.len() == line.len() {
            break;
        }
        entry.push(' ');
        entry.push_str(t);
    }
    let open = entry.rfind('(')?;
    let close = open + entry[open..].find(')')?;
    let list = entry[open + 1..close].trim().trim_start_matches("choices:");
    let values: Vec<String> = list.split(',').map(|v| v.trim().trim_matches('"').to_string()).collect();
    // Only a list of single words counts ("(default: 3)" is prose).
    let is_list = values.iter().all(|v| !v.is_empty() && !v.contains(' ') && !v.contains(':'));
    Some(if is_list { values } else { Vec::new() })
}

/// The help lists `flag` as an option.
fn has_flag(help: &str, flag: &str) -> bool {
    help.lines().any(|l| {
        let t = l.trim_start();
        t.strip_prefix(flag).is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '=']))
    })
}

/// `claude design-login`: Claude Design's sign-in, run as the extension
/// does. `on_page` gets the page to open; `on_done` how it ended. Returns
/// the process's stdin, where `{"code": …}` goes (a pasted code).
pub fn design_login(
    install: &Install,
    workspace: Option<&str>,
    on_page: impl FnOnce(String, String) + Send + 'static,
    on_done: impl FnOnce(bool, String) + Send + 'static,
) -> Result<ChildStdin, String> {
    let mut cmd = Command::new(&install.binary);
    cmd.args(["design-login", "--json"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start the sign-in: {e}"))?;
    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    std::thread::spawn(move || {
        let mut on_page = Some(on_page);
        let mut outcome = None;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Ok(m) = serde_json::from_str::<Value>(&line) else { continue };
            match m["event"].as_str() {
                Some("pages") => {
                    if let (Some(f), Some(url)) = (on_page.take(), m["url"].as_str()) {
                        f(url.to_string(), m["manual_url"].as_str().unwrap_or(url).to_string());
                    }
                }
                Some("done") => {
                    outcome = Some((m["ok"].as_bool().unwrap_or(false), m["message"].as_str().unwrap_or_default().to_string()));
                    break;
                }
                _ => {}
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        let (ok, message) = outcome.unwrap_or((false, "The sign-in ended before it finished.".into()));
        on_done(ok, message);
    });
    Ok(stdin)
}

/// Runs one of Claude Code's own slash commands (`/usage-credits`) in a
/// short-lived `claude`, outside the conversation; its answer as text.
pub fn run_slash_command(install: &Install, workspace: Option<&str>, command: &str) -> Result<String, String> {
    let mut cmd = Command::new(&install.binary);
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't run claude: {e}"))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        return Err("Couldn't run claude.".into());
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = BufReader::new(stdout).lines().map_while(Result::ok).find_map(|line| {
            let m: Value = serde_json::from_str(&line).ok()?;
            (m["type"] == "result").then(|| m["result"].as_str().unwrap_or_default().to_string())
        });
        let _ = tx.send(found);
    });
    let message = serde_json::json!({ "type": "user", "message": { "role": "user", "content": command } });
    let answer = writeln!(stdin, "{message}").ok().and_then(|()| rx.recv_timeout(Duration::from_secs(30)).ok()).flatten();
    let _ = child.kill();
    let _ = child.wait();
    answer.ok_or_else(|| format!("{command} didn't answer."))
}

/// Runs `claude <args>` in the workspace (no stdin) for up to `timeout`:
/// Ok with stdout, or the CLI's message. For `claude plugin …`.
pub fn run_args(install: &Install, args: &[String], workspace: Option<&str>, timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(&install.binary);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't run claude: {e}"))?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut out, mut err) = (String::new(), String::new());
        if let Some(mut s) = stdout {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = stderr {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        let _ = tx.send((out, err));
    });
    let Ok((out, err)) = rx.recv_timeout(timeout) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("claude {} timed out", args.first().map_or("", String::as_str)));
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(out);
    }
    let reason = [err.trim(), out.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("it failed");
    Err(reason.trim_start_matches("Error:").trim().to_string())
}

/// Runs a `claude` subcommand that reads JSON on stdin (`--json`), as the
/// extension does for settings it edits (`edit-permission-rules`). Ok with
/// the last stdout line, or the CLI's message.
pub fn run_json_subcommand(install: &Install, subcommand: &str, input: &Value, workspace: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new(&install.binary);
    cmd.args([subcommand, "--json"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't run claude {subcommand}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{input}");
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    std::thread::spawn(move || {
        let mut out = String::new();
        let mut err = String::new();
        if let Some(mut s) = stdout {
            let _ = std::io::Read::read_to_string(&mut s, &mut out);
        }
        if let Some(mut s) = stderr {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        let _ = tx.send((out, err));
    });
    let Ok((out, err)) = rx.recv_timeout(Duration::from_secs(30)) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("claude {subcommand} timed out"));
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        return Ok(out.trim().lines().last().unwrap_or_default().to_string());
    }
    // Claude Code writes its reason to stderr (sometimes to stdout).
    let reason = [err.trim(), out.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("it failed");
    Err(reason.trim_start_matches("Error:").trim().to_string())
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Option<String> {
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(timeout).ok();
    let _ = child.kill();
    let _ = child.wait();
    out
}

/// What Claude Code offers in `workspace`: its slash commands (built-ins,
/// skills, the project's `.claude/commands`) and its models, from a
/// short-lived `claude` that answers `initialize` and is stopped: no turn,
/// nothing sent to the model. Empty if it doesn't answer within 15 s.
pub fn offered(install: &Install, workspace: Option<&str>) -> (Vec<events::SlashCommand>, Vec<events::ModelOption>) {
    const REQUEST: &str = "korupsi-commands";
    let mut cmd = Command::new(&install.binary);
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]);
    if let Some(path) = &install.path_env {
        cmd.env("PATH", path);
    }
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let Ok(mut child) = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return Default::default();
    };
    // stdin stays open until the answer: closing it ends the process first.
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Default::default();
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| Some((events::slash_commands(&line, REQUEST)?, events::models(&line, REQUEST).unwrap_or_default())));
        let _ = tx.send(found.unwrap_or_default());
    });
    let offered = writeln!(stdin, "{}", events::initialize(REQUEST))
        .ok()
        .and_then(|()| rx.recv_timeout(Duration::from_secs(15)).ok())
        .unwrap_or_default();
    let _ = child.kill();
    let _ = child.wait();
    offered
}

/// The Chrome Web Store id of Claude in Chrome.
const CHROME_EXTENSION_ID: &str = "fcoeoabgfenejglbffodgkkbkcdhcgfn";

/// Whether a session starts with Claude in Chrome: the
/// extension is in a browser profile here, Claude Code's "Enabled by
/// default" isn't off, and the user's own flags don't choose.
fn wants_chrome(flags: &[String], env: &[(String, String)]) -> bool {
    if flags.iter().any(|f| f == "--chrome" || f == "--no-chrome") {
        return false;
    }
    let Some(home) = korupsi_plugin_sdk::home_dir() else { return false };
    let var = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()).or_else(|| std::env::var(key).ok());
    let config = var("CLAUDE_CONFIG_DIR").map_or_else(|| home.join(".claude.json"), |d| PathBuf::from(d).join(".claude.json"));
    chrome_default_enabled(&config) != Some(false) && browser_roots(&home, &var).iter().any(|root| has_chrome_extension(root))
}

/// Claude Code's "Enabled by default" for Chrome (`/chrome`), from its
/// account config: None when not chosen; a config it can't read counts as
/// off, so an error never turns Chrome on over an opt-out.
fn chrome_default_enabled(config: &Path) -> Option<bool> {
    let raw = match std::fs::read_to_string(config) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(false),
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(v) => v["claudeInChromeDefaultEnabled"].as_bool(),
        Err(_) => Some(false),
    }
}

/// The Chromium-family browsers' user data folders (Claude Code picks
/// which one it connects to).
fn browser_roots(home: &Path, var: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let support = home.join("Library").join("Application Support");
        ["Google/Chrome", "Google/Chrome Beta", "Google/Chrome Canary", "Chromium", "Microsoft Edge", "BraveSoftware/Brave-Browser", "Arc/User Data", "Vivaldi", "com.operasoftware.Opera"]
            .iter()
            .map(|f| support.join(f))
            .collect()
    } else if cfg!(windows) {
        let local = var("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), PathBuf::from);
        let roaming = var("APPDATA").map_or_else(|| home.join("AppData").join("Roaming"), PathBuf::from);
        let mut roots: Vec<PathBuf> = ["Google/Chrome/User Data", "Google/Chrome Beta/User Data", "Google/Chrome SxS/User Data", "Chromium/User Data", "Microsoft/Edge/User Data", "BraveSoftware/Brave-Browser/User Data", "Vivaldi/User Data"]
            .iter()
            .map(|f| local.join(f))
            .collect();
        roots.push(roaming.join("Opera Software").join("Opera Stable"));
        roots
    } else {
        // XDG ignores an empty or relative XDG_CONFIG_HOME.
        let config = var("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config"));
        ["google-chrome", "google-chrome-beta", "google-chrome-unstable", "chromium", "microsoft-edge", "BraveSoftware/Brave-Browser", "vivaldi", "opera"].iter().map(|f| config.join(f)).collect()
    }
}

/// Whether a profile in browser data folder `root` (or `root` itself, as
/// Opera keeps its one profile) has Claude in Chrome.
fn has_chrome_extension(root: &Path) -> bool {
    let Ok(names) = std::fs::read_dir(root) else { return false };
    let profiles = names.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n == "Default" || n.strip_prefix("Profile ").is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())));
    std::iter::once(root.to_path_buf()).chain(profiles.map(|n| root.join(n))).any(|p| p.join("Extensions").join(CHROME_EXTENSION_ID).is_dir())
}

impl Session {
    /// `on_event` runs on the reader thread for every event; `on_exit` once
    /// when the process ends, with the tail of its stderr and the session's
    /// `generation`.
    pub fn start(
        options: StartOptions<'_>,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> std::io::Result<Session> {
        static GENERATION: AtomicU64 = AtomicU64::new(0);
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        let launch = options.launch.cloned().unwrap_or_default();
        // `claudeProcessWrapper`: the wrapper runs claude with its arguments.
        let mut cmd = match &launch.process_wrapper {
            Some(wrapper) => {
                let mut c = Command::new(wrapper);
                c.arg(&options.install.binary);
                c
            }
            None => Command::new(&options.install.binary),
        };
        cmd.args([
            "--input-format", "stream-json",
            "--output-format", "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool", "stdio",
        ]);
        if options.model != "default" {
            cmd.args(["--model", options.model]);
        }
        cmd.args(["--permission-mode", options.permission_mode]);
        // Lets the mode menu switch to Bypass permissions in this session.
        if options.allow_bypass && options.install.allows_bypass_flag {
            cmd.arg(ALLOW_BYPASS_FLAG);
        }
        cmd.args(options.install.effort.args(options.effort));
        // A subagent's steps, for its transcript in the panel.
        if options.install.forwards_subagents {
            cmd.arg("--forward-subagent-text");
        }
        if let Some(prompt_file) = options.append_system_prompt_file {
            if options.install.supports_system_prompt_file {
                cmd.arg("--append-system-prompt-file").arg(prompt_file);
            } else if let Ok(raw) = std::fs::read_to_string(prompt_file) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    let cap = trimmed.floor_char_boundary(trimmed.len().min(16_000));
                    cmd.args(["--append-system-prompt", &trimmed[..cap]]);
                }
            }
        } else if let Some(prompt) = options.append_system_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let cap = prompt.floor_char_boundary(prompt.len().min(16_000));
            cmd.args(["--append-system-prompt", &prompt[..cap]]);
        }
        if let Some(mcp_path) = options.mcp_config {
            cmd.arg("--mcp-config").arg(mcp_path);
        }
        if let Some(id) = options.resume {
            cmd.args(["--resume", id]);
            if options.fork {
                cmd.arg("--fork-session");
            }
            if let Some(at) = options.resume_at {
                cmd.args(["--resume-session-at", at]);
            }
            if options.continue_interrupted {
                // How the extension has Claude Code finish an interrupted step.
                cmd.env("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1");
                cmd.env("CLAUDE_CODE_RESUME_INTERRUPTED_TURN_MAX_AGE_MS", "3600000");
            }
        } else if let Some(id) = options.teleport {
            cmd.args(["--teleport", id]);
        } else if let Some(name) = options.worktree {
            cmd.args(["--worktree", name]);
        }
        if let Some(path) = &options.install.path_env {
            cmd.env("PATH", path);
        }
        if let Some(ws) = options.workspace {
            cmd.current_dir(ws);
            // `usePythonEnvironment`: as if the workspace's venv were activated.
            if let Some(venv) = launch.use_python_env.then(|| python_env(Path::new(ws))).flatten() {
                let path = options.install.path_env.clone().or_else(|| std::env::var("PATH").ok()).unwrap_or_default();
                // The venv's programs first (`Scripts` on Windows), with the
                // OS's own list separator.
                let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
                if let Ok(joined) = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))) {
                    cmd.env("PATH", joined);
                }
                cmd.env("VIRTUAL_ENV", &venv);
            }
        }
        for (key, val) in &launch.env {
            cmd.env(key, val);
        }
        // Claude in Chrome, as Claude Code's own terminal sessions have it.
        if options.install.knows_chrome && wants_chrome(&launch.custom_flags, &launch.env) {
            cmd.arg("--chrome");
        }
        if !launch.custom_flags.is_empty() {
            cmd.args(&launch.custom_flags);
        }
        if let Some(rehost) = options.rehost {
            cmd = rehost(&cmd)?;
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
        let child = Arc::new(Mutex::new(child));

        // stderr: forwarded to the plugin log (and Show Logs' file), last
        // lines kept for errors.
        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_writer = tail.clone();
        let log = options.log.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("claude: {line}");
                if let Some(log) = &log {
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    append_log(log, &format!("[{stamp}] {line}\n"));
                }
                let mut t = tail_writer.lock().unwrap_or_else(|e| e.into_inner());
                t.push(line);
                if t.len() > 8 {
                    t.remove(0);
                }
            }
        });

        let waiter = child.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for event in events::parse(&line) {
                    on_event(event);
                }
            }
            let _ = waiter.lock().unwrap_or_else(|e| e.into_inner()).wait();
            let tail = tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            on_exit(tail, generation);
        });

        Ok(Session { generation, child, stdin: Mutex::new(stdin), next_request: AtomicU64::new(1) })
    }

    pub fn send(&self, message: &Value) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{message}")?;
        stdin.flush()
    }

    /// Stops the current turn; the session stays usable. `cancel_queued`
    /// also drops messages queued for it.
    pub fn interrupt(&self, cancel_queued: bool) -> std::io::Result<()> {
        let id = format!("korupsi-{}", self.next_request.fetch_add(1, Ordering::Relaxed));
        self.send(&events::interrupt(&id, cancel_queued))
    }

    /// Asks the running session to switch mode; a refusal arrives as a
    /// `ControlResponse` error with this id prefix.
    pub fn set_permission_mode(&self, mode: &str) -> std::io::Result<()> {
        let id = format!("{}{}", MODE_REQUEST_PREFIX, self.next_request.fetch_add(1, Ordering::Relaxed));
        self.send(&events::set_permission_mode(&id, mode))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chrome_when_the_extension_is_there_and_not_turned_off() {
        let dir = std::env::temp_dir().join(format!("korupsi-chrome-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("Chrome");
        std::fs::create_dir_all(root.join("Profile 2").join("Extensions").join(super::CHROME_EXTENSION_ID)).unwrap();
        std::fs::create_dir_all(dir.join("Other").join("Profile x").join("Extensions").join(super::CHROME_EXTENSION_ID)).unwrap();
        assert!(super::has_chrome_extension(&root), "in a numbered profile");
        assert!(!super::has_chrome_extension(&dir.join("Other")), "not a profile folder");
        let config = dir.join(".claude.json");
        assert_eq!(super::chrome_default_enabled(&config), None, "no config: not chosen");
        std::fs::write(&config, r#"{"claudeInChromeDefaultEnabled":false}"#).unwrap();
        assert_eq!(super::chrome_default_enabled(&config), Some(false));
        std::fs::write(&config, "{not json").unwrap();
        assert_eq!(super::chrome_default_enabled(&config), Some(false), "unreadable counts as off");
        assert!(!super::wants_chrome(&["--no-chrome".into()], &[]), "the user's own flag decides");
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    /// Excerpt of `claude --help` (Claude Code 2.1.310).
    const HELP: &str = r#"
  --effort <level>                      Effort level for the current session
                                        (low, medium, high, xhigh, max)
  --environment <environment_id>        Create a new cloud session that runs on
                                        the given self-hosted environment
  --permission-mode <mode>              Permission mode to use for the session
                                        (choices: "acceptEdits", "auto",
                                        "bypassPermissions", "manual",
                                        "dontAsk", "plan")
  --model <model>                       Model for the current session. Provide
"#;

    #[test]
    fn effort_levels_are_read_from_a_wrapped_entry() {
        let support = EffortSupport::from_help(HELP);
        assert_eq!(support.levels(), ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(support.args("xhigh"), ["--effort", "xhigh"]);
        assert!(support.args("default").is_empty());
    }

    #[test]
    fn bypass_flag_is_found_without_a_choice_list() {
        let help = "  --allow-dangerously-skip-permissions  Enable bypassing all permission checks\n  --dangerously-skip-permissions        Bypass all permission checks.";
        assert!(has_flag(help, ALLOW_BYPASS_FLAG));
        assert!(!has_flag(HELP, ALLOW_BYPASS_FLAG));
        assert!(!has_flag("  --allow-dangerously-skip-permissions-x", ALLOW_BYPASS_FLAG));
    }

    #[test]
    fn permission_modes_are_read_across_lines() {
        assert_eq!(permission_modes(HELP), ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"]);
    }

    #[test]
    fn older_help_falls_back_to_the_classic_modes() {
        assert_eq!(permission_modes("  --model <m>  Model\n"), ["default", "acceptEdits", "plan"]);
    }

    #[test]
    fn prose_in_parentheses_is_not_a_list() {
        assert_eq!(flag_choices("  --x <n>  Things (default: 3)\n", "--x"), Some(Vec::new()));
        assert_eq!(flag_choices("  --xy <n>  Other\n", "--x"), None, "--x must not match --xy");
    }

    #[test]
    fn without_effort_flag_thinking_tokens_are_used() {
        let support = EffortSupport::from_help("  --model <model>  Model\n");
        assert_eq!(support, EffortSupport::ThinkingTokens);
        assert_eq!(support.args("high"), ["--max-thinking-tokens=31999"]);
    }

    #[test]
    fn unknown_level_adds_no_flag() {
        let support = EffortSupport::Flag(vec!["low".into()]);
        assert!(support.args("max").is_empty());
    }

    #[test]
    fn parses_various_version_string_formats() {
        assert_eq!(parse_version_string("2.1.310 (Claude Code)"), Some("2.1.310".into()));
        assert_eq!(parse_version_string("Claude Code 2.1.310"), Some("2.1.310".into()));
        assert_eq!(parse_version_string("v2.1.310\n"), Some("2.1.310".into()));
        assert_eq!(parse_version_string("version 3.0.0-beta.1"), Some("3.0.0-beta.1".into()));
        assert_eq!(parse_version_string("not a valid version"), None);
    }

    #[test]
    fn reads_target_claude_version_from_manifest() {
        let tmp = std::env::temp_dir().join(format!("korupsi_test_{}", std::time::SystemTime::now().elapsed().unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&tmp);
        let manifest = tmp.join("plugin.json");
        std::fs::write(&manifest, r#"{"name":"test","claudeVersion":"2.1.310"}"#).unwrap();

        assert_eq!(target_claude_version(&tmp), "2.1.310");
        assert_eq!(max_claude_version(&tmp), None);
        std::fs::write(&manifest, r#"{"claudeVersion":"2.1.310","claudeMaxVersion":"2.2"}"#).unwrap();
        assert_eq!(max_claude_version(&tmp).as_deref(), Some("2.2"));

        // Fallback when manifest does not exist
        let non_existent = tmp.join("does_not_exist");
        assert_eq!(target_claude_version(&non_existent), "2.1.310");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn copies_and_sets_executable_permissions() {
        let tmp = std::env::temp_dir().join(format!("korupsi_copy_{}", std::time::SystemTime::now().elapsed().unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&tmp);
        let src = tmp.join("src_bin");
        let dst = tmp.join("bin/claude");

        std::fs::write(&src, "#!/bin/sh\necho test\n").unwrap();
        assert!(copy_and_set_executable(&src, &dst));
        assert!(dst.exists());
        assert!(is_executable(&dst));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn finds_binary_in_path() {
        let found = find_in_path("sh", Some("/bin:/usr/bin"));
        assert!(found.is_some());
        assert!(is_executable(&found.unwrap()));
    }

    #[test]
    fn locate_finds_or_provisions_target_version() {
        let install = locate();
        assert!(install.is_ok(), "Expected locate() to succeed: {:?}", install.err());
        let install = install.unwrap();
        assert!(install.binary.exists());
        let ver = read_binary_version(&install.binary, install.path_env.as_deref()).unwrap();
        assert!(compatible_version(&ver, "2.1.310", Some("2.2")), "{ver}");
    }

    #[test]
    fn accepts_newer_versions_of_the_same_major() {
        assert!(compatible_version("2.1.310", "2.1.310", None));
        assert!(compatible_version("2.1.400", "2.1.310", None));
        assert!(compatible_version("2.3.0", "2.1.310", None));
        assert!(!compatible_version("2.1.309", "2.1.310", None));
        assert!(!compatible_version("2.0.999", "2.1.310", None));
        assert!(!compatible_version("3.0.0", "2.1.310", None));
        assert!(compatible_version("2.2.0-beta.1", "2.1.310", None));
        assert!(!compatible_version("unknown", "2.1.310", None));
    }

    #[test]
    fn stops_at_the_max_version() {
        assert!(compatible_version("2.1.332", "2.1.310", Some("2.2")));
        assert!(compatible_version("2.2.0", "2.1.310", Some("2.2")));
        assert!(compatible_version("2.2.99", "2.1.310", Some("2.2")));
        assert!(!compatible_version("2.3.0", "2.1.310", Some("2.2")));
        assert!(!compatible_version("3.0.0", "2.1.310", Some("2.2")));
        assert!(!compatible_version("2.1.309", "2.1.310", Some("2.2")));
        assert!(compatible_version("2.2.5", "2.1.310", Some("2.2.5")));
        assert!(!compatible_version("2.2.6", "2.1.310", Some("2.2.5")));
        assert!(!compatible_version("2.2.0", "2.1.310", Some("bad")));
    }

    #[test]
    fn rejects_mismatched_global_version() {
        let tmp = std::env::temp_dir().join(format!("korupsi_mismatch_{}", std::time::SystemTime::now().elapsed().unwrap().as_nanos()));
        let _ = std::fs::create_dir_all(&tmp);
        let mock_bin = tmp.join("fake_claude");
        std::fs::write(&mock_bin, "#!/bin/sh\necho '1.0.0 (Claude Code)'\n").unwrap();
        set_executable(&mock_bin);

        let ver = read_binary_version(&mock_bin, None);
        assert_eq!(ver, Some("1.0.0".into()));

        assert!(!compatible_version(&ver.unwrap(), "2.1.310", None));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_live_oauth_usage_and_handles_one_percent_versus_expired_windows() {
        let mut status = ClaudeQuotaStatus::default();
        let live_json: Value = serde_json::json!({
            "five_hour": {
                "utilization": 1.0,
                "resets_at": "2099-10-28T16:20:00.291564+00:00"
            },
            "seven_day": {
                "utilization": 100.0,
                "resets_at": "2099-10-31T13:00:00.291586+00:00"
            },
            "seven_day_breakdown": {
                "rows": [
                    {"key": "claude_code", "display_name": "Claude Code", "percent": 88},
                    {"key": "chat", "display_name": "Chats", "percent": 4},
                    {"key": "cowork", "display_name": "Cowork", "percent": 8}
                ]
            }
        });
        apply_claude_json_quota(&mut status, &live_json);
        assert_eq!(status.five_hour.used_pct, Some(1));
        assert_eq!(status.five_hour.remaining_pct, Some(99));
        assert_eq!(status.weekly.used_pct, Some(100));
        assert_eq!(status.weekly.remaining_pct, Some(0));
        assert_eq!(
            status.weekly_breakdown,
            vec![
                ("Claude Code".to_string(), 88),
                ("Chats".to_string(), 4),
                ("Cowork".to_string(), 8),
            ]
        );

        // Expired 5-hour window in cachedUsageUtilization resets to 0% used / 100% remaining
        let stale_cached: Value = serde_json::json!({
            "cachedUsageUtilization": {
                "utilization": {
                    "five_hour": {
                        "utilization": 99.0,
                        "resets_at": "2020-01-01T00:00:00.000000+00:00"
                    }
                }
            }
        });
        apply_claude_json_quota(&mut status, &stale_cached);
        assert_eq!(status.five_hour.used_pct, Some(0));
        assert_eq!(status.five_hour.remaining_pct, Some(100));
    }
}


