//! Built-in isolated browser (`omb-cdp` style): launches an installed Chrome /
//! Chromium binary in `--headless=new` mode with a dedicated `--user-data-dir`
//! per bot (`bots/<id>/browser-profile`), `--remote-debugging-port=0`,
//! `--disable-blink-features=AutomationControlled`, and `--use-mock-keychain`
//! (macOS) / `--password-store=basic` (Linux) so it never touches the user's
//! personal Chrome profile or OS Keychain.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::cdp::Cdp;

/// Sentinel value stored in `BotConfig::chrome_profile` when the bot uses its
/// own isolated built-in headless Chrome instead of a personal My Chrome profile.
pub const BUILTIN_PROFILE: &str = "builtin";

/// Prefix for reusable shared built-in browser profiles (`builtin:<profile_id>`).
pub const BUILTIN_SHARED_PREFIX: &str = "builtin:";

/// True when `profile` refers to either a bot's own built-in browser or a
/// shared named built-in browser profile.
pub fn is_builtin_profile(profile: &str) -> bool {
    profile == BUILTIN_PROFILE || profile.starts_with(BUILTIN_SHARED_PREFIX)
}

/// Resolves `(pool_key, user_data_dir)` for a built-in browser setting.
/// Two bots assigned to the same `builtin:<id>` share one Chrome process and
/// one `--user-data-dir` (`<store>/browser-profiles/<id>`) so logins/cookies
/// persist across all bots on that profile without profile-lock conflicts.
pub fn builtin_profile_key_and_dir(store_root: &Path, bot_id: &str, profile: &str) -> (String, PathBuf) {
    if let Some(pid) = profile.strip_prefix(BUILTIN_SHARED_PREFIX).filter(|p| !p.trim().is_empty()) {
        let safe = crate::store::sanitize_slug(pid);
        (format!("shared:{safe}"), store_root.join("browser-profiles").join(safe))
    } else {
        (format!("bot:{bot_id}"), store_root.join("bots").join(bot_id).join("browser-profile"))
    }
}

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Finds a Chromium-family executable on this machine for launching an isolated
/// bot browser. Respects `KORUPSI_BOT_CHROME_PATH` when set.
pub fn find_chrome_executable() -> Option<(String, PathBuf)> {
    if let Some(override_path) = std::env::var_os("KORUPSI_BOT_CHROME_PATH").map(PathBuf::from) {
        if override_path.is_file() {
            return Some(("Custom Chrome".into(), override_path));
        }
    }

    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let apps: [(&str, &str); 6] = [
            ("Google Chrome", "Google Chrome.app/Contents/MacOS/Google Chrome"),
            ("Google Chrome Beta", "Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta"),
            ("Google Chrome Canary", "Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary"),
            ("Chromium", "Chromium.app/Contents/MacOS/Chromium"),
            ("Brave Browser", "Brave Browser.app/Contents/MacOS/Brave Browser"),
            ("Microsoft Edge", "Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ];
        for (label, rel) in apps {
            for base in [PathBuf::from("/Applications"), home.join("Applications")] {
                let candidate = base.join(rel);
                if candidate.is_file() {
                    return Some((label.into(), candidate));
                }
            }
        }
        None
    }

    #[cfg(target_os = "windows")]
    {
        let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
        let bins: [(&str, &str); 5] = [
            ("Google Chrome", "Google/Chrome/Application/chrome.exe"),
            ("Google Chrome Beta", "Google/Chrome Beta/Application/chrome.exe"),
            ("Chromium", "Chromium/Application/chrome.exe"),
            ("Brave Browser", "BraveSoftware/Brave-Browser/Application/brave.exe"),
            ("Microsoft Edge", "Microsoft/Edge/Application/msedge.exe"),
        ];
        for (label, rel) in bins {
            for root_var in roots {
                if let Some(root) = std::env::var_os(root_var) {
                    let candidate = PathBuf::from(root).join(rel);
                    if candidate.is_file() {
                        return Some((label.into(), candidate));
                    }
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let path_var = std::env::var_os("PATH")?;
        let bins: [(&str, &str); 6] = [
            ("Google Chrome", "google-chrome"),
            ("Google Chrome", "google-chrome-stable"),
            ("Chromium", "chromium"),
            ("Chromium", "chromium-browser"),
            ("Brave Browser", "brave-browser"),
            ("Microsoft Edge", "microsoft-edge"),
        ];
        for (label, bin) in bins {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    return Some((label.into(), candidate));
                }
            }
        }
        None
    }
}

/// Builds the hardened Chrome launch flags for an isolated per-bot session
/// (ephemeral loopback CDP port, isolated profile, normal browser identity,
/// no OS Keychain prompts). When `headless` is false, Chrome opens a visible
/// window so the user can log in manually or watch the bot live while sharing
/// the exact same profile & cookies.
pub fn build_launch_args(user_data_dir: &Path, headless: bool) -> Vec<String> {
    let mut args = Vec::with_capacity(12);
    if headless {
        args.push("--headless=new".to_string());
    }
    args.extend([
        "--remote-debugging-port=0".to_string(),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "--disable-blink-features=AutomationControlled".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--window-size=1280,800".to_string(),
    ]);
    if cfg!(target_os = "macos") {
        args.push("--use-mock-keychain".to_string());
    } else if !cfg!(windows) {
        args.push("--password-store=basic".to_string());
    }
    args
}

/// Waits up to `timeout` for Chrome to write `DevToolsActivePort` inside
/// `user_data_dir`, returning `(port, ws_path)`.
pub fn wait_for_active_port(user_data_dir: &Path, timeout: Duration) -> Result<(u16, String), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(pair) = super::active_port(user_data_dir) {
            return Ok(pair);
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    Err("Built-in Chrome started but did not publish a DevTools debugging port in time.".into())
}

struct ManagedChrome {
    child: Child,
    port: u16,
    ws_path: String,
    user_data_dir: PathBuf,
    headless: bool,
}

impl ManagedChrome {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(self.user_data_dir.join("DevToolsActivePort"));
    }

    /// Asks Chrome to quit (so it writes its cookies and session to the
    /// profile), waiting a few seconds before killing it.
    fn shutdown(&mut self) {
        if self.is_alive() {
            if let Ok(mut cdp) = Cdp::connect(self.port, &self.ws_path, Duration::from_secs(2)) {
                let _ = cdp.call("Browser.close", serde_json::json!({}), None);
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.is_alive() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.kill();
    }
}

impl Drop for ManagedChrome {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Pool of isolated per-bot headless Chrome processes, lazily started on first
/// browser tool call and reaped cleanly when closed or dropped.
#[derive(Default)]
pub struct BuiltinPool {
    procs: Mutex<HashMap<String, ManagedChrome>>,
}

impl BuiltinPool {
    /// Connects a fresh CDP client to `bot_id`'s isolated built-in Chrome,
    /// starting the browser process (headless) if it isn't running yet. If a
    /// visible window is already open for `bot_id`, connects directly to it so
    /// the user can watch the bot live.
    pub fn connect(&self, bot_id: &str, profile_dir: &Path) -> Result<Cdp, String> {
        let (port, ws_path) = self.ensure_running(bot_id, profile_dir, true, None)?;
        Cdp::connect(port, &ws_path, HANDSHAKE_TIMEOUT)
            .map_err(|e| format!("Could not connect to built-in Chrome: {e:?}"))
    }

    /// Opens a visible Chrome window on `bot_id`'s isolated profile so the user
    /// can log in manually (saving cookies/cache) or preview the bot live.
    /// Replaces any running headless Chrome on the same profile so the profile
    /// lock is cleanly released.
    pub fn open_visible(&self, bot_id: &str, profile_dir: &Path, initial_url: Option<&str>) -> Result<(), String> {
        self.ensure_running(bot_id, profile_dir, false, initial_url)?;
        Ok(())
    }

    /// Stops `bot_id`'s built-in Chrome process, if one is running, letting
    /// it save its profile first.
    pub fn stop(&self, bot_id: &str) {
        let taken = self.procs.lock().unwrap_or_else(|e| e.into_inner()).remove(bot_id);
        if let Some(mut mc) = taken {
            mc.shutdown();
        }
    }

    /// The DevTools endpoint of `bot_id`'s browser while it runs as a
    /// visible window.
    pub fn visible_endpoint(&self, bot_id: &str) -> Option<(u16, String)> {
        let mut procs = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        let mc = procs.get_mut(bot_id)?;
        (mc.is_alive() && !mc.headless).then(|| (mc.port, mc.ws_path.clone()))
    }

    fn ensure_running(&self, bot_id: &str, profile_dir: &Path, want_headless: bool, initial_url: Option<&str>) -> Result<(u16, String), String> {
        let mut procs = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mc) = procs.get_mut(bot_id) {
            if mc.is_alive() {
                // Keep a visible window alive for both visible and headless callers;
                // only replace a headless process when the user explicitly asks for a visible window.
                if want_headless || !mc.headless {
                    return Ok((mc.port, mc.ws_path.clone()));
                }
            }
            // Quit cleanly so the next process finds the profile's logins.
            mc.shutdown();
            procs.remove(bot_id);
        }

        let (label, exe) = find_chrome_executable().ok_or_else(|| {
            "No Chrome, Chromium, Brave, or Edge executable was found on this computer for the built-in browser. Install Google Chrome or set KORUPSI_BOT_CHROME_PATH.".to_string()
        })?;
        fs::create_dir_all(profile_dir).map_err(|e| format!("Could not create browser profile folder: {e}"))?;
        // Remove any stale port file from a previous crashed run before spawning.
        let _ = fs::remove_file(profile_dir.join("DevToolsActivePort"));

        let mut args = build_launch_args(profile_dir, want_headless);
        if let Some(url) = initial_url.filter(|u| !u.trim().is_empty()) {
            args.push(url.to_string());
        }
        let mut child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to start built-in {label}: {e}"))?;

        match wait_for_active_port(profile_dir, STARTUP_TIMEOUT) {
            Ok((port, ws_path)) => {
                procs.insert(
                    bot_id.to_string(),
                    ManagedChrome {
                        child,
                        port,
                        ws_path: ws_path.clone(),
                        user_data_dir: profile_dir.to_path_buf(),
                        headless: want_headless,
                    },
                );
                Ok((port, ws_path))
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_isolate_profile_and_hide_automation_flag() {
        let dir = Path::new("/tmp/korupsi-bot-profile");
        let headless = build_launch_args(dir, true);
        assert!(headless.contains(&"--headless=new".to_string()));
        assert!(headless.contains(&"--remote-debugging-port=0".to_string()));
        assert!(headless.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(headless.contains(&"--user-data-dir=/tmp/korupsi-bot-profile".to_string()));
        assert!(headless.contains(&"--disable-blink-features=AutomationControlled".to_string()));
        if cfg!(target_os = "macos") {
            assert!(headless.contains(&"--use-mock-keychain".to_string()));
        } else if !cfg!(windows) {
            assert!(headless.contains(&"--password-store=basic".to_string()));
        }

        let visible = build_launch_args(dir, false);
        assert!(!visible.contains(&"--headless=new".to_string()));
        assert!(visible.contains(&"--user-data-dir=/tmp/korupsi-bot-profile".to_string()));
        assert!(visible.contains(&"--remote-debugging-port=0".to_string()));
    }

    #[test]
    fn shared_browser_profiles_resolve_to_same_key_and_dir_across_bots() {
        let root = Path::new("/tmp/kbot-store");
        assert!(is_builtin_profile("builtin"));
        assert!(is_builtin_profile("builtin:work"));
        assert!(!is_builtin_profile("Profile 5"));

        let (k_a, d_a) = builtin_profile_key_and_dir(root, "bot-a", "builtin:work");
        let (k_b, d_b) = builtin_profile_key_and_dir(root, "bot-b", "builtin:work");
        assert_eq!(k_a, "shared:work");
        assert_eq!(k_a, k_b);
        assert_eq!(d_a, d_b);
        assert_eq!(d_a, root.join("browser-profiles").join("work"));

        let (k_own, d_own) = builtin_profile_key_and_dir(root, "bot-a", "builtin");
        assert_eq!(k_own, "bot:bot-a");
        assert_eq!(d_own, root.join("bots").join("bot-a").join("browser-profile"));
    }

    #[test]
    fn wait_for_active_port_reads_written_file() {
        let dir = std::env::temp_dir().join(format!("kbot-builtin-port-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let writer_dir = dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            let _ = fs::write(writer_dir.join("DevToolsActivePort"), "54321\n/devtools/browser/test-id\n");
        });
        let (port, path) = wait_for_active_port(&dir, Duration::from_secs(2)).unwrap();
        assert_eq!(port, 54321);
        assert_eq!(path, "/devtools/browser/test-id");
        let _ = fs::remove_dir_all(&dir);
    }
}
