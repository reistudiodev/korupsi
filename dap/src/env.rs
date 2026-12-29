//! The environment debug tools run in, finding programs, free ports and
//! stopping process trees.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
#[cfg(unix)]
use std::time::Duration;

/// The app's environment with the user's login-shell PATH (an app started
/// from the Dock or a launcher only has the system PATH). Built once.
pub fn load() -> HashMap<String, String> {
    static ENV: OnceLock<HashMap<String, String>> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut env: HashMap<String, String> = std::env::vars().collect();
        if let Some(path) = shell_path() {
            env.insert("PATH".into(), path);
        }
        env
    })
    .clone()
}

#[cfg(unix)]
const MARKER: &str = "__KORUPSI_PATH__";

#[cfg(unix)]
fn shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let print = format!("printf '%s%s%s' {MARKER} \"$PATH\" {MARKER}");
    let mut child = Command::new(&shell)
        .args(["-ilc", &print])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // A shell profile that hangs must not hang the debugger.
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = text.split(MARKER).collect();
    (parts.len() >= 3 && !parts[1].is_empty()).then(|| parts[1].to_owned())
}

/// Windows has no login shell: the environment is already complete.
#[cfg(not(unix))]
fn shell_path() -> Option<String> {
    None
}

/// `command` as a path (if it has a separator) or found on `env`'s PATH
/// (on Windows also with `.exe`, `.cmd`, …).
pub fn find(command: &str, env: &HashMap<String, String>) -> Option<PathBuf> {
    if command.contains('/') || command.contains('\\') {
        let p = PathBuf::from(command);
        return runnable(&p).then_some(p);
    }
    let path = env.get("PATH").or_else(|| env.get("Path"))?;
    std::env::split_paths(path).find_map(|dir| {
        let candidate = dir.join(command);
        if runnable(&candidate) {
            return Some(candidate);
        }
        if cfg!(windows) && Path::new(command).extension().is_none() {
            return ["exe", "cmd", "bat", "com"].iter().map(|e| dir.join(format!("{command}.{e}"))).find(|p| runnable(p));
        }
        None
    })
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// No console window for a console program started from the windowed app
/// (Windows opens one otherwise; nothing to do elsewhere).
pub fn no_console_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// A TCP port on 127.0.0.1 nothing listens on right now.
pub fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok().map(|a| a.port())
}

/// Stops `pid` and everything it started (children first).
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        for child in children(pid) {
            kill_tree(child);
        }
        // SAFETY: `kill` takes no pointers; a stale pid just fails.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    }
    #[cfg(windows)]
    {
        let _ = no_console_window(&mut Command::new("taskkill"))
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(unix)]
fn children(pid: u32) -> Vec<u32> {
    // `ps` works the same on macOS and Linux.
    let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let (child, parent) = (f.next()?.parse::<u32>().ok()?, f.next()?.parse::<u32>().ok()?);
            (parent == pid).then_some(child)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_programs_and_ports() {
        let env = load();
        let tool = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(find(tool, &env).is_some());
        assert!(find("korupsi-surely-missing-tool", &env).is_none());
        assert!(free_port().is_some_and(|p| p > 0));
    }
}
