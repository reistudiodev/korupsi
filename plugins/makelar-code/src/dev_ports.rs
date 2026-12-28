//! Dev servers found running: programs listening on a TCP
//! port whose folder is the chat's, started by the agent or in a terminal,
//! not only those in `.korupsi/launch.json`. Read with `lsof` on a worker
//! every few seconds; the view takes the last list.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    pub pid: u32,
    pub port: u16,
    pub command: String,
}

/// How often a folder's list is read again.
const EVERY: Duration = Duration::from_secs(5);

type Cache = HashMap<PathBuf, (Instant, Vec<Listener>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// `lsof -Fpcn` of listening sockets: each pid's command and ports.
pub fn parse_listening(text: &str) -> Vec<Listener> {
    let (mut pid, mut command) = (0u32, String::new());
    let mut out: Vec<Listener> = Vec::new();
    for line in text.lines() {
        let (tag, rest) = line.split_at(line.len().min(1));
        match tag {
            "p" => {
                pid = rest.parse().unwrap_or(0);
                command.clear();
            }
            "c" => command = rest.to_owned(),
            "n" => {
                let Some(port) = rest.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) else { continue };
                if pid != 0 && !out.iter().any(|l| l.pid == pid && l.port == port) {
                    out.push(Listener { pid, port, command: command.clone() });
                }
            }
            _ => {}
        }
    }
    out
}

/// `lsof -Fpn -d cwd`: each pid's working folder.
pub fn parse_cwds(text: &str) -> HashMap<u32, PathBuf> {
    let mut pid = 0;
    let mut out = HashMap::new();
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().unwrap_or(0);
        } else if let Some(n) = line.strip_prefix('n') {
            out.insert(pid, PathBuf::from(n));
        }
    }
    out
}

fn lsof(args: &[&str]) -> String {
    Command::new("lsof").args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// What listens now with its folder in `root` (Korupsi's own left out).
fn scan(root: &Path) -> Vec<Listener> {
    let all = parse_listening(&lsof(&["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]));
    if all.is_empty() {
        return all;
    }
    let mut pids: Vec<String> = all.iter().map(|l| l.pid.to_string()).collect();
    pids.dedup();
    let cwds = parse_cwds(&lsof(&["-a", "-p", &pids.join(","), "-d", "cwd", "-Fpn"]));
    let own = std::process::id();
    all.into_iter()
        .filter(|l| l.pid != own && !l.command.to_lowercase().contains("korupsi"))
        .filter(|l| cwds.get(&l.pid).is_some_and(|c| c.starts_with(root)))
        .collect()
}

/// The last list for `root`, read again on a worker when it's old.
pub fn listening_in(root: &Path) -> Vec<Listener> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let mut c = crate::lock(cache());
    let entry = c.get(root).cloned();
    let stale = entry.as_ref().is_none_or(|(at, _)| at.elapsed() >= EVERY);
    if stale {
        // Marked fresh now, so one read runs at a time.
        let keep = entry.as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        c.insert(root.to_path_buf(), (Instant::now(), keep));
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            let found = scan(&root);
            crate::lock(cache()).insert(root, (Instant::now(), found));
        });
    }
    entry.map(|(_, l)| l).unwrap_or_default()
}

/// Stops dev server `pid` if it's one found in `root` (nothing else).
pub fn stop(root: &Path, pid: u32) -> Result<String, String> {
    let found = crate::lock(cache()).get(root).and_then(|(_, l)| l.iter().find(|x| x.pid == pid).cloned());
    let Some(l) = found else { return Err("That server isn't running here any more.".into()) };
    let ok = Command::new("kill").arg(pid.to_string()).status().is_ok_and(|s| s.success());
    if !ok {
        return Err(format!("Couldn't stop {} (pid {pid}).", l.command));
    }
    crate::lock(cache()).remove(root);
    Ok(format!("Stopped {} on port {}.", l.command, l.port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_sockets_and_folders_parse() {
        let text = "p621\ncnode\nf9\nn*:3000\nf10\nn[::1]:3000\np700\ncpython3\nf4\nn127.0.0.1:8000\n";
        let l = parse_listening(text);
        assert_eq!(l, vec![
            Listener { pid: 621, port: 3000, command: "node".into() },
            Listener { pid: 700, port: 8000, command: "python3".into() },
        ]);
        let cwds = parse_cwds("p621\nfcwd\nn/ws/app\np700\nfcwd\nn/elsewhere\n");
        assert_eq!(cwds.get(&621), Some(&PathBuf::from("/ws/app")));
    }

    #[test]
    #[cfg(unix)]
    fn a_server_started_in_the_folder_is_found_and_stopped() {
        let dir = std::env::temp_dir().join(format!("korupsi-ports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap();
        let Ok(mut child) = Command::new("python3").args(["-m", "http.server", "0", "--bind", "127.0.0.1"]).current_dir(&dir).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() else { return };
        let mut found = Vec::new();
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(150));
            found = scan(&dir);
            if !found.is_empty() {
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(found.iter().any(|l| l.pid == child.id()), "{found:?}");
    }
}
