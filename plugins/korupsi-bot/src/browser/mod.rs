//! "My Chrome": bots act in the person's own running Chrome, signed in as
//! them, through Chrome's remote debugging (chrome://inspect/#remote-debugging).
//! Each bot can be pinned to one of Chrome's profiles.

pub mod builtin;
pub mod cdp;
pub mod evidence;
pub mod session;

pub use builtin::{builtin_profile_key_and_dir, is_builtin_profile, BUILTIN_PROFILE, BUILTIN_SHARED_PREFIX};

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

/// One Chrome install's user-data folder (where `Local State` lives).
#[derive(Debug, Clone)]
pub struct ChromeInstall {
    pub label: &'static str,
    pub dir: PathBuf,
    /// The app `open -a` starts on macOS.
    pub app: &'static str,
    /// Its program's names on Windows (under Program Files) and Linux (on PATH).
    programs: &'static [&'static str],
}

impl ChromeInstall {
    /// The browser's program on Windows and Linux; handing it
    /// `--profile-directory` makes the running browser open a tab there.
    pub fn executable(&self) -> Option<PathBuf> {
        if cfg!(windows) {
            let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
            return roots
                .iter()
                .filter_map(std::env::var_os)
                .flat_map(|root| self.programs.iter().map(move |p| PathBuf::from(&root).join(p)))
                .find(|p| p.is_file());
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).flat_map(|d| self.programs.iter().map(move |p| d.join(p))).find(|p| p.is_file())
    }
}

/// One of a Chrome install's profiles, as `Local State` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromeProfile {
    /// Folder name: `Default`, `Profile 5`, …
    pub dir: String,
    /// The name the person gave it in Chrome.
    pub name: String,
    /// The signed-in Google account, when there is one.
    pub email: String,
}

/// The user-data folders of the Chromium browsers this OS keeps in the usual places.
pub fn installs() -> Vec<ChromeInstall> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    // (label, macOS app, Windows program, Linux programs, data dir under macOS / Windows / Linux bases)
    #[allow(clippy::type_complexity)]
    let known: [(&str, &str, &[&str], [&str; 3]); 6] = [
        ("Google Chrome", "Google Chrome", &["Google/Chrome/Application/chrome.exe", "google-chrome", "google-chrome-stable"], ["Google/Chrome", "Google/Chrome/User Data", "google-chrome"]),
        ("Chrome Beta", "Google Chrome Beta", &["Google/Chrome Beta/Application/chrome.exe", "google-chrome-beta"], ["Google/Chrome Beta", "Google/Chrome Beta/User Data", "google-chrome-beta"]),
        ("Chrome Canary", "Google Chrome Canary", &["Google/Chrome SxS/Application/chrome.exe"], ["Google/Chrome Canary", "Google/Chrome SxS/User Data", "google-chrome-canary"]),
        ("Chromium", "Chromium", &["Chromium/Application/chrome.exe", "chromium", "chromium-browser"], ["Chromium", "Chromium/User Data", "chromium"]),
        ("Microsoft Edge", "Microsoft Edge", &["Microsoft/Edge/Application/msedge.exe", "microsoft-edge", "microsoft-edge-stable"], ["Microsoft Edge", "Microsoft/Edge/User Data", "microsoft-edge"]),
        ("Brave", "Brave Browser", &["BraveSoftware/Brave-Browser/Application/brave.exe", "brave-browser", "brave"], ["BraveSoftware/Brave-Browser", "BraveSoftware/Brave-Browser/User Data", "BraveSoftware/Brave-Browser"]),
    ];
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Local"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"))
    };
    let os = if cfg!(target_os = "macos") { 0 } else if cfg!(windows) { 1 } else { 2 };
    known
        .into_iter()
        .map(|(label, app, programs, dirs)| ChromeInstall { label, dir: base.join(dirs[os]), app, programs })
        .filter(|i| i.dir.join("Local State").is_file())
        .collect()
}

/// The profiles in an install's `Local State`, in Chrome's own order.
pub fn profiles(install_dir: &Path) -> Vec<ChromeProfile> {
    let Ok(text) = std::fs::read_to_string(install_dir.join("Local State")) else { return Vec::new() };
    profiles_from_local_state(&text)
}

fn profiles_from_local_state(text: &str) -> Vec<ChromeProfile> {
    let Ok(state) = serde_json::from_str::<Value>(text) else { return Vec::new() };
    let Some(cache) = state["profile"]["info_cache"].as_object() else { return Vec::new() };
    let order: Vec<String> = state["profile"]["profiles_order"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let mut list: Vec<ChromeProfile> = cache
        .iter()
        .map(|(dir, info)| ChromeProfile {
            dir: dir.clone(),
            name: info["name"].as_str().unwrap_or(dir).to_string(),
            email: info["user_name"].as_str().unwrap_or_default().to_string(),
        })
        .collect();
    list.sort_by_key(|p| (order.iter().position(|o| *o == p.dir).unwrap_or(usize::MAX), p.dir.clone()));
    list
}

/// Where a running Chrome with remote debugging on listens: its
/// `DevToolsActivePort` file (port, then the browser's WebSocket path).
pub fn active_port(install_dir: &Path) -> Option<(u16, String)> {
    let text = std::fs::read_to_string(install_dir.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port = lines.next()?.trim().parse().ok()?;
    let path = lines.next().map(str::trim).filter(|p| p.starts_with('/')).unwrap_or("/devtools/browser").to_string();
    Some((port, path))
}

/// Why the person's own Chrome can't be used right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Chrome is closed, or open with remote debugging off.
    NoChrome,
    /// Chrome is there but didn't let us in: likely waiting on Allow.
    Unreachable,
    /// The bot's Chrome profile is gone.
    NoProfile,
}

/// The tool result a bot gets for `problem`.
pub fn guidance(problem: Problem, browser: &str, profile: &str) -> String {
    let stay = " Wait for them; don't try a different browser or another route to the page.";
    match problem {
        Problem::NoChrome => format!(
            "Can't reach {browser}: it is closed or remote debugging is off. Ask the person, briefly, to start {browser}, switch on remote debugging at chrome://inspect/#remote-debugging and then click Allow when Chrome asks.{stay}"
        ),
        Problem::Unreachable => format!(
            "{browser} is running but refused the connection, probably because its Allow prompt hasn't been answered. Ask the person, briefly, to look at {browser}.{stay}"
        ),
        Problem::NoProfile => format!(
            "The Chrome profile `{profile}` no longer exists on this computer. Ask the person, briefly, to choose a different one under this bot's Profile → Access.{stay}"
        ),
    }
}

/// How long the handshake waits on Chrome (and on the person's Allow).
const HANDSHAKE: Duration = Duration::from_secs(20);

/// Connects to the install's running Chrome.
pub fn connect(install: &ChromeInstall) -> Result<cdp::Cdp, Problem> {
    let (port, path) = active_port(&install.dir).ok_or(Problem::NoChrome)?;
    cdp::Cdp::connect(port, &path, HANDSHAKE).map_err(|e| match e {
        cdp::ConnectError::NotListening(_) => Problem::NoChrome,
        cdp::ConnectError::NoAnswer(_) => Problem::Unreachable,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_come_from_local_state_in_chromes_order() {
        let text = r#"{"profile":{"profiles_order":["Profile 5","Default"],"info_cache":{
            "Default":{"name":"Person 1","user_name":""},
            "Profile 5":{"name":"Work","user_name":"me@work.com"},
            "Profile 9":{"name":"Old"}}}}"#;
        let list = profiles_from_local_state(text);
        let dirs: Vec<&str> = list.iter().map(|p| p.dir.as_str()).collect();
        assert_eq!(dirs, ["Profile 5", "Default", "Profile 9"]);
        assert_eq!(list[0].name, "Work");
        assert_eq!(list[0].email, "me@work.com");
    }

    #[test]
    fn a_bot_is_told_what_to_say_and_not_to_go_around_chrome() {
        for p in [Problem::NoChrome, Problem::Unreachable, Problem::NoProfile] {
            let text = guidance(p, "Google Chrome", "Profile 10");
            assert!(text.contains("Ask the person, briefly"), "{text}");
            assert!(text.contains("don't try a different browser"), "{text}");
        }
        assert!(guidance(Problem::NoChrome, "Google Chrome", "").contains("chrome://inspect/#remote-debugging"));
        assert!(guidance(Problem::Unreachable, "Google Chrome", "").contains("Allow"));
        assert!(guidance(Problem::NoProfile, "Chrome", "Profile 10").contains("`Profile 10`"));
        // A Chrome that isn't sharing itself is NoChrome before any connection.
        let dir = std::env::temp_dir().join(format!("kbot-nochrome-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let install = ChromeInstall { label: "Google Chrome", dir: dir.clone(), app: "Google Chrome", programs: &[] };
        assert_eq!(connect(&install).err(), Some(Problem::NoChrome));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_active_port_file_gives_port_and_path() {
        let dir = std::env::temp_dir().join(format!("kbot-devtools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DevToolsActivePort"), "9222\n/devtools/browser/abc").unwrap();
        assert_eq!(active_port(&dir), Some((9222, "/devtools/browser/abc".into())));
        let _ = std::fs::remove_dir_all(dir);
    }
}

