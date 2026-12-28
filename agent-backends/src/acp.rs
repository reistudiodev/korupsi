//! Grok Build over the Agent Client Protocol: JSON-RPC, one object per line,
//! on the agent's stdin and stdout. `Core` is the protocol, without any I/O,
//! so recorded transcripts can drive it (tests/fixtures/grok/); `AcpSession`
//! is the process around it. The panel keeps hearing `events::Event`s shaped
//! like Pi's: same tool names, same arguments, same order. Diffs, the Done
//! card and rewind read those, and would break without a word otherwise.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::backend::Reply;
use crate::events::{AskOption, Event, Usage};
use crate::grok::{self, ModelConfig, Price};
use crate::pi::{self, Install};
use crate::settings::Settings;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a request of ours was, for reading its response.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pending {
    Initialize,
    New,
    Load,
    Prompt,
    SetModel,
    RewindPoints,
    Rewind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Block {
    None,
    Thinking,
    Text,
}

/// A tool announced by the agent. Grok announces it before asking
/// permission, Pi after: `ToolStart` waits for it to really run, so the
/// panel sees approval first, as it does with Pi.
#[derive(Debug, Clone)]
struct Tool {
    name: String,
    args: Value,
    started: bool,
}

/// A permission request waiting for the user.
#[derive(Debug, Clone)]
struct Permission {
    rpc_id: Value,
    tool: String,
    options: Vec<Value>,
}

/// `ask_user_question`, one card at a time: it can carry several questions,
/// and the panel's card holds one.
#[derive(Debug, Clone)]
struct Questions {
    rpc_id: Value,
    list: Vec<Value>,
    /// The question on screen.
    at: usize,
    answers: serde_json::Map<String, Value>,
    notes: serde_json::Map<String, Value>,
}

/// Tool calls in one user request before asking whether to keep going, as
/// `korupsi-guard.ts`: normal runs used at most 38, runaways 200 and more.
const GUARD_LIMIT: usize = 50;
const GUARD_REQUEST: &str = "guard";
/// A prompt the panel didn't show: rewind skips it when counting turns.
const GUARD_CONTINUE: &str = "Continue where you stopped.";

/// The runaway guard. Grok has no point to wait at for a tool that doesn't
/// ask (hooks fail open), so the turn is cancelled and picked up again with a
/// new prompt if the user says so. The panel sees one run throughout.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum Guard {
    #[default]
    Off,
    /// `session/cancel` sent; the prompt's end brings the question.
    Stopping,
    /// The card is on screen.
    Asking,
}

/// What the plugin knows beyond the session itself.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// Replaces `grok::RULES` when set.
    pub rules: Option<String>,
    pub levels: Vec<String>,
    pub price: Option<Price>,
    /// The panel's turn to go back to on loading: the prompts from it on go.
    pub rewind: Option<usize>,
}

/// What to do with something received.
#[derive(Debug, Default)]
pub struct Step {
    pub events: Vec<Event>,
    pub send: Vec<Value>,
}

pub struct Core {
    cwd: String,
    approval: String,
    resume: Option<String>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    session_id: Option<String>,
    /// Prompts sent before the session exists: `initialize` can take long.
    queued: Vec<Value>,
    /// `session/load` replays the conversation: none of it is a new turn.
    loading: bool,
    block: Block,
    text: String,
    tools: HashMap<String, Tool>,
    permissions: HashMap<String, Permission>,
    /// Tools the user allowed for the rest of this session.
    always: HashSet<String>,
    model: String,
    /// The user denied a tool in this turn, which ends it.
    denied: bool,
    questions: HashMap<String, Questions>,
    extras: Extras,
    guard: Guard,
    /// Tool calls run for this user request.
    tool_calls: usize,
    /// Where the guard asks next.
    guard_at: usize,
}

impl Core {
    pub fn new(cwd: &str, approval: &str, model: &str, resume: Option<String>) -> Core {
        Core {
            cwd: cwd.to_string(),
            approval: approval.to_string(),
            resume,
            next_id: 1,
            pending: HashMap::new(),
            session_id: None,
            queued: Vec::new(),
            loading: false,
            block: Block::None,
            text: String::new(),
            tools: HashMap::new(),
            permissions: HashMap::new(),
            always: HashSet::new(),
            model: model.to_string(),
            denied: false,
            questions: HashMap::new(),
            extras: Extras::default(),
            guard: Guard::Off,
            tool_calls: 0,
            guard_at: GUARD_LIMIT,
        }
    }

    pub fn with(mut self, extras: Extras) -> Core {
        self.extras = extras;
        self
    }

    fn request(&mut self, kind: Pending, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, kind);
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    /// The first thing to send. The panel handles files and terminals on
    /// neither side: the agent does its own.
    pub fn start(&mut self) -> Vec<Value> {
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
        });
        vec![self.request(Pending::Initialize, "initialize", params)]
    }

    fn session_meta(&self) -> Value {
        let mut meta = json!({ "rules": self.extras.rules.as_deref().unwrap_or(grok::RULES) });
        if self.approval == "auto" {
            meta["yoloMode"] = json!(true);
        }
        meta
    }

    fn new_session(&mut self) -> Value {
        let params = json!({ "cwd": self.cwd, "mcpServers": [], "_meta": self.session_meta() });
        self.request(Pending::New, "session/new", params)
    }

    fn prompt_request(&mut self, blocks: Value) -> Value {
        let params = json!({ "sessionId": self.session_id, "prompt": blocks });
        self.request(Pending::Prompt, "session/prompt", params)
    }

    pub fn prompt(&mut self, text: &str) -> Step {
        self.prompt_with_images(text, &[])
    }

    /// `images`: media type and base64 data of each.
    pub fn prompt_with_images(&mut self, text: &str, images: &[(String, String)]) -> Step {
        self.denied = false;
        self.guard = Guard::Off;
        self.tool_calls = 0;
        self.guard_at = GUARD_LIMIT;
        let mut blocks = vec![json!({ "type": "text", "text": text })];
        blocks.extend(images.iter().map(|(media_type, data)| json!({ "type": "image", "mimeType": media_type, "data": data })));
        let blocks = Value::Array(blocks);
        let mut step = Step { events: vec![Event::AgentStart], send: Vec::new() };
        if self.session_id.is_some() && !self.loading {
            let request = self.prompt_request(blocks);
            step.send.push(request);
        } else {
            self.queued.push(blocks);
        }
        step
    }

    /// Stops the turn. `session/cancel` is a notification; the prompt then
    /// ends with `stopReason: cancelled`. Requests still waiting for the
    /// user must be answered, or the agent waits for them.
    pub fn abort(&mut self) -> Step {
        let mut step = Step::default();
        if !self.queued.is_empty() {
            self.queued.clear();
            step.events.push(Event::Settled { aborted: true });
            return step;
        }
        // Nothing is running behind the guard's question.
        if std::mem::take(&mut self.guard) == Guard::Asking {
            step.events.push(Event::Settled { aborted: true });
            return step;
        }
        self.cancel(&mut step);
        // No prompt left to answer the cancel (it ended, or failed): the
        // turn stops here, or Stop would wait for good.
        if !self.pending.values().any(|p| *p == Pending::Prompt) {
            step.events.push(Event::Settled { aborted: true });
        }
        step
    }

    fn cancel(&mut self, step: &mut Step) {
        for (_, permission) in self.permissions.drain() {
            step.send.push(json!({
                "jsonrpc": "2.0", "id": permission.rpc_id, "result": { "outcome": { "outcome": "cancelled" } },
            }));
        }
        for (_, questions) in self.questions.drain() {
            step.send.push(json!({ "jsonrpc": "2.0", "id": questions.rpc_id, "result": { "outcome": "cancelled" } }));
        }
        if let Some(id) = &self.session_id {
            step.send.push(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": id } }));
        }
    }

    /// The user's answer to `Event::Approval`.
    pub fn reply(&mut self, request_id: &str, reply: &Reply) -> Step {
        let mut step = Step::default();
        if request_id == GUARD_REQUEST {
            self.guard_reply(reply, &mut step);
            return step;
        }
        if self.questions.contains_key(request_id) {
            self.question_reply(request_id, reply, &mut step);
            return step;
        }
        let Some(permission) = self.permissions.remove(request_id) else { return step };
        let answer = match reply {
            Reply::Value(choice) if choice == "Always Allow" => {
                self.always.insert(permission.tool.clone());
                Some("allow_once")
            }
            Reply::Value(choice) if choice == "Allow" => Some("allow_once"),
            Reply::Confirm(true) => Some("allow_once"),
            Reply::Cancel => None,
            _ => {
                self.denied = true;
                Some("reject_once")
            }
        };
        step.send.push(permission_answer(&permission.rpc_id, &permission.options, answer));
        step
    }

    fn guard_reply(&mut self, reply: &Reply, step: &mut Step) {
        if std::mem::take(&mut self.guard) != Guard::Asking {
            return;
        }
        if *reply == Reply::Confirm(true) {
            self.guard_at += GUARD_LIMIT;
            let request = self.prompt_request(json!([{ "type": "text", "text": GUARD_CONTINUE }]));
            step.send.push(request);
        } else {
            step.events.push(Event::Settled { aborted: true });
        }
    }

    /// Records the answer, then shows the next question or sends them all.
    fn question_reply(&mut self, request_id: &str, reply: &Reply, step: &mut Step) {
        let Some(mut questions) = self.questions.remove(request_id) else { return };
        let Reply::Ask { answers, custom } = reply else {
            // Dismissing a card stops the run, as it does in Pi.
            step.send.push(json!({ "jsonrpc": "2.0", "id": questions.rpc_id, "result": { "outcome": "cancelled" } }));
            self.cancel(step);
            return;
        };
        let question = questions.list[questions.at]["question"].as_str().unwrap_or_default().to_string();
        let custom = custom.as_deref().map(str::trim).filter(|c| !c.is_empty());
        if !answers.is_empty() || custom.is_some() {
            // Grok's shape for a typed answer: "Other", with the text as a note.
            let labels = if answers.is_empty() { vec!["Other".to_string()] } else { answers.clone() };
            questions.answers.insert(question.clone(), json!(labels));
            if let Some(text) = custom {
                questions.notes.insert(question, json!({ "notes": text }));
            }
        }
        questions.at += 1;
        if questions.at < questions.list.len() {
            self.show_question(questions, step);
            return;
        }
        let mut result = json!({ "outcome": "accepted", "answers": questions.answers });
        if !questions.notes.is_empty() {
            result["annotations"] = Value::Object(questions.notes);
        }
        step.send.push(json!({ "jsonrpc": "2.0", "id": questions.rpc_id, "result": result }));
    }

    fn show_question(&mut self, questions: Questions, step: &mut Step) {
        let question = &questions.list[questions.at];
        let options: Vec<AskOption> = question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| AskOption { label: o["label"].as_str().unwrap_or_default().to_string(), description: o["description"].as_str().unwrap_or_default().to_string() })
            .filter(|o| !o.label.is_empty())
            .collect();
        let request_id = format!("ask{}-{}", questions.rpc_id, questions.at);
        step.events.push(Event::Ask {
            request_id: request_id.clone(),
            question: question["question"].as_str().unwrap_or_default().to_string(),
            multi: question["multiSelect"].as_bool().unwrap_or(false),
            allow_custom: true,
            options,
        });
        self.questions.insert(request_id, questions);
    }

    pub fn receive(&mut self, message: &Value) -> Step {
        let mut step = Step::default();
        match (message.get("method").and_then(Value::as_str), message.get("id")) {
            (Some(method), Some(id)) => self.agent_request(method, id, &message["params"], &mut step),
            (Some(method), None) => self.notification(method, &message["params"], &mut step),
            (None, Some(id)) => self.response(id, message, &mut step),
            (None, None) => {}
        }
        step
    }

    fn response(&mut self, id: &Value, message: &Value, step: &mut Step) {
        let Some(kind) = id.as_u64().and_then(|id| self.pending.remove(&id)) else { return };
        let error = message.get("error").map(error_text);
        match (kind, error) {
            (Pending::Initialize, None) => {
                let request = match self.resume.take() {
                    Some(id) => {
                        self.loading = true;
                        let params = json!({ "sessionId": id, "cwd": self.cwd, "mcpServers": [], "_meta": self.session_meta() });
                        self.session_id = Some(id);
                        self.request(Pending::Load, "session/load", params)
                    }
                    None => self.new_session(),
                };
                step.send.push(request);
            }
            (Pending::New, None) => {
                self.session_id = message["result"]["sessionId"].as_str().map(str::to_string);
                self.session_ready(step);
            }
            (Pending::Load, None) => {
                // A session comes back on the model it was made with, even
                // one no longer configured, which would be xAI's default.
                // Still loading until this is done: prompts wait for it.
                let params = json!({ "sessionId": self.session_id, "configId": "model", "value": self.model });
                let request = self.request(Pending::SetModel, "session/set_config_option", params);
                step.send.push(request);
            }
            (Pending::SetModel, None) => self.after_model(step),
            (Pending::SetModel, Some(error)) => {
                self.queued.clear();
                step.events.push(failure(format!("Grok Build couldn't switch to {}: {error}", self.model)));
                self.after_model(step);
            }
            (Pending::RewindPoints, None) => {
                let turn = self.extras.rewind.take().unwrap_or(usize::MAX);
                match rewind_index(&message["result"], turn) {
                    Some(index) => {
                        let params = json!({ "sessionId": self.session_id, "targetPromptIndex": index, "force": true, "mode": "conversation_only" });
                        let request = self.request(Pending::Rewind, "_x.ai/rewind/execute", params);
                        step.send.push(request);
                    }
                    None => self.session_ready(step),
                }
            }
            (Pending::Rewind, None) => self.session_ready(step),
            (Pending::RewindPoints | Pending::Rewind, Some(error)) => {
                step.events.push(Event::Notice { text: format!("The model still remembers the turns you rewound: {error}"), is_error: true });
                self.extras.rewind = None;
                self.session_ready(step);
            }
            // A conversation the agent doesn't have, such as one from Pi.
            (Pending::Load, Some(_)) => {
                self.loading = false;
                self.session_id = None;
                step.events.push(Event::Notice {
                    text: "Grok Build can't continue this conversation, so it starts without what was said so far.".into(),
                    is_error: false,
                });
                let request = self.new_session();
                step.send.push(request);
            }
            (Pending::Prompt, None) => {
                self.close_block(&mut step.events);
                let aborted = message["result"]["stopReason"] == "cancelled";
                if aborted && self.guard == Guard::Stopping {
                    self.guard = Guard::Asking;
                    step.events.push(Event::Question {
                        request_id: GUARD_REQUEST.into(),
                        method: "confirm".into(),
                        title: format!("Makelar Code has used {} tools on this request. Keep going?", self.tool_calls),
                        message: "It may be going in circles. Continue to let it work, or stop and give it more direction.".into(),
                        options: Vec::new(),
                    });
                    return;
                }
                self.guard = Guard::Off;
                if aborted && self.denied {
                    step.events.push(Event::Notice {
                        text: "You denied this, so Grok Build ended the run. Say what to do instead to continue.".into(),
                        is_error: false,
                    });
                }
                self.denied = false;
                step.events.push(Event::Settled { aborted });
            }
            // The turn is over: without Settled it showed Working… for
            // good, and Stop had nothing left to cancel.
            (Pending::Prompt, Some(error)) => {
                self.close_block(&mut step.events);
                self.guard = Guard::Off;
                self.denied = false;
                step.events.push(failure(error));
                step.events.push(Event::Settled { aborted: false });
            }
            (Pending::Initialize | Pending::New, Some(error)) => {
                let waiting = !std::mem::take(&mut self.queued).is_empty();
                step.events.push(failure(error));
                if waiting {
                    step.events.push(Event::Settled { aborted: false });
                }
            }
        }
    }

    /// A loaded session is on the right model: rewind it, if asked.
    fn after_model(&mut self, step: &mut Step) {
        if self.extras.rewind.is_some() {
            let params = json!({ "sessionId": self.session_id });
            let request = self.request(Pending::RewindPoints, "_x.ai/rewind/points", params);
            step.send.push(request);
        } else {
            self.session_ready(step);
        }
    }

    fn session_ready(&mut self, step: &mut Step) {
        self.loading = false;
        step.events.push(Event::Response {
            id: None,
            command: "get_state".into(),
            success: true,
            error: None,
            data: json!({ "sessionId": self.session_id }),
        });
        if !self.extras.levels.is_empty() {
            step.events.push(Event::Response {
                id: None,
                command: "get_available_thinking_levels".into(),
                success: true,
                error: None,
                data: json!({ "levels": self.extras.levels }),
            });
        }
        for blocks in std::mem::take(&mut self.queued) {
            let request = self.prompt_request(blocks);
            step.send.push(request);
        }
    }

    /// Requests from the agent must be answered, or it waits forever.
    fn agent_request(&mut self, method: &str, id: &Value, params: &Value, step: &mut Step) {
        if method.ends_with("ask_user_question") {
            let list = params["questions"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                step.send.push(json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": "accepted", "answers": {} } }));
                return;
            }
            self.close_block(&mut step.events);
            let questions = Questions { rpc_id: id.clone(), list, at: 0, answers: Default::default(), notes: Default::default() };
            self.show_question(questions, step);
            return;
        }
        if method != "session/request_permission" {
            step.send.push(json!({
                "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{method} isn't supported") },
            }));
            return;
        }
        let call = &params["toolCall"];
        let (tool, input) = translate(&tool_name(call), &call["rawInput"]);
        let options = params["options"].as_array().cloned().unwrap_or_default();
        if !self.asks(&tool) {
            step.send.push(permission_answer(id, &options, Some("allow_once")));
            return;
        }
        let request_id = format!("acp{id}");
        self.permissions.insert(request_id.clone(), Permission { rpc_id: id.clone(), tool: tool.clone(), options });
        self.close_block(&mut step.events);
        step.events.push(Event::Approval { request_id, tool, input });
    }

    /// The same rule as `korupsi-approval.ts`. Grok asks only about what can
    /// change something, and Bash always asks through `config.toml`.
    fn asks(&self, tool: &str) -> bool {
        // It only reads, and never asks in Pi.
        if tool == "code_graph" || self.always.contains(tool) {
            return false;
        }
        match self.approval.as_str() {
            "auto" => false,
            "edits" => !matches!(tool, "edit" | "write"),
            _ => true,
        }
    }

    fn notification(&mut self, method: &str, params: &Value, step: &mut Step) {
        if self.loading {
            return;
        }
        let update = &params["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        match (method, kind) {
            ("session/update", "agent_thought_chunk") => {
                self.chunk(Block::Thinking, update["content"]["text"].as_str().unwrap_or_default(), &mut step.events);
            }
            ("session/update", "agent_message_chunk") => {
                self.chunk(Block::Text, update["content"]["text"].as_str().unwrap_or_default(), &mut step.events);
            }
            ("session/update", "tool_call") => {
                self.close_block(&mut step.events);
                let id = update["toolCallId"].as_str().unwrap_or_default().to_string();
                let (name, args) = translate(&tool_name(update), &update["rawInput"]);
                self.tools.insert(id, Tool { name, args, started: false });
            }
            ("session/update", "tool_call_update") => self.tool_update(update, step),
            ("_x.ai/session_notification", "response_completed") => {
                self.close_block(&mut step.events);
                step.events.push(Event::AssistantEnd { model: self.model.clone(), usage: usage(&update["usage"], self.extras.price), error: None });
            }
            ("_x.ai/session_notification", "model_changed") => {
                if let Some(model) = update["model_id"].as_str().or_else(|| update["modelId"].as_str()) {
                    self.model = model.to_string();
                }
            }
            ("_x.ai/session_notification", "retry_state") => step.events.extend(retry_notice(update)),
            _ => {}
        }
    }

    fn tool_update(&mut self, update: &Value, step: &mut Step) {
        let id = update["toolCallId"].as_str().unwrap_or_default().to_string();
        let status = update["status"].as_str().unwrap_or_default();
        if status.is_empty() {
            return;
        }
        let events = &mut step.events;
        let Some(tool) = self.tools.get_mut(&id) else { return };
        if !tool.started {
            tool.started = true;
            events.push(Event::ToolStart { id: id.clone(), name: tool.name.clone(), args: tool.args.clone() });
            self.tool_calls += 1;
        }
        match status {
            "completed" | "failed" => {
                self.tools.remove(&id);
                events.push(Event::ToolEnd { id, output: tool_output(update), is_error: tool_failed(update) });
            }
            _ => {
                let output = text_content(update);
                if !output.is_empty() {
                    events.push(Event::ToolUpdate { id, output });
                }
            }
        }
        if self.tool_calls >= self.guard_at && self.guard == Guard::Off {
            self.guard = Guard::Stopping;
            self.cancel(step);
        }
    }

    fn chunk(&mut self, block: Block, text: &str, events: &mut Vec<Event>) {
        // ACP has no "end" for these: a block ends when another kind starts.
        if self.block != block {
            self.close_block(events);
            self.block = block;
            events.push(if block == Block::Thinking { Event::ThinkingStart } else { Event::TextStart });
        }
        if block == Block::Thinking {
            events.push(Event::ThinkingDelta(text.to_string()));
        } else {
            self.text.push_str(text);
            events.push(Event::TextDelta(text.to_string()));
        }
    }

    fn close_block(&mut self, events: &mut Vec<Event>) {
        match std::mem::replace(&mut self.block, Block::None) {
            Block::Thinking => events.push(Event::ThinkingEnd),
            Block::Text => events.push(Event::TextEnd(std::mem::take(&mut self.text))),
            Block::None => {}
        }
    }
}

/// A JSON-RPC error's reason: Grok Build puts it in `data` and says only
/// "Internal error" in `message` (an expired plan, a rejected key…).
fn error_text(error: &Value) -> String {
    let data = &error["data"];
    let detail = data["message"].as_str().or_else(|| data.as_str()).map(str::trim).filter(|d| !d.is_empty());
    match (detail, error["message"].as_str()) {
        (Some(detail), _) => detail.to_string(),
        (None, Some(message)) if !message.trim().is_empty() => message.to_string(),
        _ => "Grok Build reported an error.".to_string(),
    }
}

fn failure(error: String) -> Event {
    Event::Response { id: None, command: "prompt".into(), success: false, error: Some(error), data: Value::Null }
}

fn permission_answer(id: &Value, options: &[Value], kind: Option<&str>) -> Value {
    let chosen = kind.and_then(|kind| options.iter().find(|o| o["kind"] == kind)).map(|o| &o["optionId"]);
    let outcome = match chosen {
        Some(option) => json!({ "outcome": "selected", "optionId": option }),
        None => json!({ "outcome": "cancelled" }),
    };
    json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": outcome } })
}

/// The prompt to rewind to for the panel's `turn`-th message. Prompts the
/// guard sent aren't messages. Extension results may be wrapped.
fn rewind_index(result: &Value, turn: usize) -> Option<u64> {
    let points = result.get("rewind_points").or_else(|| result["result"].get("rewind_points"))?.as_array()?;
    let mut indexes: Vec<u64> = points
        .iter()
        .filter(|p| p["prompt_preview"].as_str() != Some(GUARD_CONTINUE))
        .filter_map(|p| p["prompt_index"].as_u64())
        .collect();
    indexes.sort_unstable();
    indexes.get(turn).copied()
}

/// The tool's real name: `title` is for people ("Edit `a.txt`").
pub fn tool_name(call: &Value) -> String {
    call["_meta"]["x.ai/tool"]["name"].as_str().or_else(|| call["title"].as_str()).unwrap_or_default().to_string()
}

const GRAPH_TOOL_KEY: &str = "code_graph__lookup";

/// A Grok tool call as Pi would make it. Tools without a Pi counterpart keep
/// their own name and arguments.
pub fn translate(name: &str, raw: &Value) -> (String, Value) {
    let text = |key: &str| raw[key].clone();
    match name {
        "search_replace" => (
            "edit".into(),
            json!({ "path": text("file_path"), "edits": [{ "oldText": text("old_string"), "newText": text("new_string") }] }),
        ),
        "write" => ("write".into(), json!({ "path": text("file_path"), "content": text("content") })),
        "run_terminal_command" => ("bash".into(), json!({ "command": text("command") })),
        // The panel shows ask_user as its question card, not as a tool.
        "ask_user_question" => ("ask_user".into(), raw.clone()),
        "use_tool" if raw["tool_name"].as_str() == Some(GRAPH_TOOL_KEY) => {
            let input = &raw["tool_input"];
            ("code_graph".into(), json!({ "command": input["command"], "target": input["target"] }))
        }
        "read_file" => {
            let path = if raw["target_file"].is_null() { text("file_path") } else { text("target_file") };
            ("read".into(), json!({ "path": path }))
        }
        _ => {
            let mut args = raw.clone();
            if let Some(object) = args.as_object_mut() {
                object.remove("variant");
            }
            (name.to_string(), args)
        }
    }
}

fn text_content(update: &Value) -> String {
    update["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["content"]["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a finished tool said: its text, or for edits (whose content is a
/// diff) the line the model got.
pub fn tool_output(update: &Value) -> String {
    let text = text_content(update);
    if !text.is_empty() {
        return text;
    }
    if let Some((_, result)) = mcp_result(update) {
        return result.as_str().map_or_else(|| result.to_string(), str::to_string);
    }
    update["rawOutput"]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
        .find_map(|v| v["tool_output_for_prompt"].as_str())
        .unwrap_or_default()
        .to_string()
}

/// An MCP tool's `{ "OkayOutput": … }`, or its error under another name.
fn mcp_result(update: &Value) -> Option<(&String, &Value)> {
    (update["rawOutput"]["type"] == "MCP").then(|| update["rawOutput"]["output"].as_object()?.iter().next()).flatten()
}

/// Whether a finished tool failed: a command's exit code counts.
pub fn tool_failed(update: &Value) -> bool {
    update["status"] == "failed"
        || update["rawOutput"]["exit_code"].as_i64().unwrap_or(0) != 0
        || mcp_result(update).is_some_and(|(kind, _)| kind != "OkayOutput")
}

/// Grok's input count includes what was served from cache; Pi's doesn't.
fn usage(u: &Value, price: Option<Price>) -> Usage {
    let n = |key: &str| u[key].as_u64().unwrap_or(0);
    let cache_read = n("cache_read_input_tokens");
    let (input, output, cache_write) = (n("input_tokens").saturating_sub(cache_read), n("output_tokens"), n("cache_creation_input_tokens"));
    // Grok reports tokens, never money. Per million tokens.
    let dollars = |tokens: u64, per_million: f64| tokens as f64 * per_million / 1e6;
    let (cost, cache_saved) = price.map_or((0.0, 0.0), |p| {
        let cost = dollars(input, p.input) + dollars(output, p.output) + dollars(cache_read, p.cache_read) + dollars(cache_write, p.cache_write);
        (cost, dollars(cache_read, (p.input - p.cache_read).max(0.0)))
    });
    Usage { input, output, cache_read, cache_write, cost, cache_saved }
}

/// Without this a provider problem looks like a hung chat: connection
/// errors are retried up to 15 times.
fn retry_notice(update: &Value) -> Option<Event> {
    let state = if update["reason"].is_null() { &update["state"] } else { update };
    let reason = state["reason"].as_str()?;
    Some(match (state["attempt"].as_u64(), state["max_retries"].as_u64()) {
        (Some(attempt), Some(max)) => Event::Notice { text: format!("Retrying ({attempt}/{max}): {reason}"), is_error: false },
        _ => Event::Notice { text: reason.to_string(), is_error: true },
    })
}

pub struct AcpOptions<'a> {
    pub install: &'a Install,
    pub settings: &'a Settings,
    pub model: &'a ModelConfig,
    pub home: &'a Path,
    pub api_key: Option<&'a str>,
    pub workspace: Option<&'a str>,
    /// Continue this conversation.
    pub resume: Option<String>,
    pub trust_project: bool,
    pub extras: Extras,
}

/// A running `grok agent stdio`. Dropping it stops the process.
pub struct AcpSession {
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<ChildStdin>>,
    core: Arc<Mutex<Core>>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
}

fn write_all(stdin: &Mutex<ChildStdin>, messages: &[Value]) -> std::io::Result<()> {
    let mut stdin = lock(stdin);
    for message in messages {
        writeln!(stdin, "{message}")?;
    }
    stdin.flush()
}

impl AcpSession {
    pub fn start(
        o: AcpOptions<'_>,
        on_event: impl Fn(Event) + Send + Sync + 'static,
        on_exit: impl FnOnce(String) + Send + 'static,
    ) -> std::io::Result<AcpSession> {
        let cwd = o.workspace.map(str::to_string).or_else(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned())).unwrap_or_default();
        let mut cmd = Command::new(&o.install.program);
        cmd.args(grok::args(o.model)).current_dir(&cwd);
        for var in grok::REMOVED_ENV {
            cmd.env_remove(var);
        }
        if let Some(path) = &o.install.path_env {
            cmd.env("PATH", path);
        }
        cmd.envs(grok::environment(o.settings, o.home, o.api_key, o.trust_project));
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?));
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
        let child = Arc::new(Mutex::new(child));

        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_writer = tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("grok: {line}");
                let mut t = lock(&tail_writer);
                t.push(line);
                if t.len() > 8 {
                    t.remove(0);
                }
            }
        });

        let extras = Extras { levels: grok::thinking_levels(o.model), price: o.model.price, ..o.extras };
        let core = Arc::new(Mutex::new(Core::new(&cwd, &o.settings.approval, &o.model.model, o.resume).with(extras)));
        let on_event: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(on_event);
        let first = lock(&core).start();
        write_all(&stdin, &first)?;

        let (reader_core, reader_stdin, reader_child, reader_event) = (core.clone(), stdin.clone(), child.clone(), on_event.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                let step = lock(&reader_core).receive(&message);
                let _ = write_all(&reader_stdin, &step.send);
                step.events.into_iter().for_each(|event| reader_event(event));
            }
            let _ = lock(&reader_child).wait();
            let tail = lock(&tail).join("\n");
            on_exit(tail);
        });
        Ok(AcpSession { child, stdin, core, on_event })
    }

    fn run(&self, step: Step) -> std::io::Result<()> {
        let sent = write_all(&self.stdin, &step.send);
        step.events.into_iter().for_each(|event| (self.on_event)(event));
        sent
    }

    pub fn prompt(&self, text: &str, images: &[(String, String)]) -> std::io::Result<()> {
        let step = lock(&self.core).prompt_with_images(text, images);
        self.run(step)
    }

    pub fn abort(&self) -> std::io::Result<()> {
        let step = lock(&self.core).abort();
        self.run(step)
    }

    pub fn reply(&self, request_id: &str, reply: &Reply) -> std::io::Result<()> {
        let step = lock(&self.core).reply(request_id, reply);
        self.run(step)
    }

    pub fn kill(&self) {
        let mut child = lock(&self.child);
        if matches!(child.try_wait(), Ok(None)) {
            pi::kill_tree(child.id());
        }
        let _ = child.kill();
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a recorded conversation through `Core`: what the agent said
    /// goes in, the user's prompt comes from the recording, approvals are
    /// answered by `decide`. Stops where the recording starts a second run.
    fn replay(name: &str, approval: &str, mut decide: impl FnMut(&str) -> Reply) -> (Vec<Event>, Vec<Value>) {
        let path = format!("{}/tests/fixtures/grok/{name}.jsonl", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        let mut core = Core::new("/workspace", approval, "mock-1", None);
        let mut sent = core.start();
        let mut events = Vec::new();
        for line in text.lines() {
            let record: Value = serde_json::from_str(line).unwrap();
            let message = &record["msg"];
            if record["dir"] == "send" {
                match message["method"].as_str() {
                    Some("session/prompt") => {
                        let step = core.prompt(message["params"]["prompt"][0]["text"].as_str().unwrap());
                        events.extend(step.events);
                        sent.extend(step.send);
                    }
                    Some("initialize") if events.iter().any(|e| matches!(e, Event::Settled { .. })) => break,
                    Some("session/cancel") => {
                        let step = core.abort();
                        sent.extend(step.send);
                    }
                    _ => {}
                }
                continue;
            }
            if record["dir"] != "recv" {
                continue;
            }
            let step = core.receive(message);
            sent.extend(step.send);
            for event in step.events {
                if let Event::Approval { request_id, tool, .. } = &event {
                    let answer = decide(tool);
                    let step = core.reply(request_id, &answer);
                    sent.extend(step.send);
                }
                events.push(event);
            }
        }
        (events, sent)
    }

    fn names(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Approval { tool, .. } => Some(format!("approval:{tool}")),
                Event::ToolStart { name, .. } => Some(format!("start:{name}")),
                Event::ToolEnd { is_error, .. } => Some(format!("end:{is_error}")),
                Event::Settled { aborted } => Some(format!("settled:{aborted}")),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_handshake_goes_in_order_and_sends_the_rules() {
        let (_, sent) = replay("edit-command-write-load", "ask", |_| Reply::Value("Allow".into()));
        let methods: Vec<_> = sent.iter().filter_map(|m| m["method"].as_str()).collect();
        assert_eq!(&methods[..3], ["initialize", "session/new", "session/prompt"]);
        assert_eq!(sent[1]["params"]["_meta"]["rules"], grok::RULES);
        assert!(sent[1]["params"]["_meta"].get("yoloMode").is_none());
    }

    #[test]
    fn approval_comes_before_the_tool_as_with_pi() {
        let (events, _) = replay("edit-command-write-load", "ask", |_| Reply::Value("Allow".into()));
        assert_eq!(
            names(&events),
            // The recording's echo ran without asking: Grok treats it as
            // read-only, which is what the Bash rule in config.toml changes.
            ["approval:edit", "start:edit", "end:false", "start:bash", "end:false", "approval:write", "start:write", "end:false", "settled:false"]
        );
    }

    #[test]
    fn tools_arrive_with_pi_names_and_arguments() {
        let (events, _) = replay("edit-command-write-load", "ask", |_| Reply::Value("Allow".into()));
        let args = |wanted: &str| {
            events.iter().find_map(|e| match e {
                Event::ToolStart { name, args, .. } if name == wanted => Some(args.clone()),
                _ => None,
            })
        };
        assert_eq!(args("edit").unwrap(), json!({ "path": "a.txt", "edits": [{ "oldText": "two", "newText": "TWO" }] }));
        assert_eq!(args("write").unwrap(), json!({ "path": "new.txt", "content": "fresh\n" }));
        assert_eq!(args("bash").unwrap(), json!({ "command": "echo hi-from-spike" }));
        let approval = events.iter().find_map(|e| match e {
            Event::Approval { input, .. } => Some(input.clone()),
            _ => None,
        });
        assert_eq!(approval.unwrap()["edits"][0]["newText"], "TWO");
    }

    #[test]
    fn tool_output_is_readable_text() {
        let (events, _) = replay("edit-command-write-load", "ask", |_| Reply::Value("Allow".into()));
        let outputs: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::ToolEnd { output, .. } => Some(output.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs[0], "The file a.txt has been updated successfully.");
        assert_eq!(outputs[1], "hi-from-spike\n");
    }

    #[test]
    fn blocks_close_when_the_kind_changes() {
        let (events, _) = replay("edit-command-write-load", "ask", |_| Reply::Value("Allow".into()));
        let starts = events.iter().position(|e| *e == Event::ThinkingStart).unwrap();
        let ends = events.iter().position(|e| *e == Event::ThinkingEnd).unwrap();
        let text = events.iter().position(|e| *e == Event::TextStart).unwrap();
        assert!(starts < ends && ends < text);
        let finals = events.iter().filter(|e| matches!(e, Event::TextEnd(_))).count();
        assert_eq!(finals, events.iter().filter(|e| **e == Event::TextStart).count(), "every block ends");
    }

    #[test]
    fn deny_ends_the_turn_and_says_so() {
        let (events, sent) = replay("permission-rejected", "ask", |_| Reply::Value("Deny".into()));
        assert_eq!(names(&events), ["approval:bash", "start:bash", "end:true", "settled:true"]);
        assert!(sent.iter().any(|m| m["result"]["outcome"]["optionId"] == "reject-once"));
        let notice = events.iter().find(|e| matches!(e, Event::Notice { .. })).unwrap();
        assert!(matches!(notice, Event::Notice { text, .. } if text.contains("You denied this")));
    }

    #[test]
    fn stop_settles_as_aborted() {
        let (events, sent) = replay("cancelled", "ask", |_| Reply::Cancel);
        assert_eq!(events.last(), Some(&Event::Settled { aborted: true }));
        assert!(sent.iter().any(|m| m["method"] == "session/cancel"));
    }

    fn permission(id: u64, name: &str, raw: Value) -> Value {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "t", "rawInput": raw, "_meta": { "x.ai/tool": { "name": name } } },
                "options": [
                    { "optionId": "always", "kind": "allow_always" },
                    { "optionId": "once", "kind": "allow_once" },
                    { "optionId": "no", "kind": "reject_once" },
                ],
            },
        })
    }

    fn edit() -> Value {
        permission(0, "search_replace", json!({ "file_path": "a", "old_string": "x", "new_string": "y" }))
    }

    fn bash() -> Value {
        permission(1, "run_terminal_command", json!({ "command": "ls" }))
    }

    fn asked(step: &Step) -> bool {
        step.events.iter().any(|e| matches!(e, Event::Approval { .. }))
    }

    #[test]
    fn approval_modes_match_pi() {
        let mut ask = Core::new("/w", "ask", "m", None);
        assert!(asked(&ask.receive(&edit())) && asked(&ask.receive(&bash())));

        let mut edits = Core::new("/w", "edits", "m", None);
        let step = edits.receive(&edit());
        assert!(!asked(&step));
        assert_eq!(step.send[0]["result"]["outcome"]["optionId"], "once");
        assert!(asked(&edits.receive(&bash())));

        let mut auto = Core::new("/w", "auto", "m", None);
        assert!(!asked(&auto.receive(&edit())) && !asked(&auto.receive(&bash())));
        assert_eq!(auto.session_meta()["yoloMode"], true);
    }

    #[test]
    fn always_allow_stays_in_the_panel() {
        let mut core = Core::new("/w", "ask", "m", None);
        let step = core.receive(&bash());
        let Event::Approval { request_id, .. } = &step.events[0] else { panic!() };
        let answer = core.reply(request_id, &Reply::Value("Always Allow".into()));
        // Answered once: Grok's own "always" would write to its config.
        assert_eq!(answer.send[0]["result"]["outcome"]["optionId"], "once");
        assert!(!asked(&core.receive(&bash())), "the same tool no longer asks");
        assert!(asked(&core.receive(&edit())), "other tools still do");
    }

    #[test]
    fn stopping_answers_what_waits_for_the_user() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.session_id = Some("s".into());
        core.receive(&bash());
        let step = core.abort();
        assert_eq!(step.send[0]["result"]["outcome"]["outcome"], "cancelled");
        assert_eq!(step.send[1]["method"], "session/cancel");
    }

    #[test]
    fn unknown_requests_are_refused_and_unknown_notifications_ignored() {
        let mut core = Core::new("/w", "ask", "m", None);
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 9, "method": "x.ai/mcp/elicit", "params": {} }));
        assert_eq!(step.send[0]["error"]["code"], -32601);
        assert_eq!(step.send[0]["id"], 9);
        let step = core.receive(&json!({ "jsonrpc": "2.0", "method": "_x.ai/new_thing", "params": { "update": { "sessionUpdate": "new" } } }));
        assert!(step.send.is_empty() && step.events.is_empty());
    }

    #[test]
    fn a_prompt_before_the_session_exists_waits_for_it() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.start();
        assert!(core.prompt("hello").send.is_empty());
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        assert_eq!(step.send[0]["method"], "session/new");
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "s1" } }));
        assert_eq!(step.send[0]["method"], "session/prompt");
        assert_eq!(step.send[0]["params"]["prompt"][0]["text"], "hello");
        assert!(step.events.iter().any(|e| matches!(e, Event::Response { command, data, .. } if command == "get_state" && data["sessionId"] == "s1")));
    }

    #[test]
    fn stopping_before_the_session_exists_settles() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.start();
        core.prompt("hello");
        assert_eq!(core.abort().events, [Event::Settled { aborted: true }]);
    }

    #[test]
    fn load_replays_nothing_as_a_new_turn() {
        let mut core = Core::new("/w", "ask", "m", Some("old".into()));
        core.start();
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        assert_eq!(step.send[0]["method"], "session/load");
        assert_eq!(step.send[0]["params"]["sessionId"], "old");
        let replayed = json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "update": { "sessionUpdate": "agent_message_chunk", "content": { "text": "old answer" } } } });
        assert!(core.receive(&replayed).events.is_empty());
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": {} }));
        assert_eq!(step.send[0]["params"]["configId"], "model", "never the session's old model");
        assert_eq!(step.send[0]["params"]["value"], "m");
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 3, "result": {} }));
        assert!(matches!(&step.events[0], Event::Response { data, .. } if data["sessionId"] == "old"));
        assert!(!core.receive(&replayed).events.is_empty(), "live again");
    }

    #[test]
    fn a_conversation_the_agent_lacks_starts_over_with_a_note() {
        let mut core = Core::new("/w", "ask", "m", Some("from-pi".into()));
        core.start();
        core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32000, "message": "not found" } }));
        assert_eq!(step.send[0]["method"], "session/new");
        assert!(matches!(&step.events[0], Event::Notice { is_error: false, .. }));
    }

    #[test]
    fn a_failed_start_reaches_the_panel() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.start();
        core.prompt("hello");
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -1, "message": "Authentication required" } }));
        assert!(matches!(&step.events[0], Event::Response { command, success: false, error: Some(e), .. } if command == "prompt" && e.contains("Authentication")));
    }

    #[test]
    fn a_failed_prompt_ends_the_turn_with_the_real_reason() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.start();
        core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "s1" } }));
        let sent = core.prompt("hi");
        let id = sent.send.iter().find(|m| m["method"] == "session/prompt").expect("prompt sent")["id"].clone();
        let error = json!({ "code": -32603, "message": "Internal error", "data": { "message": "API error (status 400): no valid CodingPlan subscription", "http_status": 400 } });
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        assert!(matches!(&step.events[0], Event::Response { error: Some(e), .. } if e.contains("CodingPlan")));
        assert_eq!(step.events.last(), Some(&Event::Settled { aborted: false }));
        // Stop afterwards has nothing to wait for.
        assert_eq!(core.abort().events, [Event::Settled { aborted: true }]);
    }

    #[test]
    fn retries_show_as_notices() {
        let mut core = Core::new("/w", "ask", "m", None);
        let retry = |update: Value| json!({ "method": "_x.ai/session_notification", "params": { "update": update } });
        let step = core.receive(&retry(json!({ "sessionUpdate": "retry_state", "attempt": 2, "max_retries": 15, "reason": "timeout" })));
        assert!(matches!(&step.events[0], Event::Notice { text, is_error: false } if text == "Retrying (2/15): timeout"));
        let step = core.receive(&retry(json!({ "sessionUpdate": "retry_state", "attempts": 15, "reason": "gave up" })));
        assert!(matches!(&step.events[0], Event::Notice { is_error: true, .. }));
    }

    #[test]
    fn read_uses_target_file() {
        assert_eq!(translate("read_file", &json!({ "target_file": "a.rs" })).1, json!({ "path": "a.rs" }));
    }

    #[test]
    fn other_tools_keep_their_name() {
        let (name, args) = translate("list_dir", &json!({ "variant": "Ls", "path": "." }));
        assert_eq!((name.as_str(), args), ("list_dir", json!({ "path": "." })));
    }

    #[test]
    fn cached_tokens_are_not_counted_as_input() {
        let u = usage(&json!({ "input_tokens": 100, "output_tokens": 5, "cache_read_input_tokens": 80, "cache_creation_input_tokens": 3 }), None);
        assert_eq!((u.input, u.output, u.cache_read, u.cache_write), (20, 5, 80, 3));
        assert_eq!((u.cost, u.cache_saved), (0.0, 0.0), "no price, no guess");
    }

    #[test]
    fn cost_comes_from_the_models_price() {
        let price = Price { input: 1.0, output: 10.0, cache_read: 0.1, cache_write: 2.0 };
        let u = usage(&json!({ "input_tokens": 1_500_000, "output_tokens": 1_000_000, "cache_read_input_tokens": 1_000_000, "cache_creation_input_tokens": 500_000 }), Some(price));
        assert!((u.cost - 11.6).abs() < 1e-9, "{}", u.cost);
        assert!((u.cache_saved - 0.9).abs() < 1e-9, "{}", u.cache_saved);
    }

    fn ask(id: u64, questions: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "_x.ai/ask_user_question", "params": { "sessionId": "s", "toolCallId": "t", "questions": questions, "mode": "default" } })
    }

    fn login() -> Value {
        json!([{ "question": "Which login?", "options": [{ "label": "Email", "description": "Use email" }, { "label": "Google", "description": "" }], "multiSelect": null }])
    }

    fn card(step: &Step) -> (String, String) {
        step.events.iter().find_map(|e| match e {
            Event::Ask { request_id, question, .. } => Some((request_id.clone(), question.clone())),
            _ => None,
        }).expect("a question card")
    }

    #[test]
    fn a_question_becomes_a_card_and_its_answer_goes_back() {
        let mut core = Core::new("/w", "auto", "m", None);
        let step = core.receive(&ask(7, login()));
        assert!(step.send.is_empty(), "waits for the user, even in auto");
        let (id, question) = card(&step);
        assert_eq!(question, "Which login?");
        assert!(matches!(&step.events[0], Event::Ask { options, multi: false, allow_custom: true, .. } if options[0].label == "Email" && options[0].description == "Use email"));
        let answer = core.reply(&id, &Reply::Ask { answers: vec!["Email".into()], custom: None });
        assert_eq!(answer.send[0], json!({ "jsonrpc": "2.0", "id": 7, "result": { "outcome": "accepted", "answers": { "Which login?": ["Email"] } } }));
    }

    #[test]
    fn a_typed_answer_is_other_with_a_note() {
        let mut core = Core::new("/w", "ask", "m", None);
        let (id, _) = card(&core.receive(&ask(1, login())));
        let answer = core.reply(&id, &Reply::Ask { answers: Vec::new(), custom: Some("Passkeys".into()) });
        let result = &answer.send[0]["result"];
        assert_eq!(result["answers"]["Which login?"], json!(["Other"]));
        assert_eq!(result["annotations"]["Which login?"]["notes"], "Passkeys");
    }

    #[test]
    fn several_questions_take_turns() {
        let mut core = Core::new("/w", "ask", "m", None);
        let two = json!([{ "question": "One?", "options": [{ "label": "A" }] }, { "question": "Two?", "options": [{ "label": "B" }], "multiSelect": true }]);
        let (first, _) = card(&core.receive(&ask(1, two)));
        let step = core.reply(&first, &Reply::Ask { answers: vec!["A".into()], custom: None });
        assert!(step.send.is_empty(), "the answer goes when all are in");
        let (second, question) = card(&step);
        assert_eq!(question, "Two?");
        assert_ne!(first, second);
        let step = core.reply(&second, &Reply::Ask { answers: vec!["B".into()], custom: None });
        assert_eq!(step.send[0]["result"]["answers"], json!({ "One?": ["A"], "Two?": ["B"] }));
    }

    #[test]
    fn dismissing_a_question_stops_the_run() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.session_id = Some("s".into());
        let (id, _) = card(&core.receive(&ask(3, login())));
        let step = core.reply(&id, &Reply::Cancel);
        assert_eq!(step.send[0]["result"]["outcome"], "cancelled");
        assert_eq!(step.send[1]["method"], "session/cancel");
    }

    #[test]
    fn stopping_answers_an_open_question() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.session_id = Some("s".into());
        core.receive(&ask(3, login()));
        let step = core.abort();
        assert_eq!(step.send[0], json!({ "jsonrpc": "2.0", "id": 3, "result": { "outcome": "cancelled" } }));
    }

    fn running() -> Core {
        let mut core = Core::new("/w", "auto", "m", None);
        core.session_id = Some("s".into());
        core.prompt("go");
        core
    }

    fn run_tool(core: &mut Core, n: usize) -> Step {
        let id = format!("t{n}");
        core.receive(&json!({ "method": "session/update", "params": { "update": { "sessionUpdate": "tool_call", "toolCallId": id, "rawInput": { "command": "ls" }, "_meta": { "x.ai/tool": { "name": "run_terminal_command" } } } } }));
        core.receive(&json!({ "method": "session/update", "params": { "update": { "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "in_progress" } } }))
    }

    fn up_to_the_limit(core: &mut Core) -> u64 {
        for n in 1..GUARD_LIMIT {
            assert!(run_tool(core, n).send.is_empty());
        }
        let step = run_tool(core, GUARD_LIMIT);
        assert_eq!(step.send[0]["method"], "session/cancel");
        core.next_id - 1
    }

    fn stopped(id: u64) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "cancelled" } })
    }

    #[test]
    fn the_guard_stops_at_the_limit_and_asks() {
        let mut core = running();
        let prompt = core.pending.keys().copied().max().unwrap_or(0);
        up_to_the_limit(&mut core);
        let step = core.receive(&stopped(prompt));
        assert!(!step.events.iter().any(|e| matches!(e, Event::Settled { .. })), "the run isn't over");
        assert!(matches!(&step.events[0], Event::Question { method, title, .. } if method == "confirm" && title.contains("50 tools")));

        let step = core.reply(GUARD_REQUEST, &Reply::Confirm(true));
        assert_eq!(step.send[0]["params"]["prompt"][0]["text"], GUARD_CONTINUE);
        assert!(step.events.is_empty(), "the same run goes on");
        assert_eq!(core.guard_at, GUARD_LIMIT * 2);
    }

    #[test]
    fn saying_no_to_the_guard_ends_the_run() {
        let mut core = running();
        let prompt = core.pending.keys().copied().max().unwrap_or(0);
        up_to_the_limit(&mut core);
        core.receive(&stopped(prompt));
        assert_eq!(core.reply(GUARD_REQUEST, &Reply::Confirm(false)).events, [Event::Settled { aborted: true }]);
    }

    #[test]
    fn stop_works_while_the_guard_asks() {
        let mut core = running();
        let prompt = core.pending.keys().copied().max().unwrap_or(0);
        up_to_the_limit(&mut core);
        core.receive(&stopped(prompt));
        assert_eq!(core.abort().events, [Event::Settled { aborted: true }]);
    }

    #[test]
    fn a_new_request_counts_from_zero() {
        let mut core = running();
        for n in 1..GUARD_LIMIT {
            run_tool(&mut core, n);
        }
        core.prompt("next");
        assert!(run_tool(&mut core, 99).send.is_empty());
    }

    #[test]
    fn levels_reach_the_panel_with_the_session() {
        let extras = Extras { levels: vec!["off".into(), "high".into()], ..Extras::default() };
        let mut core = Core::new("/w", "ask", "m", None).with(extras);
        core.start();
        core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": { "sessionId": "s1" } }));
        assert!(step.events.iter().any(|e| matches!(e, Event::Response { command, data, .. } if command == "get_available_thinking_levels" && data["levels"] == json!(["off", "high"]))));
    }

    #[test]
    fn images_go_as_blocks_after_the_text() {
        let mut core = Core::new("/w", "ask", "m", None);
        core.session_id = Some("s".into());
        let step = core.prompt_with_images("look", &[("image/png".into(), "QUJD".into())]);
        let blocks = &step.send[0]["params"]["prompt"];
        assert_eq!(blocks[0]["text"], "look");
        assert_eq!(blocks[1], json!({ "type": "image", "mimeType": "image/png", "data": "QUJD" }));
    }

    #[test]
    fn rewind_runs_before_any_prompt_and_skips_the_guards_prompts() {
        let extras = Extras { rewind: Some(1), ..Extras::default() };
        let mut core = Core::new("/w", "ask", "m", Some("s1".into())).with(extras);
        core.start();
        core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        assert!(core.prompt("after").send.is_empty());
        core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": {} }));
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 3, "result": {} }));
        assert_eq!(step.send[0]["method"], "_x.ai/rewind/points");
        assert!(core.prompt("later").send.is_empty(), "still waits");
        let points = json!({ "rewind_points": [
            { "prompt_index": 0, "prompt_preview": "first" },
            { "prompt_index": 1, "prompt_preview": GUARD_CONTINUE },
            { "prompt_index": 2, "prompt_preview": "second" },
        ] });
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 4, "result": points }));
        assert_eq!(step.send[0]["method"], "_x.ai/rewind/execute");
        assert_eq!(step.send[0]["params"]["targetPromptIndex"], 2);
        assert_eq!(step.send[0]["params"]["mode"], "conversation_only");
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 5, "result": {} }));
        assert_eq!(step.send.iter().filter(|m| m["method"] == "session/prompt").count(), 2);
    }

    #[test]
    fn a_failed_rewind_is_said_and_doesnt_block_the_chat() {
        let extras = Extras { rewind: Some(0), ..Extras::default() };
        let mut core = Core::new("/w", "ask", "m", Some("s1".into())).with(extras);
        core.start();
        core.receive(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
        core.prompt("after");
        core.receive(&json!({ "jsonrpc": "2.0", "id": 2, "result": {} }));
        core.receive(&json!({ "jsonrpc": "2.0", "id": 3, "result": {} }));
        let step = core.receive(&json!({ "jsonrpc": "2.0", "id": 4, "error": { "code": -1, "message": "no such session" } }));
        assert!(matches!(&step.events[0], Event::Notice { is_error: true, .. }));
        assert_eq!(step.send[0]["method"], "session/prompt");
    }

    #[test]
    fn the_graph_tool_reads_like_pis() {
        let raw = json!({ "tool_name": "code_graph__lookup", "tool_input": { "command": "find", "target": "main" } });
        assert_eq!(translate("use_tool", &raw), ("code_graph".to_string(), json!({ "command": "find", "target": "main" })));
    }

    #[test]
    fn mcp_results_are_read_and_their_errors_noticed() {
        let done = |output: Value| json!({ "status": "completed", "rawOutput": { "type": "MCP", "output": output } });
        let ok = done(json!({ "OkayOutput": "a.rs:3" }));
        assert_eq!((tool_output(&ok).as_str(), tool_failed(&ok)), ("a.rs:3", false));
        let error = done(json!({ "ErrorOutput": "no graph" }));
        assert_eq!((tool_output(&error).as_str(), tool_failed(&error)), ("no graph", true));
    }

    #[test]
    fn the_graph_never_asks() {
        let core = Core::new("/w", "ask", "m", None);
        assert!(!core.asks("code_graph") && core.asks("github__create_issue"));
    }

    #[test]
    fn the_question_tool_has_no_box() {
        assert_eq!(translate("ask_user_question", &json!({})).0, "ask_user");
    }
}
