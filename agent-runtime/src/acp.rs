//! Generic Agent Client Protocol (ACP) driver for 15+ local coding CLIs plus
//! zero-code `customAcp` entries.
//!
//! Speaks newline-delimited JSON-RPC 2.0 over stdin/stdout (`initialize`,
//! `session/new`, `session/load`, `session/prompt`, `session/cancel`,
//! `session/request_permission`, and `session/update` notifications) and maps
//! every event onto [`crate::event::Event`].

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::event::Event;
use crate::grok::canonical_tool;
use crate::op::{Op, Reply};

static GENERATION: AtomicU64 = AtomicU64::new(3 << 32);

/// Built-in ACP CLI descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcpPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub binary: &'static str,
    pub default_args: &'static [&'static str],
    pub install_hint: &'static str,
    pub update_hint: &'static str,
    /// Environment it starts with (an ACP Registry agent's).
    pub env: &'static [(&'static str, &'static str)],
}

pub const ACP_PRESETS: &[AcpPreset] = &[
    AcpPreset { id: "opencode", label: "OpenCode", binary: "opencode", default_args: &["acp"], install_hint: "npm i -g opencode-ai", update_hint: "npm up -g opencode-ai", env: &[] },
    AcpPreset { id: "gemini", label: "Gemini CLI", binary: "gemini", default_args: &["--acp"], install_hint: "npm i -g @google/gemini-cli", update_hint: "npm up -g @google/gemini-cli", env: &[] },
    AcpPreset { id: "cursor", label: "Cursor Agent", binary: "cursor-agent", default_args: &["acp"], install_hint: "Install Cursor CLI from Cursor Settings", update_hint: "cursor-agent update", env: &[] },
    AcpPreset { id: "copilot", label: "GitHub Copilot CLI", binary: "copilot", default_args: &["--acp"], install_hint: "npm i -g @github/copilot", update_hint: "npm up -g @github/copilot", env: &[] },
    AcpPreset { id: "kimi", label: "Kimi CLI", binary: "kimi", default_args: &["acp"], install_hint: "uv tool install kimi-cli", update_hint: "uv tool upgrade kimi-cli", env: &[] },
    AcpPreset { id: "qwen", label: "Qwen Code", binary: "qwen", default_args: &["--experimental-acp"], install_hint: "npm i -g @qwen-code/qwen-code", update_hint: "npm up -g @qwen-code/qwen-code", env: &[] },
    AcpPreset { id: "droid", label: "Factory Droid", binary: "droid", default_args: &["acp"], install_hint: "Install Factory Droid CLI", update_hint: "droid upgrade", env: &[] },
    AcpPreset { id: "hermes", label: "Hermes Agent", binary: "hermes", default_args: &["acp"], install_hint: "pipx install hermes-agent", update_hint: "pipx upgrade hermes-agent", env: &[] },
    AcpPreset { id: "cline", label: "Cline CLI", binary: "cline", default_args: &["acp"], install_hint: "npm i -g cline", update_hint: "npm up -g cline", env: &[] },
    AcpPreset { id: "command-code", label: "Command Code", binary: "command-code", default_args: &["acp"], install_hint: "Install Command Code CLI", update_hint: "command-code update", env: &[] },
    AcpPreset { id: "kiro", label: "Kiro CLI", binary: "kiro-cli", default_args: &["acp"], install_hint: "Install AWS Kiro CLI", update_hint: "kiro-cli update", env: &[] },
    AcpPreset { id: "devin", label: "Devin CLI", binary: "devin", default_args: &["acp"], install_hint: "Install Devin CLI", update_hint: "devin update", env: &[] },
    AcpPreset { id: "omp", label: "Open Multi-Provider (OMP)", binary: "omp", default_args: &["acp"], install_hint: "npm i -g omp-cli", update_hint: "npm up -g omp-cli", env: &[] },
    AcpPreset { id: "mistral-vibe", label: "Mistral Vibe", binary: "vibe", default_args: &["--acp"], install_hint: "uv tool install mistral-vibe", update_hint: "uv tool upgrade mistral-vibe", env: &[] },
];

pub fn find_preset(id: &str) -> Option<&'static AcpPreset> {
    let clean = id.trim().to_ascii_lowercase();
    ACP_PRESETS.iter().find(|p| p.id == clean || p.binary == clean).or_else(|| {
        let list = registered().read().unwrap_or_else(|e| e.into_inner());
        list.iter().find(|r| !r.removed && r.preset.id == clean).map(|r| r.preset)
    })
}

/// ACP Registry agents' preset ids start with it (`registry-goose`).
pub const REGISTRY_PREFIX: &str = "registry-";

/// An agent installed from the ACP Registry, as a preset after the built-in
/// ones: preset `ACP_PRESETS.len() + n`.
struct Registered {
    preset: &'static AcpPreset,
    removed: bool,
}

/// Read from the install folder the first time it's asked; only grows
/// while running, so an engine's index stays put (a removed agent stays,
/// marked).
fn registered() -> &'static RwLock<Vec<Registered>> {
    static LIST: OnceLock<RwLock<Vec<Registered>>> = OnceLock::new();
    LIST.get_or_init(|| RwLock::new(crate::acp_registry::installed().iter().map(|i| Registered { preset: leak_preset(i), removed: false }).collect()))
}

/// The installed agent as a preset. Leaked: an agent is installed a
/// handful of times at most while running.
fn leak_preset(i: &crate::acp_registry::Installed) -> &'static AcpPreset {
    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }
    let label = if ACP_PRESETS.iter().any(|p| p.label.eq_ignore_ascii_case(&i.name)) { format!("{} (Registry)", i.name) } else { i.name.clone() };
    let args: Vec<&'static str> = i.args.iter().map(|a| leak(a.clone())).collect();
    let env: Vec<(&'static str, &'static str)> = i.env.iter().map(|(k, v)| (leak(k.clone()), leak(v.clone()))).collect();
    Box::leak(Box::new(AcpPreset {
        id: leak(format!("{REGISTRY_PREFIX}{}", i.id)),
        label: leak(label),
        binary: leak(i.program.clone()),
        default_args: Box::leak(args.into_boxed_slice()),
        install_hint: "Install it again from the ACP Registry (/acp)",
        update_hint: "Update it from the ACP Registry (/acp)",
        env: Box::leak(env.into_boxed_slice()),
    }))
}

/// Preset `i`: a built-in one, then the registry agents.
pub fn preset_at(i: usize) -> Option<&'static AcpPreset> {
    ACP_PRESETS.get(i).or_else(|| registered().read().unwrap_or_else(|e| e.into_inner()).get(i - ACP_PRESETS.len()).map(|r| r.preset))
}

/// How many presets there are, removed registry agents counted (indices).
pub fn preset_count() -> usize {
    ACP_PRESETS.len() + registered().read().unwrap_or_else(|e| e.into_inner()).len()
}

/// Whether preset `i` is a registry agent that was removed.
pub fn preset_removed(i: usize) -> bool {
    i >= ACP_PRESETS.len() && registered().read().unwrap_or_else(|e| e.into_inner()).get(i - ACP_PRESETS.len()).is_some_and(|r| r.removed)
}

/// Makes an installed registry agent a preset (or updates its own);
/// its index.
pub fn register(i: &crate::acp_registry::Installed) -> usize {
    let preset = leak_preset(i);
    let mut list = registered().write().unwrap_or_else(|e| e.into_inner());
    let n = match list.iter().position(|r| r.preset.id == preset.id) {
        Some(n) => {
            list[n] = Registered { preset, removed: false };
            n
        }
        None => {
            list.push(Registered { preset, removed: false });
            list.len() - 1
        }
    };
    ACP_PRESETS.len() + n
}

/// Marks registry agent `id` (its registry id) removed.
pub fn unregister(id: &str) {
    let preset_id = format!("{REGISTRY_PREFIX}{id}");
    for r in registered().write().unwrap_or_else(|e| e.into_inner()).iter_mut().filter(|r| r.preset.id == preset_id) {
        r.removed = true;
    }
}

/// Zero-code custom ACP engine entry configured in `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAcpSpec {
    pub id: String,
    pub display_name: String,
    pub cli: Vec<String>,
    #[serde(default)]
    pub environment: Vec<(String, String)>,
}

const FOREIGN_PROVIDER_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "XAI_API_KEY",
    "OPENROUTER_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "FIREWORKS_API_KEY",
    "CEREBRAS_API_KEY",
];

/// Filters inherited environment variables for an ACP subprocess so foreign
/// provider keys in the parent process do not leak into custom ACP agents unless
/// explicitly listed in `explicit_env`.
pub fn filter_foreign_provider_env(
    explicit_env: &[(String, String)],
    inherited: impl Iterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = inherited
        .filter(|(k, _)| {
            !FOREIGN_PROVIDER_ENV_KEYS.iter().any(|fk| fk.eq_ignore_ascii_case(k))
                || explicit_env.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(k))
        })
        .collect();
    for (k, v) in explicit_env {
        if let Some(pos) = out.iter().position(|(ek, _)| ek == k) {
            out[pos].1 = v.clone();
        } else {
            out.push((k.clone(), v.clone()));
        }
    }
    out
}

/// Locates an ACP preset binary via explicit override or login shell `PATH`.
pub fn locate_preset_binary(preset_id: &str, custom_path: Option<&str>) -> Option<PathBuf> {
    if let Some(p) = custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(p);
        if korupsi_plugin_sdk::exe::is_executable(path) {
            return Some(path.to_path_buf());
        }
    }
    let preset = find_preset(preset_id)?;
    // A registry binary is where it was installed.
    if Path::new(preset.binary).is_absolute() {
        return korupsi_plugin_sdk::exe::is_executable(Path::new(preset.binary)).then(|| PathBuf::from(preset.binary));
    }
    let path_env = korupsi_plugin_sdk::sys::login_shell_path(Duration::from_secs(3));
    korupsi_plugin_sdk::exe::find_in_path(preset.binary, path_env.as_deref())
}

/// A session an ACP agent keeps (`session/list`), for importing it here:
/// opening it resumes it with `session/load`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AcpSessionInfo {
    pub session_id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub updated_at: Option<String>,
}

/// The sessions the agent at `binary` keeps for folder `cwd`, newest
/// first. Errors when it can't list them (not every agent can).
pub fn list_sessions(binary: &Path, args: &[String], env: &[(String, String)], cwd: &str, timeout: Duration) -> Result<Vec<AcpSessionInfo>, String> {
    let mut child = Command::new(binary)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't start {}: {e}", binary.display()))?;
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
    let mut ask = |id: u64, method: &str, params: Value| -> Result<Value, String> {
        writeln!(stdin, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).map_err(|e| e.to_string())?;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let msg = rx.recv_timeout(left).map_err(|_| "The agent didn't answer in time.".to_string())?;
            if msg["id"].as_u64() != Some(id) || msg.get("method").is_some() {
                continue;
            }
            if let Some(e) = msg.get("error") {
                return Err(e["message"].as_str().unwrap_or("The agent refused.").to_owned());
            }
            return Ok(msg["result"].clone());
        }
    };
    let result = (|| {
        let init = ask(1, "initialize", json!({ "protocolVersion": 1, "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } }))?;
        if !lists_sessions(&init) {
            return Err("This agent can't list its sessions.".to_owned());
        }
        let mut sessions = Vec::new();
        let mut cursor: Option<String> = None;
        // A few pages at most.
        for n in 0..5 {
            let mut params = json!({ "cwd": cwd });
            if let Some(c) = &cursor {
                params["cursor"] = json!(c);
            }
            let page = ask(2 + n, "session/list", params)?;
            sessions.extend(parse_sessions(&page));
            cursor = page["nextCursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        sessions.sort_by(|a: &AcpSessionInfo, b| b.updated_at.cmp(&a.updated_at));
        Ok(sessions)
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Whether `initialize`'s answer says the agent lists sessions.
fn lists_sessions(init: &Value) -> bool {
    let caps = &init["agentCapabilities"];
    !caps["sessionCapabilities"]["list"].is_null() || caps["listSessions"].as_bool() == Some(true)
}

fn parse_sessions(page: &Value) -> Vec<AcpSessionInfo> {
    page["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .take(256)
        .filter_map(|s| {
            Some(AcpSessionInfo {
                session_id: s["sessionId"].as_str().filter(|id| !id.trim().is_empty())?.to_owned(),
                cwd: s["cwd"].as_str().unwrap_or_default().to_owned(),
                title: s["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned),
                updated_at: s["updatedAt"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct AcpMcpEntry {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Transport type: `"stdio"` (default), `"http"`, or `"sse"`.
    pub transport: String,
    /// Remote URL for `"http"` / `"sse"` servers.
    pub url: Option<String>,
    /// HTTP headers for remote servers.
    pub headers: Vec<(String, String)>,
}

impl AcpMcpEntry {
    pub fn to_acp_json(&self) -> Value {
        if let Some(url) = self.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            let ty = if self.transport.eq_ignore_ascii_case("sse") { "sse" } else { "http" };
            let headers: Vec<Value> = self.headers.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect();
            json!({ "type": ty, "name": self.name, "url": url, "headers": headers })
        } else {
            let env_arr: Vec<Value> = self.env.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect();
            json!({ "name": self.name, "command": self.command, "args": self.args, "env": env_arr })
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcpGenericOptions {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workspace: Option<String>,
    pub model: String,
    pub resume: Option<String>,
    pub system_prompt: Option<String>,
    pub mcp_servers: Vec<AcpMcpEntry>,
    /// Isolation Mode: run inside the container instead (only `env` goes
    /// with it, none of this Mac's environment).
    pub rehost: Option<crate::codex::Rehost>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingRpc {
    Initialize,
    NewSession,
    LoadSession,
    Prompt,
}

#[derive(Debug, Clone)]
struct PendingPerm {
    rpc_id: Value,
    options: Vec<Value>,
}

/// Pure, I/O-free ACP JSON-RPC 2.0 state machine (directly unit-testable with
/// recorded wire lines).
pub struct AcpDriverCore {
    cwd: String,
    model: String,
    resume: Option<String>,
    system_prompt: Option<String>,
    mcp_servers: Vec<Value>,
    next_id: u64,
    pending: HashMap<u64, PendingRpc>,
    session_id: Option<String>,
    queued_prompts: Vec<Value>,
    permissions: HashMap<String, PendingPerm>,
    full_text: String,
    pub advertised_models: Vec<String>,
}

#[derive(Debug, Default)]
pub struct AcpStep {
    pub events: Vec<Event>,
    pub outbound: Vec<Value>,
}

impl AcpDriverCore {
    pub fn new(
        cwd: &str,
        model: &str,
        resume: Option<String>,
        system_prompt: Option<String>,
        mcp_servers: Vec<Value>,
    ) -> Self {
        Self {
            cwd: cwd.to_string(),
            model: model.to_string(),
            resume,
            system_prompt,
            mcp_servers,
            next_id: 1,
            pending: HashMap::new(),
            session_id: None,
            queued_prompts: Vec::new(),
            permissions: HashMap::new(),
            full_text: String::new(),
            advertised_models: Vec::new(),
        }
    }

    fn rpc(&mut self, kind: PendingRpc, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, kind);
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    }

    pub fn boot(&mut self) -> Vec<Value> {
        vec![self.rpc(
            PendingRpc::Initialize,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                }
            }),
        )]
    }

    pub fn send_prompt(&mut self, text: &str, images: &[(String, String)]) -> AcpStep {
        let composed = match self.system_prompt.take() {
            Some(sys) if !sys.trim().is_empty() && self.session_id.is_none() => {
                format!("<system_instructions>\n{}\n</system_instructions>\n\n{text}", sys.trim())
            }
            _ => text.to_string(),
        };
        let mut blocks = vec![json!({ "type": "text", "text": composed })];
        for (mime, data) in images {
            blocks.push(json!({ "type": "image", "mimeType": mime, "data": data }));
        }
        let payload = Value::Array(blocks);
        let mut step = AcpStep::default();
        step.events.push(Event::Thinking);
        if let Some(sid) = &self.session_id {
            let req = self.rpc(PendingRpc::Prompt, "session/prompt", json!({ "sessionId": sid, "prompt": payload }));
            step.outbound.push(req);
        } else {
            self.queued_prompts.push(payload);
        }
        step
    }

    pub fn interrupt(&mut self) -> AcpStep {
        let mut step = AcpStep::default();
        self.queued_prompts.clear();
        if let Some(sid) = &self.session_id {
            step.outbound.push(json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": sid }
            }));
        }
        for (_, perm) in std::mem::take(&mut self.permissions) {
            step.outbound.push(json!({
                "jsonrpc": "2.0",
                "id": perm.rpc_id,
                "result": { "outcome": { "outcome": "cancelled" } }
            }));
        }
        step
    }

    pub fn answer_permission(&mut self, request_id: &str, reply: &Reply) -> Option<Value> {
        let perm = self.permissions.remove(request_id)?;
        let pick_kind = match reply {
            Reply::AllowAlways { .. } => &["allow_always", "allow_once"][..],
            Reply::Allow { .. } => &["allow_once", "allow_always"][..],
            Reply::Deny { .. } => &["reject_once", "reject_always"][..],
        };
        let chosen_id = pick_kind.iter().find_map(|wanted| {
            perm.options
                .iter()
                .find(|o| o["kind"].as_str() == Some(*wanted))
                .and_then(|o| o["optionId"].as_str().map(str::to_string))
        });
        let outcome = match (reply, chosen_id) {
            (_, Some(opt_id)) => json!({ "outcome": "selected", "optionId": opt_id }),
            (Reply::Deny { .. }, None) => json!({ "outcome": "cancelled" }),
            (_, None) => {
                let first = perm.options.first().and_then(|o| o["optionId"].as_str()).unwrap_or("allow");
                json!({ "outcome": "selected", "optionId": first })
            }
        };
        Some(json!({
            "jsonrpc": "2.0",
            "id": perm.rpc_id,
            "result": { "outcome": outcome }
        }))
    }

    pub fn handle_line(&mut self, raw: &str) -> AcpStep {
        let mut step = AcpStep::default();
        let Ok(msg) = serde_json::from_str::<Value>(raw.trim()) else {
            return step;
        };

        // Agent -> Client RPC request (e.g. `session/request_permission`).
        if let (Some(method), Some(rpc_id)) = (msg["method"].as_str(), msg.get("id")) {
            if !rpc_id.is_null() {
                if method == "session/request_permission" {
                    let params = &msg["params"];
                    let tc = &params["toolCall"];
                    let raw_title = tc["title"]
                        .as_str()
                        .or_else(|| tc["kind"].as_str())
                        .unwrap_or("Tool");
                    let raw_input = tc.get("rawInput").cloned().unwrap_or_else(|| json!({ "title": raw_title }));
                    let (tool_name, input) = canonical_tool(raw_title, &raw_input);
                    let req_key = format!("acp-perm-{}", rpc_id);
                    let options = params["options"].as_array().cloned().unwrap_or_default();
                    self.permissions.insert(req_key.clone(), PendingPerm { rpc_id: rpc_id.clone(), options });
                    step.events.push(Event::PermissionRequest {
                        request_id: req_key,
                        tool_name,
                        input,
                        suggestions: json!([]),
                    });
                } else {
                    step.outbound.push(json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": { "code": -32601, "message": format!("Unsupported client method: {method}") }
                    }));
                }
                return step;
            }
        }

        // Notification (`session/update`).
        if msg["method"].as_str() == Some("session/update") {
            let upd = &msg["params"]["update"];
            match upd["sessionUpdate"].as_str().unwrap_or_default() {
                "agent_thought_chunk" => {
                    if let Some(t) = upd["content"]["text"].as_str().filter(|s| !s.is_empty()) {
                        step.events.push(Event::ThinkingText(t.to_string()));
                    }
                }
                "agent_message_chunk" => {
                    if let Some(t) = upd["content"]["text"].as_str().filter(|s| !s.is_empty()) {
                        self.full_text.push_str(t);
                        step.events.push(Event::TextDelta(t.to_string()));
                    }
                }
                "tool_call" => {
                    let id = upd["toolCallId"].as_str().unwrap_or("tc").to_string();
                    let raw_name = upd["title"].as_str().or_else(|| upd["kind"].as_str()).unwrap_or("Tool");
                    let raw_in = upd.get("rawInput").cloned().unwrap_or_else(|| json!({}));
                    let (name, input) = canonical_tool(raw_name, &raw_in);
                    step.events.push(Event::ToolUse { id, name, input });
                }
                "tool_call_update" => {
                    let status = upd["status"].as_str().unwrap_or_default();
                    if matches!(status, "completed" | "failed") {
                        let id = upd["toolCallId"].as_str().unwrap_or("tc").to_string();
                        let out = upd["content"]
                            .as_array()
                            .and_then(|arr| arr.first())
                            .and_then(|c| c["content"]["text"].as_str().or_else(|| c["text"].as_str()))
                            .or_else(|| upd["rawOutput"].as_str())
                            .unwrap_or_default()
                            .to_string();
                        step.events.push(Event::ToolResult {
                            tool_use_id: id,
                            output: out,
                            is_error: status == "failed",
                        });
                    }
                }
                _ => {}
            }
            return step;
        }

        // Response to one of our requests.
        if let Some(id_num) = msg["id"].as_u64() {
            if let Some(kind) = self.pending.remove(&id_num) {
                if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                    let text = err["message"].as_str().unwrap_or("ACP error").to_string();
                    step.events.push(Event::Notice { text: text.clone(), is_error: true });
                    if kind == PendingRpc::Prompt {
                        step.events.push(Event::Result {
                            is_error: true,
                            text,
                            cost_usd: None,
                            duration_ms: None,
                            context_window: None,
                        });
                    }
                    return step;
                }
                let result = &msg["result"];
                match kind {
                    PendingRpc::Initialize => {
                        if let Some(models) = result["models"].as_array().or_else(|| result["capabilities"]["models"].as_array()) {
                            for m in models {
                                if let Some(mid) = m.as_str().or_else(|| m["id"].as_str()).or_else(|| m["modelId"].as_str()) {
                                    self.advertised_models.push(mid.to_string());
                                }
                            }
                        }
                        if let Some(resume_id) = self.resume.clone().filter(|s| !s.is_empty()) {
                            let req = self.rpc(
                                PendingRpc::LoadSession,
                                "session/load",
                                json!({ "sessionId": resume_id, "cwd": self.cwd, "mcpServers": self.mcp_servers }),
                            );
                            step.outbound.push(req);
                        } else {
                            let mut params = json!({ "cwd": self.cwd, "mcpServers": self.mcp_servers });
                            if !self.model.is_empty() && self.model != "default" {
                                params["model"] = json!(self.model);
                            }
                            let req = self.rpc(PendingRpc::NewSession, "session/new", params);
                            step.outbound.push(req);
                        }
                    }
                    PendingRpc::NewSession | PendingRpc::LoadSession => {
                        if let Some(models) = result["models"]["availableModels"].as_array() {
                            for m in models {
                                if let Some(mid) = m["modelId"].as_str().or_else(|| m["id"].as_str()) {
                                    if !self.advertised_models.iter().any(|x| x == mid) {
                                        self.advertised_models.push(mid.to_string());
                                    }
                                }
                            }
                        }
                        let sid = result["sessionId"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| self.resume.clone())
                            .unwrap_or_else(|| "acp-session".into());
                        self.session_id = Some(sid.clone());
                        let eff_model = if self.model.is_empty() || self.model == "default" {
                            result["models"]["currentModelId"].as_str().unwrap_or("agent-default").to_string()
                        } else {
                            self.model.clone()
                        };
                        step.events.push(Event::Init {
                            model: eff_model,
                            session_id: sid.clone(),
                            mcp_servers: Vec::new(),
                        });
                        for blocks in std::mem::take(&mut self.queued_prompts) {
                            let req = self.rpc(PendingRpc::Prompt, "session/prompt", json!({ "sessionId": sid, "prompt": blocks }));
                            step.outbound.push(req);
                        }
                    }
                    PendingRpc::Prompt => {
                        let final_text = std::mem::take(&mut self.full_text);
                        if !final_text.is_empty() {
                            step.events.push(Event::Text(final_text.clone()));
                        }
                        let stop_reason = result["stopReason"].as_str().unwrap_or("end_turn");
                        let cancelled = stop_reason == "cancelled";
                        step.events.push(Event::Result {
                            is_error: cancelled,
                            text: if cancelled { "Cancelled.".into() } else { final_text },
                            cost_usd: None,
                            duration_ms: None,
                            context_window: None,
                        });
                    }
                }
            }
        }
        step
    }
}

/// Running generic ACP subprocess.
pub struct AcpGenericEngine {
    pub generation: u64,
    core: Arc<Mutex<AcpDriverCore>>,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn write_json_lines(stdin: &Mutex<ChildStdin>, msgs: &[Value]) -> io::Result<()> {
    if msgs.is_empty() {
        return Ok(());
    }
    let mut guard = lock(stdin);
    for m in msgs {
        writeln!(guard, "{m}")?;
    }
    guard.flush()
}

impl AcpGenericEngine {
    pub fn start(
        opts: AcpGenericOptions,
        on_event: impl Fn(Event) + Send + Sync + 'static,
        on_exit: impl FnOnce(String, u64) + Send + 'static,
    ) -> Result<Self, String> {
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed);
        let cwd = opts.workspace.clone().unwrap_or_else(|| ".".into());
        let mcp_json: Vec<Value> = opts.mcp_servers.iter().map(AcpMcpEntry::to_acp_json).collect();

        let mut core = AcpDriverCore::new(&cwd, &opts.model, opts.resume, opts.system_prompt, mcp_json);
        let boot_msgs = core.boot();

        let mut cmd = Command::new(&opts.binary);
        cmd.args(&opts.args);
        if let Some(ws) = &opts.workspace {
            if Path::new(ws).is_dir() {
                cmd.current_dir(ws);
            }
        }
        cmd.env_clear();
        if let Some(rehost) = &opts.rehost {
            for (k, v) in &opts.env {
                cmd.env(k, v);
            }
            cmd = (rehost.0)(&cmd).map_err(|e| format!("Couldn't run '{}' in the container: {e}", opts.binary.display()))?;
        } else {
            for (k, v) in filter_foreign_provider_env(&opts.env, std::env::vars()) {
                cmd.env(k, v);
            }
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| format!("Failed to spawn ACP CLI '{}': {e}", opts.binary.display()))?;
        let stdin = child.stdin.take().ok_or("ACP stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("ACP stdout unavailable")?;
        let stderr = child.stderr.take().ok_or("ACP stderr unavailable")?;

        let core_arc = Arc::new(Mutex::new(core));
        let stdin_arc = Arc::new(Mutex::new(stdin));
        let child_arc = Arc::new(Mutex::new(child));

        write_json_lines(&stdin_arc, &boot_msgs).map_err(|e| format!("ACP initialize write failed: {e}"))?;

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_clone = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut s = lock(&stderr_clone);
                if s.len() < 8_192 {
                    if !s.is_empty() {
                        s.push('\n');
                    }
                    s.push_str(&line);
                }
            }
        });

        let core_reader = Arc::clone(&core_arc);
        let stdin_reader = Arc::clone(&stdin_arc);
        let child_wait = Arc::clone(&child_arc);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let step = lock(&core_reader).handle_line(&line);
                let _ = write_json_lines(&stdin_reader, &step.outbound);
                for ev in step.events {
                    on_event(ev);
                }
            }
            let _ = lock(&child_wait).wait();
            let err_text = lock(&stderr_buf).clone();
            on_exit(err_text, generation);
        });

        Ok(Self { generation, core: core_arc, stdin: stdin_arc, child: child_arc })
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Prompt { text, images, .. } => {
                let imgs: Vec<(String, String)> = images.iter().map(|i| (i.media_type.clone(), i.data.clone())).collect();
                let step = lock(&self.core).send_prompt(text, &imgs);
                write_json_lines(&self.stdin, &step.outbound)
            }
            Op::Interrupt { .. } => {
                let step = lock(&self.core).interrupt();
                write_json_lines(&self.stdin, &step.outbound)
            }
            Op::Answer { request_id, reply } => {
                if let Some(msg) = lock(&self.core).answer_permission(request_id, reply) {
                    write_json_lines(&self.stdin, &[msg])?;
                }
                Ok(())
            }
            Op::SetMode { .. } | Op::Control { .. } => Ok(()),
        }
    }
}

impl Drop for AcpGenericEngine {
    fn drop(&mut self) {
        let mut child = lock(&self.child);
        let pid = child.id();
        korupsi_plugin_sdk::sys::kill_tree(pid);
        let _ = child.kill();
    }
}

/// Discovers advertised models via a short-lived ACP `initialize` + `session/new` probe.
/// Falls back to `["agent-default"]` when the agent does not advertise models.
pub fn discover_acp_models(binary: &Path, args: &[String], env: &[(String, String)]) -> Result<Vec<String>, String> {
    let mut cmd = Command::new(binary);
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd.env_clear();
    for (k, v) in filter_foreign_provider_env(env, std::env::vars()) {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Failed to start {}: {e}", binary.display()))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;

    let mut core = AcpDriverCore::new(".", "default", None, None, Vec::new());
    for m in core.boot() {
        let _ = writeln!(stdin, "{m}");
    }
    let _ = stdin.flush();

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < deadline {
        let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) else { continue };
        let step = core.handle_line(&line);
        for m in &step.outbound {
            let _ = writeln!(stdin, "{m}");
        }
        let _ = stdin.flush();
        if core.session_id.is_some() {
            break;
        }
    }
    korupsi_plugin_sdk::sys::kill_tree(child.id());
    let _ = child.kill();
    let _ = child.wait();
    if core.advertised_models.is_empty() {
        Ok(vec!["agent-default".into()])
    } else {
        Ok(core.advertised_models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_foreign_provider_keys_while_preserving_explicit_env() {
        let inherited = vec![
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("OPENAI_API_KEY".to_string(), "sk-foreign".to_string()),
            ("ANTHROPIC_API_KEY".to_string(), "sk-ant-foreign".to_string()),
        ];
        let explicit = vec![("OPENAI_API_KEY".to_string(), "sk-explicit".to_string())];
        let filtered = filter_foreign_provider_env(&explicit, inherited.into_iter());
        assert!(filtered.iter().any(|(k, v)| k == "PATH" && v == "/usr/bin"));
        assert!(filtered.iter().any(|(k, v)| k == "OPENAI_API_KEY" && v == "sk-explicit"));
        assert!(!filtered.iter().any(|(k, _)| k == "ANTHROPIC_API_KEY"));
    }

    #[cfg(unix)]
    #[test]
    fn sessions_are_listed_from_an_agent_that_can() {
        let dir = std::env::temp_dir().join(format!("acp-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agent.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nread l\necho '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{\"sessionCapabilities\":{\"list\":{}}}}}'\nread l\necho '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{}}'\necho '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"sessions\":[{\"sessionId\":\"old\",\"cwd\":\"/w\",\"updatedAt\":\"2026-01-01\"},{\"sessionId\":\"new\",\"cwd\":\"/w\",\"title\":\"Fix the parser\",\"updatedAt\":\"2026-12-01\"}]}}'\nread l\n",
        )
        .unwrap();
        korupsi_plugin_sdk::exe::make_executable(&script).unwrap();
        let got = list_sessions(&script, &[], &[], dir.to_str().unwrap(), Duration::from_secs(5)).unwrap();
        assert_eq!(got.iter().map(|s| s.session_id.as_str()).collect::<Vec<_>>(), ["new", "old"], "newest first");
        assert_eq!(got[0].title.as_deref(), Some("Fix the parser"));
        assert!(!lists_sessions(&json!({ "agentCapabilities": { "loadSession": true } })));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn acp_core_replays_init_session_permission_and_streaming_turn() {
        let mut core = AcpDriverCore::new("/tmp/ws", "default", None, Some("Be concise.".into()), Vec::new());
        let boot = core.boot();
        assert_eq!(boot[0]["method"], "initialize");

        // Queue a prompt before session exists.
        let pre = core.send_prompt("Fix bug", &[]);
        assert!(pre.outbound.is_empty());

        // Agent replies to initialize -> triggers session/new.
        let s1 = core.handle_line(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
        assert_eq!(s1.outbound[0]["method"], "session/new");

        // Agent replies to session/new with models -> flushes queued prompt!
        let s2 = core.handle_line(
            r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sess-42","models":{"currentModelId":"kimi-k2","availableModels":[{"modelId":"kimi-k2"}]}}}"#,
        );
        assert!(s2.events.iter().any(|e| matches!(e, Event::Init { session_id, model, .. } if session_id == "sess-42" && model == "kimi-k2")));
        assert_eq!(s2.outbound[0]["method"], "session/prompt");

        // Agent asks permission via `session/request_permission`.
        let perm_step = core.handle_line(
            r#"{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"toolCall":{"title":"bash","rawInput":{"command":"cargo test"}},"options":[{"optionId":"opt-allow","kind":"allow_once"},{"optionId":"opt-deny","kind":"reject_once"}]}}"#,
        );
        let req_id = match &perm_step.events[0] {
            Event::PermissionRequest { request_id, tool_name, .. } => {
                assert_eq!(tool_name, "Bash");
                request_id.clone()
            }
            other => panic!("unexpected event: {other:?}"),
        };
        let reply_msg = core.answer_permission(&req_id, &Reply::Allow { input: Value::Null }).unwrap();
        assert_eq!(reply_msg["result"]["outcome"]["optionId"], "opt-allow");

        // Streaming chunk + final result.
        let chunk = core.handle_line(
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"All tests pass."}}}}"#,
        );
        assert_eq!(chunk.events, vec![Event::TextDelta("All tests pass.".into())]);

        let done = core.handle_line(r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#);
        assert!(done.events.iter().any(|e| matches!(e, Event::Text(t) if t == "All tests pass.")));
        assert!(done.events.iter().any(|e| matches!(e, Event::Result { is_error: false, .. })));
    }

    #[test]
    fn acp_mcp_entry_serializes_stdio_and_remote_http_sse() {
        let stdio = AcpMcpEntry {
            name: "local-db".into(),
            command: "db-mcp".into(),
            args: vec!["--ro".into()],
            env: vec![("DB".into(), "1".into())],
            ..AcpMcpEntry::default()
        };
        let sj = stdio.to_acp_json();
        assert_eq!(sj["command"], "db-mcp");
        assert_eq!(sj["env"][0]["name"], "DB");

        let remote = AcpMcpEntry {
            name: "linear".into(),
            transport: "sse".into(),
            url: Some("https://mcp.linear.app/sse".into()),
            headers: vec![("Authorization".into(), "Bearer tok".into())],
            ..AcpMcpEntry::default()
        };
        let rj = remote.to_acp_json();
        assert_eq!(rj["type"], "sse");
        assert_eq!(rj["url"], "https://mcp.linear.app/sse");
        assert_eq!(rj["headers"][0]["name"], "Authorization");
        assert_eq!(rj["headers"][0]["value"], "Bearer tok");
    }
}
