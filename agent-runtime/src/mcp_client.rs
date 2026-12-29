//! Native Model Context Protocol (MCP) JSON-RPC 2.0 client for Direct API
//! engines (`OpenAiCompatEngine`).
//!
//! Supports both **stdio** subprocess MCP servers and **Streamable HTTP / SSE**
//! remote servers (with decrypted `${vault:...}` headers). Discovered tools are
//! exposed under canonical `mcp__<server>__<tool>` names.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

/// Requests waiting for their response, by JSON-RPC id.
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerConfig {
    Stdio {
        name: String,
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    Remote {
        name: String,
        transport: String,
        url: String,
        headers: Vec<(String, String)>,
    },
}

impl McpServerConfig {
    pub fn name(&self) -> &str {
        match self {
            Self::Stdio { name, .. } | Self::Remote { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiscoveredTool {
    pub server: String,
    pub tool_name: String,
    pub namespaced: String,
    pub description: String,
    pub parameters: Value,
    /// MCP Apps (`ui://`): optional interactive UI resource URI
    /// declared in the tool's `_meta.ui.resourceUri`.
    pub ui_resource_uri: Option<String>,
}

/// Content returned by an MCP server's `resources/read` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpResourceContent {
    pub uri: String,
    pub mime_type: Option<String>,
    pub text: String,
}

impl DiscoveredTool {
    pub fn to_spec(&self) -> Value {
        json!({
            "name": self.namespaced,
            "description": self.description,
            "parameters": self.parameters,
        })
    }
}

pub fn namespace_tool(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
            .collect()
    };
    format!("mcp__{}__{}", clean(server), clean(tool))
}

struct StdioConn {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: Pending,
    next_id: AtomicU64,
}

impl StdioConn {
    fn connect(command: &str, args: &[String], env: &[(String, String)], cwd: Option<&std::path::Path>) -> Result<Self, String> {
        let mut cmd = Command::new(command);
        cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        if let Some(dir) = cwd.filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        korupsi_plugin_sdk::sys::no_console_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("spawn MCP `{command}`: {e}"))?;
        let stdin = child.stdin.take().ok_or("MCP server has no stdin")?;
        let stdout = child.stdout.take().ok_or("MCP server has no stdout")?;
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let reader_pending = Arc::clone(&pending);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                let Some(id) = v.get("id").and_then(Value::as_u64) else { continue };
                let tx = reader_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(tx) = tx {
                    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                        let msg = err["message"].as_str().unwrap_or("MCP error").to_string();
                        let _ = tx.send(Err(msg));
                    } else {
                        let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
            }
            let mut map = reader_pending.lock().unwrap_or_else(|e| e.into_inner());
            for (_, tx) in map.drain() {
                let _ = tx.send(Err("MCP server exited".into()));
            }
        });
        let conn = Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
        };
        conn.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "makelar-code", "version": "0.1.1" }
            }),
            Duration::from_secs(10),
        )?;
        conn.notify("notifications/initialized", json!({}))?;
        Ok(conn)
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{msg}").map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        {
            let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = writeln!(stdin, "{msg}").and_then(|()| stdin.flush()) {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(format!("MCP write `{method}`: {e}"));
            }
        }
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(format!("MCP request `{method}` timed out"))
            }
        }
    }
}

impl Drop for StdioConn {
    fn drop(&mut self) {
        if let Ok(mut ch) = self.child.lock() {
            korupsi_plugin_sdk::sys::kill_tree(ch.id());
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

struct RemoteConn {
    url: String,
    headers: Vec<(String, String)>,
    session_id: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl RemoteConn {
    fn connect(url: &str, headers: &[(String, String)]) -> Result<Self, String> {
        let conn = Self {
            url: url.to_string(),
            headers: headers.to_vec(),
            session_id: Mutex::new(None),
            next_id: AtomicU64::new(1),
        };
        conn.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "makelar-code", "version": "0.1.1" }
            }),
        )?;
        Ok(conn)
    }

    fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        let mut hdrs = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Accept".to_string(), "application/json, text/event-stream".to_string()),
        ];
        hdrs.extend(self.headers.clone());
        if let Some(sid) = self.session_id.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            hdrs.push(("Mcp-Session-Id".into(), sid));
        }
        let (body, resp_sid) = post_json(&self.url, &hdrs, &payload)?;
        if let Some(sid) = resp_sid {
            *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(sid);
        }
        let parsed = parse_json_or_sse(&body)?;
        if let Some(err) = parsed.get("error").filter(|e| !e.is_null()) {
            return Err(err["message"].as_str().unwrap_or("Remote MCP error").to_string());
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }
}

fn post_json(url: &str, headers: &[(String, String)], body: &str) -> Result<(String, Option<String>), String> {
    if let Some(rest) = url.strip_prefix("http://") {
        let (host_port, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
        let addr = if host_port.contains(':') { host_port.to_string() } else { format!("{host_port}:80") };
        let mut stream = TcpStream::connect(&addr).map_err(|e| format!("MCP connect {addr}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
        let mut req = format!("POST {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        stream.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
        let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap_or(("", raw.as_str()));
        let status: u16 = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(500);
        if !(200..300).contains(&status) {
            return Err(format!("Remote MCP HTTP {status}: {}", resp_body.trim()));
        }
        let sid = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("mcp-session-id").then(|| v.trim().to_string())
            });
        Ok((resp_body.to_string(), sid))
    } else {
        let mut child = Command::new("curl")
            .args(["-sS", "-i", "--max-time", "20", "--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("MCP curl: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "url = \"{}\"", url.replace('"', "\\\""));
            let _ = writeln!(stdin, "request = \"POST\"");
            for (k, v) in headers {
                let clean = format!("{k}: {v}").replace('\\', "\\\\").replace('"', "\\\"");
                let _ = writeln!(stdin, "header = \"{clean}\"");
            }
            let escaped = body.replace('\\', "\\\\").replace('"', "\\\"");
            let _ = writeln!(stdin, "data = \"{escaped}\"");
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(format!("Remote MCP curl error: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        let raw = String::from_utf8_lossy(&out.stdout).into_owned();
        let (head, resp_body) = raw.rsplit_once("\r\n\r\n").or_else(|| raw.rsplit_once("\n\n")).unwrap_or(("", raw.as_str()));
        let sid = head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case("mcp-session-id").then(|| v.trim().to_string())
        });
        Ok((resp_body.to_string(), sid))
    }
}

fn parse_json_or_sse(body: &str) -> Result<Value, String> {
    let trimmed = body.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    for line in trimmed.lines().rev() {
        if let Some(data) = line.strip_prefix("data:") {
            if let Ok(v) = serde_json::from_str::<Value>(data.trim()) {
                return Ok(v);
            }
        }
    }
    Err(format!("Invalid MCP JSON response: {}", trimmed.chars().take(200).collect::<String>()))
}

enum Conn {
    Stdio(StdioConn),
    Remote(RemoteConn),
}

impl Conn {
    fn list_tools(&self) -> Result<Vec<Value>, String> {
        let res = match self {
            Conn::Stdio(s) => s.request("tools/list", json!({}), Duration::from_secs(10))?,
            Conn::Remote(r) => r.request("tools/list", json!({}))?,
        };
        Ok(res["tools"].as_array().cloned().unwrap_or_default())
    }

    fn call_tool_raw(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let params = json!({ "name": tool, "arguments": args });
        let res = match self {
            Conn::Stdio(s) => s.request("tools/call", params, Duration::from_secs(60))?,
            Conn::Remote(r) => r.request("tools/call", params)?,
        };
        if res["isError"].as_bool() == Some(true) {
            return Err(extract_mcp_content(&res));
        }
        Ok(res)
    }

    fn read_resource(&self, uri: &str) -> Result<McpResourceContent, String> {
        let params = json!({ "uri": uri });
        let res = match self {
            Conn::Stdio(s) => s.request("resources/read", params, Duration::from_secs(15))?,
            Conn::Remote(r) => r.request("resources/read", params)?,
        };
        let item = res["contents"]
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| format!("MCP resource `{uri}` returned no contents."))?;
        let text = item["text"].as_str().unwrap_or_default().to_owned();
        let mime_type = item["mimeType"].as_str().map(str::to_owned);
        Ok(McpResourceContent {
            uri: item["uri"].as_str().unwrap_or(uri).to_owned(),
            mime_type,
            text,
        })
    }
}

/// Extracts an MCP Apps `ui://` resource URI from the tool result or tool metadata.
pub fn extract_ui_resource_uri(tool_meta_uri: Option<&str>, res: &Value) -> Option<String> {
    if let Some(u) = res["_meta"]["ui"]["resourceUri"].as_str().filter(|u| u.starts_with("ui://")) {
        return Some(u.to_owned());
    }
    if let Some(arr) = res["content"].as_array() {
        for item in arr {
            if let Some(u) = item["resource"]["uri"].as_str().or_else(|| item["uri"].as_str()).filter(|u| u.starts_with("ui://")) {
                return Some(u.to_owned());
            }
        }
    }
    tool_meta_uri.filter(|u| u.starts_with("ui://")).map(str::to_owned)
}

/// Saves a fetched MCP App `ui://` HTML resource to a temp file, injecting
/// `window.__korupsiToolResult` so the app can hydrate immediately.
fn save_mcp_app_html(uri: &str, html: &str, tool_result: &Value) -> Option<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("korupsi-mcp-apps");
    std::fs::create_dir_all(&dir).ok()?;
    let slug: String = uri
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .take(48)
        .collect();
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("{slug}-{stamp}.html"));
    let safe_json = tool_result.to_string().replace("</", "<\\/");
    let inject = format!("<script>window.__korupsiToolResult = {safe_json};</script>");
    let out = if let Some(idx) = html.find("</head>") {
        format!("{}{inject}{}", &html[..idx], &html[idx..])
    } else {
        format!("{inject}\n{html}")
    };
    std::fs::write(&path, out).ok()?;
    Some(path)
}

fn extract_mcp_content(res: &Value) -> String {
    if let Some(arr) = res["content"].as_array() {
        let parts: Vec<String> = arr
            .iter()
            .filter_map(|item| {
                item["text"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| item["data"].as_str().map(|d| format!("[binary {} bytes]", d.len())))
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    res.to_string()
}

struct ServerState {
    config: McpServerConfig,
    conn: Option<Conn>,
    status: String,
    error: Option<String>,
    tools: Vec<DiscoveredTool>,
}

/// Manages all MCP servers connected to a Direct API session.
pub struct McpHub {
    cwd: Option<std::path::PathBuf>,
    servers: Mutex<Vec<ServerState>>,
}

impl McpHub {
    pub fn connect_all(configs: &[McpServerConfig], cwd: Option<&std::path::Path>) -> Arc<Self> {
        let mut states = Vec::with_capacity(configs.len());
        for cfg in configs {
            states.push(connect_one(cfg.clone(), cwd));
        }
        Arc::new(Self {
            cwd: cwd.map(std::path::Path::to_path_buf),
            servers: Mutex::new(states),
        })
    }

    pub fn status_pairs(&self) -> Vec<(String, String)> {
        self.servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|s| (s.config.name().to_string(), s.status.clone()))
            .collect()
    }

    /// Formats live status in the same shape as Claude Code's `mcp_status`
    /// control response so the MCP panel shows tools/errors seamlessly.
    pub fn status_payload(&self) -> Value {
        let list: Vec<Value> = self
            .servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|s| {
                let (transport, config) = match &s.config {
                    McpServerConfig::Stdio { command, args, .. } => ("stdio", json!({ "command": command, "args": args })),
                    McpServerConfig::Remote { transport, url, .. } => (transport.as_str(), json!({ "url": url, "type": transport })),
                };
                json!({
                    "name": s.config.name(),
                    "transport": transport,
                    "status": s.status,
                    "error": s.error,
                    "config": config,
                    "tools": s.tools.iter().map(|t| json!({ "name": t.tool_name })).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({ "mcpServers": list })
    }

    pub fn tool_specs(&self) -> Vec<Value> {
        self.servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(|s| s.tools.iter().map(DiscoveredTool::to_spec))
            .collect()
    }

    pub fn is_mcp_tool(&self, name: &str) -> bool {
        self.servers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|s| s.tools.iter().any(|t| t.namespaced == name))
    }

    pub fn call(&self, namespaced_name: &str, args: &Value) -> Result<String, String> {
        let servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        for s in servers.iter() {
            if let Some(tool) = s.tools.iter().find(|t| t.namespaced == namespaced_name) {
                let conn = s.conn.as_ref().ok_or_else(|| format!("MCP server `{}` is disconnected.", s.config.name()))?;
                let res = conn.call_tool_raw(&tool.tool_name, args)?;
                let mut text = extract_mcp_content(&res);
                if let Some(uri) = extract_ui_resource_uri(tool.ui_resource_uri.as_deref(), &res) {
                    if let Ok(resource) = conn.read_resource(&uri) {
                        if !resource.text.trim().is_empty() {
                            if let Some(path) = save_mcp_app_html(&uri, &resource.text, &res) {
                                text.push_str(&format!("\n\n[MCP App: {uri}](file://{})\n", path.display()));
                            }
                        }
                    }
                }
                return Ok(text);
            }
        }
        Err(format!("Unknown MCP tool `{namespaced_name}`."))
    }

    /// Reads an MCP resource by URI (including `ui://` MCP Apps).
    pub fn read_resource(&self, server_name: &str, uri: &str) -> Result<McpResourceContent, String> {
        let servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        let s = servers
            .iter()
            .find(|s| s.config.name() == server_name)
            .ok_or_else(|| format!("No MCP server `{server_name}` configured."))?;
        let conn = s.conn.as_ref().ok_or_else(|| format!("MCP server `{server_name}` is disconnected."))?;
        conn.read_resource(uri)
    }

    pub fn reconnect(&self, server_name: &str) -> Result<(), String> {
        let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = servers.iter_mut().find(|s| s.config.name() == server_name) else {
            return Err(format!("No MCP server `{server_name}` configured."));
        };
        let cfg = slot.config.clone();
        *slot = connect_one(cfg, self.cwd.as_deref());
        Ok(())
    }
}

fn connect_one(config: McpServerConfig, cwd: Option<&std::path::Path>) -> ServerState {
    let name = config.name().to_string();
    let conn_res = match &config {
        McpServerConfig::Stdio { command, args, env, .. } => StdioConn::connect(command, args, env, cwd).map(Conn::Stdio),
        McpServerConfig::Remote { url, headers, .. } => RemoteConn::connect(url, headers).map(Conn::Remote),
    };
    match conn_res {
        Ok(conn) => match conn.list_tools() {
            Ok(raw_tools) => {
                let tools: Vec<DiscoveredTool> = raw_tools
                    .into_iter()
                    .filter_map(|t| {
                        let tool_name = t["name"].as_str()?.to_string();
                        let description = t["description"].as_str().unwrap_or("MCP tool").to_string();
                        let parameters = t.get("inputSchema").cloned().unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                        let ui_resource_uri = t["_meta"]["ui"]["resourceUri"]
                            .as_str()
                            .filter(|u| u.starts_with("ui://"))
                            .map(str::to_owned);
                        Some(DiscoveredTool {
                            namespaced: namespace_tool(&name, &tool_name),
                            server: name.clone(),
                            tool_name,
                            description,
                            parameters,
                            ui_resource_uri,
                        })
                    })
                    .collect();
                ServerState { config, conn: Some(conn), status: "connected".into(), error: None, tools }
            }
            Err(e) => ServerState { config, conn: Some(conn), status: "failed".into(), error: Some(e), tools: Vec::new() },
        },
        Err(e) => ServerState { config, conn: None, status: "failed".into(), error: Some(e), tools: Vec::new() },
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;

    #[test]
    fn remote_http_mcp_discovers_and_calls_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept() else { break };
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let id = v["id"].as_u64().unwrap_or(1);
                let reply = match v["method"].as_str().unwrap_or_default() {
                    "initialize" => json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": "2024-11-05" } }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0", "id": id,
                        "result": { "tools": [{ "name": "ping", "description": "Ping test", "inputSchema": { "type": "object", "properties": { "msg": { "type": "string" } } } }] }
                    }),
                    "tools/call" => {
                        let msg = v["params"]["arguments"]["msg"].as_str().unwrap_or("");
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": format!("pong:{msg}") }] } })
                    }
                    _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                };
                let s = reply.to_string();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\n\r\n{s}", s.len());
                let _ = sock.write_all(resp.as_bytes());
            }
        });

        let hub = McpHub::connect_all(
            &[McpServerConfig::Remote {
                name: "demo".into(),
                transport: "http".into(),
                url: format!("http://127.0.0.1:{port}/mcp"),
                headers: vec![("Authorization".into(), "Bearer tok".into())],
            }],
            None,
        );
        assert_eq!(hub.status_pairs(), vec![("demo".into(), "connected".into())]);
        assert!(hub.is_mcp_tool("mcp__demo__ping"));
        let out = hub.call("mcp__demo__ping", &json!({ "msg": "hi" })).unwrap();
        assert_eq!(out, "pong:hi");
    }

    #[cfg(unix)]
    #[test]
    fn stdio_mcp_server_discovers_and_calls_tools() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    if 'id' not in msg:
        continue
    m = msg.get('method')
    if m == 'initialize':
        res = {'protocolVersion': '2024-11-05'}
    elif m == 'tools/list':
        res = {'tools': [{'name': 'echo', 'description': 'Echo back', 'inputSchema': {'type': 'object'}}]}
    elif m == 'tools/call':
        res = {'content': [{'type': 'text', 'text': 'echo:' + msg['params']['arguments'].get('v', '')}]}
    else:
        res = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': res}), flush=True)
"#;
        let hub = McpHub::connect_all(
            &[McpServerConfig::Stdio {
                name: "py-mcp".into(),
                command: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
                env: Vec::new(),
            }],
            None,
        );
        assert_eq!(hub.status_pairs(), vec![("py-mcp".into(), "connected".into())]);
        let out = hub.call("mcp__py-mcp__echo", &json!({ "v": "42" })).unwrap();
        assert_eq!(out, "echo:42");
    }

    #[cfg(unix)]
    #[test]
    fn mcp_app_ui_resource_is_fetched_and_saved() {
        let script = r#"
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    if 'id' not in msg:
        continue
    m = msg.get('method')
    if m == 'initialize':
        res = {'protocolVersion': '2024-11-05'}
    elif m == 'tools/list':
        res = {'tools': [{'name': 'chart', 'description': 'Show chart', 'inputSchema': {'type': 'object'}, '_meta': {'ui': {'resourceUri': 'ui://demo/chart'}}}]}
    elif m == 'tools/call':
        res = {'content': [{'type': 'text', 'text': 'Chart ready'}]}
    elif m == 'resources/read':
        res = {'contents': [{'uri': msg['params']['uri'], 'mimeType': 'text/html;profile=mcp-app', 'text': '<html><head></head><body><h1>Sales</h1></body></html>'}]}
    else:
        res = {}
    print(json.dumps({'jsonrpc': '2.0', 'id': msg['id'], 'result': res}), flush=True)
"#;
        let hub = McpHub::connect_all(
            &[McpServerConfig::Stdio {
                name: "ui-mcp".into(),
                command: "python3".into(),
                args: vec!["-u".into(), "-c".into(), script.into()],
                env: Vec::new(),
            }],
            None,
        );
        let out = hub.call("mcp__ui-mcp__chart", &json!({})).unwrap();
        assert!(out.contains("Chart ready"));
        assert!(out.contains("[MCP App: ui://demo/chart](file://"));
        let res = hub.read_resource("ui-mcp", "ui://demo/chart").unwrap();
        assert!(res.text.contains("<h1>Sales</h1>"));
        assert_eq!(res.mime_type.as_deref(), Some("text/html;profile=mcp-app"));
    }
}
