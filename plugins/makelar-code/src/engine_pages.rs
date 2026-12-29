//! Settings ▸ Engine for an engine other than Claude Code: the same pages
//! Claude Code has (Model & Reasoning, Permissions, MCP Servers, Account &
//! Plan, and Customize's), filled with what that engine really offers
//! Engine settings pages. Published as data the host draws
//! as it likes: per page, sections of rows.
//!
//! A row is `{ kind, title, detail, … }`:
//! - `picker` / `toggle` / `field`: a control. It sends `action` with
//!   `send` (fixed values) and the new value as `valueKey`.
//! - `item`: a line with a `status` (`ok`, `warn`, `quiet`) and `buttons`.
//! - `na`: something this engine can't do, and why.
//!
//! Engine options save through `eng_opt` (`makelarCode.<engine>.<key>`,
//! `engine::config`); Antigravity's and Makelar's through the actions their
//! own screens use.

use std::path::Path;

use serde_json::{json, Value};

use crate::agent::kind::EngineKind;
use crate::engine::config::{output_styles, EngineConfig};
use crate::engine::runtime::{acp_model_presets, CODEX_MODELS};
use crate::state::State;

/// The pages, in the host's order (Claude Code's own are drawn from its
/// session instead).
#[cfg(test)]
pub const PAGES: &[&str] = &["engine", "model", "permissions", "mcp", "account", "plugins", "skills", "hooks", "memory", "agents", "styles"];

fn opts(list: &[(&str, &str)]) -> Value {
    list.iter().map(|(v, l)| json!([v, l])).collect()
}

fn section(title: &str, badge: &str, rows: Vec<Value>, footer: &str) -> Value {
    json!({ "title": title, "badge": badge, "rows": rows, "footer": footer })
}

fn na(title: &str, detail: &str) -> Value {
    json!({ "kind": "na", "title": title, "detail": detail })
}

fn item(title: &str, detail: &str, status: &str, buttons: Vec<Value>) -> Value {
    json!({ "kind": "item", "title": title, "detail": detail, "status": status, "buttons": buttons })
}

/// A button running a plugin action; `leave` closes Settings first.
fn button(title: &str, action: &str, leave: bool) -> Value {
    json!({ "title": title, "action": action, "leave": leave })
}

/// A button showing another engine's page of Settings (the host does it).
fn goto(title: &str, engine: &str, page: &str) -> Value {
    json!({ "title": title, "goto": { "engine": engine, "page": page } })
}

/// Controls saving `makelarCode.<engine>.<key>` (`eng_opt`).
struct Opt<'a> {
    id: String,
    config: &'a EngineConfig,
}

impl Opt<'_> {
    fn send(&self, key: &str) -> Value {
        json!({ "eng_id": self.id, "eng_key": key })
    }

    fn picker(&self, title: &str, detail: &str, key: &str, options: Value) -> Value {
        let value = self.config.opt(key);
        json!({ "kind": "picker", "title": title, "detail": detail, "action": "eng_opt", "send": self.send(key), "valueKey": "eng_value", "value": value, "options": options })
    }

    fn toggle(&self, title: &str, detail: &str, key: &str) -> Value {
        json!({ "kind": "toggle", "title": title, "detail": detail, "action": "eng_opt", "send": self.send(key), "valueKey": "eng_on", "on": self.config.flag(key) })
    }

    fn field(&self, title: &str, detail: &str, key: &str, placeholder: &str) -> Value {
        json!({ "kind": "field", "title": title, "detail": detail, "action": "eng_opt", "send": self.send(key), "valueKey": "eng_value", "value": self.config.opt(key), "placeholder": placeholder })
    }
}

/// A picker on an action of the engine's own screen (Antigravity, Makelar).
fn own_picker(title: &str, action: &str, value: &str, options: Value) -> Value {
    json!({ "kind": "picker", "title": title, "detail": "", "action": action, "send": {}, "valueKey": action, "value": value, "options": options })
}

fn own_toggle(title: &str, detail: &str, action: &str, on: bool) -> Value {
    json!({ "kind": "toggle", "title": title, "detail": detail, "action": action, "send": {}, "valueKey": action, "on": on })
}

/// Every page of `kind`, `{ page: [section…] }`.
pub fn pages(s: &State, kind: EngineKind, config: &EngineConfig) -> Value {
    let o = Opt { id: kind.id(), config };
    let mut out = serde_json::Map::new();
    out.insert("engine".into(), engine(s, kind, &o).into());
    out.insert("model".into(), model(s, kind, &o).into());
    out.insert("permissions".into(), permissions(s, kind, &o).into());
    out.insert("mcp".into(), mcp(s, kind).into());
    out.insert("account".into(), account(s, kind).into());
    out.insert("plugins".into(), vec![section("Claude Code Plugins", "", vec![na("Plugins", "Claude Code plugins load only in Claude Code chats.")], &format!("What they bring that {} can use is shared: their skills (Skills) and MCP servers (MCP Servers).", kind.label()))].into());
    out.insert("skills".into(), skills(s, kind).into());
    out.insert("hooks".into(), hooks(s, kind).into());
    out.insert("memory".into(), memory(s, kind).into());
    out.insert("agents".into(), agents(kind).into());
    out.insert("styles".into(), styles(s, kind, &o).into());
    Value::Object(out)
}

/// Engine: what launching doesn't cover (the host draws status and launch).
fn engine(s: &State, kind: EngineKind, o: &Opt) -> Vec<Value> {
    match kind {
        EngineKind::Pi | EngineKind::Api => vec![connection(s, kind, o)],
        _ => Vec::new(),
    }
}

/// Which Makelar connection API Model or Pi runs on, and its model.
fn connection(s: &State, kind: EngineKind, o: &Opt) -> Value {
    let in_use = s.makelar_settings.as_ref().and_then(|m| m.active_connection.clone()).unwrap_or_default();
    let mut options = vec![json!(["", format!("The one Makelar uses ({})", if in_use.is_empty() { "none" } else { &in_use })])];
    if let Some(m) = &s.makelar_settings {
        options.extend(m.connections.iter().map(|c| json!([c.name, c.name])));
    }
    let picker = json!({ "kind": "picker", "title": "Runs on", "detail": "", "action": "eng_opt", "send": o.send("connection"), "valueKey": "eng_value", "value": o.config.connection.clone().unwrap_or_default(), "options": options });
    let model = json!({ "kind": "field", "title": "Model", "detail": "", "action": "eng_opt", "send": o.send("model"), "valueKey": "eng_value", "value": o.config.model.clone().unwrap_or_default(), "placeholder": "The connection's model" });
    section("Connection", "", vec![picker, model, item("", "", "", vec![goto("Edit Connections…", "makelar", "engine")])], &format!("Connections, their keys and endpoints are Makelar's. {} can run on another one than Makelar does.", kind.label()))
}

fn model(s: &State, kind: EngineKind, o: &Opt) -> Vec<Value> {
    let applies = "Applies from the next message. The model menu in a chat changes it too.";
    let runtime_model = |list: &[(&str, &str)], current: String| {
        vec![
            json!({ "kind": "picker", "title": "Model", "detail": "", "action": "eng_opt", "send": o.send("model"), "valueKey": "eng_value", "value": current, "options": opts(list) }),
            json!({ "kind": "field", "title": "Other model", "detail": "A model ID the list doesn't have.", "action": "eng_opt", "send": o.send("model"), "valueKey": "eng_value", "value": "", "placeholder": "Enter saves" }),
        ]
    };
    let current_acp = || kind.acp_preset().and_then(|p| s.acp_models.get(p.id).cloned()).unwrap_or_else(|| "default".into());
    let rows: Vec<Value> = match kind {
        EngineKind::Codex => {
            let mut rows = runtime_model(CODEX_MODELS, if s.codex_model.is_empty() { "default".into() } else { s.codex_model.clone() });
            rows.push(o.picker("Reasoning effort", "model_reasoning_effort", "reasoningEffort", opts(&[("", "Default"), ("minimal", "Minimal"), ("low", "Low"), ("medium", "Medium"), ("high", "High")])));
            rows.push(o.picker("Reasoning summaries", "Shown as thinking in the chat (model_reasoning_summary).", "reasoningSummary", opts(&[("", "Default"), ("auto", "Auto"), ("concise", "Concise"), ("detailed", "Detailed"), ("none", "None")])));
            rows
        }
        EngineKind::Acp(_) => {
            let id = kind.acp_preset().map_or("", |p| p.id);
            let mut rows = runtime_model(acp_model_presets(id), current_acp());
            match id {
                "copilot" => {
                    rows.push(o.picker("Reasoning effort", "--reasoning-effort", "reasoningEffort", opts(&[("", "Default"), ("low", "Low"), ("medium", "Medium"), ("high", "High")])));
                    rows.push(o.picker("Context window", "--context", "contextTier", opts(&[("", "Default"), ("long_context", "Long context")])));
                    rows.push(o.field("Spend limit", "AI credits per conversation (--max-ai-credits).", "maxCredits", "No limit"));
                }
                "gemini" => rows.push(na("Effort", "Gemini CLI has no reasoning-level setting; Pro thinks more than Flash.")),
                _ => rows.push(na("Effort", &format!("{} takes no reasoning level when it starts.", kind.label()))),
            }
            rows
        }
        EngineKind::Api => {
            return vec![
                section(
                    "Sampling",
                    "",
                    vec![o.field("Temperature", "0 is steady, 1 is varied.", "temperature", "Model default"), o.field("Max output tokens", "The longest answer per call.", "maxTokens", "Model default (8192 on Anthropic)")],
                    "Applies from the next conversation.",
                ),
                section("Thinking", "", vec![na("Thinking level", "The API engine sends no thinking setting; pick a reasoning model on the connection.")], ""),
            ];
        }
        EngineKind::Pi => {
            vec![
                o.picker("Thinking", "--thinking", "thinking", opts(&[("", "As Makelar's setting"), ("off", "Off"), ("minimal", "Minimal"), ("low", "Low"), ("medium", "Medium"), ("high", "High"), ("xhigh", "Extra high"), ("max", "Max")])),
                item("Model", "Set on the Engine page with Pi's connection.", "", vec![goto("Open", "pi", "engine")]),
            ]
        }
        EngineKind::Antigravity => {
            let models: Vec<Value> = s.agy_model_options().iter().map(|(v, l)| json!([v, l])).collect();
            vec![
                own_picker("Model", "agy_model", &s.antigravity_model, Value::Array(models)),
                own_picker("Context window", "agy_window", &s.antigravity_window.unwrap_or(0).to_string(), opts(crate::view::AGY_WINDOWS)),
            ]
        }
        EngineKind::Makelar => {
            let Some(m) = &s.makelar_settings else { return vec![section("Model", "", vec![na("Model", "Makelar's settings couldn't be read.")], "")] };
            let thinkings: Vec<Value> = agent_backends::settings::THINKING.iter().map(|t| json!([t, crate::view::capitalized(t)])).collect();
            vec![
                item("Model", &format!("{} · on the connection in use", m.model), "", vec![goto("Edit Connections…", "makelar", "engine")]),
                own_picker("Thinking", "mk_thinking", &m.thinking, Value::Array(thinkings)),
            ]
        }
        EngineKind::Custom => vec![na("Model", "Your command picks its own model: pass it in Extra flags on the Engine page.")],
        EngineKind::Claude => Vec::new(),
    };
    vec![section("Model", "", rows, applies)]
}

/// Claude Code's permission rules, as other engines get them.
fn rules_section(s: &State, kind: EngineKind, footer: &str) -> Value {
    let rules = crate::local_rules::Rules::load(s.workspace.as_deref().map(Path::new));
    let mut rows: Vec<Value> = [("Allow", &rules.allow), ("Ask", &rules.ask), ("Deny", &rules.deny)]
        .iter()
        .flat_map(|(what, list)| list.iter().map(move |r| json!({ "kind": "item", "title": r, "detail": "", "value": what, "mono": true })))
        .collect();
    if rows.is_empty() {
        rows.push(item("No rules yet", "Everything is asked about.", "quiet", Vec::new()));
    }
    rows.push(item("", "", "", vec![goto("Edit Rules…", "claude", "permissions")]));
    let _ = kind;
    section("Rules", "shared", rows, footer)
}

fn permissions(s: &State, kind: EngineKind, o: &Opt) -> Vec<Value> {
    let label = kind.label();
    let shared_rules = format!("The same list as Claude Code's (permissions in .claude/settings.json), checked when {label} asks. Tools map onto Claude Code's names (run_command → Bash). A command that can destroy work (rm -rf, git reset --hard) is always asked about.");
    match kind {
        EngineKind::Codex => vec![
            section(
                "Mode",
                "",
                vec![
                    o.picker("New conversations start in", "Picks Codex's sandbox. With the live app server it asks before anything the sandbox doesn't allow.", "startMode", opts(&[("", "Follow the chat's mode"), ("read-only", "Read only"), ("workspace-write", "Edit in the workspace"), ("danger-full-access", "Full access")])),
                    o.toggle("Network in the sandbox", "sandbox_workspace_write.network_access", "networkAccess"),
                    o.toggle("Live app server (beta)", "One `codex app-server` per chat instead of `codex exec` per turn: Codex asks before commands and edits outside its sandbox, takes images, and rewinds its own memory. Starts with the next session.", "appServer"),
                ],
                "",
            ),
            section("Rules", "", vec![na("Allow / ask / deny rules", "Codex doesn't check these rules. Without the live app server it never asks, so use Read only for a careful chat; with it, you answer each request it makes.")], ""),
        ],
        EngineKind::Acp(_) => {
            let id = kind.acp_preset().map_or("", |p| p.id);
            let mode = match id {
                "gemini" => section(
                    "Mode",
                    "",
                    vec![
                        o.picker("New conversations start in", "--approval-mode", "startMode", opts(&[("", "Ask (default)"), ("auto_edit", "Edit automatically"), ("plan", "Plan: read only"), ("yolo", "Full access (yolo)")])),
                        o.toggle("Sandbox commands", "--sandbox: runs tools in Gemini's container or Seatbelt profile.", "sandbox"),
                        o.field("Extra folders", "--include-directories", "includeDirectories", "../shared, ~/notes"),
                    ],
                    "",
                ),
                "copilot" => section(
                    "Mode",
                    "",
                    vec![
                        o.picker("New conversations start in", "", "startMode", opts(&[("", "Ask (default)"), ("plan", "Plan (--plan)"), ("autopilot", "Autopilot (--autopilot)"), ("allow-all", "Full access (--allow-all)")])),
                        o.toggle("Assisted approval", "A safety judge reviews requests instead of approving them outright (--assisted-approval).", "assistedApproval"),
                        o.field("Folders it may reach", "--add-dir", "includeDirectories", "../shared"),
                    ],
                    "",
                ),
                _ => section("Mode", "", vec![na("Starting mode", &format!("{label} asks through the panel; it has no mode Makelar knows how to set."))], ""),
            };
            let footer = if id == "copilot" {
                "The same list as Claude Code's, also passed to Copilot as --allow-tool and --deny-tool (shell(npm:*), write(.env)), so Copilot enforces them itself.".to_string()
            } else {
                shared_rules
            };
            vec![mode, rules_section(s, kind, &footer)]
        }
        EngineKind::Api => vec![
            section("Mode", "", vec![item("Asks before edits and commands", "Unless the chat's mode is Full access. Rules below answer for you.", "ok", Vec::new())], ""),
            rules_section(s, kind, &shared_rules),
            section("Sandbox", "shared", vec![item("Command sandbox", "The workspace's sandbox policy (.korupsi/sandbox.json) limits what commands may reach.", "quiet", Vec::new())], ""),
        ],
        EngineKind::Pi => vec![section(
            "Tools",
            "",
            vec![
                na("Asking before actions", "Pi doesn't ask before a tool runs: that's how it's built."),
                o.field("Tools it may use", "--tools, e.g. read,grep,edit", "tools", "All tools"),
                o.field("Tools it may not use", "--exclude-tools, e.g. bash", "excludeTools", "None"),
            ],
            "For a careful Pi chat, leave out bash and edit. Pi's own docs suggest running it in a container for untrusted work.",
        )],
        EngineKind::Antigravity => {
            use antigravity::settings::TOOL_PERMISSIONS;
            let Some(agy) = &s.agy_settings else { return vec![section("Mode", "", vec![na("Permissions", "Antigravity's settings couldn't be read.")], "")] };
            vec![
                section(
                    "Mode",
                    "",
                    vec![
                        own_picker("Tools", "agy_tool_permission", &agy.tool_permission, opts(TOOL_PERMISSIONS)),
                        own_toggle("Files outside the workspace", "", "agy_non_workspace", agy.non_workspace_access),
                        own_toggle("Sandbox terminal commands", "", "agy_sandbox", agy.terminal_sandbox),
                    ],
                    "Antigravity's own settings.",
                ),
                rules_section(s, kind, &shared_rules),
            ]
        }
        EngineKind::Makelar => {
            let Some(m) = &s.makelar_settings else { return Vec::new() };
            vec![section("Mode", "", vec![own_picker("Edits and commands", "mk_approval", &m.approval, opts(agent_backends::settings::APPROVAL))], ""), rules_section(s, kind, &shared_rules)]
        }
        EngineKind::Custom => vec![section("Mode", "", vec![na("Permission mode", "A custom CLI runs without asking: it has no way to ask the panel. Wrap it in a script that limits what it may do.")], "")],
        EngineKind::Claude => Vec::new(),
    }
}

fn mcp(s: &State, kind: EngineKind) -> Vec<Value> {
    let label = kind.label();
    let how = match kind {
        EngineKind::Api => "Connected by the API engine itself.",
        EngineKind::Codex | EngineKind::Acp(_) => "Passed to it when a conversation starts.",
        EngineKind::Custom => return vec![section("Servers", "", vec![na("MCP servers", "A custom CLI doesn't take MCP servers from the panel.")], "")],
        EngineKind::Pi => return vec![section("Servers", "", vec![na("Shared servers", "Pi connects to the MCP servers in its own config (docs/mcp.md); the shared list isn't passed to it yet.")], "")],
        EngineKind::Antigravity | EngineKind::Makelar => return vec![section("Servers", "", vec![na("Shared servers", &format!("{label} uses its own MCP settings."))], "")],
        EngineKind::Claude => return Vec::new(),
    };
    let vault_root = s.data_dir.as_deref().and_then(|d| std::path::Path::new(d).parent().map(std::path::Path::to_path_buf));
    let mut rows: Vec<Value> = s
        .mcp_servers
        .iter()
        .map(|srv| {
            // A remote server signs in here, for every engine but Claude Code.
            let signed_in = srv.remote() && vault_root.as_deref().and_then(|r| crate::mcp_oauth::load(r, &srv.name)).is_some();
            let has_auth = srv.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
            let buttons = match (srv.remote() && !has_auth, signed_in) {
                (true, true) => vec![button("Sign Out", &format!("mcp_oauth_out:{}", srv.name), false)],
                (true, false) => vec![button("Sign In…", &format!("mcp_oauth:{}", srv.name), false)],
                _ => Vec::new(),
            };
            let detail = format!("{} · {} · {}{}", srv.scope, srv.transport, srv.target(), if signed_in { " · signed in" } else { "" });
            json!({ "kind": "item", "title": srv.name, "detail": detail, "status": if signed_in { "ok" } else { "quiet" }, "value": how, "buttons": buttons })
        })
        .collect();
    if rows.is_empty() {
        rows.push(item("No servers yet", "", "quiet", Vec::new()));
    }
    rows.push(item("", "", "", vec![goto("Add or Edit Servers…", "claude", "mcp")]));
    vec![section("Servers", "shared", rows, &format!("One list for every engine (the same as Claude Code's). {label} gets them when a conversation starts; its own connection status isn't reported back."))]
}

fn account(s: &State, kind: EngineKind) -> Vec<Value> {
    let status = s.engine_status(kind);
    let run = |what: &str| format!("eng_run:{}:{what}", kind.id());
    match kind {
        EngineKind::Codex => vec![section(
            "Account",
            "",
            vec![item(
                &status.detail,
                "codex login status · signs in with ChatGPT or an API key, in Terminal.",
                if status.ready { "ok" } else { "warn" },
                vec![button("Sign In…", &run("login"), false), button("Sign Out", &run("logout"), false), button("Update…", &run("update"), false)],
            )],
            "Plan limits show in Usage ▸ Quotas once Codex has run.",
        )],
        EngineKind::Acp(_) => {
            let preset = kind.acp_preset();
            let (sign_in, detail) = match preset.map(|p| p.id) {
                Some("copilot") => (Some("Sign In…"), "copilot login: your GitHub account."),
                Some("gemini") => (Some("Sign In…"), "Opens Gemini CLI in Terminal: pick Sign in with Google, or set GEMINI_API_KEY on the Engine page."),
                _ => (None, "Signs in through its own CLI, or with an API key in Engine ▸ Environment."),
            };
            let mut buttons = Vec::new();
            if let Some(title) = sign_in {
                buttons.push(button(title, &run("login"), false));
            }
            buttons.push(button("Update…", &run("update"), false));
            vec![
                section("Account", "", vec![item(&status.detail, detail, if status.ready { "ok" } else { "warn" }, buttons)], &format!("Update runs: {}", preset.map_or("", |p| p.update_hint))),
                section("Usage", "", vec![na("Plan usage", &format!("{} doesn't report its limits over ACP.", kind.label()))], ""),
            ]
        }
        EngineKind::Api | EngineKind::Pi | EngineKind::Makelar => vec![section(
            "Connection Key",
            "",
            vec![item(&status.detail, "API keys are kept in the system keychain.", if status.ready { "ok" } else { "warn" }, vec![goto("Open Connections…", "makelar", "engine")])],
            "A connection has no plan limits; Settings ▸ General ▸ Usage estimates the spend from the tokens used.",
        )],
        EngineKind::Antigravity => vec![section("Google Account", "", vec![item(&status.detail, "", if status.ready { "ok" } else { "warn" }, vec![goto("Open…", "antigravity", "engine")])], "Signing in, the Gemini API key and the plan's usage are on the Engine page.")],
        EngineKind::Custom => vec![section("Account", "", vec![na("Account", "A custom CLI signs in on its own.")], "")],
        EngineKind::Claude => Vec::new(),
    }
}

fn skills(s: &State, kind: EngineKind) -> Vec<Value> {
    if kind == EngineKind::Custom {
        return vec![section("Skills", "", vec![na("Skills", "A custom CLI takes no skills from the panel.")], "")];
    }
    let mut rows: Vec<Value> = s
        .custom_index
        .skills
        .iter()
        .map(|sk| {
            json!({ "kind": "toggle", "title": sk.name, "detail": format!("{} · {}", crate::view::first_sentence(&sk.description), sk.scope), "action": format!("ext_toggle_skill:{}", sk.name), "send": {}, "valueKey": "on", "on": sk.enabled })
        })
        .collect();
    if rows.is_empty() {
        rows.push(item("No skills found", "In .korupsi/skills, .agents/skills or .claude/skills.", "quiet", Vec::new()));
    }
    vec![section("Skills", "shared", rows, &format!("The same skills for every engine. {} gets the ones that are on as / commands and in its instructions.", kind.label()))]
}

fn hooks(s: &State, kind: EngineKind) -> Vec<Value> {
    match kind {
        EngineKind::Custom | EngineKind::Pi => return vec![section("Hooks", "", vec![na("Hooks", &format!("{} doesn't report its steps to the panel, so nothing can run around them.", kind.label()))], "")],
        _ => {}
    }
    let mut rows: Vec<Value> = s
        .cross_hooks
        .entries
        .iter()
        .map(|h| json!({ "kind": "item", "title": format!("{} · {}", h.event.as_str(), h.matcher.as_deref().unwrap_or("*")), "detail": h.command, "status": "", "mono": true, "value": h.source }))
        .collect();
    if rows.is_empty() {
        rows.push(item("No hooks yet", "Add them in .korupsi/hooks.json or .agents/hooks.json.", "quiet", Vec::new()));
    }
    let note = if kind == EngineKind::Codex { " Codex reports a step after it ran, so PreToolUse can't stop it." } else { "" };
    vec![section("Hooks", "shared", rows, &format!("The same hooks for every engine (~/.korupsi/hooks.json, .korupsi/hooks.json, .agents/hooks.json, .claude/settings*.json). The panel runs them when {} uses a tool or finishes.{note}", kind.label()))]
}

fn memory(s: &State, kind: EngineKind) -> Vec<Value> {
    let open = |path: &str| vec![button("Open", &format!("open_any:{path}"), true)];
    let mut rows = Vec::new();
    if let Some(user) = crate::memory::user_memory_path() {
        let path = user.to_string_lossy().into_owned();
        rows.push(item("User memory", &path, "", open(&path)));
    }
    if let Some(ws) = s.workspace.as_deref() {
        let path = crate::memory::project_memory_path(Path::new(ws)).to_string_lossy().into_owned();
        rows.push(item("Project memory", &path, "", open(&path)));
        for name in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
            let file = Path::new(ws).join(name);
            if file.is_file() {
                let path = file.to_string_lossy().into_owned();
                rows.push(item(name, "Read at the start of a chat, so conventions are written once.", "ok", open(&path)));
            }
        }
    }
    if kind == EngineKind::Custom {
        return vec![section("Instructions", "", vec![na("Memory", "A custom CLI reads its own files.")], "")];
    }
    vec![section("Instructions", "shared", rows, "Every engine reads the same memory; agents can add to it with memory_save.")]
}

fn agents(kind: EngineKind) -> Vec<Value> {
    if kind == EngineKind::Api {
        return vec![section("Agents", "", vec![item("Subagents", "API Model hands work to subagents on the same connection (invoke_subagent); they ask in this chat.", "ok", Vec::new())], "")];
    }
    let own = matches!(kind, EngineKind::Codex | EngineKind::Acp(_));
    vec![section("Agents", "", vec![na("Subagents", &format!("{} has no way to start a subagent from the panel.{}", kind.label(), if own { " Its own CLI may have its own." } else { "" }))], "")]
}

fn styles(s: &State, kind: EngineKind, o: &Opt) -> Vec<Value> {
    if matches!(kind, EngineKind::Antigravity | EngineKind::Makelar) {
        return vec![section("Output Style", "", vec![na("Output style", &format!("{} takes no extra instructions from the panel.", kind.label()))], "")];
    }
    let list: Vec<Value> = output_styles(s.workspace.as_deref()).into_iter().map(|(n, l)| json!([if n == "default" { String::new() } else { n }, l])).collect();
    let how = match kind {
        EngineKind::Codex => "Codex's developer_instructions",
        EngineKind::Acp(_) => "the ACP session's first message",
        EngineKind::Pi => "--append-system-prompt",
        _ => "the system prompt",
    };
    vec![section(
        "Output Style",
        "",
        vec![o.picker("Style", "", "outputStyle", Value::Array(list))],
        &format!("Sent as instructions when a conversation starts ({how}). Built-in styles, and the same .claude/output-styles files as Claude Code's."),
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_engine_gets_every_page() {
        let s = State::default();
        for kind in EngineKind::all().into_iter().filter(|k| *k != EngineKind::Claude) {
            let p = pages(&s, kind, &EngineConfig::default());
            for page in PAGES {
                assert!(p[*page].is_array(), "{} has {page}", kind.label());
            }
        }
        let codex = pages(&s, EngineKind::Codex, &EngineConfig::default());
        let effort = &codex["model"][0]["rows"][2];
        assert_eq!(effort["title"], "Reasoning effort");
        assert_eq!(effort["send"]["eng_key"], "reasoningEffort");
        assert_eq!(codex["permissions"][1]["rows"][0]["kind"], "na", "Codex can't check rules");
    }
}
