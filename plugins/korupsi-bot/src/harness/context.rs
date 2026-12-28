//! Composes a bot's runtime system context (`SOUL.md` + bounded `MEMORY.md` +
//! assigned `SKILL.md` index + Roster/MCP tool guidance) and writes per-bot
//! temporary runtime files (`runtime-prompt.md`, `runtime-mcp.json`).

use std::path::{Path, PathBuf};

use agent_runtime::codex::CodexMcpServer;
use agent_backends::grok::McpServer as GrokMcpServer;
use serde_json::{json, Value};

use crate::store::mcp_servers::{self, ExternalMcpServer, McpTransport};
use crate::store::roster::{self, BotConfig, BotRole};
use crate::store::skills::{self, Skill};
use crate::store::{atomic_write, Store};

/// Cap on `MEMORY.md` bytes inlined into the system prompt (:
/// first 200 lines or 24 KiB).
pub const MAX_INLINE_MEMORY_BYTES: usize = crate::harness::memory_upkeep::MAX_MEMORY_BYTES;

/// Connection info for the Harness MCP Bridge injected into bot sessions.
#[derive(Debug, Clone)]
pub struct BridgeEnv {
    pub exe: PathBuf,
    pub addr: String,
    pub token: String,
}

/// Composes the full system prompt text for `bot`.
/// Where things are, as absolute paths: the conversation's working folder, and the
/// bot's own folder with its memory and notes, which is not the working
/// folder when the conversation has one of its own.
pub fn locations_prompt(store: &Store, bot: &BotConfig) -> String {
    let own = store.bot_dir(&bot.id);
    let work = bot.cwd.clone().filter(|c| !c.trim().is_empty()).unwrap_or_else(|| own.to_string_lossy().into_owned());
    format!(
        "\n## Locations (absolute paths)\n- Working folder for this conversation: `{work}`. Put files you make here unless asked otherwise.\n- Your own folder: `{}` (`SOUL.md`, `MEMORY.md`, `notes/`). Other conversations' folders are not yours to change.\n- Write paths in full when you mention files, so they can be opened.\n",
        own.display()
    )
}

/// The project's own skills its engine doesn't load by itself (Claude Code
/// reads `.claude/skills`, Codex `.agents/skills`): name, what for, where.
fn project_skill_index(store: &Store, bot: &BotConfig) -> String {
    let cwd = bot.cwd.clone().filter(|c| !c.trim().is_empty()).map(std::path::PathBuf::from).unwrap_or_else(|| store.bot_dir(&bot.id));
    let found: Vec<_> = crate::store::native_skills::project_skills(&cwd, store.root())
        .into_iter()
        .filter(|p| !crate::store::native_skills::engine_loads(bot.engine, p.folder))
        .collect();
    if found.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n## Project Skills (from the folder you work in)\n\
         This project ships these procedures. Read a skill's `SKILL.md` only when a task matches it:\n",
    );
    let mut used = 0usize;
    for p in found.iter().take(skills::MAX_SKILL_INDEX_COUNT) {
        let slash = if p.model_only { String::new() } else { format!("`/{}` ", p.skill.slash_name()) };
        let line = format!("- {slash}(**{}**): {} — `{}`\n", p.skill.name, p.skill.description, p.skill.path.display());
        if used + line.len() > skills::MAX_SKILL_INDEX_BYTES {
            break;
        }
        used += line.len();
        out.push_str(&line);
    }
    out
}

pub fn build_system_prompt(store: &Store, bot: &BotConfig, assigned_skills: &[Skill], roster_summary: &str, skill_authoring: bool) -> String {
    let mut out = String::new();
    let soul = roster::read_soul(store, &bot.id);
    if !soul.trim().is_empty() {
        out.push_str(soul.trim());
        out.push_str("\n\n");
    }

    out.push_str(&format!(
        "## Bot Identity\n- Name: {}\n- ID: `{}`\n- Department: {}\n- Role: {}\n",
        bot.name,
        bot.id,
        bot.department,
        bot.role.label()
    ));

    out.push_str(&locations_prompt(store, bot));

    let roster_meta = roster::load_roster(store);
    if let Some((_, dept_inst)) = roster_meta
        .department_instructions
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case(&bot.department) && !v.trim().is_empty())
    {
        out.push_str(&format!("\n## Shared Department Instructions ({})\n{}\n", bot.department, dept_inst.trim()));
    }

    let team_mem = crate::harness::memory_upkeep::read_team_memory(store);
    if !team_mem.trim().is_empty() {
        out.push_str(&format!("\n## Shared Team Memory (`team-memory.md`)\n{}\n", team_mem.trim()));
    }

    let today = crate::harness::memory_upkeep::today_ymd(crate::store::now_secs());
    let mem_path = roster::memory_path(store, &bot.id);
    let mem = roster::read_memory(store, &bot.id);
    if !mem.trim().is_empty() {
        let (filtered, truncated) = crate::harness::memory_upkeep::filter_active_memory(&mem, &today);
        out.push_str(&format!("\n## Persistent Memory (`{}`)\n", mem_path.display()));
        if truncated || mem.len() > MAX_INLINE_MEMORY_BYTES {
            out.push_str("_(Older entries truncated at 200 lines / 24 KB — call `memory_read` or inspect `memory/archive.md` for full history.)_\n\n");
        }
        out.push_str(filtered.trim());
        out.push('\n');
    }

    let topics = crate::harness::memory_upkeep::list_topics(store, &bot.id);
    if !topics.is_empty() {
        out.push_str("\n## Memory Topics Index\n");
        for (tname, tpath) in topics {
            out.push_str(&format!("- `{tname}` (`{}`)\n", tpath.display()));
        }
    }

    if bot.thread_id != crate::store::threads::main_thread_id(bot) {
        let tnotes = crate::harness::memory_upkeep::read_thread_memory(store, &bot.id, &bot.thread_id);
        if !tnotes.trim().is_empty() {
            out.push_str(&format!("\n## Notes for This Thread (`{}`)\n{}\n", bot.thread_id, tnotes.trim()));
        }
    }

    out.push_str(&crate::store::about_me::prompt_block(store));
    out.push_str(&skills::format_bounded_skill_index(assigned_skills));
    out.push_str(&project_skill_index(store, bot));

    out.push_str("\n## Korupsi Bot Harness Tools (MCP `korupsi_bot`)\n");
    out.push_str("- `roster_list_bots`: inspect teammates on the roster.\n");
    out.push_str("- `roster_read_notes`: read notes/reports written by a teammate.\n");
    out.push_str("- `memory_read` / `memory_append`: read or append durable facts (`scope: \"everywhere\" | \"this_thread\"`, optional `until: \"YYYY-MM-DD\"`, or `topic`).\n");
    out.push_str("- `memory_update`: change or remove a remembered fact that is wrong or out of date, or that the person asks you to forget (applies at once with Undo). `memory_log`: a dated journal line, found again by recall instead of loaded every turn.\n");
    out.push_str("- `propose_team_memory`: update shared `team-memory.md` across the whole roster (applies at once with Undo).\n");
    out.push_str("- `attach_file`: hand the person a file you made (from your working folder) as a card in chat, instead of pasting long content.\n");
    out.push_str("- `list_room_targets` / `assignment_status` / `post_to_thread` / `retry_thread`: whom you can reach, what your delegations and timers came to, a note to another of your conversations, a failed turn run again.\n");
    out.push_str("- `decide` / `extract`: a decision model's answer with probabilities; typed values read out of text or an image.\n");
    out.push_str("- `what_changed`: what changed between two versions of a text, page or file (lines added and removed, with context).\n");
    out.push_str("- `app_settings`: Korupsi Bot's own settings, only when the person asks: find where one is, read it, or change a safe one (applies at once with Undo).\n");
    out.push_str("- `about_me`: add a fact about the person to About me, the profile every bot reads (`learn`: who they are, how they like to work, standing preferences they told you; never secrets or other people's private details), or `forget` what they ask you to forget everywhere.\n");
    out.push_str("- `list_unread_notifications` / `mark_notifications_read`: what the person missed, when they ask.\n");
    out.push_str("- `tool_result_read`: the rest of a tool result that was cut for length.\n");
    out.push_str("- `list_rooms` / `post_to_room` / `manage_room`: inspect, message, or manage multi-bot Groups/Rooms.\n");
    out.push_str("- `propose_profile` / `propose_model`: update your profile, standing instructions, working folder, or default AI (applies at once with Undo; Chiefs can pass `for_bot_id` for a teammate).\n");
    out.push_str("- `skills_list` / `skill_manage`: inspect or create/update/toggle reusable `SKILL.md` skills (applies at once with Undo).\n");
    out.push_str("- `list_threads` / `rename_thread` / `set_main_thread` / `close_thread` / `chat_folders` / `session_search`: organize your threads, folders, and search earlier conversations.\n");
    out.push_str("- `mcp_server`: list or restart external MCP servers (`action: \"list\" | \"restart\"`).\n");
    out.push_str("- `roster_delegate_task`: consult or delegate focused sub-tasks to allowed teammates on the roster and receive their results.\n");
    out.push_str("- `share`: export a bot or department as a clean template package, or import a template file/folder/GitHub URL.\n");
    out.push_str("- `trigger_info` / `trigger` / `delete_trigger`: your automations (see below).\n");
    if let Some(prof) = bot.chrome_profile.as_deref().filter(|p| !p.trim().is_empty()) {
        let kind = if crate::browser::is_builtin_profile(prof) {
            "built-in Chrome browser"
        } else {
            "My Chrome browser"
        };
        out.push_str(&format!(
            "- `browser_open` / `browser_read` / `browser_click` / `browser_type` / `browser_eval` / `browser_screenshot` / `browser_close`: drive your live {kind} directly via MCP `korupsi_bot` (prefer these when the person asks to open, scrape, or inspect live web pages; do NOT tell the person to run `/browser` or enable Chrome DevTools remote debugging when using the built-in browser).\n"
        ));
    }
    if skill_authoring {
        out.push_str("- `skill_draft`: optionally queue a draft skill for manual review if explicitly requested.\n");
    }
    if bot.role == BotRole::ChiefOfStaff {
        out.push_str("- `create_bot`: create a new specialist bot in a department you manage (applies at once with Undo).\n");
        out.push_str("- `list_team_setup` / `list_team_library`: your departments' bots and shared instructions; ready-made bots to create from.\n");
        out.push_str("- `propose_bot_deletion`: only when the person explicitly asks to delete a named teammate; posts a request card they confirm.\n");
    }
    out.push_str(AUTOMATIONS_GUIDE);
    if !roster_summary.trim().is_empty() {
        out.push_str("\n## Current Roster Snapshot\n");
        out.push_str(roster_summary.trim());
        out.push('\n');
    }
    out
}

/// When a bot sets up an automation.
const AUTOMATIONS_GUIDE: &str = "\n## Automations\n\
- Recurring work: if the person wants something done regularly (\"every Monday\", \"each morning\"), create it now \
with `trigger` action=create. No need to check with them first: it takes effect right away and they can undo it \
from this chat. Only ask when a required detail is truly missing, and then in a single short question.\n\
- Something they want done once, right now, is just a task: do it, don't schedule it.\n\
- Write the automation's instructions as a full to-do list in everyday words: the run starts fresh and knows \
nothing of this conversation.\n\
- Afterwards, tell them in a sentence or two: the schedule, with the time zone in ordinary words (\"9:00 AM \
Jakarta time on weekdays\", not a zone id), what each run does, that results show up here, and when the first \
run happens. Say \"automation\" when you talk about them.\n\
- Tools: `trigger_info` lists them and tells you the current time; `trigger` edits, pauses, resumes or runs one \
immediately; `delete_trigger` removes one, and only when the person asks.\n\
- A temporary watch whose goal has been reached should be paused before you report the task as done.\n";

/// Writes `<bot_dir>/<file_name>` (`runtime-prompt.md`) and returns its path.
fn write_prompt_file_named(store: &Store, bot_id: &str, prompt: &str, file_name: &str) -> Result<PathBuf, String> {
    let path = store.bot_dir(bot_id).join(file_name);
    atomic_write(&path, prompt.as_bytes())?;
    Ok(path)
}

/// Enabled external MCP servers that `bot` is configured to use.
pub fn effective_mcp_servers_for(store: &Store, bot: &BotConfig) -> Vec<ExternalMcpServer> {
    mcp_servers::load_servers(store)
        .into_iter()
        .filter(|s| s.enabled && (bot.use_all_mcp_servers || bot.mcp_server_ids.iter().any(|id| id == &s.id)))
        .collect()
}

/// `lane` is the engine's key, so tool calls say which conversation made them.
fn harness_bridge_env_pairs(bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Vec<(String, String)> {
    let mut pairs = vec![
        ("KORUPSI_BOT_HARNESS_ADDR".into(), bridge.addr.clone()),
        ("KORUPSI_BOT_HARNESS_TOKEN".into(), bridge.token.clone()),
        ("KORUPSI_BOT_LANE".into(), lane.to_string()),
    ];
    let disabled = crate::harness::mcp_bridge::bot_disabled_groups(bot);
    if !disabled.is_empty() {
        pairs.push(("KORUPSI_BOT_DISABLED_GROUPS".into(), disabled.join(",")));
    }
    if bot.engine == agent_runtime::RuntimeKind::Api || !bot.disabled_tool_groups.is_empty() {
        pairs.push(("KORUPSI_BOT_COMPACT_BRIDGE".into(), "1".into()));
    }
    pairs
}

/// Writes a Claude Code compatible `--mcp-config` JSON file pointing at this
/// plugin binary's `--harness-mcp` subcommand plus all enabled external MCP servers for `bot`.
pub fn write_claude_mcp_config(store: &Store, bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Result<PathBuf, String> {
    // One file per conversation: lanes of one bot start at once and each names its own lane.
    let name = if lane.is_empty() || lane == bot.id {
        "runtime-mcp.json".to_string()
    } else {
        format!("runtime-mcp-{}.json", crate::store::sanitize_slug(lane))
    };
    let path = store.bot_dir(&bot.id).join(name);
    let mut servers = serde_json::Map::new();
    let mut bot_env = serde_json::Map::new();
    for (k, v) in harness_bridge_env_pairs(bot, bridge, lane) {
        bot_env.insert(k, json!(v));
    }
    servers.insert(
        "korupsi_bot".into(),
        json!({
            "command": bridge.exe.to_string_lossy(),
            "args": ["--harness-mcp", "--bot-id", bot.id],
            "env": bot_env
        }),
    );

    for ext in effective_mcp_servers_for(store, bot) {
        if ext.id == "korupsi_bot" {
            continue;
        }
        match ext.transport {
            McpTransport::Stdio { command, args } => {
                let mut env_obj = serde_json::Map::new();
                for k in &ext.env_keys {
                    if let Some(v) = mcp_servers::get_secret(&ext.id, "env", k) {
                        env_obj.insert(k.clone(), json!(v));
                    }
                }
                servers.insert(ext.id, json!({ "command": command, "args": args, "env": env_obj }));
            }
            McpTransport::Http { url, sse } => {
                let mut hdr_obj = serde_json::Map::new();
                for k in &ext.header_keys {
                    if let Some(v) = mcp_servers::get_secret(&ext.id, "hdr", k) {
                        hdr_obj.insert(k.clone(), json!(v));
                    }
                }
                servers.insert(
                    ext.id,
                    json!({
                        "type": if sse { "sse" } else { "http" },
                        "url": url,
                        "headers": hdr_obj,
                    }),
                );
            }
        }
    }

    let doc = Value::Object({
        let mut m = serde_json::Map::new();
        m.insert("mcpServers".into(), Value::Object(servers));
        m
    });
    let json = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    atomic_write(&path, json.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Registers the `korupsi_bot` MCP bridge (including `browser_*` tools) in
/// Antigravity's `~/.gemini/config/mcp_config.json` (preserving any existing
/// user-configured MCP servers) so `agy` mounts Korupsi Bot's tools automatically.
pub fn sync_agy_mcp_config(store: &Store, bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Result<PathBuf, String> {
    let claude_cfg = write_claude_mcp_config(store, bot, bridge, lane)?;
    if cfg!(test) {
        return Ok(claude_cfg);
    }
    let claude_val: Value = serde_json::from_str(&std::fs::read_to_string(&claude_cfg).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let bot_server = claude_val["mcpServers"]["korupsi_bot"].clone();
    if bot_server.is_null() {
        return Err("Missing korupsi_bot MCP server definition.".into());
    }
    let home = korupsi_plugin_sdk::home_dir().ok_or("Could not determine home directory.")?;
    let path = home.join(".gemini").join("config").join("mcp_config.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut doc: Value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}));
    if !doc["mcpServers"].is_object() {
        doc["mcpServers"] = json!({});
    }
    if let Some(map) = doc["mcpServers"].as_object_mut() {
        map.insert("korupsi_bot".into(), bot_server);
    }
    let out = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
    atomic_write(&path, out.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(path)
}

/// Builds Grok Build MCP server entries for the Harness MCP Bridge + external stdio servers.
pub fn grok_mcp_servers(store: &Store, bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Vec<GrokMcpServer> {
    let mut out = vec![GrokMcpServer {
        name: "korupsi_bot".into(),
        command: bridge.exe.to_string_lossy().into_owned(),
        args: vec!["--harness-mcp".into(), "--bot-id".into(), bot.id.clone()],
        env: harness_bridge_env_pairs(bot, bridge, lane),
    }];
    for ext in effective_mcp_servers_for(store, bot) {
        if let McpTransport::Stdio { command, args } = ext.transport {
            let env: Vec<(String, String)> = ext
                .env_keys
                .iter()
                .filter_map(|k| mcp_servers::get_secret(&ext.id, "env", k).map(|v| (k.clone(), v)))
                .collect();
            out.push(GrokMcpServer { name: ext.id, command, args, env });
        }
    }
    out
}

/// Builds Codex CLI MCP server entries for the Harness MCP Bridge + external stdio servers.
pub fn codex_mcp_servers(store: &Store, bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Vec<CodexMcpServer> {
    let mut out = vec![CodexMcpServer {
        name: "korupsi_bot".into(),
        command: bridge.exe.to_string_lossy().into_owned(),
        args: vec!["--harness-mcp".into(), "--bot-id".into(), bot.id.clone()],
        env: harness_bridge_env_pairs(bot, bridge, lane),
        ..CodexMcpServer::default()
    }];
    for ext in effective_mcp_servers_for(store, bot) {
        if let McpTransport::Stdio { command, args } = ext.transport {
            let env: Vec<(String, String)> = ext
                .env_keys
                .iter()
                .filter_map(|k| mcp_servers::get_secret(&ext.id, "env", k).map(|v| (k.clone(), v)))
                .collect();
            out.push(CodexMcpServer { name: ext.id, command, args, env, ..CodexMcpServer::default() });
        }
    }
    out
}

/// Builds Generic ACP MCP server entries for the Harness MCP Bridge + external stdio servers.
pub fn acp_mcp_servers(store: &Store, bot: &BotConfig, bridge: &BridgeEnv, lane: &str) -> Vec<agent_runtime::acp::AcpMcpEntry> {
    let mut out = vec![agent_runtime::acp::AcpMcpEntry {
        name: "korupsi_bot".into(),
        command: bridge.exe.to_string_lossy().into_owned(),
        args: vec!["--harness-mcp".into(), "--bot-id".into(), bot.id.clone()],
        env: harness_bridge_env_pairs(bot, bridge, lane),
        ..agent_runtime::acp::AcpMcpEntry::default()
    }];
    for ext in effective_mcp_servers_for(store, bot) {
        if let McpTransport::Stdio { command, args } = ext.transport {
            let env: Vec<(String, String)> = ext
                .env_keys
                .iter()
                .filter_map(|k| mcp_servers::get_secret(&ext.id, "env", k).map(|v| (k.clone(), v)))
                .collect();
            out.push(agent_runtime::acp::AcpMcpEntry { name: ext.id, command, args, env, ..agent_runtime::acp::AcpMcpEntry::default() });
        }
    }
    out
}

/// Returns the assigned & enabled [`Skill`] records for `bot` from the global library.
pub fn assigned_skills_for(store: &Store, bot: &BotConfig) -> Vec<Skill> {
    let lib = skills::list_library(store);
    lib.into_iter().filter(|s| s.applies_to_bot(&bot.department, &bot.skill_ids)).collect()
}

/// Summarizes allowed teammates for injection into `caller`'s context.
pub fn roster_summary(bots: &[BotConfig], caller: &BotConfig) -> String {
    bots.iter()
        .filter(|b| b.id != caller.id && !b.archived && crate::store::roster::may_reach(caller, b))
        .map(|b| {
            let title = if b.title.is_empty() { b.role.label() } else { b.title.as_str() };
            format!("- `{}` ({} · {}): {}", b.id, b.name, b.department, title)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Convenience helper: prepares both the prompt text and file on disk.
#[cfg(test)]
pub fn prepare_prompt_file(store: &Store, bot: &BotConfig, all_bots: &[BotConfig], skill_authoring: bool) -> Result<(String, PathBuf), String> {
    prepare_prompt_file_with(store, bot, all_bots, skill_authoring, "", "runtime-prompt.md")
}

/// [`prepare_prompt_file`] with `extra` after the prompt, in `file_name`
/// (a run of an automation is told how a run reports).
pub fn prepare_prompt_file_with(
    store: &Store,
    bot: &BotConfig,
    all_bots: &[BotConfig],
    skill_authoring: bool,
    extra: &str,
    file_name: &str,
) -> Result<(String, PathBuf), String> {
    let skills = assigned_skills_for(store, bot);
    let summary = roster_summary(all_bots, bot);
    let mut prompt = build_system_prompt(store, bot, &skills, &summary, skill_authoring);
    prompt.push_str(extra);
    let path = write_prompt_file_named(store, &bot.id, &prompt, file_name)?;
    Ok((prompt, path))
}

/// Ensures the file path is clean for editor opening.
pub fn is_valid_path(p: &Path) -> bool {
    !p.as_os_str().is_empty() && p.exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_skills_reach_engines_that_dont_load_them_themselves() {
        let root = std::env::temp_dir().join(format!("kbot-ctx-skills-{}-{}", std::process::id(), crate::store::now_secs()));
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let md = repo.join(".claude/skills/deploy/SKILL.md");
        std::fs::create_dir_all(md.parent().unwrap()).unwrap();
        std::fs::write(&md, "---\ndescription: Deploy the site\n---\nSteps").unwrap();
        let store = Store::new(root.join("data"));
        let mut bot = BotConfig { id: "ada".into(), name: "Ada".into(), cwd: Some(repo.to_string_lossy().into_owned()), ..BotConfig::default() };
        bot.engine = agent_runtime::RuntimeKind::Claude;
        assert_eq!(project_skill_index(&store, &bot), "", "Claude Code loads .claude/skills by itself");
        bot.engine = agent_runtime::RuntimeKind::Grok;
        let index = project_skill_index(&store, &bot);
        assert!(index.contains("`/deploy`") && index.contains("Deploy the site"), "{index}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn each_conversation_gets_its_own_mcp_config_naming_its_lane() {
        let dir = std::env::temp_dir().join(format!("kbot-lane-cfg-{}", std::process::id()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let bot = BotConfig { id: "ab".into(), chrome_profile: Some("Profile 10".into()), ..BotConfig::default() };
        let bridge = BridgeEnv { exe: PathBuf::from("/bin/korupsi-bot"), addr: "/tmp/ipc".into(), token: "t".into() };
        let chat = write_claude_mcp_config(&store, &bot, &bridge, "ab").unwrap();
        let run = write_claude_mcp_config(&store, &bot, &bridge, "run:r-1").unwrap();
        assert_ne!(chat, run, "lanes starting together don't overwrite each other's file");
        let env_of = |p: &Path| serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(p).unwrap()).unwrap()["mcpServers"]["korupsi_bot"]["env"].clone();
        assert_eq!(env_of(&chat)["KORUPSI_BOT_LANE"], "ab");
        assert_eq!(env_of(&run)["KORUPSI_BOT_LANE"], "run:r-1");
        assert!(!env_of(&run)["KORUPSI_BOT_DISABLED_GROUPS"].as_str().unwrap_or_default().contains("browser"), "a bot with a Chrome profile keeps its browser tools");
        let _ = std::fs::remove_dir_all(dir);
    }
    use crate::store::now_secs;

    #[test]
    fn bounds_oversized_memory_and_includes_chief_tools() {
        let dir = std::env::temp_dir().join(format!("kbot-ctx-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let bots = roster::load_bots(&store);
        let cos = bots.iter().find(|b| b.role == BotRole::ChiefOfStaff).unwrap();
        let big = "Important fact line.\n".repeat(1200);
        roster::write_memory(&store, &cos.id, &big).unwrap();

        let (prompt, file) = prepare_prompt_file(&store, cos, &bots, true).unwrap();
        assert!(file.exists());
        assert!(prompt.contains("roster_delegate_task"));
        assert!(prompt.contains("Older entries truncated"));
        assert!(prompt.len() < big.len());

        let _ = std::fs::remove_dir_all(dir);
    }
}
