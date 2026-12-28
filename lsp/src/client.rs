//! One running language server, spoken to over stdio with JSON-RPC 2.0.
//! Requests are answered through a channel the caller hands in; what the
//! server sends unasked (diagnostics, log messages, progress, requests to
//! the editor it can't answer itself) arrives as [`ServerEvent`]s, from a
//! reader thread. The server's own small requests (`workspace/configuration`,
//! `client/registerCapability`, progress tokens) are answered here.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use korupsi_dap::framer::{encode, Framer};
use serde_json::{json, Value};

use crate::types::Diagnostic;

#[derive(Clone, Debug, PartialEq)]
pub enum ServerEvent {
    /// `textDocument/publishDiagnostics`.
    Diagnostics { uri: String, version: Option<i64>, items: Vec<Diagnostic> },
    /// `window/logMessage`, `window/showMessage`, and what it printed on
    /// stderr; `shown`: the server asked for the user to see it.
    Log { text: String, shown: bool },
    /// `$/progress`: work the server is doing ("Indexing", 40%), or done.
    Progress { token: String, title: String, message: String, done: bool },
    /// A request the editor must answer (`workspace/applyEdit`), with
    /// [`LspClient::respond`].
    Request { id: Value, method: String, params: Value },
    /// The server is gone; the end of its stderr.
    Exited { stderr_tail: String },
}

pub type Reply = Sender<Result<Value, String>>;

type Callback = Arc<dyn Fn(ServerEvent) + Send + Sync>;

struct Shared {
    next_id: i64,
    pending: HashMap<i64, Reply>,
    finished: bool,
    stderr_tail: Vec<u8>,
    /// Progress tokens' titles (`begin` has it; `report`/`end` don't).
    progress_titles: HashMap<String, String>,
}

pub struct LspClient {
    child: Mutex<Option<Child>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    shared: Arc<Mutex<Shared>>,
    /// What `initialize` answered.
    capabilities: Mutex<Value>,
}

impl LspClient {
    /// Starts `program args…` in `root`, with the user's login PATH.
    pub fn start(program: &Path, args: &[String], root: &Path, on_event: impl Fn(ServerEvent) + Send + Sync + 'static) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        korupsi_dap::env::no_console_window(&mut cmd);
        cmd.args(args).envs(korupsi_dap::env::load());
        if root.is_dir() {
            cmd.current_dir(root);
        }
        Self::spawn_command(cmd, &program.display().to_string(), on_event)
    }

    /// Starts a language server using a caller-supplied command & minimal env
    /// (used by Isolation Mode to run `kiri/docker exec -i <cid> <lsp>` without
    /// inheriting host environment secrets or setting a host working directory).
    pub fn start_custom(
        program: &Path,
        args: &[String],
        env: &HashMap<String, String>,
        on_event: impl Fn(ServerEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        korupsi_dap::env::no_console_window(&mut cmd);
        cmd.args(args).envs(env);
        Self::spawn_command(cmd, &program.display().to_string(), on_event)
    }

    fn spawn_command(
        mut cmd: Command,
        label: &str,
        on_event: impl Fn(ServerEvent) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let on_event: Callback = Arc::new(on_event);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("{label} couldn't start: {e}"))?;
        let shared = Arc::new(Mutex::new(Shared {
            next_id: 0,
            pending: HashMap::new(),
            finished: false,
            stderr_tail: Vec::new(),
            progress_titles: HashMap::new(),
        }));
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(Box::new(child.stdin.take().expect("piped"))));
        read_stderr(child.stderr.take().expect("piped"), shared.clone(), on_event.clone());
        read_protocol(child.stdout.take().expect("piped"), shared.clone(), writer.clone(), on_event);
        Ok(Self { child: Mutex::new(Some(child)), writer, shared, capabilities: Mutex::new(Value::Null) })
    }

    /// `initialize` then `initialized`: what the editor can do, the root.
    pub fn initialize(&self, root: &Path, options: &Value, timeout: Duration) -> Result<Value, String> {
        let uri = crate::path_to_uri(root);
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.initialize_uri(&uri, &root.to_string_lossy(), &name, options, timeout)
    }

    /// Like [`Self::initialize`], taking an explicit container/remote `root_uri`
    /// (e.g. `file:///workspace`) and `root_path` (`/workspace`).
    pub fn initialize_uri(
        &self,
        root_uri: &str,
        root_path: &str,
        name: &str,
        options: &Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Korupsi", "version": env!("CARGO_PKG_VERSION") },
            "rootUri": root_uri,
            "rootPath": root_path,
            "workspaceFolders": [{ "uri": root_uri, "name": name }],
            "initializationOptions": options,
            "capabilities": client_capabilities(),
        });
        let (tx, rx) = mpsc::channel();
        self.request("initialize", params, tx);
        let caps = rx.recv_timeout(timeout).map_err(|_| "The language server didn't answer `initialize`.".to_owned())??;
        *self.capabilities.lock().unwrap() = caps["capabilities"].clone();
        self.notify("initialized", json!({}));
        Ok(caps)
    }

    /// The server's capabilities (from `initialize`).
    pub fn capabilities(&self) -> Value {
        self.capabilities.lock().unwrap().clone()
    }

    /// Sends a request; its result (or error) goes to `reply`. The id, to
    /// cancel it.
    pub fn request(&self, method: &str, params: Value, reply: Reply) -> i64 {
        let id = {
            let mut s = self.shared.lock().unwrap();
            s.next_id += 1;
            if s.finished {
                let _ = reply.send(Err("The language server has stopped.".into()));
                return s.next_id;
            }
            let id = s.next_id;
            s.pending.insert(id, reply);
            id
        };
        send(&self.writer, &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    pub fn notify(&self, method: &str, params: Value) {
        send(&self.writer, &json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// `$/cancelRequest`: the answer is no longer wanted.
    pub fn cancel(&self, id: i64) {
        if self.shared.lock().unwrap().pending.remove(&id).is_some() {
            self.notify("$/cancelRequest", json!({ "id": id }));
        }
    }

    /// Answers a request the server sent ([`ServerEvent::Request`]).
    pub fn respond(&self, id: &Value, result: Value) {
        send(&self.writer, &json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    pub fn is_running(&self) -> bool {
        !self.shared.lock().unwrap().finished
    }

    /// `shutdown` and `exit`, then the process is stopped if it lingers.
    pub fn stop(&self) {
        if self.is_running() {
            let (tx, rx) = mpsc::channel();
            self.request("shutdown", Value::Null, tx);
            let _ = rx.recv_timeout(Duration::from_secs(2));
            self.notify("exit", Value::Null);
        }
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if child.try_wait().ok().flatten().is_none() {
                korupsi_dap::env::kill_tree(child.id());
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        fail_pending(&self.shared);
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What the editor can do with a server's answers.
fn client_capabilities() -> Value {
    json!({
        "general": { "positionEncodings": ["utf-16"] },
        "workspace": {
            "applyEdit": true,
            "workspaceEdit": { "documentChanges": true },
            "configuration": true,
            "workspaceFolders": true,
            "symbol": { "dynamicRegistration": false },
        },
        "window": { "workDoneProgress": true, "showMessage": {} },
        "textDocument": {
            "synchronization": { "didSave": true, "willSave": false, "dynamicRegistration": false },
            "publishDiagnostics": { "relatedInformation": false, "versionSupport": true },
            "completion": {
                "completionItem": {
                    "snippetSupport": true,
                    "documentationFormat": ["markdown", "plaintext"],
                    "resolveSupport": { "properties": ["documentation", "detail", "additionalTextEdits"] },
                    "insertReplaceSupport": false,
                    "labelDetailsSupport": true,
                },
                "contextSupport": true,
            },
            "hover": { "contentFormat": ["markdown", "plaintext"] },
            "signatureHelp": {
                "signatureInformation": { "documentationFormat": ["markdown", "plaintext"], "parameterInformation": { "labelOffsetSupport": true } },
            },
            "definition": { "linkSupport": false },
            "typeDefinition": { "linkSupport": false },
            "implementation": { "linkSupport": false },
            "references": {},
            "documentSymbol": { "hierarchicalDocumentSymbolSupport": true },
            "rename": { "prepareSupport": true },
            "codeAction": {
                "codeActionLiteralSupport": { "codeActionKind": { "valueSet": ["", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite", "source", "source.organizeImports"] } },
                "resolveSupport": { "properties": ["edit"] },
            },
            "formatting": {},
            "inlayHint": {},
        },
    })
}

fn send(writer: &Mutex<Box<dyn Write + Send>>, message: &Value) {
    let mut w = writer.lock().unwrap();
    let _ = w.write_all(&encode(message)).and_then(|_| w.flush());
}

fn read_stderr(mut source: impl Read + Send + 'static, shared: Arc<Mutex<Shared>>, on_event: Callback) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        while let Ok(n) = source.read(&mut buf) {
            if n == 0 {
                break;
            }
            {
                let mut s = shared.lock().unwrap();
                s.stderr_tail.extend_from_slice(&buf[..n]);
                let len = s.stderr_tail.len();
                if len > 4096 {
                    s.stderr_tail.drain(..len - 4096);
                }
            }
            on_event(ServerEvent::Log { text: String::from_utf8_lossy(&buf[..n]).into_owned(), shown: false });
        }
    });
}

fn read_protocol(mut source: impl Read + Send + 'static, shared: Arc<Mutex<Shared>>, writer: Arc<Mutex<Box<dyn Write + Send>>>, on_event: Callback) {
    std::thread::spawn(move || {
        let mut framer = Framer::default();
        let mut buf = [0u8; 65536];
        loop {
            let n = match source.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for message in framer.append(&buf[..n]) {
                dispatch(message, &shared, &writer, &on_event);
            }
        }
        fail_pending(&shared);
        // The stderr reader may still be draining: give it a moment.
        std::thread::sleep(Duration::from_millis(50));
        let tail = String::from_utf8_lossy(&shared.lock().unwrap().stderr_tail).into_owned();
        on_event(ServerEvent::Exited { stderr_tail: tail });
    });
}

fn dispatch(message: Value, shared: &Mutex<Shared>, writer: &Mutex<Box<dyn Write + Send>>, on_event: &Callback) {
    let method = message["method"].as_str();
    let has_id = message.get("id").is_some_and(|id| !id.is_null());
    match (method, has_id) {
        // A response.
        (None, true) => {
            let Some(id) = message["id"].as_i64() else { return };
            let Some(tx) = shared.lock().unwrap().pending.remove(&id) else { return };
            let result = match message.get("error") {
                Some(e) if !e.is_null() => Err(e["message"].as_str().unwrap_or("The language server reported an error.").to_owned()),
                _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(result);
        }
        // A request from the server.
        (Some(method), true) => {
            let id = message["id"].clone();
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            let answer = match method {
                // No settings of our own: the server's defaults.
                "workspace/configuration" => Some(Value::Array(vec![Value::Null; params["items"].as_array().map_or(0, Vec::len)])),
                "client/registerCapability" | "client/unregisterCapability" | "window/workDoneProgress/create" => Some(Value::Null),
                "window/showMessageRequest" => {
                    on_event(ServerEvent::Log { text: params["message"].as_str().unwrap_or_default().to_owned(), shown: true });
                    Some(Value::Null)
                }
                "workspace/workspaceFolders" => None,
                _ => None,
            };
            match answer {
                Some(result) => send(writer, &json!({ "jsonrpc": "2.0", "id": id, "result": result })),
                None if method == "workspace/applyEdit" => on_event(ServerEvent::Request { id, method: method.to_owned(), params }),
                None => send(writer, &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{method} isn't supported") } })),
            }
        }
        // A notification.
        (Some(method), false) => {
            let params = &message["params"];
            match method {
                "textDocument/publishDiagnostics" => {
                    let Some(uri) = params["uri"].as_str() else { return };
                    let items = params["diagnostics"].as_array().map(|a| a.iter().filter_map(Diagnostic::from_json).collect()).unwrap_or_default();
                    on_event(ServerEvent::Diagnostics { uri: uri.to_owned(), version: params["version"].as_i64(), items });
                }
                "window/logMessage" | "window/showMessage" => {
                    let text = params["message"].as_str().unwrap_or_default().to_owned();
                    // Errors and warnings shown; info and logs kept quiet.
                    let shown = method == "window/showMessage" && params["type"].as_u64().is_some_and(|t| t <= 2);
                    on_event(ServerEvent::Log { text, shown });
                }
                "$/progress" => {
                    let token = match &params["token"] {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let v = &params["value"];
                    let title = {
                        let mut s = shared.lock().unwrap();
                        if let Some(t) = v["title"].as_str() {
                            s.progress_titles.insert(token.clone(), t.to_owned());
                        }
                        let title = s.progress_titles.get(&token).cloned().unwrap_or_default();
                        if v["kind"] == "end" {
                            s.progress_titles.remove(&token);
                        }
                        title
                    };
                    let mut message = v["message"].as_str().unwrap_or_default().to_owned();
                    if let Some(p) = v["percentage"].as_u64() {
                        message = if message.is_empty() { format!("{p}%") } else { format!("{message} ({p}%)") };
                    }
                    on_event(ServerEvent::Progress { token, title, message, done: v["kind"] == "end" });
                }
                _ => {}
            }
        }
        (None, false) => {}
    }
}

fn fail_pending(shared: &Mutex<Shared>) {
    let pending: Vec<Reply> = {
        let mut s = shared.lock().unwrap();
        s.finished = true;
        s.pending.drain().map(|(_, tx)| tx).collect()
    };
    for tx in pending {
        let _ = tx.send(Err("The language server has stopped.".into()));
    }
}
