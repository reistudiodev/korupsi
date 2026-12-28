//! The listener phones connect to, as `PhoneBridge.swift`: started once
//! paired, it accepts connections on port 8787, keeps the pairing token
//! and the default folder in a small JSON file, and owns the shell
//! commands phones started (so they survive a phone reconnecting).

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::desktop::{canonical_workspace, DesktopCommand, DesktopLiveChat, DesktopWorkspaceSnapshot};
use crate::devices::{self, Device, Scope};
use crate::pairing::{constant_time_eq, new_token, PairingCode};
use crate::relay::{Relay, RelayConfig, RelayStatus};
use crate::session::{append_output, shell, Run, Session};

pub type DesktopHandler = Arc<dyn Fn(DesktopCommand) + Send + Sync>;

pub const PORT: u16 = 8787;
/// How many ports from the asked one `start` tries (8787–8796).
const PORT_TRIES: u16 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Stopped,
    Listening,
    Failed(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PushTarget {
    pub token: String,
    #[serde(default = "default_true")]
    pub privacy_mode: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    token: Option<String>,
    folder: Option<PathBuf>,
    #[serde(default)]
    push_targets: Vec<PushTarget>,
    /// Paired phones, each with its own token (see `devices`).
    #[serde(default)]
    devices: Vec<Device>,
    /// The SSH relay, when set up (see `relay`).
    #[serde(default)]
    relay: Option<RelayConfig>,
}

/// Who a connection is, once its token or code checked out.
pub(crate) struct Admitted {
    pub device: String,
    pub scope: Scope,
    /// A token made for this phone just now, to send it once.
    pub new_token: Option<String>,
}

/// A paired phone as the desktop lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub scope: Scope,
    pub paired_at: u64,
    pub last_seen: u64,
    pub connected: bool,
}

/// What sessions share: the token, the code, running commands, active theme,
/// push tokens, and the connected phones (for broadcasting updates).
pub(crate) struct Hub {
    /// The port listened on: the first free one from the asked port.
    pub port: AtomicU16,
    pub code: PairingCode,
    token: Mutex<String>,
    pub runs: Mutex<HashMap<String, Run>>,
    live: Mutex<HashMap<u64, Weak<Session>>>,
    phones: Mutex<Vec<(u64, String)>>,
    theme: Mutex<Option<Value>>,
    push_targets: Mutex<Vec<PushTarget>>,
    devices: Mutex<Vec<Device>>,
    /// The relay is on: loopback connections may come from anywhere.
    pub relay_on: AtomicBool,
    /// What phones dial through the relay, while it is on.
    relay_url: Mutex<Option<String>>,
    /// When remote connections last got the six digits wrong.
    remote_pin_failures: Mutex<Vec<std::time::Instant>>,
    desktop_windows: Mutex<HashMap<u32, DesktopWorkspaceSnapshot>>,
    desktop_handler: Mutex<Option<DesktopHandler>>,
    /// Desktop chat ids a phone has opened. Their finished turns and approval
    /// prompts are pushed from here, so they still arrive after the phone's
    /// socket was dropped in the background.
    followed_chats: Mutex<HashSet<String>>,
    /// The bridge's JSON file, so new push tokens survive a desktop restart.
    state_file: PathBuf,
}

impl Hub {
    pub fn token(&self) -> String {
        self.token.lock().unwrap().clone()
    }

    /// Checks a connection's `token` (a phone's own, or the shared one from
    /// the QR code) or `pin` (the six digits). `fresh` is set by apps that
    /// can take a token of their own; `name` is the phone's name.
    ///
    /// `remote` connections (through the relay) can't pair with the shared
    /// key, a QR code someone may have photographed; their wrong codes are
    /// counted, and code pairing pauses for them after too many.
    pub fn admit(&self, token: &str, pin: Option<&str>, fresh: bool, name: &str, remote: bool) -> Option<Admitted> {
        let mut list = self.devices.lock().unwrap();
        let admitted = if let Some(d) = devices::find(&mut list, token) {
            d.last_seen = devices::now();
            Admitted { device: d.id.clone(), scope: d.scope, new_token: None }
        } else if remote {
            let pin = pin?;
            let now = std::time::Instant::now();
            if !crate::relay::remote_pin_allowed(&mut self.remote_pin_failures.lock().unwrap(), now) {
                return None;
            }
            if !self.code.consume(pin) {
                self.remote_pin_failures.lock().unwrap().push(now);
                return None;
            }
            let (id, t) = devices::add(&mut list, name);
            Admitted { device: id, scope: Scope::Full, new_token: Some(t) }
        } else if !token.is_empty() && constant_time_eq(token, &self.token()) {
            if fresh {
                let (id, t) = devices::add(&mut list, name);
                Admitted { device: id, scope: Scope::Full, new_token: Some(t) }
            } else {
                let d = devices::legacy(&mut list);
                d.last_seen = devices::now();
                Admitted { device: d.id.clone(), scope: d.scope, new_token: None }
            }
        } else if pin.is_some_and(|pin| self.code.consume(pin)) {
            let (id, t) = devices::add(&mut list, name);
            Admitted { device: id, scope: Scope::Full, new_token: Some(t) }
        } else {
            return None;
        };
        let snapshot = list.clone();
        drop(list);
        self.save_devices(snapshot);
        Some(admitted)
    }

    pub fn relay_url(&self) -> Option<String> {
        self.relay_url.lock().unwrap().clone()
    }

    pub fn devices(&self) -> Vec<DeviceInfo> {
        let connected: HashSet<String> = self.live_sessions().iter().map(|s| s.device()).collect();
        self.devices
            .lock()
            .unwrap()
            .iter()
            .map(|d| DeviceInfo {
                id: d.id.clone(),
                name: d.name.clone(),
                scope: d.scope,
                paired_at: d.paired_at,
                last_seen: d.last_seen,
                connected: connected.contains(&d.id),
            })
            .collect()
    }

    /// Cuts a phone off: its token stops working and it is disconnected.
    /// The legacy entry shares the QR token, so that one is renewed too
    /// (other phones that paired since keep their own tokens).
    pub fn revoke(&self, id: &str) {
        let snapshot = {
            let mut list = self.devices.lock().unwrap();
            list.retain(|d| d.id != id);
            list.clone()
        };
        if id == devices::LEGACY {
            *self.token.lock().unwrap() = new_token();
        }
        self.save_devices(snapshot);
        for s in self.live_sessions() {
            if s.device() == id {
                s.close();
            }
        }
    }

    pub fn set_scope(&self, id: &str, scope: Scope) {
        let snapshot = {
            let mut list = self.devices.lock().unwrap();
            let Some(d) = list.iter_mut().find(|d| d.id == id) else { return };
            d.scope = scope;
            list.clone()
        };
        self.save_devices(snapshot);
        for s in self.live_sessions() {
            if s.device() == id {
                s.set_scope(scope);
            }
        }
    }

    fn live_sessions(&self) -> Vec<Arc<Session>> {
        self.live.lock().unwrap().values().filter_map(Weak::upgrade).collect()
    }

    /// Writes the device list (and the shared token, which `revoke` may
    /// have renewed); never creates the file before `start` did.
    fn save_devices(&self, list: Vec<Device>) {
        let Some(mut saved) = std::fs::read(&self.state_file).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) else { return };
        saved.devices = list;
        if saved.token.is_some() {
            saved.token = Some(self.token());
        }
        if let Ok(json) = serde_json::to_vec_pretty(&saved) {
            let _ = std::fs::write(&self.state_file, json);
        }
    }

    pub fn add_live(&self, session: &Arc<Session>, peer: &str) {
        let count = {
            self.live.lock().unwrap().insert(session.id, Arc::downgrade(session));
            let mut phones = self.phones.lock().unwrap();
            phones.push((session.id, peer.to_owned()));
            phones.len()
        };
        self.notify_desktop(DesktopCommand::PhoneCountChanged(count));
    }

    pub fn remove_live(&self, id: u64) {
        let (removed, count) = {
            let removed = self.live.lock().unwrap().remove(&id).is_some();
            let mut phones = self.phones.lock().unwrap();
            phones.retain(|(i, _)| *i != id);
            (removed, phones.len())
        };
        if removed {
            self.notify_desktop(DesktopCommand::PhoneCountChanged(count));
        }
    }

    pub fn set_desktop_handler(&self, handler: DesktopHandler) {
        *self.desktop_handler.lock().unwrap() = Some(handler);
        let count = self.phones.lock().unwrap().len();
        if count > 0 {
            self.notify_desktop(DesktopCommand::PhoneCountChanged(count));
        }
    }

    pub fn has_desktop_handler(&self) -> bool {
        self.desktop_handler.lock().unwrap().is_some()
    }

    pub fn notify_desktop(&self, command: DesktopCommand) -> bool {
        let handler = self.desktop_handler.lock().unwrap().clone();
        if let Some(handler) = handler {
            handler(command);
            true
        } else {
            false
        }
    }

    pub fn desktop_snapshot_for(&self, cwd: &Path) -> Option<DesktopWorkspaceSnapshot> {
        let target = canonical_workspace(cwd);
        self.desktop_windows
            .lock()
            .unwrap()
            .values()
            .find(|snap| snap.workspace == target)
            .cloned()
    }

    pub fn desktop_live_chat(&self, cwd: &Path, session_id: &str) -> Option<DesktopLiveChat> {
        let target = canonical_workspace(cwd);
        self.desktop_windows
            .lock()
            .unwrap()
            .values()
            .filter(|snap| snap.workspace == target)
            .find_map(|snap| snap.find_live_chat(session_id).cloned())
    }

    pub fn desktop_workspaces(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .desktop_windows
            .lock()
            .unwrap()
            .values()
            .map(|snap| snap.workspace.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    pub fn update_desktop_state(&self, window_id: u32, snapshot: DesktopWorkspaceSnapshot) {
        let prev = {
            let mut windows = self.desktop_windows.lock().unwrap();
            windows.insert(window_id, snapshot.clone())
        };
        if prev.as_ref() == Some(&snapshot) {
            return;
        }
        let live: Vec<Arc<Session>> = self.live.lock().unwrap().values().filter_map(Weak::upgrade).collect();
        // Before sessions see the update, so a foreground phone still counts as watching.
        self.push_followed_transitions(prev.as_ref(), &snapshot, &live);
        for session in &live {
            session.on_desktop_update(&snapshot);
        }
    }

    /// Remembers that a phone opened this desktop chat (see `followed_chats`).
    pub fn follow_chat(&self, id: &str) {
        self.followed_chats.lock().unwrap().insert(id.to_owned());
    }

    /// Pushes "answer ready" / "approval needed" for followed chats that just
    /// changed state, unless a connected phone has that chat open on screen.
    fn push_followed_transitions(&self, prev: Option<&DesktopWorkspaceSnapshot>, snapshot: &DesktopWorkspaceSnapshot, live: &[Arc<Session>]) {
        let Some(prev) = prev else { return };
        let changed: Vec<(DesktopLiveChat, bool, bool)> = {
            let mut followed = self.followed_chats.lock().unwrap();
            let mut out = Vec::new();
            for chat in snapshot.live_chats.values() {
                let promoted = chat.promoted_from.as_deref().filter(|from| followed.contains(*from));
                if !followed.contains(&chat.id) && promoted.is_none() {
                    continue;
                }
                if promoted.is_some() {
                    followed.insert(chat.id.clone());
                }
                let before = prev.find_live_chat(&chat.id).or_else(|| chat.promoted_from.as_deref().and_then(|from| prev.find_live_chat(from)));
                let Some(before) = before else { continue };
                if (!before.waiting && chat.waiting) || (before.running && !chat.running) {
                    out.push((chat.clone(), before.running, before.waiting));
                }
            }
            out
        };
        let folder = snapshot.workspace.file_name().and_then(|n| n.to_str()).unwrap_or("Korupsi");
        for (chat, was_running, was_waiting) in changed {
            let on_screen = live.iter().any(|s| s.shows_in_foreground(&chat.id) || chat.promoted_from.as_deref().is_some_and(|from| s.shows_in_foreground(from)));
            if on_screen {
                continue;
            }
            self.push_desktop_chat(&chat, was_running, was_waiting, folder);
        }
    }

    fn push_desktop_chat(&self, chat: &DesktopLiveChat, was_running: bool, was_waiting: bool, folder: &str) {
        if !was_waiting && chat.waiting {
            let tool = chat
                .items
                .iter()
                .rev()
                .find(|i| i["kind"] == "permission" && i.get("answer").is_none())
                .and_then(|i| i["tool"].as_str())
                .unwrap_or("tool");
            self.send_expo_push(
                &format!("Korupsi ({folder}) — Approval needed"),
                &format!("Approve {tool}?"),
                &format!("Agent wants to run {tool}. Tap to approve or deny."),
                json!({ "kind": "permission", "sessionId": chat.id, "tool": tool }),
            );
        } else if was_running && !chat.running {
            let preview = chat
                .items
                .iter()
                .rev()
                .find(|i| i["kind"] == "assistant")
                .and_then(|i| i["text"].as_str())
                .map(str::trim)
                .unwrap_or("");
            let private_body = "Your conversation is done. Tap to view.";
            let full_body: String = preview.chars().take(140).collect();
            self.send_expo_push(
                &format!("Korupsi ({folder}) — Answer ready"),
                private_body,
                if full_body.is_empty() { private_body } else { &full_body },
                json!({ "kind": "result", "sessionId": chat.id }),
            );
        }
    }

    pub fn remove_desktop_window(&self, window_id: u32) {
        let removed = self.desktop_windows.lock().unwrap().remove(&window_id);
        let Some(removed) = removed else { return };
        let live: Vec<Arc<Session>> = self.live.lock().unwrap().values().filter_map(Weak::upgrade).collect();
        for session in live {
            session.on_desktop_closed(&removed.workspace);
        }
    }

    fn broadcast(&self, message: Value) {
        for s in self.live_sessions() {
            s.send(message.clone());
        }
    }

    /// Shell output and exits: only to phones allowed to run commands.
    fn broadcast_shell(&self, message: Value) {
        for s in self.live_sessions().into_iter().filter(|s| s.scope().sees_shell()) {
            s.send(message.clone());
        }
    }

    pub fn current_theme(&self) -> Option<Value> {
        self.theme.lock().unwrap().clone()
    }

    pub fn set_theme(&self, mut theme: Value) {
        if let Some(obj) = theme.as_object_mut() {
            obj.insert("type".into(), json!("theme"));
        }
        *self.theme.lock().unwrap() = Some(theme.clone());
        self.broadcast(theme);
    }

    pub fn register_push(&self, token: String, privacy_mode: bool) {
        let trimmed = token.trim();
        if trimmed.is_empty() || (!trimmed.starts_with("ExponentPushToken[") && !trimmed.starts_with("ExpoPushToken[")) {
            return;
        }
        let targets = {
            let mut targets = self.push_targets.lock().unwrap();
            match targets.iter_mut().find(|t| t.token == trimmed) {
                Some(existing) if existing.privacy_mode == privacy_mode => return,
                Some(existing) => existing.privacy_mode = privacy_mode,
                None => targets.push(PushTarget { token: trimmed.to_owned(), privacy_mode }),
            }
            targets.clone()
        };
        // Only the push list changes; token and folder stay as saved.
        // `start` wrote the file; never create one here without the pairing token.
        let Some(mut saved) = std::fs::read(&self.state_file).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) else { return };
        saved.push_targets = targets;
        if let Ok(json) = serde_json::to_vec_pretty(&saved) {
            let _ = std::fs::write(&self.state_file, json);
        }
    }

    pub fn push_targets_snapshot(&self) -> Vec<PushTarget> {
        self.push_targets.lock().unwrap().clone()
    }

    /// Sends a lock-screen Expo Push notification directly to registered paired phones.
    /// Runs on a detached background thread so it never blocks Claude event streaming.
    pub fn send_expo_push(&self, title: &str, private_body: &str, full_body: &str, data: Value) {
        let targets = self.push_targets_snapshot();
        if targets.is_empty() {
            return;
        }
        let messages: Vec<Value> = targets
            .into_iter()
            .map(|t| {
                let body = if t.privacy_mode { private_body } else { full_body };
                json!({
                    "to": t.token,
                    "title": title,
                    "body": body,
                    "sound": "default",
                    "priority": "high",
                    "data": data,
                })
            })
            .collect();
        let payload = Value::Array(messages).to_string();
        std::thread::spawn(move || {
            let _ = std::process::Command::new("curl")
                .args([
                    "-sS",
                    "--max-time",
                    "10",
                    "-H",
                    "Accept: application/json",
                    "-H",
                    "Content-Type: application/json",
                    "-X",
                    "POST",
                    "https://exp.host/--/api/v2/push/send",
                    "-d",
                    &payload,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }

    /// Runs `command` in `cwd`; its output and exit go to every phone.
    pub fn exec(self: &Arc<Self>, id: &str, command: &str, cwd: &Path) {
        if command.trim().is_empty() {
            return;
        }
        let spawned = shell(command)
            .current_dir(cwd)
            .env("TERM", "dumb")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                self.broadcast_shell(json!({ "type": "execOutput", "id": id, "stream": "stderr", "data": e.to_string() }));
                self.broadcast_shell(json!({ "type": "execExit", "id": id, "code": 127, "signal": null }));
                return;
            }
        };
        self.runs.lock().unwrap().insert(id.to_owned(), Run { pid: child.id(), command: command.to_owned(), output: String::new() });
        let readers: Vec<_> = [
            child.stdout.take().map(|s| (Box::new(s) as Box<dyn Read + Send>, "stdout")),
            child.stderr.take().map(|s| (Box::new(s) as Box<dyn Read + Send>, "stderr")),
        ]
        .into_iter()
        .flatten()
        .map(|(mut stream, name)| {
            let (hub, id) = (self.clone(), id.to_owned());
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let data = String::from_utf8_lossy(&buf[..n]).into_owned();
                    append_output(&hub.runs, &id, &data);
                    hub.broadcast_shell(json!({ "type": "execOutput", "id": id, "stream": name, "data": data }));
                }
            })
        })
        .collect();
        let (hub, id) = (self.clone(), id.to_owned());
        std::thread::spawn(move || {
            // The last output first, then the exit.
            for r in readers {
                let _ = r.join();
            }
            let status = child.wait().ok();
            hub.runs.lock().unwrap().remove(&id);
            let (code, signal) = exit_of(status);
            hub.broadcast_shell(json!({ "type": "execExit", "id": id, "code": code, "signal": signal }));
        });
    }

    /// Ctrl-C for a command (stops it and what it started on Windows).
    pub fn kill_run(&self, id: &str) {
        let Some(pid) = self.runs.lock().unwrap().get(id).map(|r| r.pid) else { return };
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as i32, libc::SIGINT);
        }
        #[cfg(windows)]
        {
            let _ = crate::session::no_console_window(&mut std::process::Command::new("taskkill")).args(["/T", "/F", "/PID", &pid.to_string()]).output();
        }
    }

    fn stop_all_runs(&self) {
        for run in self.runs.lock().unwrap().values() {
            #[cfg(unix)]
            unsafe {
                libc::kill(run.pid as i32, libc::SIGTERM);
            }
            #[cfg(windows)]
            {
                let _ = crate::session::no_console_window(&mut std::process::Command::new("taskkill")).args(["/T", "/F", "/PID", &run.pid.to_string()]).output();
            }
        }
    }
}

fn exit_of(status: Option<std::process::ExitStatus>) -> (Value, Value) {
    let Some(status) = status else { return (Value::Null, Value::Null) };
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return (Value::Null, json!(format!("SIG{sig}")));
        }
    }
    (status.code().map_or(Value::Null, Value::from), Value::Null)
}

pub struct Bridge {
    relay: Relay,
    relay_config: Mutex<Option<RelayConfig>>,
    state_file: PathBuf,
    base_port: u16,
    hub: Arc<Hub>,
    folder: Mutex<PathBuf>,
    status: Arc<Mutex<Status>>,
    stop: Mutex<Option<Arc<AtomicBool>>>,
    sessions: Arc<Mutex<Vec<Weak<Session>>>>,
}

impl Bridge {
    /// `state_file` keeps the token and the folder between runs.
    pub fn new(state_file: impl Into<PathBuf>) -> Self {
        Self::with_port(state_file, PORT)
    }

    pub fn with_port(state_file: impl Into<PathBuf>, port: u16) -> Self {
        let state_file = state_file.into();
        let saved: Saved = std::fs::read(&state_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self {
            hub: Arc::new(Hub {
                port: AtomicU16::new(port),
                code: PairingCode::default(),
                token: Mutex::new(saved.token.clone().unwrap_or_else(new_token)),
                runs: Mutex::default(),
                live: Mutex::default(),
                phones: Mutex::default(),
                theme: Mutex::new(None),
                push_targets: Mutex::new(saved.push_targets),
                devices: Mutex::new(saved.devices),
                relay_on: AtomicBool::new(false),
                relay_url: Mutex::new(None),
                remote_pin_failures: Mutex::default(),
                desktop_windows: Mutex::default(),
                desktop_handler: Mutex::new(None),
                followed_chats: Mutex::default(),
                state_file: state_file.clone(),
            }),
            folder: Mutex::new(saved.folder.unwrap_or_else(crate::session::home)),
            relay: Relay::default(),
            relay_config: Mutex::new(saved.relay),
            status: Arc::new(Mutex::new(Status::Stopped)),
            stop: Mutex::new(None),
            sessions: Arc::default(),
            base_port: port,
            state_file,
        }
    }

    /// The port phones connect to (after `start`, the one it got).
    pub fn port(&self) -> u16 {
        self.hub.port.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn code(&self) -> &PairingCode {
        &self.hub.code
    }

    pub fn token(&self) -> String {
        self.hub.token()
    }

    /// Phones connected now (their addresses).
    pub fn phones(&self) -> Vec<String> {
        self.hub.phones.lock().unwrap().iter().map(|(_, a)| a.clone()).collect()
    }

    /// Paired phones, newest first.
    pub fn devices(&self) -> Vec<DeviceInfo> {
        let mut list = self.hub.devices();
        list.sort_by(|a, b| b.paired_at.cmp(&a.paired_at));
        list
    }

    pub fn revoke_device(&self, id: &str) {
        self.hub.revoke(id);
    }

    pub fn set_device_scope(&self, id: &str, scope: Scope) {
        self.hub.set_scope(id, scope);
    }

    /// The relay set up (on or not).
    pub fn relay_config(&self) -> Option<RelayConfig> {
        self.relay_config.lock().unwrap().clone()
    }

    pub fn relay_status(&self) -> RelayStatus {
        self.relay.status()
    }

    /// Sets up (or, with `None`, removes) the relay; on now if the bridge is.
    pub fn set_relay(&self, config: Option<RelayConfig>) -> Result<(), String> {
        if let Some(c) = &config {
            c.check()?;
        }
        *self.relay_config.lock().unwrap() = config;
        self.save();
        self.relay.stop();
        self.hub.relay_on.store(false, Ordering::SeqCst);
        *self.hub.relay_url.lock().unwrap() = None;
        if self.status() == Status::Listening {
            self.start_relay();
        }
        Ok(())
    }

    fn start_relay(&self) {
        if let Some(c) = self.relay_config() {
            self.hub.relay_on.store(true, Ordering::SeqCst);
            *self.hub.relay_url.lock().unwrap() = Some(c.phone_url());
            self.relay.start(c, self.port());
        }
    }

    /// Paired before (its token was saved), so it starts with the app.
    pub fn is_paired(&self) -> bool {
        self.saved().token.is_some()
    }

    pub fn folder(&self) -> PathBuf {
        self.folder.lock().unwrap().clone()
    }

    pub fn set_folder(&self, path: PathBuf) {
        *self.folder.lock().unwrap() = path;
        self.save();
    }

    /// Updates the desktop app's active theme and broadcasts it to every
    /// connected phone immediately.
    pub fn set_theme(&self, theme: Value) {
        self.hub.set_theme(theme);
    }

    /// Registers a callback that receives remote commands from connected phones
    /// (phone count changes, prompt sends, interrupts, permission answers).
    pub fn set_desktop_handler(&self, handler: impl Fn(DesktopCommand) + Send + Sync + 'static) {
        self.hub.set_desktop_handler(Arc::new(handler));
    }

    /// Publishes the live conversation & progress snapshot for a desktop window
    /// and immediately pushes diffs to phones viewing the same workspace.
    pub fn update_desktop_state(&self, window_id: u32, snapshot: DesktopWorkspaceSnapshot) {
        self.hub.update_desktop_state(window_id, snapshot);
    }

    /// Removes a closed desktop window from the live sync registry.
    pub fn remove_desktop_window(&self, window_id: u32) {
        self.hub.remove_desktop_window(window_id);
    }

    /// The link in the QR code a phone scans.
    pub fn pair_url(&self) -> String {
        let name = encode(&crate::net::host_name());
        let local = crate::net::local_host_name().map(|l| format!("&local={l}")).unwrap_or_default();
        let ts = crate::net::tailscale().map(|t| format!("&ts={}", t.host())).unwrap_or_default();
        let relay = self.relay_config().filter(|_| self.relay.is_on()).map(|r| format!("&relay={}", encode(&r.phone_url()))).unwrap_or_default();
        format!(
            "korupsi://pair?host={}&port={}&token={}&name={name}{local}{ts}{relay}",
            crate::net::lan_address(),
            self.port(),
            self.token()
        )
    }

    pub fn start_if_paired(&self) {
        if self.is_paired() {
            self.start();
        }
    }

    pub fn start(&self) {
        let mut stop_slot = self.stop.lock().unwrap();
        if stop_slot.is_some() {
            return;
        }
        self.save();
        // The asked port, else the next free one (another Korupsi, say the
        // macOS app, may hold it): the QR and the address follow.
        let mut found = None;
        let mut last_error = None;
        for port in self.base_port..self.base_port.saturating_add(PORT_TRIES) {
            match TcpListener::bind(("0.0.0.0", port)) {
                Ok(l) => {
                    found = Some((l, port));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => last_error = Some(format!("Ports {}–{} are in use.", self.base_port, port)),
                Err(e) => {
                    last_error = Some(e.to_string());
                    break;
                }
            }
        }
        let Some((listener, port)) = found else {
            *self.status.lock().unwrap() = Status::Failed(last_error.unwrap_or_default());
            return;
        };
        self.hub.port.store(port, Ordering::SeqCst);
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        *stop_slot = Some(stop.clone());
        *self.status.lock().unwrap() = Status::Listening;
        drop(stop_slot);
        self.start_relay();
        self.watch_widgets(stop.clone());
        let (hub, folder, sessions) = (self.hub.clone(), self.folder(), self.sessions.clone());
        std::thread::spawn(move || {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let id = NEXT.fetch_add(1, Ordering::Relaxed);
                        accept(stream, peer.ip().to_string(), id, &hub, folder.clone(), &sessions);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }

    /// Sends phones the agents' widgets again whenever `widgets.json` changes.
    /// Making its folder is what offers agents the tool.
    fn watch_widgets(&self, stop: Arc<AtomicBool>) {
        let _ = std::fs::create_dir_all(crate::widgets::dir());
        let hub = self.hub.clone();
        std::thread::spawn(move || {
            let mut last = crate::widgets::stamp();
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(2));
                let now = crate::widgets::stamp();
                if now != last {
                    last = now;
                    hub.broadcast(json!({ "type": "widgets", "widgets": crate::widgets::load() }));
                }
            }
        });
    }

    /// Stops listening, drops every phone and stops their commands.
    pub fn stop(&self) {
        self.relay.stop();
        self.hub.relay_on.store(false, Ordering::SeqCst);
        *self.hub.relay_url.lock().unwrap() = None;
        if let Some(stop) = self.stop.lock().unwrap().take() {
            stop.store(true, Ordering::SeqCst);
        }
        for s in self.sessions.lock().unwrap().drain(..).filter_map(|w| w.upgrade()) {
            s.close();
        }
        self.hub.stop_all_runs();
        *self.status.lock().unwrap() = Status::Stopped;
    }

    /// Forgets every paired phone: new token, new code.
    pub fn reset_pairing(&self) {
        let was_running = self.stop.lock().unwrap().is_some();
        self.stop();
        *self.hub.token.lock().unwrap() = new_token();
        self.hub.push_targets.lock().unwrap().clear();
        self.hub.devices.lock().unwrap().clear();
        let mut saved = self.saved();
        saved.token = None;
        saved.push_targets.clear();
        saved.devices.clear();
        self.write(&saved);
        self.hub.code.renew();
        if was_running {
            self.start();
        }
    }

    fn saved(&self) -> Saved {
        std::fs::read(&self.state_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn save(&self) {
        self.write(&Saved {
            token: Some(self.token()),
            folder: Some(self.folder()),
            push_targets: self.hub.push_targets_snapshot(),
            devices: self.hub.devices.lock().unwrap().clone(),
            relay: self.relay_config(),
        });
    }

    fn write(&self, saved: &Saved) {
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(saved) {
            let _ = std::fs::write(&self.state_file, json);
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Percent-encodes a pairing link's value.
fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn accept(stream: TcpStream, peer: String, id: u64, hub: &Arc<Hub>, folder: PathBuf, sessions: &Arc<Mutex<Vec<Weak<Session>>>>) {
    let Ok(reader) = stream.try_clone() else { return };
    let session = Session::new(id, peer, stream, hub.clone(), folder);
    {
        let mut list = sessions.lock().unwrap();
        list.retain(|w| w.strong_count() > 0);
        list.push(Arc::downgrade(&session));
    }
    let hub = hub.clone();
    std::thread::spawn(move || {
        session.run(reader);
        hub.remove_live(id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relayed_connections_cant_use_the_shared_key() {
        let dir = std::env::temp_dir().join(format!("korupsi-relay-admit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let b = Bridge::with_port(dir.join("phone.json"), 1);
        b.save();
        b.hub.relay_on.store(true, Ordering::SeqCst);
        let shared = b.token();
        assert!(b.hub.admit(&shared, None, true, "x", true).is_none(), "a photographed QR code doesn't pair from afar");
        let (code, _) = b.code().current();
        let own = b.hub.admit("", Some(&code), true, "Phone", true).unwrap().new_token.unwrap();
        assert!(b.hub.admit(&own, None, true, "", true).is_some(), "a phone's own token works from anywhere");
        for _ in 0..crate::relay::REMOTE_PIN_LIMIT {
            assert!(b.hub.admit("", Some("nope"), true, "x", true).is_none());
        }
        let (code, _) = b.code().current();
        assert!(b.hub.admit("", Some(&code), true, "x", true).is_none(), "code pairing from afar pauses");
        assert!(b.hub.admit("", Some(&code), true, "x", false).is_some(), "the local network still pairs");
        std::fs::remove_dir_all(&dir).ok();
    }
}
