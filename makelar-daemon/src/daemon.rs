//! Core headless daemon hub, session manager, Unix domain socket server,
//! cron background runner, and `korupsi-phone` bridge.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use korupsi_phone::{Bridge, Status as PhoneStatus};
use serde_json::{json, Value};

use crate::protocol::{
    default_socket_path, load_or_create_token, now_secs, set_file_mode_0600, verify_token,
    CreateSessionParams, DaemonEvent, DaemonStatus, PendingApproval, SessionSummary,
    DAEMON_VERSION,
};

/// Sends one session event (`kind`, payload) to the client.
pub type EmitFn = Arc<dyn Fn(&str, Value) + Send + Sync>;
/// Asks the client to approve a tool call: (approved, optional message).
pub type ApproveFn = Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>;

/// Pluggable turn executor so tests can run deterministic headless turns
/// without external network calls while production uses `LiveApiExecutor`.
pub trait TurnExecutor: Send + Sync + 'static {
    fn execute_turn(
        &self,
        session_id: &str,
        params: &CreateSessionParams,
        prompt: &str,
        emit: EmitFn,
        request_approval: ApproveFn,
    ) -> Result<String, String>;

    /// Stops the session's running turn (`session/stop`).
    fn interrupt(&self, _session_id: &str) {}

    /// Lets go of the session's engine: its engine or model changed
    /// (`session/configure`), so the next turn starts it again.
    fn end_session(&self, _session_id: &str) {}
}

/// The production executor (Claude Code, Codex, API providers).
pub use crate::live::LiveExecutor;

/// Where an approval's answer (approved, message) goes.
type ApprovalAnswer = mpsc::Sender<(bool, Option<String>)>;

struct SessionRecord {
    id: String,
    title: String,
    params: CreateSessionParams,
    status: String,
    created_at: u64,
    updated_at: u64,
    events: Vec<DaemonEvent>,
    next_seq: u64,
    last_preview: String,
    pending: HashMap<String, (PendingApproval, ApprovalAnswer)>,
}

impl SessionRecord {
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            workspace: self.params.workspace.clone(),
            engine: self.params.engine.clone(),
            model: self.params.model.clone(),
            status: self.status.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            event_count: self.events.len(),
            pending_approvals: self.pending.values().map(|(p, _)| p.clone()).collect(),
            last_preview: self.last_preview.clone(),
            client_request_id: self.params.client_request_id.clone(),
        }
    }

    fn push_event(&mut self, kind: &str, payload: Value) -> DaemonEvent {
        self.next_seq += 1;
        self.updated_at = now_secs();
        if let Some(t) = payload["text"].as_str() {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                self.last_preview = trimmed.chars().take(120).collect();
            }
        }
        let ev = DaemonEvent {
            seq: self.next_seq,
            at: self.updated_at,
            kind: kind.to_string(),
            payload,
        };
        self.events.push(ev.clone());
        // Cap in-memory buffer at 5,000 events per session.
        if self.events.len() > 5000 {
            let drain = self.events.len() - 5000;
            self.events.drain(..drain);
        }
        ev
    }
}

pub struct DaemonHub {
    pub data_dir: PathBuf,
    pub token: String,
    started_at: Instant,
    next_id: AtomicU64,
    next_approval: AtomicU64,
    sessions: Mutex<HashMap<String, SessionRecord>>,
    executor: Arc<dyn TurnExecutor>,
    phone: Mutex<Option<Arc<Bridge>>>,
    stop: AtomicBool,
}

impl DaemonHub {
    pub fn new(data_dir: PathBuf, executor: Arc<dyn TurnExecutor>) -> Result<Arc<Self>, String> {
        let token = load_or_create_token(&data_dir)?;
        Ok(Arc::new(Self {
            data_dir,
            token,
            started_at: Instant::now(),
            next_id: AtomicU64::new(1),
            next_approval: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
            executor,
            phone: Mutex::new(None),
            stop: AtomicBool::new(false),
        }))
    }

    pub fn start_phone_bridge(&self, port: Option<u16>) -> Value {
        let mut guard = match self.phone.lock() {
            Ok(g) => g,
            Err(_) => return json!({ "error": "phone lock poisoned" }),
        };
        let bridge = guard.get_or_insert_with(|| {
            let state_file = self.data_dir.join("phone-bridge.json");
            Arc::new(match port {
                Some(p) => Bridge::with_port(state_file, p),
                None => Bridge::new(state_file),
            })
        });
        if bridge.status() == PhoneStatus::Stopped {
            bridge.start();
        }
        self.phone_status_locked(Some(bridge))
    }

    pub fn stop_phone_bridge(&self) -> Value {
        if let Ok(guard) = self.phone.lock() {
            if let Some(b) = guard.as_ref() {
                b.stop();
            }
        }
        self.phone_status()
    }

    pub fn phone_status(&self) -> Value {
        let guard = self.phone.lock().ok();
        self.phone_status_locked(guard.as_deref().and_then(|o| o.as_ref()))
    }

    fn phone_status_locked(&self, bridge: Option<&Arc<Bridge>>) -> Value {
        let Some(b) = bridge else {
            return json!({ "status": "stopped", "phones": [], "pairUrl": null, "code": null });
        };
        let status = match b.status() {
            PhoneStatus::Stopped => "stopped".to_string(),
            PhoneStatus::Listening => "listening".to_string(),
            PhoneStatus::Failed(e) => format!("failed: {e}"),
        };
        json!({
            "status": status,
            "port": b.port(),
            "phones": b.phones(),
            "pairUrl": b.pair_url(),
            "code": b.code().current().0,
        })
    }

    pub fn status(&self) -> DaemonStatus {
        let (session_count, running_sessions, pending_approvals) = self
            .sessions
            .lock()
            .map(|s| {
                let total = s.len();
                let running = s.values().filter(|r| r.status == "running").count();
                let pending: usize = s.values().map(|r| r.pending.len()).sum();
                (total, running, pending)
            })
            .unwrap_or((0, 0, 0));
        let phone = self.phone_status();
        DaemonStatus {
            version: DAEMON_VERSION.into(),
            pid: std::process::id(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            session_count,
            running_sessions,
            pending_approvals,
            phone_status: phone["status"].as_str().unwrap_or("stopped").to_string(),
            phone_pair_url: phone["pairUrl"].as_str().map(String::from),
            phone_code: phone["code"].as_str().map(String::from),
        }
    }

    pub fn list_sessions(&self) -> Vec<SessionSummary> {
        let mut out: Vec<SessionSummary> = self
            .sessions
            .lock()
            .map(|s| s.values().map(SessionRecord::summary).collect())
            .unwrap_or_default();
        out.sort_by_key(|t| std::cmp::Reverse(t.updated_at));
        out
    }

    pub fn create_session(self: &Arc<Self>, params: CreateSessionParams) -> SessionSummary {
        let seq = self.next_id.fetch_add(1, Ordering::SeqCst);
        let id = format!("ds-{}-{seq}", now_secs());
        let title = params
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| params.prompt.as_deref().map(|p| p.chars().take(48).collect()))
            .unwrap_or_else(|| format!("Daemon Session #{seq}"));
        let initial_prompt = params.prompt.clone();
        let now = now_secs();
        let mut rec = SessionRecord {
            id: id.clone(),
            title,
            params,
            status: "idle".into(),
            created_at: now,
            updated_at: now,
            events: Vec::new(),
            next_seq: 0,
            last_preview: String::new(),
            pending: HashMap::new(),
        };
        rec.push_event("session_created", json!({ "sessionId": id }));
        let summary = rec.summary();
        if let Ok(mut map) = self.sessions.lock() {
            map.insert(id.clone(), rec);
        }
        if let Some(prompt) = initial_prompt.filter(|p| !p.trim().is_empty()) {
            let _ = self.send_prompt(&id, &prompt);
        }
        self.sessions
            .lock()
            .ok()
            .and_then(|m| m.get(&id).map(SessionRecord::summary))
            .unwrap_or(summary)
    }

    pub fn send_prompt(self: &Arc<Self>, session_id: &str, prompt: &str) -> Result<(), String> {
        let params = {
            let mut map = self.sessions.lock().map_err(|_| "session lock poisoned")?;
            let rec = map
                .get_mut(session_id)
                .ok_or_else(|| format!("unknown session `{session_id}`"))?;
            rec.status = "running".into();
            rec.push_event("user_message", json!({ "text": prompt }));
            rec.params.clone()
        };

        let hub = self.clone();
        let sid = session_id.to_string();
        let prompt_owned = prompt.to_string();
        thread::spawn(move || {
            let hub_emit = hub.clone();
            let sid_emit = sid.clone();
            let emit: EmitFn = Arc::new(move |kind, payload| {
                if let Ok(mut map) = hub_emit.sessions.lock() {
                    if let Some(rec) = map.get_mut(&sid_emit) {
                        rec.push_event(kind, payload);
                    }
                }
            });

            let hub_app = hub.clone();
            let sid_app = sid.clone();
            let request_approval: ApproveFn =
                Arc::new(move |tool, input| {
                    let aid = format!("ap-{}", hub_app.next_approval.fetch_add(1, Ordering::SeqCst));
                    let (tx, rx) = mpsc::channel();
                    let pending = PendingApproval {
                        id: aid.clone(),
                        session_id: sid_app.clone(),
                        tool: tool.to_string(),
                        input: input.clone(),
                        created_at: now_secs(),
                    };
                    if let Ok(mut map) = hub_app.sessions.lock() {
                        if let Some(rec) = map.get_mut(&sid_app) {
                            rec.push_event(
                                "approval_requested",
                                json!({ "approvalId": aid, "tool": tool, "input": input }),
                            );
                            rec.pending.insert(aid.clone(), (pending, tx));
                        }
                    }
                    let decision = rx
                        .recv_timeout(Duration::from_secs(300))
                        .unwrap_or((false, Some("Approval timed out".into())));
                    if let Ok(mut map) = hub_app.sessions.lock() {
                        if let Some(rec) = map.get_mut(&sid_app) {
                            rec.pending.remove(&aid);
                            rec.push_event(
                                "approval_resolved",
                                json!({ "approvalId": aid, "allow": decision.0, "reason": decision.1 }),
                            );
                        }
                    }
                    decision
                });

            let result = hub.executor.execute_turn(&sid, &params, &prompt_owned, emit, request_approval);
            if let Ok(mut map) = hub.sessions.lock() {
                if let Some(rec) = map.get_mut(&sid) {
                    match result {
                        Ok(final_text) => {
                            rec.status = "idle".into();
                            rec.push_event("turn_complete", json!({ "text": final_text, "isError": false }));
                        }
                        Err(err) => {
                            rec.status = "error".into();
                            rec.push_event("turn_complete", json!({ "error": err, "isError": true }));
                        }
                    }
                }
            }
        });
        Ok(())
    }

    pub fn events_since(&self, session_id: &str, from_seq: u64) -> Result<Vec<DaemonEvent>, String> {
        let map = self.sessions.lock().map_err(|_| "session lock poisoned")?;
        let rec = map
            .get(session_id)
            .ok_or_else(|| format!("unknown session `{session_id}`"))?;
        Ok(rec
            .events
            .iter()
            .filter(|e| e.seq > from_seq)
            .cloned()
            .collect())
    }

    pub fn approve(&self, session_id: &str, approval_id: &str, allow: bool, reason: Option<String>) -> Result<(), String> {
        let tx = {
            let mut map = self.sessions.lock().map_err(|_| "session lock poisoned")?;
            let rec = map
                .get_mut(session_id)
                .ok_or_else(|| format!("unknown session `{session_id}`"))?;
            rec.pending
                .remove(approval_id)
                .map(|(_, tx)| tx)
                .ok_or_else(|| format!("approval `{approval_id}` not found"))?
        };
        let _ = tx.send((allow, reason));
        Ok(())
    }

    pub fn stop_session(&self, session_id: &str) -> Result<(), String> {
        let mut map = self.sessions.lock().map_err(|_| "session lock poisoned")?;
        let rec = map
            .get_mut(session_id)
            .ok_or_else(|| format!("unknown session `{session_id}`"))?;
        rec.status = "stopped".into();
        for (_, (_, tx)) in rec.pending.drain() {
            let _ = tx.send((false, Some("Session stopped".into())));
        }
        rec.push_event("session_stopped", json!({}));
        drop(map);
        self.executor.interrupt(session_id);
        Ok(())
    }

    /// Switches a session's engine and/or model. The
    /// Claude Code or Codex conversation goes on when only
    /// the model changes; another engine starts a new one.
    pub fn configure_session(&self, session_id: &str, engine: Option<&str>, model: Option<&str>) -> Result<SessionSummary, String> {
        let summary = {
            let mut map = self.sessions.lock().map_err(|_| "session lock poisoned")?;
            let rec = map
                .get_mut(session_id)
                .ok_or_else(|| format!("unknown session `{session_id}`"))?;
            if rec.status == "running" {
                return Err("The session is in a turn; stop it or wait before changing its engine.".into());
            }
            if let Some(e) = engine.map(str::trim).filter(|e| !e.is_empty()) {
                rec.params.engine = e.to_string();
            }
            if let Some(m) = model {
                rec.params.model = m.trim().to_string();
            }
            let payload = json!({ "engine": rec.params.engine, "model": rec.params.model });
            rec.push_event("configured", payload);
            rec.summary()
        };
        self.executor.end_session(session_id);
        Ok(summary)
    }

    /// Dispatches a single authenticated JSON-RPC method call.
    pub fn dispatch(self: &Arc<Self>, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "daemon/ping" => Ok(serde_json::to_value(self.status()).unwrap_or_default()),
            "session/list" => Ok(json!({ "sessions": self.list_sessions() })),
            "session/create" => {
                let p: CreateSessionParams = serde_json::from_value(params.clone())
                    .map_err(|e| format!("invalid create params: {e}"))?;
                let s = self.create_session(p);
                Ok(serde_json::to_value(s).unwrap_or_default())
            }
            "session/send" => {
                let sid = params["sessionId"].as_str().ok_or("missing sessionId")?;
                let prompt = params["prompt"].as_str().ok_or("missing prompt")?;
                self.send_prompt(sid, prompt)?;
                Ok(json!({ "ok": true }))
            }
            "session/attach" => {
                let sid = params["sessionId"].as_str().ok_or("missing sessionId")?;
                let from_seq = params["fromSeq"].as_u64().unwrap_or(0);
                let events = self.events_since(sid, from_seq)?;
                Ok(json!({ "events": events }))
            }
            "session/approve" => {
                let sid = params["sessionId"].as_str().ok_or("missing sessionId")?;
                let aid = params["approvalId"].as_str().ok_or("missing approvalId")?;
                let allow = params["allow"].as_bool().unwrap_or(false);
                let reason = params["reason"].as_str().map(String::from);
                self.approve(sid, aid, allow, reason)?;
                Ok(json!({ "ok": true }))
            }
            "session/stop" => {
                let sid = params["sessionId"].as_str().ok_or("missing sessionId")?;
                self.stop_session(sid)?;
                Ok(json!({ "ok": true }))
            }
            "session/configure" => {
                let sid = params["sessionId"].as_str().ok_or("missing sessionId")?;
                let s = self.configure_session(sid, params["engine"].as_str(), params["model"].as_str())?;
                Ok(serde_json::to_value(s).unwrap_or_default())
            }
            // workflow runs, as `makelar-daemon workflow …`.
            "workflow/list" => Ok(crate::workflows::list_json()),
            "workflow/start" => {
                let name = params["name"].as_str().ok_or("missing name")?;
                let id = crate::workflows::start(name, params["input"].as_str().unwrap_or(""), params["cwd"].as_str().unwrap_or(""))?;
                Ok(json!({ "runId": id }))
            }
            m @ ("workflow/resume" | "workflow/cancel" | "workflow/signal") => {
                let id = params["runId"].as_str().ok_or("missing runId")?;
                let msg = crate::workflows::act(&m["workflow/".len()..], id, params["answer"].as_str().unwrap_or(""))?;
                Ok(json!({ "message": msg }))
            }
            "phone/status" => Ok(self.phone_status()),
            "phone/start" => {
                let port = params["port"].as_u64().map(|p| p as u16);
                Ok(self.start_phone_bridge(port))
            }
            "phone/stop" => Ok(self.stop_phone_bridge()),
            other => Err(format!("unknown daemon method `{other}`")),
        }
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.stop_phone_bridge();
    }

    /// Background schedule watcher reading `<schedules_file>` every 30s so
    /// scheduled tasks still execute when Korupsi Editor is closed.
    pub fn spawn_schedule_watcher(self: &Arc<Self>, schedules_file: PathBuf) {
        let hub = self.clone();
        thread::spawn(move || {
            while !hub.stop.load(Ordering::SeqCst) {
                if let Ok(raw) = fs::read_to_string(&schedules_file) {
                    if let Ok(list) = serde_json::from_str::<Vec<Value>>(&raw) {
                        let now = now_secs();
                        for sc in list {
                            if !sc["enabled"].as_bool().unwrap_or(false) {
                                continue;
                            }
                            let interval_secs = sc["intervalSecs"].as_u64().unwrap_or(0);
                            let last = sc["lastRunAt"].as_u64().unwrap_or(0);
                            if interval_secs > 0 && now.saturating_sub(last) >= interval_secs {
                                let prompt = sc["prompt"].as_str().unwrap_or_default().to_string();
                                if !prompt.is_empty() {
                                    let _ = hub.create_session(CreateSessionParams {
                                        workspace: sc["workspace"].as_str().unwrap_or_default().to_string(),
                                        engine: sc["engine"].as_str().unwrap_or("api").to_string(),
                                        model: sc["model"].as_str().unwrap_or_default().to_string(),
                                        base_url: None,
                                        api_key: None,
                                        prompt: Some(prompt),
                                        title: sc["name"].as_str().map(|n| format!("⏰ {n}")),
                                        client_request_id: None,
                                    });
                                }
                            }
                        }
                    }
                }
                for _ in 0..30 {
                    if hub.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    thread::sleep(Duration::from_secs(1));
                }
            }
        });
    }

    /// Serves the JSON-RPC protocol over a `0600` Unix domain socket.
    #[cfg(unix)]
    pub fn serve_unix_socket(self: &Arc<Self>, socket_path: &Path) -> Result<(), String> {
        use std::os::unix::net::UnixListener;
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create socket dir: {e}"))?;
        }
        let _ = fs::remove_file(socket_path);
        let listener = UnixListener::bind(socket_path)
            .map_err(|e| format!("bind socket {}: {e}", socket_path.display()))?;
        set_file_mode_0600(socket_path);
        let _ = listener.set_nonblocking(true);

        while !self.stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let hub = self.clone();
                    thread::spawn(move || handle_unix_client(&hub, stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        let _ = fs::remove_file(socket_path);
        Ok(())
    }

    pub fn default_socket(&self) -> PathBuf {
        default_socket_path(&self.data_dir)
    }
}

#[cfg(unix)]
fn handle_unix_client(hub: &Arc<DaemonHub>, mut stream: std::os::unix::net::UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    while let Ok(n) = reader.read_line(&mut line) {
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let resp = match serde_json::from_str::<Value>(trimmed) {
            Ok(req) => {
                let id = req.get("id").cloned().unwrap_or(json!(null));
                let supplied = req["token"].as_str().unwrap_or("");
                if !verify_token(&hub.token, supplied) {
                    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32001, "message": "unauthorized: invalid daemon token" } })
                } else {
                    let method = req["method"].as_str().unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    match hub.dispatch(method, &params) {
                        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        Err(msg) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32000, "message": msg } }),
                    }
                }
            }
            Err(e) => {
                json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } })
            }
        };
        let _ = stream.write_all(format!("{resp}\n").as_bytes());
        let _ = stream.flush();
        line.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::DaemonClient;

    struct EchoExecutor;
    impl TurnExecutor for EchoExecutor {
        fn execute_turn(
            &self,
            _session_id: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            emit: EmitFn,
            request_approval: ApproveFn,
        ) -> Result<String, String> {
            if prompt.contains("APPROVE_ME") {
                let (allow, _) = request_approval("run_command", json!({ "command": "echo hi" }));
                let msg = if allow { "approved-ok" } else { "denied-ok" };
                emit("delta", json!({ "text": msg }));
                return Ok(msg.into());
            }
            let reply = format!("echo:{prompt}");
            emit("delta", json!({ "text": reply }));
            Ok(reply)
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_auth_reattach_and_approval_flow() {
        let dir = PathBuf::from(format!("/tmp/md-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let hub = DaemonHub::new(dir.clone(), Arc::new(EchoExecutor)).expect("hub");
        let sock = hub.default_socket();
        let hub_srv = hub.clone();
        let sock_srv = sock.clone();
        let handle = thread::spawn(move || {
            let _ = hub_srv.serve_unix_socket(&sock_srv);
        });
        for _ in 0..40 {
            if sock.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        // Unauthorized client must be rejected.
        let bad_client = DaemonClient { socket_path: sock.clone(), token: "wrong-token".into() };
        assert!(bad_client.ping().is_err());

        // Authorized client connects, creates a session, detaches, and re-attaches.
        let client = DaemonClient::from_dir(&dir).expect("client");
        let st = client.ping().expect("ping");
        assert_eq!(st.session_count, 0);

        let created = client
            .create_session(&CreateSessionParams {
                workspace: dir.display().to_string(),
                engine: "api".into(),
                model: "test-model".into(),
                base_url: None,
                api_key: None,
                prompt: Some("hello background".into()),
                title: Some("BG Test".into()),
                client_request_id: None,
            })
            .expect("create");
        thread::sleep(Duration::from_millis(120));

        // Re-attach from seq 0 and confirm buffered output survived.
        let events = client.attach_events(&created.id, 0).expect("attach");
        assert!(events.iter().any(|e| e.kind == "delta" && e.payload["text"] == "echo:hello background"));
        assert!(events.iter().any(|e| e.kind == "turn_complete"));

        // Approval flow: trigger pending approval, approve remotely, verify resolution.
        client.send_prompt(&created.id, "please APPROVE_ME").expect("send");
        let mut aid = None;
        for _ in 0..30 {
            let list = client.list_sessions().expect("list");
            if let Some(p) = list.iter().find(|s| s.id == created.id).and_then(|s| s.pending_approvals.first()) {
                aid = Some(p.id.clone());
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let aid = aid.expect("pending approval should appear");
        client.approve(&created.id, &aid, true, None).expect("approve");
        thread::sleep(Duration::from_millis(100));
        let events2 = client.attach_events(&created.id, 0).expect("attach2");
        assert!(events2.iter().any(|e| e.kind == "delta" && e.payload["text"] == "approved-ok"));

        hub.shutdown();
        let _ = handle.join();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn configure_switches_engine_and_model() {
        let dir = PathBuf::from(format!("/tmp/md-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let hub = DaemonHub::new(dir.clone(), Arc::new(EchoExecutor)).expect("hub");
        let created = hub.create_session(serde_json::from_value(json!({ "engine": "api" })).expect("params"));
        let out = hub
            .dispatch("session/configure", &json!({ "sessionId": created.id, "engine": "claude", "model": "opus" }))
            .expect("configure");
        assert_eq!(out["engine"], "claude");
        assert_eq!(out["model"], "opus");
        // Only the model: the engine stays.
        let out = hub.dispatch("session/configure", &json!({ "sessionId": created.id, "model": "" })).expect("configure");
        assert_eq!(out["engine"], "claude");
        assert_eq!(out["model"], "");
        assert!(hub.dispatch("session/configure", &json!({ "sessionId": "nope" })).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
