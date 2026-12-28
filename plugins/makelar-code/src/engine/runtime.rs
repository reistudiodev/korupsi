//! The engines `agent_runtime` runs for Makelar Code as it does for
//! Korupsi Bot: OpenAI's Codex CLI, the Agent Client Protocol CLIs (OpenCode,
//! Gemini CLI, Cursor, Copilot, Kimi, Qwen…), and a model on the user's
//! API connection called directly with file and shell tools in the
//! workspace. Each speaks the same `Op`s and `Event`s as the others.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_runtime::{host_tools, RuntimeEngine};

use crate::agent::event::Event;
use crate::agent::kind::EngineKind;

/// What a start needs from the conversation.
pub struct Launch<'a> {
    pub workspace: Option<&'a str>,
    pub resume: Option<&'a str>,
    /// The panel's permission mode ("default", "acceptEdits", "plan",
    /// "bypassPermissions"): Codex's sandbox and whether API tools ask.
    pub mode: &'a str,
    /// The model picked, "" for the engine's own default.
    pub model: &'a str,
    /// Makelar's data folder: its connections (the API engine's endpoint).
    pub makelar_data: Option<&'a Path>,
    /// Optional active Swarm board attached to this tab.
    pub swarm: Option<Arc<agent_runtime::swarm::SwarmBoard>>,
    /// MCP servers and skills off in this chat (tool_overrides.rs).
    pub tools_off: Vec<String>,
    /// A rewind Codex's app server does itself.
    pub codex_revert: Option<agent_runtime::codex_app_server::Revert>,
}

/// Codex's sandbox for a permission mode.
pub fn codex_sandbox(mode: &str) -> &'static str {
    match mode {
        "plan" => "read-only",
        "bypassPermissions" => "danger-full-access",
        _ => "workspace-write",
    }
}

/// Curated model presets offered in the Codex CLI model menu.
pub const CODEX_MODELS: &[(&str, &str)] = &[
    ("default", "Default model"),
    ("gpt-5.3-codex", "GPT-5.3 Codex"),
    ("gpt-5.2-codex", "GPT-5.2 Codex"),
    ("o3", "o3"),
    ("o4-mini", "o4-mini"),
    ("gpt-4.1", "GPT-4.1"),
];

/// Curated model presets for ACP CLI presets (always starts with `"default"`).
pub fn acp_model_presets(preset_id: &str) -> &'static [(&'static str, &'static str)] {
    match preset_id {
        "gemini" => &[
            ("default", "Default model"),
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
            ("gemini-2.5-flash", "Gemini 2.5 Flash"),
        ],
        "opencode" => &[
            ("default", "Default model"),
            ("anthropic/claude-sonnet-4-5", "Claude Sonnet 4.5"),
            ("openai/gpt-5.2-codex", "GPT-5.2 Codex"),
            ("deepseek/deepseek-reasoner", "DeepSeek Reasoner"),
        ],
        "copilot" => &[
            ("default", "Default model"),
            ("claude-sonnet-4.5", "Claude Sonnet 4.5"),
            ("gpt-5", "GPT-5"),
            ("gemini-2.5-pro", "Gemini 2.5 Pro"),
        ],
        "qwen" => &[
            ("default", "Default model"),
            ("qwen3-coder-plus", "Qwen3 Coder Plus"),
            ("qwen3-coder-flash", "Qwen3 Coder Flash"),
        ],
        "kimi" => &[
            ("default", "Default model"),
            ("kimi-k2", "Kimi K2"),
            ("kimi-k2-thinking", "Kimi K2 Thinking"),
        ],
        _ => &[("default", "Default model")],
    }
}

/// Loads custom CLI options from `KORUPSI_CUSTOM_CLI`, Settings ▸ Custom CLI
/// (`makelarCode.custom.*`), or `~/.korupsi/custom-cli.json`.
pub fn load_custom_options(workspace: Option<String>) -> Result<agent_runtime::custom::CustomOptions, String> {
    if let Some(raw) = std::env::var("KORUPSI_CUSTOM_CLI").ok().filter(|s| !s.trim().is_empty()) {
        let mut parts = raw.split_whitespace();
        let bin = parts.next().unwrap_or_default();
        let args: Vec<String> = parts.map(str::to_owned).collect();
        let protocol = match std::env::var("KORUPSI_CUSTOM_CLI_PROTOCOL").ok().as_deref() {
            Some("stream-json") => agent_runtime::custom::CustomProtocol::StreamJson,
            _ => agent_runtime::custom::CustomProtocol::PlainText,
        };
        return Ok(agent_runtime::custom::CustomOptions {
            binary: PathBuf::from(bin),
            args,
            env: Vec::new(),
            workspace,
            protocol,
            system_prompt: None,
        });
    }
    // Settings ▸ Custom CLI (`makelarCode.custom.*`).
    let config = crate::engine::config::EngineConfig::load(EngineKind::Custom, workspace.as_deref());
    if let Some(bin) = config.binary() {
        let protocol = match config.protocol.as_deref() {
            Some("stream-json") => agent_runtime::custom::CustomProtocol::StreamJson,
            _ => agent_runtime::custom::CustomProtocol::PlainText,
        };
        let system_prompt = style(&config, workspace.as_deref());
        return Ok(agent_runtime::custom::CustomOptions { binary: bin, args: config.args.clone(), env: config.launch_env(EngineKind::Custom), workspace, protocol, system_prompt });
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        let cfg = home.join(".korupsi").join("custom-cli.json");
        if let Ok(text) = std::fs::read_to_string(&cfg) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(bin) = v["binary"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let args = v["args"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default();
                    let env = v["env"]
                        .as_object()
                        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
                        .unwrap_or_default();
                    let protocol = match v["protocol"].as_str() {
                        Some("stream-json") => agent_runtime::custom::CustomProtocol::StreamJson,
                        _ => agent_runtime::custom::CustomProtocol::PlainText,
                    };
                    return Ok(agent_runtime::custom::CustomOptions {
                        binary: PathBuf::from(bin),
                        args,
                        env,
                        workspace,
                        protocol,
                        system_prompt: None,
                    });
                }
            }
        }
    }
    Err("Not configured: set its command in Settings ▸ Custom CLI.".into())
}

/// Starts `kind` (Codex, Api, Pi, Custom, or an ACP preset).
pub fn start(kind: EngineKind, launch: Launch, on_event: impl Fn(Event) + Send + 'static, on_exit: impl FnOnce(String, u64) + Send + 'static) -> Result<crate::engine::Engine, String> {
    // ACP and API engines call back from several threads.
    let on_event = Arc::new(Mutex::new(on_event));
    let shared_ev = Arc::clone(&on_event);
    let shared = move |e: Event| (shared_ev.lock().unwrap_or_else(|e| e.into_inner()))(e);
    let workspace = launch.workspace.map(str::to_owned);
    let resume = launch.resume.map(str::to_owned).filter(|r| !r.is_empty());
    let vault_root = launch.makelar_data.and_then(|d| d.parent());
    let model = if launch.model == "default" { "" } else { launch.model };
    let inner = match kind {
        EngineKind::Codex => {
            let config = crate::engine::config::EngineConfig::load(kind, launch.workspace);
            let install = agent_runtime::codex::locate(config.binary().as_deref())?;
            let mcp_servers = crate::mcp::active_servers_resolved(launch.workspace.map(Path::new), vault_root)
                .into_iter()
                .filter(|m| !crate::tool_overrides::server_off(&launch.tools_off, &m.name))
                .map(|m| {
                    if m.remote() && !m.url.is_empty() {
                        agent_runtime::codex::CodexMcpServer {
                            name: m.name,
                            url: Some(m.url),
                            headers: m.headers,
                            ..agent_runtime::codex::CodexMcpServer::default()
                        }
                    } else {
                        agent_runtime::codex::CodexMcpServer {
                            name: m.name,
                            command: m.command,
                            args: m.args,
                            env: m.env,
                            ..agent_runtime::codex::CodexMcpServer::default()
                        }
                    }
                })
                .chain(own_tools(&launch.tools_off).map(|(name, command, args, env)| agent_runtime::codex::CodexMcpServer { name, command, args, env, ..Default::default() }))
                .collect();
            let rehost = codex_rehost(launch.workspace)?;
            let options = agent_runtime::codex::CodexOptions {
                binary: install.binary,
                path_env: install.path_env,
                model: model.to_owned(),
                workspace,
                resume,
                sandbox: config.codex_sandbox().unwrap_or_else(|| codex_sandbox(launch.mode)).into(),
                system_prompt: style(&config, launch.workspace),
                mcp_servers,
                env: config.launch_env(kind),
                extra_args: launch_args(kind, &config, launch.workspace),
                rehost,
                // Settings ▸ Codex ▸ Live app server: Codex then
                // asks before what its sandbox doesn't allow, except in
                // the full-access mode.
                app_server: config.flag("appServer").then(|| agent_runtime::codex::AppServerLaunch {
                    approval_policy: if launch.mode == "bypassPermissions" { "never" } else { "on-request" }.into(),
                    revert: launch.codex_revert.clone(),
                }),
            };
            RuntimeEngine::Codex(agent_runtime::codex::CodexEngine::start(options, shared, on_exit)?)
        }
        EngineKind::Acp(_) => {
            let preset = kind.acp_preset().ok_or("Unknown ACP agent.")?;
            let config = crate::engine::config::EngineConfig::load(kind, launch.workspace);
            // Isolation Mode: the npm engine inside the container (put there
            // the first time it's used), its cwd the container's workspace,
            // and no MCP servers of this Mac's.
            if let Some(target) = isolation_target(launch.workspace) {
                let npm = korupsi_isolation::npm_engine(preset.id).ok_or_else(|| isolation_refusal(kind).unwrap_or_default())?;
                let program = korupsi_isolation::engine_in_container(npm.binary);
                if !target.has(&program) {
                    prepare_npm_engine(target, npm);
                    return Err(format!(
                        "{} is being put into the isolated container (the first time it downloads its npm package). Send again in a minute.",
                        preset.label
                    ));
                }
                let rehost_program = program.clone();
                let options = agent_runtime::acp::AcpGenericOptions {
                    binary: std::path::PathBuf::from(&program),
                    args: preset.default_args.iter().map(|a| (*a).to_owned()).chain(launch_args(kind, &config, launch.workspace)).collect(),
                    env: acp_env(preset, config.launch_env(kind)),
                    workspace: Some(target.workdir.clone()),
                    model: model.to_owned(),
                    resume,
                    system_prompt: style(&config, launch.workspace),
                    mcp_servers: Vec::new(),
                    rehost: Some(agent_runtime::codex::Rehost(Arc::new(move |cmd: &std::process::Command| {
                        korupsi_isolation::launch_with_account(cmd, &rehost_program, &target, preset.id)
                    }))),
                };
                RuntimeEngine::Acp(agent_runtime::acp::AcpGenericEngine::start(options, shared, on_exit)?)
            } else {
                let binary = agent_runtime::acp::locate_preset_binary(preset.id, config.path.as_deref())
                    .ok_or_else(|| format!("{} (`{}`) isn't installed. Install it: {}", preset.label, preset.binary, preset.install_hint))?;
                let mcp_servers = crate::mcp::active_servers_resolved(launch.workspace.map(Path::new), vault_root)
                    .into_iter()
                    .filter(|m| !crate::tool_overrides::server_off(&launch.tools_off, &m.name))
                    .map(|m| {
                        if m.remote() && !m.url.is_empty() {
                            agent_runtime::acp::AcpMcpEntry {
                                name: m.name,
                                transport: m.transport,
                                url: Some(m.url),
                                headers: m.headers,
                                ..agent_runtime::acp::AcpMcpEntry::default()
                            }
                        } else {
                            agent_runtime::acp::AcpMcpEntry {
                                name: m.name,
                                command: m.command,
                                args: m.args,
                                env: m.env,
                                transport: "stdio".into(),
                                ..agent_runtime::acp::AcpMcpEntry::default()
                            }
                        }
                    })
                    .chain(own_tools(&launch.tools_off).map(|(name, command, args, env)| agent_runtime::acp::AcpMcpEntry { name, command, args, env, transport: "stdio".into(), ..Default::default() }))
                    .collect();
                let options = agent_runtime::acp::AcpGenericOptions {
                    binary,
                    args: preset.default_args.iter().map(|a| (*a).to_owned()).chain(launch_args(kind, &config, launch.workspace)).collect(),
                    env: acp_env(preset, config.launch_env(kind)),
                    workspace,
                    model: model.to_owned(),
                    resume,
                    system_prompt: style(&config, launch.workspace),
                    mcp_servers,
                    rehost: None,
                };
                RuntimeEngine::Acp(agent_runtime::acp::AcpGenericEngine::start(options, shared, on_exit)?)
            }
        }
        EngineKind::Pi => {
            let data_dir = launch.makelar_data.ok_or("Pi Agent needs the plugin's data folder.")?;
            let mut settings = engine_settings(kind, Some(data_dir), launch.workspace)?;
            let config = crate::engine::config::EngineConfig::load(kind, launch.workspace);
            let thinking = config.opt("thinking");
            if !thinking.is_empty() {
                settings.thinking = thinking;
            }
            settings.custom_flags.extend(launch_args(kind, &config, launch.workspace));
            if let Some(prompt) = style(&config, launch.workspace) {
                settings.custom_flags.extend(["--append-system-prompt".to_string(), prompt]);
            }
            let key = agent_backends::keychain::resolve_key(&settings);
            let engine = agent_runtime::pi::start(
                &settings,
                key.as_deref(),
                data_dir,
                launch.workspace,
                resume.as_deref(),
                config.path.as_deref().or(settings.pi_path.as_deref()),
                shared,
                on_exit,
            )?;
            RuntimeEngine::Pi(engine)
        }
        EngineKind::Custom => {
            let opts = load_custom_options(workspace)?;
            RuntimeEngine::Custom(agent_runtime::custom::CustomEngine::start(opts, shared, on_exit)?)
        }
        EngineKind::Api => {
            let settings = engine_settings(kind, launch.makelar_data, launch.workspace)?;
            let endpoint = api_endpoint(&settings)?;
            let config = crate::engine::config::EngineConfig::load(kind, launch.workspace);
            let cwd = launch.workspace.map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            let asks = !matches!(launch.mode, "bypassPermissions");
            let mcp_servers = crate::mcp::active_servers_resolved(launch.workspace.map(Path::new), vault_root)
                .into_iter()
                .filter(|m| !crate::tool_overrides::server_off(&launch.tools_off, &m.name))
                .map(|m| {
                    if m.remote() && !m.url.is_empty() {
                        agent_runtime::mcp_client::McpServerConfig::Remote {
                            name: m.name,
                            transport: m.transport,
                            url: m.url,
                            headers: m.headers,
                        }
                    } else {
                        agent_runtime::mcp_client::McpServerConfig::Stdio {
                            name: m.name,
                            command: m.command,
                            args: m.args,
                            env: m.env,
                        }
                    }
                })
                .collect();
            let tasks = host_tools::TaskRegistry::new();
            let ev_for_tasks = Arc::clone(&on_event);
            let task_cb: host_tools::TaskEventFn = Arc::new(move |tid, desc, status, is_start| {
                let ev = if is_start {
                    Event::TaskStarted {
                        task_id: tid.to_string(),
                        tool_use_id: tid.to_string(),
                        description: desc.to_string(),
                        kind: "shell".into(),
                        backgrounded: true,
                    }
                } else {
                    Event::TaskStatus {
                        task_id: tid.to_string(),
                        status: status.to_string(),
                        output_file: None,
                    }
                };
                (ev_for_tasks.lock().unwrap_or_else(|e| e.into_inner()))(ev);
            });
            let ev_for_lines = Arc::clone(&on_event);
            let line_cb: host_tools::OutputLineFn = Arc::new(move |line| {
                (ev_for_lines.lock().unwrap_or_else(|e| e.into_inner()))(Event::SubagentStep {
                    parent: "shell".into(),
                    line: line.to_string(),
                });
            });
            let (disabled_skills, disabled_rules) = launch
                .makelar_data
                .and_then(|d| d.parent())
                .map(crate::memory::load_disabled_customizations)
                .unwrap_or_default();
            let skill_index = Arc::new(agent_runtime::skills::CustomizationIndex::discover(
                Some(&cwd),
                &disabled_skills,
                &disabled_rules,
            ));
            let sandbox_policy = agent_runtime::sandbox::SandboxPolicy::load(Some(&cwd));
            let hooks = Arc::new(agent_runtime::hooks::HookRegistry::load(Some(&cwd), true));
            let extensions = agent_runtime::ext::ExtensionBus::discover_and_load(Some(&cwd));
            let ev_for_sub = Arc::clone(&on_event);
            // Subagents ask in this chat, as it does.
            let ev_for_ask = Arc::clone(&on_event);
            let parent_events: agent_runtime::subagent::SubagentEventSink = Arc::new(move |e| (ev_for_ask.lock().unwrap_or_else(|e| e.into_inner()))(e));
            let subagent_exec = build_asking_executor(endpoint.clone(), Some(sandbox_policy.clone()), asks.then_some(parent_events));
            let subagents = agent_runtime::subagent::SubagentManager::new(
                cwd.clone(),
                "api",
                if launch.model.is_empty() { endpoint.model.clone() } else { launch.model.to_owned() },
                subagent_exec,
                Arc::new(move |e| (ev_for_sub.lock().unwrap_or_else(|e| e.into_inner()))(e)),
            );
            let host_ctx = host_tools::HostContext {
                lsp_diagnostics: Some(Arc::new(fetch_editor_diagnostics)),
                tasks: Some(Arc::clone(&tasks)),
                on_output_line: Some(line_cb),
                on_task_event: Some(task_cb),
                sandbox: Some(sandbox_policy),
                skills: Some(skill_index),
                extensions: Some(Arc::clone(&extensions)),
                isolated: isolated_tool_executor_from_env(),
            };
            let system = format!(
                "You are a coding agent working in {}. You work through tools: list_files, read_file, write_file, edit_file, append_file, delete_file, grep_search, glob_files, lsp_diagnostics, web_fetch, browser_inspect, run_command (supports background=true), manage_task, load_skill, memory_save, memory_search, invoke_subagent, list_subagents, kill_subagent, TodoWrite, AskUserQuestion, and any connected MCP or extension tools. Paths outside the working folder are refused. Read a file before editing it. Keep answers concise and state what you changed.",
                cwd.display()
            );
            let system = match style(&config, launch.workspace) {
                Some(extra) => format!("{system}\n\n{extra}"),
                None => system,
            };
            let options = agent_runtime::openai_compat::OpenAiCompatOptions {
                provider_id: endpoint.provider,
                base_url: endpoint.base_url,
                protocol: endpoint.protocol,
                api_key: endpoint.key,
                model: if launch.model.is_empty() { endpoint.model } else { launch.model.to_owned() },
                system_prompt: Some(system),
                // Its own ids count from 0 each start: a unique one keeps
                // the saved transcripts apart.
                resume_session_id: Some(resume.unwrap_or_else(|| format!("api-{}", crate::events::new_uuid()))),
                tools: Some(tools(cwd.clone(), asks, host_ctx)),
                mcp_servers,
                cwd: Some(cwd),
                asks_mcp: asks,
                tasks: Some(tasks),
                hooks: Some(hooks),
                subagents: Some(subagents),
                swarm: launch.swarm,
                extensions: Some(extensions),
                temperature: config.opt("temperature").parse().ok(),
                max_tokens: config.opt("maxTokens").parse().ok().filter(|n| *n > 0),
            };
            drop(on_exit);
            RuntimeEngine::Api(agent_runtime::openai_compat::OpenAiCompatEngine::start(options, shared)?)
        }
        other => return Err(format!("{} isn't run by the shared runtime.", other.label())),
    };
    Ok(crate::engine::Engine::Runtime(RuntimeHandle { kind, generation: inner.generation(), inner }))
}

/// A running Codex, ACP or API engine.
pub struct RuntimeHandle {
    pub kind: EngineKind,
    pub generation: u64,
    pub inner: RuntimeEngine,
}

/// The API engine's endpoint, from Makelar's active connection.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub provider: String,
    pub base_url: String,
    pub protocol: agent_runtime::openai_compat::ApiProtocol,
    pub model: String,
    pub key: Option<String>,
}

/// Makelar's settings as API Model or Pi runs on them: the connection and
/// model its own settings name (`makelarCode.api.connection` / `.model`),
/// else the connection in use.
pub fn engine_settings(kind: EngineKind, makelar_data: Option<&Path>, workspace: Option<&str>) -> Result<agent_backends::settings::Settings, String> {
    let mut settings = agent_backends::settings::Settings::load(makelar_data, workspace);
    let config = crate::engine::config::EngineConfig::load(kind, workspace);
    if let Some(name) = &config.connection {
        if !settings.activate_connection(name) {
            return Err(format!("{}'s connection “{name}” isn't saved any more: pick another in Settings ▸ Engine.", kind.label()));
        }
    }
    if let Some(model) = &config.model {
        settings.model = model.clone();
    }
    Ok(settings)
}

/// What `kind`'s settings add to its command line: the options Settings
/// shows (`config::launch_flags`, with Claude Code's permission rules), then
/// the user's own flags.
fn launch_args(kind: EngineKind, config: &crate::engine::config::EngineConfig, workspace: Option<&str>) -> Vec<String> {
    let rules = crate::local_rules::Rules::load(workspace.map(Path::new));
    let mut args = crate::engine::config::launch_flags(kind, config, &rules);
    args.extend(config.args.iter().cloned());
    args
}

/// The output style's instructions for an engine other than Claude Code.
fn style(config: &crate::engine::config::EngineConfig, workspace: Option<&str>) -> Option<String> {
    crate::engine::config::style_prompt(workspace, &config.opt("outputStyle"))
}

/// The active connection (Makelar ▸ Connections) as an endpoint; why not,
/// when there is none or it has no key (a local server needs none).
pub fn api_endpoint(settings: &agent_backends::settings::Settings) -> Result<Endpoint, String> {
    let base_url = settings.base_url.clone().filter(|u| !u.trim().is_empty()).ok_or("No API connection: add one in Makelar's settings (OpenAI, Anthropic, OpenRouter, Ollama…).")?;
    let local = ["localhost", "127.0.0.1", "0.0.0.0"].iter().any(|h| base_url.contains(h));
    let key = agent_backends::keychain::resolve_key(settings);
    if key.is_none() && !local {
        return Err(format!("No API key for {}: add it in Makelar's connection settings.", settings.active_connection.as_deref().unwrap_or("the connection")));
    }
    let protocol = if settings.api_type.as_deref() == Some("anthropic") {
        agent_runtime::openai_compat::ApiProtocol::Anthropic
    } else {
        agent_runtime::openai_compat::ApiProtocol::OpenAi
    };
    if settings.model.trim().is_empty() {
        return Err("The API connection has no model: set one in Makelar's connection settings.".into());
    }
    Ok(Endpoint { provider: settings.provider.clone(), base_url, protocol, model: settings.model.clone(), key })
}

/// Builds a cross-engine [`agent_runtime::subagent::SubagentExecutor`] used by
/// subagents, Swarm workers, and Workflow DAG stages.
/// Routes `codex` / `acp:*` requests to their native CLI adapters when
/// requested, and otherwise runs a scoped `OpenAiCompatEngine` on `endpoint`.
pub fn build_cross_engine_executor(
    endpoint: Endpoint,
    sandbox_policy: Option<agent_runtime::sandbox::SandboxPolicy>,
) -> agent_runtime::subagent::SubagentExecutor {
    build_asking_executor(endpoint, sandbox_policy, None)
}

/// As [`build_cross_engine_executor`], with `ask`: the parent chat's
/// events, when its permission mode asks. A subagent then asks
/// as its parent does: its requests show in the parent's chat, labelled
/// with its role, and wait for the answer there. None: it runs unasked
/// (workflows and swarms, which nobody watches turn by turn).
pub fn build_asking_executor(
    endpoint: Endpoint,
    sandbox_policy: Option<agent_runtime::sandbox::SandboxPolicy>,
    ask: Option<agent_runtime::subagent::SubagentEventSink>,
) -> agent_runtime::subagent::SubagentExecutor {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Arc::new(move |spec, cwd, cancelled, on_step| {
        let target_model = spec.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| endpoint.model.clone());
        let engine_id = spec.engine.as_deref().unwrap_or("api").trim().to_ascii_lowercase();

        // Cross-engine delegation to Codex CLI when explicitly requested.
        if engine_id == "codex" {
            return run_codex_once(&spec.prompt, &target_model, cwd, spec.read_only, cancelled, on_step);
        }

        // Default: scoped Direct API subagent (read-only tool filter when requested).
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        let collected = Arc::new(Mutex::new(String::new()));
        let col_ev = Arc::clone(&collected);
        let step_ev = Arc::clone(&on_step);
        let all_specs: Vec<serde_json::Value> = host_tools::specs()
            .into_iter()
            .filter(|s| !spec.read_only || host_tools::is_read_only_tool(s["name"].as_str().unwrap_or_default()))
            .collect();
        let sub_cwd = cwd.to_path_buf();
        let ctx = host_tools::HostContext {
            sandbox: sandbox_policy.clone(),
            // In Isolation Mode its tools run in the container, as its parent's do.
            isolated: isolated_tool_executor_from_env(),
            ..host_tools::HostContext::default()
        };
        let perm_cwd = cwd.to_path_buf();
        let asks = ask.is_some();
        let sub_tools = agent_runtime::openai_compat::ApiTools {
            specs: all_specs,
            call: Arc::new(move |tool, args, c| host_tools::call_with_context(tool, args, &sub_cwd, c, Some(&ctx))),
            // Never freer than its parent.
            permission: Arc::new(move |tool, args| if asks { host_tools::permission(tool, args, &perm_cwd) } else { None }),
        };
        // Its requests, as the parent shows them: (parent's id, its own).
        let (answer_tx, answer_rx) = std::sync::mpsc::channel::<(String, agent_runtime::op::Reply)>();
        let routed: Arc<Mutex<Vec<String>>> = Arc::default();
        let (parent, role, routed_ev) = (ask.clone(), spec.role.clone(), Arc::clone(&routed));
        let opts = agent_runtime::openai_compat::OpenAiCompatOptions {
            provider_id: endpoint.provider.clone(),
            base_url: endpoint.base_url.clone(),
            protocol: endpoint.protocol,
            api_key: endpoint.key.clone(),
            model: target_model,
            system_prompt: Some(format!(
                "You are a focused subagent ({}) working in {}. Complete the delegated task concisely and return concrete findings.",
                spec.role,
                cwd.display()
            )),
            tools: Some(sub_tools),
            cwd: Some(cwd.to_path_buf()),
            ..agent_runtime::openai_compat::OpenAiCompatOptions::default()
        };
        let eng = agent_runtime::openai_compat::OpenAiCompatEngine::start(opts, move |e| match e {
            Event::TextDelta(t) => {
                col_ev.lock().unwrap_or_else(|e| e.into_inner()).push_str(&t);
            }
            Event::ToolUse { name, .. } => step_ev(&format!("tool: {name}")),
            Event::PermissionRequest { request_id, tool_name, mut input, suggestions } => {
                let Some(parent) = &parent else { return };
                let shown = format!("sub-{}-{request_id}", NEXT.fetch_add(1, Ordering::Relaxed));
                let tx = answer_tx.clone();
                let own = request_id.clone();
                agent_runtime::subagent::add_answer_route(&shown, move |reply| {
                    let _ = tx.send((own.clone(), reply));
                });
                routed_ev.lock().unwrap_or_else(|e| e.into_inner()).push(shown.clone());
                if let Some(obj) = input.as_object_mut() {
                    obj.insert("_subagent".into(), serde_json::Value::String(role.clone()));
                }
                parent(Event::PermissionRequest { request_id: shown, tool_name, input, suggestions });
            }
            Event::Result { is_error, text, .. } => {
                let out = col_ev.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let final_txt = if out.trim().is_empty() { text } else { out };
                let _ = tx.send(if is_error { Err(final_txt) } else { Ok(final_txt) });
            }
            _ => {}
        })?;
        eng.send(&crate::agent::op::Op::prompt(&spec.prompt, &[])).map_err(|e| e.to_string())?;
        // Requests left unanswered when it ends are no longer asked.
        let done = |routed: &Arc<Mutex<Vec<String>>>| {
            for id in routed.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
                agent_runtime::subagent::remove_answer_route(&id);
                if let Some(parent) = &ask {
                    parent(Event::PermissionCancelled { request_id: id });
                }
            }
        };
        loop {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = eng.send(&crate::agent::op::Op::Interrupt { cancel_queued: true });
                done(&routed);
                return Err("Subagent cancelled.".into());
            }
            // The parent's answers, to it (without the label added for it).
            while let Ok((own, reply)) = answer_rx.try_recv() {
                let reply = match reply {
                    agent_runtime::op::Reply::Allow { mut input } => {
                        if let Some(obj) = input.as_object_mut() {
                            obj.remove("_subagent");
                        }
                        agent_runtime::op::Reply::Allow { input }
                    }
                    agent_runtime::op::Reply::AllowAlways { mut input, rules } => {
                        if let Some(obj) = input.as_object_mut() {
                            obj.remove("_subagent");
                        }
                        agent_runtime::op::Reply::AllowAlways { input, rules }
                    }
                    other => other,
                };
                let _ = eng.send(&crate::agent::op::Op::Answer { request_id: own, reply });
            }
            match rx.recv_timeout(std::time::Duration::from_millis(150)) {
                Ok(res) => {
                    done(&routed);
                    return res;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => {
                    done(&routed);
                    return Err("Subagent channel closed.".into());
                }
            }
        }
    })
}

/// One task for Codex CLI in `cwd` (a subagent, a workflow stage, a
/// `/boost` stage): its answer once it finishes. `read_only` keeps it to its
/// read-only sandbox. An empty `model` is Codex's default.
pub fn run_codex_once(
    prompt: &str,
    model: &str,
    cwd: &Path,
    read_only: bool,
    cancelled: &std::sync::atomic::AtomicBool,
    on_step: Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<String, String> {
    let rehost = codex_rehost(Some(&cwd.to_string_lossy()))?;
    let install = agent_runtime::codex::locate(None)?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
    let collected = Arc::new(Mutex::new(String::new()));
    let col_ev = Arc::clone(&collected);
    let step_ev = Arc::clone(&on_step);
    let opts = agent_runtime::codex::CodexOptions {
        binary: install.binary,
        path_env: install.path_env,
        model: model.to_owned(),
        workspace: Some(cwd.to_string_lossy().into_owned()),
        sandbox: if read_only { "read-only".into() } else { "workspace-write".into() },
        rehost,
        ..agent_runtime::codex::CodexOptions::default()
    };
    let tx_ev = tx.clone();
    let eng = agent_runtime::codex::CodexEngine::start(
        opts,
        move |e| match e {
            Event::TextDelta(t) => {
                step_ev(&t);
                col_ev.lock().unwrap_or_else(|e| e.into_inner()).push_str(&t);
            }
            Event::Result { is_error, text, .. } => {
                let out = col_ev.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let final_txt = if out.trim().is_empty() { text } else { out };
                let _ = tx_ev.send(if is_error { Err(final_txt) } else { Ok(final_txt) });
            }
            _ => {}
        },
        move |err, _| {
            let _ = tx.send(Err(if err.is_empty() { "Codex subagent exited.".into() } else { err }));
        },
    )?;
    eng.send(&crate::agent::op::Op::prompt(prompt, &[])).map_err(|e| e.to_string())?;
    loop {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = eng.send(&crate::agent::op::Op::Interrupt { cancel_queued: true });
            return Err("Subagent cancelled.".into());
        }
        match rx.recv_timeout(std::time::Duration::from_millis(150)) {
            Ok(res) => return res,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Err("Codex subagent channel closed.".into()),
        }
    }
}

/// Fetches active LSP diagnostics from the host editor (`editor/getDiagnostics`).
fn fetch_editor_diagnostics(path: Option<&str>) -> Result<String, String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<serde_json::Value, String>>();
    let params = match path {
        Some(p) => serde_json::json!({ "path": p }),
        None => serde_json::json!({}),
    };
    korupsi_plugin_sdk::editor::request_with("editor/getDiagnostics", params, move |res| {
        let _ = tx.send(res);
    });
    let val = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .map_err(|_| "Timed out waiting for editor diagnostics.".to_string())??;
    let items = val.as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return Ok("No active LSP diagnostics.".into());
    }
    let lines: Vec<String> = items
        .iter()
        .take(100)
        .map(|d| {
            let file = d["relativePath"].as_str().or_else(|| d["path"].as_str()).unwrap_or("?");
            let line = d["line"].as_u64().unwrap_or(0) + 1;
            let sev = d["severity"].as_str().unwrap_or("error");
            let msg = d["message"].as_str().unwrap_or_default();
            format!("{file}:{line} [{sev}] {msg}")
        })
        .collect();
    Ok(lines.join("\n"))
}

/// The API model's tools: files, search, LSP, browser, web, and commands in
/// `cwd`. Each edit, command, fetch, or browser call is asked first, unless
/// the mode bypasses.
fn tools(cwd: PathBuf, asks: bool, ctx: host_tools::HostContext) -> agent_runtime::openai_compat::ApiTools {
    let call_cwd = cwd.clone();
    agent_runtime::openai_compat::ApiTools {
        specs: host_tools::specs(),
        call: Arc::new(move |tool, args, cancelled| host_tools::call_with_context(tool, args, &call_cwd, cancelled, Some(&ctx))),
        permission: Arc::new(move |tool, args| if asks { host_tools::permission(tool, args, &cwd) } else { None }),
    }
}

/// Why `kind` can't start while Korupsi's Isolation Mode is on (the app
/// sets `KORUPSI_WORKSPACE_TRUST=isolated` when it launches a container and
/// restarts this plugin). Every engine but the API engine runs its tools on
/// this Mac, where the untrusted code would get out of the container.
pub fn isolation_refusal(kind: EngineKind) -> Option<String> {
    refusal(is_isolated(None), kind)
}

/// Whether this plugin works for an isolated session: its folder (or
/// `workspace`) has the desktop app's marker, or its environment says so.
pub fn is_isolated(workspace: Option<&str>) -> bool {
    let folder = workspace.map(str::to_owned).or_else(|| std::env::var("KORUPSI_WORKSPACE").ok());
    folder.is_some_and(|f| korupsi_isolation::read_marker(Path::new(&f)).is_some())
        || korupsi_plugin_sdk::trust::env_trust_override() == Some(korupsi_plugin_sdk::trust::WorkspaceTrust::Isolated)
}

fn refusal(isolated: bool, kind: EngineKind) -> Option<String> {
    // The API engine runs its tools in the container; Claude Code, Codex and
    // the npm ACP engines run there whole (`isolation_target`).
    let in_container = matches!(kind, EngineKind::Api | EngineKind::Claude | EngineKind::Codex | EngineKind::Antigravity) || kind.acp_preset().is_some_and(|p| korupsi_isolation::npm_engine(p.id).is_some());
    if !isolated || in_container {
        return None;
    }
    Some(format!(
        "Isolation Mode is on, and {} doesn't run inside the container yet: it would run its tools on this Mac. Switch this chat to {} or {} to work on the isolated code.",
        kind.label(),
        EngineKind::Claude.label(),
        EngineKind::Api.label()
    ))
}

/// Puts an npm engine into the engines volume, off this thread (once at a
/// time per engine): it downloads its package the first time.
fn prepare_npm_engine(target: korupsi_isolation::ContainerTarget, engine: &'static korupsi_isolation::NpmEngine) {
    static PREPARING: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    {
        let mut busy = PREPARING.lock().unwrap_or_else(|e| e.into_inner());
        if busy.contains(&engine.id) {
            return;
        }
        busy.push(engine.id);
    }
    std::thread::spawn(move || {
        if let Err(e) = korupsi_isolation::ensure_npm_engine(target.runtime.as_ref(), engine) {
            eprintln!("makelar: couldn't put {} into the container: {e}", engine.package);
        }
        PREPARING.lock().unwrap_or_else(|e| e.into_inner()).retain(|id| *id != engine.id);
    });
}

/// Puts Antigravity into the engines volume, off this thread (once at a
/// time): it downloads about 90 MB the first time.
pub fn prepare_agy(target: korupsi_isolation::ContainerTarget) {
    static PREPARING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if PREPARING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        let arch = target.runtime.probe().map(|i| i.os_arch).unwrap_or_default();
        let cache = korupsi_plugin_sdk::dirs::cache_root().unwrap_or_else(std::env::temp_dir).join("isolation-engines");
        if let Err(e) = korupsi_isolation::ensure_agy(target.runtime.as_ref(), &arch, &cache) {
            eprintln!("makelar: couldn't put Antigravity into the container: {e}");
        }
        PREPARING.store(false, std::sync::atomic::Ordering::Release);
    });
}

/// Isolation Mode: Codex run inside the container (from the engines volume
/// the app fills after Launch); `None` outside Isolation Mode.
fn codex_rehost(workspace: Option<&str>) -> Result<Option<agent_runtime::codex::Rehost>, String> {
    let Some(target) = isolation_target(workspace) else { return Ok(None) };
    if !target.has(korupsi_isolation::CODEX_IN_CONTAINER) {
        return Err("Codex isn't reachable in the isolated container yet: it's still being put there (the first time it downloads about 130 MB), or the container is restarting. Send again in a moment.".into());
    }
    Ok(Some(agent_runtime::codex::Rehost(Arc::new(move |cmd: &std::process::Command| {
        korupsi_isolation::rehost_codex(cmd, &target)
    }))))
}

/// Isolation Mode's container, for an engine that runs inside it, with
/// `workspace` (this Mac's side) standing for its `/workspace`.
pub fn isolation_target(workspace: Option<&str>) -> Option<korupsi_isolation::ContainerTarget> {
    if !is_isolated(workspace) {
        return None;
    }
    let folder = workspace.map(str::to_owned).or_else(|| std::env::var("KORUPSI_WORKSPACE").ok());
    korupsi_isolation::ContainerTarget::from_env(folder.map(std::path::PathBuf::from))
}

/// Builds a [`korupsi_isolation::ContainerToolExecutor`] when Korupsi's desktop
/// app launched an isolated container session (`KORUPSI_ISO_CONTAINER_ID`).
fn isolated_tool_executor_from_env() -> Option<Arc<korupsi_isolation::ContainerToolExecutor>> {
    // The session folder's marker first (plugin hosts started before Launch
    // never get its environment), then the environment.
    let target = isolation_target(None)?;
    let cid = target.id.0.clone();
    let workdir = target.workdir.clone();
    let sid = std::env::var("KORUPSI_ISO_SESSION_ID").unwrap_or_else(|_| "isolated".into());
    let rt = korupsi_isolation::detect_best_runtime().ok()?;
    let client = Arc::new(korupsi_isolation::IsoClient::new(
        rt.clone(),
        korupsi_isolation::ContainerId(cid),
        sid,
        workdir,
        korupsi_isolation::NetworkProfile::Offline,
    ));
    Some(Arc::new(korupsi_isolation::ContainerToolExecutor::new(rt, client)))
}

/// Korupsi's own MCP server (`makelar`: korupsi_* tools via
/// tool_search), unless it's off in this chat.
fn own_tools(tools_off: &[String]) -> Option<(String, String, Vec<String>, Vec<(String, String)>)> {
    crate::tools_mcp_server().filter(|(name, ..)| !crate::tool_overrides::server_off(tools_off, name))
}

/// An ACP agent's environment: its preset's (a registry agent's), then
/// what its settings say, which wins.
fn acp_env(preset: &agent_runtime::acp::AcpPreset, settings: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = preset.env.iter().filter(|(k, _)| !settings.iter().any(|(s, _)| s == k)).map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    env.extend(settings);
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_folders_marker_makes_it_isolated_without_any_environment() {
        let dir = std::env::temp_dir().join(format!("korupsi-marker-{}", std::process::id()));
        let plain = std::env::temp_dir().join(format!("korupsi-plain-{}", std::process::id()));
        std::fs::create_dir_all(&plain).unwrap();
        korupsi_isolation::write_marker(&dir, "cid123", "/workspace", "sid").unwrap();
        assert!(is_isolated(Some(&dir.to_string_lossy())), "a plugin host started before Launch still knows");
        assert!(!is_isolated(Some(&plain.to_string_lossy())) || korupsi_plugin_sdk::trust::env_trust_override().is_some());
        assert_eq!(korupsi_isolation::read_marker(&dir), Some(("cid123".into(), "/workspace".into())));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&plain);
    }

    #[test]
    fn isolation_refuses_every_engine_that_cant_run_in_the_container() {
        assert!(refusal(false, EngineKind::Claude).is_none());
        assert!(refusal(true, EngineKind::Api).is_none());
        assert!(refusal(true, EngineKind::Claude).is_none(), "Claude Code runs in the container");
        assert!(refusal(true, EngineKind::Codex).is_none(), "Codex runs in the container");
        assert!(refusal(true, EngineKind::Acp(0)).is_none(), "OpenCode (npm) runs in the container");
        assert!(refusal(true, EngineKind::Antigravity).is_none(), "Antigravity runs in the container");
        for kind in [EngineKind::Makelar, EngineKind::Pi, EngineKind::Custom, EngineKind::Acp(2)] {
            let why = refusal(true, kind).unwrap();
            assert!(why.contains("doesn't run inside the container") && why.contains(kind.label()), "{why}");
        }
    }

    #[test]
    fn modes_pick_codex_sandboxes() {
        assert_eq!(codex_sandbox("plan"), "read-only");
        assert_eq!(codex_sandbox("default"), "workspace-write");
        assert_eq!(codex_sandbox("acceptEdits"), "workspace-write");
        assert_eq!(codex_sandbox("bypassPermissions"), "danger-full-access");
    }

    #[test]
    fn the_api_engine_needs_a_connection_and_a_key_unless_local() {
        let mut s = agent_backends::settings::Settings::default();
        assert!(api_endpoint(&s).unwrap_err().contains("No API connection"));
        s.base_url = Some("http://127.0.0.1:11434/v1".into());
        s.model = "qwen2.5-coder:7b".into();
        let local = api_endpoint(&s).unwrap();
        assert_eq!((local.base_url.as_str(), local.model.as_str()), ("http://127.0.0.1:11434/v1", "qwen2.5-coder:7b"));
        s.api_type = Some("anthropic".into());
        assert_eq!(api_endpoint(&s).unwrap().protocol, agent_runtime::openai_compat::ApiProtocol::Anthropic);
    }
}
