//! A project's actions: commands kept in the repository, in
//! `.korupsi/actions.json`:
//!
//! ```json
//! { "scripts": [
//!     { "name": "Install", "command": "pnpm install", "runOnWorktreeCreate": true },
//!     { "name": "Dev server", "command": "pnpm dev", "icon": "play",
//!       "stopOnSettle": true, "previewUrl": "http://localhost:3000" },
//!     { "name": "Clean up", "command": "docker compose down", "runOnSettle": true }
//! ] }
//! ```
//!
//! Those with `runOnWorktreeCreate` run in a new worktree once it's made
//! (its setup: dependencies, `.env`, a build); every one is in Vibe's chat
//! menu under Actions, run in a terminal in the chat's folder, except those
//! with `stopOnSettle` or `previewUrl`: Korupsi runs those itself, so
//! settling the chat can stop them. `runOnSettle` ones run (in the
//! background) when a chat in that folder is settled.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Where a project keeps its actions.
pub const FILE: &str = ".korupsi/actions.json";

/// How long a setup script may run before it's stopped.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub name: String,
    pub command: String,
    /// SF Symbol for the menu ("" = none).
    pub icon: String,
    /// Run in a worktree when it's made.
    pub on_worktree_create: bool,
    /// Kept running by Korupsi, stopped when the chat is settled.
    pub stop_on_settle: bool,
    /// Run when a chat in the folder is settled.
    pub run_on_settle: bool,
    /// What to open once it runs (a dev server's page).
    pub preview_url: Option<String>,
    /// Opens `preview_url` in the app's browser panel as it starts,
    /// not just a link in the notice.
    pub auto_open_preview: bool,
    /// With `on_worktree_create`: the agent waits for it to finish;
    /// by default it starts at once.
    pub wait: bool,
    /// Its key, 1–9: ⌘⌥ and the digit runs it (`"key": "3"`, or
    /// `"keybinding": "mod+3"`).
    pub key: Option<u8>,
}

impl Script {
    /// Run by Korupsi rather than in a terminal.
    pub fn managed(&self) -> bool {
        self.stop_on_settle || self.preview_url.is_some()
    }
}

/// The actions of the project at `root` ([`FILE`]); none when it has none.
pub fn load(root: &Path) -> Vec<Script> {
    std::fs::read_to_string(root.join(FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| parse(&v))
        .unwrap_or_default()
}

pub fn parse(v: &Value) -> Vec<Script> {
    v["scripts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let command = s["command"].as_str().map(str::trim).filter(|c| !c.is_empty())?.to_owned();
            let name = s["name"].as_str().map(str::trim).filter(|n| !n.is_empty()).map_or_else(|| command.clone(), str::to_owned);
            Some(Script {
                name,
                command,
                icon: s["icon"].as_str().unwrap_or_default().to_owned(),
                on_worktree_create: s["runOnWorktreeCreate"].as_bool().unwrap_or(false),
                stop_on_settle: s["stopOnSettle"].as_bool().unwrap_or(false),
                run_on_settle: s["runOnSettle"].as_bool().unwrap_or(false),
                preview_url: s["previewUrl"].as_str().map(str::trim).filter(|u| u.starts_with("http://") || u.starts_with("https://")).map(str::to_owned),
                auto_open_preview: s["autoOpenPreview"].as_bool().unwrap_or(false),
                wait: s["async"].as_bool() == Some(false),
                key: s["key"].as_str().or_else(|| s["keybinding"].as_str()).and_then(|k| k.chars().last()).and_then(|c| c.to_digit(10)).filter(|d| (1..=9).contains(d)).map(|d| d as u8),
            })
        })
        .collect()
}

/// Shows `url` in the app's browser panel (`korupsi://browse/…`),
/// a moment after its dev server starts.
pub fn open_preview(url: &str) {
    let link = format!("korupsi://browse/{url}");
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        let opener = if cfg!(target_os = "macos") { "open" } else if cfg!(windows) { "explorer" } else { "xdg-open" };
        let _ = Command::new(opener).arg(&link).stdin(Stdio::null()).spawn();
    });
}

/// A menu title for an action: its icon (an SF Symbol name)
/// as a glyph any platform draws, then its name.
pub fn title(s: &Script) -> String {
    let glyph = match s.icon.split('.').next().unwrap_or_default() {
        "play" => "▶",
        "stop" => "■",
        "hammer" | "wrench" => "🔨",
        "testtube" | "checkmark" => "✓",
        "trash" => "🗑",
        "arrow" => "↻",
        "terminal" => "›_",
        "globe" | "safari" => "🌐",
        "shippingbox" | "cube" => "📦",
        "" => "",
        _ => "•",
    };
    if glyph.is_empty() { s.name.clone() } else { format!("{glyph}  {}", s.name) }
}

/// Which action each of ⌘⌥1…9 runs (its index, or -1): actions with a key
/// take theirs, the others the free digits in order.
pub fn keys(scripts: &[Script]) -> [i32; 9] {
    let mut out = [-1i32; 9];
    for (i, s) in scripts.iter().enumerate() {
        if let Some(k) = s.key {
            if out[k as usize - 1] < 0 {
                out[k as usize - 1] = i as i32;
            }
        }
    }
    for (i, s) in scripts.iter().enumerate() {
        if s.key.is_some() && out.contains(&(i as i32)) {
            continue;
        }
        if let Some(free) = out.iter().position(|x| *x < 0) {
            out[free] = i as i32;
        }
    }
    out
}

/// The project folder a chat's actions come from: the repository's root
/// (a worktree's own checkout has the same files).
pub fn root_of(dir: &Path) -> std::path::PathBuf {
    Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| dir.to_path_buf())
}

/// One setup script's outcome: its name, and Ok(last lines of output) or
/// Err(why it failed, with them).
pub type Outcome = (String, Result<String, String>);

/// Runs the setup scripts of `scripts` in worktree `dir`, one after the
/// other (an install before a build), each with `KORUPSI_WORKTREE_PATH`
/// and `KORUPSI_PROJECT_ROOT` set. Blocks: call it off the message thread.
pub fn run_setup(scripts: &[Script], project_root: &Path, dir: &Path) -> Vec<Outcome> {
    scripts.iter().filter(|s| s.on_worktree_create).map(|s| (s.name.clone(), run(&s.command, project_root, dir))).collect()
}

/// The settle scripts of `scripts`, run in `dir` one after the other.
pub fn run_settle(scripts: &[Script], project_root: &Path, dir: &Path) -> Vec<Outcome> {
    scripts.iter().filter(|s| s.run_on_settle).map(|s| (s.name.clone(), run(&s.command, project_root, dir))).collect()
}

/// An action Korupsi keeps running (`stopOnSettle` / `previewUrl`).
struct Running {
    dir: std::path::PathBuf,
    name: String,
    child: std::process::Child,
}

fn running() -> &'static std::sync::Mutex<Vec<Running>> {
    static RUNNING: std::sync::OnceLock<std::sync::Mutex<Vec<Running>>> = std::sync::OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// Starts `script` in `dir`, kept by Korupsi; its output goes to the
/// returned log file. One of a name per folder: a second start restarts it.
pub fn start_managed(script: &Script, project_root: &Path, dir: &Path) -> Result<std::path::PathBuf, String> {
    stop_named(dir, &script.name);
    let log_path = std::env::temp_dir().join(format!("korupsi-action-{}-{}.log", std::process::id(), crate::events::new_uuid()));
    let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;
    let err_log = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = shell(&script.command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: stopping it stops what it started too.
        cmd.process_group(0);
    }
    let child = cmd
        .current_dir(dir)
        .env("KORUPSI_WORKTREE_PATH", dir)
        .env("KORUPSI_PROJECT_ROOT", project_root)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err_log)
        .spawn()
        .map_err(|e| e.to_string())?;
    crate::lock(running()).push(Running { dir: dir.to_path_buf(), name: script.name.clone(), child });
    Ok(log_path)
}

fn kill(mut r: Running) {
    #[cfg(unix)]
    {
        // The group's id is the leader's pid.
        let _ = Command::new("kill").args(["-TERM", &format!("-{}", r.child.id())]).status();
    }
    let _ = r.child.kill();
    let _ = r.child.wait();
}

fn stop_named(dir: &Path, name: &str) {
    let found: Vec<Running> = {
        let mut list = crate::lock(running());
        let (stop, keep): (Vec<Running>, Vec<Running>) = list.drain(..).partition(|r| r.dir == dir && r.name == name);
        *list = keep;
        stop
    };
    found.into_iter().for_each(kill);
}

/// Stops the actions Korupsi runs in `dir` that stop on settle; their names.
pub fn stop_for(dir: &Path, scripts: &[Script]) -> Vec<String> {
    let stops = |r: &Running| r.dir == dir && scripts.iter().any(|s| s.name == r.name && s.stop_on_settle);
    let found: Vec<Running> = {
        let mut list = crate::lock(running());
        let (stop, keep): (Vec<Running>, Vec<Running>) = list.drain(..).partition(|r| stops(r));
        *list = keep;
        stop
    };
    let names = found.iter().map(|r| r.name.clone()).collect();
    found.into_iter().for_each(kill);
    names
}

/// Whether action `name` runs (kept by Korupsi) in `dir`.
#[cfg(test)]
pub fn is_running(dir: &Path, name: &str) -> bool {
    crate::lock(running()).iter_mut().any(|r| r.dir == dir && r.name == name && matches!(r.child.try_wait(), Ok(None)))
}

fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

fn run(command: &str, project_root: &Path, dir: &Path) -> Result<String, String> {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    };
    let out_path = std::env::temp_dir().join(format!("korupsi-setup-{}-{}.log", std::process::id(), crate::events::new_uuid()));
    let log = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
    let err_log = log.try_clone().map_err(|e| e.to_string())?;
    let mut child = cmd
        .current_dir(dir)
        .env("KORUPSI_WORKTREE_PATH", dir)
        .env("KORUPSI_PROJECT_ROOT", project_root)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err_log)
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if started.elapsed() > SETUP_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("stopped after {} minutes", SETUP_TIMEOUT.as_secs() / 60));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(250)),
            Err(e) => break Err(e.to_string()),
        }
    };
    let output = std::fs::read_to_string(&out_path).unwrap_or_default();
    let _ = std::fs::remove_file(&out_path);
    let tail = tail(&output, 8);
    match status {
        Ok(s) if s.success() => Ok(tail),
        Ok(s) => Err(format!("exit {}{}", s.code().map_or_else(|| "by signal".to_owned(), |c| c.to_string()), if tail.is_empty() { String::new() } else { format!("\n{tail}") })),
        Err(e) => Err(e),
    }
}

/// The last `n` non-empty lines of `text`.
fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The notice a finished setup leaves in the chat.
pub fn summary(outcomes: &[Outcome]) -> (String, bool) {
    let failed = outcomes.iter().any(|(_, r)| r.is_err());
    let mut text = String::from(if failed { "Worktree setup failed:" } else { "Worktree set up:" });
    for (name, result) in outcomes {
        match result {
            Ok(_) => text.push_str(&format!("\n✓ {name}")),
            Err(e) => text.push_str(&format!("\n✗ {name}: {e}")),
        }
    }
    (text, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_get_icons_and_keys() {
        let scripts = parse(&serde_json::json!({ "scripts": [
            { "name": "Dev", "command": "a", "icon": "play.fill" },
            { "name": "Test", "command": "b", "keybinding": "mod+1" },
            { "name": "Lint", "command": "c" }
        ] }));
        assert_eq!(title(&scripts[0]), "▶  Dev");
        assert_eq!(title(&scripts[2]), "Lint");
        assert_eq!(&keys(&scripts)[..4], &[1, 0, 2, -1], "Test keeps 1, the others fill in");
    }

    #[test]
    #[cfg(unix)]
    fn settling_stops_and_runs_actions() {
        let v = serde_json::json!({ "scripts": [
            { "name": "dev", "command": "sleep 30", "stopOnSettle": true, "previewUrl": "http://localhost:3000" },
            { "name": "keep", "command": "sleep 30", "previewUrl": "http://localhost:4000" },
            { "name": "clean", "command": "echo cleaned > settled.txt", "runOnSettle": true },
            { "name": "bad", "command": "x", "previewUrl": "ftp://no" }
        ] });
        let scripts = parse(&v);
        assert!(scripts[0].managed() && scripts[1].managed() && !scripts[2].managed() && !scripts[3].managed());
        let dir = std::env::temp_dir().join(format!("korupsi-settle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        start_managed(&scripts[0], &dir, &dir).unwrap();
        start_managed(&scripts[1], &dir, &dir).unwrap();
        assert!(is_running(&dir, "dev") && is_running(&dir, "keep"));
        assert_eq!(stop_for(&dir, &scripts), ["dev"]);
        assert!(!is_running(&dir, "dev") && is_running(&dir, "keep"), "only stopOnSettle ones stop");
        let ran = run_settle(&scripts, &dir, &dir);
        assert_eq!(ran.len(), 1);
        assert_eq!(std::fs::read_to_string(dir.join("settled.txt")).unwrap().trim(), "cleaned");
        stop_named(&dir, "keep");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn scripts_are_read_with_their_setup_flag() {
        let v = serde_json::json!({ "scripts": [
            { "name": "Install", "command": "pnpm install", "runOnWorktreeCreate": true },
            { "command": "pnpm dev", "icon": "play" },
            { "name": "empty", "command": "  " },
        ] });
        let s = parse(&v);
        assert_eq!(s.len(), 2, "a script without a command is left out");
        assert!(s[0].on_worktree_create && s[0].name == "Install");
        assert_eq!((s[1].name.as_str(), s[1].icon.as_str(), s[1].on_worktree_create), ("pnpm dev", "play", false));
    }

    #[test]
    fn setup_runs_in_the_worktree_and_reports_failures() {
        let root = std::env::temp_dir().join(format!("korupsi-actions-{}", std::process::id()));
        let wt = root.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let scripts = parse(&serde_json::json!({ "scripts": [
            { "name": "mark", "command": "echo hi > made.txt && echo \"$KORUPSI_PROJECT_ROOT\"", "runOnWorktreeCreate": true },
            { "name": "dev", "command": "exit 0" },
            { "name": "broken", "command": "echo nope; exit 3", "runOnWorktreeCreate": true },
        ] }));
        let out = run_setup(&scripts, &root, &wt);
        assert_eq!(out.len(), 2, "only the setup scripts run");
        assert!(wt.join("made.txt").exists());
        assert_eq!(out[0].1.as_deref(), Ok(root.to_string_lossy().as_ref()));
        assert!(out[1].1.as_ref().unwrap_err().starts_with("exit 3\nnope"));
        let (text, failed) = summary(&out);
        assert!(failed && text.contains("✓ mark") && text.contains("✗ broken"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn async_false_and_auto_open_preview_are_read() {
        let v = serde_json::json!({ "scripts": [
            { "name": "Install", "command": "pnpm i", "runOnWorktreeCreate": true, "async": false },
            { "name": "Warm", "command": "make warm", "runOnWorktreeCreate": true },
            { "name": "Dev", "command": "pnpm dev", "previewUrl": "http://localhost:3000", "autoOpenPreview": true }
        ] });
        let s = parse(&v);
        assert!(s[0].wait && !s[1].wait, "async defaults to true");
        assert!(s[2].auto_open_preview && !s[0].auto_open_preview);
    }
}
