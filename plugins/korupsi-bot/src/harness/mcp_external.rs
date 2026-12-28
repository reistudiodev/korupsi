//! MCP handshake verifier & secret resolver for external MCP servers.
//!
//! Tests a configured `ExternalMcpServer` by running MCP `initialize` +
//! `tools/list` and counting discovered tools, turning the server on only
//! when the handshake succeeds.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::store::mcp_servers::{self, ExternalMcpServer, McpTransport};

/// Performs an MCP handshake (`initialize` + `tools/list`) against `server`
/// with a strict timeout, returning the number of tools reported.
pub fn probe_server(server: &ExternalMcpServer) -> Result<usize, String> {
    if !server.missing_secrets.is_empty() {
        return Err(format!("Missing required key(s): {}", server.missing_secrets.join(", ")));
    }
    match &server.transport {
        McpTransport::Stdio { command, args } => probe_stdio(server, command, args),
        McpTransport::Http { url, sse } => probe_http(server, url, *sse),
    }
}

fn probe_stdio(server: &ExternalMcpServer, command: &str, args: &[String]) -> Result<usize, String> {
    let mut cmd = Command::new(command);
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for key in &server.env_keys {
        if let Some(val) = mcp_servers::get_secret(&server.id, "env", key) {
            cmd.env(key, val);
        } else {
            return Err(format!("Missing value for environment variable `{key}`."));
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("Could not start `{command}`: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("Could not open MCP stdin.")?;
    let stdout = child.stdout.take().ok_or("Could not open MCP stdout.")?;

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "korupsi-bot", "version": "1.0.0" }
        }
    });
    let notify = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });

    let _ = writeln!(stdin, "{init}");
    let _ = writeln!(stdin, "{notify}");
    let _ = writeln!(stdin, "{list}");
    let _ = stdin.flush();

    let (tx, rx) = mpsc::channel::<Result<usize, String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        for _ in 0..32 {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = tx.send(Err("Server closed before listing tools.".into()));
                    return;
                }
                Ok(_) => {
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                    if v.get("id").and_then(Value::as_i64) == Some(2) {
                        if let Some(err) = v.get("error") {
                            let msg = err.get("message").and_then(Value::as_str).unwrap_or("MCP error");
                            let _ = tx.send(Err(msg.to_string()));
                            return;
                        }
                        let count = v["result"]["tools"].as_array().map_or(0, Vec::len);
                        let _ = tx.send(Ok(count));
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("Read error: {e}")));
                    return;
                }
            }
        }
        let _ = tx.send(Err("Did not receive `tools/list` reply.".into()));
    });

    let outcome = rx
        .recv_timeout(Duration::from_secs(6))
        .unwrap_or_else(|_| Err("Timed out waiting for MCP handshake (6s).".into()));
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    outcome
}

fn probe_http(server: &ExternalMcpServer, url: &str, sse: bool) -> Result<usize, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("URL must start with http:// or https://.".into());
    }
    let mut headers = Vec::new();
    for key in &server.header_keys {
        let Some(val) = mcp_servers::get_secret(&server.id, "hdr", key) else {
            return Err(format!("Missing value for header `{key}`."));
        };
        headers.push((key.clone(), val));
    }
    if sse {
        // Older SSE endpoints open a long-lived GET stream; check HTTP reachability & auth via curl -K - (secrets on stdin).
        let mut curl_cfg = format!("url = \"{}\"\nsilent\nmax-time = 5\nwrite-out = \"\\n%{{http_code}}\"\n", url.replace('"', "\\\""));
        for (k, v) in &headers {
            let clean = format!("{k}: {v}").replace(['\r', '\n', '"'], "");
            curl_cfg.push_str(&format!("header = \"{clean}\"\n"));
        }
        let mut child = Command::new("curl")
            .args(["-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not run HTTP check (`curl`): {e}"))?;
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(curl_cfg.as_bytes());
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout);
        let code: u16 = text.lines().last().unwrap_or("0").trim().parse().unwrap_or(0);
        return match code {
            200..=299 => Ok(0),
            401 | 403 => Err(format!("Refused the keys (HTTP {code}) — check header values.")),
            0 => Err("Could not reach the server or timed out.".into()),
            other => Err(format!("Server answered HTTP {other}.")),
        };
    }

    // Streamable HTTP JSON-RPC POST `tools/list` via `curl -K -` so headers stay off process args.
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    })
    .to_string();
    let mut curl_cfg = format!(
        "url = \"{}\"\nsilent\nmax-time = 5\nrequest = \"POST\"\nheader = \"Content-Type: application/json\"\nheader = \"Accept: application/json, text/event-stream\"\nwrite-out = \"\\n%{{http_code}}\"\n",
        url.replace('"', "\\\"")
    );
    for (k, v) in &headers {
        let clean = format!("{k}: {v}").replace(['\r', '\n', '"'], "");
        curl_cfg.push_str(&format!("header = \"{clean}\"\n"));
    }
    let mut child = Command::new("curl")
        .args(["-K", "-", "--data-binary", &body])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not run HTTP check (`curl`): {e}"))?;
    if let Some(mut sin) = child.stdin.take() {
        let _ = sin.write_all(curl_cfg.as_bytes());
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut lines: Vec<&str> = raw.lines().collect();
    let code: u16 = lines.pop().unwrap_or("0").trim().parse().unwrap_or(0);
    if matches!(code, 401 | 403) {
        return Err(format!("Refused the keys (HTTP {code}) — check header values."));
    }
    if !(200..300).contains(&code) {
        return Err(if code == 0 { "Could not reach the server or timed out.".into() } else { format!("Server answered HTTP {code}.") });
    }
    let payload = lines.join("\n");
    let json_text = payload
        .lines()
        .find_map(|l| l.strip_prefix("data:").map(str::trim))
        .unwrap_or(payload.trim());
    let count = serde_json::from_str::<Value>(json_text)
        .ok()
        .and_then(|v| v["result"]["tools"].as_array().map(Vec::len))
        .unwrap_or(0);
    Ok(count)
}
