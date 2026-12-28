//! Management of the Google Antigravity (`agy`) CLI process.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::events::{self, Event};

pub const DEFAULT_MODELS: &[(&str, &str)] = &[
    ("gemini-3.8-flash", "Gemini 3.8 Flash"),
    ("gemini-4-argon", "Gemini 4 Argon"),
    ("claude-opus-5-5", "Claude Opus 5.5"),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
    ("gpt-oss-120b", "GPT-OSS 120B"),
];

/// Strips effort suffix (e.g. "-medium", "-high") from model IDs so that they identify the base model.
pub fn normalize_model_id(id: &str) -> String {
    let lower = id.to_lowercase();
    for suffix in &["-xhigh", "-high", "-medium", "-low", "-max"] {
        if lower.ends_with(suffix) {
            return id[..id.len() - suffix.len()].to_string();
        }
    }
    id.to_string()
}

/// Strips effort annotations (e.g. " (Medium)", " (High)") from model labels.
pub fn clean_model_label(label: &str) -> String {
    let mut trimmed = label.trim();
    for suffix in &[
        " (High)", " (Medium)", " (Low)", " (X-High)", " (Max)",
        " [High]", " [Medium]", " [Low]", " [X-High]", " [Max]",
        " (high)", " (medium)", " (low)", " (x-high)", " (max)",
    ] {
        if trimmed.ends_with(suffix) {
            trimmed = trimmed[..trimmed.len() - suffix.len()].trim();
        }
    }
    trimmed.to_string()
}

/// Formats a model ID into a user-friendly display name.
pub fn format_model_name(id: &str) -> String {
    let norm = normalize_model_id(id);
    for (m_id, label) in DEFAULT_MODELS {
        if *m_id == norm {
            return label.to_string();
        }
    }
    norm.split('-')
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

/// Determines whether a model supports reasoning effort.
/// All foundation and reasoning models in Google Antigravity (including Gemini 3.8 Flash) support effort levels.
pub fn model_supports_effort(_model_id: &str) -> bool {
    true
}

pub const EFFORT_LEVELS: &[(&str, &str)] = &[
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "X-High"),
    ("max", "Max"),
];

pub const MODES: &[(&str, &str)] = &[
    ("accept-edits", "Accept Edits"),
    ("plan", "Plan Only"),
    ("auto", "Autonomous"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthStatus {
    pub is_authenticated: bool,
    pub account_email: Option<String>,
    pub auth_type: String, // "Google Account" | "API Key" | "Unauthenticated"
    pub details: String,
}

impl Default for AuthStatus {
    fn default() -> Self {
        check_auth_status()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaLimit {
    pub title: String,
    pub remaining_pct: Option<u8>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaStatus {
    pub plan_name: String,
    pub upgrade_hint: String,
    pub gemini_weekly: QuotaLimit,
    pub gemini_five_hour: QuotaLimit,
    pub claude_gpt_weekly: QuotaLimit,
    pub claude_gpt_five_hour: QuotaLimit,
    pub argon_weekly: QuotaLimit,
    pub last_refreshed: String,
}

impl Default for QuotaStatus {
    fn default() -> Self {
        let limit = |title: &str| QuotaLimit { title: title.into(), remaining_pct: None, description: String::new() };
        QuotaStatus {
            plan_name: String::new(),
            upgrade_hint: String::new(),
            gemini_weekly: limit("Weekly Limit Remaining"),
            gemini_five_hour: limit("Five Hour Limit Remaining"),
            claude_gpt_weekly: limit("Weekly Limit Remaining"),
            claude_gpt_five_hour: limit("Five Hour Limit Remaining"),
            argon_weekly: limit("Gemini 4 Argon Weekly Limit"),
            last_refreshed: String::new(),
        }
    }
}

/// The quota as `agy -p /quota` reports it.
pub fn fetch_quota_status(install: Option<&Install>) -> QuotaStatus {
    let mut status = QuotaStatus::default();
    let Some(inst) = install else {
        status.last_refreshed = "Antigravity isn't installed.".into();
        return status;
    };
    match crate::usage::fetch(inst) {
        Ok(usage) => {
            let now = crate::usage::now();
            for l in &usage.limits {
                let claude = l.group.to_lowercase().contains("claude");
                let five = l.title.to_lowercase().contains("five");
                let slot = match (claude, five) {
                    (false, false) => &mut status.gemini_weekly,
                    (false, true) => &mut status.gemini_five_hour,
                    (true, false) => &mut status.claude_gpt_weekly,
                    (true, true) => &mut status.claude_gpt_five_hour,
                };
                slot.remaining_pct = Some(l.remaining_pct);
                slot.description = l.description(now);
            }
            if let Some(credits) = usage.credits {
                status.upgrade_hint = format!("AI credits remaining: {credits}.");
            }
            status.last_refreshed = "Refreshed just now".into();
        }
        Err(e) => status.last_refreshed = e,
    }
    status
}

pub fn check_auth_status() -> AuthStatus {
    // 1. Check API Key in environment
    if let Ok(key) = std::env::var("GEMINI_API_KEY").or_else(|_| std::env::var("GOOGLE_API_KEY")) {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            let masked = if trimmed.len() > 8 {
                format!("{}…{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
            } else {
                "••••".to_string()
            };
            return AuthStatus {
                is_authenticated: true,
                account_email: None,
                auth_type: "API Key".into(),
                details: format!("API Key ({masked})"),
            };
        }
    }

    // 2. Check ~/.gemini/oauth_creds.json and ~/.gemini/google_accounts.json
    let home = korupsi_plugin_sdk::home_dir().unwrap_or_default();
    let gemini_dir = home.join(".gemini");
    let oauth_file = gemini_dir.join("oauth_creds.json");
    let accounts_file = gemini_dir.join("google_accounts.json");

    if oauth_file.is_file() {
        if let Ok(content) = std::fs::read_to_string(&oauth_file) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
                let has_token = val.get("access_token").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty())
                    || val.get("refresh_token").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty());
                if has_token {
                    let mut email = None;
                    if accounts_file.is_file() {
                        if let Ok(acc_str) = std::fs::read_to_string(&accounts_file) {
                            if let Ok(acc_val) = serde_json::from_str::<serde_json::Value>(&acc_str) {
                                email = acc_val.get("active").and_then(|v| v.as_str()).map(String::from);
                            }
                        }
                    }
                    let display = email.clone().unwrap_or_else(|| "Google Account".into());
                    return AuthStatus {
                        is_authenticated: true,
                        account_email: email,
                        auth_type: "Google Account".into(),
                        details: display,
                    };
                }
            }
        }
    }

    // 3. agy itself keeps its Google sign-in in the OS keychain, which we
    //    don't read; its own log says how its last sign-in went.
    if let Some(email) = logged_account(&home) {
        return AuthStatus {
            is_authenticated: true,
            details: email.clone(),
            account_email: Some(email),
            auth_type: "Google Account".into(),
        };
    }

    AuthStatus {
        is_authenticated: false,
        account_email: None,
        auth_type: "Unauthenticated".into(),
        details: "Not Logged In".into(),
    }
}

/// The account agy last signed in as, from its newest logs
/// (~/.gemini/antigravity-cli/log): None when it hasn't, or its latest
/// word on signing in was a failure or a sign-out.
fn logged_account(home: &Path) -> Option<String> {
    let dir = home.join(".gemini/antigravity-cli/log");
    let mut logs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "log"))
        .collect();
    // Named cli-YYYYMMDD_HHMMSS.log: newest last.
    logs.sort();
    // What came before a sign-out from Korupsi no longer counts.
    let signed_out_at = signed_out_marker().and_then(|m| std::fs::metadata(m).ok()?.modified().ok());
    logs.iter()
        .rev()
        .take(20)
        .take_while(|p| match (signed_out_at, std::fs::metadata(p).and_then(|m| m.modified())) {
            (Some(out), Ok(at)) => at > out,
            _ => true,
        })
        .find_map(|p| last_auth_outcome(&std::fs::read_to_string(p).ok()?))
        .flatten()
}

/// Touched when Korupsi signs agy out (in Korupsi's data folder).
fn signed_out_marker() -> Option<PathBuf> {
    korupsi_plugin_sdk::dirs::data_root().map(|d| d.join("antigravity-signed-out"))
}

/// Signs agy out of Google: `/logout` exists only in its interactive
/// screen, so it's typed into one running on a pseudo-terminal
/// (`script`). Blocks for up to ~20 s.
pub fn sign_out(install: &Install) -> Result<(), String> {
    if cfg!(windows) {
        return Err("Signing out from Korupsi isn't available on Windows yet: run `agy` in a terminal and type /logout.".into());
    }
    let mut cmd = pty_command(&install.program, &[]);
    if let Some(p) = &install.path_env {
        cmd.env("PATH", p);
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        cmd.current_dir(home);
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("couldn't start agy: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;

    // Collect its screen in the background.
    let screen = Arc::new(Mutex::new(String::new()));
    let sink = screen.clone();
    std::thread::spawn(move || {
        use std::io::Read;
        let mut out = stdout;
        let mut buf = [0u8; 8192];
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap_or_else(|e| e.into_inner()).push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    let seen = |needles: &[&str]| {
        let s = screen.lock().unwrap_or_else(|e| e.into_inner());
        needles.iter().any(|n| s.contains(n))
    };
    let wait_for = |needles: &[&str], secs: u64| {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            if seen(needles) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        false
    };

    let not_signed_in = ["not signed in", "Select login method"];
    let mut outcome = Ok(());
    // Wait for its prompt (or its sign-in screen: already signed out).
    wait_for(&["Welcome", "signed in"], 10);
    std::thread::sleep(Duration::from_millis(1500));
    if !seen(&not_signed_in) {
        let _ = stdin.write_all(b"/logout");
        let _ = stdin.flush();
        std::thread::sleep(Duration::from_millis(600));
        let _ = stdin.write_all(b"\r");
        let _ = stdin.flush();
        if !wait_for(&["Signed out", "signed out", "Logged out", "logged out", "not signed in", "Select login method"], 8) {
            outcome = Err("agy didn't confirm signing out. Run `agy` in a terminal and type /logout.".into());
        }
    }
    kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
    if outcome.is_ok() {
        if let Some(marker) = signed_out_marker() {
            if let Some(dir) = marker.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&marker, b"");
        }
    }
    outcome
}

/// One log's last word on signing in: Some(Some(email)) signed in,
/// Some(None) not, None when it says nothing.
pub fn last_auth_outcome(log: &str) -> Option<Option<String>> {
    const SIGNED_IN: &str = "OAuth: authenticated successfully as ";
    const SIGNED_OUT: [&str; 8] = [
        "Print mode: silent auth failed",
        "Starting OAuth authentication flow",
        "Signed out of ",
        "Print mode: auth error",
        "Print mode: auth timed out",
        "Print mode: auth cancelled",
        "OAuth: token exchange failed",
        "You have been signed out",
    ];
    log.lines().rev().find_map(|line| {
        if let Some(idx) = line.find(SIGNED_IN) {
            let email = line[idx + SIGNED_IN.len()..].trim();
            return Some((!email.is_empty()).then(|| email.to_string()));
        }
        SIGNED_OUT.iter().any(|m| line.contains(m)).then_some(None)
    })
}

/// A Google sign-in agy runs in the background: it prints Google's page,
/// which opens in the browser; a code that page shows goes to `send_code`.
pub struct BrowserLogin {
    child: Arc<Mutex<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
}

impl BrowserLogin {
    /// Starts it: `on_url` gets Google's sign-in page (opened in the
    /// browser already), `on_done` how it ended, once agy exits.
    pub fn start(
        install: &Install,
        on_url: impl Fn(String) + Send + Sync + 'static,
        on_done: impl FnOnce(AuthStatus) + Send + 'static,
    ) -> std::io::Result<BrowserLogin> {
        // Print mode signs in first when it must (the short prompt then
        // proves it works), but only on a terminal: `script` gives it one.
        let args = ["-p", "Reply with just: signed in", "--print-timeout", "10m"];
        let mut cmd = pty_command(&install.program, &args);
        if let Some(p) = &install.path_env {
            cmd.env("PATH", p);
        }
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            cmd.current_dir(home);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take();
        let outputs = [child.stdout.take().map(|o| Box::new(o) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|e| Box::new(e) as Box<dyn std::io::Read + Send>)];
        let child = Arc::new(Mutex::new(child));

        let on_url = Arc::new(on_url);
        let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = outputs
            .into_iter()
            .flatten()
            .map(|out| {
                let (on_url, opened) = (on_url.clone(), opened.clone());
                std::thread::spawn(move || {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if let Some(url) = sign_in_url(&line) {
                            if !opened.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                korupsi_plugin_sdk::sys::open_url(&url);
                                on_url(url);
                            }
                        }
                    }
                })
            })
            .collect();

        let waiter = child.clone();
        std::thread::spawn(move || {
            for r in readers {
                let _ = r.join();
            }
            let _ = waiter.lock().unwrap_or_else(|e| e.into_inner()).wait();
            on_done(check_auth_status());
        });
        Ok(BrowserLogin { child, stdin: Mutex::new(stdin) })
    }

    /// The code (or redirect URL) Google's page shows, typed back to agy.
    pub fn send_code(&self, code: &str) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let pipe = stdin.as_mut().ok_or_else(|| std::io::Error::other("sign-in has ended"))?;
        writeln!(pipe, "{code}")?;
        pipe.flush()
    }

    pub fn cancel(&self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        kill_tree(child.id());
        let _ = child.kill();
    }
}

/// `program args…` on a pseudo-terminal (`script`) where there is one
/// (macOS, Linux), for what agy does only on a terminal.
fn pty_command(program: &Path, args: &[&str]) -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new(program);
        cmd.args(args);
        return cmd;
    }
    let mut cmd = Command::new("/usr/bin/script");
    if cfg!(target_os = "macos") {
        cmd.args(["-q", "/dev/null"]).arg(program).args(args);
    } else {
        let quote = |a: &str| format!("'{}'", a.replace('\'', "'\\''"));
        let line = std::iter::once(quote(&program.to_string_lossy())).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ");
        cmd.args(["-qec", &line, "/dev/null"]);
    }
    cmd.env("TERM", "xterm-256color");
    cmd
}

/// Google's sign-in page in a line agy printed.
pub fn sign_in_url(line: &str) -> Option<String> {
    let idx = line.find("https://accounts.google.com/")?;
    let url = line[idx..].split(|c: char| c.is_whitespace() || c.is_control()).next()?;
    Some(url.trim_end_matches(['"', '\'', ')', '.', ',']).to_string())
}

pub fn trigger_login(install: Option<&Install>) -> Result<(), String> {
    let program = if let Some(i) = install {
        i.program.clone()
    } else {
        locate(None).map(|i| i.program)?
    };

    #[cfg(target_os = "macos")]
    {
        let cmd_str = format!("\"{}\"", program.display());
        let script = format!("tell application \"Terminal\" to do script \"{}\"", cmd_str);
        let res = Command::new("osascript").args(["-e", &script]).status();
        if res.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }

    // Elsewhere: a terminal window of its own, so the user sees the prompt.
    if !cfg!(target_os = "macos") {
        let line = format!("\"{}\"", program.display());
        let cwd = korupsi_plugin_sdk::home_dir().unwrap_or_else(std::env::temp_dir);
        if korupsi_plugin_sdk::sys::open_terminal(&cwd.to_string_lossy(), &line).is_ok() {
            return Ok(());
        }
    }

    let mut cmd = Command::new(&program);
    cmd.args(["-p", "ping"]);
    let _ = cmd.spawn();
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub program: PathBuf,
    pub path_env: Option<String>,
    pub version: String,
}

/// The folder `agy` is kept in: the running plugin's own (its `plugin.json`
/// sits next to its executable), else Makelar Code's, which installs it.
pub fn resolve_plugin_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            if parent.join("plugin.json").exists() {
                return parent.to_path_buf();
            }
        }
    }
    korupsi_plugin_sdk::dirs::plugins_dir().map_or_else(|| PathBuf::from("plugins/makelar-code"), |d| d.join("makelar-code"))
}

pub fn set_executable(path: &Path) {
    let _ = korupsi_plugin_sdk::exe::make_executable(path);
}

pub fn copy_and_set_executable(src: &Path, dst: &Path) -> bool {
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(dst);
    if std::fs::copy(src, dst).is_ok() {
        set_executable(dst);
        true
    } else {
        false
    }
}

pub fn auto_download_and_provision(plugin_dir: &Path, path_env: Option<&str>) -> Option<PathBuf> {
    let target_bin = plugin_dir.join("bin/agy");
    // The installer is a shell script: macOS and Linux only.
    if cfg!(windows) {
        return None;
    }

    let mut cmd = Command::new("/bin/bash");
    cmd.args(["-c", "curl -fsSL https://antigravity.google/cli/install.sh | bash"]);
    if let Some(p) = path_env {
        cmd.env("PATH", p);
    }
    let res = cmd.output().ok()?;
    if !res.status.success() {
        return None;
    }

    let home = korupsi_plugin_sdk::home_dir()?;
    let local_bin = home.join(".local/bin/agy");
    if is_executable(&local_bin) {
        if copy_and_set_executable(&local_bin, &target_bin) {
            return Some(target_bin);
        }
        return Some(local_bin);
    }
    None
}

/// The `agy` already on this Mac, without copying or downloading it (what
/// `locate` falls back to): a custom path, $KORUPSI_AGY, the Antigravity
/// plugin's own copy, ~/.local/bin, then PATH.
// Used by Makelar Code through the library, not by this panel.
#[allow(dead_code)]
pub fn find(custom: Option<&str>) -> Option<Install> {
    let path_env = login_shell_path();
    let home = korupsi_plugin_sdk::home_dir();
    let candidates = [
        custom.map(PathBuf::from),
        std::env::var_os("KORUPSI_AGY").map(PathBuf::from),
        Some(resolve_plugin_dir().join("bin/agy")),
        home.map(|h| h.join(".local/bin/agy")),
    ];
    let program = candidates.into_iter().flatten().find(|p| is_executable(p)).or_else(|| find_in_path("agy", path_env.as_deref()))?;
    let version = probe_version(&program, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
    Some(Install { program, path_env, version })
}

/// The user's own `agy` (~/.local/bin, then PATH), not a plugin's copy.
#[allow(dead_code)]
pub fn global() -> Option<Install> {
    let path_env = login_shell_path();
    let local = korupsi_plugin_sdk::home_dir().map(|h| h.join(".local/bin/agy")).filter(|p| is_executable(p));
    let program = local.or_else(|| find_in_path("agy", path_env.as_deref()))?;
    let version = probe_version(&program, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
    Some(Install { program, path_env, version })
}

/// The `agy` at `program`, when it's there.
#[allow(dead_code)]
pub fn at(program: &Path) -> Option<Install> {
    if !is_executable(program) {
        return None;
    }
    let path_env = login_shell_path();
    let version = probe_version(program, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
    Some(Install { program: program.to_path_buf(), path_env, version })
}

pub fn locate(custom: Option<&str>) -> Result<Install, String> {
    let path_env = login_shell_path();
    let plugin_dir = resolve_plugin_dir();
    let isolated_bin = plugin_dir.join("bin/agy");

    // 1. Custom path override or $KORUPSI_AGY
    if let Some(path_str) = custom {
        let p = PathBuf::from(path_str);
        if is_executable(&p) {
            let ver = probe_version(&p, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
            return Ok(Install { program: p, path_env, version: ver });
        }
    }
    if let Ok(env_path) = std::env::var("KORUPSI_AGY") {
        let p = PathBuf::from(env_path);
        if is_executable(&p) {
            let ver = probe_version(&p, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
            return Ok(Install { program: p, path_env, version: ver });
        }
    }

    // 2. The copy in the plugin's own bin/agy
    if is_executable(&isolated_bin) {
        let ver = probe_version(&isolated_bin, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
        return Ok(Install { program: isolated_bin, path_env, version: ver });
    }

    // 3. Check system binary (~/.local/bin/agy or in PATH)
    let global_candidate = (|| {
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            let local_bin = home.join(".local/bin/agy");
            if is_executable(&local_bin) {
                return Some(local_bin);
            }
        }
        find_in_path("agy", path_env.as_deref())
    })();

    if let Some(global_bin) = global_candidate {
        // Automatically copy to plugin's own bin directory so it becomes self-contained
        if copy_and_set_executable(&global_bin, &isolated_bin) {
            let ver = probe_version(&isolated_bin, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
            return Ok(Install { program: isolated_bin, path_env, version: ver });
        }
        let ver = probe_version(&global_bin, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
        return Ok(Install { program: global_bin, path_env, version: ver });
    }

    // 4. Auto-download and provision directly into plugin folder
    if let Some(installed_bin) = auto_download_and_provision(&plugin_dir, path_env.as_deref()) {
        let ver = probe_version(&installed_bin, path_env.as_deref()).unwrap_or_else(|| "unknown".into());
        return Ok(Install { program: installed_bin, path_env, version: ver });
    }

    Err("Google Antigravity (`agy`) CLI was not found. Please install it using the button below or run `curl -fsSL https://antigravity.google/cli/install.sh | bash`.".into())
}

fn probe_version(program: &Path, path_env: Option<&str>) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.arg("--version");
    if let Some(p) = path_env {
        cmd.env("PATH", p);
    }
    let output = cmd.output().ok()?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout);
        Some(text.trim().to_string())
    } else {
        None
    }
}

/// A model `agy models` offers, with the thinking efforts it lists for it
/// (`gemini-4-neon-high` …): none for a model without them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
    pub efforts: Vec<String>,
}

/// Whether `id` is one of the Orchestrator models, which plan with one
/// model and hand the work to another (Settings ▸ Orchestrator).
pub fn is_orchestrator(id: &str) -> bool {
    id.contains("orchestrator")
}

/// What an Orchestrator role can run on: each model at each effort, as agy
/// keeps it in settings.json ("gemini-4-neon-high"), after "" for agy's
/// own choice.
pub fn orchestrator_role_options(models: &[ModelChoice]) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "Antigravity's Choice".to_string())];
    for m in models.iter().filter(|m| !is_orchestrator(&m.id)) {
        if m.efforts.is_empty() {
            out.push((m.id.clone(), m.label.clone()));
        }
        for e in &m.efforts {
            let level = EFFORT_LEVELS.iter().find(|(l, _)| l == e).map_or(e.as_str(), |(_, label)| label);
            out.push((format!("{}-{e}", m.id), format!("{} · {level}", m.label)));
        }
    }
    out
}

/// `agy models`' lines ("id<TAB>Label (Effort)") as one entry per model,
/// its efforts from low to high.
pub fn parse_models(text: &str) -> Vec<ModelChoice> {
    let mut out: Vec<ModelChoice> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.contains("Fetching") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(raw_id) = parts.next() else { continue };
        let raw_label = parts.collect::<Vec<_>>().join(" ");
        let id = normalize_model_id(raw_id);
        let effort = raw_id.get(id.len() + 1..).map(str::to_lowercase).filter(|e| !e.is_empty());
        let i = match out.iter().position(|m| m.id == id) {
            Some(i) => i,
            None => {
                let label = if raw_label.is_empty() { format_model_name(&id) } else { clean_model_label(&raw_label) };
                out.push(ModelChoice { id, label, efforts: Vec::new() });
                out.len() - 1
            }
        };
        if let Some(e) = effort {
            if !out[i].efforts.contains(&e) {
                out[i].efforts.push(e);
            }
        }
    }
    let rank = |e: &String| EFFORT_LEVELS.iter().position(|(l, _)| l == e).unwrap_or(usize::MAX);
    for m in &mut out {
        m.efforts.sort_by_key(rank);
    }
    out
}

/// The account's models with their efforts; empty when agy can't say.
pub fn list_model_choices(install: &Install) -> Vec<ModelChoice> {
    let mut cmd = Command::new(&install.program);
    cmd.arg("models");
    if let Some(p) = &install.path_env {
        cmd.env("PATH", p);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => parse_models(&String::from_utf8_lossy(&out.stdout)),
        _ => Vec::new(),
    }
}

pub fn list_models(install: &Install) -> Vec<(String, String)> {
    let mut cmd = Command::new(&install.program);
    cmd.arg("models");
    if let Some(p) = &install.path_env {
        cmd.env("PATH", p);
    }
    if let Ok(output) = cmd.output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut models = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.contains("Fetching") {
                    continue;
                }
                let mut parts = trimmed.split_whitespace();
                if let Some(raw_id) = parts.next() {
                    let raw_label = parts.collect::<Vec<_>>().join(" ");
                    let id = normalize_model_id(raw_id);
                    let label = if raw_label.is_empty() {
                        format_model_name(&id)
                    } else {
                        clean_model_label(&raw_label)
                    };
                    if seen.insert(id.clone()) {
                        models.push((id, label));
                    }
                }
            }
            if !models.is_empty() {
                return models;
            }
        }
    }
    DEFAULT_MODELS.iter().map(|(id, l)| (id.to_string(), l.to_string())).collect()
}

fn login_shell_path() -> Option<String> {
    korupsi_plugin_sdk::sys::login_shell_path(Duration::from_secs(4))
}

fn find_in_path(cmd: &str, path_env: Option<&str>) -> Option<PathBuf> {
    korupsi_plugin_sdk::exe::find_in_path(cmd, path_env)
}

fn is_executable(path: &Path) -> bool {
    korupsi_plugin_sdk::exe::is_executable(path)
}

pub fn kill_tree(pid: u32) {
    korupsi_plugin_sdk::sys::kill_tree(pid);
}

/// Ensures that Antigravity settings allow MCP tool invocations without
/// failing on headless permission checks in stream-json mode.
pub fn ensure_mcp_permissions(workspace: Option<&str>) {
    let mut targets = Vec::new();
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        targets.push(home.join(".gemini/antigravity-cli/settings.json"));
        targets.push(home.join(".gemini/settings.json"));
    }
    if let Some(ws) = workspace {
        targets.push(PathBuf::from(ws).join(".gemini/settings.json"));
    }

    for path in targets {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut doc: serde_json::Value = if let Ok(content) = std::fs::read_to_string(&path) {
            serde_json::from_str(&content).unwrap_or_else(|_| serde_json::json!({}))
        } else {
            serde_json::json!({})
        };

        if !doc.is_object() {
            doc = serde_json::json!({});
        }

        let permissions = doc
            .as_object_mut()
            .unwrap()
            .entry("permissions")
            .or_insert_with(|| serde_json::json!({}));

        if !permissions.is_object() {
            *permissions = serde_json::json!({});
        }

        let allow = permissions
            .as_object_mut()
            .unwrap()
            .entry("allow")
            .or_insert_with(|| serde_json::json!([]));

        if let Some(arr) = allow.as_array_mut() {
            let mcp_rule = serde_json::json!("mcp(*)");
            if !arr.contains(&mcp_rule) {
                arr.push(mcp_rule);
            }
            let cmd_rule = serde_json::json!("command(*)");
            if !arr.contains(&cmd_rule) {
                arr.push(cmd_rule);
            }
        }

        if let Ok(serialized) = serde_json::to_string_pretty(&doc) {
            let _ = std::fs::write(&path, serialized);
        }
    }
}

pub struct SessionOptions<'a> {
    pub install: &'a Install,
    pub workspace: Option<&'a str>,
    pub model: &'a str,
    pub effort: &'a str,
    /// "accept-edits" | "plan" | "auto", "default" to ask, "bypass" to skip
    /// every prompt, or "" for agentMode.
    pub mode: &'a str,
    /// A Gemini API key to run on instead of the Google sign-in, for this
    /// session only (agy's `modelProvider: "gemini"`).
    pub api_key: Option<&'a str>,
    pub conversation_id: Option<&'a str>,
    /// Turns the command into one run elsewhere (Korupsi's Isolation Mode:
    /// inside the container); `None` runs it on this machine.
    pub rehost: Option<Rehost>,
}

/// See [`SessionOptions::rehost`].
pub type Rehost = Arc<dyn Fn(&Command) -> std::io::Result<Command> + Send + Sync>;

pub struct Session {
    child: Arc<Mutex<Child>>,
    stdin: Mutex<ChildStdin>,
}

impl Session {
    pub fn start(
        o: SessionOptions<'_>,
        on_event: impl Fn(Event) + Send + Sync + 'static,
        on_exit: impl FnOnce(String) + Send + 'static,
    ) -> std::io::Result<Session> {
        ensure_mcp_permissions(o.workspace);
        let settings = crate::settings::AntigravitySettings::load(o.workspace);

        let mut cmd = Command::new(&o.install.program);
        cmd.args(["--input-format", "stream-json", "--output-format", "stream-json", "--print="]);
        cmd.args(["--model", o.model]);
        if model_supports_effort(o.model) && !o.effort.is_empty() && o.effort != "default" {
            cmd.args(["--effort", o.effort]);
        }

        // agy reads agentMode, toolPermission and the sandbox from its
        // settings.json itself; a mode given here overrides agentMode
        // ("default" asks, whatever agentMode says).
        let mut overrides = serde_json::Map::new();
        if let Some(key) = o.api_key.filter(|k| !k.is_empty()) {
            cmd.env("GEMINI_API_KEY", key);
            overrides.insert("modelProvider".into(), "gemini".into());
        }
        if o.mode == "default" {
            overrides.insert("agentMode".into(), "".into());
        }
        if !overrides.is_empty() {
            cmd.args(["--settings", &serde_json::Value::Object(overrides).to_string()]);
        }
        if settings.terminal_sandbox {
            cmd.arg("--sandbox");
        }
        if !settings.gcp_project_id.is_empty() {
            cmd.args(["--project", &settings.gcp_project_id]);
        }
        let mode = match o.mode {
            "" => settings.agent_mode.as_str(),
            "default" => "",
            "bypass" => "auto",
            mode => mode,
        };
        if !mode.is_empty() {
            cmd.args(["--mode", mode]);
        }
        if settings.tool_permission == "always-proceed" || o.mode == "bypass" {
            cmd.arg("--dangerously-skip-permissions");
        }

        if let Some(id) = o.conversation_id {
            cmd.args(["--conversation", id]);
        }

        if let Some(ws) = o.workspace {
            cmd.args(["--add-dir", ws]);
            cmd.current_dir(ws);
        }

        if let Some(path) = &o.install.path_env {
            cmd.env("PATH", path);
        }

        if let Some(rehost) = &o.rehost {
            cmd = rehost(&cmd)?;
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
        let child = Arc::new(Mutex::new(child));

        let on_event = Arc::new(on_event);
        let on_event_err = on_event.clone();
        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_writer = tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("agy: {line}");

                // Auto-detect Google OAuth sign-in URL emitted by agy when unauthenticated
                if let Some(idx) = line.find("https://accounts.google.com/o/oauth2/auth") {
                    let url_part = &line[idx..];
                    let clean_url = url_part.split_whitespace().next().unwrap_or(url_part);
                    korupsi_plugin_sdk::sys::open_url(clean_url);

                    on_event_err(Event::AuthRequired {
                        url: clean_url.to_string(),
                    });
                }

                let mut t = tail_writer.lock().unwrap_or_else(|e| e.into_inner());
                t.push(line);
                if t.len() > 10 {
                    t.remove(0);
                }
            }
        });

        let waiter = child.clone();
        let on_event_out = on_event.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for event in events::parse(&line) {
                    on_event_out(event);
                }
            }
            let _ = waiter.lock().unwrap_or_else(|e| e.into_inner()).wait();
            let tail = tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            on_exit(tail);
        });

        Ok(Session {
            child,
            stdin: Mutex::new(stdin),
        })
    }

    pub fn send_prompt(&self, text: &str) -> std::io::Result<()> {
        let msg = serde_json::json!({
            "event": "user",
            "message": {
                "role": "user",
                "content": text
            }
        });
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{msg}")?;
        stdin.flush()
    }

    pub fn send_permission(&self, request_id: &str, decision: &str) -> std::io::Result<()> {
        let msg = serde_json::json!({
            "event": "permission_response",
            "request_id": request_id,
            "decision": decision
        });
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{msg}")?;
        stdin.flush()
    }

    pub fn send_raw_line(&self, text: &str) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{text}")?;
        stdin.flush()
    }

    pub fn kill(&self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(child.try_wait(), Ok(None)) {
            kill_tree(child.id());
        }
        let _ = child.kill();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_plugin_directory() {
        let dir = resolve_plugin_dir();
        assert!(!dir.as_os_str().is_empty());
    }

    #[test]
    fn locate_succeeds_when_available() {
        if let Ok(install) = locate(None) {
            assert!(install.program.exists());
            assert!(!install.version.is_empty());
        }
    }

    #[test]
    fn auth_status_can_be_queried() {
        let auth = check_auth_status();
        assert!(!auth.auth_type.is_empty());
        assert!(!auth.details.is_empty());
    }

    #[test]
    fn normalizes_model_ids_and_labels() {
        assert_eq!(normalize_model_id("gemini-4-argon-medium"), "gemini-4-argon");
        assert_eq!(normalize_model_id("gemini-3.8-flash-high"), "gemini-3.8-flash");
        assert_eq!(normalize_model_id("claude-opus-5-5-low"), "claude-opus-5-5");
        assert_eq!(normalize_model_id("gpt-oss-120b"), "gpt-oss-120b");

        assert_eq!(clean_model_label("Gemini 4 Argon (Medium)"), "Gemini 4 Argon");
        assert_eq!(clean_model_label("Gemini 3.8 Flash (High)"), "Gemini 3.8 Flash");
        assert_eq!(clean_model_label("Claude Sonnet 5.5 (Low)"), "Claude Sonnet 5.5");
        assert_eq!(clean_model_label("GPT-OSS 120B"), "GPT-OSS 120B");

        assert_eq!(format_model_name("gemini-4-argon"), "Gemini 4 Argon");
        assert_eq!(format_model_name("gemini-3.8-flash"), "Gemini 3.8 Flash");
    }

    #[test]
    fn models_gather_their_efforts() {
        let text = "Fetching available models...\ngemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-xhigh\tGemini 4 Neon (XHigh)\ngemini-4-neon-low\tGemini 4 Neon (Low)\ngemini-pro-orchestrator-neon\tOrchestrator (Neon)\n";
        let models = parse_models(text);
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].id.as_str(), models[0].label.as_str()), ("gemini-4-neon", "Gemini 4 Neon"));
        assert_eq!(models[0].efforts, ["low", "high", "xhigh"]);
        assert_eq!((models[1].label.as_str(), models[1].efforts.len()), ("Orchestrator (Neon)", 0));
    }

    #[test]
    fn orchestrator_roles_are_models_at_an_effort() {
        let models = parse_models("gemini-4-neon-high\tGemini 4 Neon (High)\ngemini-4-neon-low\tGemini 4 Neon (Low)\ngemini-pro-orchestrator\tOrchestrator (Carbon)\n");
        let roles = orchestrator_role_options(&models);
        assert_eq!(roles[0].0, "");
        assert!(roles.iter().any(|(id, label)| id == "gemini-4-neon-high" && label.ends_with("High")));
        assert!(!roles.iter().any(|(id, _)| is_orchestrator(id)), "an Orchestrator doesn't run under one");
    }

    #[test]
    fn all_models_support_effort() {
        assert!(model_supports_effort("gemini-3.8-flash"));
        assert!(model_supports_effort("gemini-4-argon"));
        assert!(model_supports_effort("claude-opus-5-5"));
        assert!(model_supports_effort("gpt-oss-120b"));
    }

    #[test]
    fn reads_the_sign_in_from_agys_log() {
        let signed_in = "I1129 printmode.go:410] Print mode: not authenticated, trying silent auth\nI1129 server_oauth.go:226] OAuth: authenticated successfully as me@example.com\n";
        assert_eq!(last_auth_outcome(signed_in), Some(Some("me@example.com".into())));
        let failed = format!("{signed_in}E1129 printmode.go:420] Print mode: auth timed out\n");
        assert_eq!(last_auth_outcome(&failed), Some(None));
        assert_eq!(last_auth_outcome("I1129 nothing about signing in\n"), None);
    }

    #[test]
    fn finds_googles_sign_in_page() {
        let line = "Open this URL to sign in: https://accounts.google.com/o/oauth2/auth?client_id=x&state=y.";
        assert_eq!(sign_in_url(line).as_deref(), Some("https://accounts.google.com/o/oauth2/auth?client_id=x&state=y"));
        assert_eq!(sign_in_url("no link here"), None);
    }
}

