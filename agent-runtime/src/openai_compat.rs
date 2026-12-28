//! Direct API & local model streaming driver (`OpenAiCompatEngine`) supporting
//! OpenRouter, Anthropic API, OpenAI API, Mistral, DeepSeek, Groq, Cerebras,
//! Fireworks, ModelGo, MiniMax, Ollama (`127.0.0.1:11434`), LM Studio
//! (`127.0.0.1:1234`), and custom OpenAI/Anthropic-compatible endpoints.
//!
//! What it adds:
//! - Built-in `TodoWrite` & `AskUserQuestion` agent UX tools
//! - Native MCP Client (`mcp_client::McpHub`, stdio + Streamable HTTP/SSE)
//! - Auto-pruning (>60%) & structured LLM auto/manual compaction (>80% or `/compact`)
//! - Anthropic prompt caching (`cache_control: ephemeral`) + cached token stats
//! - Transient HTTP retry (429/500/502/503/529) with exponential backoff + `Retry-After`
//! - Parallel execution of read-only tool calls via `std::thread::scope`
//! - True mid-turn steering queue (`Event::CommandLifecycle`) & background tasks

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::compact;
use crate::event::{todos, Event, ModelUsageStats, ASK_TOOL, GROUP_TOOL, LINK_TOOL, SECRET_TOOL, TODO_TOOL};
use crate::ext::ExtensionBus;
use crate::hooks::{self, HookDecision, HookEvent, HookRegistry};
use crate::host_tools::{self, TaskRegistry};
use crate::image::PreparedImage;
use crate::mcp_client::{McpHub, McpServerConfig};
use crate::op::{Op, Reply};
use crate::subagent::{self, SubagentManager, SubagentSpec, WorkspaceMode};
use crate::swarm::{self, SwarmBoard};

static GENERATION: AtomicU64 = AtomicU64::new(4 << 32);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApiProtocol {
    #[default]
    OpenAi,
    Anthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiProviderPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub base_url: &'static str,
    pub protocol: ApiProtocol,
    pub default_model: &'static str,
    pub needs_key: bool,
    pub keychain_account: &'static str,
}

pub const API_PROVIDERS: &[ApiProviderPreset] = &[
    ApiProviderPreset { id: "ollama", label: "Ollama (Local)", base_url: "http://127.0.0.1:11434/v1", protocol: ApiProtocol::OpenAi, default_model: "qwen2.5-coder:7b", needs_key: false, keychain_account: "ollama" },
    ApiProviderPreset { id: "lm-studio", label: "LM Studio (Local)", base_url: "http://127.0.0.1:1234/v1", protocol: ApiProtocol::OpenAi, default_model: "local-model", needs_key: false, keychain_account: "lm-studio" },
    ApiProviderPreset { id: "openrouter", label: "OpenRouter", base_url: "https://openrouter.ai/api/v1", protocol: ApiProtocol::OpenAi, default_model: "anthropic/claude-sonnet-4", needs_key: true, keychain_account: "openrouter" },
    ApiProviderPreset { id: "anthropic", label: "Anthropic API", base_url: "https://api.anthropic.com/v1", protocol: ApiProtocol::Anthropic, default_model: "claude-sonnet-4-20250514", needs_key: true, keychain_account: "anthropic" },
    ApiProviderPreset { id: "openai", label: "OpenAI API", base_url: "https://api.openai.com/v1", protocol: ApiProtocol::OpenAi, default_model: "gpt-4.1", needs_key: true, keychain_account: "openai" },
    ApiProviderPreset { id: "deepseek", label: "DeepSeek API", base_url: "https://api.deepseek.com/v1", protocol: ApiProtocol::OpenAi, default_model: "deepseek-chat", needs_key: true, keychain_account: "deepseek" },
    ApiProviderPreset { id: "mistral", label: "Mistral API", base_url: "https://api.mistral.ai/v1", protocol: ApiProtocol::OpenAi, default_model: "mistral-large-latest", needs_key: true, keychain_account: "mistral" },
    ApiProviderPreset { id: "groq", label: "Groq API", base_url: "https://api.groq.com/openai/v1", protocol: ApiProtocol::OpenAi, default_model: "llama-3.3-70b-versatile", needs_key: true, keychain_account: "groq" },
    ApiProviderPreset { id: "cerebras", label: "Cerebras API", base_url: "https://api.cerebras.ai/v1", protocol: ApiProtocol::OpenAi, default_model: "llama-3.3-70b", needs_key: true, keychain_account: "cerebras" },
    ApiProviderPreset { id: "fireworks", label: "Fireworks AI", base_url: "https://api.fireworks.ai/inference/v1", protocol: ApiProtocol::OpenAi, default_model: "accounts/fireworks/models/deepseek-v3", needs_key: true, keychain_account: "fireworks" },
    ApiProviderPreset { id: "modelgo", label: "ModelGo", base_url: "https://api.modelgo.io/v1", protocol: ApiProtocol::OpenAi, default_model: "gpt-4o-mini", needs_key: true, keychain_account: "modelgo" },
    ApiProviderPreset { id: "minimax", label: "MiniMax API", base_url: "https://api.minimax.chat/v1", protocol: ApiProtocol::OpenAi, default_model: "MiniMax-Text-01", needs_key: true, keychain_account: "minimax" },
];

pub fn find_api_provider(id: &str) -> Option<&'static ApiProviderPreset> {
    let clean = id.trim().to_ascii_lowercase();
    API_PROVIDERS.iter().find(|p| p.id == clean)
}

#[derive(Debug, Clone, Default)]
pub struct OpenAiCompatOptions {
    pub provider_id: String,
    pub base_url: String,
    pub protocol: ApiProtocol,
    pub api_key: Option<String>,
    pub model: String,
    pub system_prompt: Option<String>,
    pub resume_session_id: Option<String>,
    /// What the model may call; None = a chat-only model.
    pub tools: Option<ApiTools>,
    /// Native MCP servers connected directly by this engine.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Working directory for stdio MCP servers.
    pub cwd: Option<PathBuf>,
    /// Whether MCP tool calls ask for permission first.
    pub asks_mcp: bool,
    /// Shared background task registry (owned by the session; dropped on exit).
    pub tasks: Option<Arc<TaskRegistry>>,
    /// Cross-engine lifecycle hooks runner.
    pub hooks: Option<Arc<HookRegistry>>,
    /// Cross-engine subagent manager.
    pub subagents: Option<Arc<SubagentManager>>,
    /// Active cross-engine swarm board.
    pub swarm: Option<Arc<SwarmBoard>>,
    /// Programmable hot-reloadable harness extension bus.
    pub extensions: Option<Arc<ExtensionBus>>,
    /// Sampling temperature; None = the model's default.
    pub temperature: Option<f32>,
    /// Longest answer per call; None = the model's default (8192 on Anthropic, which needs one).
    pub max_tokens: Option<u32>,
}

/// Runs a tool: `(name, arguments, cancelled)` → its output, or an error the
/// model reads.
pub type ToolCall = Arc<dyn Fn(&str, &Value, &AtomicBool) -> Result<String, String> + Send + Sync>;
/// What a call is asked as, `(tool name, input)`; None = runs unasked.
pub type ToolPermission = Arc<dyn Fn(&str, &Value) -> Option<(String, Value)> + Send + Sync>;

/// The tools an API model gets (`host_tools` and the caller's own), and how
/// each is run and asked for. A call that needs asking goes out as
/// `Event::PermissionRequest`, the same as a CLI engine's, and runs once
/// `Op::Answer` allows it.
#[derive(Clone)]
pub struct ApiTools {
    /// Each `{name, description, parameters}` (JSON Schema).
    pub specs: Vec<Value>,
    pub call: ToolCall,
    pub permission: ToolPermission,
}

impl std::fmt::Debug for ApiTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiTools").field("tools", &self.specs.len()).finish()
    }
}

/// Model → tools → model rounds in one turn before it is stopped.
const MAX_TOOL_ROUNDS: usize = 50;
/// Transient HTTP retry cap (429/500/502/503/529).
const MAX_HTTP_RETRIES: usize = 3;

struct QueuedPrompt {
    uuid: Option<String>,
    text: String,
    images: Vec<PreparedImage>,
}

pub struct OpenAiCompatEngine {
    pub generation: u64,
    opts: OpenAiCompatOptions,
    session_id: String,
    messages: Arc<Mutex<Vec<Value>>>,
    busy: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    steering_queue: Arc<Mutex<VecDeque<QueuedPrompt>>>,
    on_event: Arc<dyn Fn(Event) + Send + Sync>,
    /// Calls waiting for the person's answer, by request id.
    answers: Arc<Mutex<HashMap<String, mpsc::Sender<Reply>>>>,
    mcp: Option<Arc<McpHub>>,
    tasks: Option<Arc<TaskRegistry>>,
    hooks: Option<Arc<HookRegistry>>,
    subagents: Option<Arc<SubagentManager>>,
    swarm: Option<Arc<SwarmBoard>>,
    extensions: Option<Arc<ExtensionBus>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn user_message(protocol: ApiProtocol, text: &str, images: &[PreparedImage]) -> Value {
    if images.is_empty() {
        return json!({ "role": "user", "content": text });
    }
    match protocol {
        ApiProtocol::OpenAi => {
            let mut parts = vec![json!({ "type": "text", "text": text })];
            for img in images {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{};base64,{}", img.media_type, img.data) }
                }));
            }
            json!({ "role": "user", "content": parts })
        }
        ApiProtocol::Anthropic => {
            let mut blocks = Vec::new();
            for img in images {
                blocks.push(json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": img.media_type, "data": img.data }
                }));
            }
            blocks.push(json!({ "type": "text", "text": text }));
            json!({ "role": "user", "content": blocks })
        }
    }
}

impl OpenAiCompatEngine {
    pub fn start(
        opts: OpenAiCompatOptions,
        on_event: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let session_id = opts
            .resume_session_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("api-{generation}"));
        let mcp = if opts.mcp_servers.is_empty() {
            None
        } else {
            Some(McpHub::connect_all(&opts.mcp_servers, opts.cwd.as_deref()))
        };
        let mcp_servers = mcp.as_ref().map(|h| h.status_pairs()).unwrap_or_default();
        let tasks = opts.tasks.clone();
        let hooks = opts.hooks.clone();
        let subagents = opts.subagents.clone();
        let swarm = opts.swarm.clone();
        let extensions = opts.extensions.clone();
        let on_ev: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(on_event);
        on_ev(Event::Init {
            model: opts.model.clone(),
            session_id: session_id.clone(),
            mcp_servers,
        });
        if let Some(h) = &hooks {
            if !h.is_empty() {
                let res = h.run(HookEvent::SessionStart, None, &json!({ "event": "SessionStart", "session_id": session_id }), opts.cwd.as_deref());
                for ctx in res.injected_context {
                    on_ev(Event::Notice { text: format!("Hook context: {ctx}"), is_error: false });
                }
            }
        }
        Ok(Self {
            generation,
            opts,
            session_id,
            messages: Arc::new(Mutex::new(Vec::new())),
            busy: Arc::new(AtomicBool::new(false)),
            cancelled: Arc::new(AtomicBool::new(false)),
            steering_queue: Arc::new(Mutex::new(VecDeque::new())),
            on_event: on_ev,
            answers: Arc::new(Mutex::new(HashMap::new())),
            mcp,
            tasks,
            hooks,
            subagents,
            swarm,
            extensions,
        })
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Prompt { text, images, uuid } => {
                // Manual `/compact` command.
                if text.trim() == "/compact" && !self.busy.load(Ordering::Relaxed) {
                    self.spawn_manual_compact();
                    return Ok(());
                }
                // Mid-turn steering / follow-up queue.
                if self.busy.swap(true, Ordering::SeqCst) {
                    lock(&self.steering_queue).push_back(QueuedPrompt {
                        uuid: uuid.clone(),
                        text: text.clone(),
                        images: images.clone(),
                    });
                    if let Some(u) = uuid {
                        (self.on_event)(Event::CommandLifecycle { uuid: u.clone(), state: "queued".into() });
                    }
                    return Ok(());
                }
                self.cancelled.store(false, Ordering::Relaxed);
                if let Some(u) = uuid {
                    (self.on_event)(Event::CommandLifecycle { uuid: u.clone(), state: "started".into() });
                }
                let mut prompt_text = text.clone();
                if let Some(h) = &self.hooks {
                    if !h.is_empty() {
                        let out = h.run(
                            HookEvent::UserPromptSubmit,
                            None,
                            &json!({ "event": "UserPromptSubmit", "prompt": text }),
                            self.opts.cwd.as_deref(),
                        );
                        if let HookDecision::Deny(reason) = out.decision {
                            self.busy.store(false, Ordering::SeqCst);
                            (self.on_event)(Event::Notice { text: format!("Blocked by UserPromptSubmit hook: {reason}"), is_error: true });
                            (self.on_event)(Event::Result { is_error: true, text: reason, cost_usd: None, duration_ms: None, context_window: None });
                            return Ok(());
                        }
                        if !out.injected_context.is_empty() {
                            prompt_text = format!("{}\n\n{prompt_text}", out.injected_context.join("\n"));
                        }
                    }
                }
                if let Some(bus) = &self.extensions {
                    if !bus.is_empty() {
                        let ev = bus.dispatch_event("before_prompt", &json!({ "prompt": prompt_text }));
                        if let Some(reason) = ev.denied_reason {
                            self.busy.store(false, Ordering::SeqCst);
                            (self.on_event)(Event::Notice { text: format!("Blocked by extension: {reason}"), is_error: true });
                            (self.on_event)(Event::Result { is_error: true, text: reason, cost_usd: None, duration_ms: None, context_window: None });
                            return Ok(());
                        }
                        if !ev.injected_context.is_empty() {
                            prompt_text = format!("{}\n\n{prompt_text}", ev.injected_context.join("\n"));
                        }
                    }
                }
                lock(&self.messages).push(user_message(self.opts.protocol, &prompt_text, images));
                self.spawn_worker();
                Ok(())
            }
            Op::Answer { request_id, reply } => {
                if let Some(tx) = lock(&self.answers).remove(request_id) {
                    let _ = tx.send(reply.clone());
                } else {
                    // One of its subagents asked.
                    crate::subagent::route_answer(request_id, reply.clone());
                }
                Ok(())
            }
            Op::Interrupt { cancel_queued } => {
                self.cancelled.store(true, Ordering::Relaxed);
                if *cancel_queued {
                    lock(&self.steering_queue).clear();
                }
                lock(&self.answers).clear();
                Ok(())
            }
            Op::Control { request_id, request } => {
                self.handle_control(request_id, request);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn handle_control(&self, request_id: &str, request: &Value) {
        let subtype = request["subtype"].as_str().unwrap_or_default();
        match subtype {
            "mcp_status" => {
                let payload = self
                    .mcp
                    .as_ref()
                    .map(|h| h.status_payload())
                    .unwrap_or_else(|| json!({ "mcpServers": [] }));
                (self.on_event)(Event::ControlResponse {
                    request_id: request_id.to_string(),
                    error: None,
                    response: payload,
                });
            }
            "mcp_reconnect" => {
                let name = request["serverName"].as_str().unwrap_or_default();
                let res = match &self.mcp {
                    Some(h) => h.reconnect(name),
                    None => Err("No MCP servers configured.".into()),
                };
                (self.on_event)(Event::ControlResponse {
                    request_id: request_id.to_string(),
                    error: res.err(),
                    response: self.mcp.as_ref().map(|h| h.status_payload()).unwrap_or(Value::Null),
                });
            }
            "stop_task" => {
                let tid = request["task_id"].as_str().or_else(|| request["taskId"].as_str()).unwrap_or_default();
                let res = if tid.starts_with("sub-") {
                    match &self.subagents {
                        Some(m) => m.kill(tid).map(|_| Value::Null),
                        None => Err("No subagent manager active.".into()),
                    }
                } else {
                    match &self.tasks {
                        Some(t) => t.kill(tid).map(|_| Value::Null),
                        None => Err("No background tasks active.".into()),
                    }
                };
                if res.is_ok() {
                    // The panel's Tasks list follows.
                    (self.on_event)(Event::TaskStatus { task_id: tid.to_string(), status: "killed".into(), output_file: None });
                }
                let (error, response) = match res {
                    Ok(v) => (None, v),
                    Err(e) => (Some(e), Value::Null),
                };
                (self.on_event)(Event::ControlResponse { request_id: request_id.to_string(), error, response });
            }
            // A background command's output so far (the Tasks pane's Output).
            "get_task_output" => {
                let tid = request["task_id"].as_str().unwrap_or_default();
                let res = match &self.tasks {
                    Some(t) => t.status(tid),
                    None => Err("No background tasks active.".into()),
                };
                let (error, response) = match res {
                    Ok(out) => (None, json!({ "output": out })),
                    Err(e) => (Some(e), Value::Null),
                };
                (self.on_event)(Event::ControlResponse { request_id: request_id.to_string(), error, response });
            }
            "unqueue" | "dequeue" => {
                let uuid = request["uuid"].as_str().unwrap_or_default();
                let mut q = lock(&self.steering_queue);
                q.retain(|item| item.uuid.as_deref() != Some(uuid));
                (self.on_event)(Event::ControlResponse {
                    request_id: request_id.to_string(),
                    error: None,
                    response: Value::Null,
                });
            }
            "compact" => {
                self.spawn_manual_compact();
                (self.on_event)(Event::ControlResponse {
                    request_id: request_id.to_string(),
                    error: None,
                    response: Value::Null,
                });
            }
            _ => {
                (self.on_event)(Event::ControlResponse {
                    request_id: request_id.to_string(),
                    error: Some(format!("Unsupported control request `{subtype}`.")),
                    response: Value::Null,
                });
            }
        }
    }

    fn spawn_manual_compact(&self) {
        let opts = self.opts.clone();
        let msgs_ref = Arc::clone(&self.messages);
        let on_ev = Arc::clone(&self.on_event);
        std::thread::spawn(move || {
            let before = compact::estimate_messages_tokens(&lock(&msgs_ref));
            let snapshot = lock(&msgs_ref).clone();
            if snapshot.len() <= 4 {
                on_ev(Event::Notice { text: "Conversation is already compact.".into(), is_error: false });
                on_ev(Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: Some(compact::context_window_for_model(&opts.model)) });
                return;
            }
            let summary = summarize_for_compact(&opts, &snapshot);
            let compacted = compact::compact_messages_with_summary(opts.protocol, &snapshot, &summary, 4);
            let after = compact::estimate_messages_tokens(&compacted);
            *lock(&msgs_ref) = compacted;
            on_ev(Event::ContextTokens(after));
            on_ev(Event::Notice {
                text: format!("Compacted context: ~{before} → ~{after} tokens."),
                is_error: false,
            });
            on_ev(Event::Result {
                is_error: false,
                text: String::new(),
                cost_usd: None,
                duration_ms: None,
                context_window: Some(compact::context_window_for_model(&opts.model)),
            });
        });
    }

    fn spawn_worker(&self) {
        let opts = self.opts.clone();
        let msgs_ref = Arc::clone(&self.messages);
        let busy_ref = Arc::clone(&self.busy);
        let cancel_ref = Arc::clone(&self.cancelled);
        let queue_ref = Arc::clone(&self.steering_queue);
        let on_ev = Arc::clone(&self.on_event);
        let answers = Arc::clone(&self.answers);
        let mcp = self.mcp.clone();
        let hooks = self.hooks.clone();
        let subagents = self.subagents.clone();
        let swarm = self.swarm.clone();
        let extensions = self.extensions.clone();
        let generation = self.generation;
        let _ = &self.session_id;
        let ctx_win = compact::context_window_for_model(&opts.model);

        std::thread::spawn(move || {
            loop {
                on_ev(Event::Thinking);
                let turn = Turn {
                    opts: &opts,
                    messages: &msgs_ref,
                    cancelled: &cancel_ref,
                    steering_queue: &queue_ref,
                    answers: &answers,
                    on_event: &*on_ev,
                    mcp: mcp.as_deref(),
                    hooks: hooks.as_deref(),
                    subagents: subagents.as_deref(),
                    swarm: swarm.as_ref(),
                    extensions: extensions.as_deref(),
                    generation,
                    context_window: ctx_win,
                };
                match turn.run() {
                    Ok(last_reply) => {
                        let aborted = cancel_ref.load(Ordering::Relaxed);
                        if let Some(h) = &hooks {
                            if !h.is_empty() {
                                let _ = h.run(
                                    HookEvent::Stop,
                                    None,
                                    &json!({ "event": "Stop", "aborted": aborted, "reply": last_reply }),
                                    opts.cwd.as_deref(),
                                );
                            }
                        }
                        on_ev(Event::Result {
                            is_error: aborted,
                            text: if aborted { "Stopped.".into() } else { last_reply },
                            cost_usd: None,
                            duration_ms: None,
                            context_window: Some(ctx_win),
                        });
                    }
                    Err(err) => {
                        on_ev(Event::Notice { text: err.clone(), is_error: true });
                        on_ev(Event::Result {
                            is_error: true,
                            text: err,
                            cost_usd: None,
                            duration_ms: None,
                            context_window: Some(ctx_win),
                        });
                    }
                }
                // If follow-up messages arrived right as the turn finished, run
                // the next one immediately; otherwise release `busy`.
                if cancel_ref.load(Ordering::Relaxed) {
                    busy_ref.store(false, Ordering::SeqCst);
                    break;
                }
                let next = lock(&queue_ref).pop_front();
                match next {
                    Some(q) => {
                        if let Some(u) = &q.uuid {
                            on_ev(Event::CommandLifecycle { uuid: u.clone(), state: "started".into() });
                        }
                        lock(&msgs_ref).push(user_message(opts.protocol, &q.text, &q.images));
                    }
                    None => {
                        busy_ref.store(false, Ordering::SeqCst);
                        compact_between_turns(&opts, &msgs_ref, &busy_ref, &*on_ev, ctx_win);
                        break;
                    }
                }
            }
        });
    }
}

/// Past 75% of the window when a turn ends, the history is compacted right
/// away, so the next message doesn't wait for it. Kept only if
/// no new message came in meanwhile.
fn compact_between_turns(opts: &OpenAiCompatOptions, messages: &Mutex<Vec<Value>>, busy: &AtomicBool, on_ev: &(dyn Fn(Event) + Send + Sync), window: u64) {
    let snapshot = lock(messages).clone();
    let before = compact::estimate_messages_tokens(&snapshot);
    if snapshot.len() <= 8 || !compact::should_compact_in_background(before, window, 0.75) {
        return;
    }
    let compacted = compact::background_compact(opts.protocol, &mut snapshot.clone(), 6);
    let after = compact::estimate_messages_tokens(&compacted);
    {
        let mut current = lock(messages);
        if busy.load(Ordering::SeqCst) || current.len() != snapshot.len() || after >= before {
            return;
        }
        *current = compacted;
    }
    on_ev(Event::ContextTokens(after));
    on_ev(Event::Notice { text: format!("Compacted context between turns: ~{before} → ~{after} tokens."), is_error: false });
}

/// One prompt's work: the model answers, calls tools, sees their results,
/// drains mid-turn steering inputs, auto-compacts if needed, and goes on
/// until it answers without calling any tools.
struct Turn<'a> {
    opts: &'a OpenAiCompatOptions,
    messages: &'a Mutex<Vec<Value>>,
    cancelled: &'a AtomicBool,
    steering_queue: &'a Mutex<VecDeque<QueuedPrompt>>,
    answers: &'a Mutex<HashMap<String, mpsc::Sender<Reply>>>,
    on_event: &'a (dyn Fn(Event) + Send + Sync),
    mcp: Option<&'a McpHub>,
    hooks: Option<&'a HookRegistry>,
    subagents: Option<&'a SubagentManager>,
    swarm: Option<&'a Arc<SwarmBoard>>,
    extensions: Option<&'a ExtensionBus>,
    generation: u64,
    context_window: u64,
}

/// A tool call the model made, its arguments as the raw JSON text it sent.
#[derive(Debug, Clone, Default, PartialEq)]
struct ModelCall {
    id: String,
    name: String,
    arguments: String,
}

/// What one request streamed back.
#[derive(Debug, Default)]
struct Completion {
    text: String,
    calls: Vec<ModelCall>,
}

impl Turn<'_> {
    fn effective_tool_specs(&self) -> Vec<Value> {
        let mut specs = Vec::new();
        if let Some(tools) = &self.opts.tools {
            specs.extend(tools.specs.iter().cloned());
            // Built-in agent UX tools (TodoWrite / AskUserQuestion) when tools are enabled.
            for ux in host_tools::agent_ux_specs() {
                let name = ux["name"].as_str().unwrap_or_default();
                if !specs.iter().any(|s| s["name"].as_str() == Some(name)) {
                    specs.push(ux);
                }
            }
        }
        if let Some(hub) = self.mcp {
            specs.extend(hub.tool_specs());
        }
        if self.subagents.is_some() {
            specs.extend(subagent::tool_specs());
        }
        if self.swarm.is_some() {
            specs.extend(swarm::tool_specs());
        }
        if let Some(bus) = self.extensions {
            specs.extend(bus.tool_specs());
        }
        specs
    }

    fn maybe_auto_compact(&self) {
        let est = compact::estimate_messages_tokens(&lock(self.messages));
        let prune_at = (self.context_window * 60) / 100;
        let compact_at = (self.context_window * 80) / 100;
        if est >= prune_at {
            let pruned = compact::prune_old_tool_outputs(&mut lock(self.messages), 6, 2_048);
            if pruned > 0 {
                let after = compact::estimate_messages_tokens(&lock(self.messages));
                (self.on_event)(Event::Notice {
                    text: format!("Pruned {pruned} older tool output(s) to keep context lean (~{after} tokens)."),
                    is_error: false,
                });
            }
        }
        let est_after = compact::estimate_messages_tokens(&lock(self.messages));
        if est_after >= compact_at {
            let snapshot = lock(self.messages).clone();
            if snapshot.len() > 6 {
                if let Some(h) = self.hooks {
                    if !h.is_empty() {
                        let out = h.run(HookEvent::PreCompact, None, &json!({ "event": "PreCompact", "tokens": est_after }), self.opts.cwd.as_deref());
                        if matches!(out.decision, HookDecision::Deny(_)) {
                            return;
                        }
                    }
                }
                let summary = self
                    .extensions
                    .and_then(|b| b.try_custom_compact(&snapshot))
                    .unwrap_or_else(|| summarize_for_compact(self.opts, &snapshot));
                let compacted = compact::compact_messages_with_summary(self.opts.protocol, &snapshot, &summary, 6);
                let new_est = compact::estimate_messages_tokens(&compacted);
                *lock(self.messages) = compacted;
                (self.on_event)(Event::ContextTokens(new_est));
                (self.on_event)(Event::Notice {
                    text: format!("Auto-compacted context (~{est_after} → ~{new_est} tokens)."),
                    is_error: false,
                });
            }
        }
    }

    /// The model's last words.
    fn run(&self) -> Result<String, String> {
        let mut last = String::new();
        let all_specs = self.effective_tool_specs();
        for round in 0.. {
            if round == MAX_TOOL_ROUNDS {
                (self.on_event)(Event::Notice { text: format!("Stopped after {MAX_TOOL_ROUNDS} rounds of tool calls in one turn."), is_error: true });
                break;
            }
            self.maybe_auto_compact();
            let history = lock(self.messages).clone();
            let mut done = stream_completion_with_retry(self.opts, &all_specs, &history, self.cancelled, self.on_event)?;
            for (i, c) in done.calls.iter_mut().enumerate() {
                if c.id.is_empty() {
                    c.id = format!("call_{}_{round}_{i}", self.generation);
                }
            }
            if !done.text.is_empty() {
                (self.on_event)(Event::Text(done.text.clone()));
            }
            if !done.text.is_empty() || !done.calls.is_empty() {
                lock(self.messages).push(assistant_message(self.opts.protocol, &done.text, &done.calls));
            }
            last = done.text;
            if done.calls.is_empty() || self.cancelled.load(Ordering::Relaxed) {
                break;
            }

            let results = self.run_call_batch(&done.calls);
            lock(self.messages).extend(tool_results_messages(self.opts.protocol, &results));

            // Mid-turn steering: inject any queued user steering
            // notes right after tool results before the next model call!
            let steered: Vec<QueuedPrompt> = {
                let mut q = lock(self.steering_queue);
                q.drain(..).collect()
            };
            for q in steered {
                if let Some(u) = &q.uuid {
                    (self.on_event)(Event::CommandLifecycle { uuid: u.clone(), state: "started".into() });
                }
                lock(self.messages).push(user_message(self.opts.protocol, &q.text, &q.images));
            }

            if self.cancelled.load(Ordering::Relaxed) {
                break;
            }
            (self.on_event)(Event::Thinking);
        }
        Ok(last)
    }

    /// Runs a batch of tool calls: read-only, non-asking batches execute in
    /// parallel via `std::thread::scope`; mutating or approval-
    /// gated calls run sequentially in order.
    fn run_call_batch(&self, calls: &[ModelCall]) -> Vec<(String, String, bool)> {
        let can_parallel = calls.len() > 1
            && calls.iter().all(|c| {
                host_tools::is_read_only_tool(&c.name)
                    && self
                        .opts
                        .tools
                        .as_ref()
                        .is_some_and(|t| {
                            let parsed: Value = serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                            (t.permission)(&c.name, &parsed).is_none()
                        })
            });
        if can_parallel {
            return std::thread::scope(|scope| {
                let handles: Vec<_> = calls
                    .iter()
                    .map(|call| {
                        scope.spawn(move || {
                            if self.cancelled.load(Ordering::Relaxed) {
                                return (call.id.clone(), "Stopped before this ran.".to_string(), true);
                            }
                            let (output, is_error) = self.run_call(call);
                            (call.id.clone(), output, is_error)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| (String::new(), "Tool thread panicked.".into(), true)))
                    .collect()
            });
        }
        let mut results = Vec::with_capacity(calls.len());
        for call in calls {
            if self.cancelled.load(Ordering::Relaxed) {
                results.push((call.id.clone(), "Stopped before this ran.".to_string(), true));
                continue;
            }
            let (output, is_error) = self.run_call(call);
            results.push((call.id.clone(), output, is_error));
        }
        results
    }

    /// Asks for `call` when it needs asking, then runs it.
    fn run_call(&self, call: &ModelCall) -> (String, bool) {
        let on_event = self.on_event;
        let mut args: Value = if call.arguments.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&call.arguments) {
                Ok(v) => v,
                Err(e) => {
                    on_event(Event::ToolUse { id: call.id.clone(), name: call.name.clone(), input: json!({ "raw": call.arguments }) });
                    let msg = format!("The arguments weren't valid JSON ({e}); call {} again.", call.name);
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
            }
        };
        // PreToolUse lifecycle hook: can block or rewrite input.
        if let Some(h) = self.hooks {
            if !h.is_empty() {
                let out = h.run(
                    HookEvent::PreToolUse,
                    Some(&call.name),
                    &hooks::tool_payload(HookEvent::PreToolUse, &call.name, &args, None, self.opts.cwd.as_deref()),
                    self.opts.cwd.as_deref(),
                );
                if let HookDecision::Deny(reason) = out.decision {
                    on_event(Event::ToolUse { id: call.id.clone(), name: call.name.clone(), input: args });
                    let msg = format!("Blocked by PreToolUse hook: {reason}");
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
                if let Some(updated) = out.modified_input {
                    args = updated;
                }
            }
        }
        on_event(Event::ToolUse { id: call.id.clone(), name: call.name.clone(), input: args.clone() });

        // Built-in TodoWrite tool.
        if call.name == TODO_TOOL {
            let list = todos(&args);
            let n = list.len();
            on_event(Event::Todos(list));
            let out = format!("Updated task list ({n} item(s)).");
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: out.clone(), is_error: false });
            return (out, false);
        }

        // The host keeps the link from the ToolUse event.
        if call.name == LINK_TOOL {
            let (out, is_error) = match args["url"].as_str().filter(|u| u.starts_with("http")) {
                Some(url) => (format!("Linked this conversation to {url}."), false),
                None => ("`url` must be the issue's or pull request's web address.".to_string(), true),
            };
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: out.clone(), is_error });
            return (out, is_error);
        }

        // The host moves it from the ToolUse event.
        if call.name == GROUP_TOOL {
            let out = host_tools::group_tool_answer(&args);
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: out.clone(), is_error: false });
            return (out, false);
        }

        // A secret from the user: only its file's path comes back.
        if call.name == SECRET_TOOL {
            let (out, is_error) = match self.ask(SECRET_TOOL, args.clone()) {
                Some(Reply::Allow { input }) | Some(Reply::AllowAlways { input, .. }) => match input["value"].as_str().filter(|v| !v.is_empty()) {
                    Some(value) => match store_secret(args["name"].as_str().unwrap_or("secret"), value) {
                        Ok(path) => (
                            format!("The user gave {}. It is in {} (only this user can read it). Use it as \"$(cat '{}')\"; never print or echo it, and don't copy it into files.", args["name"].as_str().unwrap_or("the secret"), path.display(), path.display()),
                            false,
                        ),
                        Err(e) => (format!("Couldn't keep the secret: {e}"), true),
                    },
                    None => ("The user gave nothing.".to_string(), true),
                },
                Some(Reply::Deny { message }) => (if message.trim().is_empty() { "The user declined to give it.".to_string() } else { format!("User declined: {message}") }, true),
                None => ("Stopped while waiting for the secret.".to_string(), true),
            };
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: out.clone(), is_error });
            return (out, is_error);
        }

        // Built-in AskUserQuestion tool.
        if call.name == ASK_TOOL {
            match self.ask(ASK_TOOL, args.clone()) {
                Some(Reply::Allow { input }) | Some(Reply::AllowAlways { input, .. }) => {
                    let out = input.get("answers").map(Value::to_string).unwrap_or_else(|| input.to_string());
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: out.clone(), is_error: false });
                    return (out, false);
                }
                Some(Reply::Deny { message }) => {
                    let msg = if message.trim().is_empty() { "User dismissed the question.".to_string() } else { format!("User declined: {message}") };
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
                None => {
                    let msg = "Stopped while waiting for an answer.".to_string();
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
            }
        }

        // Cross-engine subagent delegation tools.
        if subagent::is_subagent_tool(&call.name) {
            let res = match self.subagents {
                None => Err("Subagent delegation is not enabled in this session.".into()),
                Some(mgr) => match call.name.as_str() {
                    "invoke_subagent" => {
                        let role = args["role"].as_str().unwrap_or("Worker").to_string();
                        let prompt = args["prompt"].as_str().unwrap_or_default().to_string();
                        if prompt.trim().is_empty() {
                            Err("`prompt` is required.".into())
                        } else {
                            mgr.invoke(SubagentSpec {
                                role,
                                prompt,
                                engine: args["engine"].as_str().map(str::to_string),
                                model: args["model"].as_str().map(str::to_string),
                                workspace_mode: args["workspace_mode"].as_str().map(WorkspaceMode::from_str_name).unwrap_or_default(),
                                read_only: args["read_only"].as_bool().unwrap_or(false),
                                wait: args["wait"].as_bool().unwrap_or(true),
                            })
                        }
                    }
                    "list_subagents" => match args["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(id) => mgr.get_output(id),
                        None => Ok(mgr.list()),
                    },
                    "kill_subagent" => mgr.kill(args["id"].as_str().unwrap_or_default()),
                    _ => Err("Unknown subagent tool.".into()),
                },
            };
            let (output, is_error) = match res {
                Ok(o) => (o, false),
                Err(e) => (e, true),
            };
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: output.clone(), is_error });
            return (output, is_error);
        }

        // Cross-engine Swarm board tools.
        if swarm::is_swarm_tool(&call.name) {
            let res = match self.swarm {
                None => Err("Swarm mode is not active in this session. Start with /swarm <goal>.".into()),
                Some(board) => match call.name.as_str() {
                    "swarm_add" => {
                        let name = args["name"].as_str().unwrap_or_default();
                        let brief = args["brief"].as_str().unwrap_or_default();
                        let eng = args["engine"].as_str().unwrap_or(&self.opts.provider_id);
                        let mdl = args["model"].as_str().unwrap_or(&self.opts.model);
                        let mode = args["workspace"].as_str().map(WorkspaceMode::from_str_name).unwrap_or(WorkspaceMode::Worktree);
                        board
                            .add_worker(name, eng, mdl, brief, mode)
                            .map(|m| format!("Added swarm worker @{} ({} · {}, status: {}).", m.name, m.engine, m.model, m.status.as_str()))
                    }
                    "swarm_post" => {
                        let msg = args["message"].as_str().unwrap_or_default();
                        let to = args["to"].as_str().map(str::trim).filter(|s| !s.is_empty());
                        let posted = board.post("coordinator", to, msg);
                        Ok(format!("Posted message #{} on swarm board.", posted.seq))
                    }
                    "swarm_status" => Ok(board.status_summary()),
                    "swarm_switch_model" => board.switch_model(args["name"].as_str().unwrap_or_default(), args["model"].as_str().unwrap_or_default()),
                    "swarm_kill" => board.kill_worker(args["name"].as_str().unwrap_or_default()),
                    _ => Err("Unknown swarm tool.".into()),
                },
            };
            let (output, is_error) = match res {
                Ok(o) => (o, false),
                Err(e) => (e, true),
            };
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: output.clone(), is_error });
            return (output, is_error);
        }

        // Extension middleware `before_tool` + custom tool dispatch.
        if let Some(bus) = self.extensions {
            if !bus.is_empty() {
                let ev = bus.dispatch_event("before_tool", &json!({ "name": call.name, "arguments": args }));
                if let Some(reason) = ev.denied_reason {
                    let msg = format!("Blocked by extension: {reason}");
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
                if let Some(modified) = ev.modified {
                    args = modified;
                }
                if bus.is_extension_tool(&call.name) {
                    let cwd = self.opts.cwd.clone().unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
                    let (output, is_error) = match bus.call_tool(&call.name, &args, &cwd) {
                        Ok(o) => (o, false),
                        Err(e) => (e, true),
                    };
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: output.clone(), is_error });
                    return (output, is_error);
                }
            }
        }

        // Native MCP tool routing.
        if let Some(hub) = self.mcp {
            if hub.is_mcp_tool(&call.name) {
                if self.opts.asks_mcp {
                    match self.ask(&call.name, args.clone()) {
                        Some(Reply::Allow { .. }) | Some(Reply::AllowAlways { .. }) => {}
                        Some(Reply::Deny { message }) => {
                            let msg = if message.trim().is_empty() { "The person didn't allow this MCP tool.".to_string() } else { format!("Denied: {message}") };
                            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                            return (msg, true);
                        }
                        None => {
                            let msg = "Stopped while waiting for approval.".to_string();
                            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                            return (msg, true);
                        }
                    }
                }
                let (output, is_error) = match hub.call(&call.name, &args) {
                    Ok(out) => (out, false),
                    Err(e) => (e, true),
                };
                on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: output.clone(), is_error });
                return (output, is_error);
            }
        }

        let Some(tools) = self.opts.tools.as_ref() else {
            let msg = format!("No tool `{}` here.", call.name);
            on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
            return (msg, true);
        };
        if let Some((ask_name, ask_input)) = (tools.permission)(&call.name, &args) {
            match self.ask(&ask_name, ask_input) {
                Some(Reply::Allow { input }) | Some(Reply::AllowAlways { input, .. }) => {
                    // A command edited on its card runs as edited.
                    if ask_name == "Bash" {
                        if let Some(cmd) = input["command"].as_str() {
                            args["command"] = json!(cmd);
                        }
                    }
                }
                Some(Reply::Deny { message }) => {
                    let msg = if message.trim().is_empty() { "The person didn't allow this.".to_string() } else { format!("The person didn't allow this: {message}") };
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
                None => {
                    let msg = "Stopped while waiting for approval.".to_string();
                    on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: msg.clone(), is_error: true });
                    return (msg, true);
                }
            }
        }
        let (mut output, is_error) = match (tools.call)(&call.name, &args, self.cancelled) {
            Ok(out) => (out, false),
            Err(e) => (e, true),
        };
        if let Some(h) = self.hooks {
            if !h.is_empty() {
                let post = h.run(
                    HookEvent::PostToolUse,
                    Some(&call.name),
                    &hooks::tool_payload(HookEvent::PostToolUse, &call.name, &args, Some(&output), self.opts.cwd.as_deref()),
                    self.opts.cwd.as_deref(),
                );
                if !post.injected_context.is_empty() {
                    output.push_str("\n\n");
                    output.push_str(&post.injected_context.join("\n"));
                }
            }
        }
        on_event(Event::ToolResult { tool_use_id: call.id.clone(), output: output.clone(), is_error });
        (output, is_error)
    }

    /// The person's answer to a permission request, None when the turn stops first.
    fn ask(&self, tool_name: &str, input: Value) -> Option<Reply> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request_id = format!("api-{}-{}", self.generation, NEXT.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = mpsc::channel();
        lock(self.answers).insert(request_id.clone(), tx);
        (self.on_event)(Event::PermissionRequest { request_id: request_id.clone(), tool_name: tool_name.to_string(), input, suggestions: Value::Null });
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(reply) => return Some(reply),
                Err(mpsc::RecvTimeoutError::Timeout) if !self.cancelled.load(Ordering::Relaxed) => {}
                _ => {
                    lock(self.answers).remove(&request_id);
                    (self.on_event)(Event::PermissionCancelled { request_id });
                    return None;
                }
            }
        }
    }
}

/// Writes a secret the user gave to a file only they can read, in a
/// folder of this run's own; its path.
pub fn store_secret(name: &str, value: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!("korupsi-secrets-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let slug: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).take(40).collect();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let path = dir.join(format!("{}-{stamp}", slug.trim_matches('-')));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    opts.open(&path)?.write_all(value.as_bytes())?;
    Ok(path)
}

fn summarize_for_compact(opts: &OpenAiCompatOptions, messages: &[Value]) -> String {
    let prompt = compact::compaction_prompt(messages);
    if opts.protocol == ApiProtocol::OpenAi {
        if let Ok(summary) = complete(
            &opts.base_url,
            opts.api_key.as_deref(),
            &opts.model,
            "You produce concise, accurate technical handoff summaries.",
            &prompt,
            800,
            20_000,
        ) {
            if !summary.trim().is_empty() {
                return summary;
            }
        }
    }
    compact::extractive_summary(messages)
}

/// The model's reply as history: its words and the calls it made.
fn assistant_message(protocol: ApiProtocol, text: &str, calls: &[ModelCall]) -> Value {
    match protocol {
        ApiProtocol::OpenAi => {
            let mut m = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) } });
            if !calls.is_empty() {
                m["tool_calls"] = calls
                    .iter()
                    .map(|c| json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": if c.arguments.trim().is_empty() { "{}" } else { c.arguments.as_str() } } }))
                    .collect();
            }
            m
        }
        ApiProtocol::Anthropic => {
            if calls.is_empty() {
                return json!({ "role": "assistant", "content": text });
            }
            let mut blocks = Vec::new();
            if !text.is_empty() {
                blocks.push(json!({ "type": "text", "text": text }));
            }
            for c in calls {
                let input: Value = serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                blocks.push(json!({ "type": "tool_use", "id": c.id, "name": c.name, "input": input }));
            }
            json!({ "role": "assistant", "content": blocks })
        }
    }
}

/// The calls' outputs as history: `(call id, output, is_error)`.
fn tool_results_messages(protocol: ApiProtocol, results: &[(String, String, bool)]) -> Vec<Value> {
    match protocol {
        ApiProtocol::OpenAi => results.iter().map(|(id, out, _)| json!({ "role": "tool", "tool_call_id": id, "content": out })).collect(),
        ApiProtocol::Anthropic => vec![json!({
            "role": "user",
            "content": results.iter().map(|(id, out, err)| json!({ "type": "tool_result", "tool_use_id": id, "content": out, "is_error": err })).collect::<Vec<_>>()
        })],
    }
}

/// Tags the most recent user message in an Anthropic history with
/// `cache_control: {"type": "ephemeral"}` so multi-round tool loops get high
/// prompt cache hit rates.
fn apply_anthropic_cache_breakpoints(history: &[Value]) -> Vec<Value> {
    let mut out = history.to_vec();
    if let Some(last_user) = out.iter_mut().rev().find(|m| m["role"].as_str() == Some("user")) {
        if let Some(text) = last_user["content"].as_str().map(str::to_string) {
            last_user["content"] = json!([{ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } }]);
        } else if let Some(arr) = last_user["content"].as_array_mut() {
            if let Some(last_block) = arr.last_mut() {
                last_block["cache_control"] = json!({ "type": "ephemeral" });
            }
        }
    }
    out
}

#[derive(Debug)]
struct HttpFailure {
    status: u16,
    retry_after_secs: Option<u64>,
    message: String,
}

impl HttpFailure {
    fn is_retryable(&self) -> bool {
        matches!(self.status, 429 | 500 | 502 | 503 | 529)
    }
}

fn stream_completion_with_retry(
    opts: &OpenAiCompatOptions,
    tool_specs: &[Value],
    history: &[Value],
    cancelled: &AtomicBool,
    on_event: &(dyn Fn(Event) + Send + Sync),
) -> Result<Completion, String> {
    for attempt in 0..=MAX_HTTP_RETRIES {
        match stream_completion(opts, tool_specs, history, cancelled, on_event) {
            Ok(done) => return Ok(done),
            Err(err) => {
                if attempt == MAX_HTTP_RETRIES || !err.is_retryable() || cancelled.load(Ordering::Relaxed) {
                    return Err(err.message);
                }
                let backoff = err.retry_after_secs.unwrap_or(1u64 << attempt).clamp(1, 30);
                on_event(Event::Notice {
                    text: format!("Transient API error (HTTP {}), retrying in {backoff}s… ({}/{MAX_HTTP_RETRIES})", err.status, attempt + 1),
                    is_error: false,
                });
                let steps = backoff * 10;
                for _ in 0..steps {
                    if cancelled.load(Ordering::Relaxed) {
                        return Err("Stopped.".into());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    Err("API request failed after retries.".into())
}

fn stream_completion(
    opts: &OpenAiCompatOptions,
    tool_specs: &[Value],
    history: &[Value],
    cancelled: &AtomicBool,
    on_event: &(dyn Fn(Event) + Send + Sync),
) -> Result<Completion, HttpFailure> {
    let base = opts.base_url.trim_end_matches('/');
    let (url, body, headers) = match opts.protocol {
        ApiProtocol::OpenAi => {
            let mut msgs = Vec::with_capacity(history.len() + 1);
            if let Some(sys) = opts.system_prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                msgs.push(json!({ "role": "system", "content": sys }));
            }
            msgs.extend_from_slice(history);
            let mut payload = json!({
                "model": opts.model,
                "messages": msgs,
                "stream": true,
                "stream_options": { "include_usage": true },
            });
            if let Some(t) = opts.temperature {
                payload["temperature"] = json!(t);
            }
            if let Some(n) = opts.max_tokens {
                payload["max_tokens"] = json!(n);
            }
            if !tool_specs.is_empty() {
                payload["tools"] = tool_specs.iter().map(|t| json!({ "type": "function", "function": t })).collect();
            }
            let mut hdrs = vec![("Content-Type".to_string(), "application/json".to_string())];
            if let Some(k) = opts.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                hdrs.push(("Authorization".to_string(), format!("Bearer {k}")));
            }
            (format!("{base}/chat/completions"), payload.to_string(), hdrs)
        }
        ApiProtocol::Anthropic => {
            let cached_history = apply_anthropic_cache_breakpoints(history);
            let mut payload = json!({
                "model": opts.model,
                "max_tokens": opts.max_tokens.unwrap_or(8192),
                "messages": cached_history,
                "stream": true,
            });
            if let Some(t) = opts.temperature {
                payload["temperature"] = json!(t);
            }
            if let Some(sys) = opts.system_prompt.as_deref().filter(|s| !s.trim().is_empty()) {
                payload["system"] = json!([{
                    "type": "text",
                    "text": sys,
                    "cache_control": { "type": "ephemeral" }
                }]);
            }
            if !tool_specs.is_empty() {
                let mut tools_arr: Vec<Value> = tool_specs
                    .iter()
                    .map(|t| json!({ "name": t["name"], "description": t["description"], "input_schema": t["parameters"] }))
                    .collect();
                if let Some(last_tool) = tools_arr.last_mut() {
                    last_tool["cache_control"] = json!({ "type": "ephemeral" });
                }
                payload["tools"] = Value::Array(tools_arr);
            }
            let mut hdrs = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                ("anthropic-version".to_string(), "2023-06-01".to_string()),
            ];
            if let Some(k) = opts.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                hdrs.push(("x-api-key".to_string(), k.to_string()));
            }
            (format!("{base}/messages"), payload.to_string(), hdrs)
        }
    };

    let mut full_text = String::new();
    let mut calls: Vec<(u64, ModelCall)> = Vec::new();
    let mut input_toks = 0u64;
    let mut output_toks = 0u64;
    let mut cache_read_toks = 0u64;
    let mut cache_create_toks = 0u64;
    let model_name = opts.model.clone();

    let mut handle_sse_data = |data: &str| -> Result<bool, String> {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return Ok(true);
        }
        if trimmed == "[DONE]" {
            return Ok(false);
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return Ok(true);
        };
        if let Some(err_msg) = v["error"]["message"].as_str() {
            return Err(err_msg.to_string());
        }
        match opts.protocol {
            ApiProtocol::OpenAi => {
                let delta = &v["choices"][0]["delta"];
                if let Some(th) = delta["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
                    on_event(Event::ThinkingText(th.to_string()));
                }
                if let Some(txt) = delta["content"].as_str().filter(|s| !s.is_empty()) {
                    full_text.push_str(txt);
                    on_event(Event::TextDelta(txt.to_string()));
                }
                for (n, tc) in delta["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    let index = tc["index"].as_u64().unwrap_or(n as u64);
                    let pos = match calls.iter().position(|(i, _)| *i == index) {
                        Some(p) => p,
                        None => {
                            calls.push((index, ModelCall::default()));
                            calls.len() - 1
                        }
                    };
                    let c = &mut calls[pos].1;
                    if let Some(id) = tc["id"].as_str().filter(|s| !s.is_empty()) {
                        c.id = id.to_string();
                    }
                    if let Some(name) = tc["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                        c.name.push_str(name);
                    }
                    match &tc["function"]["arguments"] {
                        Value::String(part) => c.arguments.push_str(part),
                        Value::Null => {}
                        whole => c.arguments = whole.to_string(),
                    }
                }
                if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                    input_toks = u["prompt_tokens"].as_u64().unwrap_or(input_toks);
                    output_toks = u["completion_tokens"].as_u64().unwrap_or(output_toks);
                    let cached = u["prompt_tokens_details"]["cached_tokens"]
                        .as_u64()
                        .or_else(|| u["prompt_cache_hit_tokens"].as_u64())
                        .unwrap_or(0);
                    if cached > 0 {
                        cache_read_toks = cached;
                    }
                }
            }
            ApiProtocol::Anthropic => {
                match v["type"].as_str().unwrap_or_default() {
                    "content_block_start" if v["content_block"]["type"].as_str() == Some("tool_use") => {
                        let b = &v["content_block"];
                        let call = ModelCall { id: b["id"].as_str().unwrap_or_default().into(), name: b["name"].as_str().unwrap_or_default().into(), arguments: String::new() };
                        calls.push((v["index"].as_u64().unwrap_or(calls.len() as u64), call));
                    }
                    "content_block_delta" => {
                        let d = &v["delta"];
                        if d["type"].as_str() == Some("input_json_delta") {
                            let index = v["index"].as_u64();
                            if let Some((_, c)) = calls.iter_mut().rev().find(|(i, _)| Some(*i) == index) {
                                c.arguments.push_str(d["partial_json"].as_str().unwrap_or_default());
                            }
                        } else if d["type"].as_str() == Some("thinking_delta") {
                            if let Some(th) = d["thinking"].as_str().filter(|s| !s.is_empty()) {
                                on_event(Event::ThinkingText(th.to_string()));
                            }
                        } else if let Some(txt) = d["text"].as_str().filter(|s| !s.is_empty()) {
                            full_text.push_str(txt);
                            on_event(Event::TextDelta(txt.to_string()));
                        }
                    }
                    "message_start" => {
                        let u = &v["message"]["usage"];
                        input_toks = u["input_tokens"].as_u64().unwrap_or(input_toks);
                        cache_read_toks = u["cache_read_input_tokens"].as_u64().unwrap_or(cache_read_toks);
                        cache_create_toks = u["cache_creation_input_tokens"].as_u64().unwrap_or(cache_create_toks);
                    }
                    "message_delta" => {
                        output_toks = v["usage"]["output_tokens"].as_u64().unwrap_or(output_toks);
                    }
                    "message_stop" => return Ok(false),
                    _ => {}
                }
            }
        }
        Ok(true)
    };

    if let Some(rest) = url.strip_prefix("http://") {
        stream_http_plain(rest, &headers, &body, &mut handle_sse_data)?;
    } else {
        stream_https_curl(&url, &headers, &body, cancelled, &mut handle_sse_data)?;
    }

    if input_toks > 0 || output_toks > 0 || cache_read_toks > 0 {
        on_event(Event::ContextTokens(input_toks + cache_read_toks + cache_create_toks + output_toks));
        on_event(Event::AssistantUsage(ModelUsageStats {
            model: model_name,
            input_tokens: input_toks,
            output_tokens: output_toks,
            cache_read_tokens: cache_read_toks,
            cache_creation_tokens: cache_create_toks,
            ..ModelUsageStats::default()
        }));
    }
    Ok(Completion { text: full_text, calls: calls.into_iter().map(|(_, c)| c).filter(|c| !c.name.is_empty()).collect() })
}

fn stream_http_plain(
    without_scheme: &str,
    headers: &[(String, String)],
    body: &str,
    on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<(), HttpFailure> {
    let (host_port, path) = match without_scheme.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (without_scheme, "/".to_string()),
    };
    let addr = if host_port.contains(':') { host_port.to_string() } else { format!("{host_port}:80") };
    let mut stream = TcpStream::connect(&addr).map_err(|e| HttpFailure {
        status: 0,
        retry_after_secs: None,
        message: format!("Connection to {addr} failed: {e}"),
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));

    let mut req = format!("POST {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
    stream.write_all(body.as_bytes()).map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
    stream.flush().map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);

    let mut retry_after: Option<u64> = None;
    loop {
        let mut hdr = String::new();
        let n = reader.read_line(&mut hdr).map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
        if n == 0 || hdr == "\r\n" || hdr == "\n" {
            break;
        }
        if let Some((k, v)) = hdr.split_once(':') {
            if k.trim().eq_ignore_ascii_case("retry-after") {
                retry_after = v.trim().parse::<u64>().ok();
            }
        }
    }

    if !(200..300).contains(&status_code) {
        let mut err_body = String::new();
        let _ = reader.take(4096).read_to_string(&mut err_body);
        return Err(HttpFailure {
            status: status_code,
            retry_after_secs: retry_after,
            message: format!("HTTP {status_code}: {}", err_body.trim()),
        });
    }

    for line in reader.lines() {
        let line = line.map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
        if let Some(data) = line.strip_prefix("data:") {
            if !on_data(data).map_err(|m| HttpFailure { status: 0, retry_after_secs: None, message: m })? {
                break;
            }
        }
    }
    Ok(())
}

fn stream_https_curl(
    url: &str,
    headers: &[(String, String)],
    body: &str,
    cancelled: &AtomicBool,
    on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
) -> Result<(), HttpFailure> {
    let seq = GENERATION.fetch_add(1, Ordering::Relaxed);
    let body_file = std::env::temp_dir().join(format!("kbot-req-{}-{seq}.json", std::process::id()));
    let hdr_file = std::env::temp_dir().join(format!("kbot-hdr-{}-{seq}.txt", std::process::id()));
    std::fs::write(&body_file, body.as_bytes()).map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&body_file, std::fs::Permissions::from_mode(0o600));
    }

    let mut child = Command::new("curl")
        .args([
            "-sS",
            "-N",
            "--http2",
            "--fail-with-body",
            "--max-time",
            "300",
            "-D",
            &hdr_file.to_string_lossy(),
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_file(&body_file);
            HttpFailure { status: 0, retry_after_secs: None, message: format!("Failed to launch curl: {e}") }
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "url = \"{}\"", url.replace('"', "\\\""));
        let _ = writeln!(stdin, "request = \"POST\"");
        let _ = writeln!(stdin, "data-binary = \"@{}\"", body_file.display());
        for (k, v) in headers {
            let clean = format!("{k}: {v}").replace('\\', "\\\\").replace('"', "\\\"");
            let _ = writeln!(stdin, "header = \"{clean}\"");
        }
    }

    let stdout = child.stdout.take().ok_or_else(|| HttpFailure { status: 0, retry_after_secs: None, message: "no curl stdout".into() })?;
    let mut non_sse_buf = String::new();
    let mut loop_err: Option<String> = None;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if cancelled.load(Ordering::Relaxed) {
            let _ = child.kill();
            break;
        }
        if let Some(data) = line.strip_prefix("data:") {
            match on_data(data) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    loop_err = Some(e);
                    let _ = child.kill();
                    break;
                }
            }
        } else if non_sse_buf.len() < 4096 {
            non_sse_buf.push_str(&line);
        }
    }
    let status = child.wait().map_err(|e| HttpFailure { status: 0, retry_after_secs: None, message: e.to_string() })?;
    let hdr_text = std::fs::read_to_string(&hdr_file).unwrap_or_default();
    let _ = std::fs::remove_file(&body_file);
    let _ = std::fs::remove_file(&hdr_file);
    if let Some(e) = loop_err {
        return Err(HttpFailure { status: 0, retry_after_secs: None, message: e });
    }
    if !status.success() && !cancelled.load(Ordering::Relaxed) {
        let (http_status, retry_after) = parse_response_headers(&hdr_text);
        let msg = if non_sse_buf.trim().is_empty() {
            format!("API request failed (HTTP {http_status}, {status})")
        } else {
            format!("API error (HTTP {http_status}): {}", non_sse_buf.trim())
        };
        return Err(HttpFailure { status: http_status, retry_after_secs: retry_after, message: msg });
    }
    Ok(())
}

fn parse_response_headers(raw: &str) -> (u16, Option<u64>) {
    let mut status = 0u16;
    let mut retry_after = None;
    for line in raw.lines() {
        if line.starts_with("HTTP/") {
            if let Some(code) = line.split_whitespace().nth(1).and_then(|s| s.parse::<u16>().ok()) {
                status = code;
            }
        } else if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("retry-after") {
                retry_after = v.trim().parse::<u64>().ok();
            }
        }
    }
    (status, retry_after)
}

/// Fast single-shot decision call (e.g. the <500ms group auto-router).
pub fn fast_decide(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    timeout_ms: u64,
) -> Result<String, String> {
    complete(base_url, api_key, model, system_prompt, user_prompt, 64, timeout_ms)
}

/// One non-streamed chat completion of at most `max_tokens`, at temperature 0.
pub fn complete(
    base_url: &str,
    api_key: Option<&str>,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    max_tokens: u32,
    timeout_ms: u64,
) -> Result<String, String> {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let payload = json!({
        "model": model,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "stream": false,
        "messages": [
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": user_prompt }
        ]
    })
    .to_string();

    if let Some(rest) = url.strip_prefix("http://") {
        let (host_port, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
        let addr = if host_port.contains(':') { host_port.to_string() } else { format!("{host_port}:80") };
        let mut stream = TcpStream::connect(&addr).map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(100))));
        let auth = api_key.filter(|k| !k.is_empty()).map(|k| format!("Authorization: Bearer {k}\r\n")).unwrap_or_default();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
        let body = raw.split_once("\r\n\r\n").map_or(raw.as_str(), |(_, b)| b);
        let v: Value = serde_json::from_str(body.trim()).map_err(|e| e.to_string())?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .ok_or_else(|| "Empty decider response".into())
    } else {
        let secs = format!("{:.2}", (timeout_ms.max(200) as f64) / 1000.0);
        let mut child = Command::new("curl")
            .args(["-fsSL", "--max-time", &secs, "--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "url = \"{}\"", url.replace('"', "\\\""));
            let _ = writeln!(stdin, "request = \"POST\"");
            let _ = writeln!(stdin, "header = \"Content-Type: application/json\"");
            if let Some(k) = api_key.filter(|k| !k.is_empty()) {
                let _ = writeln!(stdin, "header = \"Authorization: Bearer {}\"", k.replace('"', ""));
            }
            let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
            let _ = writeln!(stdin, "data = \"{escaped}\"");
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err("Decider request timed out or failed.".into());
        }
        let v: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        v["choices"][0]["message"]["content"]
            .as_str()
            .map(|s| s.trim().to_string())
            .ok_or_else(|| "Empty decider response".into())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_secret_lands_in_a_private_file() {
        let path = super::store_secret("Stripe API key!", "sk_test_123").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sk_test_123");
        assert!(path.file_name().unwrap().to_string_lossy().starts_with("stripe-api-key"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(path).ok();
    }

    use std::net::TcpListener;

    use super::*;

    #[test]
    fn streams_sse_chunks_and_usage_from_mock_ollama_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let sse = concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking...\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"from Ollama!\"}}],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\n",
                    "data: [DONE]\n\n"
                );
                let _ = sock.write_all(sse.as_bytes());
            }
        });

        let events = Arc::new(Mutex::new(Vec::new()));
        let ev_clone = Arc::clone(&events);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let engine = OpenAiCompatEngine::start(
            OpenAiCompatOptions {
                provider_id: "ollama".into(),
                base_url: format!("http://127.0.0.1:{port}/v1"),
                protocol: ApiProtocol::OpenAi,
                model: "qwen2.5-coder:7b".into(),
                system_prompt: Some("Reply briefly.".into()),
                ..OpenAiCompatOptions::default()
            },
            move |ev| {
                let finished = matches!(ev, Event::Result { .. });
                lock(&ev_clone).push(ev);
                if finished {
                    let _ = done_tx.send(());
                }
            },
        )
        .unwrap();

        engine.send(&Op::prompt("Hi", &[])).unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let captured = lock(&events);
        assert!(captured.iter().any(|e| matches!(e, Event::ThinkingText(t) if t == "checking...")));
        assert!(captured.iter().any(|e| matches!(e, Event::Text(t) if t == "Hello from Ollama!")));
        assert!(captured.iter().any(|e| matches!(e, Event::AssistantUsage(u) if u.cache_read_tokens == 3)));
    }

    /// Serves one SSE answer per request, in order, and keeps each request's body.
    fn scripted_server(answers: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((sock, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                lock(&seen).push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                let mut sock = sock;
                let _ = sock.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{answer}").as_bytes());
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), bodies)
    }

    fn sse(events: &[Value]) -> String {
        events.iter().map(|e| format!("data: {e}\n\n")).collect::<String>() + "data: [DONE]\n\n"
    }

    /// Two tools: `shout` runs unasked; `danger` is asked as `Bash`.
    fn test_tools() -> ApiTools {
        ApiTools {
            specs: vec![
                json!({ "name": "shout", "description": "Upper-cases text.", "parameters": { "type": "object", "properties": { "text": { "type": "string" } } } }),
                json!({ "name": "danger", "description": "Runs a command.", "parameters": { "type": "object", "properties": { "command": { "type": "string" } } } }),
            ],
            call: Arc::new(|name, args, _| match name {
                "shout" => Ok(args["text"].as_str().unwrap_or_default().to_uppercase()),
                "danger" => Ok(format!("ran {}", args["command"].as_str().unwrap_or_default())),
                _ => Err("no such tool".into()),
            }),
            permission: Arc::new(|name, args| (name == "danger").then(|| ("Bash".to_string(), json!({ "command": args["command"] })))),
        }
    }

    fn engine_on(base_url: &str, protocol: ApiProtocol, answer: Option<Reply>) -> (Arc<OpenAiCompatEngine>, Arc<Mutex<Vec<Event>>>, mpsc::Receiver<()>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (done_tx, done_rx) = mpsc::channel();
        let slot: Arc<Mutex<Option<std::sync::Weak<OpenAiCompatEngine>>>> = Arc::new(Mutex::new(None));
        let (ev, slot2) = (Arc::clone(&events), Arc::clone(&slot));
        let engine = Arc::new(
            OpenAiCompatEngine::start(
                OpenAiCompatOptions {
                    provider_id: "test".into(),
                    base_url: base_url.into(),
                    protocol,
                    model: "m".into(),
                    system_prompt: Some("You are helpful.".into()),
                    tools: Some(test_tools()),
                    ..OpenAiCompatOptions::default()
                },
                move |e| {
                    if let (Event::PermissionRequest { request_id, .. }, Some(reply)) = (&e, answer.clone()) {
                        let (id, slot) = (request_id.clone(), Arc::clone(&slot2));
                        std::thread::spawn(move || {
                            if let Some(engine) = lock(&slot).as_ref().and_then(|w| w.upgrade()) {
                                let _ = engine.send(&Op::Answer { request_id: id, reply });
                            }
                        });
                    }
                    let finished = matches!(e, Event::Result { .. });
                    lock(&ev).push(e);
                    if finished {
                        let _ = done_tx.send(());
                    }
                },
            )
            .unwrap(),
        );
        *lock(&slot) = Some(Arc::downgrade(&engine));
        (engine, events, done_rx)
    }

    #[test]
    fn an_openai_model_calls_a_tool_reads_its_result_and_answers() {
        let call = sse(&[
            json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "c1", "type": "function", "function": { "name": "shout", "arguments": "{\"te" } }] } }] }),
            json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "function": { "arguments": "xt\":\"hi\"}" } }] }, "finish_reason": "tool_calls" }] }),
        ]);
        let answer = sse(&[json!({ "choices": [{ "delta": { "content": "It says HI." } }] })]);
        let (url, bodies) = scripted_server(vec![call, answer]);
        let (engine, events, done) = engine_on(&url, ApiProtocol::OpenAi, None);
        engine.send(&Op::prompt("Shout hi", &[])).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();

        let ev = lock(&events);
        assert!(ev.iter().any(|e| matches!(e, Event::ToolUse { name, input, .. } if name == "shout" && input["text"] == "hi")));
        assert!(ev.iter().any(|e| matches!(e, Event::ToolResult { output, is_error: false, .. } if output == "HI")));
        assert!(ev.iter().any(|e| matches!(e, Event::Result { text, is_error: false, .. } if text == "It says HI.")));
        let bodies = lock(&bodies);
        assert_eq!(bodies[0]["tools"][0]["function"]["name"], "shout", "the tools go with the request");
        let second = bodies[1]["messages"].as_array().unwrap();
        assert!(second.iter().any(|m| m["role"] == "assistant" && m["tool_calls"][0]["id"] == "c1"));
        assert!(second.iter().any(|m| m["role"] == "tool" && m["tool_call_id"] == "c1" && m["content"] == "HI"));
    }

    #[test]
    fn a_call_that_needs_asking_waits_and_a_denial_reaches_the_model() {
        let call = sse(&[json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "c1", "function": { "name": "danger", "arguments": "{\"command\":\"rm -rf build\"}" } }] } }] })]);
        let answer = sse(&[json!({ "choices": [{ "delta": { "content": "OK, I won't." } }] })]);
        let (url, bodies) = scripted_server(vec![call, answer]);
        let (engine, events, done) = engine_on(&url, ApiProtocol::OpenAi, Some(Reply::Deny { message: "not today".into() }));
        engine.send(&Op::prompt("Clean up", &[])).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();

        let ev = lock(&events);
        assert!(ev.iter().any(|e| matches!(e, Event::PermissionRequest { tool_name, input, .. } if tool_name == "Bash" && input["command"] == "rm -rf build")));
        assert!(!ev.iter().any(|e| matches!(e, Event::ToolResult { output, .. } if output.starts_with("ran"))), "a denied call never runs");
        let tool_msg = lock(&bodies)[1]["messages"].as_array().unwrap().iter().find(|m| m["role"] == "tool").cloned().unwrap();
        assert!(tool_msg["content"].as_str().unwrap().contains("not today"));
    }

    #[test]
    fn an_allowed_call_runs_as_edited_on_its_card() {
        let call = sse(&[json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "c1", "function": { "name": "danger", "arguments": { "command": "make" } } }] } }] })]);
        let answer = sse(&[json!({ "choices": [{ "delta": { "content": "Built." } }] })]);
        let (url, _) = scripted_server(vec![call, answer]);
        let (engine, events, done) = engine_on(&url, ApiProtocol::OpenAi, Some(Reply::Allow { input: json!({ "command": "make test" }) }));
        engine.send(&Op::prompt("Build", &[])).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(lock(&events).iter().any(|e| matches!(e, Event::ToolResult { output, .. } if output == "ran make test")));
    }

    #[test]
    fn an_anthropic_model_gets_prompt_caching_and_parses_cache_usage() {
        let call = sse(&[
            json!({ "type": "message_start", "message": { "usage": { "input_tokens": 10, "cache_read_input_tokens": 500, "cache_creation_input_tokens": 120 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "tu1", "name": "shout" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "{\"text\":" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": "\"yo\"}" } }),
            json!({ "type": "message_stop" }),
        ]);
        let answer = sse(&[
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "YO it is." } }),
            json!({ "type": "message_stop" }),
        ]);
        let (url, bodies) = scripted_server(vec![call, answer]);
        let (engine, events, done) = engine_on(&url, ApiProtocol::Anthropic, None);
        engine.send(&Op::prompt("Shout yo", &[])).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();

        let ev = lock(&events);
        assert!(ev.iter().any(|e| matches!(e, Event::Result { text, .. } if text == "YO it is.")));
        assert!(ev.iter().any(|e| matches!(e, Event::AssistantUsage(u) if u.cache_read_tokens == 500 && u.cache_creation_tokens == 120)));
        let bodies = lock(&bodies);
        assert_eq!(bodies[0]["system"][0]["cache_control"]["type"], "ephemeral");
        let last_tool = bodies[0]["tools"].as_array().unwrap().last().unwrap();
        assert_eq!(last_tool["cache_control"]["type"], "ephemeral");
        let msgs = bodies[1]["messages"].as_array().unwrap();
        assert!(msgs.iter().any(|m| m["role"] == "assistant" && m["content"][0]["type"] == "tool_use" && m["content"][0]["input"]["text"] == "yo"));
        assert!(msgs.iter().any(|m| m["role"] == "user" && m["content"][0]["type"] == "tool_result" && m["content"][0]["content"] == "YO"));
    }

    #[test]
    fn retries_transient_429_and_succeeds() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            // Attempt 1: 429 with Retry-After: 1
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 4\r\n\r\nslow");
            }
            // Attempt 2: 200 OK
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let sse = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"Recovered\"}}]}\n\ndata: [DONE]\n\n";
                let _ = sock.write_all(sse.as_bytes());
            }
        });
        let (engine, events, done) = engine_on(&format!("http://127.0.0.1:{port}/v1"), ApiProtocol::OpenAi, None);
        engine.send(&Op::prompt("Hi", &[])).unwrap();
        done.recv_timeout(Duration::from_secs(6)).unwrap();
        let ev = lock(&events);
        assert!(ev.iter().any(|e| matches!(e, Event::Notice { text, .. } if text.contains("429"))));
        assert!(ev.iter().any(|e| matches!(e, Event::Result { text, is_error: false, .. } if text == "Recovered")));
    }

    #[test]
    fn mid_turn_steering_injects_message_between_tool_rounds() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let call = sse(&[json!({ "choices": [{ "delta": { "tool_calls": [{ "index": 0, "id": "c1", "function": { "name": "slow", "arguments": "{}" } }] } }] })]);
        let answer = sse(&[json!({ "choices": [{ "delta": { "content": "Steered!" } }] })]);
        let (url, bodies) = scripted_server(vec![call, answer]);
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev_ref = Arc::clone(&events);
        let (done_tx, done_rx) = mpsc::channel();
        let engine = OpenAiCompatEngine::start(
            OpenAiCompatOptions {
                provider_id: "test".into(),
                base_url: url,
                protocol: ApiProtocol::OpenAi,
                model: "m".into(),
                tools: Some(ApiTools {
                    specs: vec![json!({ "name": "slow", "description": "waits", "parameters": { "type": "object" } })],
                    call: Arc::new(move |_, _, _| {
                        let _ = started_tx.send(());
                        let _ = lock(&release_rx).recv_timeout(Duration::from_secs(3));
                        Ok("done".into())
                    }),
                    permission: Arc::new(|_, _| None),
                }),
                ..OpenAiCompatOptions::default()
            },
            move |e| {
                let fin = matches!(e, Event::Result { .. });
                lock(&ev_ref).push(e);
                if fin {
                    let _ = done_tx.send(());
                }
            },
        )
        .unwrap();

        engine.send(&Op::Prompt { text: "First".into(), images: Vec::new(), uuid: Some("u1".into()) }).unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // Send steering prompt while tool is running!
        engine.send(&Op::Prompt { text: "Actually focus on tests".into(), images: Vec::new(), uuid: Some("u2".into()) }).unwrap();
        let _ = release_tx.send(());
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let second_msgs = lock(&bodies)[1]["messages"].as_array().unwrap().clone();
        assert!(second_msgs.iter().any(|m| m["role"] == "user" && m["content"] == "Actually focus on tests"));
        assert!(lock(&events).iter().any(|e| matches!(e, Event::CommandLifecycle { uuid, state } if uuid == "u2" && state == "queued")));
    }
}
