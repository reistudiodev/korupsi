//! Grok Build's setup: finding the program, and the `GROK_HOME` it runs in.
//! Everything Grok would otherwise pick up from the machine (Claude's hooks,
//! telemetry, xAI's own backend) is switched off here, the same way Pi runs
//! with `--no-extensions --no-skills`.

use std::path::{Path, PathBuf};

use crate::pi::{self, Install};
use crate::settings::Settings;

/// grok placed by hand or a future build script, for development.
const DEV_GROK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ai-agent/bin/grok");

/// Holds the API key for `env_key`. Never `XAI_API_KEY`: that one makes Grok
/// talk to api.x.ai.
pub const KEY_ENV: &str = "MAKELAR_GROK_API_KEY";

/// Environment that would reroute Grok or reach a backend we didn't choose.
pub const REMOVED_ENV: &[&str] = &["XAI_API_KEY", "GROK_CONFIG", "GROK_CONFIG_PATH"];

/// Always set. An updater replacing the binary would undo the pinned version.
pub const PRIVACY_ENV: &[(&str, &str)] = &[
    ("GROK_TELEMETRY_ENABLED", "false"),
    ("GROK_TELEMETRY_TRACE_UPLOAD", "false"),
    ("GROK_TELEMETRY_MIXPANEL_ENABLED", "false"),
    ("GROK_FEEDBACK_ENABLED", "false"),
    ("GROK_DISABLE_AUTOUPDATER", "1"),
    ("GROK_CAMPAIGNS", "0"),
];

/// Who the model is, as `korupsi-prompt.ts` tells Pi's.
pub const RULES: &str = "You are Makelar Code, an expert coding assistant working inside the Korupsi code editor. \
When you finish a task, always end with a short summary for the user, in the language they wrote in: \
what you changed (each file and what changed in it), what you ran and its result, and anything left to do. \
If you changed nothing, say what you found instead. Never end your turn on a tool call without this summary.";

/// The code graph, as the model reaches it through `use_tool`.
pub const GRAPH_SERVER: &str = "code_graph";
pub const GRAPH_TOOL: &str = "lookup";

const GRAPH_RULES: &str = "To locate code (where a function, type or behavior lives, who calls it, what it calls), \
call use_tool with tool_name code_graph__lookup before grep or reading files: start with command \"find\" on the names in the task, \
then \"callers\" or \"callees\" to follow the path. After it gives a file:line range, read only that range. \
Its tool_input takes command (find, callers, callees, tests or impact) and target (a name; for impact, file paths separated by spaces). \
You don't need search_tool for it. Fall back to grep only when it returns no results.";

/// Project instructions larger than this are cut: they go with every call.
const PROJECT_RULES_LIMIT: usize = 40_000;

/// What the model is told. Grok drops `AGENTS.md` and `CLAUDE.md` from a
/// folder it doesn't trust, and trusting it would also load the project's
/// hooks and config, which Pi doesn't. So they arrive here, as they do in Pi.
pub fn rules(workspace: Option<&Path>, graph: bool) -> String {
    let mut out = RULES.to_string();
    if graph {
        out.push_str("\n\n");
        out.push_str(GRAPH_RULES);
    }
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let Some(text) = workspace.and_then(|ws| std::fs::read_to_string(ws.join(name)).ok()) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        let end = text.char_indices().nth(PROJECT_RULES_LIMIT).map_or(text.len(), |(at, _)| at);
        out.push_str(&format!("\n\nProject instructions from {name}:\n{}", text[..end].trim()));
    }
    out
}

/// Tools the panel has no use for: 24 down to 9, about 70% of the tool
/// definitions sent with every call. MCP servers need `search_tool` and
/// `use_tool`, which are how the model reaches every one of their tools.
fn agent_definition(ask_user: bool, mcp: bool, system_prompt: Option<&str>) -> String {
    let mut tools = vec![
        "scheduler_create", "scheduler_delete", "scheduler_list", "monitor", "workflow", "image_gen", "image_edit", "image_to_video",
        "reference_to_video", "enter_plan_mode", "exit_plan_mode", "todo_write", "wait_commands_or_subagents",
    ];
    if !mcp {
        tools.extend(["search_tool", "use_tool"]);
    }
    if !ask_user {
        tools.push("ask_user_question");
    }
    let mut out = format!("---\nname: makelar\ndescription: Makelar Code\ndisallowedTools: {}\n---\n", tools.join(", "));
    if let Some(prompt) = system_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        out.push('\n');
        out.push_str(prompt);
        out.push('\n');
    }
    out
}

/// What's published about a model. Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

struct Known {
    id: &'static str,
    price: Price,
    context_window: u64,
    reasoning: bool,
}

const fn known(id: &'static str, input: f64, output: f64, cache_read: f64, cache_write: f64, context_window: u64, reasoning: bool) -> Known {
    Known { id, price: Price { input, output, cache_read, cache_write }, context_window, reasoning }
}

/// The models in `settings::MODELS`, from Pi's catalog (ai/src/providers/data).
const KNOWN: &[Known] = &[
    known("deepseek-flash", 0.3, 1.2, 0.006, 0.0, 1_000_000, true),
    known("deepseek-v4-pro", 1.32, 3.96, 0.044, 0.0, 1_000_000, true),
    known("gpt-4o", 2.5, 10.0, 1.25, 0.0, 128_000, false),
    known("gemini-2.5-pro", 1.25, 10.0, 0.125, 0.0, 1_048_576, true),
    known("gemini-2.5-flash", 0.3, 2.5, 0.03, 0.0, 1_048_576, true),
    known("claude-sonnet-4-5", 3.0, 15.0, 0.3, 3.75, 200_000, true),
    known("claude-opus-4-5", 5.0, 25.0, 0.5, 6.25, 200_000, true),
];

/// Levels Grok can run, `off` meaning the model decides nothing is asked.
const LEVELS: &[&str] = &["off", "low", "medium", "high"];

/// The thinking levels to offer for this model.
pub fn thinking_levels(model: &ModelConfig) -> Vec<String> {
    let reasons = KNOWN.iter().find(|k| k.id == model.model).is_none_or(|k| k.reasoning);
    LEVELS.iter().filter(|l| reasons || **l == "off").map(|l| l.to_string()).collect()
}

/// Looks for `grok`: the path from settings, $KORUPSI_GROK, next to the
/// plugin, this repo's `ai-agent/bin`, then the login shell's PATH.
pub fn locate(custom: Option<&str>, path_env: Option<&str>) -> Result<Install, String> {
    let from_env = std::env::var("KORUPSI_GROK").ok();
    let shipped = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("bin/grok")));
    [custom.map(PathBuf::from), from_env.map(PathBuf::from), shipped, Some(PathBuf::from(DEV_GROK))]
        .into_iter()
        .flatten()
        .find(|p| pi::is_executable(p))
        .or_else(|| pi::find_in_path("grok", path_env))
        .map(|program| Install { program, prefix: Vec::new(), path_env: path_env.map(str::to_string) })
        .ok_or_else(|| "Grok Build (`grok`) isn't installed. Set `makelarCode.grokPath` to it, or choose Pi on the Welcome screen.".to_string())
}

/// The one model Grok is configured with.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelConfig {
    /// Key in `config.toml` and the `--model` argument.
    pub id: String,
    pub model: String,
    pub base_url: String,
    pub api_backend: &'static str,
    /// The thinking level, None for off.
    pub reasoning: Option<String>,
    /// When Grok compacts. Unset, it assumes 200,000.
    pub context_window: Option<u64>,
    /// None on a custom endpoint, where the price is the endpoint's own: a
    /// subscription, a proxy, a local model.
    pub price: Option<Price>,
}

/// Turns the active connection into a model. An unknown endpoint is an
/// error: without a model Grok falls back to xAI's proxy.
pub fn model_config(s: &Settings) -> Result<ModelConfig, String> {
    let default_url = match s.provider.as_str() {
        "deepseek" => Some("https://api.deepseek.com/v1"),
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com/v1"),
        "byteplus" | "ark" => Some("https://ark.ap-southeast.bytepluses.com/api/coding/v3"),
        // Grok has no Gemini backend; this is Google's OpenAI-compatible one.
        "google" | "gemini" => Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        _ => None,
    };
    let url = s
        .base_url
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
        .or(default_url)
        .ok_or_else(|| format!("Grok Build needs a base URL for “{}”. Add one to the connection.", s.provider))?;

    // BytePlus's Coding Plan fails on `messages` (missing field signature)
    // and works on `chat_completions`, whatever the connection says.
    let (base_url, api_backend) = if let Some(root) = url.find("/api/coding").filter(|_| is_byteplus(url)).map(|at| &url[..at]) {
        (format!("{root}/api/coding/v3"), "chat_completions")
    } else if s.api_type.as_deref() == Some("anthropic") || (s.api_type.is_none() && s.provider == "anthropic") {
        // Pi adds the version itself; Grok calls `<base_url>/messages`.
        (if url.ends_with("/v1") { url.to_string() } else { format!("{url}/v1") }, "messages")
    } else {
        (url.to_string(), "chat_completions")
    };
    let known = KNOWN.iter().find(|k| k.id == s.model);
    let reasoning = (s.thinking != "off" && known.is_none_or(|k| k.reasoning)).then(|| s.thinking.clone());
    let price = known.filter(|_| s.base_url.is_none()).map(|k| k.price);
    Ok(ModelConfig { id: s.model.clone(), model: s.model.clone(), base_url, api_backend, reasoning, context_window: known.map(|k| k.context_window), price })
}

fn is_byteplus(url: &str) -> bool {
    url.contains("bytepluses.com") || url.contains("volces.com")
}

/// A TOML string: JSON's escapes are a subset of a TOML basic string's.
fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

/// Where xAI's own endpoints point. A session keeps the model it was made
/// with, and loading it after that model left `config.toml` falls back to
/// Grok's default on xAI's proxy, taking the conversation with it. Nothing
/// listens here, so no fallback of any kind leaves this machine.
const NOWHERE: &str = "http://127.0.0.1:9";

/// One line in `[model.*]` per optional setting.
fn model_lines(model: &ModelConfig) -> String {
    let mut lines = String::new();
    if let Some(level) = &model.reasoning {
        let level = quoted(level);
        lines.push_str(&format!("supports_reasoning_effort = true\nreasoning_effort = {level}\nreasoning_efforts = [{level}]\n"));
    }
    if let Some(window) = model.context_window {
        lines.push_str(&format!("context_window = {window}\n"));
    }
    lines
}

/// A word for `sh`, whatever is in it: plugin folders have spaces.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The hook that sends shell commands through RTK: this plugin's own binary,
/// as Grok can't load code the way Pi's extensions do. Grok applies it before
/// asking, so the approval card shows what will run. A failing hook leaves
/// the command as it was.
pub fn rtk_hook(exe: &Path, rtk: &Path) -> String {
    format!("{} {RTK_HOOK_FLAG} {}", shell_quoted(&exe.to_string_lossy()), shell_quoted(&rtk.to_string_lossy()))
}

pub const RTK_HOOK_FLAG: &str = "--rtk-hook";
pub const GRAPH_SERVER_FLAG: &str = "--graph-mcp";

/// `config.toml`. The key is never in it, only the name of the variable
/// holding it. In `auto` nothing asks, so no rule makes Bash ask either;
/// otherwise Bash always asks, as Grok skips read-only commands by default.
pub fn config_toml(model: &ModelConfig, approval: &str, definition: &Path, extra: &Home) -> String {
    let id = quoted(&model.id);
    let mut out = format!(
        r#"[models]
default = {id}
session_summary = {id}

[endpoints]
cli_chat_proxy_base_url = "{NOWHERE}"
xai_api_base_url = "{NOWHERE}"

[model.{id}]
model = {}
name = {}
base_url = {}
env_key = "{KEY_ENV}"
api_backend = "{}"
{}
[compat.claude]
agents = false
hooks = false
mcps = false
rules = false
skills = false

[compat.cursor]
agents = false
hooks = false
mcps = false
rules = false
skills = false

[compat.codex]
hooks = false
skills = false

[features]
telemetry = "off"
feedback = false
campaigns = false
turn_summary = false
session_recap = false
image_gen = false
video_gen = false

[agent]
definition = {}

[subagents]
enabled = false

[toolset]
file_toolset = "standard"

[toolset.bash]
timeout_secs = 120
auto_background_on_timeout = false

[toolset.ask_user_question]
timeout_secs = {ASK_TIMEOUT_SECS}

[session]
load_envrc = false
"#,
        quoted(&model.model),
        quoted(&model.model),
        quoted(&model.base_url),
        model.api_backend,
        model_lines(model),
        quoted(&definition.to_string_lossy()),
    );
    if approval != "auto" {
        out.push_str("\n[permission]\nask = [\"Bash(*)\"]\n");
    }
    if let Some(command) = &extra.hook {
        out.push_str(&format!(
            "\n[[hooks.PreToolUse]]\nmatcher = \"run_terminal_command\"\nhooks = [{{ type = \"command\", command = {}, timeout = 5 }}]\n",
            quoted(command)
        ));
    }
    for server in &extra.servers {
        // The name is the table's key, and the prefix of its tools.
        let name = quoted(&server.name);
        let args: Vec<_> = server.args.iter().map(|a| quoted(a)).collect();
        out.push_str(&format!("\n[mcp_servers.{name}]\ncommand = {}\nargs = [{}]\n", quoted(&server.command), args.join(", ")));
        if !server.env.is_empty() {
            let env: Vec<_> = server.env.iter().map(|(k, v)| format!("{} = {}", quoted(k), quoted(v))).collect();
            out.push_str(&format!("env = {{ {} }}\n", env.join(", ")));
        }
    }
    out
}

/// A question waits for the user, as a question card does in Pi: a day.
const ASK_TIMEOUT_SECS: u64 = 86_400;

/// What `config.toml` and the agent definition depend on, beyond the settings.
#[derive(Debug, Default, Clone)]
pub struct Home {
    /// The RTK hook's command, when RTK is on.
    pub hook: Option<String>,
    /// The user's servers and the code graph. Grok ignores the `mcpServers`
    /// of `session/new`; it serves what's in its config.
    pub servers: Vec<McpServer>,
    /// Optional persona / memory instructions appended after the agent
    /// definition frontmatter (`makelar.md`).
    pub system_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Writes the plugin's own `GROK_HOME`, so `~/.grok` is never touched.
/// Returns the folder and the model to start with.
pub fn write_home(data_dir: &Path, s: &Settings, extra: &Home) -> Result<(PathBuf, ModelConfig), String> {
    let model = model_config(s)?;
    let home = data_dir.join("grok");
    let definition = home.join("makelar.md");
    std::fs::create_dir_all(&home).map_err(|e| format!("Can't write Grok Build's settings: {e}"))?;
    std::fs::write(&definition, agent_definition(s.ask_user, !extra.servers.is_empty(), extra.system_prompt.as_deref()))
        .map_err(|e| format!("Can't write Grok Build's settings: {e}"))?;
    std::fs::write(home.join("config.toml"), config_toml(&model, &s.approval, &definition, extra))
        .map_err(|e| format!("Can't write Grok Build's settings: {e}"))?;
    Ok((home, model))
}

/// `agent stdio` arguments. `--no-leader` keeps the agent bound to the panel,
/// so it ends with the panel.
pub fn args(model: &ModelConfig) -> Vec<String> {
    ["agent", "--no-leader", "--model", &model.id, "stdio"].map(str::to_string).into()
}

/// The environment for the process. `key` goes to `KEY_ENV` alone.
pub fn environment(s: &Settings, home: &Path, key: Option<&str>, trust_project: bool) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = s.env.iter().filter(|(k, _)| !REMOVED_ENV.contains(&k.as_str())).cloned().collect();
    env.extend(PRIVACY_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    env.push(("GROK_HOME".into(), home.to_string_lossy().into_owned()));
    if let Some(key) = key {
        env.push((KEY_ENV.into(), key.to_string()));
    }
    if trust_project {
        env.push(("GROK_FOLDER_TRUST".into(), "0".into()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> ModelConfig {
        ModelConfig { id: "m".into(), model: "m".into(), base_url: "u".into(), api_backend: "messages", reasoning: None, context_window: None, price: None }
    }

    fn settings(provider: &str, api_type: Option<&str>, base_url: Option<&str>) -> Settings {
        let mut s = Settings {
            provider: provider.into(),
            api_type: api_type.map(str::to_string),
            base_url: base_url.map(str::to_string),
            ..Settings::default()
        };
        s.model = "deepseek-v4-flash".into();
        s
    }

    #[test]
    fn byteplus_is_chat_completions_even_when_saved_as_anthropic() {
        let s = settings("anthropic", Some("anthropic"), Some("https://ark.ap-southeast.bytepluses.com/api/coding"));
        let m = model_config(&s).unwrap();
        assert_eq!(m.base_url, "https://ark.ap-southeast.bytepluses.com/api/coding/v3");
        assert_eq!(m.api_backend, "chat_completions");
    }

    #[test]
    fn messages_needs_the_version_in_the_url() {
        let s = settings("custom", Some("anthropic"), Some("https://example.com/api/"));
        let m = model_config(&s).unwrap();
        assert_eq!((m.base_url.as_str(), m.api_backend), ("https://example.com/api/v1", "messages"));
        assert_eq!(model_config(&settings("anthropic", None, None)).unwrap().base_url, "https://api.anthropic.com/v1");
    }

    #[test]
    fn an_unknown_endpoint_is_an_error_not_xais_proxy() {
        assert!(model_config(&settings("custom", None, None)).unwrap_err().contains("base URL"));
    }

    #[test]
    fn config_switches_off_what_the_machine_would_add() {
        let m = ModelConfig { base_url: "http://x/v1".into(), api_backend: "chat_completions", ..plain() };
        let toml = config_toml(&m, "ask", Path::new("/d/makelar.md"), &Home::default());
        for section in ["[compat.claude]", "[compat.cursor]", "[compat.codex]"] {
            let body = toml.split(section).nth(1).unwrap().split("\n\n").next().unwrap();
            assert!(body.contains("hooks = false") && body.contains("skills = false"), "{section}");
            assert!(!body.contains("= true"), "{section}");
        }
        for line in ["telemetry = \"off\"", "feedback = false", "campaigns = false", "load_envrc = false", "definition = \"/d/makelar.md\""] {
            assert!(toml.contains(line), "{line}");
        }
    }

    #[test]
    fn no_fallback_can_reach_xai() {
        let toml = config_toml(&ModelConfig { id: "mine".into(), ..plain() }, "ask", Path::new("/d"), &Home::default());
        assert!(toml.contains("default = \"mine\""), "a session whose model is gone gets this one");
        for key in ["cli_chat_proxy_base_url", "xai_api_base_url"] {
            assert!(toml.contains(&format!("{key} = \"{NOWHERE}\"")), "{key}");
        }
    }

    #[test]
    fn bash_asks_unless_nothing_asks() {
        let m = plain();
        for mode in ["ask", "edits"] {
            assert!(config_toml(&m, mode, Path::new("/d"), &Home::default()).contains("ask = [\"Bash(*)\"]"), "{mode}");
        }
        assert!(!config_toml(&m, "auto", Path::new("/d"), &Home::default()).contains("[permission]"));
    }

    #[test]
    fn the_key_stays_out_of_files_arguments_and_xais_variable() {
        let dir = std::env::temp_dir().join(format!("korupsi-grok-{}", std::process::id()));
        let mut s = settings("deepseek", None, None);
        s.env = vec![("XAI_API_KEY".into(), "leak".into()), ("GROK_CONFIG".into(), "{}".into()), ("KEEP".into(), "1".into())];
        let (home, model) = write_home(&dir, &s, &Home::default()).unwrap();
        let secret = "sk-very-secret";

        for file in ["config.toml", "makelar.md"] {
            assert!(!std::fs::read_to_string(home.join(file)).unwrap().contains(secret));
        }
        assert!(!args(&model).join(" ").contains(secret));

        let env = environment(&s, &home, Some(secret), false);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get(KEY_ENV), Some(secret));
        assert_eq!(get("XAI_API_KEY"), None);
        assert_eq!(get("GROK_CONFIG"), None);
        assert_eq!(get("KEEP"), Some("1"));
        assert_eq!(get("GROK_HOME"), Some(home.to_str().unwrap()));
        for (k, v) in PRIVACY_ENV {
            assert_eq!(get(k), Some(*v));
        }
        assert_eq!(get("GROK_FOLDER_TRUST"), None);
        assert_eq!(environment(&s, &home, None, true).iter().find(|(k, _)| k == "GROK_FOLDER_TRUST").map(|(_, v)| v.as_str()), Some("0"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thinking_is_off_until_chosen_and_only_where_the_model_has_it() {
        let mut s = settings("deepseek", None, None);
        s.model = "deepseek-flash".into();
        let toml = |m: &ModelConfig| config_toml(m, "ask", Path::new("/d"), &Home::default());
        assert!(!toml(&model_config(&s).unwrap()).contains("reasoning"), "off asks for nothing");
        s.thinking = "high".into();
        let on = toml(&model_config(&s).unwrap());
        assert!(on.contains("reasoning_effort = \"high\"") && on.contains("reasoning_efforts = [\"high\"]"), "{on}");
        s.model = "gpt-4o".into();
        let model = model_config(&s).unwrap();
        assert_eq!(model.reasoning, None, "gpt-4o rejects it");
        assert_eq!(thinking_levels(&model), ["off"]);
        s.model = "someones-own-model".into();
        assert_eq!(thinking_levels(&model_config(&s).unwrap()), LEVELS);
    }

    #[test]
    fn a_price_needs_the_providers_own_endpoint() {
        let mut s = settings("deepseek", None, None);
        s.model = "deepseek-flash".into();
        assert_eq!(model_config(&s).unwrap().price.unwrap().output, 1.2);
        assert_eq!(model_config(&s).unwrap().context_window, Some(1_000_000));
        s.base_url = Some("https://ark.ap-southeast.bytepluses.com/api/coding/v3".into());
        assert_eq!(model_config(&s).unwrap().price, None, "a Coding Plan isn't billed per token");
    }

    #[test]
    fn gemini_goes_through_googles_compatible_endpoint() {
        let m = model_config(&settings("google", None, None)).unwrap();
        assert_eq!((m.base_url.as_str(), m.api_backend), ("https://generativelanguage.googleapis.com/v1beta/openai", "chat_completions"));
    }

    #[test]
    fn tools_follow_the_settings() {
        let list = |ask, mcp| agent_definition(ask, mcp, None);
        assert!(!list(true, false).contains("ask_user_question"));
        assert!(list(false, false).contains("ask_user_question"), "the toggle in Settings");
        assert!(list(true, false).contains("use_tool"));
        assert!(!list(true, true).contains("use_tool"), "the only way to an MCP server");
        let with_persona = agent_definition(true, true, Some("You are Chief of Staff."));
        assert!(with_persona.ends_with("---\n\nYou are Chief of Staff.\n"));
    }

    #[test]
    fn the_rtk_hook_survives_spaces_in_paths() {
        let hook = rtk_hook(Path::new("/App Support/korupsi-agent"), Path::new("/x/it's/rtk"));
        assert_eq!(hook, r"'/App Support/korupsi-agent' --rtk-hook '/x/it'\''s/rtk'");
        let toml = config_toml(&plain(), "ask", Path::new("/d"), &Home { hook: Some(hook), ..Home::default() });
        assert!(toml.contains("[[hooks.PreToolUse]]") && toml.contains("matcher = \"run_terminal_command\""));
    }

    #[test]
    fn mcp_servers_go_in_the_config_with_their_environment() {
        let server = McpServer { name: "docs".into(), command: "npx".into(), args: vec!["-y".into(), "a b".into()], env: vec![("TOKEN".into(), "t".into())] };
        let toml = config_toml(&plain(), "ask", Path::new("/d"), &Home { servers: vec![server], ..Home::default() });
        assert!(toml.contains("[mcp_servers.\"docs\"]\ncommand = \"npx\"\nargs = [\"-y\", \"a b\"]\nenv = { \"TOKEN\" = \"t\" }\n"), "{toml}");
    }

    #[test]
    fn project_instructions_reach_the_model() {
        let dir = std::env::temp_dir().join(format!("korupsi-grok-rules-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(rules(Some(&dir), false), RULES);
        std::fs::write(dir.join("AGENTS.md"), "Use tabs.\n").unwrap();
        let text = rules(Some(&dir), true);
        assert!(text.contains("Project instructions from AGENTS.md:\nUse tabs.") && text.contains("code_graph__lookup"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_stays_bound_to_the_panel() {
        let m = ModelConfig { id: "m-1".into(), ..plain() };
        assert_eq!(args(&m), ["agent", "--no-leader", "--model", "m-1", "stdio"]);
    }
}
