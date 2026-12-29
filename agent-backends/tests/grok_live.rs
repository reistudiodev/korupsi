// Unix only: drives fake tools written as shell scripts.
#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "integration test: a failed step fails the test")]

//! The real `grok` binary against a scripted model on localhost: no key, no
//! network, no cost. What a transcript can't prove lives here: that the
//! config.toml we write is accepted and does what it says. Skipped without
//! `grok`: copy the pinned release to ai-agent/bin, or set KORUPSI_GROK.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use agent_backends::acp::{AcpOptions, AcpSession, Extras};
use agent_backends::backend::Reply;
use agent_backends::events::Event;
use agent_backends::{grok, settings::Settings};

const KEY: &str = "not-a-real-key";

#[derive(Clone)]
enum Say {
    Text(&'static str),
    Think(&'static str, &'static str),
    Tool(&'static str, Value),
    /// Holds the answer, so the run can be stopped.
    Slow,
}

#[derive(Default)]
struct Model {
    script: Mutex<VecDeque<Say>>,
    auth: Mutex<Vec<String>>,
    tool_counts: Mutex<Vec<usize>>,
    /// Every call that was a turn, whole.
    requests: Mutex<Vec<Value>>,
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

fn answer(mut stream: TcpStream, model: &Model) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut length, mut auth) = (0, String::new());
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let lower = line.to_lowercase();
        if let Some(value) = lower.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        if lower.starts_with("authorization:") {
            auth = line.trim().to_string();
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
    let tools = request["tools"].as_array().map_or(0, Vec::len);
    model.auth.lock().unwrap().push(auth);
    // The session-title call carries few tools or none: it isn't the turn.
    let say = if tools > 5 {
        model.tool_counts.lock().unwrap().push(tools);
        model.requests.lock().unwrap().push(request.clone());
        model.script.lock().unwrap().pop_front().unwrap_or(Say::Text("Done."))
    } else {
        Say::Text("A title")
    };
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
        Say::Think(thought, text) => {
            chunk(&mut stream, json!({ "reasoning_content": thought }), Value::Null);
            chunk(&mut stream, json!({ "content": text }), Value::Null);
        }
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
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ai-agent/bin/grok");
    std::env::var("KORUPSI_GROK").ok().map(PathBuf::from).or(dev.is_file().then_some(dev))
}

struct Run {
    session: AcpSession,
    events: Receiver<Event>,
    model: Arc<Model>,
    workspace: PathBuf,
    session_id: Option<String>,
}

fn temp_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!("korupsi-grok-live-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    // The folder must not resolve through a symlink for path comparisons.
    root.canonicalize().unwrap()
}

#[derive(Default)]
struct Setup {
    resume: Option<String>,
    thinking: Option<&'static str>,
    model: Option<&'static str>,
    home: grok::Home,
    extras: Extras,
}

fn start(program: &Path, root: &Path, model: Arc<Model>, port: u16, approval: &str, resume: Option<String>) -> Run {
    start_with(program, root, model, port, approval, Setup { resume, ..Setup::default() })
}

fn start_with(program: &Path, root: &Path, model: Arc<Model>, port: u16, approval: &str, setup: Setup) -> Run {
    let resume = setup.resume;
    let s = Settings {
        provider: "custom".into(),
        api_type: Some("openai".into()),
        base_url: Some(format!("http://127.0.0.1:{port}/v1")),
        model: setup.model.unwrap_or("mock-1").into(),
        thinking: setup.thinking.unwrap_or("off").into(),
        approval: approval.into(),
        env: vec![("HOME".into(), root.join("home").to_string_lossy().into_owned()), ("XAI_API_KEY".into(), "must-not-arrive".into())],
        ..Settings::default()
    };
    let (home, config) = grok::write_home(&root.join("data"), &s, &setup.home).unwrap();
    let workspace = root.join("ws");
    let install = agent_backends::pi::Install { program: program.to_path_buf(), prefix: Vec::new(), path_env: Some("/usr/bin:/bin".into()) };
    let (sender, events) = channel();
    let sender = Mutex::new(sender);
    let session = AcpSession::start(
        AcpOptions { install: &install, settings: &s, model: &config, home: &home, api_key: Some(KEY), workspace: workspace.to_str(), resume, trust_project: false, extras: setup.extras },
        move |event| {
            let _ = sender.lock().unwrap().send(event);
        },
        |_| {},
    )
    .unwrap();
    Run { session, events, model, workspace, session_id: None }
}

impl Run {
    fn say(&self, lines: Vec<Say>) {
        self.model.script.lock().unwrap().extend(lines);
    }

    /// Events until `stop` matches, answering approvals with `answer`.
    fn until(&mut self, stop: impl Fn(&Event) -> bool, mut answer: impl FnMut(&str) -> Reply) -> Vec<Event> {
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            let Ok(event) = self.events.recv_timeout(Duration::from_millis(200)) else { continue };
            if let Event::Response { command, data, .. } = &event {
                if command == "get_state" {
                    self.session_id = data["sessionId"].as_str().map(str::to_string);
                }
            }
            if let Event::Approval { request_id, tool, .. } = &event {
                self.session.reply(request_id, &answer(tool)).unwrap();
            }
            let done = stop(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
        panic!("timed out; saw {seen:#?}");
    }

    fn turn(&mut self, prompt: &str, answer: impl FnMut(&str) -> Reply) -> Vec<Event> {
        self.session.prompt(prompt, &[]).unwrap();
        self.until(|e| matches!(e, Event::Settled { .. }), answer)
    }
}

fn allow(_: &str) -> Reply {
    Reply::Value("Allow".into())
}

fn trail(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Approval { tool, .. } => Some(format!("ask {tool}")),
            Event::ToolStart { name, .. } => Some(format!("run {name}")),
            Event::ToolEnd { is_error: true, .. } => Some("failed".into()),
            Event::Settled { aborted: true } => Some("stopped".into()),
            _ => None,
        })
        .collect()
}

fn text(events: &[Event]) -> String {
    events.iter().filter_map(|e| if let Event::TextEnd(t) = e { Some(t.as_str()) } else { None }).collect()
}

#[test]
fn grok_runs_behind_the_panel() {
    let Some(program) = binary() else {
        eprintln!("skipped: no grok binary");
        return;
    };
    let root = temp_root();
    let model = Arc::new(Model::default());
    let port = serve(model.clone());
    let mut run = start(&program, &root, model.clone(), port, "ask", None);

    // Chat, with thinking, on the key we gave and on no other.
    run.say(vec![Say::Think("Let me think.", "Hello there.")]);
    let events = run.turn("hi", allow);
    assert_eq!(text(&events), "Hello there.");
    assert!(events.contains(&Event::ThinkingStart) && events.contains(&Event::ThinkingEnd));
    assert!(events.iter().any(|e| matches!(e, Event::AssistantEnd { usage, .. } if usage.output == 20)));
    {
        // Some calls carry no key at all; none may carry another one.
        let auth = model.auth.lock().unwrap();
        assert!(auth.iter().any(|a| a.contains(KEY)));
        assert!(auth.iter().all(|a| a.is_empty() || a.contains(KEY)), "only our key: {auth:?}");
    }
    let tools = model.tool_counts.lock().unwrap()[0];
    assert!(tools <= 9, "the agent definition trims the tools, got {tools}");

    // A write asks, and happens.
    run.say(vec![Say::Tool("write", json!({ "file_path": "new.txt", "content": "fresh\n" })), Say::Text("Wrote it.")]);
    let events = run.turn("write", allow);
    assert_eq!(trail(&events), ["ask write", "run write"]);
    assert_eq!(std::fs::read_to_string(run.workspace.join("new.txt")).unwrap(), "fresh\n");

    // A command Grok calls read-only asks too: the rule in config.toml.
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo hi", "description": "Say hi" })), Say::Text("Ran it.")]);
    let events = run.turn("run", allow);
    assert_eq!(trail(&events), ["ask bash", "run bash"], "{events:#?}");
    assert!(events.iter().any(|e| matches!(e, Event::ToolEnd { output, .. } if output.contains("hi"))));

    // Always Allow: the next one doesn't ask.
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo one", "description": "One" })), Say::Text("Ok.")]);
    assert_eq!(trail(&run.turn("again", |_| Reply::Value("Always Allow".into()))), ["ask bash", "run bash"]);
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo two", "description": "Two" })), Say::Text("Ok.")]);
    assert_eq!(trail(&run.turn("again", allow)), ["run bash"]);

    // Deny ends the turn, and the file stays as it was.
    run.say(vec![Say::Tool("write", json!({ "file_path": "denied.txt", "content": "no\n" }))]);
    let events = run.turn("write", |_| Reply::Value("Deny".into()));
    assert_eq!(trail(&events), ["ask write", "run write", "failed", "stopped"]);
    assert!(!run.workspace.join("denied.txt").exists());

    // Stop, then send again.
    run.say(vec![Say::Slow]);
    run.session.prompt("slow", &[]).unwrap();
    run.until(|e| matches!(e, Event::TextDelta(_)), allow);
    run.session.abort().unwrap();
    let events = run.until(|e| matches!(e, Event::Settled { .. }), allow);
    assert_eq!(events.last(), Some(&Event::Settled { aborted: true }));
    run.say(vec![Say::Text("Back.")]);
    assert_eq!(text(&run.turn("again", allow)), "Back.");

    // A restart continues the conversation without replaying it.
    let id = run.session_id.clone().expect("a session id");
    drop(run);
    let mut run = start(&program, &root, model.clone(), port, "ask", Some(id.clone()));
    run.say(vec![Say::Text("Still here.")]);
    let events = run.turn("still there?", allow);
    assert_eq!(text(&events), "Still here.", "{events:#?}");
    assert_eq!(run.session_id.as_deref(), Some(id.as_str()));
    assert!(!events.iter().any(|e| matches!(e, Event::Notice { .. })));
    drop(run);

    // `~/.grok` stayed untouched: everything is in the plugin's folder.
    assert!(!root.join("home/.grok/config.toml").exists());
    assert!(root.join("data/grok/sessions").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn approval_modes_on_the_real_agent() {
    let Some(program) = binary() else {
        eprintln!("skipped: no grok binary");
        return;
    };
    let edit = || Say::Tool("write", json!({ "file_path": "e.txt", "content": "e\n" }));
    let bash = || Say::Tool("run_terminal_command", json!({ "command": "echo b", "description": "B" }));

    let root = temp_root();
    let model = Arc::new(Model::default());
    let port = serve(model.clone());
    let mut run = start(&program, &root, model.clone(), port, "edits", None);
    run.say(vec![edit(), bash(), Say::Text("Done.")]);
    assert_eq!(trail(&run.turn("go", allow)), ["run write", "ask bash", "run bash"]);
    drop(run);

    let model = Arc::new(Model::default());
    let port = serve(model.clone());
    let root_auto = root.join("auto");
    std::fs::create_dir_all(root_auto.join("ws")).unwrap();
    std::fs::create_dir_all(root_auto.join("home")).unwrap();
    let mut run = start(&program, &root_auto, model.clone(), port, "auto", None);
    run.say(vec![edit(), Say::Tool("run_terminal_command", json!({ "command": "touch made.txt", "description": "Make" })), Say::Text("Done.")]);
    assert_eq!(trail(&run.turn("go", allow)), ["run write", "run bash"], "nothing asks");
    assert!(run.workspace.join("made.txt").exists());
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

/// Starts the fake model and an isolated folder for one scenario.
fn scenario() -> Option<(PathBuf, PathBuf, Arc<Model>, u16)> {
    let Some(program) = binary() else {
        eprintln!("skipped: no grok binary");
        return None;
    };
    let root = temp_root();
    let model = Arc::new(Model::default());
    let port = serve(model.clone());
    Some((program, root, model, port))
}

/// Everything the model was sent in one call, as text.
fn sent(model: &Model, call: usize) -> String {
    model.requests.lock().unwrap()[call]["messages"].to_string()
}

fn last_call(model: &Model) -> usize {
    model.requests.lock().unwrap().len() - 1
}

#[test]
fn questions_reach_the_card_and_answers_reach_the_model() {
    let Some((program, root, model, port)) = scenario() else { return };
    let mut run = start(&program, &root, model.clone(), port, "ask", None);
    let question = json!({ "questions": [{ "question": "Which login?", "options": [{ "label": "Email", "description": "Use email" }, { "label": "Google", "description": "Use Google" }] }] });
    run.say(vec![Say::Tool("ask_user_question", question.clone()), Say::Text("Email it is.")]);
    run.session.prompt("ask me", &[]).unwrap();
    let events = run.until(|e| matches!(e, Event::Ask { .. }), allow);
    let Some(Event::Ask { request_id, question: asked, options, .. }) = events.last() else { panic!() };
    assert_eq!((asked.as_str(), options.len()), ("Which login?", 2));
    run.session.reply(request_id, &Reply::Ask { answers: vec!["Google".into()], custom: None }).unwrap();
    let events = run.until(|e| matches!(e, Event::Settled { .. }), allow);
    assert_eq!(text(&events), "Email it is.");
    assert!(!events.iter().any(|e| matches!(e, Event::ToolEnd { is_error: true, .. })), "{events:#?}");
    assert!(sent(&model, last_call(&model)).contains("Google"), "the model got the answer");

    // A typed answer.
    run.say(vec![Say::Tool("ask_user_question", question), Say::Text("Noted.")]);
    run.session.prompt("ask again", &[]).unwrap();
    let events = run.until(|e| matches!(e, Event::Ask { .. }), allow);
    let Some(Event::Ask { request_id, .. }) = events.last() else { panic!() };
    run.session.reply(request_id, &Reply::Ask { answers: Vec::new(), custom: Some("Passkeys".into()) }).unwrap();
    run.until(|e| matches!(e, Event::Settled { .. }), allow);
    assert!(sent(&model, last_call(&model)).contains("Passkeys"));
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn thinking_and_images_reach_the_model() {
    let Some((program, root, model, port)) = scenario() else { return };
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { thinking: Some("high"), ..Setup::default() });
    run.say(vec![Say::Text("Hi.")]);
    let events = run.until_ready_then("hi");
    assert!(events.iter().any(|e| matches!(e, Event::Response { command, data, .. } if command == "get_available_thinking_levels" && data["levels"][0] == "off")), "{events:#?}");
    assert_eq!(model.requests.lock().unwrap()[0]["reasoning_effort"], "high");

    // Grok drops anything under 512 pixels.
    let png = "iVBORw0KGgoAAAANSUhEUgAAACAAAAAgCAIAAAD8GO2jAAAAKElEQVR4nO3NsQ0AAAzCMP5/un0CNkuZ41wybXsHAAAAAAAAAAAAxR4yw/wuPL6QkAAAAABJRU5ErkJggg==";
    run.say(vec![Say::Text("A dot.")]);
    run.session.prompt("what is this", &[("image/png".to_string(), png.to_string())]).unwrap();
    run.until(|e| matches!(e, Event::Settled { .. }), allow);
    let body = sent(&model, last_call(&model));
    assert!(body.contains("image_url") && body.contains(png), "{body}");
    drop(run);

    // Off asks for nothing, and restarting changes it for the same session.
    let id = run_id(&root);
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { resume: id, ..Setup::default() });
    run.say(vec![Say::Text("Off.")]);
    run.turn("again", allow);
    assert!(model.requests.lock().unwrap().last().unwrap().get("reasoning_effort").is_none());
    drop(run);

    // And back on.
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { resume: run_id(&root), thinking: Some("low"), ..Setup::default() });
    run.say(vec![Say::Text("On.")]);
    run.turn("again", allow);
    assert_eq!(model.requests.lock().unwrap().last().unwrap()["reasoning_effort"], "low");
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

impl Run {
    /// A first turn, keeping the events from before the prompt too.
    fn until_ready_then(&mut self, prompt: &str) -> Vec<Event> {
        self.turn(prompt, allow)
    }
}

/// The only session in `root`.
fn run_id(root: &Path) -> Option<String> {
    let sessions = root.join("data/grok/sessions");
    let group = std::fs::read_dir(sessions).ok()?.flatten().find(|e| e.path().is_dir())?;
    std::fs::read_dir(group.path()).ok()?.flatten().find(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned())
}

#[test]
fn a_new_model_continues_the_conversation() {
    let Some((program, root, model, port)) = scenario() else { return };
    let mut run = start(&program, &root, model.clone(), port, "ask", None);
    run.say(vec![Say::Text("Remembered: tulip.")]);
    run.turn("the word is tulip", allow);
    let id = run.session_id.clone();
    drop(run);
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { resume: id, model: Some("mock-2"), ..Setup::default() });
    run.say(vec![Say::Text("Tulip.")]);
    let events = run.turn("what was the word?", allow);
    assert!(!events.iter().any(|e| matches!(e, Event::Notice { .. })), "{events:#?}");
    assert_eq!(model.requests.lock().unwrap().last().unwrap()["model"], "mock-2");
    assert!(sent(&model, last_call(&model)).contains("tulip"), "the same conversation");
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rewind_makes_the_model_forget() {
    let Some((program, root, model, port)) = scenario() else { return };
    let mut run = start(&program, &root, model.clone(), port, "ask", None);
    run.say(vec![Say::Text("One.")]);
    run.turn("first tulip", allow);
    run.say(vec![Say::Text("Two.")]);
    run.turn("second orchid", allow);
    run.say(vec![Say::Text("Three.")]);
    run.turn("third lily", allow);
    let id = run.session_id.clone();
    drop(run);

    // The panel's second message: it and what followed go.
    let extras = Extras { rewind: Some(1), ..Extras::default() };
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { resume: id.clone(), extras, ..Setup::default() });
    run.say(vec![Say::Text("Back.")]);
    let events = run.turn("fourth rose", allow);
    assert!(!events.iter().any(|e| matches!(e, Event::Notice { is_error: true, .. })), "{events:#?}");
    let body = sent(&model, last_call(&model));
    assert!(body.contains("first tulip") && body.contains("fourth rose"), "{body}");
    assert!(!body.contains("orchid") && !body.contains("lily"), "{body}");
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_guard_stops_a_runaway_on_the_real_agent() {
    let Some((program, root, model, port)) = scenario() else { return };
    let mut run = start(&program, &root, model.clone(), port, "auto", None);
    run.say((0..60).map(|n| Say::Tool("run_terminal_command", json!({ "command": format!("echo {n}"), "description": "Say" }))).collect());
    run.session.prompt("loop", &[]).unwrap();
    let events = run.until(|e| matches!(e, Event::Question { .. }), allow);
    assert_eq!(events.iter().filter(|e| matches!(e, Event::ToolStart { .. })).count(), 50);
    assert!(!events.iter().any(|e| matches!(e, Event::Settled { .. })));
    let Some(Event::Question { request_id, .. }) = events.last() else { panic!() };
    run.session.reply(request_id, &Reply::Confirm(true)).unwrap();
    run.say(vec![Say::Text("Finished.")]);
    model.script.lock().unwrap().retain(|s| matches!(s, Say::Text(_)));
    let events = run.until(|e| matches!(e, Event::Settled { .. }), allow);
    assert_eq!(text(&events), "Finished.", "{events:#?}");
    assert_eq!(events.last(), Some(&Event::Settled { aborted: false }));
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

/// An executable script in `dir`.
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

const PLUGIN: &str = env!("CARGO_BIN_EXE_grok-tools");

#[test]
fn rtk_rewrites_before_the_approval_card() {
    let Some((program, root, model, port)) = scenario() else { return };
    let rtk = script(&root.join("tools"), "rtk", r#"case "$2" in "echo plain") echo "echo rewritten" ;; *) exit 1 ;; esac"#);
    let home = grok::Home { hook: Some(grok::rtk_hook(Path::new(PLUGIN), &rtk)), ..grok::Home::default() };
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { home, ..Setup::default() });
    run.say(vec![Say::Tool("run_terminal_command", json!({ "command": "echo plain", "description": "Say" })), Say::Text("Ok.")]);
    let events = run.turn("run", allow);
    let asked = events.iter().find_map(|e| if let Event::Approval { input, .. } = e { Some(input.clone()) } else { None }).expect("asked");
    assert_eq!(asked["command"], "echo rewritten", "{events:#?}");
    assert!(events.iter().any(|e| matches!(e, Event::ToolEnd { output, .. } if output.contains("rewritten"))), "{events:#?}");
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_code_graph_works_over_mcp() {
    let Some((program, root, model, port)) = scenario() else { return };
    let tools = root.join("tools");
    script(&tools, "korupsi-graph", r#"echo "src/a.rs:3 $1 $2""#);
    let path = format!("{}:/usr/bin:/bin", tools.display());
    let server = grok::McpServer { name: grok::GRAPH_SERVER.into(), command: PLUGIN.into(), args: vec![grok::GRAPH_SERVER_FLAG.into()], env: vec![("PATH".into(), path)] };
    let home = grok::Home { hook: None, servers: vec![server], system_prompt: None };
    let extras = Extras { rules: Some(grok::rules(None, true)), ..Extras::default() };
    let mut run = start_with(&program, &root, model.clone(), port, "ask", Setup { home, extras, ..Setup::default() });
    let lookup = json!({ "tool_name": "code_graph__lookup", "tool_input": { "command": "find", "target": "main" } });
    // Servers connect in the background: a real model takes longer than this
    // to answer, the fake one answers at once.
    std::thread::sleep(Duration::from_secs(2));
    run.say(vec![Say::Tool("use_tool", lookup), Say::Text("Found.")]);
    let events = run.turn("where is main", allow);
    assert!(!events.iter().any(|e| matches!(e, Event::Approval { .. })), "a lookup asks nothing");
    let graph = events.iter().find_map(|e| match e {
        Event::ToolStart { name, args, .. } if name == "code_graph" => Some(args.clone()),
        _ => None,
    });
    assert_eq!(graph, Some(json!({ "command": "find", "target": "main" })), "{events:#?}");
    assert!(events.iter().any(|e| matches!(e, Event::ToolEnd { output, is_error: false, .. } if output.contains("src/a.rs:3 find main"))), "{events:#?}");
    drop(run);
    let _ = std::fs::remove_dir_all(&root);
}
