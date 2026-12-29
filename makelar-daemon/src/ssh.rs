//! SSH environments: a server reached over SSH
//! gets `makelar-daemon` running on it (copied there when it has none and
//! runs the same system as this computer), and an `ssh -L` tunnel brings
//! its web server here, so its threads are driven through
//! `http://127.0.0.1:<port>/mcp` with its own token. Uses the system's
//! `ssh`/`scp` and your keys (BatchMode: no password prompts).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

/// Where the daemon goes on the server, and its web server's port there.
pub const REMOTE_BIN: &str = ".korupsi/bin/makelar-daemon";
pub const REMOTE_PORT: u16 = 7878;

/// One SSH environment as saved in `<daemon dir>/ssh.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    /// `user@host` (or an alias from ~/.ssh/config).
    pub host: String,
    /// The tunnel's port here.
    pub local_port: u16,
    pub token: String,
    /// The tunnel's `ssh` process (0: not running).
    pub pid: u32,
}

impl Env {
    pub fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp?token={}", self.local_port, self.token)
    }
}

fn ssh_args(host: &str) -> Vec<String> {
    ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "StrictHostKeyChecking=accept-new"].iter().map(|s| s.to_string()).chain([host.to_owned()]).collect()
}

/// Runs `script` on `host` (`sh -c`), its output.
fn remote(host: &str, script: &str) -> Result<String, String> {
    let out = Command::new("ssh").args(ssh_args(host)).arg(script).stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run ssh: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if err.is_empty() { format!("`{script}` failed on {host}") } else { format!("{host}: {err}") })
    }
}

/// `uname -sm` → the same words this computer's would be (`Darwin arm64`).
pub fn local_platform() -> String {
    let os = match std::env::consts::OS {
        "macos" => "Darwin",
        "linux" => "Linux",
        other => other,
    };
    let arch = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        (_, a) => a,
    };
    format!("{os} {arch}")
}

/// What the server needs done, from what it said: (`uname -sm`, whether
/// it has the daemon): Ok(copy it first) or why it can't be set up.
pub fn plan(remote_platform: &str, has_daemon: bool, local: &str) -> Result<bool, String> {
    if has_daemon {
        return Ok(false);
    }
    if remote_platform.trim() == local {
        return Ok(true);
    }
    Err(format!(
        "The server runs {} and this computer {local}: install makelar-daemon there yourself (cargo install --path makelar-daemon) into ~/{REMOTE_BIN}, then try again.",
        remote_platform.trim()
    ))
}

/// This computer's own `makelar-daemon` (beside the running program, in
/// ~/.korupsi/bin, or on PATH).
pub fn local_binary() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("makelar-daemon")));
    let home = korupsi_plugin_sdk::home_dir().map(|h| h.join(REMOTE_BIN));
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("makelar-daemon")).find(|p| p.is_file()));
    [beside, home, on_path].into_iter().flatten().find(|p| p.is_file())
}

fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| e.to_string())
}

fn store(daemon_dir: &Path) -> PathBuf {
    daemon_dir.join("ssh.json")
}

pub fn list(daemon_dir: &Path) -> Vec<Env> {
    let v: Value = std::fs::read(store(daemon_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| {
            Some(Env {
                host: e["host"].as_str()?.to_owned(),
                local_port: e["localPort"].as_u64()? as u16,
                token: e["token"].as_str()?.to_owned(),
                pid: e["pid"].as_u64().unwrap_or(0) as u32,
            })
        })
        .collect()
}

fn save(daemon_dir: &Path, list: &[Env]) -> Result<(), String> {
    std::fs::create_dir_all(daemon_dir).map_err(|e| e.to_string())?;
    let v: Vec<Value> = list.iter().map(|e| json!({ "host": e.host, "localPort": e.local_port, "token": e.token, "pid": e.pid })).collect();
    let path = store(daemon_dir);
    std::fs::write(&path, serde_json::to_vec_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Sets up `host` (see the module): copies the daemon when needed, starts
/// it, opens the tunnel, saves the environment. `say` hears each step.
pub fn bootstrap(daemon_dir: &Path, host: &str, say: &dyn Fn(&str)) -> Result<Env, String> {
    say(&format!("Connecting to {host}…"));
    let platform = remote(host, "uname -sm")?;
    let has = remote(host, &format!("test -x ~/{REMOTE_BIN} && echo yes || echo no"))? == "yes";
    if plan(&platform, has, &local_platform())? {
        let bin = local_binary().ok_or("This computer has no makelar-daemon to copy: build it (cargo build --release -p makelar-daemon).")?;
        say(&format!("Copying makelar-daemon to {host}…"));
        remote(host, "mkdir -p ~/.korupsi/bin")?;
        let out = Command::new("scp").args(["-q", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]).arg(&bin).arg(format!("{host}:{REMOTE_BIN}")).output().map_err(|e| format!("Couldn't run scp: {e}"))?;
        if !out.status.success() {
            return Err(format!("Copying to {host} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        remote(host, &format!("chmod +x ~/{REMOTE_BIN}"))?;
    }
    say(&format!("Starting makelar-daemon on {host}…"));
    // Already running there: started again it just fails to bind; fine.
    remote(host, &format!("pgrep -f 'makelar-daemon start' >/dev/null || (nohup ~/{REMOTE_BIN} start --web 127.0.0.1:{REMOTE_PORT} >~/.korupsi/daemon.log 2>&1 &) ; sleep 1"))?;
    let token = remote(host, "cat ~/.korupsi/daemon/daemon.token")?;
    if token.len() < 32 {
        return Err(format!("{host}'s daemon has no token yet: see ~/.korupsi/daemon.log there."));
    }
    let local_port = free_port()?;
    say(&format!("Opening a tunnel to {host} on port {local_port}…"));
    let tunnel = Command::new("ssh")
        .args(["-N", "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=30", "-L", &format!("127.0.0.1:{local_port}:127.0.0.1:{REMOTE_PORT}")])
        .args(ssh_args(host))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't open the tunnel: {e}"))?;
    let env = Env { host: host.to_owned(), local_port, token, pid: tunnel.id() };
    let mut all: Vec<Env> = list(daemon_dir).into_iter().filter(|e| e.host != host).collect();
    all.push(env.clone());
    save(daemon_dir, &all)?;
    Ok(env)
}

/// Closes `host`'s tunnel and forgets it (the daemon there keeps running).
pub fn stop(daemon_dir: &Path, host: &str) -> Result<Env, String> {
    let all = list(daemon_dir);
    let env = all.iter().find(|e| e.host == host).cloned().ok_or_else(|| format!("No SSH environment {host}."))?;
    if env.pid > 0 {
        let _ = Command::new("kill").arg(env.pid.to_string()).status();
    }
    save(daemon_dir, &all.into_iter().filter(|e| e.host != host).collect::<Vec<_>>())?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_gets_the_daemon_copied_only_when_it_runs_the_same_system() {
        assert_eq!(plan("Linux x86_64", true, "Darwin arm64"), Ok(false), "it has one");
        assert_eq!(plan("Darwin arm64\n", false, "Darwin arm64"), Ok(true));
        assert!(plan("Linux x86_64", false, "Darwin arm64").unwrap_err().contains("install makelar-daemon there"));
        assert!(local_platform().contains(' '));
    }

    #[test]
    fn environments_are_kept_with_their_tunnel() {
        let dir = std::env::temp_dir().join(format!("makelar_ssh_{}", std::process::id()));
        let e = Env { host: "me@box".into(), local_port: 50123, token: "t".repeat(64), pid: 0 };
        save(&dir, std::slice::from_ref(&e)).unwrap();
        assert_eq!(list(&dir), std::slice::from_ref(&e));
        assert!(e.mcp_url().starts_with("http://127.0.0.1:50123/mcp?token=ttt"));
        assert_eq!(stop(&dir, "me@box").unwrap().host, "me@box");
        assert!(list(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
