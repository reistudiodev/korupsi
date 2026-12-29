//! A running debug adapter, spoken to over stdio or TCP. Requests return a
//! [`Pending`] answer; events, reverse requests (`runInTerminal`), adapter
//! output and its exit arrive as [`DapEvent`]s on the callback, from a
//! reader thread.

use korupsi_sync::LockExt;

use crate::error::{start, DapError};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::framer::{encode, Framer};
use crate::launch::Adapter;

#[derive(Debug, Clone, PartialEq)]
pub enum DapEvent {
    /// `event` messages: stopped, output, breakpoint, terminated, …
    Event { name: String, body: Value },
    /// A request from the adapter to the editor (`runInTerminal`); answer
    /// with [`DapClient::respond`].
    ReverseRequest(Value),
    /// What the adapter printed outside the protocol.
    Log { text: String, is_error: bool },
    /// The adapter is gone; the end of its stderr, if any.
    Exited { stderr_tail: Option<String> },
}

/// The answer to one request: the response body, or the adapter's error.
pub struct Pending(Receiver<Result<Value, DapError>>);

impl Pending {
    pub fn wait(self) -> Result<Value, DapError> {
        self.0.recv().unwrap_or(Err(DapError::Exited))
    }

    pub fn wait_timeout(self, timeout: Duration) -> Result<Value, DapError> {
        self.0.recv_timeout(timeout).unwrap_or(Err(DapError::Timeout))
    }
}

type Callback = Arc<dyn Fn(DapEvent) + Send + Sync>;

struct Shared {
    seq: i64,
    pending: HashMap<i64, Sender<Result<Value, DapError>>>,
    finished: bool,
    exited_notified: bool,
    stderr_tail: Vec<u8>,
}

pub struct DapClient {
    child: Mutex<Option<Child>>,
    writer: Mutex<Box<dyn Write + Send>>,
    shared: Arc<Mutex<Shared>>,
}

impl DapClient {
    /// Starts the adapter in `cwd` with `env` and connects to it.
    pub fn start(
        adapter: &Adapter,
        cwd: &std::path::Path,
        env: &HashMap<String, String>,
        on_event: impl Fn(DapEvent) + Send + Sync + 'static,
    ) -> Result<Self, DapError> {
        let on_event: Callback = Arc::new(on_event);
        let port = if adapter.is_tcp { Some(crate::env::free_port().ok_or_else(|| start("No free local port for the debug adapter."))?) } else { None };
        let args: Vec<String> = adapter
            .args
            .iter()
            .map(|a| port.map_or_else(|| a.clone(), |p| a.replace("${port}", &p.to_string())))
            .collect();
        let mut cmd = Command::new(&adapter.executable);
        crate::env::no_console_window(&mut cmd);
        cmd.args(&args).env_clear().envs(env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if cwd.is_dir() {
            cmd.current_dir(cwd);
        }
        let mut child = cmd.spawn().map_err(|e| DapError::Start { what: format!("The debug adapter couldn't start: {e}"), source: Some(e) })?;
        let shared = Arc::new(Mutex::new(Shared {
            seq: 0,
            pending: HashMap::new(),
            finished: false,
            exited_notified: false,
            stderr_tail: Vec::new(),
        }));

        let stderr = child.stderr.take().ok_or_else(|| start("The debug adapter started without a stderr pipe."))?;
        spawn_reader(stderr, shared.clone(), on_event.clone(), Mode::Log { is_error: true });
        let stdout = child.stdout.take().ok_or_else(|| start("The debug adapter started without a stdout pipe."))?;
        let writer: Box<dyn Write + Send> = match port {
            None => {
                spawn_reader(stdout, shared.clone(), on_event.clone(), Mode::Protocol);
                Box::new(child.stdin.take().ok_or_else(|| start("The debug adapter started without a stdin pipe."))?)
            }
            Some(port) => {
                // Over TCP, stdout is just log output.
                spawn_reader(stdout, shared.clone(), on_event.clone(), Mode::Log { is_error: false });
                let stream = connect(port, &mut child)?;
                spawn_reader(stream.try_clone().map_err(|e| DapError::Start { what: e.to_string(), source: Some(e) })?, shared.clone(), on_event, Mode::Protocol);
                Box::new(stream)
            }
        };
        Ok(Self { child: Mutex::new(Some(child)), writer: Mutex::new(writer), shared })
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.locked().as_ref().map(Child::id)
    }

    /// Sends a request; the answer comes through the returned [`Pending`].
    pub fn begin(&self, command: &str, arguments: Value) -> Pending {
        let (tx, rx) = mpsc::channel();
        let seq = {
            let mut s = self.shared.locked();
            if s.finished {
                let _ = tx.send(Err(DapError::Exited));
                return Pending(rx);
            }
            s.seq += 1;
            let seq = s.seq;
            s.pending.insert(seq, tx);
            seq
        };
        self.send(&json!({ "seq": seq, "type": "request", "command": command, "arguments": arguments }));
        Pending(rx)
    }

    /// Sends a request and waits for its answer.
    pub fn request(&self, command: &str, arguments: Value) -> Result<Value, DapError> {
        self.begin(command, arguments).wait()
    }

    /// Answers a reverse request.
    pub fn respond(&self, request: &Value, success: bool, body: Value, message: Option<&str>) {
        let seq = {
            let mut s = self.shared.locked();
            s.seq += 1;
            s.seq
        };
        let mut response = json!({
            "seq": seq, "type": "response", "command": request["command"],
            "request_seq": request["seq"], "success": success, "body": body,
        });
        if let Some(m) = message {
            response["message"] = json!(m);
        }
        self.send(&response);
    }

    fn send(&self, message: &Value) {
        let mut w = self.writer.locked();
        let _ = w.write_all(&encode(message)).and_then(|_| w.flush());
    }

    /// Stops the adapter and what it started.
    pub fn terminate(&self) {
        if let Some(mut child) = self.child.locked().take() {
            if child.try_wait().ok().flatten().is_none() {
                crate::env::kill_tree(child.id());
                let deadline = Instant::now() + Duration::from_secs(2);
                while child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        fail_pending(&self.shared);
    }
}

impl Drop for DapClient {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn connect(port: u16, child: &mut Child) -> Result<TcpStream, DapError> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)) {
            return Ok(stream);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(start(format!("The debug adapter didn't open port {port}.")))
}

enum Mode {
    Protocol,
    Log { is_error: bool },
}

fn spawn_reader(mut source: impl Read + Send + 'static, shared: Arc<Mutex<Shared>>, on_event: Callback, mode: Mode) {
    std::thread::spawn(move || {
        let mut framer = Framer::default();
        let mut buf = [0u8; 65536];
        loop {
            let n = match source.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            match mode {
                Mode::Log { is_error } => {
                    if is_error {
                        let mut s = shared.locked();
                        s.stderr_tail.extend_from_slice(&buf[..n]);
                        let len = s.stderr_tail.len();
                        if len > 4096 {
                            s.stderr_tail.drain(..len - 4096);
                        }
                    }
                    on_event(DapEvent::Log { text: String::from_utf8_lossy(&buf[..n]).into_owned(), is_error });
                }
                Mode::Protocol => {
                    for message in framer.append(&buf[..n]) {
                        dispatch(message, &shared, &on_event);
                    }
                }
            }
        }
        if matches!(mode, Mode::Protocol) {
            finish(&shared, &on_event);
        }
    });
}

fn dispatch(message: Value, shared: &Mutex<Shared>, on_event: &Callback) {
    match message["type"].as_str() {
        Some("response") => {
            let Some(seq) = message["request_seq"].as_i64() else { return };
            let Some(tx) = shared.locked().pending.remove(&seq) else { return };
            let result = if message["success"].as_bool() == Some(true) {
                Ok(message.get("body").cloned().unwrap_or_else(|| json!({})))
            } else {
                Err(DapError::Adapter(
                    message["body"]["error"]["format"]
                        .as_str()
                        .or(message["message"].as_str())
                        .unwrap_or("The debug adapter reported an error.")
                        .to_owned(),
                ))
            };
            let _ = tx.send(result);
        }
        Some("event") => {
            let Some(name) = message["event"].as_str() else { return };
            on_event(DapEvent::Event { name: name.to_owned(), body: message.get("body").cloned().unwrap_or(json!({})) });
        }
        Some("request") => on_event(DapEvent::ReverseRequest(message)),
        _ => {}
    }
}

fn fail_pending(shared: &Mutex<Shared>) {
    let waiting = {
        let mut s = shared.locked();
        s.finished = true;
        std::mem::take(&mut s.pending)
    };
    for tx in waiting.into_values() {
        let _ = tx.send(Err(DapError::Exited));
    }
}

fn finish(shared: &Mutex<Shared>, on_event: &Callback) {
    let (waiting, tail) = {
        let mut s = shared.locked();
        if s.exited_notified {
            return;
        }
        s.finished = true;
        s.exited_notified = true;
        let tail = (!s.stderr_tail.is_empty()).then(|| String::from_utf8_lossy(&s.stderr_tail).into_owned());
        (std::mem::take(&mut s.pending), tail)
    };
    for tx in waiting.into_values() {
        let _ = tx.send(Err(DapError::Exited));
    }
    on_event(DapEvent::Exited { stderr_tail: tail });
}
