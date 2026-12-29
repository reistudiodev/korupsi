//! OpenAI Codex CLI runtime adapter (`codex exec --json` / `codex exec resume`).
//!
//! Translates Codex CLI JSONL events into canonical [`Event`]s so bots using
//! a user's local Codex CLI login share the exact same UI, tool cards, and
//! Harness MCP Bridge as Claude Code, Grok Build, and Antigravity.

use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Instant;

use serde_json::{json, Value};

use crate::event::{Event, ModelUsageStats, Todo, TodoStatus};
use crate::op::Op;

/// Discovered `codex` binary and PATH environment.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexInstall {
    pub binary: PathBuf,
    pub path_env: Option<String>,
}

/// An MCP server injected into Codex via `-c mcp_servers.<name>.*`
/// (supports both stdio commands and remote HTTP/SSE endpoints with headers).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexMcpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Remote HTTP/SSE server URL when not a stdio server.
    pub url: Option<String>,
    /// HTTP headers passed to remote MCP servers (`http_headers.<key>`).
    pub headers: Vec<(String, String)>,
}

/// Rewrites the engine's command to run somewhere else (a container).
pub type RehostCommand = dyn Fn(&Command) -> io::Result<Command> + Send + Sync;

/// Isolation Mode: turns the command an engine would run here into the one
/// that runs it inside the container (`korupsi_isolation::rehost_codex`).
#[derive(Clone)]
pub struct Rehost(pub Arc<RehostCommand>);

impl std::fmt::Debug for Rehost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rehost")
    }
}

/// Launch options for a [`CodexEngine`] session.
#[derive(Debug, Clone, Default)]
pub struct CodexOptions {
    pub binary: PathBuf,
    pub path_env: Option<String>,
    pub model: String,
    pub workspace: Option<String>,
    pub resume: Option<String>,
    /// Sandbox mode passed to `--sandbox` (`read-only`, `workspace-write`, `danger-full-access`).
    pub sandbox: String,
    /// Optional persona/memory instructions injected via `-c developer_instructions=...`.
    pub system_prompt: Option<String>,
    /// Additional MCP servers (including the Harness MCP Bridge).
    pub mcp_servers: Vec<CodexMcpServer>,
    /// Extra environment variables passed to the `codex` process.
    pub env: Vec<(String, String)>,
    /// The user's own flags (`-c key=value`, `--profile`…), before the prompt.
    pub extra_args: Vec<String>,
    /// Isolation Mode: run inside the container instead.
    pub rehost: Option<Rehost>,
    /// Run one `codex app-server` for the chat instead of `codex exec` per
    /// turn.
    pub app_server: Option<AppServerLaunch>,
}

/// How a `codex app-server` chat starts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppServerLaunch {
    /// "on-request" (Codex asks before what its sandbox doesn't allow) or
    /// "never".
    pub approval_policy: String,
    /// Native Revert asked by a rewind.
    pub revert: Option<crate::codex_app_server::Revert>,
}

/// Locates the user's `codex` CLI binary (`KORUPSI_CODEX`, custom path, PATH,
/// and common local/Homebrew/npm install folders).
pub fn locate(custom: Option<&Path>) -> Result<CodexInstall, String> {
    if let Some(p) = custom.filter(|p| p.is_file()) {
        return Ok(CodexInstall { binary: p.to_path_buf(), path_env: std::env::var("PATH").ok() });
    }
    if let Some(p) = std::env::var_os("KORUPSI_CODEX").map(PathBuf::from).filter(|p| p.is_file()) {
        return Ok(CodexInstall { binary: p, path_env: std::env::var("PATH").ok() });
    }
    if let Some(bin) = korupsi_plugin_sdk::exe::find_in_path("codex", None) {
        return Ok(CodexInstall { binary: bin, path_env: std::env::var("PATH").ok() });
    }
    let mut dirs = Vec::new();
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".npm-global/bin"));
        dirs.push(home.join(".volta/bin"));
        dirs.push(home.join(".bun/bin"));
    }
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    for dir in dirs {
        if let Some(bin) = korupsi_plugin_sdk::exe::executable_in(&dir, "codex") {
            return Ok(CodexInstall { binary: bin, path_env: std::env::var("PATH").ok() });
        }
    }
    Err("Codex CLI (`codex`) was not found. Install it (`npm i -g @openai/codex`), sign in with `codex login`, or set KORUPSI_CODEX.".into())
}

/// Stateful translator from Codex CLI JSONL events into canonical [`Event`]s.
#[derive(Debug, Default)]
pub struct Translator {
    model: String,
    started_items: HashSet<String>,
    saw_delta: bool,
    pub thread_id: Option<String>,
}

impl Translator {
    pub fn new(model: impl Into<String>) -> Self {
        Self { model: model.into(), ..Self::default() }
    }

    /// Parses one JSONL line from `codex exec --json`.
    pub fn parse_line(&mut self, line: &str) -> Vec<Event> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        self.translate(&v)
    }

    pub fn translate(&mut self, v: &Value) -> Vec<Event> {
        let mut out = Vec::new();
        match v["type"].as_str().unwrap_or_default() {
            "thread.started" => {
                let id = v["thread_id"].as_str().unwrap_or_default().to_string();
                if !id.is_empty() {
                    self.thread_id = Some(id.clone());
                    out.push(Event::Init { model: self.model.clone(), session_id: id, mcp_servers: Vec::new() });
                }
            }
            "turn.started" => {
                self.saw_delta = false;
            }
            "item.started" => {
                let item = &v["item"];
                self.translate_item_started(item, &mut out);
            }
            "item.updated" => {
                let item = &v["item"];
                if item["type"] == "todo_list" {
                    out.push(Event::Todos(parse_todos(&item["items"])));
                } else if let Some(delta) = v["delta"].as_str().filter(|d| !d.is_empty()) {
                    if item["type"] == "reasoning" {
                        out.push(Event::ThinkingText(delta.to_string()));
                    } else {
                        self.saw_delta = true;
                        out.push(Event::TextDelta(delta.to_string()));
                    }
                }
            }
            "item.completed" => {
                let item = &v["item"];
                self.translate_item_completed(item, &mut out);
            }
            "turn.completed" => {
                if let Some(usage) = v.get("usage") {
                    let input = usage["input_tokens"].as_u64().unwrap_or(0);
                    let cached = usage["cached_input_tokens"].as_u64().unwrap_or(0);
                    let output = usage["output_tokens"].as_u64().unwrap_or(0);
                    if input > 0 || output > 0 {
                        let stats = ModelUsageStats {
                            model: self.model.clone(),
                            input_tokens: input.saturating_sub(cached),
                            cache_read_tokens: cached,
                            output_tokens: output,
                            ..ModelUsageStats::default()
                        };
                        out.push(Event::ContextTokens(input + output));
                        out.push(Event::OutputTokens(output));
                        out.push(Event::AssistantUsage(stats));
                    }
                }
                out.push(Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
            }
            "turn.failed" | "error" => {
                let msg = v["error"]["message"]
                    .as_str()
                    .or_else(|| v["message"].as_str())
                    .unwrap_or("Codex turn failed")
                    .to_string();
                out.push(Event::Result { is_error: true, text: msg, cost_usd: None, duration_ms: None, context_window: None });
            }
            _ => {}
        }
        out
    }

    fn translate_item_started(&mut self, item: &Value, out: &mut Vec<Event>) {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        match item["type"].as_str().unwrap_or_default() {
            "reasoning" => out.push(Event::Thinking),
            "command_execution" => {
                self.started_items.insert(id.clone());
                let command = item["command"].as_str().unwrap_or_default();
                out.push(Event::ToolUse { id, name: "Bash".into(), input: json!({ "command": command }) });
            }
            "file_change" => {
                self.started_items.insert(id.clone());
                let path = first_change_path(item);
                out.push(Event::ToolUse { id, name: "Edit".into(), input: json!({ "file_path": path, "changes": item["changes"] }) });
            }
            "mcp_tool_call" => {
                self.started_items.insert(id.clone());
                let server = item["server"].as_str().unwrap_or("mcp");
                let tool = item["tool"].as_str().unwrap_or("call");
                out.push(Event::ToolUse { id, name: format!("mcp__{server}__{tool}"), input: item["arguments"].clone() });
            }
            "web_search" => {
                self.started_items.insert(id.clone());
                out.push(Event::ToolUse { id, name: "WebSearch".into(), input: json!({ "query": item["query"].as_str().unwrap_or_default() }) });
            }
            "todo_list" => out.push(Event::Todos(parse_todos(&item["items"]))),
            _ => {}
        }
    }

    fn translate_item_completed(&mut self, item: &Value, out: &mut Vec<Event>) {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        match item["type"].as_str().unwrap_or_default() {
            "agent_message" => {
                if let Some(text) = item["text"].as_str().filter(|t| !t.is_empty()) {
                    if !self.saw_delta {
                        out.push(Event::TextDelta(text.to_string()));
                    }
                    out.push(Event::Text(text.to_string()));
                }
            }
            "reasoning" => {
                if let Some(text) = item["text"].as_str().filter(|t| !t.is_empty()) {
                    out.push(Event::ThinkingText(text.to_string()));
                }
            }
            "command_execution" => {
                if self.started_items.insert(id.clone()) {
                    let command = item["command"].as_str().unwrap_or_default();
                    out.push(Event::ToolUse { id: id.clone(), name: "Bash".into(), input: json!({ "command": command }) });
                }
                let exit_code = item["exit_code"].as_i64().unwrap_or(0);
                let is_error = item["status"] == "failed" || exit_code != 0;
                let output = item["aggregated_output"].as_str().unwrap_or_default().to_string();
                out.push(Event::ToolResult { tool_use_id: id, output, is_error });
            }
            "file_change" => {
                if self.started_items.insert(id.clone()) {
                    let path = first_change_path(item);
                    out.push(Event::ToolUse { id: id.clone(), name: "Edit".into(), input: json!({ "file_path": path, "changes": item["changes"] }) });
                }
                let summary = format_file_changes(item);
                let is_error = item["status"] == "failed";
                out.push(Event::ToolResult { tool_use_id: id, output: summary, is_error });
            }
            "mcp_tool_call" => {
                if self.started_items.insert(id.clone()) {
                    let server = item["server"].as_str().unwrap_or("mcp");
                    let tool = item["tool"].as_str().unwrap_or("call");
                    out.push(Event::ToolUse { id: id.clone(), name: format!("mcp__{server}__{tool}"), input: item["arguments"].clone() });
                }
                let is_error = item["status"] == "failed" || item.get("error").is_some_and(|e| !e.is_null());
                let output = if is_error {
                    item["error"]["message"].as_str().or_else(|| item["error"].as_str()).unwrap_or("MCP tool error").to_string()
                } else {
                    match item.get("result") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => other.to_string(),
                        None => String::new(),
                    }
                };
                out.push(Event::ToolResult { tool_use_id: id, output, is_error });
            }
            "web_search" => {
                if self.started_items.insert(id.clone()) {
                    out.push(Event::ToolUse { id: id.clone(), name: "WebSearch".into(), input: json!({ "query": item["query"].as_str().unwrap_or_default() }) });
                }
                out.push(Event::ToolResult { tool_use_id: id, output: item["query"].as_str().unwrap_or_default().to_string(), is_error: false });
            }
            "todo_list" => out.push(Event::Todos(parse_todos(&item["items"]))),
            _ => {}
        }
    }
}

fn first_change_path(item: &Value) -> String {
    item["changes"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|c| c["path"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn format_file_changes(item: &Value) -> String {
    item["changes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let path = c["path"].as_str()?;
                    let kind = c["kind"].as_str().unwrap_or("update");
                    Some(format!("{kind}: {path}"))
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn parse_todos(items: &Value) -> Vec<Todo> {
    items
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let content = t["text"].as_str()?.trim().to_string();
                    if content.is_empty() {
                        return None;
                    }
                    let status = if t["completed"].as_bool() == Some(true) { TodoStatus::Completed } else { TodoStatus::Pending };
                    Some(Todo { active_form: content.clone(), content, status })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Builds the CLI arguments for one `codex exec` invocation.
pub fn build_args(options: &CodexOptions, thread_id: Option<&str>) -> Vec<String> {
    let mut args = vec!["exec".to_string()];
    if let Some(id) = thread_id.filter(|s| !s.is_empty()) {
        args.push("resume".into());
        args.push(id.into());
    }
    args.push("--json".into());
    args.push("--skip-git-repo-check".into());
    if !options.model.is_empty() && options.model != "default" {
        args.push("--model".into());
        args.push(options.model.clone());
    }
    if thread_id.is_none() {
        let sandbox = if options.sandbox.is_empty() { "workspace-write" } else { options.sandbox.as_str() };
        args.push("--sandbox".into());
        args.push(sandbox.into());
    }
    if let Some(prompt) = options.system_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-c".into());
        args.push(format!("developer_instructions={}", toml_string(prompt)));
    }
    args.extend(config_args(options));
    // Read the prompt from stdin (`-`).
    args.push("-".into());
    args
}

/// The MCP servers as `-c mcp_servers.…` overrides, then the user's own
/// flags: what `exec` and `app-server` both take.
pub fn config_args(options: &CodexOptions) -> Vec<String> {
    let mut args = Vec::new();
    for mcp in &options.mcp_servers {
        let key = toml_key(&mcp.name);
        if let Some(url) = mcp.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            args.push("-c".into());
            args.push(format!("mcp_servers.{key}.url={}", toml_string(url)));
            for (hk, hv) in &mcp.headers {
                args.push("-c".into());
                args.push(format!("mcp_servers.{key}.http_headers.{}={}", toml_key(hk), toml_string(hv)));
            }
        } else {
            args.push("-c".into());
            args.push(format!("mcp_servers.{key}.command={}", toml_string(&mcp.command)));
            let list: Vec<String> = mcp.args.iter().map(|a| toml_string(a)).collect();
            args.push("-c".into());
            args.push(format!("mcp_servers.{key}.args=[{}]", list.join(", ")));
            for (ek, ev) in &mcp.env {
                args.push("-c".into());
                args.push(format!("mcp_servers.{key}.env.{}={}", toml_key(ek), toml_string(ev)));
            }
        }
    }
    args.extend(options.extra_args.iter().filter(|a| !a.trim().is_empty()).cloned());
    args
}

fn toml_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn toml_key(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        s.to_string()
    } else {
        toml_string(s)
    }
}

enum WorkerMsg {
    Prompt(String),
    Stop,
}

/// Running Codex CLI engine session (persists thread ID across turns).
pub struct CodexEngine {
    pub generation: u64,
    inner: Inner,
}

enum Inner {
    /// `codex exec` per turn.
    Exec { tx: mpsc::Sender<WorkerMsg>, active_child: Arc<Mutex<Option<Child>>>, stopped: Arc<AtomicBool> },
    AppServer(crate::codex_app_server::AppServer),
}

static GENERATION: AtomicU64 = AtomicU64::new(3 << 32);

impl CodexEngine {
    pub fn start(
        options: CodexOptions,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> Result<Self, String> {
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        if let Some(launch) = options.app_server.clone() {
            let policy = if launch.approval_policy.is_empty() { "on-request".to_owned() } else { launch.approval_policy };
            let server = crate::codex_app_server::AppServer::start(&options, &policy, launch.revert, on_event, move |tail| on_exit(tail, generation))?;
            return Ok(Self { generation, inner: Inner::AppServer(server) });
        }
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        let active_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let stopped = Arc::new(AtomicBool::new(false));

        let child_slot = active_child.clone();
        let stop_flag = stopped.clone();
        std::thread::spawn(move || {
            let mut thread_id = options.resume.clone();
            let mut last_err = String::new();
            for msg in rx {
                match msg {
                    WorkerMsg::Stop => break,
                    WorkerMsg::Prompt(prompt) => {
                        let started = Instant::now();
                        let args = build_args(&options, thread_id.as_deref());
                        let mut cmd = Command::new(&options.binary);
                        cmd.args(&args);
                        if let Some(ws) = options.workspace.as_deref().filter(|w| !w.is_empty()) {
                            cmd.current_dir(ws);
                        }
                        if let Some(path) = &options.path_env {
                            cmd.env("PATH", path);
                        }
                        for (k, v) in &options.env {
                            cmd.env(k, v);
                        }
                        let rehosted = match &options.rehost {
                            Some(rehost) => (rehost.0)(&cmd),
                            None => Ok(cmd),
                        };
                        let spawned = rehosted.and_then(|mut cmd| cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn());
                        let mut child = match spawned {
                            Ok(c) => c,
                            Err(e) => {
                                last_err = format!("Failed to start codex: {e}");
                                on_event(Event::Result {
                                    is_error: true,
                                    text: last_err.clone(),
                                    cost_usd: None,
                                    duration_ms: Some(started.elapsed().as_millis() as u64),
                                    context_window: None,
                                });
                                continue;
                            }
                        };
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(prompt.as_bytes());
                            let _ = stdin.write_all(b"\n");
                        }
                        let stdout = child.stdout.take();
                        let stderr = child.stderr.take();
                        *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);

                        let stderr_tail = Arc::new(Mutex::new(Vec::<String>::new()));
                        let tail_w = stderr_tail.clone();
                        let err_thread = stderr.map(|se| {
                            std::thread::spawn(move || {
                                for line in BufReader::new(se).lines().map_while(Result::ok) {
                                    eprintln!("codex: {line}");
                                    let mut t = tail_w.lock().unwrap_or_else(|e| e.into_inner());
                                    t.push(line);
                                    if t.len() > 8 {
                                        t.remove(0);
                                    }
                                }
                            })
                        });

                        let mut translator = Translator::new(&options.model);
                        let mut saw_result = false;
                        if let Some(so) = stdout {
                            for line in BufReader::new(so).lines().map_while(Result::ok) {
                                for ev in translator.parse_line(&line) {
                                    if matches!(ev, Event::Result { .. }) {
                                        saw_result = true;
                                    }
                                    on_event(ev);
                                }
                            }
                        }
                        if let Some(id) = translator.thread_id {
                            thread_id = Some(id);
                        }
                        let exit_status = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take().and_then(|mut c| c.wait().ok());
                        if let Some(h) = err_thread {
                            let _ = h.join();
                        }
                        let tail = stderr_tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
                        if !saw_result && !stop_flag.load(Ordering::Relaxed) {
                            let failed = exit_status.is_some_and(|s| !s.success());
                            let text = if failed {
                                if tail.is_empty() { "Codex exited with an error.".into() } else { tail.clone() }
                            } else {
                                String::new()
                            };
                            on_event(Event::Result {
                                is_error: failed,
                                text,
                                cost_usd: None,
                                duration_ms: Some(started.elapsed().as_millis() as u64),
                                context_window: None,
                            });
                        }
                        last_err = tail;
                        if stop_flag.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }
            }
            on_exit(last_err, generation);
        });

        Ok(Self { generation, inner: Inner::Exec { tx, active_child, stopped } })
    }

    /// It runs as `codex app-server`.
    pub fn app_server(&self) -> bool {
        matches!(self.inner, Inner::AppServer(_))
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        let (tx, active_child) = match &self.inner {
            Inner::Exec { tx, active_child, .. } => (tx, active_child),
            Inner::AppServer(server) => {
                return match op {
                    Op::Prompt { text, images, .. } => server.prompt(text, &images.iter().map(|i| i.path.clone()).collect::<Vec<_>>()),
                    Op::Interrupt { .. } => server.interrupt(),
                    Op::Answer { request_id, reply } => server.answer(request_id, reply),
                    Op::SetMode { .. } | Op::Control { .. } => Ok(()),
                };
            }
        };
        match op {
            Op::Prompt { text, .. } => tx.send(WorkerMsg::Prompt(text.clone())).map_err(|e| io::Error::other(e.to_string())),
            Op::Interrupt { .. } => {
                if let Some(child) = active_child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    let _ = child.kill();
                }
                Ok(())
            }
            Op::Answer { .. } | Op::SetMode { .. } | Op::Control { .. } => Ok(()),
        }
    }
}

impl Drop for CodexEngine {
    fn drop(&mut self) {
        if let Inner::Exec { tx, active_child, stopped } = &self.inner {
            stopped.store(true, Ordering::Relaxed);
            let _ = tx.send(WorkerMsg::Stop);
            if let Some(child) = active_child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODEX_FIXTURE: &str = r#"
{"type":"thread.started","thread_id":"thr_01abc"}
{"type":"turn.started"}
{"type":"item.started","item":{"id":"r1","type":"reasoning"}}
{"type":"item.completed","item":{"id":"r1","type":"reasoning","text":"Checking tests first"}}
{"type":"item.started","item":{"id":"cmd1","type":"command_execution","command":"cargo test","status":"in_progress"}}
{"type":"item.completed","item":{"id":"cmd1","type":"command_execution","command":"cargo test","aggregated_output":"ok 12 passed","exit_code":0,"status":"completed"}}
{"type":"item.completed","item":{"id":"f1","type":"file_change","changes":[{"path":"src/lib.rs","kind":"update"}],"status":"completed"}}
{"type":"item.completed","item":{"id":"m1","type":"mcp_tool_call","server":"korupsi_bot","tool":"roster_delegate_task","arguments":{"target":"research"},"result":"done","status":"completed"}}
{"type":"item.completed","item":{"id":"t1","type":"todo_list","items":[{"text":"Audit runtime","completed":true},{"text":"Write tests","completed":false}]}}
{"type":"item.completed","item":{"id":"msg1","type":"agent_message","text":"All checks passed."}}
{"type":"turn.completed","usage":{"input_tokens":1200,"cached_input_tokens":400,"output_tokens":150}}
"#;

    #[test]
    fn codex_jsonl_fixture_translates_to_canonical_events() {
        let mut t = Translator::new("gpt-5-codex");
        let events: Vec<Event> = CODEX_FIXTURE.lines().flat_map(|l| t.parse_line(l)).collect();
        assert_eq!(t.thread_id.as_deref(), Some("thr_01abc"));
        assert!(events.iter().any(|e| matches!(e, Event::Init { session_id, .. } if session_id == "thr_01abc")));
        assert!(events.iter().any(|e| matches!(e, Event::Thinking)));
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { name, .. } if name == "Bash")));
        assert!(events.iter().any(|e| matches!(e, Event::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "cmd1")));
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { name, .. } if name == "Edit")));
        assert!(events.iter().any(|e| matches!(e, Event::ToolUse { name, .. } if name == "mcp__korupsi_bot__roster_delegate_task")));
        assert!(events.iter().any(|e| matches!(e, Event::Todos(list) if list.len() == 2 && list[0].status == TodoStatus::Completed)));
        assert!(events.iter().any(|e| matches!(e, Event::Text(text) if text == "All checks passed.")));
        assert!(events.iter().any(|e| matches!(e, Event::AssistantUsage(u) if u.input_tokens == 800 && u.cache_read_tokens == 400 && u.output_tokens == 150)));
        assert!(events.iter().any(|e| matches!(e, Event::Result { is_error: false, .. })));
    }

    #[test]
    fn build_args_includes_resume_persona_and_mcp_servers() {
        let opts = CodexOptions {
            binary: PathBuf::from("codex"),
            model: "gpt-5-codex".into(),
            sandbox: "workspace-write".into(),
            system_prompt: Some("You are Chief of Staff.".into()),
            mcp_servers: vec![
                CodexMcpServer {
                    name: "korupsi_bot".into(),
                    command: "/bin/korupsi-bot".into(),
                    args: vec!["--harness-mcp".into(), "--bot-id".into(), "cos".into()],
                    env: vec![("KORUPSI_BOT_TOKEN".into(), "secret".into())],
                    ..CodexMcpServer::default()
                },
                CodexMcpServer {
                    name: "remote-api".into(),
                    url: Some("https://mcp.example.com/sse".into()),
                    headers: vec![("Authorization".into(), "Bearer tok".into())],
                    ..CodexMcpServer::default()
                },
            ],
            ..CodexOptions::default()
        };
        let first = build_args(&opts, None);
        assert_eq!(&first[..3], ["exec", "--json", "--skip-git-repo-check"]);
        assert!(first.iter().any(|a| a.starts_with("developer_instructions=")));
        assert!(first.iter().any(|a| a.contains("mcp_servers.korupsi_bot.command=")));
        assert!(first.iter().any(|a| a.contains("mcp_servers.remote-api.url=\"https://mcp.example.com/sse\"")));
        assert!(first.iter().any(|a| a.contains("mcp_servers.remote-api.http_headers.Authorization=")));
        assert_eq!(first.last().map(String::as_str), Some("-"));

        let resumed = build_args(&opts, Some("thr_99"));
        assert_eq!(&resumed[..4], ["exec", "resume", "thr_99", "--json"]);
    }
}
