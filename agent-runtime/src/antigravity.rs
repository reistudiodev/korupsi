//! Google Antigravity's `agy`, through the Antigravity plugin's library:
//! its stream-json events in the panel's shape, and the panel's `Op`s as
//! its input. Steps are numbered (`step_index`), not named: a step's text
//! arrives in pieces and is whole at `ResponseEnd`; a tool's id is its step.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};

use antigravity::agy::{self, Session, SessionOptions};
use antigravity::events::{Event as Agy, Usage};
use serde_json::{json, Value};

use crate::event::{Event, ModelUsageStats};
use crate::op::{Op, Reply};

/// The model when none was picked: the Antigravity panel's default.
pub const DEFAULT_MODEL: &str = "gemini-3.8-flash";

/// The models offered in Settings: `agy`'s built-in list.
pub fn models() -> &'static [(&'static str, &'static str)] {
    agy::DEFAULT_MODELS
}

/// Turns `agy`'s events into the panel's.
#[derive(Debug, Default)]
pub struct Translator {
    model: String,
    /// Text of the steps still being written.
    text: HashMap<usize, String>,
    /// Steps whose thinking started.
    thinking: HashSet<usize>,
    /// Requests waiting for an answer.
    asked: HashSet<String>,
    /// Text arrived in this turn: else the result's `response` is the reply.
    replied: bool,
    /// A turn runs: agy takes one message at a time.
    busy: bool,
    /// Messages typed mid-turn (uuid, text): they wait here for the turn
    /// to end, and can be taken back until then.
    held: VecDeque<(String, String)>,
    /// Each message written to agy, in order, until agy starts it: its uuid,
    /// None for one the panel already shows.
    starts: VecDeque<Option<String>>,
}

fn step(index: usize) -> String {
    format!("step-{index}")
}

fn usage_events(model: &str, usage: &Usage) -> Vec<Event> {
    let stats = ModelUsageStats {
        model: model.to_string(),
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        thinking_tokens: usage.thinking_tokens,
        ..ModelUsageStats::default()
    };
    vec![Event::ContextTokens(usage.input_tokens + usage.cache_read_tokens + usage.output_tokens), Event::AssistantUsage(stats)]
}

impl Translator {
    pub fn new(model: &str) -> Translator {
        Translator { model: model.to_string(), ..Translator::default() }
    }

    pub fn event(&mut self, event: Agy) -> Vec<Event> {
        match event {
            Agy::Init { conversation_id, .. } if !conversation_id.is_empty() => {
                vec![Event::Init { model: self.model.clone(), session_id: conversation_id, mcp_servers: Vec::new() }]
            }
            // agy starts each message it was given with a `user_input` step.
            Agy::UserInput { .. } => match self.starts.pop_front().flatten() {
                Some(uuid) => vec![Event::CommandLifecycle { uuid, state: "started".into() }],
                None => Vec::new(),
            },
            Agy::Init { .. } => Vec::new(),
            Agy::TextDelta { step_index, delta } => {
                self.replied = true;
                self.text.entry(step_index).or_default().push_str(&delta);
                vec![Event::TextDelta(delta)]
            }
            Agy::ThinkingDelta { step_index, delta } => {
                let mut out = Vec::new();
                if self.thinking.insert(step_index) {
                    out.push(Event::Thinking);
                }
                out.push(Event::ThinkingText(delta));
                out
            }
            Agy::ResponseEnd { step_index, usage, .. } => {
                let mut out = Vec::new();
                if let Some(text) = self.text.remove(&step_index).filter(|t| !t.trim().is_empty()) {
                    out.push(Event::Text(text));
                }
                if let Some(usage) = usage {
                    out.extend(usage_events(&self.model, &usage));
                }
                out
            }
            Agy::ToolStart { step_index, name, parameters } => {
                let (name, input) = canonical_tool(&name, &parameters);
                vec![Event::ToolUse { id: step(step_index), name, input }]
            }
            Agy::ToolEnd { step_index, output, is_error, .. } => vec![Event::ToolResult { tool_use_id: step(step_index), output, is_error }],
            Agy::PermissionRequest { request_id, tool_name, input } => {
                let (tool_name, input) = canonical_tool(&tool_name, &input);
                self.asked.insert(request_id.clone());
                // An empty list: "Always allow" is offered, agy keeps the rule.
                vec![Event::PermissionRequest { request_id, tool_name, input, suggestions: json!([]) }]
            }
            Agy::Result { status, response, duration, .. } => {
                let mut out = Vec::new();
                let ok = status == "SUCCESS";
                if ok && !self.replied && !response.trim().is_empty() {
                    out.push(Event::Text(response.clone()));
                }
                self.replied = false;
                self.busy = false;
                self.text.clear();
                self.thinking.clear();
                self.asked.clear();
                out.push(Event::Result {
                    is_error: !ok,
                    text: if ok { String::new() } else { format!("Antigravity stopped: {}", if response.is_empty() { status } else { response }) },
                    cost_usd: None,
                    duration_ms: Some((duration * 1000.0) as u64),
                    context_window: None,
                });
                out
            }
            Agy::Notice { text, is_error } => vec![Event::Notice { text, is_error }],
            Agy::AuthRequired { .. } => vec![Event::Notice {
                text: "Antigravity needs you to sign in with Google: finish in the browser window it opened. If the page shows a code, paste it in Settings ▸ Antigravity.".into(),
                is_error: false,
            }],
        }
    }

    /// The text to write to agy now, else None: with `hold`, a queued message
    /// (one with a uuid) waits while a turn runs.
    pub fn prompt(&mut self, uuid: Option<&str>, text: &str, hold: bool) -> Option<String> {
        if let (true, true, Some(uuid)) = (self.busy, hold, uuid) {
            self.held.push_back((uuid.to_string(), text.to_string()));
            return None;
        }
        self.busy = true;
        self.starts.push_back(uuid.map(str::to_string));
        Some(text.to_string())
    }

    /// The held message that starts the next turn, once the last one ended.
    pub fn next_held(&mut self) -> Option<String> {
        if self.busy {
            return None;
        }
        let (uuid, text) = self.held.pop_front()?;
        self.busy = true;
        self.starts.push_back(Some(uuid));
        Some(text)
    }

    /// Takes a held message back; false once agy has it.
    pub fn withdraw(&mut self, uuid: &str) -> bool {
        let before = self.held.len();
        self.held.retain(|(u, _)| u != uuid);
        self.held.len() != before
    }

    /// `agy`'s answer to request `request_id`; None when it isn't waiting.
    pub fn reply(&mut self, request_id: &str, reply: &Reply) -> Option<&'static str> {
        self.asked.remove(request_id).then_some(match reply {
            Reply::Allow { .. } => "allow",
            Reply::AllowAlways { .. } => "always",
            Reply::Deny { .. } => "deny",
        })
    }
}

/// An `agy` tool as the panel knows it: Claude Code's name and arguments.
pub fn canonical_tool(name: &str, args: &Value) -> (String, Value) {
    let path = || {
        ["TargetFile", "AbsolutePath", "Path", "path", "file_path"].iter().find_map(|k| args.get(*k).filter(|v| v.is_string())).cloned().unwrap_or(Value::Null)
    };
    match name {
        "write_to_file" => ("Write".into(), json!({ "file_path": path(), "content": args["CodeContent"] })),
        "replace_file_content" => (
            "Edit".into(),
            json!({ "file_path": path(), "old_string": args["TargetContent"], "new_string": args["ReplacementContent"] }),
        ),
        "multi_replace_file_content" => {
            let edits: Vec<Value> = args["ReplacementChunks"]
                .as_array()
                .map(|c| c.iter().map(|c| json!({ "old_string": c["TargetContent"], "new_string": c["ReplacementContent"] })).collect())
                .unwrap_or_default();
            ("MultiEdit".into(), json!({ "file_path": path(), "edits": edits }))
        }
        "view_file" | "read_file" => ("Read".into(), json!({ "file_path": path() })),
        "run_command" => {
            let command = args.get("CommandLine").or_else(|| args.get("command")).cloned().unwrap_or(Value::Null);
            ("Bash".into(), json!({ "command": command }))
        }
        _ => (name.to_string(), args.clone()),
    }
}

/// A running `agy`.
pub struct AntigravityEngine {
    pub generation: u64,
    session: Arc<Session>,
    /// Settings ▸ Antigravity ▸ Messages sent while it works is Queue.
    hold: bool,
    translator: Arc<Mutex<Translator>>,
    events: mpsc::Sender<Delivery>,
    /// Optional bot persona prepended once to the first prompt of a new conversation.
    pending_persona: Mutex<Option<String>>,
}

enum Delivery {
    Event(Event),
    Exit(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl AntigravityEngine {
    pub fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Prompt { text, images, uuid, .. } => {
                let mut body = text.clone();
                if !images.is_empty() {
                    let refs: Vec<String> = images
                        .iter()
                        .map(|img| format!("@{}", img.path))
                        .filter(|r| !body.contains(r.as_str()))
                        .collect();
                    if !refs.is_empty() {
                        if body.is_empty() {
                            body = refs.join(" ");
                        } else {
                            body.push_str("\n\n");
                            body.push_str(&refs.join(" "));
                        }
                    }
                }
                let effective = match lock(&self.pending_persona).take() {
                    Some(persona) if !persona.trim().is_empty() => {
                        format!("<bot_instructions>\n{}\n</bot_instructions>\n\n{body}", persona.trim())
                    }
                    _ => body,
                };
                let now = lock(&self.translator).prompt(uuid.as_deref(), &effective, self.hold);
                match now {
                    Some(text) => self.session.send_prompt(&text),
                    None => Ok(()),
                }
            }
            Op::Answer { request_id, reply } => {
                // Released before answering: the backend may hand back events
                // at once, and those lock the translator.
                let decision = lock(&self.translator).reply(request_id, reply);
                match decision {
                    Some(decision) => self.session.send_permission(request_id, decision),
                    None => Ok(()),
                }
            }
            // agy can't stop a turn: the process goes, and the next message
            // continues the conversation (`--conversation`).
            Op::Interrupt { .. } => {
                let stopped = Event::Result { is_error: true, text: "Stopped.".into(), cost_usd: None, duration_ms: None, context_window: None };
                let _ = self.events.send(Delivery::Event(stopped));
                self.session.kill();
                Ok(())
            }
            // agy takes its mode at start: the panel restarts it, and the
            // conversation goes on (`--conversation`).
            Op::SetMode { .. } => Err(io::Error::other("Antigravity takes a new mode from the next message")),
            Op::Control { request_id, request } if request["subtype"] == "cancel_async_message" => {
                let uuid = request["message_uuid"].as_str().unwrap_or_default().to_string();
                let taken = lock(&self.translator).withdraw(&uuid);
                let error = (!taken).then(|| "Antigravity already took this message.".to_string());
                let _ = self.events.send(Delivery::Event(Event::ControlResponse { request_id: request_id.clone(), error, response: Value::Null }));
                if taken {
                    let _ = self.events.send(Delivery::Event(Event::CommandLifecycle { uuid, state: "cancelled".into() }));
                }
                Ok(())
            }
            // The code from Google's sign-in page goes to agy as typed.
            Op::Control { request, .. } if request["subtype"] == "auth_code" => self.session.send_raw_line(request["code"].as_str().unwrap_or_default()),
            Op::Control { request_id, .. } => {
                let error = "Antigravity doesn't offer this.".to_string();
                let _ = self.events.send(Delivery::Event(Event::ControlResponse { request_id: request_id.clone(), error: Some(error), response: Value::Null }));
                Ok(())
            }
        }
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(2 << 32);

/// The chat box's permission mode as agy's `--mode` (see `SessionOptions`).
pub fn agy_mode(mode: &str) -> &'static str {
    match mode {
        "acceptEdits" => "accept-edits",
        "plan" => "plan",
        "auto" => "auto",
        "bypassPermissions" => "bypass",
        _ => "default",
    }
}

/// The chat box's mode for agy's `agentMode` (Settings ▸ Antigravity), or
/// None for "Ask Every Time".
pub fn panel_mode(agent_mode: &str) -> Option<&'static str> {
    match agent_mode {
        "accept-edits" => Some("acceptEdits"),
        "plan" => Some("plan"),
        "auto" => Some("auto"),
        _ => None,
    }
}

/// Starts `agy` with `install`, `model`, `effort`, and permission mode `mode`
/// for `workspace`, continuing conversation `resume`. Events reach `on_event`
/// on a thread of their own, never inside `send`.
#[expect(clippy::too_many_arguments, reason = "each argument is a separate agy launch setting")]
pub fn start_with_install(
    install: &agy::Install,
    api_key: Option<&str>,
    model: &str,
    effort: &str,
    mode: &str,
    workspace: Option<&str>,
    resume: Option<&str>,
    hold: bool,
    rehost: Option<agy::Rehost>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<AntigravityEngine, String> {
    start_with_install_and_persona(install, api_key, model, effort, mode, workspace, resume, None, hold, rehost, on_event, on_exit)
}

/// Starts `agy` with an optional persona/memory prompt injected on the first
/// turn of a fresh conversation (`resume.is_none()`).
#[expect(clippy::too_many_arguments, reason = "each argument is a separate agy launch setting")]
pub fn start_with_install_and_persona(
    install: &agy::Install,
    api_key: Option<&str>,
    model: &str,
    effort: &str,
    mode: &str,
    workspace: Option<&str>,
    resume: Option<&str>,
    system_prompt: Option<String>,
    hold: bool,
    rehost: Option<agy::Rehost>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<AntigravityEngine, String> {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let translator = Arc::new(Mutex::new(Translator::new(model)));
    let (tx, rx) = mpsc::channel::<Delivery>();
    std::thread::spawn(move || {
        for delivery in rx {
            match delivery {
                Delivery::Event(event) => on_event(event),
                Delivery::Exit(stderr) => return on_exit(stderr, generation),
            }
        }
    });
    let (events, exits, reader) = (tx.clone(), tx.clone(), translator.clone());
    // Weak: the session's own reader thread holds this.
    let handle: Arc<OnceLock<Weak<Session>>> = Arc::default();
    let writer = handle.clone();
    let deliver = move |event: Agy| {
        let ended = matches!(event, Agy::Result { .. });
        let (out, next) = {
            let mut t = lock(&reader);
            let out = t.event(event);
            (out, if ended { t.next_held() } else { None })
        };
        for event in out {
            let _ = events.send(Delivery::Event(event));
        }
        if let Some(text) = next {
            if let Some(session) = writer.get().and_then(Weak::upgrade) {
                let _ = session.send_prompt(&text);
            }
        }
    };
    let exited = move |stderr: String| {
        let _ = exits.send(Delivery::Exit(stderr));
    };
    let options =
        SessionOptions { install, workspace, model, effort, mode: agy_mode(mode), api_key, conversation_id: resume, rehost };
    let session = Arc::new(Session::start(options, deliver, exited).map_err(|e| e.to_string())?);
    let _ = handle.set(Arc::downgrade(&session));
    let pending_persona = Mutex::new(if resume.is_none() { system_prompt } else { None });
    Ok(AntigravityEngine { generation, session, hold, translator, events: tx, pending_persona })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(t: &mut Translator, event: Agy) -> Event {
        let mut out = t.event(event);
        assert_eq!(out.len(), 1, "{out:?}");
        out.remove(0)
    }

    #[test]
    fn the_conversation_id_starts_the_session() {
        let mut t = Translator::new("gemini-3.8-flash");
        let init = Agy::Init { conversation_id: "c1".into(), cwd: "/ws".into(), tools: Vec::new(), permission_mode: "accept-edits".into() };
        assert_eq!(one(&mut t, init), Event::Init { model: "gemini-3.8-flash".into(), session_id: "c1".into(), mcp_servers: Vec::new() });
        assert!(t.event(Agy::Init { conversation_id: String::new(), cwd: String::new(), tools: Vec::new(), permission_mode: String::new() }).is_empty());
        assert!(t.event(Agy::UserInput { step_index: 0 }).is_empty());
    }

    #[test]
    fn a_steps_text_streams_then_comes_whole() {
        let mut t = Translator::new("m");
        assert_eq!(one(&mut t, Agy::TextDelta { step_index: 1, delta: "Hel".into() }), Event::TextDelta("Hel".into()));
        t.event(Agy::TextDelta { step_index: 1, delta: "lo".into() });
        let usage = Usage { input_tokens: 100, output_tokens: 20, thinking_tokens: 5, cache_read_tokens: 50, total_tokens: 175 };
        let end = t.event(Agy::ResponseEnd { step_index: 1, duration: Some(1.5), usage: Some(usage) });
        assert_eq!(end[0], Event::Text("Hello".into()));
        assert_eq!(end[1], Event::ContextTokens(170));
        assert!(matches!(&end[2], Event::AssistantUsage(u) if u.thinking_tokens == 5 && u.model == "m"));
    }

    #[test]
    fn thinking_opens_once_per_step() {
        let mut t = Translator::default();
        assert_eq!(t.event(Agy::ThinkingDelta { step_index: 2, delta: "a".into() }), [Event::Thinking, Event::ThinkingText("a".into())]);
        assert_eq!(t.event(Agy::ThinkingDelta { step_index: 2, delta: "b".into() }), [Event::ThinkingText("b".into())]);
    }

    #[test]
    fn tools_get_claudes_names_and_their_step_as_id() {
        let mut t = Translator::default();
        let write = Agy::ToolStart { step_index: 3, name: "write_to_file".into(), parameters: json!({ "TargetFile": "/ws/a.txt", "CodeContent": "x" }) };
        assert_eq!(one(&mut t, write), Event::ToolUse { id: "step-3".into(), name: "Write".into(), input: json!({ "file_path": "/ws/a.txt", "content": "x" }) });
        let end = Agy::ToolEnd { step_index: 3, name: "write_to_file".into(), output: "ok".into(), duration: None, is_error: false };
        assert_eq!(one(&mut t, end), Event::ToolResult { tool_use_id: "step-3".into(), output: "ok".into(), is_error: false });
        assert_eq!(
            canonical_tool("replace_file_content", &json!({ "TargetFile": "a", "TargetContent": "1", "ReplacementContent": "2" })),
            ("Edit".into(), json!({ "file_path": "a", "old_string": "1", "new_string": "2" }))
        );
        let multi = canonical_tool("multi_replace_file_content", &json!({ "TargetFile": "a", "ReplacementChunks": [{ "TargetContent": "1", "ReplacementContent": "2" }] }));
        assert_eq!((multi.0.as_str(), &multi.1["edits"][0]["new_string"]), ("MultiEdit", &json!("2")));
        assert_eq!(canonical_tool("view_file", &json!({ "AbsolutePath": "/ws/m.rs" })), ("Read".into(), json!({ "file_path": "/ws/m.rs" })));
        assert_eq!(canonical_tool("run_command", &json!({ "CommandLine": "ls" })), ("Bash".into(), json!({ "command": "ls" })));
        assert_eq!(canonical_tool("browser_open", &json!({ "url": "x" })).0, "browser_open", "no counterpart: kept");
    }

    #[test]
    fn permissions_answer_as_agy_takes_them() {
        let mut t = Translator::default();
        let ask = Agy::PermissionRequest { request_id: "step-4".into(), tool_name: "run_command".into(), input: json!({ "CommandLine": "rm x" }) };
        assert_eq!(
            one(&mut t, ask.clone()),
            Event::PermissionRequest { request_id: "step-4".into(), tool_name: "Bash".into(), input: json!({ "command": "rm x" }), suggestions: json!([]) }
        );
        assert_eq!(t.reply("step-4", &Reply::Allow { input: Value::Null }), Some("allow"));
        assert_eq!(t.reply("step-4", &Reply::Allow { input: Value::Null }), None, "answered once");
        t.event(ask.clone());
        assert_eq!(t.reply("step-4", &Reply::AllowAlways { input: Value::Null, rules: json!([]) }), Some("always"));
        t.event(ask);
        assert_eq!(t.reply("step-4", &Reply::Deny { message: "no".into() }), Some("deny"));
    }

    #[test]
    fn a_result_ends_the_turn() {
        let mut t = Translator::default();
        let done = |status: &str, response: &str| Agy::Result { conversation_id: "c".into(), status: status.into(), response: response.into(), duration: 4.2, usage: Usage::default() };
        // No text streamed: the response is the reply.
        let out = t.event(done("SUCCESS", "All done"));
        assert_eq!(out[0], Event::Text("All done".into()));
        assert_eq!(out[1], Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: Some(4200), context_window: None });
        // Streamed: not twice.
        t.event(Agy::TextDelta { step_index: 1, delta: "Hi".into() });
        assert_eq!(t.event(done("SUCCESS", "Hi")).len(), 1);
        let Event::Result { is_error, text, .. } = one(&mut t, done("ERROR", "quota exceeded")) else { panic!() };
        assert!(is_error && text.contains("quota exceeded"));
    }

    #[test]
    fn messages_typed_mid_turn_wait_for_the_turn() {
        let mut t = Translator::default();
        let done = || Agy::Result { conversation_id: "c".into(), status: "SUCCESS".into(), response: String::new(), duration: 1.0, usage: Usage::default() };
        assert_eq!(t.prompt(None, "first", true).as_deref(), Some("first"));
        assert!(t.event(Agy::UserInput { step_index: 0 }).is_empty(), "the panel shows it already");
        assert_eq!(t.prompt(Some("q1"), "second", true), None, "held while the turn runs");
        assert_eq!(t.prompt(Some("q2"), "third", true), None);
        assert_eq!(t.next_held(), None, "not before the turn ends");
        assert!(t.withdraw("q2") && !t.withdraw("q2"));
        t.event(done());
        assert_eq!(t.next_held().as_deref(), Some("second"));
        assert_eq!(t.next_held(), None, "one turn at a time");
        assert_eq!(one(&mut t, Agy::UserInput { step_index: 2 }), Event::CommandLifecycle { uuid: "q1".into(), state: "started".into() });
        assert!(!t.withdraw("q1"), "agy has it");
        // Send Immediately: written at once, agy decides.
        assert_eq!(t.prompt(Some("q3"), "now", false).as_deref(), Some("now"));
    }

    #[test]
    fn the_chat_box_modes_are_agys() {
        assert_eq!(agy_mode("acceptEdits"), "accept-edits");
        assert_eq!(agy_mode("manual"), "default");
        assert_eq!(agy_mode("bypassPermissions"), "bypass");
        for (agent_mode, panel) in [("auto", Some("auto")), ("plan", Some("plan")), ("accept-edits", Some("acceptEdits")), ("", None)] {
            assert_eq!(panel_mode(agent_mode), panel);
            assert_eq!(panel.map(agy_mode), panel.map(|_| if agent_mode.is_empty() { "default" } else { agent_mode }));
        }
    }

    #[test]
    fn signing_in_and_notices_are_lines() {
        let mut t = Translator::default();
        let Event::Notice { text, is_error } = one(&mut t, Agy::AuthRequired { url: "https://accounts.google.com/o/oauth2/auth?x".into() }) else { panic!() };
        assert!(!is_error && text.contains("Settings ▸ Antigravity"));
        assert_eq!(one(&mut t, Agy::Notice { text: "hi".into(), is_error: true }), Event::Notice { text: "hi".into(), is_error: true });
    }
}
