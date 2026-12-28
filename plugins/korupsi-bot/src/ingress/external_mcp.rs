//! Restricted External MCP Server (`korupsi-bot --external-mcp`):
//! allows external desktop clients (Claude Desktop, Cursor, Windsurf) to list
//! bots & rooms, read transcript pages, create bots/threads, send tasks, switch
//! models, and interrupt — while **strictly blocking** permission granting,
//! deletion, or secret/vault access!

use std::io::{self, BufRead, Write};
use std::sync::Arc;

use agent_runtime::RuntimeKind;
use serde_json::{json, Value};

use crate::harness::{lock, Harness};
use crate::state::AppState;
use crate::store::roster::{self, BotRole, NewBotInput};
use crate::store::{threads, transcript, Store};

pub const ALLOWED_EXTERNAL_TOOLS: &[&str] = &[
    "list_bots",
    "list_rooms",
    "read_transcript",
    "create_bot",
    "new_thread",
    "send_task",
    "switch_model",
    "interrupt_bot",
];

pub fn is_external_mcp_tool_allowed(name: &str) -> bool {
    ALLOWED_EXTERNAL_TOOLS.contains(&name)
}

pub fn external_tool_definitions() -> Value {
    json!([
        {
            "name": "list_bots",
            "description": "List active bots on the Korupsi Bot roster.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "list_rooms",
            "description": "List multi-bot Groups / Rooms.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "read_transcript",
            "description": "Read recent messages from a bot's open transcript (secrets scrubbed).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "required": ["bot_id"]
            }
        },
        {
            "name": "create_bot",
            "description": "Create a new specialist bot on the roster.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "title": { "type": "string" },
                    "department": { "type": "string" },
                    "instructions": { "type": "string", "description": "SOUL.md instructions for the bot." }
                },
                "required": ["name"]
            }
        },
        {
            "name": "new_thread",
            "description": "Open a fresh conversation thread for a bot.",
            "inputSchema": {
                "type": "object",
                "properties": { "bot_id": { "type": "string" } },
                "required": ["bot_id"]
            }
        },
        {
            "name": "send_task",
            "description": "Send a task to a bot in a new parallel thread and wait for its final reply.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "prompt": { "type": "string" }
                },
                "required": ["bot_id", "prompt"]
            }
        },
        {
            "name": "switch_model",
            "description": "Change a bot's engine and/or model.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "bot_id": { "type": "string" },
                    "engine": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["bot_id"]
            }
        },
        {
            "name": "interrupt_bot",
            "description": "Stop a bot's running turn.",
            "inputSchema": {
                "type": "object",
                "properties": { "bot_id": { "type": "string" } },
                "required": ["bot_id"]
            }
        }
    ])
}

pub fn dispatch_external_mcp_request(harness: &Arc<Harness>, req: &Value) -> Option<Value> {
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
                "serverInfo": { "name": "kbot-external-mcp", "version": "0.1.1" }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": external_tool_definitions() }
        })),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or_default();
            let args = req["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
            let res = invoke_external_tool(harness, name, &args);
            match res {
                Ok(text) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": text }], "isError": false }
                })),
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": err }], "isError": true }
                })),
            }
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Unsupported method: {method}") }
        })),
    }
}

fn invoke_external_tool(harness: &Arc<Harness>, name: &str, args: &Value) -> Result<String, String> {
    if !is_external_mcp_tool_allowed(name) {
        return Err(format!(
            "Security boundary: tool '{name}' is forbidden over `--external-mcp` (approvals, deletions, and secrets are never exposed externally)."
        ));
    }
    match name {
        "list_bots" => {
            let s = lock(&harness.state);
            let list: Vec<Value> = s
                .bots
                .iter()
                .filter(|b| !b.archived)
                .map(|b| json!({ "id": b.id, "name": b.name, "department": b.department, "engine": b.engine.id(), "model": b.model }))
                .collect();
            serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
        }
        "list_rooms" => harness.list_rooms_tool(),
        "read_transcript" => {
            let bot_id = args["bot_id"].as_str().unwrap_or_default();
            let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
            let store = lock(&harness.state).store.clone();
            let entries = transcript::load_transcript(&store, bot_id);
            let slice: Vec<Value> = entries
                .iter()
                .rev()
                .take(limit)
                .rev()
                .map(|e| {
                    let clean = crate::store::vault::scrub_vault_secrets(&store, bot_id, &e.text);
                    json!({ "author": e.author, "kind": e.kind, "text": clean })
                })
                .collect();
            serde_json::to_string_pretty(&slice).map_err(|e| e.to_string())
        }
        "create_bot" => {
            if args["name"].as_str().is_none_or(|n| n.trim().is_empty()) {
                return Err("create_bot requires `name`.".into());
            }
            let store = lock(&harness.state).store.clone();
            let engine = lock(&harness.state).config.default_engine;
            let bot = roster::create_bot(
                &store,
                NewBotInput {
                    name: args["name"].as_str().unwrap_or_default().to_string(),
                    title: args["title"].as_str().unwrap_or_default().to_string(),
                    department: args["department"].as_str().unwrap_or("General").to_string(),
                    icon: "person.circle".into(),
                    role: BotRole::Member,
                    engine,
                    soul_md: args["instructions"].as_str().unwrap_or_default().to_string(),
                    cwd: None,
                    skill_ids: Vec::new(),
                },
            )?;
            lock(&harness.state).reload_from_disk();
            Ok(format!("Created bot `{}`.", bot.id))
        }
        "new_thread" => {
            let bot_id = args["bot_id"].as_str().unwrap_or_default();
            let mut s = lock(&harness.state);
            let store = s.store.clone();
            let bot = s.bot_mut(bot_id).ok_or("Bot not found.")?;
            let tid = threads::new_thread(&store, bot, None)?;
            let clone = bot.clone();
            roster::save_bot(&store, &clone)?;
            Ok(format!("Opened new thread `{tid}`."))
        }
        "send_task" => {
            let bot_id = args["bot_id"].as_str().unwrap_or_default();
            let prompt = args["prompt"].as_str().unwrap_or_default();
            let (_, reply) = harness.run_parallel_thread(bot_id, "External MCP Task", prompt, None, None)?;
            Ok(reply)
        }
        "switch_model" => {
            let bot_id = args["bot_id"].as_str().unwrap_or_default();
            let mut s = lock(&harness.state);
            if !s.update_bot(bot_id, |b| {
                if let Some(eng) = args["engine"].as_str().and_then(RuntimeKind::from_id) {
                    b.engine = eng;
                }
                if let Some(m) = args["model"].as_str().filter(|m| !m.trim().is_empty()) {
                    b.model = m.trim().to_string();
                }
            }) {
                return Err("Bot not found.".into());
            }
            Ok("Updated bot model.".into())
        }
        "interrupt_bot" => {
            let bot_id = args["bot_id"].as_str().unwrap_or_default();
            harness.stop_bot(bot_id);
            Ok("Interrupted bot.".into())
        }
        _ => Err("Forbidden tool.".into()),
    }
}

pub fn run_external_mcp_stdio() {
    let store = Store::new(Store::resolve_shared_dir(None));
    let harness = Harness::new(AppState::new(store));
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(req) = serde_json::from_str::<Value>(&line) {
            if let Some(resp) = dispatch_external_mcp_request(&harness, &req) {
                if writeln!(stdout, "{resp}").is_err() || stdout.flush().is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;

    #[test]
    fn external_mcp_surface_rejects_delete_approval_and_secret_tools() {
        let dir = std::env::temp_dir().join(format!("kbot-extmcp-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let harness = Harness::new(AppState::new(store));

        for forbidden in [
            "delete_bot",
            "delete_trigger",
            "approve_allow",
            "vault_get",
            "request_credential",
            "use_tool",
        ] {
            let resp = dispatch_external_mcp_request(
                &harness,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": forbidden, "arguments": {} }
                }),
            )
            .unwrap();
            assert_eq!(resp["result"]["isError"], true, "{forbidden} must be rejected");
            assert!(resp["result"]["content"][0]["text"].as_str().unwrap().contains("Security boundary"));
        }

        let ok = dispatch_external_mcp_request(
            &harness,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "list_bots", "arguments": {} }
            }),
        )
        .unwrap();
        assert_eq!(ok["result"]["isError"], false);

        let listed: Vec<String> = external_tool_definitions()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(listed, ALLOWED_EXTERNAL_TOOLS);

        let _ = std::fs::remove_dir_all(dir);
    }
}
