//! Codex's `app-server` protocol: one long-lived
//! `codex app-server` per chat, JSON-RPC over stdio, instead of a
//! `codex exec` per turn. Codex then asks before commands and edits
//! (`item/*/requestApproval`, answered from the permission card), takes
//! images, streams its replies, keeps one process between turns, and can
//! go back in its own memory (`thread/revert`, Native Revert).
//!
//! [`Core`] is the protocol: lines in, events and lines out, no process;
//! [`AppServer`] runs it on the `codex app-server` process.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::codex::CodexOptions;
use crate::event::{Event, ModelUsageStats, Todo, TodoStatus};
use crate::op::Reply;

/// Native Revert asked at start: drop the newest `turns` turns of the
/// resumed thread; when Codex can't, a new thread starts and its first
/// message carries `fallback` (the conversation up to the rewind).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Revert {
    pub turns: usize,
    pub fallback: String,
}

/// What a line (or a message from us) led to.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    pub events: Vec<Event>,
    pub outbound: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
enum Pending {
    Initialize,
    ThreadStart,
    ThreadResume,
    TurnsList,
    Revert,
    TurnStart,
    Other,
}

/// A request Codex is waiting on us for.
#[derive(Debug, Clone)]
struct Asked {
    rpc_id: Value,
    /// "approval" (accept / acceptForSession / decline) or "elicitation".
    kind: &'static str,
}

#[derive(Debug, Default)]
pub struct Core {
    model: String,
    cwd: Option<String>,
    sandbox: String,
    approval_policy: String,
    developer_instructions: Option<String>,
    resume: Option<String>,
    revert: Option<Revert>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    pub thread_id: Option<String>,
    turn_id: Option<String>,
    ready: bool,
    /// Messages sent before the thread was ready.
    queued: Vec<Value>,
    /// Goes in front of the first message (a revert that fell back).
    seed: Option<String>,
    asked: HashMap<String, Asked>,
    /// Items whose text came in deltas.
    streamed: HashSet<String>,
    /// fileChange item id → its changes (what an edit approval is about).
    changes: HashMap<String, Value>,
    usage_at_turn_start: Option<Value>,
    usage_now: Option<Value>,
    context_window: Option<u64>,
}

impl Core {
    /// `approval_policy`: "on-request" asks before what the sandbox
    /// doesn't allow, "never" doesn't ask.
    pub fn new(options: &CodexOptions, approval_policy: &str, revert: Option<Revert>) -> Core {
        Core {
            model: options.model.clone(),
            cwd: options.workspace.clone().filter(|w| !w.is_empty()),
            sandbox: if options.sandbox.is_empty() { "workspace-write".into() } else { options.sandbox.clone() },
            approval_policy: approval_policy.into(),
            developer_instructions: options.system_prompt.clone().filter(|p| !p.trim().is_empty()),
            resume: options.resume.clone().filter(|r| !r.is_empty()),
            revert: revert.filter(|r| r.turns > 0),
            ..Core::default()
        }
    }

    fn request(&mut self, kind: Pending, method: &str, params: Value) -> Value {
        self.next_id += 1;
        self.pending.insert(self.next_id, kind);
        json!({ "jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params })
    }

    /// The first message: `initialize`.
    pub fn boot(&mut self) -> Vec<Value> {
        let params = json!({
            "clientInfo": { "name": "korupsi", "title": "Korupsi", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "experimentalApi": true },
        });
        vec![self.request(Pending::Initialize, "initialize", params)]
    }

    fn model_param(&self) -> Value {
        if self.model.is_empty() || self.model == "default" { Value::Null } else { json!(self.model) }
    }

    fn start_thread(&mut self) -> Value {
        let params = json!({
            "cwd": self.cwd,
            "model": self.model_param(),
            "sandbox": self.sandbox,
            "approvalPolicy": self.approval_policy,
            "developerInstructions": self.developer_instructions,
        });
        self.request(Pending::ThreadStart, "thread/start", params)
    }

    fn resume_thread(&mut self, id: String) -> Value {
        let params = json!({
            "threadId": id,
            "cwd": self.cwd,
            "model": self.model_param(),
            "sandbox": self.sandbox,
            "approvalPolicy": self.approval_policy,
            "developerInstructions": self.developer_instructions,
            "excludeTurns": true,
        });
        self.request(Pending::ThreadResume, "thread/resume", params)
    }

    /// A user message: a turn now, or once the thread is ready.
    pub fn prompt(&mut self, text: &str, image_paths: &[String]) -> Vec<Value> {
        let text = match self.seed.take() {
            Some(seed) => format!("<earlier_conversation>\n{seed}\n</earlier_conversation>\n\nThe conversation above already happened. Go on from it.\n\n{text}"),
            None => text.to_owned(),
        };
        let mut input = vec![json!({ "type": "text", "text": text })];
        input.extend(image_paths.iter().map(|p| json!({ "type": "localImage", "path": p })));
        let input = Value::Array(input);
        if !self.ready {
            self.queued.push(input);
            return Vec::new();
        }
        vec![self.start_turn(input)]
    }

    fn start_turn(&mut self, input: Value) -> Value {
        let thread = self.thread_id.clone().unwrap_or_default();
        self.request(Pending::TurnStart, "turn/start", json!({ "threadId": thread, "input": input }))
    }

    fn now_ready(&mut self) -> Vec<Value> {
        self.ready = true;
        let queued = std::mem::take(&mut self.queued);
        queued.into_iter().map(|input| self.start_turn(input)).collect()
    }

    /// Stops the running turn.
    pub fn interrupt(&mut self) -> Vec<Value> {
        match (self.thread_id.clone(), self.turn_id.clone()) {
            (Some(thread), Some(turn)) => vec![self.request(Pending::Other, "turn/interrupt", json!({ "threadId": thread, "turnId": turn }))],
            _ => Vec::new(),
        }
    }

    /// The answer to permission request `request_id`.
    pub fn answer(&mut self, request_id: &str, reply: &Reply) -> Option<Value> {
        let asked = self.asked.remove(request_id)?;
        let result = match (asked.kind, reply) {
            ("elicitation", Reply::Deny { .. }) => json!({ "action": "decline" }),
            ("elicitation", _) => json!({ "action": "accept", "content": {} }),
            (_, Reply::Allow { .. }) => json!({ "decision": "accept" }),
            (_, Reply::AllowAlways { .. }) => json!({ "decision": "acceptForSession" }),
            (_, Reply::Deny { .. }) => json!({ "decision": "decline" }),
        };
        Some(json!({ "jsonrpc": "2.0", "id": asked.rpc_id, "result": result }))
    }

    pub fn handle_line(&mut self, line: &str) -> Step {
        let mut step = Step::default();
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { return step };
        let method = msg["method"].as_str().map(str::to_owned);
        match (method, msg.get("id").filter(|id| !id.is_null())) {
            (Some(method), Some(id)) => self.server_request(&method, id.clone(), &msg["params"], &mut step),
            (Some(method), None) => self.notification(&method, &msg["params"], &mut step),
            (None, Some(id)) => {
                let kind = id.as_u64().and_then(|n| self.pending.remove(&n));
                if let Some(kind) = kind {
                    self.response(kind, &msg, &mut step);
                }
            }
            (None, None) => {}
        }
        step
    }

    fn response(&mut self, kind: Pending, msg: &Value, step: &mut Step) {
        let error = msg.get("error").map(|e| e["message"].as_str().unwrap_or("Codex refused.").to_owned());
        let result = &msg["result"];
        match kind {
            Pending::Initialize => {
                step.outbound.push(json!({ "jsonrpc": "2.0", "method": "initialized" }));
                let next = match self.resume.clone() {
                    Some(id) => self.resume_thread(id),
                    None => self.start_thread(),
                };
                step.outbound.push(next);
            }
            Pending::ThreadStart | Pending::ThreadResume => {
                if let Some(e) = error {
                    if kind == Pending::ThreadResume {
                        // Its thread is gone: a new one, told what was said
                        // when a revert was asked.
                        eprintln!("codex app-server: couldn't resume ({e}); starting a new thread");
                        self.seed = self.revert.take().map(|r| r.fallback).filter(|f| !f.trim().is_empty());
                        step.outbound.push(self.start_thread());
                    } else {
                        self.fail_queued(&format!("Codex couldn't start a conversation: {e}"), step);
                    }
                    return;
                }
                let Some(id) = result["thread"]["id"].as_str().map(str::to_owned) else {
                    return self.fail_queued("Codex didn't say which conversation it started.", step);
                };
                if let Some(model) = result["model"].as_str() {
                    self.model = model.to_owned();
                }
                self.thread_id = Some(id.clone());
                step.events.push(Event::Init { model: self.model.clone(), session_id: id.clone(), mcp_servers: Vec::new() });
                match self.revert.as_ref().map(|r| r.turns).filter(|_| kind == Pending::ThreadResume) {
                    Some(turns) if turns <= 100 => {
                        let list = self.request(Pending::TurnsList, "thread/turns/list", json!({ "threadId": id, "limit": turns, "sortDirection": "desc", "itemsView": "summary" }));
                        step.outbound.push(list);
                    }
                    Some(_) => self.revert_failed("too many turns to go back", step),
                    None => step.outbound.extend(self.now_ready()),
                }
            }
            Pending::TurnsList => {
                let wanted = self.revert.as_ref().map_or(0, |r| r.turns);
                let turns = result["data"].as_array().cloned().unwrap_or_default();
                match (error, turns.get(wanted.saturating_sub(1)).and_then(|t| t["id"].as_str())) {
                    (None, Some(before)) if turns.len() >= wanted => {
                        let thread = self.thread_id.clone().unwrap_or_default();
                        let revert = self.request(Pending::Revert, "thread/revert", json!({ "threadId": thread, "beforeTurnId": before }));
                        step.outbound.push(revert);
                    }
                    (Some(e), _) => self.revert_failed(&e, step),
                    _ => self.revert_failed("it has fewer turns than the chat", step),
                }
            }
            Pending::Revert => match error {
                Some(e) => self.revert_failed(&e, step),
                None => {
                    self.revert = None;
                    step.outbound.extend(self.now_ready());
                }
            },
            Pending::TurnStart => {
                if let Some(e) = error {
                    step.events.push(Event::Result { is_error: true, text: format!("Codex didn't take the message: {e}"), cost_usd: None, duration_ms: None, context_window: None });
                } else if let Some(id) = result["turn"]["id"].as_str() {
                    self.turn_id = Some(id.to_owned());
                }
            }
            Pending::Other => {}
        }
    }

    /// Native Revert didn't work: a new thread, told the conversation up to
    /// the rewind.
    fn revert_failed(&mut self, why: &str, step: &mut Step) {
        eprintln!("codex app-server: native revert failed ({why}); starting a new thread");
        self.seed = self.revert.take().map(|r| r.fallback).filter(|f| !f.trim().is_empty());
        self.thread_id = None;
        step.outbound.push(self.start_thread());
    }

    /// The messages waiting can't go: each ends as an error.
    fn fail_queued(&mut self, text: &str, step: &mut Step) {
        for _ in self.queued.drain(..) {
            step.events.push(Event::Result { is_error: true, text: text.to_owned(), cost_usd: None, duration_ms: None, context_window: None });
        }
        if step.events.is_empty() {
            step.events.push(Event::Result { is_error: true, text: text.to_owned(), cost_usd: None, duration_ms: None, context_window: None });
        }
    }

    /// Whether `params` is about this chat's thread (not a subagent's).
    fn ours(&self, params: &Value) -> bool {
        match params["threadId"].as_str() {
            Some(id) => self.thread_id.as_deref() == Some(id),
            None => true,
        }
    }

    fn server_request(&mut self, method: &str, rpc_id: Value, params: &Value, step: &mut Step) {
        let key = format!("codex-perm-{}", rpc_id.to_string().trim_matches('"'));
        let (kind, tool_name, input) = match method {
            "item/commandExecution/requestApproval" => {
                let command = params["command"].as_str().unwrap_or_default();
                ("approval", "Bash".to_owned(), json!({ "command": command, "cwd": params["cwd"], "description": params["reason"] }))
            }
            "item/fileChange/requestApproval" => {
                let item = params["itemId"].as_str().unwrap_or_default();
                let changes = self.changes.get(item).cloned().unwrap_or(Value::Null);
                let path = changes.as_array().and_then(|c| c.first()).and_then(|c| c["path"].as_str()).unwrap_or_default().to_owned();
                ("approval", "Edit".to_owned(), json!({ "file_path": path, "changes": changes, "description": params["reason"], "grant_root": params["grantRoot"] }))
            }
            "mcpServer/elicitation/request" => {
                let server = params["serverName"].as_str().unwrap_or("MCP");
                ("elicitation", format!("mcp__{server}__elicitation"), json!({ "message": params["message"], "url": params["url"], "mode": params["mode"] }))
            }
            _ => {
                step.outbound.push(json!({ "jsonrpc": "2.0", "id": rpc_id, "error": { "code": -32601, "message": format!("Korupsi doesn't handle {method}") } }));
                return;
            }
        };
        self.asked.insert(key.clone(), Asked { rpc_id, kind });
        step.events.push(Event::PermissionRequest { request_id: key, tool_name, input, suggestions: json!([]) });
    }

    fn notification(&mut self, method: &str, params: &Value, step: &mut Step) {
        if !self.ours(params) {
            return;
        }
        let out = &mut step.events;
        match method {
            "turn/started" => {
                self.turn_id = params["turn"]["id"].as_str().map(str::to_owned);
                self.usage_at_turn_start = self.usage_now.clone();
            }
            "turn/completed" => {
                self.turn_id = None;
                self.usage_events(out);
                let turn = &params["turn"];
                let (is_error, text) = match turn["status"].as_str() {
                    Some("failed") => (true, turn["error"]["message"].as_str().unwrap_or("Codex's turn failed.").to_owned()),
                    _ => (false, String::new()),
                };
                out.push(Event::Result { is_error, text, cost_usd: None, duration_ms: turn["durationMs"].as_u64(), context_window: self.context_window });
            }
            "thread/tokenUsage/updated" => {
                self.usage_now = Some(params["tokenUsage"]["total"].clone());
                self.context_window = params["tokenUsage"]["modelContextWindow"].as_u64().or(self.context_window);
                let last = &params["tokenUsage"]["last"];
                let context = last["inputTokens"].as_u64().unwrap_or(0) + last["outputTokens"].as_u64().unwrap_or(0);
                if context > 0 {
                    out.push(Event::ContextTokens(context));
                }
            }
            "item/agentMessage/delta" => {
                if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                    self.streamed.insert(id.to_owned());
                    out.push(Event::TextDelta(delta.to_owned()));
                }
            }
            "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
                if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                    self.streamed.insert(id.to_owned());
                    out.push(Event::ThinkingText(delta.to_owned()));
                }
            }
            "turn/plan/updated" => out.push(Event::Todos(plan_todos(&params["plan"]))),
            "item/started" => self.item_started(&params["item"], out),
            "item/completed" => self.item_completed(&params["item"], out),
            "serverRequest/resolved" => {
                // Settled without us (the turn ended): the card goes.
                let id = params["requestId"].to_string();
                let key = format!("codex-perm-{}", id.trim_matches('"'));
                if self.asked.remove(&key).is_some() {
                    out.push(Event::PermissionCancelled { request_id: key });
                }
            }
            _ => {}
        }
    }

    /// The turn's tokens: what the thread's total grew by.
    fn usage_events(&mut self, out: &mut Vec<Event>) {
        let Some(now) = self.usage_now.clone() else { return };
        let n = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
        let before = self.usage_at_turn_start.take().unwrap_or(Value::Null);
        let input = n(&now, "inputTokens").saturating_sub(n(&before, "inputTokens"));
        let cached = n(&now, "cachedInputTokens").saturating_sub(n(&before, "cachedInputTokens"));
        let output = n(&now, "outputTokens").saturating_sub(n(&before, "outputTokens"));
        let thinking = n(&now, "reasoningOutputTokens").saturating_sub(n(&before, "reasoningOutputTokens"));
        if input == 0 && output == 0 {
            return;
        }
        out.push(Event::OutputTokens(output));
        out.push(Event::AssistantUsage(ModelUsageStats {
            model: self.model.clone(),
            input_tokens: input.saturating_sub(cached),
            cache_read_tokens: cached,
            output_tokens: output,
            thinking_tokens: thinking,
            context_window: self.context_window.unwrap_or(0),
            ..ModelUsageStats::default()
        }));
    }

    fn item_started(&mut self, item: &Value, out: &mut Vec<Event>) {
        let id = item["id"].as_str().unwrap_or_default().to_owned();
        match item["type"].as_str().unwrap_or_default() {
            "reasoning" => out.push(Event::Thinking),
            "fileChange" => {
                self.changes.insert(id.clone(), item["changes"].clone());
                out.push(tool_use(item));
            }
            "commandExecution" | "mcpToolCall" | "webSearch" | "dynamicToolCall" => out.push(tool_use(item)),
            _ => {}
        }
    }

    fn item_completed(&mut self, item: &Value, out: &mut Vec<Event>) {
        let id = item["id"].as_str().unwrap_or_default().to_owned();
        let streamed = self.streamed.remove(&id);
        let status = item["status"].as_str().unwrap_or("completed");
        let failed = matches!(status, "failed" | "declined");
        match item["type"].as_str().unwrap_or_default() {
            "agentMessage" => {
                let text = item["text"].as_str().unwrap_or_default();
                if !text.is_empty() {
                    if !streamed {
                        out.push(Event::TextDelta(text.to_owned()));
                    }
                    out.push(Event::Text(text.to_owned()));
                }
            }
            "reasoning" if !streamed => {
                let parts: Vec<&str> = ["summary", "content"].iter().flat_map(|k| item[*k].as_array().into_iter().flatten().filter_map(Value::as_str)).collect();
                if !parts.is_empty() {
                    out.push(Event::ThinkingText(parts.join("\n\n")));
                }
            }
            "commandExecution" => {
                let output = item["aggregatedOutput"].as_str().unwrap_or_default().to_owned();
                let is_error = failed || item["exitCode"].as_i64().is_some_and(|c| c != 0);
                let output = if status == "declined" { "You declined this command.".to_owned() } else { output };
                out.push(Event::ToolResult { tool_use_id: id, output, is_error });
            }
            "fileChange" => {
                self.changes.remove(&id);
                let summary: Vec<String> = item["changes"].as_array().into_iter().flatten().map(|c| format!("{} {}", c["kind"]["type"].as_str().or(c["kind"].as_str()).unwrap_or("update"), c["path"].as_str().unwrap_or_default())).collect();
                let output = if status == "declined" { "You declined this edit.".to_owned() } else { summary.join("\n") };
                out.push(Event::ToolResult { tool_use_id: id, output, is_error: failed });
            }
            "mcpToolCall" | "dynamicToolCall" => {
                let output = match (&item["error"], &item["result"]) {
                    (e, _) if !e.is_null() => e["message"].as_str().map(str::to_owned).unwrap_or_else(|| e.to_string()),
                    (_, r) => mcp_text(r).unwrap_or_else(|| item["contentItems"].to_string()),
                };
                out.push(Event::ToolResult { tool_use_id: id, output, is_error: failed || !item["error"].is_null() });
            }
            "webSearch" => out.push(Event::ToolResult { tool_use_id: id, output: item["query"].as_str().unwrap_or_default().to_owned(), is_error: false }),
            _ => {}
        }
    }
}

/// A tool item as the step it shows: the names Claude Code uses, so its
/// card and rules apply.
fn tool_use(item: &Value) -> Event {
    let id = item["id"].as_str().unwrap_or_default().to_owned();
    let (name, input) = match item["type"].as_str().unwrap_or_default() {
        "commandExecution" => ("Bash".to_owned(), json!({ "command": item["command"] })),
        "fileChange" => {
            let path = item["changes"].as_array().and_then(|c| c.first()).and_then(|c| c["path"].as_str()).unwrap_or_default();
            ("Edit".to_owned(), json!({ "file_path": path, "changes": item["changes"] }))
        }
        "mcpToolCall" => (format!("mcp__{}__{}", item["server"].as_str().unwrap_or_default(), item["tool"].as_str().unwrap_or_default()), item["arguments"].clone()),
        "webSearch" => ("WebSearch".to_owned(), json!({ "query": item["query"] })),
        _ => (item["tool"].as_str().unwrap_or("Tool").to_owned(), item["arguments"].clone()),
    };
    Event::ToolUse { id, name, input }
}

/// An MCP result's text parts.
fn mcp_text(result: &Value) -> Option<String> {
    let parts: Vec<&str> = result["content"].as_array()?.iter().filter_map(|c| c["text"].as_str()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn plan_todos(plan: &Value) -> Vec<Todo> {
    plan.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| {
            let content = s["step"].as_str()?.trim().to_owned();
            let status = match s["status"].as_str() {
                Some("completed") => TodoStatus::Completed,
                Some("inProgress") => TodoStatus::InProgress,
                _ => TodoStatus::Pending,
            };
            Some(Todo { active_form: content.clone(), content, status })
        })
        .collect()
}

/// What [`chatgpt_login`] says when this Codex has no app server (too
/// old): sign in with `codex login` instead.
pub const NO_APP_SERVER: &str = "This Codex has no app server.";

/// Signs in with ChatGPT through the app server, no
/// terminal: `on_url` gets the page to open; returns
/// once the sign-in finished (or after `timeout`).
pub fn chatgpt_login(options: &CodexOptions, on_url: impl FnOnce(&str), timeout: std::time::Duration) -> Result<(), String> {
    let mut cmd = Command::new(&options.binary);
    cmd.arg("app-server").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(path) = &options.path_env {
        cmd.env("PATH", path);
    }
    for (k, v) in &options.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|_| NO_APP_SERVER.to_owned())?;
    let mut stdin = child.stdin.take().ok_or("No stdin.")?;
    let stdout = child.stdout.take().ok_or("No stdout.")?;
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let deadline = std::time::Instant::now() + timeout;
    let next = |rx: &std::sync::mpsc::Receiver<Value>| {
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).map_err(|e| match e {
            std::sync::mpsc::RecvTimeoutError::Timeout => "The sign-in didn't finish in time.".to_string(),
            std::sync::mpsc::RecvTimeoutError::Disconnected => "Codex stopped before the sign-in finished.".to_string(),
        })
    };
    let result = (|| {
        let mut send = |v: Value| writeln!(stdin, "{v}").map_err(|e| e.to_string());
        send(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "clientInfo": { "name": "korupsi", "title": "Korupsi", "version": env!("CARGO_PKG_VERSION") } } })).map_err(|_| NO_APP_SERVER.to_owned())?;
        loop {
            // Closed before it answered: no app server.
            let m = next(&rx).map_err(|e| if e.starts_with("Codex stopped") { NO_APP_SERVER.to_owned() } else { e })?;
            if m["id"] == 1 {
                if let Some(e) = m.get("error") {
                    return Err(e["message"].as_str().unwrap_or("Codex refused.").to_owned());
                }
                break;
            }
        }
        send(json!({ "jsonrpc": "2.0", "method": "initialized" }))?;
        send(json!({ "jsonrpc": "2.0", "id": 2, "method": "account/login/start", "params": { "type": "chatgpt" } }))?;
        let mut on_url = Some(on_url);
        let mut login_id: Option<String> = None;
        loop {
            let m = next(&rx)?;
            if m["id"] == 2 {
                if let Some(e) = m.get("error") {
                    return Err(e["message"].as_str().unwrap_or("Codex refused.").to_owned());
                }
                let url = m["result"]["authUrl"].as_str().ok_or("Codex didn't give a sign-in page.")?;
                login_id = m["result"]["loginId"].as_str().map(str::to_owned);
                if let Some(f) = on_url.take() {
                    f(url);
                }
            } else if m["method"] == "account/login/completed" && (login_id.is_none() || m["params"]["loginId"].as_str() == login_id.as_deref()) {
                return if m["params"]["success"].as_bool() == Some(true) { Ok(()) } else { Err(m["params"]["error"].as_str().unwrap_or("The sign-in didn't work.").to_owned()) };
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// `codex app-server` running [`Core`].
pub struct AppServer {
    core: Arc<Mutex<Core>>,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn write(stdin: &Mutex<ChildStdin>, lines: &[Value]) -> io::Result<()> {
    let mut stdin = lock(stdin);
    for line in lines {
        writeln!(stdin, "{line}")?;
    }
    stdin.flush()
}

impl AppServer {
    pub fn start(
        options: &CodexOptions,
        approval_policy: &str,
        revert: Option<Revert>,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String) + Send + 'static,
    ) -> Result<AppServer, String> {
        let mut cmd = Command::new(&options.binary);
        cmd.arg("app-server").args(crate::codex::config_args(options));
        if let Some(ws) = options.workspace.as_deref().filter(|w| !w.is_empty()) {
            cmd.current_dir(ws);
        }
        if let Some(path) = &options.path_env {
            cmd.env("PATH", path);
        }
        for (k, v) in &options.env {
            cmd.env(k, v);
        }
        let cmd = match &options.rehost {
            Some(rehost) => (rehost.0)(&cmd).map_err(|e| format!("Couldn't start codex app-server: {e}"))?,
            None => cmd,
        };
        let mut cmd = cmd;
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("Couldn't start codex app-server: {e}"))?;
        let stdin = Arc::new(Mutex::new(child.stdin.take().ok_or("codex app-server has no stdin")?));
        let stdout = child.stdout.take().ok_or("codex app-server has no stdout")?;
        let stderr = child.stderr.take();
        let core = Arc::new(Mutex::new(Core::new(options, approval_policy, revert)));
        write(&stdin, &lock(&core).boot()).map_err(|e| format!("codex app-server didn't take its first message: {e}"))?;
        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        if let Some(se) = stderr {
            let tail = tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(se).lines().map_while(Result::ok) {
                    eprintln!("codex: {line}");
                    let mut t = lock(&tail);
                    t.push(line);
                    if t.len() > 8 {
                        t.remove(0);
                    }
                }
            });
        }
        let (reader_core, reader_stdin) = (core.clone(), stdin.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let step = lock(&reader_core).handle_line(&line);
                if !step.outbound.is_empty() {
                    let _ = write(&reader_stdin, &step.outbound);
                }
                for e in step.events {
                    on_event(e);
                }
            }
            on_exit(lock(&tail).join("\n"));
        });
        Ok(AppServer { core, stdin, child: Arc::new(Mutex::new(child)) })
    }

    pub fn prompt(&self, text: &str, image_paths: &[String]) -> io::Result<()> {
        let lines = lock(&self.core).prompt(text, image_paths);
        write(&self.stdin, &lines)
    }

    pub fn interrupt(&self) -> io::Result<()> {
        let lines = lock(&self.core).interrupt();
        write(&self.stdin, &lines)
    }

    pub fn answer(&self, request_id: &str, reply: &Reply) -> io::Result<()> {
        match lock(&self.core).answer(request_id, reply) {
            Some(line) => write(&self.stdin, &[line]),
            None => Ok(()),
        }
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let mut child = lock(&self.child);
        korupsi_plugin_sdk::sys::kill_tree(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(resume: Option<&str>, revert: Option<Revert>) -> Core {
        let options = CodexOptions { model: "gpt-5.3-codex".into(), workspace: Some("/w".into()), resume: resume.map(str::to_owned), sandbox: "workspace-write".into(), ..CodexOptions::default() };
        Core::new(&options, "on-request", revert)
    }

    fn line(v: Value) -> String {
        v.to_string()
    }

    /// Starts a thread "thr" and returns the core, ready.
    fn ready() -> Core {
        let mut c = core(None, None);
        assert_eq!(c.boot()[0]["method"], "initialize");
        let s = c.handle_line(&line(json!({ "id": 1, "result": { "userAgent": "codex" } })));
        assert_eq!(s.outbound[0]["method"], "initialized");
        assert_eq!(s.outbound[1]["method"], "thread/start");
        assert_eq!(s.outbound[1]["params"]["approvalPolicy"], "on-request");
        let s = c.handle_line(&line(json!({ "id": 2, "result": { "thread": { "id": "thr" }, "model": "gpt-5.3-codex" } })));
        assert!(matches!(&s.events[0], Event::Init { session_id, .. } if session_id == "thr"));
        c
    }

    #[cfg(unix)]
    #[test]
    fn chatgpt_sign_in_opens_the_page_and_waits_for_it() {
        let dir = std::env::temp_dir().join(format!("codex-login-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("codex");
        std::fs::write(&fake, "#!/bin/sh\nread l\necho '{\"id\":1,\"result\":{}}'\nread l\nread l\necho '{\"id\":2,\"result\":{\"type\":\"chatgpt\",\"loginId\":\"L1\",\"authUrl\":\"https://auth.openai.com/x\"}}'\necho '{\"method\":\"account/login/completed\",\"params\":{\"loginId\":\"L1\",\"success\":true}}'\nread l\n").unwrap();
        korupsi_plugin_sdk::exe::make_executable(&fake).unwrap();
        let mut opened = String::new();
        let options = CodexOptions { binary: fake.clone(), ..CodexOptions::default() };
        chatgpt_login(&options, |url| opened = url.to_owned(), std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(opened, "https://auth.openai.com/x");
        // A Codex without an app server says so and closes.
        std::fs::write(&fake, "#!/bin/sh\nexit 2\n").unwrap();
        assert_eq!(chatgpt_login(&options, |_| {}, std::time::Duration::from_secs(5)).unwrap_err(), NO_APP_SERVER);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_message_waits_for_the_thread_then_becomes_a_turn() {
        let mut c = core(None, None);
        c.boot();
        assert!(c.prompt("Fix the parser", &["/tmp/a.png".into()]).is_empty(), "not ready yet");
        c.handle_line(&line(json!({ "id": 1, "result": {} })));
        let s = c.handle_line(&line(json!({ "id": 2, "result": { "thread": { "id": "thr" } } })));
        let turn = s.outbound.iter().find(|m| m["method"] == "turn/start").unwrap();
        assert_eq!(turn["params"]["threadId"], "thr");
        assert_eq!(turn["params"]["input"][0]["text"], "Fix the parser");
        assert_eq!(turn["params"]["input"][1], json!({ "type": "localImage", "path": "/tmp/a.png" }));
    }

    #[test]
    fn a_turn_streams_into_the_usual_events() {
        let mut c = ready();
        c.prompt("Run the tests", &[]);
        let mut events = Vec::new();
        for n in [
            json!({ "method": "turn/started", "params": { "threadId": "thr", "turn": { "id": "t1" } } }),
            json!({ "method": "item/started", "params": { "threadId": "thr", "item": { "type": "reasoning", "id": "r1" } } }),
            json!({ "method": "item/reasoning/summaryTextDelta", "params": { "threadId": "thr", "itemId": "r1", "delta": "Checking" } }),
            json!({ "method": "item/started", "params": { "threadId": "thr", "item": { "type": "commandExecution", "id": "c1", "command": "cargo test" } } }),
            json!({ "method": "item/completed", "params": { "threadId": "thr", "item": { "type": "commandExecution", "id": "c1", "command": "cargo test", "aggregatedOutput": "1 failed", "exitCode": 101, "status": "failed" } } }),
            json!({ "method": "item/started", "params": { "threadId": "other", "item": { "type": "commandExecution", "id": "sub", "command": "ls" } } }),
            json!({ "method": "thread/tokenUsage/updated", "params": { "threadId": "thr", "tokenUsage": { "total": { "inputTokens": 1200, "cachedInputTokens": 400, "outputTokens": 150 }, "last": { "inputTokens": 1200, "outputTokens": 150 }, "modelContextWindow": 258400 } } }),
            json!({ "method": "item/agentMessage/delta", "params": { "threadId": "thr", "itemId": "m1", "delta": "One test fails." } }),
            json!({ "method": "item/completed", "params": { "threadId": "thr", "item": { "type": "agentMessage", "id": "m1", "text": "One test fails." } } }),
            json!({ "method": "turn/plan/updated", "params": { "threadId": "thr", "plan": [{ "step": "Fix it", "status": "inProgress" }] } }),
            json!({ "method": "turn/completed", "params": { "threadId": "thr", "turn": { "id": "t1", "status": "completed", "durationMs": 900 } } }),
        ] {
            events.extend(c.handle_line(&line(n)).events);
        }
        assert!(events.contains(&Event::Thinking) && events.contains(&Event::ThinkingText("Checking".into())));
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { name, .. } if name == "Bash")));
        assert!(events.iter().any(|e| matches!(e, Event::ToolResult { tool_use_id, is_error: true, output } if tool_use_id == "c1" && output == "1 failed")));
        assert!(!events.iter().any(|e| matches!(e, Event::ToolUse { id, .. } if id == "sub")), "a subagent's thread isn't this chat's");
        assert_eq!(events.iter().filter(|e| matches!(e, Event::TextDelta(_))).count(), 1, "streamed once, not again at the end");
        assert!(events.contains(&Event::Text("One test fails.".into())));
        assert!(events.iter().any(|e| matches!(e, Event::Todos(t) if t[0].status == TodoStatus::InProgress)));
        assert!(events.iter().any(|e| matches!(e, Event::AssistantUsage(u) if u.input_tokens == 800 && u.cache_read_tokens == 400 && u.output_tokens == 150)));
        assert!(events.iter().any(|e| matches!(e, Event::Result { is_error: false, context_window: Some(258400), duration_ms: Some(900), .. })));
        assert!(c.interrupt().is_empty(), "nothing runs after it completed");
    }

    #[test]
    fn approvals_become_permission_cards_and_answers() {
        let mut c = ready();
        c.handle_line(&line(json!({ "method": "turn/started", "params": { "threadId": "thr", "turn": { "id": "t1" } } })));
        let s = c.handle_line(&line(json!({ "id": 7, "method": "item/commandExecution/requestApproval", "params": { "threadId": "thr", "turnId": "t1", "itemId": "c1", "command": "rm -rf build", "reason": "clean" } })));
        let Event::PermissionRequest { request_id, tool_name, input, .. } = &s.events[0] else { panic!() };
        assert_eq!((tool_name.as_str(), input["command"].as_str()), ("Bash", Some("rm -rf build")));
        let answer = c.answer(request_id, &Reply::AllowAlways { input: Value::Null, rules: Value::Null }).unwrap();
        assert_eq!(answer, json!({ "jsonrpc": "2.0", "id": 7, "result": { "decision": "acceptForSession" } }));
        assert!(c.answer(request_id, &Reply::Deny { message: String::new() }).is_none(), "answered once");
        c.handle_line(&line(json!({ "method": "item/started", "params": { "threadId": "thr", "item": { "type": "fileChange", "id": "f1", "changes": [{ "path": "src/lib.rs", "kind": { "type": "update" } }] } } })));
        let s = c.handle_line(&line(json!({ "id": 8, "method": "item/fileChange/requestApproval", "params": { "threadId": "thr", "turnId": "t1", "itemId": "f1" } })));
        let Event::PermissionRequest { request_id, tool_name, input, .. } = &s.events[0] else { panic!() };
        assert_eq!((tool_name.as_str(), input["file_path"].as_str()), ("Edit", Some("src/lib.rs")));
        assert_eq!(c.answer(request_id, &Reply::Deny { message: String::new() }).unwrap()["result"]["decision"], "decline");
        let s = c.handle_line(&line(json!({ "id": 9, "method": "item/tool/requestUserInput", "params": {} })));
        assert_eq!(s.outbound[0]["error"]["code"], -32601, "what isn't handled is refused, not left hanging");
        assert_eq!(c.interrupt()[0]["params"], json!({ "threadId": "thr", "turnId": "t1" }));
    }

    #[test]
    fn native_revert_drops_the_newest_turns_of_the_resumed_thread() {
        let mut c = core(Some("thr"), Some(Revert { turns: 2, fallback: "User: hi".into() }));
        c.boot();
        let s = c.handle_line(&line(json!({ "id": 1, "result": {} })));
        assert_eq!(s.outbound[1]["method"], "thread/resume");
        let s = c.handle_line(&line(json!({ "id": 2, "result": { "thread": { "id": "thr" } } })));
        assert_eq!(s.outbound[0]["method"], "thread/turns/list");
        assert!(c.prompt("again", &[]).is_empty(), "waits for the revert");
        let s = c.handle_line(&line(json!({ "id": 3, "result": { "data": [{ "id": "t3" }, { "id": "t2" }] } })));
        assert_eq!(s.outbound[0]["params"], json!({ "threadId": "thr", "beforeTurnId": "t2" }));
        let s = c.handle_line(&line(json!({ "id": 4, "result": {} })));
        assert_eq!(s.outbound[0]["method"], "turn/start");
        assert_eq!(s.outbound[0]["params"]["input"][0]["text"], "again", "no fallback needed");
    }

    #[test]
    fn a_failed_revert_starts_a_new_thread_told_what_was_said() {
        let mut c = core(Some("thr"), Some(Revert { turns: 3, fallback: "User: build it".into() }));
        c.boot();
        c.handle_line(&line(json!({ "id": 1, "result": {} })));
        c.handle_line(&line(json!({ "id": 2, "result": { "thread": { "id": "thr" } } })));
        let s = c.handle_line(&line(json!({ "id": 3, "result": { "data": [{ "id": "t1" }] } })));
        assert_eq!(s.outbound[0]["method"], "thread/start", "fewer turns than asked");
        c.prompt("again", &[]);
        let s = c.handle_line(&line(json!({ "id": 4, "result": { "thread": { "id": "thr2" } } })));
        let text = s.outbound[0]["params"]["input"][0]["text"].as_str().unwrap();
        assert!(text.contains("User: build it") && text.ends_with("again"));
        assert!(matches!(&s.events[0], Event::Init { session_id, .. } if session_id == "thr2"));
    }
}
