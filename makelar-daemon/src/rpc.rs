//! Headless CLI runner (`makelar-daemon run --prompt ... --json`) and
//! persistent stdin/stdout JSONL RPC (`makelar-daemon rpc`) for CI/CD scripts
//! and Python/TypeScript SDK wrappers.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::daemon::TurnExecutor;
use crate::protocol::{CreateSessionParams, DAEMON_VERSION};

/// Runs a single headless prompt and writes either structured JSONL events
/// (`json_mode == true`) or plain text to `writer`.
pub fn run_once<W: Write>(
    params: &CreateSessionParams,
    prompt: &str,
    json_mode: bool,
    mut writer: W,
    executor: Arc<dyn TurnExecutor>,
) -> Result<String, String> {
    let buffered: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let buf_cb = buffered.clone();
    let emit: Arc<dyn Fn(&str, Value) + Send + Sync> = Arc::new(move |kind, payload| {
        if let Ok(mut list) = buf_cb.lock() {
            list.push(json!({ "type": kind, "payload": payload }));
        }
    });
    let approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync> =
        Arc::new(|_, _| (true, None));

    if json_mode {
        let _ = writeln!(
            writer,
            "{}",
            json!({ "type": "session_start", "engine": params.engine, "model": params.model, "workspace": params.workspace })
        );
    }
    let res = executor.execute_turn("headless-1", params, prompt, emit, approve);
    if json_mode {
        if let Ok(list) = buffered.lock() {
            for ev in list.iter() {
                let _ = writeln!(writer, "{ev}");
            }
        }
        match &res {
            Ok(text) => {
                let _ = writeln!(writer, "{}", json!({ "type": "done", "isError": false, "text": text }));
            }
            Err(err) => {
                let _ = writeln!(writer, "{}", json!({ "type": "done", "isError": true, "error": err }));
            }
        }
    } else if let Ok(text) = &res {
        let _ = writeln!(writer, "{text}");
    }
    let _ = writer.flush();
    res
}

/// Persistent line-delimited JSONL RPC server (`makelar-daemon rpc`).
///
/// Commands (one JSON object per line on stdin):
/// - `{"id": 1, "op": "ping"}`
/// - `{"id": 2, "op": "run", "prompt": "...", "workspace": ".", "engine": "api", "model": "..."}`
/// - `{"id": 3, "op": "shutdown"}`
pub fn serve_rpc_io<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    executor: Arc<dyn TurnExecutor>,
) -> Result<(), String> {
    let mut line = String::new();
    while reader.read_line(&mut line).map_err(|e| format!("rpc read: {e}"))? > 0 {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(writer, "{}", json!({ "id": null, "ok": false, "error": format!("invalid JSON: {e}") }));
                let _ = writer.flush();
                line.clear();
                continue;
            }
        };
        let id = req.get("id").cloned().unwrap_or(Value::Null);
        let op = req["op"].as_str().unwrap_or("");
        match op {
            "ping" => {
                let _ = writeln!(writer, "{}", json!({ "id": id, "ok": true, "version": DAEMON_VERSION }));
            }
            "run" => {
                let prompt = req["prompt"].as_str().unwrap_or("");
                let params = CreateSessionParams {
                    workspace: req["workspace"].as_str().unwrap_or(".").to_string(),
                    engine: req["engine"].as_str().unwrap_or("api").to_string(),
                    model: req["model"].as_str().unwrap_or("").to_string(),
                    base_url: req["baseUrl"].as_str().map(String::from),
                    api_key: req["apiKey"].as_str().map(String::from),
                    prompt: None,
                    title: None,
                    client_request_id: None,
                };
                let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
                let ev_cb = events.clone();
                let emit: Arc<dyn Fn(&str, Value) + Send + Sync> = Arc::new(move |kind, payload| {
                    if let Ok(mut list) = ev_cb.lock() {
                        list.push(json!({ "kind": kind, "payload": payload }));
                    }
                });
                let approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync> =
                    Arc::new(|_, _| (true, None));
                match executor.execute_turn("rpc", &params, prompt, emit, approve) {
                    Ok(text) => {
                        let evs = events.lock().map(|g| g.clone()).unwrap_or_default();
                        let _ = writeln!(writer, "{}", json!({ "id": id, "ok": true, "text": text, "events": evs }));
                    }
                    Err(err) => {
                        let _ = writeln!(writer, "{}", json!({ "id": id, "ok": false, "error": err }));
                    }
                }
            }
            "shutdown" => {
                let _ = writeln!(writer, "{}", json!({ "id": id, "ok": true, "bye": true }));
                let _ = writer.flush();
                break;
            }
            other => {
                let _ = writeln!(writer, "{}", json!({ "id": id, "ok": false, "error": format!("unknown op `{other}`") }));
            }
        }
        let _ = writer.flush();
        line.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct DummyExec;
    impl TurnExecutor for DummyExec {
        fn execute_turn(
            &self,
            _sid: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
            _approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>,
        ) -> Result<String, String> {
            emit("delta", json!({ "text": format!("rpc:{prompt}") }));
            Ok(format!("rpc:{prompt}"))
        }
    }

    #[test]
    fn headless_run_and_jsonl_rpc_emit_structured_json() {
        let params = CreateSessionParams {
            workspace: ".".into(),
            engine: "api".into(),
            model: "m".into(),
            base_url: None,
            api_key: None,
            prompt: None,
            title: None,
            client_request_id: None,
        };
        let mut out = Vec::new();
        let res = run_once(&params, "check tests", true, &mut out, Arc::new(DummyExec)).expect("run");
        assert_eq!(res, "rpc:check tests");
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["type"], "session_start");
        assert_eq!(lines.last().unwrap()["type"], "done");

        let rpc_in = concat!(
            "{\"id\":1,\"op\":\"ping\"}\n",
            "{\"id\":2,\"op\":\"run\",\"prompt\":\"fix lint\"}\n",
            "{\"id\":3,\"op\":\"shutdown\"}\n"
        );
        let mut rpc_out = Vec::new();
        serve_rpc_io(Cursor::new(rpc_in.as_bytes()), &mut rpc_out, Arc::new(DummyExec)).expect("rpc");
        let rpc_lines: Vec<Value> = String::from_utf8(rpc_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rpc_lines.len(), 3);
        assert_eq!(rpc_lines[1]["text"], "rpc:fix lint");
        assert_eq!(rpc_lines[2]["bye"], true);
    }
}
