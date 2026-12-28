//! The Grok engine end to end: the real `grok` binary against a scripted
//! model on localhost (no key, no network, no cost), driven only with `Op`s
//! and heard only as the panel's `Event`s. Skipped without `grok`: copy the
//! pinned release to ai-agent/bin, or set KORUPSI_GROK (as
//! agent-backends/tests/grok_live.rs).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_backends::settings::Settings;
use serde_json::{json, Value};

use crate::agent::event::Event;
use crate::agent::kind::EngineKind;
use crate::agent::op::{Op, Reply};
use crate::engine::Engine;

#[derive(Clone)]
enum Say {
    Text(&'static str),
    Tool(&'static str, Value),
    /// Holds the answer, so the run can be stopped.
    Slow,
}

#[derive(Default)]
struct Model {
    script: Mutex<VecDeque<Say>>,
}

fn serve(model: Arc<Model>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let model = model.clone();
            std::thread::spawn(move || answer(stream, &model));
        }
    });
    port
}

/// One OpenAI-style streamed completion, from the script.
fn answer(mut stream: TcpStream, model: &Model) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    // The session-title call carries few tools or none: it isn't the turn.
    let turn = request["tools"].as_array().map_or(0, Vec::len) > 5;
    let say = if turn { model.script.lock().unwrap().pop_front().unwrap_or(Say::Text("Done.")) } else { Say::Text("A title") };
    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
    let chunk = |stream: &mut TcpStream, delta: Value, finish: Value| {
        let data = json!({ "id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m", "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
        let _ = write!(stream, "data: {data}\n\n");
        let _ = stream.flush();
    };
    chunk(&mut stream, json!({ "role": "assistant" }), Value::Null);
    let mut finish = "stop";
    match say {
        Say::Text(text) => chunk(&mut stream, json!({ "content": text }), Value::Null),
        Say::Tool(name, args) => {
            finish = "tool_calls";
            let call = json!([{ "index": 0, "id": format!("call_{}", std::process::id()), "type": "function", "function": { "name": name, "arguments": args.to_string() } }]);
            chunk(&mut stream, json!({ "tool_calls": call }), Value::Null);
        }
        Say::Slow => {
            chunk(&mut stream, json!({ "content": "Working " }), Value::Null);
            std::thread::sleep(Duration::from_secs(30));
        }
    }
    chunk(&mut stream, json!({}), json!(finish));
    let usage = json!({ "id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m", "choices": [], "usage": { "prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120 } });
    let _ = write!(stream, "data: {usage}\n\ndata: [DONE]\n\n");
}

fn binary() -> Option<PathBuf> {
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ai-agent/bin/grok");
    std::env::var("KORUPSI_GROK").ok().map(PathBuf::from).or(dev.is_file().then_some(dev))
}

struct Run {
    /// Held the way the panel holds it: locked while sending.
    engine: Arc<Mutex<Option<Engine>>>,
    events: Receiver<Event>,
    model: Arc<Model>,
    workspace: PathBuf,
}

impl Run {
    fn send(&self, op: Op) {
        self.engine.lock().unwrap().as_ref().expect("running").send(&op).unwrap();
    }

    fn say(&self, lines: Vec<Say>) {
        self.model.script.lock().unwrap().extend(lines);
    }

    /// Events until `stop` matches, answering permission cards with `answer`.
    fn until(&self, stop: impl Fn(&Event) -> bool, answer: impl Fn(&str) -> Reply) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            let Ok(event) = self.events.recv_timeout(Duration::from_millis(200)) else { continue };
            if let Event::PermissionRequest { request_id, tool_name, .. } = &event {
                self.send(Op::Answer { request_id: request_id.clone(), reply: answer(tool_name) });
            }
            let done = stop(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
        panic!("timed out; saw {seen:#?}");
    }

    fn turn(&self, prompt: &str, answer: impl Fn(&str) -> Reply) -> Vec<Event> {
        self.send(Op::prompt(prompt, &[]));
        self.until(|e| matches!(e, Event::Result { .. }), answer)
    }
}

fn allow(_: &str) -> Reply {
    Reply::Allow { input: Value::Null }
}

/// "ask Write", "run Write", "end": what the panel would show, in order.
fn trail(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::PermissionRequest { tool_name, .. } => Some(format!("ask {tool_name}")),
            Event::ToolUse { name, .. } => Some(format!("run {name}")),
            Event::ToolResult { is_error: true, .. } => Some("failed".into()),
            Event::Result { is_error: true, .. } => Some("stopped".into()),
            _ => None,
        })
        .collect()
}

fn start(program: &Path, root: &Path, port: u16, model: Arc<Model>) -> Run {
    let s = Settings {
        provider: "custom".into(),
        api_type: Some("openai".into()),
        base_url: Some(format!("http://127.0.0.1:{port}/v1")),
        model: "mock-1".into(),
        thinking: "off".into(),
        approval: "ask".into(),
        grok_path: Some(program.to_string_lossy().into_owned()),
        env: vec![("HOME".into(), root.join("home").to_string_lossy().into_owned())],
        ..Settings::default()
    };
    let workspace = root.join("ws");
    let engine: Arc<Mutex<Option<Engine>>> = Arc::new(Mutex::new(None));
    let (sender, events) = channel();
    let held = engine.clone();
    let on_event = move |event| {
        // As the panel's flush_outbox does: this would deadlock if events
        // came inside `send`, which runs with the engine locked.
        drop(held.lock().unwrap());
        let _ = sender.send(event);
    };
    let started = super::makelar::start_with(EngineKind::Makelar, &s, Some("not-a-real-key"), &root.join("data"), workspace.to_str(), None, on_event, |_, _| {})
        .expect("grok starts");
    *engine.lock().unwrap() = Some(started);
    Run { engine, events, model, workspace }
}

#[test]
fn grok_runs_as_an_engine() {
    let Some(program) = binary() else {
        eprintln!("skipped: no grok binary");
        return;
    };
    let root = std::env::temp_dir().join(format!("makelar-grok-engine-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let root = root.canonicalize().unwrap();
    let model = Arc::new(Model::default());
    let port = serve(model.clone());
    let run = start(&program, &root, port, model);

    // The session's id comes first, as Claude Code's does.
    let start = run.until(|e| matches!(e, Event::Init { .. }), allow);
    assert!(matches!(start.last(), Some(Event::Init { model, session_id, .. }) if model == "mock-1" && !session_id.is_empty()));

    // A write asks as Claude Code's Write does, and happens.
    run.say(vec![Say::Tool("write", json!({ "file_path": "new.txt", "content": "fresh\n" })), Say::Text("Wrote it.")]);
    let events = run.turn("write", allow);
    assert_eq!(trail(&events), ["ask Write", "run Write"], "{events:#?}");
    assert!(events.iter().any(|e| matches!(e, Event::PermissionRequest { input, .. } if input["file_path"] == "new.txt")));
    assert!(events.iter().any(|e| matches!(e, Event::Text(t) if t.contains("Wrote it."))));
    assert!(events.iter().any(|e| matches!(e, Event::AssistantUsage(u) if u.output_tokens == 20)));
    assert_eq!(std::fs::read_to_string(run.workspace.join("new.txt")).unwrap(), "fresh\n");

    // Always allow: the next command doesn't ask.
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo one", "description": "One" })), Say::Text("Ok.")]);
    assert_eq!(trail(&run.turn("again", |_| Reply::AllowAlways { input: Value::Null, rules: json!([]) })), ["ask Bash", "run Bash"]);
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo two", "description": "Two" })), Say::Text("Ok.")]);
    assert_eq!(trail(&run.turn("again", allow)), ["run Bash"]);

    // Deny: the file stays as it was.
    run.say(vec![Say::Tool("write", json!({ "file_path": "denied.txt", "content": "no\n" }))]);
    let events = run.turn("write", |_| Reply::Deny { message: "no".into() });
    assert_eq!(trail(&events), ["ask Write", "run Write", "failed", "stopped"], "{events:#?}");
    assert!(!run.workspace.join("denied.txt").exists());

    // Stop mid-reply, then go on.
    run.say(vec![Say::Slow]);
    run.send(Op::prompt("slow", &[]));
    run.until(|e| matches!(e, Event::TextDelta(_)), allow);
    run.send(Op::Interrupt { cancel_queued: false });
    let events = run.until(|e| matches!(e, Event::Result { .. }), allow);
    assert!(matches!(events.last(), Some(Event::Result { is_error: true, .. })));
    run.say(vec![Say::Text("Back.")]);
    assert!(run.turn("again", allow).iter().any(|e| matches!(e, Event::Text(t) if t.contains("Back."))));

    // What Grok doesn't offer is answered, so nothing waits on it.
    run.send(Op::Control { request_id: "korupsi-c9".into(), request: json!({ "subtype": "mcp_status" }) });
    let events = run.until(|e| matches!(e, Event::ControlResponse { .. }), allow);
    assert!(matches!(events.last(), Some(Event::ControlResponse { request_id, error: Some(_), .. }) if request_id == "korupsi-c9"));

    drop(run);
    assert!(root.join("data/grok/sessions").exists(), "Grok's home is the data folder's");
    let _ = std::fs::remove_dir_all(&root);
}
