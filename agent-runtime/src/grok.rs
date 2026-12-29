//! Makelar: Grok Build, through Makelar Code's own backend
//! (`agent_backends::backend`): their events in the panel's shape, and the
//! panel's answers in theirs.
//!
//! Their tools are Pi's (`edit`, `write`, `bash`, `read` with `path`); the
//! panel shows Claude Code's (`Edit`, `Write`, `Bash`, `Read` with
//! `file_path`), so known ones are renamed: diff review, file links and tool
//! rows then work as they do for Claude.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use agent_backends::acp::{AcpOptions, AcpSession, Extras};
use agent_backends::backend::{Backend, Reply as Answer};
use agent_backends::events::{AskOption, Event as Makelar};
use agent_backends::settings::Settings;
use agent_backends::{grok, keychain};
use serde_json::{json, Value};

use crate::event::{Event, ModelUsageStats, ASK_TOOL};
use crate::op::{Op, Reply};

/// Makelar Code's data folder next to a plugin's own data dir
/// (`plugin-data/<plugin_id>[-…]` → `plugin-data/makelar-code[-…]`): its
/// connections, sessions and Grok home, so engines carry on with what the
/// Makelar Code panel set up.
pub fn data_dir_for(own: &Path, plugin_id: &str) -> PathBuf {
    let name = own.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    match name.strip_prefix(plugin_id) {
        Some(suffix) => own.with_file_name(format!("makelar-code{suffix}")),
        None => own.to_path_buf(),
    }
}

/// The connection Grok Build uses, in a line ("DeepSeek · deepseek-v4
/// · key set"), from Makelar Code's settings in `data_dir`.
pub fn connection_label(data_dir: &Path, workspace: Option<&str>) -> String {
    let settings = Settings::load(Some(data_dir), workspace);
    let name = settings.active_connection.clone().unwrap_or_else(|| settings.provider.clone());
    let key = if keychain::is_key_available(&settings.provider, &settings) { "key set" } else { "no API key" };
    let model = if settings.model.is_empty() { "no model" } else { settings.model.as_str() };
    format!("{name} · {model} · {key}")
}

/// A running Grok Build ACP engine.
pub struct GrokEngine {
    pub generation: u64,
    backend: Backend,
    translator: Arc<Mutex<Translator>>,
    /// To the thread that hands events to the panel.
    events: mpsc::Sender<Delivery>,
}

enum Delivery {
    Event(Event),
    Exit(String),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl GrokEngine {
    pub fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Prompt { text, images, .. } => {
                let images: Vec<_> = images.iter().map(|i| (i.path.clone(), i.media_type.clone(), i.data.clone())).collect();
                self.backend.prompt(text, &images)
            }
            Op::Answer { request_id, reply } => {
                // Released before answering: the backend may hand back events
                // at once, and those lock the translator.
                let answer = lock(&self.translator).reply(request_id, reply);
                match answer {
                    Some(answer) => self.backend.reply(request_id, &answer),
                    None => Ok(()),
                }
            }
            Op::Interrupt { .. } => self.backend.abort(),
            // No permission modes: the connection's approval setting applies.
            Op::SetMode { .. } => Ok(()),
            // The panel doesn't offer these here; answered so nothing waits.
            Op::Control { request_id, .. } => {
                let error = "Grok Build doesn't offer this.".to_string();
                let _ = self.events.send(Delivery::Event(Event::ControlResponse { request_id: request_id.clone(), error: Some(error), response: Value::Null }));
                Ok(())
            }
        }
    }
}

impl Drop for GrokEngine {
    fn drop(&mut self) {
        self.backend.kill();
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(1 << 32);

/// Starts Grok Build for `workspace` with Makelar Code's settings in
/// `data_dir`, continuing session `resume`.
pub fn start(
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<GrokEngine, String> {
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let settings = Settings::load(Some(data_dir), workspace);
    let api_key = keychain::resolve_key(&settings);
    start_with_home(&settings, api_key.as_deref(), data_dir, workspace, resume, &grok::Home::default(), on_event, on_exit)
}

/// `start` with explicit settings and key (uses default empty `grok::Home`).
pub fn start_with(
    settings: &Settings,
    api_key: Option<&str>,
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<GrokEngine, String> {
    start_with_home(settings, api_key, data_dir, workspace, resume, &grok::Home::default(), on_event, on_exit)
}

/// `start` with explicit settings, key, and custom `grok::Home` (persona prompt,
/// MCP servers, RTK hook).
#[expect(clippy::too_many_arguments, reason = "each argument is a separate grok launch setting")]
pub fn start_with_home(
    settings: &Settings,
    api_key: Option<&str>,
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    extra_home: &grok::Home,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<GrokEngine, String> {
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
    let translator = Arc::new(Mutex::new(Translator::new(&settings.model)));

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
    let deliver = move |event: Makelar| {
        for event in lock(&reader).event(event) {
            let _ = events.send(Delivery::Event(event));
        }
    };
    let exited = move |stderr: String| {
        let _ = exits.send(Delivery::Exit(stderr));
    };

    let install = grok::locate(settings.grok_path.as_deref(), None)?;
    let (home, model) = grok::write_home(data_dir, settings, extra_home)?;
    let options = AcpOptions {
        install: &install,
        settings,
        model: &model,
        home: &home,
        api_key,
        workspace,
        resume: resume.map(str::to_string),
        trust_project: false,
        extras: Extras { rules: Some(grok::rules(workspace.map(Path::new), false)), ..Extras::default() },
    };
    let backend = Backend::Acp(AcpSession::start(options, deliver, exited).map_err(|e| e.to_string())?);
    Ok(GrokEngine { generation, backend, translator, events: tx })
}

/// What one of the agent's requests was, to answer it in its terms.
#[derive(Debug, Clone, PartialEq)]
enum Asked {
    /// A tool call to allow or deny.
    Approval,
    /// ask_user: pick from `options` (or type, when allowed).
    Ask { question: String, options: Vec<String>, allow_custom: bool },
    /// An extension's dialog: `method` is select, confirm, input or editor.
    Dialog { question: String, method: String },
}

/// Turns one backend's events into the panel's, and remembers what it
/// asked until it's answered.
#[derive(Debug, Default)]
pub struct Translator {
    /// The model in use: Makelar's backends don't name it at the start.
    model: String,
    asked: HashMap<String, Asked>,
    /// Cost of the running turn, for its "Done" line.
    turn_cost: f64,
}

impl Translator {
    pub fn new(model: &str) -> Translator {
        Translator { model: model.to_string(), ..Translator::default() }
    }

    pub fn event(&mut self, event: Makelar) -> Vec<Event> {
        match event {
            Makelar::Response { command, success, error, data, .. } => match (command.as_str(), success) {
                ("get_state", true) => match data["sessionId"].as_str() {
                    Some(id) => vec![Event::Init { model: self.model.clone(), session_id: id.to_string(), mcp_servers: Vec::new() }],
                    None => Vec::new(),
                },
                (_, false) => vec![Event::Notice { text: error.unwrap_or_else(|| format!("{command} failed.")), is_error: true }],
                _ => Vec::new(),
            },
            Makelar::AgentStart | Makelar::TextStart | Makelar::ThinkingEnd => Vec::new(),
            Makelar::ThinkingStart => vec![Event::Thinking],
            Makelar::ThinkingDelta(text) => vec![Event::ThinkingText(text)],
            Makelar::TextDelta(text) => vec![Event::TextDelta(text)],
            Makelar::TextEnd(text) => vec![Event::Text(text)],
            Makelar::ToolStart { id, name, args } => {
                let (name, input) = canonical_tool(&name, &args);
                vec![Event::ToolUse { id, name, input }]
            }
            // The output comes whole with ToolEnd.
            Makelar::ToolUpdate { .. } => Vec::new(),
            Makelar::ToolEnd { id, output, is_error } => vec![Event::ToolResult { tool_use_id: id, output, is_error }],
            Makelar::Approval { request_id, tool, input } => {
                let (tool_name, input) = canonical_tool(&tool, &input);
                self.asked.insert(request_id.clone(), Asked::Approval);
                // An empty list: "Always allow" is offered, the backend keeps the rule.
                vec![Event::PermissionRequest { request_id, tool_name, input, suggestions: json!([]) }]
            }
            Makelar::Ask { request_id, question, options, multi, allow_custom } => {
                let labels = options.iter().map(|o| o.label.clone()).collect();
                let input = ask_input(&question, &options, multi);
                self.asked.insert(request_id.clone(), Asked::Ask { question, options: labels, allow_custom });
                vec![Event::PermissionRequest { request_id, tool_name: ASK_TOOL.into(), input, suggestions: Value::Null }]
            }
            Makelar::Question { request_id, method, title, message, options } => {
                let question = [title.trim(), message.trim()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
                let options: Vec<AskOption> = match method.as_str() {
                    "confirm" => ["Yes", "No"].map(|label| AskOption { label: label.into(), description: String::new() }).to_vec(),
                    "select" => options.into_iter().map(|label| AskOption { label, description: String::new() }).collect(),
                    // input / editor: typed.
                    _ => Vec::new(),
                };
                let input = ask_input(&question, &options, false);
                self.asked.insert(request_id.clone(), Asked::Dialog { question, method });
                vec![Event::PermissionRequest { request_id, tool_name: ASK_TOOL.into(), input, suggestions: Value::Null }]
            }
            Makelar::Notice { text, is_error } => vec![Event::Notice { text, is_error }],
            Makelar::AssistantEnd { model, usage, error } => {
                self.turn_cost += usage.cost;
                if !model.is_empty() {
                    self.model = model.clone();
                }
                let stats = ModelUsageStats {
                    model: self.model.clone(),
                    input_tokens: usage.input,
                    output_tokens: usage.output,
                    cache_read_tokens: usage.cache_read,
                    cache_creation_tokens: usage.cache_write,
                    cost_usd: usage.cost,
                    ..ModelUsageStats::default()
                };
                let mut out = vec![
                    Event::ContextTokens(usage.input + usage.cache_read + usage.cache_write + usage.output),
                    Event::AssistantUsage(stats),
                ];
                if let Some(error) = error.filter(|e| !e.trim().is_empty()) {
                    out.push(Event::Notice { text: error, is_error: true });
                }
                out
            }
            Makelar::Settled { aborted } => {
                let cost = std::mem::take(&mut self.turn_cost);
                // Nobody answers what was asked in a finished turn.
                self.asked.clear();
                vec![Event::Result {
                    is_error: aborted,
                    text: if aborted { "Stopped.".into() } else { String::new() },
                    cost_usd: (cost > 0.0).then_some(cost),
                    duration_ms: None,
                    context_window: None,
                }]
            }
        }
    }

    /// The backend's answer to request `request_id`; None when it isn't
    /// waiting for one.
    pub fn reply(&mut self, request_id: &str, reply: &Reply) -> Option<Answer> {
        let asked = self.asked.remove(request_id)?;
        Some(match (asked, reply) {
            (Asked::Approval, Reply::Allow { .. }) => Answer::Value("Allow".into()),
            (Asked::Approval, Reply::AllowAlways { .. }) => Answer::Value("Always Allow".into()),
            (Asked::Approval, Reply::Deny { .. }) => Answer::Value("Deny".into()),
            (Asked::Ask { .. } | Asked::Dialog { .. }, Reply::Deny { .. }) => Answer::Cancel,
            (Asked::Ask { question, options, allow_custom }, Reply::Allow { input } | Reply::AllowAlways { input, .. }) => {
                let (answers, typed) = split_answer(answer_to(input, &question), &options);
                let custom = (!typed.is_empty()).then(|| typed.join(", "));
                // Typed text where the question takes none: still the user's answer.
                let custom = if allow_custom || answers.is_empty() { custom } else { None };
                Answer::Ask { answers, custom }
            }
            (Asked::Dialog { question, method }, Reply::Allow { input } | Reply::AllowAlways { input, .. }) => {
                let answer = answer_to(input, &question);
                match method.as_str() {
                    "confirm" => Answer::Confirm(answer == "Yes"),
                    _ if answer.is_empty() => Answer::Cancel,
                    _ => Answer::Value(answer),
                }
            }
        })
    }
}

/// An AskUserQuestion input with one question.
fn ask_input(question: &str, options: &[AskOption], multi: bool) -> Value {
    let options: Vec<Value> = options.iter().map(|o| json!({ "label": o.label, "description": o.description })).collect();
    json!({ "questions": [{ "question": question, "header": "", "options": options, "multiSelect": multi }] })
}

/// The panel's answer to `question` (`answers` in the AskUserQuestion
/// input); "" for none.
fn answer_to(input: &Value, question: &str) -> String {
    match input["answers"][question].as_str() {
        Some("No answer") | None => String::new(),
        Some(answer) => answer.to_string(),
    }
}

/// The picked options, and what was typed instead (the card joins them
/// with ", ").
fn split_answer(answer: String, options: &[String]) -> (Vec<String>, Vec<String>) {
    if answer.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if options.contains(&answer) {
        return (vec![answer], Vec::new());
    }
    answer.split(", ").map(str::to_string).partition(|part| options.contains(part))
}

/// Pi's tool as the panel knows it: Claude Code's name and arguments.
/// Tools without a counterpart keep their own.
pub fn canonical_tool(name: &str, args: &Value) -> (String, Value) {
    let path = || args.get("path").or_else(|| args.get("file_path")).cloned().unwrap_or(Value::Null);
    match name {
        "edit" => {
            let edits: Vec<Value> = args["edits"]
                .as_array()
                .map(|e| e.iter().map(|e| json!({ "old_string": e["oldText"], "new_string": e["newText"] })).collect())
                .unwrap_or_default();
            match edits.as_slice() {
                [one] => ("Edit".into(), json!({ "file_path": path(), "old_string": one["old_string"], "new_string": one["new_string"] })),
                _ => ("MultiEdit".into(), json!({ "file_path": path(), "edits": edits })),
            }
        }
        "write" => ("Write".into(), json!({ "file_path": path(), "content": args["content"] })),
        "bash" => ("Bash".into(), json!({ "command": args["command"] })),
        "read" => {
            let mut input = json!({ "file_path": path() });
            for key in ["offset", "limit"] {
                if !args[key].is_null() {
                    input[key] = args[key].clone();
                }
            }
            ("Read".into(), input)
        }
        "ask_user" => (ASK_TOOL.into(), args.clone()),
        _ => (name.to_string(), args.clone()),
    }
}

#[cfg(test)]
mod tests {
    use agent_backends::events::Usage;

    use super::*;

    fn one(t: &mut Translator, event: Makelar) -> Event {
        let mut out = t.event(event);
        assert_eq!(out.len(), 1, "{out:?}");
        out.remove(0)
    }

    #[test]
    fn grok_and_pi_use_makelar_codes_data_folder() {
        let root = Path::new("/x/plugin-data");
        assert_eq!(data_dir_for(&root.join("korupsi-bot"), "korupsi-bot"), root.join("makelar-code"));
        assert_eq!(data_dir_for(&root.join("korupsi-bot-4b4a6cdd"), "korupsi-bot"), root.join("makelar-code-4b4a6cdd"));
        assert_eq!(data_dir_for(&root.join("makelar-code"), "korupsi-bot"), root.join("makelar-code"), "already Makelar Code's");
    }

    // F3-T04: one test per row of the mapping table.

    #[test]
    fn the_session_id_starts_the_conversation() {
        let mut t = Translator::new("deepseek-v4");
        let state = Makelar::Response { id: None, command: "get_state".into(), success: true, error: None, data: json!({ "sessionId": "s1" }) };
        assert_eq!(one(&mut t, state), Event::Init { model: "deepseek-v4".into(), session_id: "s1".into(), mcp_servers: Vec::new() });
        let levels = Makelar::Response { id: None, command: "get_available_thinking_levels".into(), success: true, error: None, data: json!({}) };
        assert!(t.event(levels).is_empty());
        let failed = Makelar::Response { id: None, command: "set_model".into(), success: false, error: Some("no such model".into()), data: Value::Null };
        assert_eq!(one(&mut t, failed), Event::Notice { text: "no such model".into(), is_error: true });
    }

    #[test]
    fn text_and_thinking_stream_as_claudes_do() {
        let mut t = Translator::default();
        for quiet in [Makelar::AgentStart, Makelar::TextStart, Makelar::ThinkingEnd] {
            assert!(t.event(quiet).is_empty());
        }
        assert_eq!(one(&mut t, Makelar::ThinkingStart), Event::Thinking);
        assert_eq!(one(&mut t, Makelar::ThinkingDelta("hm".into())), Event::ThinkingText("hm".into()));
        assert_eq!(one(&mut t, Makelar::TextDelta("Hel".into())), Event::TextDelta("Hel".into()));
        assert_eq!(one(&mut t, Makelar::TextEnd("Hello".into())), Event::Text("Hello".into()));
    }

    #[test]
    fn tools_get_claudes_names() {
        let mut t = Translator::default();
        let edit = Makelar::ToolStart { id: "c1".into(), name: "edit".into(), args: json!({ "path": "a.txt", "edits": [{ "oldText": "two", "newText": "TWO" }] }) };
        assert_eq!(
            one(&mut t, edit),
            Event::ToolUse { id: "c1".into(), name: "Edit".into(), input: json!({ "file_path": "a.txt", "old_string": "two", "new_string": "TWO" }) }
        );
        let (name, input) = canonical_tool("edit", &json!({ "path": "a", "edits": [{ "oldText": "1", "newText": "2" }, { "oldText": "3", "newText": "4" }] }));
        assert_eq!((name.as_str(), input["edits"][1]["new_string"].as_str()), ("MultiEdit", Some("4")));
        assert_eq!(canonical_tool("write", &json!({ "path": "n.txt", "content": "x" })), ("Write".into(), json!({ "file_path": "n.txt", "content": "x" })));
        assert_eq!(canonical_tool("bash", &json!({ "command": "ls" })), ("Bash".into(), json!({ "command": "ls" })));
        assert_eq!(canonical_tool("read", &json!({ "path": "m.rs", "limit": 5 })), ("Read".into(), json!({ "file_path": "m.rs", "limit": 5 })));
        assert_eq!(canonical_tool("code_graph", &json!({ "command": "callers" })).0, "code_graph", "no counterpart: kept");
        assert!(t.event(Makelar::ToolUpdate { id: "c1".into(), output: "…".into() }).is_empty());
        assert_eq!(
            one(&mut t, Makelar::ToolEnd { id: "c1".into(), output: "ok".into(), is_error: false }),
            Event::ToolResult { tool_use_id: "c1".into(), output: "ok".into(), is_error: false }
        );
    }

    #[test]
    fn usage_and_the_end_of_a_turn() {
        let mut t = Translator::new("m");
        let usage = Usage { input: 100, output: 20, cache_read: 50, cache_write: 5, cost: 0.25, cache_saved: 0.0 };
        let out = t.event(Makelar::AssistantEnd { model: "m2".into(), usage, error: Some("rate limited".into()) });
        assert_eq!(out[0], Event::ContextTokens(175));
        let Event::AssistantUsage(stats) = &out[1] else { panic!("{out:?}") };
        assert_eq!((stats.model.as_str(), stats.input_tokens, stats.cache_read_tokens, stats.cost_usd), ("m2", 100, 50, 0.25));
        assert_eq!(out[2], Event::Notice { text: "rate limited".into(), is_error: true });
        let done = one(&mut t, Makelar::Settled { aborted: false });
        assert_eq!(done, Event::Result { is_error: false, text: String::new(), cost_usd: Some(0.25), duration_ms: None, context_window: None });
        let Event::Result { cost_usd, is_error, .. } = one(&mut t, Makelar::Settled { aborted: true }) else { panic!() };
        assert_eq!((cost_usd, is_error), (None, true), "a turn's cost is its own");
        assert_eq!(
            one(&mut t, Makelar::Notice { text: "Retrying (1/3)".into(), is_error: false }),
            Event::Notice { text: "Retrying (1/3)".into(), is_error: false }
        );
    }

    // F3-T05…T08: answers go back in the backend's terms.

    #[test]
    fn approvals_are_permission_cards() {
        let mut t = Translator::default();
        let ask = Makelar::Approval { request_id: "r1".into(), tool: "bash".into(), input: json!({ "command": "rm x" }) };
        assert_eq!(
            one(&mut t, ask.clone()),
            Event::PermissionRequest { request_id: "r1".into(), tool_name: "Bash".into(), input: json!({ "command": "rm x" }), suggestions: json!([]) }
        );
        let allow = Reply::Allow { input: json!({ "command": "rm x" }) };
        assert_eq!(t.reply("r1", &allow), Some(Answer::Value("Allow".into())));
        assert_eq!(t.reply("r1", &allow), None, "answered once");
        t.event(ask.clone());
        assert_eq!(t.reply("r1", &Reply::AllowAlways { input: Value::Null, rules: json!([]) }), Some(Answer::Value("Always Allow".into())));
        t.event(ask);
        assert_eq!(t.reply("r1", &Reply::Deny { message: "no".into() }), Some(Answer::Value("Deny".into())));
    }

    fn answered(question: &str, answer: &str) -> Reply {
        Reply::Allow { input: json!({ "answers": { question: answer } }) }
    }

    #[test]
    fn ask_user_is_the_question_card() {
        let mut t = Translator::default();
        let options = vec![AskOption { label: "Email".into(), description: "a link".into() }, AskOption { label: "SSO".into(), description: String::new() }];
        let ask = Makelar::Ask { request_id: "q1".into(), question: "Which login?".into(), options, multi: true, allow_custom: true };
        let Event::PermissionRequest { tool_name, input, .. } = one(&mut t, ask.clone()) else { panic!() };
        assert_eq!(tool_name, ASK_TOOL);
        let questions = crate::event::ask_questions(&input);
        assert_eq!(questions[0].question, "Which login?");
        assert_eq!(questions[0].options, [("Email".to_string(), "a link".to_string()), ("SSO".to_string(), String::new())]);
        assert!(questions[0].multi);
        assert_eq!(
            t.reply("q1", &answered("Which login?", "Email, SSO, passkeys")),
            Some(Answer::Ask { answers: vec!["Email".into(), "SSO".into()], custom: Some("passkeys".into()) })
        );
        t.event(ask.clone());
        assert_eq!(t.reply("q1", &answered("Which login?", "No answer")), Some(Answer::Ask { answers: Vec::new(), custom: None }));
        t.event(ask);
        assert_eq!(t.reply("q1", &Reply::Deny { message: String::new() }), Some(Answer::Cancel), "dismissed");
    }

    #[test]
    fn a_label_with_a_comma_is_one_answer() {
        assert_eq!(split_answer("Yes, please".into(), &["Yes, please".into(), "No".into()]), (vec!["Yes, please".to_string()], Vec::new()));
    }

    #[test]
    fn dialogs_are_question_cards() {
        let mut t = Translator::default();
        let select = Makelar::Question {
            request_id: "d1".into(),
            method: "select".into(),
            title: "Pick a branch".into(),
            message: String::new(),
            options: vec!["main".into(), "dev".into()],
        };
        let Event::PermissionRequest { input, .. } = one(&mut t, select) else { panic!() };
        assert_eq!(crate::event::ask_questions(&input)[0].options.len(), 2);
        assert_eq!(t.reply("d1", &answered("Pick a branch", "dev")), Some(Answer::Value("dev".into())));

        let confirm = Makelar::Question { request_id: "d2".into(), method: "confirm".into(), title: "Compact?".into(), message: "Saves tokens".into(), options: Vec::new() };
        t.event(confirm);
        assert_eq!(t.reply("d2", &answered("Compact?\nSaves tokens", "No")), Some(Answer::Confirm(false)));

        let typed = Makelar::Question { request_id: "d3".into(), method: "input".into(), title: "Name?".into(), message: String::new(), options: Vec::new() };
        t.event(typed.clone());
        assert_eq!(t.reply("d3", &answered("Name?", "Rei")), Some(Answer::Value("Rei".into())));
        t.event(typed);
        assert_eq!(t.reply("d3", &answered("Name?", "No answer")), Some(Answer::Cancel));
    }

    #[test]
    fn a_finished_turn_forgets_its_questions() {
        let mut t = Translator::default();
        t.event(Makelar::Approval { request_id: "r1".into(), tool: "bash".into(), input: Value::Null });
        t.event(Makelar::Settled { aborted: true });
        assert_eq!(t.reply("r1", &Reply::Allow { input: Value::Null }), None);
    }
}
