//! One connected phone, as `PhoneSession.swift`: its folder, its Claude
//! Code process (`claude -p` in stream-json, resumed after an interrupt or
//! a model change), the transcript it follows, and shell commands (which
//! belong to the bridge: they outlive a phone's connection).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};

use crate::bridge::Hub;
use crate::codec;
use crate::desktop::{canonical_workspace, DesktopCommand, DesktopLiveChat, DesktopWorkspaceSnapshot};
use crate::devices::Scope;
use crate::history;

const MAX_MESSAGE: usize = 8 << 20;
const MAX_RUN_OUTPUT: usize = 50_000;
const IMAGE_TYPES: &[&str] = &["image/jpeg", "image/png", "image/gif", "image/webp"];

struct Claude {
    child: Child,
    stdin: Option<ChildStdin>,
}

struct State {
    cwd: PathBuf,
    claude: Option<Claude>,
    claude_session_id: Option<String>,
    turn_running: bool,
    model: Option<String>,
    permission_mode: String,
    tail: Option<Arc<AtomicBool>>,
    dir_watch: Option<Arc<AtomicBool>>,
    watching_desktop: bool,
    awaiting_desktop_new_chat: bool,
    last_desktop_chat: Option<DesktopLiveChat>,
    last_pushed_sessions: Option<(Vec<Value>, Option<String>)>,
}

pub(crate) struct Session {
    pub id: u64,
    /// The phone's address, listed once it's past the handshake.
    peer: String,
    stream: Mutex<TcpStream>,
    closed: AtomicBool,
    upgraded: AtomicBool,
    client_active: AtomicBool,
    /// The paired device this is, and what it may do (set at the handshake).
    who: Mutex<(String, Scope)>,
    state: Mutex<State>,
    hub: Arc<Hub>,
}

impl Session {
    pub fn new(id: u64, peer: String, stream: TcpStream, hub: Arc<Hub>, folder: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            id,
            peer,
            stream: Mutex::new(stream),
            closed: AtomicBool::new(false),
            upgraded: AtomicBool::new(false),
            client_active: AtomicBool::new(true),
            who: Mutex::new((String::new(), Scope::View)),
            state: Mutex::new(State {
                cwd: folder,
                claude: None,
                claude_session_id: None,
                turn_running: false,
                model: None,
                permission_mode: "acceptEdits".into(),
                tail: None,
                dir_watch: None,
                watching_desktop: false,
                awaiting_desktop_new_chat: false,
                last_desktop_chat: None,
                last_pushed_sessions: None,
            }),
            hub,
        })
    }

    /// Reads until the phone leaves. Returns whether it got past the handshake.
    pub fn run(self: &Arc<Self>, mut reader: TcpStream) -> bool {
        let mut inbox = Vec::new();
        let mut partial = Vec::new();
        let mut buf = vec![0u8; 256 * 1024];
        // A connection that never finishes its handshake is dropped.
        let _ = reader.set_read_timeout(Some(Duration::from_secs(10)));
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            inbox.extend_from_slice(&buf[..n]);
            if !self.upgraded.load(Ordering::SeqCst) {
                let Some((request, used)) = codec::parse_request(&inbox) else {
                    if inbox.len() > 16 * 1024 {
                        break;
                    }
                    continue;
                };
                inbox.drain(..used);
                if !self.handshake(&request) {
                    break;
                }
                let _ = reader.set_read_timeout(None);
            }
            loop {
                match codec::take_frame(&mut inbox, MAX_MESSAGE) {
                    Ok(Some(frame)) => match frame.opcode {
                        codec::PING => self.write(&codec::frame(codec::PONG, &frame.payload)),
                        codec::CLOSE => {
                            self.write(&codec::frame(codec::CLOSE, &[]));
                            self.close();
                            return true;
                        }
                        codec::TEXT | codec::CONTINUATION => {
                            partial.extend_from_slice(&frame.payload);
                            if partial.len() > MAX_MESSAGE {
                                self.close();
                                return true;
                            }
                            if frame.fin {
                                let message = std::mem::take(&mut partial);
                                self.handle(&message);
                            }
                        }
                        _ => {}
                    },
                    Ok(None) => break,
                    Err(codec::TooLarge) => {
                        self.close();
                        return true;
                    }
                }
            }
            if self.closed.load(Ordering::SeqCst) {
                break;
            }
        }
        let upgraded = self.upgraded.load(Ordering::SeqCst);
        self.close();
        upgraded
    }

    fn handshake(self: &Arc<Self>, request: &codec::Request) -> bool {
        // A paired phone sends its own token; a new one sends the code shown
        // on the computer or the QR's shared token, and gets a token back.
        let q = |k: &str| request.query.get(k).map_or("", String::as_str);
        let fresh = q("v").parse::<u32>().unwrap_or(0) >= 2;
        let pin = request.query.get("pin").map(String::as_str);
        let name = if q("device").is_empty() { self.peer.as_str() } else { q("device") };
        // Through the relay, connections arrive on loopback.
        let remote = self.hub.relay_on.load(Ordering::SeqCst) && (self.peer == "127.0.0.1" || self.peer == "::1");
        let Some(admitted) = self.hub.admit(q("token"), pin, fresh, name, remote) else {
            self.write(&codec::reject_response("401 Unauthorized"));
            return false;
        };
        let scope = admitted.scope;
        *self.who.lock().unwrap() = (admitted.device.clone(), scope);
        let Some(response) = codec::accept_response(request) else {
            self.write(&codec::reject_response("400 Bad Request"));
            return false;
        };
        self.write(&response);
        self.upgraded.store(true, Ordering::SeqCst);
        let name = crate::net::host_name();
        if let Some(token) = admitted.new_token {
            self.send(json!({ "type": "paired", "token": token, "port": self.hub.port.load(std::sync::atomic::Ordering::SeqCst), "name": name }));
        }
        let (cwd, mode, model) = {
            let s = self.state.lock().unwrap();
            (s.cwd.clone(), s.permission_mode.clone(), s.model.clone())
        };
        let mut welcome = json!({
            "type": "welcome", "hostname": name, "cwd": cwd, "home": home(),
            "claude": claude_binary().is_some(), "permissionMode": mode,
            "permissionModes": permission_modes(), "model": model.unwrap_or_else(|| "default".into()),
            "address": crate::net::lan_address().to_string(), "localHost": crate::net::local_host_name(),
            "tailscale": crate::net::tailscale().map(|t| t.host()), "scope": scope.as_str(),
            "relay": self.hub.relay_url(),
            // The agents' Home Screen widgets.
            "widgets": crate::widgets::load(),
            // How busy it is, for picking where a task goes.
            "load": crate::net::load(),
        });
        if let Some(theme) = self.hub.current_theme() {
            if let Some(obj) = welcome.as_object_mut() {
                obj.insert("theme".into(), theme);
            }
        }
        self.send(welcome);
        self.hub.add_live(self, &self.peer);
        self.start_dir_watch();
        if !scope.sees_shell() {
            return true;
        }
        let runs: Vec<Value> = self
            .hub
            .runs
            .lock()
            .unwrap()
            .iter()
            .map(|(id, r)| json!({ "id": id, "command": r.command, "output": r.output }))
            .collect();
        self.send(json!({ "type": "runs", "runs": runs }));
        true
    }

    /// The paired device's id.
    pub fn device(&self) -> String {
        self.who.lock().unwrap().0.clone()
    }

    pub fn scope(&self) -> Scope {
        self.who.lock().unwrap().1
    }

    /// The desktop changed what this phone may do; it hears about it.
    pub fn set_scope(&self, scope: Scope) {
        self.who.lock().unwrap().1 = scope;
        self.send(json!({ "type": "scope", "scope": scope.as_str() }));
    }

    /// True when this phone is connected, in the foreground, and has chat `id`
    /// open — it shows the result itself, so no lock-screen push is needed.
    pub fn shows_in_foreground(&self, id: &str) -> bool {
        if self.closed.load(Ordering::SeqCst) || !self.client_active.load(Ordering::SeqCst) {
            return false;
        }
        self.state.lock().unwrap().claude_session_id.as_deref() == Some(id)
    }

    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop_tail();
        self.stop_dir_watch();
        self.finish_in_background();
        self.hub.remove_live(self.id);
        let _ = self.stream.lock().unwrap().shutdown(Shutdown::Both);
    }

    fn write(&self, bytes: &[u8]) {
        let _ = self.stream.lock().unwrap().write_all(bytes);
    }

    pub fn send(&self, message: Value) {
        self.send_raw(message.to_string().as_bytes());
    }

    fn send_raw(&self, json: &[u8]) {
        if self.upgraded.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst) {
            self.write(&codec::frame(codec::TEXT, json));
        }
    }

    fn error(&self, message: impl Into<String>) {
        self.send(json!({ "type": "error", "message": message.into() }));
    }

    fn handle(self: &Arc<Self>, data: &[u8]) {
        let Ok(msg) = serde_json::from_slice::<Value>(data) else { return self.error("Invalid JSON") };
        let Some(kind) = msg["type"].as_str() else { return self.error("Invalid JSON") };
        let scope = self.scope();
        if !scope.allows(kind) {
            return self.error(format!("This phone has {} on this computer. Change it in Connect Phone on the computer.", scope.label()));
        }
        let text = |key: &str| match &msg[key] {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        };
        match kind {
            "chat" => self.chat(&text("text"), msg["attachments"].as_array().cloned().unwrap_or_default()),
            "setModel" => self.set_model(&text("model")),
            "setMode" => self.set_mode(&text("mode")),
            "permission" => self.answer_permission(&msg),
            "listSessions" => self.send_sessions(),
            "listProjects" => self.send_projects(),
            "openSession" => self.open_session(&text("id")),
            "interrupt" => self.interrupt(),
            "newChat" => {
                {
                    let mut s = self.state.lock().unwrap();
                    s.watching_desktop = false;
                    s.awaiting_desktop_new_chat = false;
                    s.last_desktop_chat = None;
                }
                self.stop_claude(true);
            }
            "exec" => {
                let cwd = self.state.lock().unwrap().cwd.clone();
                self.hub.exec(&text("id"), &text("command"), &cwd)
            }
            "kill" => self.hub.kill_run(&text("id")),
            "setCwd" => self.set_cwd(&text("cwd")),
            "listDir" => {
                let path = msg["path"].as_str().map(str::to_owned).unwrap_or_else(|| self.state.lock().unwrap().cwd.to_string_lossy().into());
                self.list_dir(&path)
            }
            "registerPush" => {
                let tok = text("expoPushToken");
                let privacy = msg["privacyMode"].as_bool().unwrap_or(true);
                self.hub.register_push(tok, privacy);
            }
            "appState" => {
                let active = msg["active"].as_bool().unwrap_or(true);
                self.client_active.store(active, Ordering::SeqCst);
            }
            "listPrs" | "prDetail" | "prReview" => self.pull_requests(kind, &msg),
            "moreHistory" => self.more_history(&text("id"), msg["have"].as_u64().unwrap_or(0) as usize),
            "pinSession" => self.pin_session(&text("id"), msg["pinned"].as_bool().unwrap_or(true)),
            "ping" => self.send(json!({ "type": "pong" })),
            other => self.error(format!("Unknown message {other}")),
        }
    }

    // ── Live Desktop Sync ────────────────────────────────────────────────

    fn send_sessions(&self) {
        let cwd = self.state.lock().unwrap().cwd.clone();
        if let Some(snap) = self.hub.desktop_snapshot_for(&cwd) {
            let current = {
                let mut s = self.state.lock().unwrap();
                let cur = s.claude_session_id.clone().or_else(|| snap.current.clone());
                s.last_pushed_sessions = Some((snap.sessions.clone(), cur.clone()));
                cur
            };
            self.send(json!({ "type": "sessions", "sessions": snap.sessions, "current": current }));
            return;
        }
        let current = self.state.lock().unwrap().claude_session_id.clone();
        let sessions = history::list_sessions(&home(), &cwd);
        self.state.lock().unwrap().last_pushed_sessions = Some((sessions.clone(), current.clone()));
        self.send(json!({ "type": "sessions", "sessions": sessions, "current": current }));
    }

    fn send_projects(&self) {
        let mut projects = history::list_projects(&home());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        for ws in self.hub.desktop_workspaces() {
            let ws_str = ws.to_string_lossy().into_owned();
            if !projects.iter().any(|p| {
                p["path"]
                    .as_str()
                    .is_some_and(|existing| canonical_workspace(Path::new(existing)) == ws)
            }) {
                projects.insert(0, json!({ "path": ws_str, "timestamp": now }));
            }
        }
        projects.truncate(30);
        self.send(json!({ "type": "projects", "projects": projects }));
    }

    /// Called by `Hub` whenever a desktop window publishes an updated `_phone` snapshot.
    pub fn on_desktop_update(&self, snapshot: &DesktopWorkspaceSnapshot) {
        if self.closed.load(Ordering::SeqCst) || !self.upgraded.load(Ordering::SeqCst) {
            return;
        }
        let cwd = self.state.lock().unwrap().cwd.clone();
        if canonical_workspace(&cwd) != snapshot.workspace {
            return;
        }

        // 1. Push updated chat list if it changed since last push to this phone.
        let sessions_msg = {
            let mut s = self.state.lock().unwrap();
            let current = s.claude_session_id.clone().or_else(|| snapshot.current.clone());
            let next_key = (snapshot.sessions.clone(), current.clone());
            if s.last_pushed_sessions.as_ref() != Some(&next_key) {
                s.last_pushed_sessions = Some(next_key);
                Some(json!({ "type": "sessions", "sessions": snapshot.sessions, "current": current }))
            } else {
                None
            }
        };
        if let Some(msg) = sessions_msg {
            self.send(msg);
        }

        // 2. If this phone started a new chat via desktop, bind to the active live tab.
        let target_id = {
            let mut s = self.state.lock().unwrap();
            if s.awaiting_desktop_new_chat {
                if let Some(ref cur) = snapshot.current {
                    if snapshot.live_chats.get(cur).is_some_and(|c| c.running || !c.items.is_empty()) {
                        s.claude_session_id = Some(cur.clone());
                        s.awaiting_desktop_new_chat = false;
                        s.watching_desktop = true;
                    }
                }
            }
            s.claude_session_id.clone()
        };

        let Some(sid) = target_id else { return };

        // 3. Push live conversation snapshot & progress if this phone's open chat is live on desktop.
        if let Some(live) = snapshot.find_live_chat(&sid) {
            self.hub.follow_chat(&live.id);
            let (changed, promoted_from, should_stop_tail) = {
                let mut s = self.state.lock().unwrap();
                // Do not clobber a phone-owned local `claude -p` turn.
                if s.claude.is_some() {
                    return;
                }
                let promoted_from = if live.id != sid {
                    s.claude_session_id = Some(live.id.clone());
                    Some(sid.clone())
                } else {
                    live.promoted_from.clone()
                };
                s.watching_desktop = true;
                let changed = s.last_desktop_chat.as_ref() != Some(live);
                let should_stop_tail = s.tail.is_some();
                if changed {
                    s.last_desktop_chat = Some(live.clone());
                }
                (changed, promoted_from, should_stop_tail)
            };
            if should_stop_tail {
                self.stop_tail();
            }
            if changed {
                self.send_desktop_chat_snapshot(live, promoted_from.as_deref());
                self.send(json!({ "type": "busy", "busy": live.running }));
            }
        } else {
            // The chat was closed on desktop while this phone was watching it.
            let was_running = {
                let mut s = self.state.lock().unwrap();
                if !s.watching_desktop {
                    return;
                }
                s.watching_desktop = false;
                s.last_desktop_chat.take().is_some_and(|c| c.running)
            };
            if was_running {
                self.send(json!({ "type": "busy", "busy": false }));
            }
        }
    }

    pub fn on_desktop_closed(&self, workspace: &Path) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let was_watching = {
            let mut s = self.state.lock().unwrap();
            if canonical_workspace(&s.cwd) != workspace || !s.watching_desktop {
                return;
            }
            s.watching_desktop = false;
            s.awaiting_desktop_new_chat = false;
            s.last_desktop_chat.take().is_some_and(|c| c.running)
        };
        if was_watching {
            self.send(json!({ "type": "busy", "busy": false }));
        }
    }

    fn send_desktop_chat_snapshot(&self, live: &DesktopLiveChat, promoted_from: Option<&str>) {
        let mut msg = json!({
            "type": "chatSnapshot",
            "id": live.id,
            "title": live.title,
            "items": live.items,
            "busy": live.running,
            "waiting": live.waiting,
            "live": true,
        });
        if let Some(from) = promoted_from {
            msg["promotedFrom"] = json!(from);
        }
        if let Some(ref status) = live.status {
            msg["statusText"] = json!(status);
        }
        if let Some(ref engine) = live.engine {
            msg["engine"] = json!(engine);
        }
        self.send(msg);
    }

    /// Watches the project's transcript folders on disk when no desktop window
    /// owns `cwd`, pushing updated `sessions` lists automatically.
    fn start_dir_watch(self: &Arc<Self>) {
        self.stop_dir_watch();
        let stop = Arc::new(AtomicBool::new(false));
        let cwd = {
            let mut s = self.state.lock().unwrap();
            s.dir_watch = Some(stop.clone());
            s.cwd.clone()
        };
        let session = self.clone();
        std::thread::spawn(move || {
            let mut last = history::dir_fingerprint(&home(), &cwd);
            while !stop.load(Ordering::SeqCst) && !session.closed.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1500));
                if stop.load(Ordering::SeqCst) || session.closed.load(Ordering::SeqCst) {
                    break;
                }
                // Live desktop sync handles pushing when desktop owns this workspace.
                if session.hub.desktop_snapshot_for(&cwd).is_some() {
                    continue;
                }
                let next = history::dir_fingerprint(&home(), &cwd);
                if next != last {
                    last = next;
                    session.send_sessions();
                }
            }
        });
    }

    fn stop_dir_watch(&self) {
        if let Some(stop) = self.state.lock().unwrap().dir_watch.take() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    // ── Claude Code ──────────────────────────────────────────────────────

    fn chat(self: &Arc<Self>, text: &str, attachments: Vec<Value>) {
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        // Full desktop integration: when the desktop app has this workspace open,
        // route the prompt through desktop's Makelar Code engine so both desktop
        // and mobile stay 100% in sync across every engine (Claude, Codex,
        // Antigravity, Grok, API, ACP).
        let (cwd, session_id) = {
            let s = self.state.lock().unwrap();
            (s.cwd.clone(), s.claude_session_id.clone())
        };
        if self.hub.has_desktop_handler() && self.hub.desktop_snapshot_for(&cwd).is_some() {
            let mut saved_files = Vec::new();
            for file in &attachments {
                let Some(data) = file["data"].as_str() else { continue };
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else { continue };
                let name = file["name"].as_str().unwrap_or("file");
                if let Some(path) = self.save_upload(&bytes, name) {
                    saved_files.push(path);
                }
            }
            self.stop_tail();
            {
                let mut s = self.state.lock().unwrap();
                if let Some(mut c) = s.claude.take() {
                    let _ = c.child.kill();
                    let _ = c.child.wait();
                }
                s.turn_running = false;
                s.watching_desktop = true;
                s.awaiting_desktop_new_chat = session_id.is_none();
            }
            self.hub.notify_desktop(DesktopCommand::SendChat {
                workspace: canonical_workspace(&cwd),
                session_id,
                text: text.to_owned(),
                files: saved_files,
            });
            self.send(json!({ "type": "busy", "busy": true }));
            return;
        }
        if claude_binary().is_none() {
            return self.error("Claude Code is not installed on this computer.");
        }
        let mut content = Vec::new();
        let mut files = Vec::new();
        for file in &attachments {
            let Some(data) = file["data"].as_str() else { continue };
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else { continue };
            let mime = file["mimeType"].as_str().unwrap_or("");
            if IMAGE_TYPES.contains(&mime) {
                content.push(json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } }));
            } else if let Some(path) = self.save_upload(&bytes, file["name"].as_str().unwrap_or("file")) {
                files.push(path);
            }
        }
        let mut prompt = text.to_owned();
        if !files.is_empty() {
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str("Attached files:\n");
            prompt.push_str(&files.iter().map(|f| format!("- {}", f.display())).collect::<Vec<_>>().join("\n"));
        }
        if !prompt.is_empty() {
            content.push(json!({ "type": "text", "text": prompt }));
        }
        // From here this phone's own Claude writes the chat; it streams already.
        self.stop_tail();
        if self.state.lock().unwrap().claude.is_none() {
            self.start_claude();
        }
        self.write_claude(&json!({ "type": "user", "message": { "role": "user", "content": content } }));
        self.state.lock().unwrap().turn_running = true;
        self.send(json!({ "type": "busy", "busy": true }));
    }

    fn save_upload(&self, bytes: &[u8], name: &str) -> Option<PathBuf> {
        let dir = uploads().join(crate::pairing::new_token());
        let safe = Path::new(name).file_name().map(|n| n.to_string_lossy().replace(':', "-")).filter(|n| !n.is_empty());
        let path = dir.join(safe.unwrap_or_else(|| "file".into()));
        match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, bytes)) {
            Ok(()) => Some(path),
            Err(e) => {
                self.error(format!("Couldn't save {name}: {e}"));
                None
            }
        }
    }

    fn write_claude(&self, message: &Value) {
        let mut s = self.state.lock().unwrap();
        if let Some(stdin) = s.claude.as_mut().and_then(|c| c.stdin.as_mut()) {
            let _ = stdin.write_all(format!("{message}\n").as_bytes()).and_then(|_| stdin.flush());
        }
    }

    fn send_settings(&self) {
        let s = self.state.lock().unwrap();
        let model = s.model.clone().unwrap_or_else(|| "default".into());
        let mode = s.permission_mode.clone();
        drop(s);
        self.send(json!({ "type": "settings", "model": model, "permissionMode": mode }));
    }

    /// A new model needs a new process; the conversation resumes in it.
    fn set_model(&self, name: &str) {
        let next = (!name.is_empty() && name != "default").then(|| name.to_owned());
        let changed = {
            let mut s = self.state.lock().unwrap();
            let changed = s.model != next;
            s.model = next;
            changed
        };
        if changed && self.state.lock().unwrap().claude.is_some() {
            self.stop_claude(false);
        }
        self.send_settings();
    }

    fn set_mode(&self, mode: &str) {
        if !permission_modes().iter().any(|m| m == mode) {
            return self.error(format!("Unknown mode {mode}"));
        }
        self.state.lock().unwrap().permission_mode = mode.to_owned();
        self.write_claude(&json!({
            "type": "control_request", "request_id": crate::pairing::new_token(),
            "request": { "subtype": "set_permission_mode", "mode": mode },
        }));
        self.send_settings();
    }

    /// The phone's answer to a `can_use_tool` request Claude sent it.
    fn answer_permission(&self, msg: &Value) {
        let Some(id) = msg["requestId"].as_str() else { return };
        let (watching_desktop, has_local_claude, cwd, session_id) = {
            let s = self.state.lock().unwrap();
            (s.watching_desktop, s.claude.is_some(), s.cwd.clone(), s.claude_session_id.clone())
        };
        if watching_desktop && !has_local_claude {
            self.hub.notify_desktop(DesktopCommand::AnswerPermission {
                workspace: canonical_workspace(&cwd),
                session_id,
                request_id: id.to_owned(),
                allow: msg["allow"] == true,
            });
            return;
        }
        let response = if msg["allow"] == true {
            json!({ "behavior": "allow", "updatedInput": msg.get("input").cloned().unwrap_or(json!({})) })
        } else {
            json!({ "behavior": "deny", "message": msg["message"].as_str().unwrap_or("The user declined this from their phone.") })
        };
        self.write_claude(&json!({ "type": "control_response", "response": { "subtype": "success", "request_id": id, "response": response } }));
    }

    fn start_claude(self: &Arc<Self>) {
        let Some(binary) = claude_binary() else { return };
        let (cwd, mode, model, resume) = {
            let s = self.state.lock().unwrap();
            (s.cwd.clone(), s.permission_mode.clone(), s.model.clone(), s.claude_session_id.clone())
        };
        let _ = std::fs::create_dir_all(uploads());
        let mut args: Vec<String> = [
            "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--permission-prompt-tool", "stdio", "--permission-mode", &mode,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        args.extend(["--add-dir".into(), uploads().to_string_lossy().into_owned()]);
        if let Some(m) = model {
            args.extend(["--model".into(), m]);
        }
        if let Some(id) = resume {
            args.extend(["--resume".into(), id]);
        }
        let mut child = match login_shell(&binary, &args)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return self.error(format!("Couldn't start Claude: {e}")),
        };
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take();
        let pid = child.id();
        self.state.lock().unwrap().claude = Some(Claude { child, stdin });
        let session = self.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                session.claude_line(&line);
            }
            // Ended: reap it, if it's still the current one.
            let status = {
                let mut s = session.state.lock().unwrap();
                if s.claude.as_ref().is_some_and(|c| c.child.id() == pid) {
                    let mut c = s.claude.take().unwrap();
                    s.turn_running = false;
                    c.child.wait().ok()
                } else {
                    None
                }
            };
            session.send(json!({ "type": "busy", "busy": false }));
            if let Some(code) = status.and_then(|s| s.code()).filter(|c| *c != 0) {
                session.error(format!("Claude exited ({code})"));
            }
        });
    }

    fn claude_line(&self, line: &[u8]) {
        let Ok(event) = serde_json::from_slice::<Value>(line) else { return };
        let kind = event["type"].as_str().unwrap_or("");
        {
            let mut s = self.state.lock().unwrap();
            if kind == "result" {
                s.turn_running = false;
            }
            if let Some(id) = event["session_id"].as_str() {
                s.claude_session_id = Some(id.to_owned());
            }
        }
        let should_push = self.closed.load(Ordering::SeqCst) || !self.client_active.load(Ordering::SeqCst);
        if should_push && (kind == "result" || kind == "control_request") {
            let (folder, sid) = {
                let s = self.state.lock().unwrap();
                let f = s.cwd.file_name().and_then(|n| n.to_str()).unwrap_or("Korupsi").to_owned();
                (f, s.claude_session_id.clone())
            };
            if kind == "result" {
                let is_err = event["is_error"].as_bool().unwrap_or(false);
                let title = if is_err { format!("Korupsi ({folder}) — Error") } else { format!("Korupsi ({folder}) — Answer ready") };
                let private_body = if is_err { "Turn stopped with an error." } else { "Your question is done. Tap to view." };
                let preview = event["result"].as_str().unwrap_or(private_body).trim();
                let full_body: String = preview.chars().take(140).collect();
                self.hub.send_expo_push(
                    &title,
                    private_body,
                    if full_body.is_empty() { private_body } else { &full_body },
                    json!({ "kind": "result", "sessionId": sid }),
                );
            } else if event["request"]["subtype"].as_str() == Some("can_use_tool") {
                let tool = event["request"]["tool_name"].as_str().unwrap_or("tool");
                self.hub.send_expo_push(
                    &format!("Korupsi ({folder}) — Approval needed"),
                    &format!("Approve {tool}?"),
                    &format!("Claude wants to run {tool}. Tap to approve or deny."),
                    json!({ "kind": "permission", "sessionId": sid, "tool": tool }),
                );
            }
        }
        if self.closed.load(Ordering::SeqCst) {
            match kind {
                // Nobody can approve this any more.
                "control_request" => self.answer_permission(&json!({
                    "requestId": event["request_id"], "allow": false,
                    "message": "The phone disconnected, so nobody could approve this.",
                })),
                // The turn the phone started is done: let Claude go.
                "result" => {
                    if let Some(c) = self.state.lock().unwrap().claude.as_mut() {
                        c.stdin = None;
                    }
                }
                _ => {}
            }
            return;
        }
        // Forward the event as-is, without re-encoding it.
        let mut message = br#"{"type":"claude","event":"#.to_vec();
        message.extend_from_slice(line);
        message.push(b'}');
        self.send_raw(&message);
        if kind == "result" {
            self.send(json!({ "type": "busy", "busy": false }));
        }
    }

    fn interrupt(&self) {
        let (pid, watching_desktop, cwd, session_id) = {
            let s = self.state.lock().unwrap();
            (
                s.claude.as_ref().map(|c| c.child.id()),
                s.watching_desktop,
                s.cwd.clone(),
                s.claude_session_id.clone(),
            )
        };
        if pid.is_none() && watching_desktop {
            self.hub.notify_desktop(DesktopCommand::Interrupt {
                workspace: canonical_workspace(&cwd),
                session_id,
            });
            return;
        }
        let Some(pid) = pid else { return };
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as i32, libc::SIGINT);
        }
        // No Ctrl-C for a windowless child on Windows: stop it; the next
        // prompt resumes the conversation.
        #[cfg(not(unix))]
        {
            let _ = pid;
            self.stop_claude(false);
        }
    }

    /// The phone left: a turn it started keeps going (and is saved in the
    /// transcript); otherwise Claude stops now.
    fn finish_in_background(&self) {
        let mut s = self.state.lock().unwrap();
        if !s.turn_running {
            if let Some(mut c) = s.claude.take() {
                let _ = c.child.kill();
                let _ = c.child.wait();
            }
        }
    }

    fn stop_claude(&self, forget: bool) {
        self.stop_claude_inner(forget, true);
    }

    fn stop_claude_inner(&self, forget: bool, notify_idle: bool) {
        self.stop_tail();
        {
            let mut s = self.state.lock().unwrap();
            if let Some(mut c) = s.claude.take() {
                let _ = c.child.kill();
                let _ = c.child.wait();
            }
            s.turn_running = false;
            if forget {
                s.claude_session_id = None;
            }
        }
        if notify_idle {
            self.send(json!({ "type": "busy", "busy": false }));
        }
    }

    // ── History ──────────────────────────────────────────────────────────

    /// Continues a saved or live desktop chat: if open in the desktop app,
    /// streams live items & progress directly; otherwise replays the transcript
    /// from disk (across all engine folders) with accurate initial busy state
    /// and tails new lines.
    fn open_session(self: &Arc<Self>, id: &str) {
        let cwd = self.state.lock().unwrap().cwd.clone();
        if let Some(live) = self.hub.desktop_live_chat(&cwd, id) {
            self.stop_claude_inner(true, false);
            let promoted_from = if live.id != id { Some(id) } else { live.promoted_from.as_deref() };
            {
                let mut s = self.state.lock().unwrap();
                s.claude_session_id = Some(live.id.clone());
                s.watching_desktop = true;
                s.awaiting_desktop_new_chat = false;
                s.last_desktop_chat = Some(live.clone());
            }
            self.send_desktop_chat_snapshot(&live, promoted_from);
            self.send(json!({ "type": "busy", "busy": live.running }));
            return;
        }
        let path = history::find_session_file(&home(), &cwd, id);
        let Some((path, data)) = path.and_then(|p| std::fs::read(&p).ok().map(|d| (p, d))) else {
            return self.error("That chat isn't on this computer any more.");
        };
        self.stop_claude_inner(true, false);
        {
            let mut s = self.state.lock().unwrap();
            s.claude_session_id = Some(id.to_owned());
            s.watching_desktop = false;
            s.awaiting_desktop_new_chat = false;
            s.last_desktop_chat = None;
        }
        // A trailing half-written line is left for the tail to finish.
        let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let busy = history::initial_busy(&path, &data[..end]);
        let (events, more) = history::replay_page(&data[..end], 0);
        self.send(json!({ "type": "history", "id": id, "events": events, "more": more }));
        self.send(json!({ "type": "busy", "busy": busy }));
        self.start_tail(path, id.to_owned(), end as u64);
    }

    /// PR review from the phone: `gh` runs off the socket's
    /// thread, and its answer comes back as `prs`, `prDetail` or `prReviewed`.
    fn pull_requests(self: &Arc<Self>, kind: &str, msg: &Value) {
        let cwd = self.state.lock().unwrap().cwd.clone();
        let number = msg["number"].as_u64().unwrap_or(0);
        let (kind, action, body) = (kind.to_owned(), msg["action"].as_str().unwrap_or("").to_owned(), msg["body"].as_str().unwrap_or("").to_owned());
        let session = self.clone();
        std::thread::spawn(move || {
            let reply = match kind.as_str() {
                "listPrs" => match crate::pr::gh(&cwd, &crate::pr::list_args()).and_then(|raw| crate::pr::parse_list(&raw)) {
                    Ok(prs) => json!({ "type": "prs", "prs": prs }),
                    Err(e) => json!({ "type": "prs", "prs": [], "error": e }),
                },
                "prDetail" => match crate::pr::detail(&cwd, number) {
                    Ok(pr) => json!({ "type": "prDetail", "pr": pr }),
                    Err(e) => json!({ "type": "prDetail", "number": number, "error": e }),
                },
                _ => match crate::pr::review_args(number, &action, &body).and_then(|args| crate::pr::gh(&cwd, &args)) {
                    Ok(_) => json!({ "type": "prReviewed", "number": number, "action": action, "ok": true }),
                    Err(e) => json!({ "type": "prReviewed", "number": number, "action": action, "ok": false, "error": e }),
                },
            };
            session.send(reply);
        });
    }

    /// *Show more* on an old chat: the page before the `have`
    /// messages the phone already shows.
    fn more_history(&self, id: &str, have: usize) {
        let cwd = self.state.lock().unwrap().cwd.clone();
        let Some(data) = history::find_session_file(&home(), &cwd, id).and_then(|p| std::fs::read(p).ok()) else {
            return self.error("That chat isn't on this computer any more.");
        };
        let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let (events, more) = history::replay_page(&data[..end], have);
        self.send(json!({ "type": "historyMore", "id": id, "events": events, "more": more }));
    }

    /// Pins or unpins a chat from the phone's title menu; the
    /// pins live in the desktop's sidebar, so its window must be open.
    fn pin_session(&self, id: &str, pinned: bool) {
        let cwd = self.state.lock().unwrap().cwd.clone();
        if id.is_empty() || self.hub.desktop_snapshot_for(&cwd).is_none() {
            return self.error("Open this folder in Korupsi on your computer to pin chats.");
        }
        self.hub.notify_desktop(DesktopCommand::SetPin {
            workspace: canonical_workspace(&cwd),
            session_id: id.to_owned(),
            pinned,
        });
    }

    fn start_tail(self: &Arc<Self>, path: PathBuf, id: String, offset: u64) {
        let stop = Arc::new(AtomicBool::new(false));
        self.state.lock().unwrap().tail = Some(stop.clone());
        let session = self.clone();
        std::thread::spawn(move || {
            let mut offset = offset;
            let mut pending = Vec::new();
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(300));
                let Ok(mut file) = std::fs::File::open(&path) else { break };
                let Ok(len) = file.metadata().map(|m| m.len()) else { break };
                if len < offset {
                    break; // replaced or truncated
                }
                if len == offset {
                    continue;
                }
                use std::io::Seek;
                let _ = file.seek(std::io::SeekFrom::Start(offset));
                let mut chunk = Vec::new();
                let _ = file.take(len - offset).read_to_end(&mut chunk);
                offset = len;
                pending.extend_from_slice(&chunk);
                let Some(nl) = pending.iter().rposition(|b| *b == b'\n') else { continue };
                let lines: Vec<u8> = pending.drain(..=nl).collect();
                let (mut events, mut busy) = (Vec::new(), None);
                for obj in lines.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
                    if let Some(state) = history::turn_state(&obj) {
                        busy = Some(state);
                    }
                    events.extend(history::replay_event(&obj));
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if !events.is_empty() {
                    session.send(json!({ "type": "tail", "id": id, "events": events }));
                }
                if let Some(busy) = busy {
                    session.send(json!({ "type": "busy", "busy": busy }));
                }
            }
        });
    }

    fn stop_tail(&self) {
        if let Some(stop) = self.state.lock().unwrap().tail.take() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    // ── Files ────────────────────────────────────────────────────────────

    fn resolve(&self, path: &str) -> PathBuf {
        let expanded = match path.strip_prefix('~') {
            Some(rest) => home().join(rest.trim_start_matches(['/', '\\'])),
            None => PathBuf::from(path),
        };
        let full = if expanded.is_absolute() { expanded } else { self.state.lock().unwrap().cwd.join(expanded) };
        normalize(&full)
    }

    fn set_cwd(self: &Arc<Self>, dir: &str) {
        let next = self.resolve(dir);
        if !next.is_dir() {
            return self.error(format!("{} is not a folder", next.display()));
        }
        {
            let mut s = self.state.lock().unwrap();
            s.cwd = next.clone();
            s.watching_desktop = false;
            s.awaiting_desktop_new_chat = false;
            s.last_desktop_chat = None;
            s.last_pushed_sessions = None;
        }
        self.stop_claude(true); // a new folder is a new conversation
        self.start_dir_watch();
        self.send(json!({ "type": "cwd", "cwd": next }));
    }

    fn list_dir(&self, dir: &str) {
        let target = self.resolve(dir);
        match std::fs::read_dir(&target) {
            Ok(items) => {
                let mut entries: Vec<(String, bool)> = items
                    .flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path().is_dir()))
                    .collect();
                entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
                let parent = target.parent().unwrap_or(&target).to_path_buf();
                let entries: Vec<Value> = entries.into_iter().map(|(name, dir)| json!({ "name": name, "dir": dir })).collect();
                self.send(json!({ "type": "dir", "path": target, "parent": parent, "entries": entries }));
            }
            Err(e) => self.error(e.to_string()),
        }
    }
}

/// `..` and `.` removed without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Files sent from the phone that aren't images; Claude reads them here.
fn uploads() -> PathBuf {
    std::env::temp_dir().join("korupsi-phone-uploads")
}

/// A GUI app's PATH is bare: on Unix run through the login shell, so Claude
/// and its tools see the same environment as in a terminal.
pub(crate) fn login_shell(binary: &Path, args: &[String]) -> Command {
    if cfg!(unix) {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut cmd = Command::new(shell);
        cmd.args(["-lc", "exec \"$0\" \"$@\""]).arg(binary).args(args);
        cmd
    } else {
        let mut cmd = Command::new(binary);
        no_console_window(&mut cmd);
        cmd.args(args);
        cmd
    }
}

/// No console window for a console program started from the windowed app
/// (Windows opens one otherwise; nothing to do elsewhere).
pub(crate) fn no_console_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Where Claude Code is: `CLAUDE_BIN`, PATH, then the usual install places
/// (Korupsi's own copy, ~/.local/bin, ~/.claude/local, Homebrew).
pub(crate) fn claude_binary() -> Option<PathBuf> {
    static FOUND: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOUND
        .get_or_init(|| {
            let home = home();
            let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd", "claude"] } else { &["claude"] };
            let mut candidates: Vec<PathBuf> = std::env::var_os("CLAUDE_BIN").map(PathBuf::from).into_iter().collect();
            if let Some(path) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&path) {
                    candidates.extend(names.iter().map(|n| dir.join(n)));
                }
            }
            let data = if cfg!(target_os = "macos") {
                home.join("Library/Application Support/Korupsi")
            } else if cfg!(windows) {
                std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Roaming")).join("Korupsi")
            } else {
                home.join(".local/share/korupsi")
            };
            for dir in [data.join("plugins/makelar-code/bin"), home.join(".local/bin"), home.join(".claude/local")] {
                candidates.extend(names.iter().map(|n| dir.join(n)));
            }
            candidates.extend(["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].map(PathBuf::from));
            candidates.into_iter().find(|p| p.is_file())
        })
        .clone()
}

/// `--permission-mode` values this Claude Code accepts, read from its help.
pub(crate) fn permission_modes() -> Vec<String> {
    static MODES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    MODES
        .get_or_init(|| {
            let Some(binary) = claude_binary() else { return Vec::new() };
            let help = login_shell(&binary, &["--help".into()])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            parse_modes(&help)
        })
        .clone()
}

/// The quoted choices after `--permission-mode` in `claude --help`.
pub(crate) fn parse_modes(help: &str) -> Vec<String> {
    let fallback = || ["default", "acceptEdits", "plan"].map(String::from).to_vec();
    let Some(flag) = help.find("--permission-mode <") else { return fallback() };
    let Some(open) = help[flag..].find("(choices:").map(|i| flag + i + "(choices:".len()) else { return fallback() };
    let Some(close) = help[open..].find(')').map(|i| open + i) else { return fallback() };
    help[open..close]
        .split(',')
        .map(|m| m.trim_matches([' ', '\n', '"']).to_owned())
        .filter(|m| !m.is_empty())
        .collect()
}

/// A shell command started from a phone; it outlives that phone.
pub(crate) struct Run {
    pub pid: u32,
    pub command: String,
    pub output: String,
}

pub(crate) fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        no_console_window(&mut c);
        c.args(["/C", command]);
        c
    } else {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut c = Command::new(shell);
        c.args(["-lc", command]);
        c
    }
}

pub(crate) fn append_output(runs: &Mutex<HashMap<String, Run>>, id: &str, data: &str) {
    if let Some(run) = runs.lock().unwrap().get_mut(id) {
        run.output.push_str(data);
        if run.output.len() > MAX_RUN_OUTPUT {
            let cut = run.output.len() - MAX_RUN_OUTPUT;
            let cut = (cut..run.output.len()).find(|i| run.output.is_char_boundary(*i)).unwrap_or(0);
            run.output.drain(..cut);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_permission_modes() {
        let help = "  --permission-mode <mode>  Permission mode (choices: \"acceptEdits\", \"bypassPermissions\", \"default\", \"plan\")";
        assert_eq!(parse_modes(help), ["acceptEdits", "bypassPermissions", "default", "plan"]);
        assert_eq!(parse_modes("nothing"), ["default", "acceptEdits", "plan"]);
    }

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
    }
}
