//! Runtime-agnostic Harness MCP Bridge (`korupsi-bot --harness-mcp --bot-id <id>`).
//!
//! Architecture:
//! 1. The running `korupsi-bot` plugin creates a private local IPC spool directory
//!    under `$TMPDIR` (`0700` on Unix) watched by [`BridgeServer`], guarded by
//!    a random 256-bit bearer token passed via `KORUPSI_BOT_HARNESS_TOKEN`.
//! 2. Using atomic file-based RPC (write `.tmp` → rename to `.req.json`, reply
//!    at `.res.json`) avoids opening any TCP port, never triggers OS firewall
//!    prompts, never hits macOS `SUN_LEN` limits, and works identically on
//!    macOS, Linux, Windows, and strict kernel sandboxes.
//! 3. Each launched bot CLI (Claude Code, Grok Build, Codex, etc.) receives an
//!    MCP server entry invoking `<self-exe> --harness-mcp --bot-id <id>`,
//!    translating standard MCP JSON-RPC 2.0 (`initialize`, `tools/list`,
//!    `tools/call`) into authenticated calls to [`BridgeServer`].

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::store::atomic_write;

/// Handler callback invoked by [`BridgeServer`] for each authenticated tool call.
/// `(bot_id, lane, tool, args)`; `lane` is the calling conversation's engine key (`KORUPSI_BOT_LANE`), empty when unknown.
pub type ToolDispatch = Arc<dyn Fn(&str, &str, &str, Value) -> Result<String, String> + Send + Sync>;

static DIR_SEQ: AtomicU64 = AtomicU64::new(1);
static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

/// Local IPC server embedded in the `korupsi-bot` plugin process.
pub struct BridgeServer {
    /// Path to the private IPC spool directory (passed as `KORUPSI_BOT_HARNESS_ADDR`).
    pub addr: String,
    pub token: String,
    dir: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl BridgeServer {
    pub fn start(dispatch: ToolDispatch) -> Result<Self, String> {
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("kbot-ipc-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create harness IPC folder: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }

        let token = generate_token();
        let expected_token = token.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let watch_dir = dir.clone();

        std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                let Ok(entries) = fs::read_dir(&watch_dir) else {
                    break;
                };
                let mut found_any = false;
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if !name.ends_with(".req.json") {
                        continue;
                    }
                    found_any = true;
                    // Claim request atomically by renaming to `.busy.json` before spawning worker.
                    let stem = name.trim_end_matches(".req.json").to_string();
                    let busy_path = watch_dir.join(format!("{stem}.busy.json"));
                    if fs::rename(&path, &busy_path).is_err() {
                        continue;
                    }
                    let res_path = watch_dir.join(format!("{stem}.res.json"));
                    let dispatch = dispatch.clone();
                    let expected = expected_token.clone();
                    std::thread::spawn(move || {
                        let raw = fs::read_to_string(&busy_path).unwrap_or_default();
                        let _ = fs::remove_file(&busy_path);
                        let reply = process_request(&raw, &expected, &dispatch);
                        let _ = atomic_write(&res_path, reply.to_string().as_bytes());
                    });
                }
                if !found_any {
                    std::thread::sleep(Duration::from_millis(8));
                }
            }
        });

        Ok(Self { addr: dir.to_string_lossy().into_owned(), token, dir, stop })
    }
}

fn process_request(raw: &str, expected_token: &str, dispatch: &ToolDispatch) -> Value {
    match serde_json::from_str::<Value>(raw.trim()) {
        Ok(v) => {
            let token = v["token"].as_str().unwrap_or_default();
            if !constant_time_eq(token.as_bytes(), expected_token.as_bytes()) {
                json!({ "ok": false, "error": "Unauthorized harness token" })
            } else {
                let bot_id = v["botId"].as_str().unwrap_or_default();
                let lane = v["lane"].as_str().unwrap_or_default();
                let tool = v["tool"].as_str().unwrap_or_default();
                let args = v.get("args").cloned().unwrap_or(Value::Null);
                match dispatch(bot_id, lane, tool, args) {
                    Ok(text) => json!({ "ok": true, "result": text }),
                    Err(err) => json!({ "ok": false, "error": err }),
                }
            }
        }
        Err(e) => json!({ "ok": false, "error": format!("Invalid JSON: {e}") }),
    }
}

/// Invokes a tool on [`BridgeServer`] from a `--harness-mcp` subprocess.
pub fn call_bridge(addr: &str, token: &str, bot_id: &str, tool: &str, args: Value) -> Result<String, String> {
    // Which of the bot's conversations is calling (its engine's key).
    call_bridge_in_lane(addr, token, bot_id, &std::env::var("KORUPSI_BOT_LANE").unwrap_or_default(), tool, args)
}

/// [`call_bridge`] from the conversation `lane`.
fn call_bridge_in_lane(addr: &str, token: &str, bot_id: &str, lane: &str, tool: &str, args: Value) -> Result<String, String> {
    let dir = Path::new(addr);
    if !dir.is_dir() {
        return Err(format!("Korupsi Bot harness IPC directory not found ({addr})."));
    }
    let id = format!("r-{}-{}", std::process::id(), REQ_SEQ.fetch_add(1, Ordering::Relaxed));
    let req_path = dir.join(format!("{id}.req.json"));
    let res_path = dir.join(format!("{id}.res.json"));

    let payload = json!({
        "token": token,
        "botId": bot_id,
        "lane": lane,
        "tool": tool,
        "args": args,
    });
    atomic_write(&req_path, payload.to_string().as_bytes())?;

    // Wait up to 10 minutes (delegated turns can run multi-step agent tasks).
    let deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < deadline {
        if res_path.exists() {
            if let Ok(raw) = fs::read_to_string(&res_path) {
                let _ = fs::remove_file(&res_path);
                let resp: Value = serde_json::from_str(raw.trim()).map_err(|e| format!("Bad harness reply: {e}"))?;
                return if resp["ok"].as_bool() == Some(true) {
                    Ok(resp["result"].as_str().unwrap_or_default().to_string())
                } else {
                    Err(resp["error"].as_str().unwrap_or("Harness tool failed").to_string())
                };
            }
        }
        if !dir.exists() {
            return Err("Korupsi Bot harness stopped before answering.".into());
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let _ = fs::remove_file(&req_path);
    Err("Timed out waiting for Korupsi Bot harness.".into())
}

/// Entrypoint for `korupsi-bot --harness-mcp --bot-id <id>`: speaks MCP JSON-RPC
/// 2.0 on stdin/stdout and forwards `tools/call` to the running plugin harness.
pub fn run_mcp_stdio_bridge(bot_id: &str) {
    let addr = std::env::var("KORUPSI_BOT_HARNESS_ADDR").unwrap_or_default();
    let token = std::env::var("KORUPSI_BOT_HARNESS_TOKEN").unwrap_or_default();
    let compact = std::env::var("KORUPSI_BOT_COMPACT_BRIDGE").is_ok_and(|v| v == "1");
    let disabled: Vec<String> = std::env::var("KORUPSI_BOT_DISABLED_GROUPS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line in BufReader::new(stdin.lock()).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(resp) = handle_mcp_request_filtered(&req, compact, &disabled, |tool, args| call_bridge(&addr, &token, bot_id, tool, args)) else {
            continue;
        };
        if writeln!(stdout, "{resp}").is_err() || stdout.flush().is_err() {
            break;
        }
    }
}

/// Pure MCP JSON-RPC 2.0 request handler (also directly unit-testable).
#[cfg(test)]
pub fn handle_mcp_request(req: &Value, invoke: impl FnOnce(&str, Value) -> Result<String, String>) -> Option<Value> {
    handle_mcp_request_filtered(req, false, &[], invoke)
}

pub fn handle_mcp_request_filtered(
    req: &Value,
    compact: bool,
    disabled_groups: &[String],
    invoke: impl FnOnce(&str, Value) -> Result<String, String>,
) -> Option<Value> {
    let method = req["method"].as_str().unwrap_or_default();
    let id = req.get("id")?.clone();
    if id.is_null() && method.starts_with("notifications/") {
        return None;
    }
    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "kbot-harness", "version": "0.1.0" }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": filtered_tool_definitions(compact, disabled_groups) }
        })),
        "tools/call" => {
            let params = &req["params"];
            let name = params["name"].as_str().unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match invoke(name, args) {
                Ok(text) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                })),
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }
                })),
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        })),
    }
}

/// Optional tool groups that can be switched off per bot.
pub const OPTIONAL_TOOL_GROUPS: &[(&str, &str)] = &[
    ("memory", "Memory & Recall"),
    ("research", "Search & Transcripts"),
    ("images", "Image Generation & Editing"),
    ("pages", "Interactive Cards, HTML & Apps"),
    ("data", "CSV / SQL Data Viewer"),
    ("meetings", "Voice, TTS & Meetings"),
    ("email", "Connected Apps & Email"),
];

pub fn tool_group_of(name: &str) -> &'static str {
    match name {
        "memory_read" | "memory_append" | "memory_update" | "memory_log" | "roster_read_notes" | "propose_team_memory" | "about_me" => "memory",
        "session_search" => "research",
        "generate_image" | "edit_image" => "images",
        "create_options_card" | "show_widget" | "show_html" | "publish_netlify" => "pages",
        "view_data_table" => "data",
        "send_voice_note" | "speak_reply" => "meetings",
        "composio_action" => "email",
        n if n.starts_with("browser_") => "browser",
        _ => "core",
    }
}

pub fn is_core_tool(name: &str) -> bool {
    matches!(
        name,
        "roster_list_bots"
            | "tool_result_read"
            | "attach_file"
            | "assignment_status"
            | "list_room_targets"
            | "roster_delegate_task"
            | "memory_read"
            | "memory_update"
            | "memory_append"
            | "propose_profile"
            | "propose_model"
            | "skills_list"
            | "skill_manage"
            | "trigger_info"
            | "trigger"
            | "delete_trigger"
            | "find_tool"
            | "use_tool"
    )
}

/// The tool groups off for `bot`: the ones it switched off, plus the
/// browser tools unless it has a Chrome profile to browse in.
pub fn bot_disabled_groups(bot: &crate::store::roster::BotConfig) -> Vec<String> {
    let mut groups = bot.disabled_tool_groups.clone();
    if bot.chrome_profile.as_deref().is_none_or(|p| p.trim().is_empty()) {
        groups.push("browser".into());
    }
    groups
}

pub fn is_tool_allowed(name: &str, disabled_groups: &[String]) -> bool {
    let g = tool_group_of(name);
    g == "core" || !disabled_groups.iter().any(|d| d.eq_ignore_ascii_case(g))
}

pub fn filtered_tool_definitions(compact: bool, disabled_groups: &[String]) -> Value {
    let all = tool_definitions();
    let Some(arr) = all.as_array() else { return all };
    let filtered: Vec<Value> = arr
        .iter()
        .filter(|t| {
            let name = t["name"].as_str().unwrap_or_default();
            is_tool_allowed(name, disabled_groups) && (!compact || is_core_tool(name))
        })
        .cloned()
        .collect();
    Value::Array(filtered)
}

/// Searches secondary/all allowed Korupsi Bot tools by keyword (`find_tool` in Compact Bridge).
pub fn search_catalog_tools(query: &str, disabled_groups: &[String]) -> Vec<Value> {
    let all = tool_definitions();
    let Some(arr) = all.as_array() else { return Vec::new() };
    let terms: Vec<String> = query
        .split_whitespace()
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    arr.iter()
        .filter(|t| {
            let name = t["name"].as_str().unwrap_or_default();
            if matches!(name, "find_tool" | "use_tool") || !is_tool_allowed(name, disabled_groups) {
                return false;
            }
            if terms.is_empty() {
                return true;
            }
            let hay = format!(
                "{} {} {}",
                name.to_ascii_lowercase(),
                tool_group_of(name),
                t["description"].as_str().unwrap_or_default().to_ascii_lowercase()
            );
            terms.iter().any(|term| hay.contains(term))
        })
        .cloned()
        .collect()
}

/// The built-in MCP tools Korupsi Bot gives every engine.
pub fn tool_definitions() -> Value {
    Value::Array(vec![
        json!({
            "name": "tool_result_read",
            "description": "Read the rest of a tool result that was cut for length, using the id and offset from its notice. Returns at most 16,000 characters, only results this conversation got in the last day. Use it only when the cut part matters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "The id in the cut result's notice." },
                    "offset": { "type": "integer", "minimum": 0, "description": "Where to read from, in characters (from the notice)." }
                },
                "required": ["id", "offset"]
            }
        }),
        json!({
            "name": "roster_list_bots",
            "description": "List bots on the Korupsi Bot roster with their IDs, departments, roles, and busy/idle status.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "roster_delegate_task",
            "description": "Delegate a focused sub-task to another specialist bot on the roster and wait for its summary result.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_bot_id": { "type": "string", "description": "The ID or slug of the teammate bot (from roster_list_bots)." },
                    "prompt": { "type": "string", "description": "Clear, self-contained task prompt with acceptance criteria." }
                },
                "required": ["target_bot_id", "prompt"]
            }
        }),
        json!({
            "name": "roster_read_notes",
            "description": "Read a teammate bot's MEMORY.md and shared Markdown notes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string", "description": "Teammate bot ID." }
                },
                "required": ["bot_id"]
            }
        }),
        json!({
            "name": "memory_read",
            "description": "Read your own persistent MEMORY.md file.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "memory_append",
            "description": "Append a concise, durable takeaway to your persistent MEMORY.md (`scope: \"everywhere\"`), your current 1:1 thread notes (`scope: \"this_thread\"`), or a named topic file (`topic`). Secrets are automatically redacted and overflow auto-archives.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "Concise bullet or topic Markdown to remember." },
                    "scope": { "type": "string", "enum": ["everywhere", "this_thread"] },
                    "until": { "type": "string", "description": "Optional YYYY-MM-DD expiry date." },
                    "topic": { "type": "string", "description": "Optional topic slug to save under `memory/<topic>.md`." }
                },
                "required": ["note"]
            }
        }),
        json!({
            "name": "propose_team_memory",
            "description": "Append or update shared `team-memory.md` visible to every bot on the roster (applies at once with Undo in chat).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "note": { "type": "string", "description": "Concise team-wide fact to append." },
                    "full_markdown": { "type": "string", "description": "Optional full replacement for `team-memory.md`." }
                }
            }
        }),
        json!({
            "name": "list_rooms",
            "description": "List multi-bot Groups / Rooms, their members, lead bot, routing mode, and held status.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "post_to_room",
            "description": "Post a message or status update into a multi-bot Group / Room.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "room_id": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["room_id", "message"]
            }
        }),
        json!({
            "name": "manage_room",
            "description": "Create a multi-bot Group / Room, change its responder routing mode (`mention`, `lead`, `everyone`, `auto`), or set its bulletin (`set_bulletin`: the group's goal and standing instructions, pinned above the group chat and sent with every turn; an empty `bulletin` clears it).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "set_mode", "set_bulletin"] },
                    "bulletin": { "type": "string", "description": "set_bulletin: the new bulletin text." },
                    "room_id": { "type": "string" },
                    "name": { "type": "string" },
                    "members": { "type": "array", "items": { "type": "string" } },
                    "lead_bot_id": { "type": "string" },
                    "mode": { "type": "string", "enum": ["mention", "lead", "everyone", "auto"] },
                    "shared_instructions": { "type": "string" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "propose_profile",
            "description": "Update your own profile (name, title, working folder, or SOUL.md standing instructions) immediately with an Undo button in chat. A Chief of Staff may also pass `for_bot_id` to update a teammate.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "for_bot_id": { "type": "string", "description": "Optional teammate bot ID (Chief of Staff only)." },
                    "name": { "type": "string" },
                    "title": { "type": "string" },
                    "cwd": { "type": "string", "description": "Working folder path (empty string clears override)." },
                    "instructions": { "type": "string", "description": "New full SOUL.md instructions." }
                }
            }
        }),
        json!({
            "name": "propose_model",
            "description": "Change your default AI engine, model, or reasoning effort immediately with an Undo button in chat. A Chief of Staff may pass `for_bot_id`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "for_bot_id": { "type": "string", "description": "Optional teammate bot ID (Chief of Staff only)." },
                    "engine": { "type": "string", "enum": ["claude", "codex", "grok", "antigravity", "acp", "api", "custom"] },
                    "model": { "type": "string" },
                    "effort": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "skills_list",
            "description": "List skills in the library and whether each is enabled and assigned to you.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "skill_manage",
            "description": "Create, update, enable, disable, or delete a reusable SKILL.md skill. Applies at once with an Undo button in chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "update", "enable", "disable", "delete"] },
                    "name": { "type": "string", "description": "Skill slug or name." },
                    "description": { "type": "string", "description": "One-line trigger description." },
                    "body": { "type": "string", "description": "Markdown instructions." }
                },
                "required": ["action", "name"]
            }
        }),
        json!({
            "name": "list_threads",
            "description": "List your conversation threads, folders, and which thread is open or designated as your main thread.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "rename_thread",
            "description": "Rename one of your conversation threads (defaults to the open thread).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string" },
                    "title": { "type": "string" }
                },
                "required": ["title"]
            }
        }),
        json!({
            "name": "set_main_thread",
            "description": "Designate one of your threads as your main thread (default destination for automation reports).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string" }
                },
                "required": ["thread_id"]
            }
        }),
        json!({
            "name": "close_thread",
            "description": "Mark a finished conversation thread as closed (or reopen it with closed=false).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string" },
                    "closed": { "type": "boolean" }
                }
            }
        }),
        json!({
            "name": "chat_folders",
            "description": "Organize your threads into folders (`action`: list, create, rename, delete, move_thread). Deleting a folder keeps its threads.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "rename", "delete", "move_thread"] },
                    "folder_id": { "type": "string" },
                    "name": { "type": "string" },
                    "thread_id": { "type": "string" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "attach_file",
            "description": "Hand the person a file you made: it appears in this chat as a card they can open or show in Finder. The file must be in your working folder or your own folder (relative paths start in the working folder), at most 100 MB; a copy is kept as it is now. Use it for deliverables (a report, a CSV, an image) instead of pasting long content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "caption": { "type": "string", "description": "A line about the file, shown with it." }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "decide",
            "description": "Ask a decision model typed questions about some state (\"Is this build failure flaky?\", \"Which teammate fits?\"); it answers each with one option and probabilities, and cannot act. Questions without options are yes/no.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": { "type": "string", "description": "What the decision is about: the facts, logs or text." },
                    "questions": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": { "question": { "type": "string" }, "options": { "type": "array", "items": { "type": "string" } } },
                            "required": ["question"]
                        }
                    }
                },
                "required": ["state", "questions"]
            }
        }),
        json!({
            "name": "app_settings",
            "description": "Korupsi Bot's own settings. Only when the person asks about or for a setting. `find` (optional `query`) lists the settable ones with their values and where they are in the app, and the ones only the person may change; `get` reads one `key`; `set` changes one `key` to `value` at once, with Undo in the chat. Never change a setting the person didn't ask for.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["find", "get", "set"] },
                    "query": { "type": "string" },
                    "key": { "type": "string" },
                    "value": { "description": "set: the new value (true/false, a number, or one of the allowed words)." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "about_me",
            "description": "About me: the person's profile, which every bot reads in its prompt. `learn` adds one fact the person told you about themselves (who they are, their work, how they like to work, standing preferences); never secrets, health details or other people's private matters. `forget` removes learned facts that mention `fact` and keeps any bot from learning them again; use it when the person asks to be forgotten about something. `remember_again` lifts such a block.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["learn", "forget", "remember_again"] },
                    "fact": { "type": "string", "description": "learn: one short fact. forget / remember_again: the word or name to forget." }
                },
                "required": ["action", "fact"]
            }
        }),
        json!({
            "name": "what_changed",
            "description": "What changed between two versions of a text, page or file: counts of lines added and removed, then each change with a line around it. Give `before` and `after` as text, or `before_path` / `after_path` (relative to your working folder). Use it to tell the person what is new, instead of comparing by eye.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "before": { "type": "string" },
                    "after": { "type": "string" },
                    "before_path": { "type": "string" },
                    "after_path": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "extract",
            "description": "Read typed values out of text or an image (a receipt, an email, a screenshot): give `fields` as {name: what it is}; a value the material doesn't state comes back null. Not for long sums or table totals.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fields": { "type": "object", "additionalProperties": { "type": "string" } },
                    "text": { "type": "string" },
                    "image_path": { "type": "string", "description": "An image in your working folder." }
                },
                "required": ["fields"]
            }
        }),
        json!({
            "name": "assignment_status",
            "description": "Looks up, without changing anything, where an assignment stands and what it produced when you pass its id. Without an id it lists everything still open on your side: tasks you handed to other bots that aren't finished, and your timers.",
            "inputSchema": { "type": "object", "properties": { "id": { "type": "string" } } }
        }),
        json!({
            "name": "list_room_targets",
            "description": "Every teammate you can reach, in every department, and the rooms: ids, titles, roles, working folders, whether they're paused, and whether you may ask them. Works in a normal conversation; no room is needed.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "post_to_thread",
            "description": "Post a note into another of your own conversations (thread ids from list_threads). Its engine reads the note with that conversation's next message.",
            "inputSchema": {
                "type": "object",
                "properties": { "thread_id": { "type": "string" }, "text": { "type": "string" } },
                "required": ["thread_id", "text"]
            }
        }),
        json!({
            "name": "retry_thread",
            "description": "Run the last request of a conversation again when its turn failed (an error, or no reply). With no `bot_id` it's your own open conversation; a Chief of Staff can retry a teammate's in a department it manages. The bot must be idle.",
            "inputSchema": { "type": "object", "properties": { "bot_id": { "type": "string" } } }
        }),
        json!({
            "name": "list_team_setup",
            "description": "Chief of Staff only: the departments you manage, each with its bots (role, engine, model, paused) and shared instructions.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "list_team_library",
            "description": "Chief of Staff only: ready-made bots (templates) with a summary and their skills. Create one with create_bot.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "propose_bot_deletion",
            "description": "Chief of Staff only, and only when the person explicitly asks to delete a named teammate: posts a deletion request card in your chat. Nothing is deleted unless the person confirms it there. Deletion removes the bot's conversations, memory, instructions, skills and automations, and can't be undone.",
            "inputSchema": {
                "type": "object",
                "properties": { "bot_id": { "type": "string" }, "reason": { "type": "string" } },
                "required": ["bot_id"]
            }
        }),
        json!({
            "name": "list_unread_notifications",
            "description": "Lists what is waiting for the person, newest first: approvals, requests for a secret, and automation reports or failures. Use it when they ask what's new or want to clear the list.",
            "inputSchema": { "type": "object", "properties": { "limit": { "type": "integer", "minimum": 1, "maximum": 100 } } }
        }),
        json!({
            "name": "mark_notifications_read",
            "description": "Mark notifications read: `ids` from list_unread_notifications, or `all: true`.",
            "inputSchema": {
                "type": "object",
                "properties": { "ids": { "type": "array", "items": { "type": "string" } }, "all": { "type": "boolean" } }
            }
        }),
        json!({
            "name": "memory_update",
            "description": "Change or remove something in your MEMORY.md: `find` is the exact text (copy it from memory_read; it must appear once), `replace` the new text, or empty to remove it. Use it when a remembered fact is wrong or out of date, or the person asks you to forget something. Applies at once with Undo in chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "find": { "type": "string" },
                    "replace": { "type": "string", "description": "New text; empty removes `find`." }
                },
                "required": ["find", "replace"]
            }
        }),
        json!({
            "name": "memory_log",
            "description": "Add a dated line to your daily journal: what happened or was decided today. Unlike memory_append it isn't loaded into every turn; recall finds it when it's relevant (last 14 days).",
            "inputSchema": {
                "type": "object",
                "properties": { "entry": { "type": "string" } },
                "required": ["entry"]
            }
        }),
        json!({
            "name": "session_search",
            "description": "Search your own conversation transcripts (`scope`: \"threads\" searches all your threads; \"all\" searches across the roster).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "scope": { "type": "string", "enum": ["threads", "all"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "mcp_server",
            "description": "Inspect or restart external MCP servers configured for you (e.g. after editing a local MCP server's code). Saved keys and sign-ins are kept.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "restart"] },
                    "name": { "type": "string", "description": "Server ID or name for action=restart (omit to reload all)." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "create_bot",
            "description": "Chief of Staff only: create a new specialist bot in a department you manage. Applies at once with an Undo button in chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "title": { "type": "string", "description": "Short role tagline." },
                    "department": { "type": "string", "description": "Department (defaults to your department)." },
                    "icon": { "type": "string" },
                    "engine": { "type": "string", "enum": ["claude", "codex", "grok", "antigravity", "acp", "api", "custom"] },
                    "model": { "type": "string" },
                    "effort": { "type": "string" },
                    "instructions": { "type": "string", "description": "Standing SOUL.md instructions." },
                    "skills": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["name"]
            }
        }),
        json!({
            "name": "share",
            "description": "Export a bot or department as a clean, secret-scrubbed template folder (`bot.md` / `team.md` + `skills/`), or import a template from a local path or GitHub URL (imported routines start paused; external skills start switched off).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["export_bot", "export_department", "import"] },
                    "bot_id": { "type": "string", "description": "Bot ID for export_bot (defaults to yourself)." },
                    "department": { "type": "string", "description": "Department name for export_department." },
                    "source": { "type": "string", "description": "Local file/folder path or https://github.com/... URL for action=import." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "skill_draft",
            "description": "Draft a reusable SKILL.md into the user's review queue (requires skillAuthoring enabled).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "description": { "type": "string" },
                    "body": { "type": "string", "description": "Markdown skill instructions." }
                },
                "required": ["name", "description", "body"]
            }
        }),
        json!({
            "name": "trigger_info",
            "description": "Read your automations (scheduled routines): action=list gives each one's trigger_id, name, when it runs, on or paused, next run and last run, plus the computer's current time and time zone; with trigger_id, one automation with its instructions and its last 10 runs. Check before reporting a monitoring task finished.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "events"] },
                    "trigger_id": { "type": "string", "description": "One automation, from action=list." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "trigger",
            "description": "Creates or edits an automation: recurring work you do on a schedule. Each run happens in a separate conversation and only its last message reaches the person's chat (reply NOTHING NEW to stay quiet). When the person asks for something regular, create it straight away; a single job for right now isn't an automation. For update, pause, resume and run_now, pass the trigger_id that trigger_info lists. Changes take effect immediately and can be undone from the chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "update", "pause", "resume", "run_now"] },
                    "trigger_id": { "type": "string", "description": "Not for create: from trigger_info." },
                    "when": { "type": "string", "enum": ["schedule", "webhook"], "description": "\"schedule\" (default) or \"webhook\" (creates a secret local HTTP hook; secret is shown only to the person in Automations)." },
                    "name": { "type": "string", "description": "Shown on the automation's card, at most 80 characters." },
                    "instructions": { "type": "string", "description": "What every run should do, written as a full list of steps in everyday words; runs start without this conversation. Include any decisions, such as \"reply NOTHING NEW when there is nothing to report\"." },
                    "schedule": {
                        "type": "object",
                        "description": "When it runs. Examples: {\"type\":\"weekly\",\"time\":\"08:30\",\"weekdays\":[\"monday\"]}, {\"type\":\"interval\",\"every_minutes\":60}.",
                        "properties": {
                            "type": { "type": "string", "enum": ["once", "weekly", "daily", "interval"], "description": "interval = every N elapsed minutes." },
                            "at": { "type": "string", "description": "once: when, in RFC 3339 with a UTC offset (2027-01-15T14:00:00+07:00); must be in the future." },
                            "time": { "type": "string", "description": "weekly or daily: local HH:MM." },
                            "weekdays": { "type": "array", "items": { "type": "string", "enum": ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"] }, "description": "weekly: required. daily, interval: optional." },
                            "every_minutes": { "type": "integer", "minimum": 5, "maximum": 1440, "description": "interval: 5 to 1440." },
                            "starts_at": { "type": "string", "description": "interval: optional RFC 3339 start." },
                            "window_start": { "type": "string", "description": "interval: local HH:MM, inclusive." },
                            "window_end": { "type": "string", "description": "interval: local HH:MM, exclusive, same day." },
                            "ends_at": { "type": "string", "description": "interval: RFC 3339 cutoff, inclusive." },
                            "every_day": { "type": "boolean", "description": "interval update: true clears the weekdays." },
                            "all_day": { "type": "boolean", "description": "interval update: true clears the window." },
                            "never_ends": { "type": "boolean", "description": "interval update: true clears ends_at." }
                        },
                        "required": ["type"]
                    },
                    "continuity": { "type": "boolean", "description": "Hand each run the report the previous run wrote (shown as Remember the last run)." },
                    "run_on_startup": { "type": "boolean", "description": "Also run when Korupsi starts." },
                    "timeout_minutes": { "type": "integer", "minimum": 5, "maximum": 240, "description": "Stop a run after this many minutes (5–240); leave out for no limit." },
                    "clear_timeout": { "type": "boolean", "description": "Update: true removes the limit." },
                    "model": { "type": "string", "description": "Optional model override for this automation's runs." },
                    "clear_model": { "type": "boolean", "description": "Update: true removes the model override so runs use the bot's model." }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "delete_trigger",
            "description": "Removes an automation permanently. Use it only if the person asks for that; to halt one for a while, pause it with trigger instead. Takes effect immediately and can be undone.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "trigger_id": { "type": "string", "description": "From trigger_info." }
                },
                "required": ["trigger_id"]
            }
        }),
        json!({
            "name": "coordinate_bots",
            "description": "Fan out multiple sub-tasks to different specialist bots in parallel, pause in Waiting, and wake once with all of their results.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "target_bot_id": { "type": "string" },
                                "prompt": { "type": "string" }
                            },
                            "required": ["target_bot_id", "prompt"]
                        }
                    }
                },
                "required": ["tasks"]
            }
        }),
        json!({
            "name": "burst",
            "description": "Run many independent parts of a job concurrently on a target bot (up to 3 parallel threads) and merge the results.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_bot_id": { "type": "string", "description": "Optional bot ID (defaults to yourself)." },
                    "parts": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["parts"]
            }
        }),
        json!({
            "name": "list_models",
            "description": "List ready AI engines, ACP presets, and API/local providers available on this machine (e.g. before requesting a second opinion via `start_thread`).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "start_thread",
            "description": "Start a separate parallel thread on yourself or a teammate — optionally with an explicit `model_selection` (`engine` + `model`) for an independent second opinion (`report_back: true`). Refuses silent fallback to your own model.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string", "description": "Defaults to yourself." },
                    "prompt": { "type": "string" },
                    "engine": { "type": "string", "enum": ["claude", "codex", "grok", "antigravity", "acp", "api", "custom"] },
                    "model": { "type": "string", "description": "Required when requesting a second opinion." },
                    "report_back": { "type": "boolean" }
                },
                "required": ["prompt"]
            }
        }),
        json!({
            "name": "propose_team_setup",
            "description": "Chief of Staff only: update shared department instructions or move a managed bot into a department.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "department": { "type": "string" },
                    "shared_instructions": { "type": "string" },
                    "move_bot_id": { "type": "string" }
                },
                "required": ["department"]
            }
        }),
        json!({
            "name": "request_handoff",
            "description": "Post a structured human hand-off card (`sign-in`, `human-check`, `payment`, `approval`) when you need the person to complete a step.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["sign-in", "human-check", "payment", "approval"] },
                    "summary": { "type": "string" }
                },
                "required": ["kind", "summary"]
            }
        }),
        json!({
            "name": "wait_until",
            "description": "Schedule a durable wakeup at an RFC 3339 timestamp to resume your work.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "at": { "type": "string", "description": "RFC 3339 timestamp." },
                    "reason": { "type": "string" }
                },
                "required": ["at", "reason"]
            }
        }),
        json!({
            "name": "check_back",
            "description": "Schedule a durable wakeup after `minutes` (1–1440) to check back and continue.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "minutes": { "type": "integer", "minimum": 1, "maximum": 1440 },
                    "reason": { "type": "string" }
                },
                "required": ["minutes", "reason"]
            }
        }),
        json!({
            "name": "list_waits",
            "description": "List your active scheduled waits.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "cancel_wait",
            "description": "Cancel a scheduled wait by `wait_id`.",
            "inputSchema": {
                "type": "object",
                "properties": { "wait_id": { "type": "string" } },
                "required": ["wait_id"]
            }
        }),
        json!({
            "name": "create_options_card",
            "description": "Post an interactive multiple-choice options card in chat so the person can click one option to reply.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["prompt", "options"]
            }
        }),
        json!({
            "name": "show_widget",
            "description": "Render a structured key-value summary widget card inline in chat.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "fields": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": { "type": "string" },
                                "value": { "type": "string" }
                            },
                            "required": ["label", "value"]
                        }
                    }
                },
                "required": ["title", "fields"]
            }
        }),
        json!({
            "name": "show_html",
            "description": "Render a sandboxed HTML / rich preview card in chat (no external network or host scripting).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "html": { "type": "string" }
                },
                "required": ["title", "html"]
            }
        }),
        json!({
            "name": "view_data_table",
            "description": "Show a table card in chat the person can search, wrap, copy or save as CSV. Give `csv` text or a `file_path` (CSV/TSV, or a SQLite database: .db/.sqlite). `sql` runs a query first: over a CSV/TSV it is loaded as the table `data`; a database opens read-only (without `sql` its tables are listed).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "csv": { "type": "string", "description": "Inline CSV or TSV text." },
                    "file_path": { "type": "string", "description": "Optional path to a local CSV/TSV file." },
                    "filter": { "type": "string", "description": "Optional case-insensitive row filter." },
                    "sql": { "type": "string", "description": "Optional SQLite query, e.g. SELECT city, SUM(sales) FROM data GROUP BY city." }
                },
                "required": ["title"]
            }
        }),
        json!({
            "name": "request_credential",
            "description": "Ask the person to securely enter a secret/API key via an encrypted vault card in Inbox/chat (never ask for raw secrets in plain chat text!). Once saved, retrieve a 24h `0600` file path via `vault_handle`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "secret_name": { "type": "string", "description": "e.g. STRIPE_API_KEY or PROD_DB_URL" },
                    "description": { "type": "string", "description": "Plain explanation of what this credential is used for." }
                },
                "required": ["secret_name", "description"]
            }
        }),
        json!({
            "name": "vault_handle",
            "description": "Obtain a temporary 24-hour `0600` file path containing a secret stored in your encrypted vault (`vault.enc`), so you can read it from disk without exposing the value in transcripts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "secret_name": { "type": "string" }
                },
                "required": ["secret_name"]
            }
        }),
        json!({
            "name": "find_tool",
            "description": "Compact Tool Bridge: search secondary Korupsi Bot tools (threads, folders, rooms, search, MCP, vault, images, cards, voice, computers) by keyword to retrieve their exact schema before calling `use_tool`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Keywords, e.g. 'thread folder', 'share', 'search', 'room'." }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "use_tool",
            "description": "Compact Tool Bridge: invoke any Korupsi Bot tool discovered via `find_tool` by passing its `tool_name` and `arguments`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_name": { "type": "string" },
                    "arguments": { "type": "object" }
                },
                "required": ["tool_name"]
            }
        }),
        json!({
            "name": "browser_open",
            "description": "Open a web page in your own tab of the person's real Chrome, in the Chrome profile set for you (signed in as them, with their cookies). Opens the tab on first use. Returns the page title and URL.",
            "inputSchema": { "type": "object", "properties": { "url": { "type": "string" } }, "required": ["url"] }
        }),
        json!({
            "name": "browser_read",
            "description": "Read the visible text of your Chrome tab's page, or of one element (`selector`, CSS). Use it to see what a page shows before clicking or typing.",
            "inputSchema": { "type": "object", "properties": { "selector": { "type": "string" }, "max_chars": { "type": "integer" } } }
        }),
        json!({
            "name": "browser_click",
            "description": "Click an element in your Chrome tab, found by CSS `selector` or by its visible `text` (a button or link label).",
            "inputSchema": { "type": "object", "properties": { "selector": { "type": "string" }, "text": { "type": "string" } } }
        }),
        json!({
            "name": "browser_type",
            "description": "Type `value` into a field in your Chrome tab (found by CSS `selector` or its label `text`); `submit` presses Enter / submits its form.",
            "inputSchema": { "type": "object", "properties": { "selector": { "type": "string" }, "text": { "type": "string" }, "value": { "type": "string" }, "submit": { "type": "boolean" } }, "required": ["value"] }
        }),
        json!({
            "name": "browser_eval",
            "description": "Run a JavaScript expression in your Chrome tab's page and get its JSON value back; for pulling structured data (tables, lists) out of a page. Promises are awaited.",
            "inputSchema": { "type": "object", "properties": { "expression": { "type": "string" } }, "required": ["expression"] }
        }),
        json!({
            "name": "browser_screenshot",
            "description": "Save a PNG screenshot of your Chrome tab into your working folder; returns its path.",
            "inputSchema": { "type": "object", "properties": { "file_name": { "type": "string" }, "full_page": { "type": "boolean" } } }
        }),
        json!({
            "name": "browser_close",
            "description": "Close your Chrome tab when you are done browsing.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ])
}

fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let pid = u128::from(std::process::id());
    let ptr = (&bytes as *const [u8; 32] as usize) as u128;
    let mut state = nanos ^ (pid << 48) ^ (ptr << 17) ^ 0x9e37_79b9_7f4a_7c15_u128;
    for chunk in bytes.chunks_exact_mut(8) {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        chunk.copy_from_slice(&(state as u64).to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::harness::lock;
    use crate::harness::test_support::harness_with;

    #[test]
    fn every_advertised_tool_has_a_handler() {
        let (harness, bot_id, dir) = harness_with("bridge-catalog", "cat >/dev/null");
        let names: Vec<String> = tool_definitions().as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
        let mut missing = Vec::new();
        for name in &names {
            // Empty arguments: most refuse them, which is fine; none may be unknown.
            if let Err(e) = harness.handle_mcp_tool(&bot_id, "", name, json!({})) {
                if e.starts_with("Unknown Korupsi Bot tool") {
                    missing.push(name.clone());
                }
            }
        }
        assert!(missing.is_empty(), "advertised but not handled: {missing:?}");
        // And every name is advertised once.
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "a tool is listed twice");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_switched_off_group_is_hidden_and_refused_even_through_use_tool() {
        let (harness, bot_id, dir) = harness_with("bridge-groups", "cat >/dev/null");
        lock(&harness.state).update_bot(&bot_id, |b| b.disabled_tool_groups = vec!["memory".into()]);
        let groups = bot_disabled_groups(lock(&harness.state).bot(&bot_id).unwrap());
        let listed: Vec<String> = filtered_tool_definitions(false, &groups).as_array().unwrap().iter().filter_map(|t| t["name"].as_str().map(str::to_string)).collect();
        assert!(!listed.iter().any(|n| tool_group_of(n) == "memory"), "{listed:?}");
        assert!(!listed.iter().any(|n| n.starts_with("browser_")), "no Chrome profile: no browser tools");
        assert!(listed.contains(&"list_room_targets".to_string()));
        assert!(search_catalog_tools("memory", &groups).iter().all(|t| tool_group_of(t["name"].as_str().unwrap()) != "memory"));
        assert!(harness.handle_mcp_tool(&bot_id, "", "memory_read", json!({})).unwrap_err().contains("switched off"));
        assert!(harness.handle_mcp_tool(&bot_id, "", "use_tool", json!({ "tool_name": "memory_read" })).unwrap_err().contains("switched off"));
        // use_tool reaches a tool that is on.
        let via = harness.handle_mcp_tool(&bot_id, "", "use_tool", json!({ "tool_name": "list_room_targets", "arguments": {} })).unwrap();
        assert!(via.contains("\"bots\""), "{via}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_long_result_comes_through_the_bridge_cut_and_reads_on() {
        let (harness, bot_id, dir) = harness_with("bridge-cap", "cat >/dev/null");
        let store = lock(&harness.state).store.clone();
        let memory = format!("# Memory\n{}", "- a fact worth keeping around\n".repeat(1_000));
        crate::store::roster::write_memory(&store, &bot_id, &memory).unwrap();
        let env = harness.ensure_bridge().unwrap();
        let first = call_bridge(&env.addr, &env.token, &bot_id, "memory_read", json!({})).unwrap();
        assert!(first.chars().count() < crate::harness::tool_results::LIMIT + 300, "cut at the limit");
        assert!(first.contains("tool_result_read"), "says how to read on");
        let id = first.rsplit("id: \"").next().unwrap().split('"').next().unwrap().to_string();
        let rest = call_bridge(&env.addr, &env.token, &bot_id, "tool_result_read", json!({ "id": id, "offset": crate::harness::tool_results::LIMIT })).unwrap();
        assert!(rest.contains("the end"), "{}", &rest[rest.len().saturating_sub(200)..]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The conversation a tool call comes from reaches the harness, so a
    /// browser tool works in that conversation's own tab (`KORUPSI_BOT_LANE`).
    #[test]
    fn a_call_carries_its_conversations_lane() {
        let server = BridgeServer::start(Arc::new(|bot_id, lane, tool, _| Ok(format!("{bot_id}|{lane}|{tool}")))).unwrap();
        let chat = call_bridge_in_lane(&server.addr, &server.token, "ab", "chat:ab:t1", "browser_open", json!({})).unwrap();
        let run = call_bridge_in_lane(&server.addr, &server.token, "ab", "run:r-1", "browser_open", json!({})).unwrap();
        assert_eq!((chat.as_str(), run.as_str()), ("ab|chat:ab:t1|browser_open", "ab|run:r-1|browser_open"));
    }

    #[test]
    fn bridge_authenticates_and_dispatches_mcp_tools() {
        let server = BridgeServer::start(Arc::new(|bot_id, _lane, tool, args| {
            Ok(format!("{bot_id}:{tool}:{}", args["note"].as_str().unwrap_or("")))
        }))
        .unwrap();

        // Unauthorized token rejected.
        let bad = call_bridge(&server.addr, "wrong-token", "cos", "memory_append", json!({ "note": "x" }));
        assert!(bad.is_err());

        // Valid MCP tools/list + tools/call round-trip.
        let list = handle_mcp_request(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}), |_, _| Ok(String::new())).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.len() >= 13);
        // The automations & self-edit tools; the old proposal tool is gone.
        assert!(["trigger_info", "trigger", "delete_trigger", "propose_profile", "propose_model", "skills_list", "skill_manage"].iter().all(|t| names.contains(t)));
        assert!(!names.contains(&"routine_propose"));

        let call = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"memory_append","arguments":{"note":"hi"}}}),
            |tool, args| call_bridge(&server.addr, &server.token, "cos", tool, args),
        )
        .unwrap();
        assert_eq!(call["result"]["isError"], false, "reply was: {call}");
        assert_eq!(call["result"]["content"][0]["text"], "cos:memory_append:hi");

        // Compact Tool Bridge keeps core tools + find_tool/use_tool and respects disabled_groups.
        let compact = filtered_tool_definitions(true, &["memory".into()]);
        let compact_names: Vec<&str> = compact.as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(compact_names.contains(&"find_tool") && compact_names.contains(&"use_tool"));
        assert!(!compact_names.contains(&"memory_read"), "disabled memory group filtered out");
        assert!(!compact_names.contains(&"chat_folders"), "secondary tool omitted from compact list");
        let found = search_catalog_tools("folder", &[]);
        assert!(found.iter().any(|t| t["name"] == "chat_folders"));
    }
}
