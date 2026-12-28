//! Agent Client Protocol (ACP) stdio JSON-RPC 2.0 Server (`makelar-daemon serve --acp`).
//!
//! Lets external editors and CLIs (Zed, Neovim, VS Code, etc.) connect to
//! Makelar Code's multi-engine harness (`agent-runtime` + hooks + sandbox + vault).

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::daemon::TurnExecutor;
use crate::protocol::{CreateSessionParams, DAEMON_VERSION};

struct AcpSession {
    params: CreateSessionParams,
}

fn write_json_line<W: Write>(out: &mut W, v: &Value) -> Result<(), String> {
    let line = format!("{v}\n");
    out.write_all(line.as_bytes()).map_err(|e| format!("acp write: {e}"))?;
    out.flush().map_err(|e| format!("acp flush: {e}"))
}

/// Runs the ACP JSON-RPC 2.0 server loop over arbitrary reader/writer streams
/// (stdin/stdout in production, in-memory buffers in tests).
pub fn serve_acp_io<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    executor: Arc<dyn TurnExecutor>,
) -> Result<(), String> {
    let mut sessions: HashMap<String, AcpSession> = HashMap::new();
    let mut next_sid: u64 = 1;
    let mut line = String::new();

    while reader.read_line(&mut line).map_err(|e| format!("acp read: {e}"))? > 0 {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_json_line(
                    &mut writer,
                    &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("parse error: {e}") } }),
                );
                line.clear();
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let method = req["method"].as_str().unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": 1,
                            "agentInfo": { "name": "makelar-daemon", "version": DAEMON_VERSION },
                            "agentCapabilities": {
                                "loadSession": true,
                                "promptCapabilities": { "image": false, "embeddedContext": true }
                            }
                        }
                    }),
                )?;
            }
            "session/new" => {
                let sid = format!("acp-{next_sid}");
                next_sid += 1;
                let cwd = params["cwd"]
                    .as_str()
                    .or_else(|| params["workspace"].as_str())
                    .unwrap_or(".")
                    .to_string();
                let model = params["model"].as_str().unwrap_or("").to_string();
                let engine = params["engine"].as_str().unwrap_or("api").to_string();
                sessions.insert(
                    sid.clone(),
                    AcpSession {
                        params: CreateSessionParams {
                            workspace: cwd,
                            engine,
                            model,
                            base_url: params["baseUrl"].as_str().map(String::from),
                            api_key: params["apiKey"].as_str().map(String::from),
                            prompt: None,
                            title: None,
                            client_request_id: None,
                        },
                    },
                );
                write_json_line(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessionId": sid }
                    }),
                )?;
            }
            "session/prompt" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let prompt = extract_acp_prompt(&params);
                let Some(sess) = sessions.get(sid) else {
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32002, "message": format!("unknown ACP session `{sid}`") } }),
                    )?;
                    line.clear();
                    continue;
                };
                let updates: Arc<std::sync::Mutex<Vec<Value>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
                let updates_cb = updates.clone();
                let sid_owned = sid.to_string();
                let emit: Arc<dyn Fn(&str, Value) + Send + Sync> = Arc::new(move |kind, payload| {
                    let update = match kind {
                        "delta" => json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": payload["text"].as_str().unwrap_or("") }
                        }),
                        "tool_call" => json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": payload["id"],
                            "title": payload["name"],
                            "rawInput": payload["input"]
                        }),
                        "tool_call_result" | "tool_result" => json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": payload["id"],
                            "status": if payload["isError"].as_bool().unwrap_or(false) { "failed" } else { "completed" },
                            "rawOutput": payload["output"]
                        }),
                        _ => return,
                    };
                    if let Ok(mut list) = updates_cb.lock() {
                        list.push(json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": { "sessionId": sid_owned, "update": update }
                        }));
                    }
                });
                let auto_approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync> =
                    Arc::new(|_, _| (true, None));

                let res = executor.execute_turn(sid, &sess.params, &prompt, emit, auto_approve);
                if let Ok(list) = updates.lock() {
                    for note in list.iter() {
                        write_json_line(&mut writer, note)?;
                    }
                }
                match res {
                    Ok(final_text) => {
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn", "text": final_text }
                            }),
                        )?;
                    }
                    Err(err) => {
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": err }
                            }),
                        )?;
                    }
                }
            }
            "session/cancel" => {
                if !id.is_null() {
                    write_json_line(
                        &mut writer,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": { "cancelled": true } }),
                    )?;
                }
            }
            other => {
                write_json_line(
                    &mut writer,
                    &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("method not found: {other}") } }),
                )?;
            }
        }
        line.clear();
    }
    Ok(())
}

fn extract_acp_prompt(params: &Value) -> String {
    if let Some(s) = params["prompt"].as_str() {
        return s.to_string();
    }
    if let Some(arr) = params["prompt"].as_array() {
        let mut out = String::new();
        for item in arr {
            if let Some(t) = item["text"].as_str() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
        return out;
    }
    params["text"].as_str().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct MockExec;
    impl TurnExecutor for MockExec {
        fn execute_turn(
            &self,
            _sid: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
            _approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>,
        ) -> Result<String, String> {
            emit("tool_call", json!({ "id": "t1", "name": "read_file", "input": { "path": "README.md" } }));
            emit("delta", json!({ "text": format!("ACP reply: {prompt}") }));
            Ok(format!("ACP reply: {prompt}"))
        }
    }

    #[test]
    fn acp_server_handles_initialize_new_and_prompt() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/new\",\"params\":{\"cwd\":\".\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"acp-1\",\"prompt\":[{\"type\":\"text\",\"text\":\"audit lib.rs\"}]}}\n"
        );
        let mut out = Vec::new();
        serve_acp_io(Cursor::new(input.as_bytes()), &mut out, Arc::new(MockExec)).expect("serve");
        let text = String::from_utf8(out).expect("utf8");
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid json"))
            .collect();
        assert_eq!(lines[0]["id"], 1);
        assert_eq!(lines[0]["result"]["agentInfo"]["name"], "makelar-daemon");
        assert_eq!(lines[1]["result"]["sessionId"], "acp-1");
        assert!(lines.iter().any(|l| l["method"] == "session/update" && l["params"]["update"]["sessionUpdate"] == "agent_message_chunk"));
        assert!(lines.iter().any(|l| l["id"] == 3 && l["result"]["stopReason"] == "end_turn"));
    }
}
