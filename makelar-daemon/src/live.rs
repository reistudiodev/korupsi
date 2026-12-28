//! The daemon's real engines (Rev 5/6 audit): a session
//! started with `engine: "claude"` runs Claude Code, `"codex"` the Codex CLI,
//! anything else an API provider through `openai_compat`. One engine stays
//! running per session, so a second turn remembers the first; the turn that
//! is running swaps in its own sink for events, approvals and the result.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use agent_runtime::claude::{self, Session as ClaudeSession, StartOptions};
use agent_runtime::codex::{self, CodexEngine, CodexOptions};
use agent_runtime::ext::ExtensionBus;
use agent_runtime::hooks::HookRegistry;
use agent_runtime::host_tools::{self, HostContext, TaskRegistry};
use agent_runtime::op::Reply;
use agent_runtime::openai_compat::{find_api_provider, ApiProtocol, ApiTools, OpenAiCompatEngine, OpenAiCompatOptions};
use agent_runtime::sandbox::SandboxPolicy;
use agent_runtime::{Event, Op, RuntimeEngine};
use serde_json::{json, Value};

use crate::daemon::TurnExecutor;
use crate::protocol::CreateSessionParams;

/// How long one turn may run before the daemon gives up on it. Agent CLIs
/// work for a long time; a stuck one is stopped with `session/stop`.
const TURN_LIMIT: Duration = Duration::from_secs(60 * 60);

type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;
type Approve = Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>;

/// Which program runs a session's turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Claude,
    Codex,
    Api,
}

impl Family {
    pub fn of(engine: &str) -> Family {
        match engine.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" | "claudecode" => Family::Claude,
            "codex" | "codex-cli" => Family::Codex,
            _ => Family::Api,
        }
    }
}

/// The turn that is running: where its events and approvals go.
struct Turn {
    emit: Emit,
    approve: Approve,
    done: mpsc::Sender<Result<String, String>>,
    text: String,
}

#[derive(Default)]
struct Shared {
    turn: Mutex<Option<Turn>>,
    /// The engine's own conversation id (Claude Code's session, Codex's
    /// thread), to resume it when the engine has to start again.
    resume: Mutex<Option<String>>,
    dead: AtomicBool,
}

impl Shared {
    fn finish(&self, result: Result<String, String>) {
        if let Some(turn) = self.turn.lock().ok().and_then(|mut t| t.take()) {
            let _ = turn.done.send(result);
        }
    }

    fn emit(&self, kind: &str, payload: Value) {
        let emit = self.turn.lock().ok().and_then(|t| t.as_ref().map(|t| t.emit.clone()));
        if let Some(emit) = emit {
            emit(kind, payload);
        }
    }
}

struct Live {
    family: Family,
    model: String,
    engine: Arc<RuntimeEngine>,
    shared: Arc<Shared>,
}

/// Production executor. Keeps one engine per session until the session is
/// reconfigured (`session/configure`) or its engine exits.
#[derive(Default)]
pub struct LiveExecutor {
    sessions: Mutex<HashMap<String, Live>>,
}

impl LiveExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// The running engine for this session, started (or restarted, resuming
    /// its conversation) when there is none for its engine and model.
    fn engine_for(&self, session_id: &str, params: &CreateSessionParams) -> Result<(Arc<RuntimeEngine>, Arc<Shared>), String> {
        let family = Family::of(&params.engine);
        let mut map = self.sessions.lock().map_err(|_| "engine lock poisoned")?;
        let mut resume = None;
        if let Some(live) = map.get(session_id) {
            let usable = !live.shared.dead.load(Ordering::SeqCst) && live.family == family && live.model == params.model;
            if usable {
                return Ok((live.engine.clone(), live.shared.clone()));
            }
            if live.family == family {
                resume = live.shared.resume.lock().ok().and_then(|r| r.clone());
            }
        }
        map.remove(session_id);
        let shared = Arc::new(Shared::default());
        if let Ok(mut r) = shared.resume.lock() {
            *r = resume.clone();
        }
        let slot: Arc<Mutex<Option<std::sync::Weak<RuntimeEngine>>>> = Arc::new(Mutex::new(None));
        let on_event = event_handler(shared.clone(), slot.clone());
        let exit_shared = shared.clone();
        let on_exit = move |tail: String, _generation: u64| {
            exit_shared.dead.store(true, Ordering::SeqCst);
            let tail = tail.trim();
            exit_shared.finish(Err(if tail.is_empty() { "The engine stopped.".into() } else { format!("The engine stopped: {tail}") }));
        };
        let cwd = workspace(params);
        let engine = match family {
            Family::Claude => {
                let install = claude::locate()?;
                let ws = cwd.to_string_lossy().into_owned();
                let model = if params.model.trim().is_empty() { "default" } else { params.model.as_str() };
                let options = StartOptions {
                    install: &install,
                    workspace: Some(&ws),
                    model,
                    permission_mode: "default",
                    effort: "default",
                    resume: resume.as_deref(),
                    fork: false,
                    resume_at: None,
                    continue_interrupted: false,
                    worktree: None,
                    log: None,
                    teleport: None,
                    launch: None,
                    allow_bypass: false,
                    append_system_prompt: None,
                    append_system_prompt_file: None,
                    mcp_config: None,
                    rehost: None,
                };
                RuntimeEngine::Claude(ClaudeSession::start(options, on_event, on_exit).map_err(|e| format!("Couldn't start Claude Code: {e}"))?)
            }
            Family::Codex => {
                let install = codex::locate(None)?;
                let options = CodexOptions {
                    binary: install.binary,
                    path_env: install.path_env,
                    model: params.model.clone(),
                    workspace: Some(cwd.to_string_lossy().into_owned()),
                    resume,
                    sandbox: "workspace-write".into(),
                    ..CodexOptions::default()
                };
                RuntimeEngine::Codex(CodexEngine::start(options, on_event, on_exit)?)
            }
            Family::Api => RuntimeEngine::Api(OpenAiCompatEngine::start(api_options(params, cwd), on_event)?),
        };
        let engine = Arc::new(engine);
        if let Ok(mut s) = slot.lock() {
            *s = Some(Arc::downgrade(&engine));
        }
        map.insert(session_id.to_string(), Live { family, model: params.model.clone(), engine: engine.clone(), shared: shared.clone() });
        Ok((engine, shared))
    }
}

impl TurnExecutor for LiveExecutor {
    fn execute_turn(&self, session_id: &str, params: &CreateSessionParams, prompt: &str, emit: Emit, request_approval: Approve) -> Result<String, String> {
        let (engine, shared) = self.engine_for(session_id, params)?;
        let (done_tx, done_rx) = mpsc::channel();
        if let Ok(mut turn) = shared.turn.lock() {
            *turn = Some(Turn { emit, approve: request_approval, done: done_tx, text: String::new() });
        }
        if let Err(e) = engine.send(&Op::prompt(prompt, &[])) {
            shared.finish(Err(e.to_string()));
        }
        match done_rx.recv_timeout(TURN_LIMIT) {
            Ok(result) => result,
            Err(_) => {
                let _ = engine.send(&Op::Interrupt { cancel_queued: true });
                shared.finish(Err("turn timed out".into()));
                Err("The turn ran longer than an hour and was stopped.".into())
            }
        }
    }

    fn interrupt(&self, session_id: &str) {
        let live = self.sessions.lock().ok().and_then(|m| m.get(session_id).map(|l| (l.engine.clone(), l.shared.clone())));
        if let Some((engine, shared)) = live {
            let _ = engine.send(&Op::Interrupt { cancel_queued: true });
            shared.finish(Err("Stopped.".into()));
        }
    }

    fn end_session(&self, session_id: &str) {
        let live = self.sessions.lock().ok().and_then(|mut m| m.remove(session_id));
        if let Some(live) = live {
            let _ = live.engine.send(&Op::Interrupt { cancel_queued: true });
            live.shared.finish(Err("The session's engine was changed.".into()));
        }
    }
}

/// Turns the engine's events into daemon events for the running turn.
fn event_handler(shared: Arc<Shared>, engine: Arc<Mutex<Option<std::sync::Weak<RuntimeEngine>>>>) -> impl Fn(Event) + Send + 'static {
    move |ev: Event| match ev {
        Event::Init { session_id, .. } => {
            if !session_id.is_empty() {
                if let Ok(mut r) = shared.resume.lock() {
                    *r = Some(session_id);
                }
            }
        }
        Event::TextDelta(t) => {
            if let Ok(mut turn) = shared.turn.lock() {
                if let Some(turn) = turn.as_mut() {
                    turn.text.push_str(&t);
                }
            }
            shared.emit("delta", json!({ "text": t }));
        }
        Event::Text(t) => {
            // Engines without deltas send whole messages.
            let first = shared.turn.lock().ok().is_some_and(|turn| turn.as_ref().is_some_and(|turn| turn.text.is_empty()));
            if first {
                if let Ok(mut turn) = shared.turn.lock() {
                    if let Some(turn) = turn.as_mut() {
                        turn.text.push_str(&t);
                    }
                }
                shared.emit("delta", json!({ "text": t }));
            }
        }
        Event::ThinkingText(t) => shared.emit("thinking", json!({ "text": t })),
        Event::ToolUse { id, name, input } => shared.emit("tool_call", json!({ "id": id, "name": name, "input": input })),
        Event::ToolResult { tool_use_id, output, is_error } => {
            shared.emit("tool_result", json!({ "id": tool_use_id, "output": output, "isError": is_error }))
        }
        Event::PermissionRequest { request_id, tool_name, input, .. } => {
            // Asking can wait minutes for a person: not under the lock.
            let approve = shared.turn.lock().ok().and_then(|t| t.as_ref().map(|t| t.approve.clone()));
            let (allow, reason) = match approve {
                Some(approve) => approve(&tool_name, input.clone()),
                None => (false, Some("No turn is waiting for this.".into())),
            };
            let reply = if allow { Reply::Allow { input } } else { Reply::Deny { message: reason.unwrap_or_else(|| "Denied remotely".into()) } };
            if let Some(engine) = engine.lock().ok().and_then(|e| e.as_ref().and_then(|w| w.upgrade())) {
                let _ = engine.send(&Op::Answer { request_id, reply });
            }
        }
        Event::Notice { text, is_error } => shared.emit("notice", json!({ "text": text, "isError": is_error })),
        Event::Result { is_error, text, .. } => {
            let streamed = shared.turn.lock().ok().and_then(|t| t.as_ref().map(|t| t.text.clone())).unwrap_or_default();
            let text = if streamed.is_empty() { text } else { streamed };
            shared.finish(if is_error { Err(if text.is_empty() { "turn failed".into() } else { text }) } else { Ok(text) });
        }
        _ => {}
    }
}

fn workspace(params: &CreateSessionParams) -> PathBuf {
    if params.workspace.trim().is_empty() {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(&params.workspace)
    }
}

/// An API provider with Makelar's host tools, sandbox, hooks and extensions.
fn api_options(params: &CreateSessionParams, cwd: PathBuf) -> OpenAiCompatOptions {
    let preset = find_api_provider(&params.engine).or_else(|| find_api_provider("openai"));
    let base_url = params
        .base_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("MAKELAR_API_BASE").ok())
        .or_else(|| preset.map(|p| p.base_url.to_string()))
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".into());
    let model = if !params.model.trim().is_empty() {
        params.model.clone()
    } else if let Ok(m) = std::env::var("MAKELAR_MODEL") {
        m
    } else {
        preset.map(|p| p.default_model.to_string()).unwrap_or_else(|| "qwen2.5-coder:7b".into())
    };
    let api_key = params
        .api_key
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("MAKELAR_API_KEY").ok())
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok());
    let protocol = if base_url.contains("anthropic.com") || params.engine == "anthropic" { ApiProtocol::Anthropic } else { ApiProtocol::OpenAi };

    let extensions = ExtensionBus::discover_and_load(Some(&cwd));
    let tasks = TaskRegistry::new();
    let ctx = HostContext {
        lsp_diagnostics: None,
        tasks: Some(Arc::clone(&tasks)),
        on_output_line: None,
        on_task_event: None,
        sandbox: Some(SandboxPolicy::load(Some(&cwd))),
        skills: None,
        extensions: Some(Arc::clone(&extensions)),
        isolated: None,
    };
    let call_cwd = cwd.clone();
    let perm_cwd = cwd.clone();
    let tools = ApiTools {
        specs: host_tools::specs(),
        call: Arc::new(move |name, args, cancelled| host_tools::call_with_context(name, args, &call_cwd, cancelled, Some(&ctx))),
        permission: Arc::new(move |name, args| host_tools::permission(name, args, &perm_cwd)),
    };
    OpenAiCompatOptions {
        provider_id: params.engine.clone(),
        base_url,
        protocol,
        api_key,
        model,
        hooks: Some(Arc::new(HookRegistry::load(Some(&cwd), true))),
        cwd: Some(cwd),
        tools: Some(tools),
        tasks: Some(tasks),
        extensions: Some(extensions),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_names_pick_the_program() {
        assert_eq!(Family::of("claude"), Family::Claude);
        assert_eq!(Family::of("Claude-Code"), Family::Claude);
        assert_eq!(Family::of("codex"), Family::Codex);
        assert_eq!(Family::of("anthropic"), Family::Api);
        assert_eq!(Family::of("openrouter"), Family::Api);
        assert_eq!(Family::of(""), Family::Api);
    }

    #[test]
    fn a_result_ends_the_turn_with_the_streamed_text() {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        *shared.turn.lock().unwrap() = Some(Turn {
            emit: Arc::new(move |k, _| seen_cb.lock().unwrap().push(k.to_string())),
            approve: Arc::new(|_, _| (true, None)),
            done: tx,
            text: String::new(),
        });
        let handler = event_handler(shared.clone(), Arc::new(Mutex::new(None)));
        handler(Event::Init { model: "m".into(), session_id: "abc".into(), mcp_servers: Vec::new() });
        handler(Event::TextDelta("hel".into()));
        handler(Event::TextDelta("lo".into()));
        handler(Event::Text("hello".into()));
        handler(Event::Result { is_error: false, text: "ignored".into(), cost_usd: None, duration_ms: None, context_window: None });
        assert_eq!(rx.recv().unwrap(), Ok("hello".into()));
        assert_eq!(*seen.lock().unwrap(), vec!["delta", "delta"]);
        assert_eq!(shared.resume.lock().unwrap().as_deref(), Some("abc"));
        assert!(shared.turn.lock().unwrap().is_none());
    }
}
