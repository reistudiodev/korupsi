//! Reaching the bridge from anywhere without port forwarding:
//! an SSH reverse tunnel to a server you can log in to. The computer
//! dials out (`ssh -R`), so no router port is opened; the server passes
//! phone connections back through the tunnel, encrypted by SSH on the way.
//!
//! On the server, either put a TLS proxy (Caddy, nginx) in front of the
//! tunnel's port and give its `wss://` address as the public URL (the
//! tunnel then binds to the server's loopback), or leave the URL empty:
//! the tunnel binds to all addresses (sshd needs `GatewayPorts
//! clientspecified`) and phones use `ws://server:port`, unencrypted
//! between phone and server.
//!
//! Connections through the tunnel arrive from 127.0.0.1, so while the
//! relay is on, the bridge treats loopback connections as remote: they
//! can't pair with the QR code's shared key, only with the six digits
//! (rate-limited) or a phone's own token.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// A tunnel still up after this long has connected (ssh -N prints nothing).
const SETTLED: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayConfig {
    /// `user@server`, or `user@server:2222` for another SSH port.
    pub target: String,
    /// The port opened on the server.
    pub remote_port: u16,
    /// What phones connect to (`wss://relay.example.com`); empty: the
    /// server's tunnel port directly (`ws://server:port`).
    #[serde(default)]
    pub public_url: String,
}

impl RelayConfig {
    /// `user@server:2222` → (`user@server`, Some(2222)).
    fn ssh_target(&self) -> (String, Option<u16>) {
        let t = self.target.trim();
        match t.rsplit_once(':') {
            Some((host, port)) if port.parse::<u16>().is_ok() && !host.contains(':') => (host.to_owned(), port.parse().ok()),
            _ => (t.to_owned(), None),
        }
    }

    /// The server's name, without user or port.
    pub fn server(&self) -> String {
        let (host, _) = self.ssh_target();
        host.rsplit_once('@').map_or(host.clone(), |(_, h)| h.to_owned())
    }

    /// What a phone connects to.
    pub fn phone_url(&self) -> String {
        let url = self.public_url.trim().trim_end_matches('/');
        if url.is_empty() { format!("ws://{}:{}", self.server(), self.remote_port) } else { url.to_owned() }
    }

    /// `ssh`'s arguments for a tunnel to the bridge on `local_port`.
    pub fn ssh_args(&self, local_port: u16) -> Vec<String> {
        let (target, port) = self.ssh_target();
        // Behind a proxy on the server, the tunnel stays on its loopback.
        let bind = if self.public_url.trim().is_empty() { "0.0.0.0" } else { "127.0.0.1" };
        let mut args: Vec<String> = [
            "-N", "-T",
            "-o", "ExitOnForwardFailure=yes",
            "-o", "ServerAliveInterval=30",
            "-o", "ServerAliveCountMax=3",
            // Never ask: no password prompt behind the app's back.
            "-o", "BatchMode=yes",
            "-o", "StrictHostKeyChecking=accept-new",
        ]
        .map(String::from)
        .to_vec();
        if let Some(p) = port {
            args.extend(["-p".into(), p.to_string()]);
        }
        args.extend(["-R".into(), format!("{bind}:{}:127.0.0.1:{local_port}", self.remote_port), target]);
        args
    }

    pub fn check(&self) -> Result<(), String> {
        let (target, _) = self.ssh_target();
        if target.is_empty() || target.starts_with('-') || target.contains(char::is_whitespace) {
            return Err("Give the server as user@server (or user@server:port).".into());
        }
        if self.remote_port < 1024 {
            return Err("Pick a port from 1024 up for the server's end.".into());
        }
        let url = self.public_url.trim();
        if !url.is_empty() && !(url.starts_with("wss://") || url.starts_with("ws://")) {
            return Err("The public URL starts with wss:// (or ws://).".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayStatus {
    Off,
    Connecting,
    Up,
    /// Down, retrying; why.
    Failed(String),
}

/// Keeps `ssh -R` running while on: restarts it (waiting longer each
/// time) when it drops.
pub struct Relay {
    status: Arc<Mutex<RelayStatus>>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Default for Relay {
    fn default() -> Self {
        Relay { status: Arc::new(Mutex::new(RelayStatus::Off)), stop: Mutex::new(None), child: Arc::default() }
    }
}

impl Relay {
    pub fn status(&self) -> RelayStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn is_on(&self) -> bool {
        self.stop.lock().unwrap().is_some()
    }

    pub fn start(&self, config: RelayConfig, local_port: u16) {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.lock().unwrap() = Some(stop.clone());
        *self.status.lock().unwrap() = RelayStatus::Connecting;
        let (status, child_slot) = (self.status.clone(), self.child.clone());
        std::thread::spawn(move || {
            let mut wait = Duration::from_secs(3);
            while !stop.load(Ordering::SeqCst) {
                *status.lock().unwrap() = RelayStatus::Connecting;
                let spawned = crate::session::no_console_window(&mut Command::new("ssh"))
                    .args(config.ssh_args(local_port))
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn();
                let mut child = match spawned {
                    Ok(c) => c,
                    Err(e) => {
                        *status.lock().unwrap() = RelayStatus::Failed(format!("Couldn't run ssh: {e}"));
                        return;
                    }
                };
                let stderr = child.stderr.take();
                *child_slot.lock().unwrap() = Some(child);
                let started = Instant::now();
                // Up once it has stayed up; down when it exits.
                let exited = loop {
                    if stop.load(Ordering::SeqCst) {
                        break None;
                    }
                    let done = child_slot.lock().unwrap().as_mut().map(|c| c.try_wait());
                    match done {
                        Some(Ok(Some(st))) => break Some(st),
                        Some(Ok(None)) => {
                            if started.elapsed() > SETTLED {
                                let mut s = status.lock().unwrap();
                                if *s != RelayStatus::Up {
                                    *s = RelayStatus::Up;
                                }
                                wait = Duration::from_secs(3);
                            }
                            std::thread::sleep(Duration::from_millis(250));
                        }
                        _ => break None,
                    }
                };
                child_slot.lock().unwrap().take();
                if exited.is_none() {
                    return;
                }
                let mut err = String::new();
                if let Some(mut e) = stderr {
                    let _ = e.read_to_string(&mut err);
                }
                *status.lock().unwrap() = RelayStatus::Failed(explain(&err));
                let until = Instant::now() + wait;
                while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(200));
                }
                wait = (wait * 2).min(Duration::from_secs(60));
            }
        });
    }

    pub fn stop(&self) {
        if let Some(stop) = self.stop.lock().unwrap().take() {
            stop.store(true, Ordering::SeqCst);
        }
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *self.status.lock().unwrap() = RelayStatus::Off;
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop();
    }
}

/// ssh's last words, said plainly.
pub fn explain(stderr: &str) -> String {
    let last = stderr.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let lower = stderr.to_lowercase();
    if lower.contains("permission denied") {
        "The server refused the login. The relay uses your SSH key (no password prompt): ssh-copy-id user@server first.".into()
    } else if lower.contains("remote port forwarding failed") || lower.contains("forwarding failed") {
        "The server wouldn't open that port: it's in use, or sshd forbids it (AllowTcpForwarding / GatewayPorts).".into()
    } else if lower.contains("could not resolve") || lower.contains("name or service not known") {
        "The server's name couldn't be found.".into()
    } else if lower.contains("connection refused") || lower.contains("timed out") || lower.contains("no route") {
        "The server can't be reached; retrying.".into()
    } else if last.is_empty() {
        "The tunnel closed; retrying.".into()
    } else {
        last.to_owned()
    }
}

/// Wrong six-digit codes from remote connections allowed per window
/// before code pairing over the relay pauses (the code on screen still
/// works on the local network).
pub const REMOTE_PIN_LIMIT: usize = 10;
pub const REMOTE_PIN_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Whether another remote code attempt may be tried, given the failures'
/// times (old ones dropped).
pub fn remote_pin_allowed(failures: &mut Vec<Instant>, now: Instant) -> bool {
    failures.retain(|t| now.duration_since(*t) < REMOTE_PIN_WINDOW);
    failures.len() < REMOTE_PIN_LIMIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tunnel_arguments() {
        let c = RelayConfig { target: "me@relay.example.com:2222".into(), remote_port: 9001, public_url: String::new() };
        let args = c.ssh_args(8787);
        assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(args.windows(2).any(|w| w == ["-R", "0.0.0.0:9001:127.0.0.1:8787"]));
        assert_eq!(args.last().unwrap(), "me@relay.example.com");
        assert_eq!(c.phone_url(), "ws://relay.example.com:9001");
        let proxied = RelayConfig { target: "me@relay.example.com".into(), remote_port: 9001, public_url: "wss://k.example.com/".into() };
        assert!(proxied.ssh_args(8787).windows(2).any(|w| w == ["-R", "127.0.0.1:9001:127.0.0.1:8787"]));
        assert!(!proxied.ssh_args(8787).contains(&"-p".to_string()));
        assert_eq!(proxied.phone_url(), "wss://k.example.com");
    }

    #[test]
    fn checks_and_explanations() {
        assert!(RelayConfig { target: "-oProxyCommand=x".into(), remote_port: 9001, ..Default::default() }.check().is_err());
        assert!(RelayConfig { target: "me@host".into(), remote_port: 80, ..Default::default() }.check().is_err());
        assert!(RelayConfig { target: "me@host".into(), remote_port: 9001, public_url: "https://x".into() }.check().is_err());
        assert!(RelayConfig { target: "me@host".into(), remote_port: 9001, public_url: "wss://x".into() }.check().is_ok());
        assert!(explain("me@host: Permission denied (publickey).").contains("ssh-copy-id"));
        assert!(explain("Error: remote port forwarding failed for listen port 9001").contains("wouldn't open"));
        assert_eq!(explain(""), "The tunnel closed; retrying.");
    }

    #[test]
    fn remote_codes_are_rate_limited() {
        let now = Instant::now();
        let mut fails = vec![now; REMOTE_PIN_LIMIT];
        assert!(!remote_pin_allowed(&mut fails, now));
        let later = now + REMOTE_PIN_WINDOW + Duration::from_secs(1);
        assert!(remote_pin_allowed(&mut fails, later));
        assert!(fails.is_empty());
    }
}
