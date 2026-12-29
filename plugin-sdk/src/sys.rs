//! What plugins ask of the OS, the same way on macOS, Linux and Windows:
//! whether a process lives, stopping a process tree, the login shell's
//! environment, the UTC offset and the Trash.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Whether process `pid` exists.
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0 checks without sending anything; EPERM still means alive.
        // SAFETY: signal 0 only checks the pid.
        let r = unsafe { libc::kill(pid as i32, 0) };
        r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
    }
}

/// Stops `pid` and every process below it, also ones that left its
/// process group (agents run each command in a group of its own).
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        let mut pids = vec![pid];
        if let Ok(out) = Command::new("ps").args(["-A", "-o", "pid=,ppid="]).output() {
            let pairs: Vec<(u32, u32)> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| {
                    let mut it = l.split_whitespace().map(|n| n.parse().ok());
                    Some((it.next()??, it.next()??))
                })
                .collect();
            let mut i = 0;
            while i < pids.len() {
                let parent = pids[i];
                pids.extend(pairs.iter().filter(|(_, pp)| *pp == parent).map(|(p, _)| *p));
                i += 1;
            }
        }
        for p in pids {
            // SAFETY: `kill` takes no pointers; a stale pid just fails.
            unsafe { libc::kill(p as i32, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// What `script` prints when run by the user's login shell (`$SHELL -l -i
/// -c`), so an app started from the Dock sees the PATH a terminal has.
/// Gives up after `timeout`: a slow shell config must not hang a panel.
/// `None` on Windows, where the environment is already complete.
pub fn login_shell_output(script: &str, timeout: Duration) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut child = Command::new(shell)
        .args(["-l", "-i", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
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

/// The login shell's PATH (`None` on Windows or if the shell didn't answer).
/// Asked once per process: the shell config may read Downloads or a network
/// drive, which macOS asks the user about, so every engine check sharing one
/// shell keeps that to one run. Callers at the same time wait for it; a
/// shell that didn't answer is asked again next time.
pub fn login_shell_path(timeout: Duration) -> Option<String> {
    static PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let mut cached = PATH.lock().unwrap_or_else(|e| e.into_inner());
    if cached.is_none() {
        let out = login_shell_output(r#"printf '\n__KORUPSI__%s\n' "$PATH""#, timeout)?;
        *cached = out.split("__KORUPSI__").nth(1)?.lines().next().map(str::to_string);
    }
    cached.clone()
}

/// This computer's offset from UTC, in seconds (asked once).
pub fn utc_offset_secs() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        if cfg!(windows) {
            let out = Command::new("powershell")
                .args(["-NoProfile", "-Command", "[int][System.TimeZoneInfo]::Local.GetUtcOffset([DateTime]::Now).TotalSeconds"])
                .output();
            return out.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0);
        }
        let out = Command::new("date").arg("+%z").output().or_else(|_| Command::new("/bin/date").arg("+%z").output());
        out.ok().and_then(|o| parse_offset(String::from_utf8_lossy(&o.stdout).trim())).unwrap_or(0)
    })
}

/// "+0700" → 25200.
pub fn parse_offset(text: &str) -> Option<i64> {
    let (sign, digits) = match text.as_bytes().first()? {
        b'+' => (1, &text[1..]),
        b'-' => (-1, &text[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i64, i64) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
    Some(sign * (h * 3600 + m * 60))
}

/// Moves a file or folder to the Trash (macOS), Recycle Bin (Windows) or
/// the freedesktop trash (Linux).
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// The file naming the browser Korupsi took over from when it became the
/// default browser (macOS): `~/.korupsi/browser-fallback`.
pub fn browser_fallback_file() -> Option<std::path::PathBuf> {
    crate::home_dir().map(|h| h.join(".korupsi/browser-fallback"))
}

/// That browser's bundle id, while Korupsi is the default browser.
pub fn browser_fallback() -> Option<String> {
    let id = std::fs::read_to_string(browser_fallback_file()?).ok()?;
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Opens `url` in the default browser; while that is Korupsi, in the one
/// it took over from, so a page the app opens doesn't come back to it.
pub fn open_url(url: &str) {
    let _ = if cfg!(target_os = "macos") {
        match browser_fallback() {
            Some(id) => Command::new("open").args(["-b", &id, url]).spawn(),
            None => Command::new("open").arg(url).spawn(),
        }
    } else if cfg!(windows) {
        // Not `start`: cmd would treat `&` in the URL as a command separator.
        Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
}

/// Opens a file or folder as a double-click would: `open` on macOS,
/// Explorer (the file's own app) on Windows, `xdg-open` on Linux.
pub fn open_path(path: &Path) {
    let _ = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open").arg(path).spawn()
    } else if cfg!(windows) {
        Command::new("explorer").arg(path).spawn()
    } else {
        Command::new("xdg-open").arg(path).spawn()
    };
}

/// Opens a text file (a log, a plan) in the system's text editor: TextEdit
/// (`open -t`) on macOS, Notepad on Windows, the desktop's own on Linux.
pub fn open_text(path: &Path) {
    let _ = if cfg!(target_os = "macos") {
        Command::new("/usr/bin/open").arg("-t").arg(path).spawn()
    } else if cfg!(windows) {
        Command::new("notepad").arg(path).spawn()
    } else {
        Command::new("xdg-open").arg(path).spawn()
    };
}

/// Shows `path` selected in Finder (`open -R`), File Explorer
/// (`/select,`) or the Linux file manager (freedesktop `FileManager1`,
/// which Files, Dolphin, Nemo and others answer; else its folder opens).
pub fn reveal(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer reads its own command line: `/select,"C:\a b\c.txt"`.
        let _ = Command::new("explorer").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let path = path.to_path_buf();
        // Off the caller's thread (the UI's): the session bus can be slow.
        std::thread::spawn(move || {
            let shown = Command::new("dbus-send")
                .args(["--session", "--print-reply", "--reply-timeout=3000", "--dest=org.freedesktop.FileManager1"])
                .args(["--type=method_call", "/org/freedesktop/FileManager1", "org.freedesktop.FileManager1.ShowItems"])
                .arg(format!("array:string:{}", file_uri(&path)))
                .arg("string:")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !shown {
                let dir = if path.is_dir() { path.as_path() } else { path.parent().unwrap_or(&path) };
                let _ = Command::new("xdg-open").arg(dir).spawn();
            }
        });
    }
}

/// A `file://` URL for an absolute path, every byte but unreserved ones
/// and `/` percent-encoded (a `,` would split a dbus-send array).
#[cfg(unix)]
#[cfg(any(not(target_os = "macos"), test))]
fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Starts `cmd` with no console window of its own. Windows gives a console
/// program (git, a debug adapter, plugin-host) a new window when a
/// windowed app starts it; nothing happens elsewhere.
pub fn no_console_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// A shell word (single-quoted, for sh).
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Opens a terminal window running `command` in `cwd`, left open after it
/// ends: Terminal.app on macOS, a new console on Windows, the desktop's
/// terminal on Linux.
pub fn open_terminal(cwd: &str, command: &str) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        let line = format!("cd {} && {command}", sh_quote(cwd));
        let literal = format!("\"{}\"", line.replace('\\', "\\\\").replace('"', "\\\""));
        let script = format!("tell application \"Terminal\"\n  activate\n  do script {literal}\nend tell");
        let ok = Command::new("/usr/bin/osascript").args(["-e", &script]).status().is_ok_and(|s| s.success());
        return if ok {
            Ok(())
        } else {
            Err("Terminal didn't open (allow Korupsi to control Terminal in System Settings ▸ Privacy & Security ▸ Automation).".into())
        };
    }
    if cfg!(windows) {
        return Command::new("cmd")
            .args(["/C", "start", "", "cmd", "/K", command])
            .current_dir(cwd)
            .spawn()
            .map(drop)
            .map_err(|e| e.to_string());
    }
    // Linux: the first terminal that's installed; the shell stays after.
    let script = format!("cd {} && {command}; exec \"${{SHELL:-sh}}\"", sh_quote(cwd));
    for (term, flag) in [("x-terminal-emulator", "-e"), ("gnome-terminal", "--"), ("konsole", "-e"), ("xfce4-terminal", "-x"), ("kitty", "-e"), ("alacritty", "-e"), ("xterm", "-e")] {
        if crate::exe::find_in_path(term, None).is_some() {
            return Command::new(term).args([flag, "sh", "-c", &script]).spawn().map(drop).map_err(|e| e.to_string());
        }
    }
    Err("No terminal app was found. Run it yourself: ".to_string() + command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+0700"), Some(25200));
        assert_eq!(parse_offset("-0530"), Some(-19800));
        assert_eq!(parse_offset("0700"), None);
        let _ = utc_offset_secs();
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }

    #[cfg(unix)]
    #[test]
    fn file_urls_escape_what_would_split_them() {
        assert_eq!(file_uri(Path::new("/home/me/a b,c.txt")), "file:///home/me/a%20b%2Cc.txt");
        assert_eq!(file_uri(Path::new("/tmp/é")), "file:///tmp/%C3%A9");
    }

    #[cfg(unix)]
    #[test]
    fn kills_detached_grandchildren() {
        use std::io::BufRead;
        // The grandchild leaves the process group, as agents' commands do.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "perl -e 'setpgrp(0,0); sleep 100' & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let grandchild: u32 = line.trim().parse().unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(pid_alive(grandchild));
        kill_tree(child.id());
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!pid_alive(grandchild), "grandchild {grandchild} survived");
    }
}
