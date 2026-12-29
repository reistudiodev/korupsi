//! What Grok Build needs as programs of its own, and Pi gets as extensions:
//! the same binary as the plugin, started with a flag, so packaging stays one
//! file. Pi's versions: ai-agent/extensions/{rtk,code-graph}.ts.

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

use crate::grok;

/// `rtk rewrite`'s answer: exit 0 or 3 with the new command on stdout; any
/// other exit means there's no RTK equivalent.
fn rewritten(rtk: &Path, command: &str) -> Option<String> {
    let output = Command::new(rtk).args(["rewrite", command]).output().ok()?;
    if !matches!(output.status.code(), Some(0 | 3)) {
        return None;
    }
    let new = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!new.is_empty() && new != command).then_some(new)
}

/// The hook's answer for a `PreToolUse` event, None to change nothing.
pub fn rtk_answer(rtk: &Path, event: &Value) -> Option<Value> {
    let input = event.get("toolInput").or_else(|| event.get("tool_input"))?;
    let command = rewritten(rtk, input["command"].as_str()?)?;
    let mut updated = input.clone();
    updated["command"] = json!(command);
    Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": updated } }))
}

/// `--rtk-hook <rtk>`: one event on stdin, the answer on stdout. Anything
/// unexpected answers nothing, and the command runs as written.
pub fn run_rtk_hook(rtk: &str) {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    let Ok(event) = serde_json::from_str::<Value>(&input) else { return };
    if let Some(answer) = rtk_answer(Path::new(rtk), &event) {
        println!("{answer}");
    }
}

fn graph_tool() -> Value {
    json!({
        "name": grok::GRAPH_TOOL,
        "description": "Locate code without reading files: definitions with file:line ranges, callers, callees, tests and change impact, from the repository's code graph.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "enum": ["find", "callers", "callees", "tests", "impact"],
                    "description": "find: definitions matching a name · callers/callees: who calls a function / what it calls · tests: tests linked to it · impact: files depending on the given files",
                },
                "target": { "type": "string", "description": "A function, type or class name; for impact, file paths separated by spaces" },
            },
            "required": ["command", "target"],
        },
    })
}

/// Runs `korupsi-graph`, which the panel puts on this server's PATH.
fn lookup(arguments: &Value) -> Result<String, String> {
    let command = arguments["command"].as_str().ok_or("command is required")?;
    let target = arguments["target"].as_str().ok_or("target is required")?;
    let words: Vec<&str> = if command == "impact" { target.split_whitespace().collect() } else { vec![target] };
    let output = Command::new("korupsi-graph").arg(command).args(words).output().map_err(|e| format!("code graph failed: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() { stdout } else { stderr });
    }
    Ok(if stdout.is_empty() { "(no results)".to_string() } else { stdout })
}

/// The answer to one MCP request; notifications get none.
pub fn graph_answer(message: &Value, run: impl Fn(&Value) -> Result<String, String>) -> Option<Value> {
    let id = message.get("id")?;
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": grok::GRAPH_SERVER, "version": env!("CARGO_PKG_VERSION") },
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": [graph_tool()] }),
        "tools/call" if message["params"]["name"] == grok::GRAPH_TOOL => {
            let (text, is_error) = match run(&message["params"]["arguments"]) {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        method => return Some(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("{method} isn't supported") } })),
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// `--graph-mcp`: the code graph as an MCP server on stdin and stdout.
pub fn run_graph_server() {
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        if let Some(answer) = graph_answer(&message, lookup) {
            let mut out = stdout.lock();
            if writeln!(out, "{answer}").and_then(|_| out.flush()).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    fn fake_rtk(name: &str, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("korupsi-fake-rtk-{}-{name}", std::process::id()));
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn a_rewrite_keeps_the_other_arguments() {
        let rtk = fake_rtk("yes", "echo \"rtk $2\"");
        let event = json!({ "toolInput": { "command": "git status", "description": "Status" } });
        let answer = rtk_answer(&rtk, &event).unwrap();
        assert_eq!(answer["hookSpecificOutput"]["updatedInput"], json!({ "command": "rtk git status", "description": "Status" }));
        let _ = std::fs::remove_file(rtk);
    }

    #[test]
    fn no_rewrite_leaves_the_command_alone() {
        let rtk = fake_rtk("no", "exit 1");
        assert_eq!(rtk_answer(&rtk, &json!({ "toolInput": { "command": "ls" } })), None);
        assert_eq!(rtk_answer(Path::new("/no/such/rtk"), &json!({ "toolInput": { "command": "ls" } })), None);
        let _ = std::fs::remove_file(rtk);
    }

    fn call(arguments: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": grok::GRAPH_TOOL, "arguments": arguments } })
    }

    #[test]
    fn the_graph_server_answers_mcp() {
        let run = |_: &Value| Ok("a.rs:3".to_string());
        let hello = graph_answer(&json!({ "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }), run).unwrap();
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26");
        let list = graph_answer(&json!({ "id": 2, "method": "tools/list" }), run).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], grok::GRAPH_TOOL);
        assert_eq!(graph_answer(&call(json!({})), run).unwrap()["result"]["content"][0]["text"], "a.rs:3");
        assert_eq!(graph_answer(&json!({ "method": "notifications/initialized" }), run), None);
        assert_eq!(graph_answer(&json!({ "id": 3, "method": "resources/list" }), run).unwrap()["error"]["code"], -32601);
    }

    #[test]
    fn a_graph_failure_is_the_tools_result() {
        let answer = graph_answer(&call(json!({})), |_| Err("no graph".to_string())).unwrap();
        assert_eq!(answer["result"]["isError"], true);
    }
}
