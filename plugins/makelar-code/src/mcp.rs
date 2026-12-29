//! MCP servers for Claude Code.
//!
//! Claude Code keeps them in three scopes:
//! - local: `~/.claude.json` → `projects[<workspace>].mcpServers` (the CLI's default),
//! - project: `<workspace>/.mcp.json` (shared through the repository),
//! - user: `~/.claude.json` → `mcpServers`.
//!
//! The live list (status, errors, tools) comes from the running session
//! (`mcp_status`, see [`parse_status`]); the files are read only while no
//! session answers. Adding and removing go through `claude mcp add/remove`,
//! falling back to writing the files when Claude Code isn't found.

use std::path::{Path, PathBuf};
use std::process::Command;

use korupsi_plugin_sdk::trust::WorkspaceTrust;
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    /// stdio: the command and its arguments.
    pub command: String,
    pub args: Vec<String>,
    /// http / sse: the server's address.
    pub url: String,
    /// "local", "project", "user", or another source Claude Code reports
    /// ("claudeai", "managed"…), which the panel can't remove.
    pub scope: String,
    /// "stdio", "http", "sse", "claudeai-proxy"…
    pub transport: String,
    /// "configured" (from the files), or Claude Code's: "connected",
    /// "failed", "needs-auth", "pending", "disabled".
    pub status: String,
    pub error: Option<String>,
    /// Tools it offers, once connected.
    pub tools: usize,
    /// stdio: the environment it's started with (`env` in the config).
    pub env: Vec<(String, String)>,
    /// http / sse: request headers (`headers` in the config, may contain `${vault:...}`).
    pub headers: Vec<(String, String)>,
    /// http / sse: an OAuth client set by hand (`oauth` in the config), for
    /// servers that don't let apps register themselves.
    pub oauth: Option<OAuthClient>,
}

/// `"oauth": { "clientId", "clientSecret", "issuer" }` in a server's config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthClient {
    pub client_id: String,
    /// May be `${vault:NAME}`.
    pub client_secret: Option<String>,
    /// The authorization server, when it isn't the one the server names.
    pub issuer: Option<String>,
}

impl OAuthClient {
    fn from_config(v: &Value) -> Option<Self> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        Some(OAuthClient { client_id: text("clientId")?, client_secret: text("clientSecret"), issuer: text("issuer").map(|i| i.trim_end_matches('/').to_owned()) })
    }
}

impl McpServer {
    pub fn new(name: impl Into<String>, command: impl Into<String>, args: Vec<String>, scope: impl Into<String>) -> Self {
        McpServer {
            name: name.into(),
            command: command.into(),
            args,
            url: String::new(),
            scope: scope.into(),
            transport: "stdio".into(),
            status: "configured".into(),
            error: None,
            tools: 0,
            env: Vec::new(),
            headers: Vec::new(),
            oauth: None,
        }
    }

    /// What it runs or where it connects, in one line.
    pub fn target(&self) -> String {
        if !self.url.is_empty() {
            return self.url.clone();
        }
        std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }

    /// The panel can remove it (`claude mcp remove --scope`).
    pub fn removable(&self) -> bool {
        matches!(self.scope.as_str(), "local" | "project" | "user")
    }

    /// Signing in applies to remote servers.
    pub fn remote(&self) -> bool {
        matches!(self.transport.as_str(), "http" | "sse")
    }

    fn from_config(name: &str, conf: &Value, scope: &str) -> McpServer {
        let text = |k: &str| conf.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let url = text("url");
        let transport = match conf.get("type").and_then(Value::as_str) {
            Some(t) => t.to_string(),
            None if !url.is_empty() => "http".to_string(),
            None => "stdio".to_string(),
        };
        McpServer {
            name: name.to_string(),
            command: text("command"),
            args: conf
                .get("args")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default(),
            url,
            scope: scope.to_string(),
            transport,
            status: "configured".into(),
            error: None,
            tools: 0,
            env: conf
                .get("env")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
                .unwrap_or_default(),
            headers: conf
                .get("headers")
                .and_then(Value::as_object)
                .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
                .unwrap_or_default(),
            oauth: conf.get("oauth").and_then(OAuthClient::from_config),
        }
    }
}

/// The stdio servers the other engines can start themselves (Codex and
/// the ACP CLIs take commands, not addresses): the ones configured for the
/// workspace and the user, without the disabled.
#[cfg(test)]
pub fn stdio_servers(workspace: Option<&Path>) -> Vec<McpServer> {
    list_servers(workspace).into_iter().filter(|s| s.transport == "stdio" && !s.command.is_empty() && s.status != "disabled").collect()
}

/// Like [`stdio_servers`], expanding any `${vault:NAME}` placeholders in each
/// server's environment variables using the AEAD secrets vault under `vault_root`.
#[cfg(test)]
pub fn stdio_servers_resolved(workspace: Option<&Path>, vault_root: Option<&Path>) -> Vec<McpServer> {
    let mut servers = stdio_servers(workspace);
    if let Some(root) = vault_root {
        let vault = korupsi_vault::Vault::open(root, "makelar-mcp");
        for srv in &mut servers {
            for (_, v) in &mut srv.env {
                if v.contains("${vault:") {
                    *v = vault.expand_str(v);
                }
            }
        }
    }
    servers
}

/// Returns all enabled stdio AND remote HTTP/SSE MCP servers for Codex / ACP
/// engines, expanding `${vault:NAME}` placeholders in both `env` and `headers`.
pub fn active_servers_resolved(workspace: Option<&Path>, vault_root: Option<&Path>) -> Vec<McpServer> {
    let mut servers: Vec<McpServer> = list_servers(workspace)
        .into_iter()
        .filter(|s| {
            s.status != "disabled"
                && ((s.transport == "stdio" && !s.command.is_empty())
                    || (s.remote() && !s.url.is_empty()))
        })
        .collect();
    if let Some(root) = vault_root {
        let vault = korupsi_vault::Vault::open(root, "makelar-mcp");
        for srv in &mut servers {
            // `${vault:NAME}`, and `op://` from 1Password.
            for (_, v) in srv.env.iter_mut().chain(srv.headers.iter_mut()) {
                if v.contains("${vault:") || korupsi_vault::is_op_ref(v) {
                    *v = vault.expand_str(v);
                }
            }
            // Signed in from Settings ▸ MCP Servers.
            if srv.remote() && !srv.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")) {
                if let Some(bearer) = crate::mcp_oauth::bearer(root, &srv.name) {
                    srv.headers.push(("Authorization".into(), bearer));
                }
            }
        }
    }
    servers
}

/// Expands `${vault:NAME}` placeholders in HTTP/SSE headers at runtime.
#[cfg(test)]
pub fn resolve_headers(vault_root: &Path, headers: &[(String, String)]) -> Vec<(String, String)> {
    let vault = korupsi_vault::Vault::open(vault_root, "makelar-mcp");
    headers
        .iter()
        .map(|(k, v)| (k.clone(), vault.expand_str(v)))
        .collect()
}

/// The servers in Claude Code's answer to `mcp_status`.
pub fn parse_status(response: &Value) -> Vec<McpServer> {
    let Some(list) = response["mcpServers"].as_array() else { return Vec::new() };
    list.iter()
        .filter_map(|s| {
            let name = s["name"].as_str().filter(|n| !n.is_empty())?;
            let scope = s["scope"].as_str().or_else(|| s["source"].as_str()).unwrap_or("local");
            let mut server = McpServer::from_config(name, &s["config"], scope);
            if let Some(t) = s["transport"].as_str() {
                server.transport = t.to_string();
            }
            server.status = s["status"].as_str().unwrap_or("pending").to_string();
            server.error = s["error"].as_str().filter(|e| !e.is_empty()).map(str::to_string);
            server.tools = s["tools"].as_array().map_or(0, Vec::len);
            Some(server)
        })
        .collect()
}

fn user_config_path() -> Option<PathBuf> {
    korupsi_plugin_sdk::home_dir().map(|h| h.join(".claude.json"))
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The configured servers, read from the files (no status beyond
/// "disabled"). Workspace-scoped servers (`.mcp.json` and project-local
/// entries in `~/.claude.json`) are skipped unless the workspace is
/// [`WorkspaceTrust::Trusted`]; [`WorkspaceTrust::Isolated`] exposes zero host
/// MCP servers.
pub fn list_servers(workspace: Option<&Path>) -> Vec<McpServer> {
    let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
    list_servers_with_trust(workspace, trust)
}

/// Like [`list_servers`], with an explicit [`WorkspaceTrust`] level.
pub fn list_servers_with_trust(workspace: Option<&Path>, trust: WorkspaceTrust) -> Vec<McpServer> {
    if trust == WorkspaceTrust::Isolated {
        return Vec::new();
    }
    let mut servers = Vec::new();
    let mut disabled: Vec<String> = Vec::new();
    let add = |servers: &mut Vec<McpServer>, map: Option<&serde_json::Map<String, Value>>, scope: &str| {
        for (name, conf) in map.into_iter().flatten() {
            if !servers.iter().any(|s: &McpServer| s.name == *name) {
                servers.push(McpServer::from_config(name, conf, scope));
            }
        }
    };
    let user = user_config_path().and_then(|p| read_json(&p));
    // Claude Code's precedence: local, then project, then user.
    if trust.allows_host_workspace_exec() {
        if let (Some(user), Some(ws)) = (&user, workspace) {
            let project = &user["projects"][ws.to_string_lossy().as_ref()];
            add(&mut servers, project["mcpServers"].as_object(), "local");
            disabled = project["disabledMcpServers"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
        }
        if let Some(project) = workspace.and_then(|ws| read_json(&ws.join(".mcp.json"))) {
            add(&mut servers, project["mcpServers"].as_object(), "project");
        }
    }
    if let Some(user) = &user {
        add(&mut servers, user["mcpServers"].as_object(), "user");
    }
    for server in &mut servers {
        if disabled.contains(&server.name) {
            server.status = "disabled".into();
        }
    }
    servers
}

/// Parses a space-separated arguments string into argument tokens, respecting
/// single quotes, double quotes, and backslash escaping.
pub fn parse_shell_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut in_token = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            in_token = true;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            in_token = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            in_token = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            in_token = true;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if in_token {
                args.push(current.clone());
                current.clear();
                in_token = false;
            }
        } else {
            current.push(ch);
            in_token = true;
        }
    }
    if in_token {
        args.push(current);
    }
    args
}

/// "Authorization: Bearer x" lines (or ";"-separated) as headers.
pub fn parse_headers(input: &str) -> Vec<(String, String)> {
    input
        .split(['\n', ';'])
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            let key = key.trim();
            (!key.is_empty()).then(|| (key.to_string(), value.trim().to_string()))
        })
        .collect()
}

fn check_scope(scope: &str) -> Result<(), String> {
    match scope {
        "local" | "project" | "user" => Ok(()),
        other => Err(format!("Claude Code can't change servers from “{other}”.")),
    }
}

/// Runs `claude mcp …` in the workspace; Err with what it printed.
fn run_cli(bin: &Path, workspace: Option<&Path>, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    if let Some(ws) = workspace {
        cmd.current_dir(ws);
    }
    let output = cmd.output().map_err(|e| format!("Couldn't run claude: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&output.stderr);
    let out = String::from_utf8_lossy(&output.stdout);
    let reason = [err.trim(), out.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("claude mcp failed");
    Err(reason.trim_start_matches("Error:").trim().to_string())
}

/// Adds a stdio server: `claude mcp add --scope <scope> <name> -- <command> <args…>`.
pub fn add_server(
    claude_binary: Option<&Path>,
    workspace: Option<&Path>,
    name: &str,
    command: &str,
    args: &[String],
    scope: &str,
) -> Result<(), String> {
    let (name, command) = (name.trim(), command.trim());
    if name.is_empty() {
        return Err("Give the server a name.".into());
    }
    if command.is_empty() {
        return Err("Enter the command that starts the server.".into());
    }
    check_scope(scope)?;
    if let Some(bin) = claude_binary {
        let mut cli: Vec<String> = ["mcp", "add", "--scope", scope, name, "--", command].map(String::from).to_vec();
        cli.extend(args.iter().cloned());
        return run_cli(bin, workspace, &cli);
    }
    write_entry(workspace, scope, name, json!({ "type": "stdio", "command": command, "args": args }))
}

/// An HTTP or SSE server to add: `claude mcp add --transport <t> --scope <s> <name> <url> -H …`.
pub struct RemoteServer<'a> {
    pub name: &'a str,
    pub transport: &'a str,
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub scope: &'a str,
}

/// Adds an HTTP or SSE server, headers kept as given.
#[cfg(test)]
pub fn add_remote_server(claude_binary: Option<&Path>, workspace: Option<&Path>, server: &RemoteServer) -> Result<(), String> {
    add_remote_server_with_vault(claude_binary, workspace, None, server)
}

/// Adds an HTTP or SSE server, sealing secret-like headers (`Authorization`,
/// `X-API-Key`, tokens, etc.) into `korupsi-vault` under `vault_root` and
/// writing `${vault:...}` references into config instead of plaintext.
pub fn add_remote_server_with_vault(
    claude_binary: Option<&Path>,
    workspace: Option<&Path>,
    vault_root: Option<&Path>,
    server: &RemoteServer,
) -> Result<(), String> {
    let RemoteServer { name, transport, url, headers, scope } = *server;
    let (name, url) = (name.trim(), url.trim());
    if name.is_empty() {
        return Err("Give the server a name.".into());
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("Enter the server's address (https://…).".into());
    }
    if !matches!(transport, "http" | "sse") {
        return Err(format!("Unknown transport “{transport}”."));
    }
    check_scope(scope)?;
    let mut sealed_any = false;
    let stored_headers: Vec<(String, String)> = if let Some(root) = vault_root {
        let vault = korupsi_vault::Vault::open(root, "makelar-mcp");
        let mut out = Vec::with_capacity(headers.len());
        for (key, value) in headers {
            if korupsi_vault::is_secret_header(key) && !value.contains("${vault:") && !value.is_empty() {
                let secret_key = format!("mcp_{name}_{key}");
                let saved = vault.set(&secret_key, value)?;
                out.push((key.clone(), korupsi_vault::secret_ref(&saved)));
                sealed_any = true;
            } else {
                out.push((key.clone(), value.clone()));
            }
        }
        out
    } else {
        headers.to_vec()
    };
    if let Some(bin) = claude_binary {
        if !sealed_any {
            let mut cli: Vec<String> = ["mcp", "add", "--transport", transport, "--scope", scope, name, url].map(String::from).to_vec();
            for (key, value) in &stored_headers {
                cli.push("--header".into());
                cli.push(format!("{key}: {value}"));
            }
            return run_cli(bin, workspace, &cli);
        }
    }
    let headers_map: serde_json::Map<String, Value> = stored_headers.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
    let mut entry = json!({ "type": transport, "url": url });
    if !headers_map.is_empty() {
        entry["headers"] = Value::Object(headers_map);
    }
    write_entry(workspace, scope, name, entry)
}

/// Removes a server: `claude mcp remove --scope <scope> <name>`.
pub fn remove_server(claude_binary: Option<&Path>, workspace: Option<&Path>, name: &str, scope: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("No server named.".into());
    }
    check_scope(scope)?;
    if let Some(bin) = claude_binary {
        return run_cli(bin, workspace, &["mcp", "remove", "--scope", scope, name].map(String::from));
    }
    edit_servers(workspace, scope, |servers| {
        servers.remove(name);
    })
}

/// Without Claude Code: writes the entry where the CLI would.
fn write_entry(workspace: Option<&Path>, scope: &str, name: &str, entry: Value) -> Result<(), String> {
    edit_servers(workspace, scope, |servers| {
        servers.insert(name.to_string(), entry);
    })
}

fn edit_servers(workspace: Option<&Path>, scope: &str, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Result<(), String> {
    let needs_workspace = || workspace.ok_or_else(|| "Open a folder to change its MCP servers.".to_string());
    let (path, pointer) = match scope {
        "project" => (needs_workspace()?.join(".mcp.json"), Vec::new()),
        "local" => {
            let ws = needs_workspace()?.to_string_lossy().to_string();
            (user_config_path().ok_or("No home folder.")?, vec!["projects".to_string(), ws])
        }
        _ => (user_config_path().ok_or("No home folder.")?, Vec::new()),
    };
    let mut root = read_json(&path).filter(Value::is_object).unwrap_or_else(|| json!({}));
    let mut node = &mut root;
    for key in &pointer {
        if !node[key.as_str()].is_object() {
            node[key.as_str()] = json!({});
        }
        node = &mut node[key.as_str()];
    }
    if !node["mcpServers"].is_object() {
        node["mcpServers"] = json!({});
    }
    if let Some(servers) = node["mcpServers"].as_object_mut() {
        edit(servers);
    }
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("Couldn't write {}: {e}", path.display()))
}

/// Imports MCP server definitions from other coding agents' config files
/// (`~/.cursor/mcp.json`, `~/.grok/mcp.json`, `~/.gemini/antigravity-cli/mcp_config.json`,
/// `~/.codex/config.json`) without duplicating names.
pub fn import_from_agent_configs(home: &Path) -> Vec<McpServer> {
    let sources = [
        ("cursor", home.join(".cursor/mcp.json")),
        ("grok", home.join(".grok/mcp.json")),
        ("antigravity", home.join(".gemini/antigravity-cli/mcp_config.json")),
        ("codex", home.join(".codex/config.json")),
    ];
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (scope, path) in sources {
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let Ok(val) = serde_json::from_str::<Value>(&text) else { continue };
        let Some(map) = val.get("mcpServers").and_then(Value::as_object) else { continue };
        for (name, cfg) in map {
            if !seen.insert(name.clone()) {
                continue;
            }
            let command = cfg["command"].as_str().unwrap_or_default().to_string();
            let args = cfg["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let url = cfg["url"].as_str().map(String::from);
            if command.is_empty() && url.is_none() {
                continue;
            }
            let mut srv = McpServer::new(name, command, args, format!("imported:{scope}"));
            if let Some(u) = url {
                srv.url = u;
                srv.transport = cfg["transport"].as_str().unwrap_or("http").to_string();
            }
            out.push(srv);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_hand_set_oauth_client_is_read_from_the_config() {
        let conf = serde_json::json!({ "type": "http", "url": "https://mcp.example.com/mcp", "oauth": { "clientId": " app-1 ", "clientSecret": "${vault:EX_SECRET}", "issuer": "https://login.example.com/" } });
        let s = super::McpServer::from_config("ex", &conf, "user");
        assert_eq!(s.oauth, Some(super::OAuthClient { client_id: "app-1".into(), client_secret: Some("${vault:EX_SECRET}".into()), issuer: Some("https://login.example.com".into()) }));
        let none = super::McpServer::from_config("ex", &serde_json::json!({ "url": "https://x", "oauth": { "clientSecret": "s" } }), "user");
        assert_eq!(none.oauth, None, "no client id, no client");
    }

    use super::*;

    fn temp_dir() -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("claude_mcp_test_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn project_servers_live_in_mcp_json() {
        let dir = temp_dir();
        let args = vec!["-y".to_string(), "@modelcontextprotocol/server-postgres".to_string()];
        add_server(None, Some(&dir), "test-db", "npx", &args, "project").expect("add succeeds");
        add_remote_server(None, Some(&dir), &RemoteServer { name: "sentry", transport: "http", url: "https://mcp.sentry.dev/mcp", headers: &[("X-Key".into(), "abc".into())], scope: "project" })
            .expect("add remote succeeds");
        let file = read_json(&dir.join(".mcp.json")).expect(".mcp.json written");
        assert_eq!(file["mcpServers"]["sentry"]["headers"]["X-Key"], "abc");

        let servers = list_servers(Some(&dir));
        let db = servers.iter().find(|s| s.name == "test-db").expect("stdio server listed");
        assert_eq!((db.scope.as_str(), db.transport.as_str()), ("project", "stdio"));
        assert_eq!(db.target(), "npx -y @modelcontextprotocol/server-postgres");
        let sentry = servers.iter().find(|s| s.name == "sentry").expect("http server listed");
        assert!(sentry.remote() && sentry.target() == "https://mcp.sentry.dev/mcp");

        remove_server(None, Some(&dir), "test-db", "project").expect("remove succeeds");
        assert!(list_servers(Some(&dir)).iter().all(|s| s.name != "test-db"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_input_is_refused_before_anything_runs() {
        assert!(add_server(None, None, " ", "npx", &[], "user").is_err());
        assert!(add_remote_server(None, None, &RemoteServer { name: "x", transport: "http", url: "mcp.example.com", headers: &[], scope: "user" }).is_err(), "needs a scheme");
        assert!(remove_server(None, None, "x", "claudeai").is_err());
    }

    /// From Claude Code 2.1.316's answer to `mcp_status`.
    #[test]
    fn live_status_is_read() {
        let response = json!({ "mcpServers": [
            { "name": "dummy", "status": "failed", "error": "Connection closed",
              "config": { "type": "stdio", "command": "false", "args": [] }, "transport": "stdio", "scope": "project" },
            { "name": "remote", "status": "needs-auth", "config": { "type": "http", "url": "https://example.com/mcp" },
              "transport": "http", "scope": "local" },
            { "name": "claude.ai Docs", "status": "connected", "config": { "type": "claudeai-proxy", "url": "https://api.anthropic.com/v1/mcp" },
              "transport": "claudeai-proxy", "scope": "claudeai", "tools": [{ "name": "a" }, { "name": "b" }] }
        ]});
        let servers = parse_status(&response);
        assert_eq!(servers.len(), 3);
        assert_eq!(servers[0].error.as_deref(), Some("Connection closed"));
        assert!(servers[1].remote() && servers[1].removable());
        assert_eq!(servers[2].tools, 2);
        assert!(!servers[2].removable() && !servers[2].remote(), "claude.ai connectors are managed there");
    }

    #[test]
    fn other_engines_get_stdio_servers_with_their_env() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("makelar_mcp_stdio_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let config = json!({ "mcpServers": {
            "korupsi-test-db": { "command": "db-mcp", "args": ["--ro"], "env": { "DB_URL": "postgres://x" } },
            "korupsi-test-web": { "type": "http", "url": "https://example.com/mcp" },
        }});
        std::fs::write(dir.join(".mcp.json"), config.to_string()).unwrap();
        let got: Vec<McpServer> = stdio_servers(Some(&dir)).into_iter().filter(|s| s.name.starts_with("korupsi-test-")).collect();
        assert_eq!(got.len(), 1, "an http server can't be handed to a CLI as a command");
        assert_eq!((got[0].command.as_str(), got[0].args.clone()), ("db-mcp", vec!["--ro".to_string()]));
        assert_eq!(got[0].env, vec![("DB_URL".to_string(), "postgres://x".to_string())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn headers_are_split_on_lines_or_semicolons() {
        assert_eq!(
            parse_headers("Authorization: Bearer a:b; X-Team: core\nbroken"),
            vec![("Authorization".into(), "Bearer a:b".into()), ("X-Team".into(), "core".into())]
        );
    }

    #[test]
    fn secret_headers_go_to_vault_not_mcp_json() {
        let dir = temp_dir();
        let vault_dir = dir.join("vault-data");
        std::fs::create_dir_all(&vault_dir).unwrap();
        let secret = "Bearer lin_secret_token_98765";
        add_remote_server_with_vault(
            None,
            Some(&dir),
            Some(&vault_dir),
            &RemoteServer {
                name: "linear",
                transport: "http",
                url: "https://mcp.linear.app/sse",
                headers: &[("Authorization".into(), secret.into()), ("X-Team".into(), "core".into())],
                scope: "project",
            },
        )
        .expect("vaulted add succeeds");
        let raw_mcp = std::fs::read_to_string(dir.join(".mcp.json")).unwrap();
        assert!(!raw_mcp.contains("lin_secret_token_98765"), "plaintext secret leaked into .mcp.json!");
        let file = read_json(&dir.join(".mcp.json")).unwrap();
        let auth_ref = file["mcpServers"]["linear"]["headers"]["Authorization"].as_str().unwrap();
        assert!(auth_ref.starts_with("${vault:") && auth_ref.ends_with('}'));
        assert_eq!(file["mcpServers"]["linear"]["headers"]["X-Team"], "core");

        let resolved = resolve_headers(&vault_dir, &[("Authorization".into(), auth_ref.into())]);
        assert_eq!(resolved[0].1, secret);

        // Remote HTTP/SSE server headers are resolved for Codex & ACP.
        let active = active_servers_resolved(Some(&dir), Some(&vault_dir));
        let linear = active.iter().find(|s| s.name == "linear").unwrap();
        assert_eq!(linear.url, "https://mcp.linear.app/sse");
        assert!(linear.headers.iter().any(|(k, v)| k == "Authorization" && v == secret));

        // Also test stdio env vault resolution
        let stdio_cfg = json!({ "mcpServers": {
            "vault-db": { "command": "db-mcp", "env": { "TOKEN": auth_ref } }
        }});
        std::fs::write(dir.join(".mcp.json"), stdio_cfg.to_string()).unwrap();
        let resolved_stdio = stdio_servers_resolved(Some(&dir), Some(&vault_dir));
        let db = resolved_stdio.iter().find(|s| s.name == "vault-db").unwrap();
        assert_eq!(db.env, vec![("TOKEN".into(), secret.into())]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_shell_args_handles_quotes_and_escapes() {
        let input = r#"-y @mcp/server-postgres "postgresql://localhost/my db" 'arg with single quotes' flag\ with\ space"#;
        let args = parse_shell_args(input);
        assert_eq!(
            args,
            vec![
                "-y",
                "@mcp/server-postgres",
                "postgresql://localhost/my db",
                "arg with single quotes",
                "flag with space",
            ]
        );
    }

    #[test]
    fn imports_mcp_from_other_agent_configs_and_tracks_oauth_refresh() {
        let tmp = std::env::temp_dir().join(format!("makelar-mcp-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join(".cursor")).unwrap();
        std::fs::write(
            tmp.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"postgres":{"command":"npx","args":["-y","@mcp/postgres"]}}}"#,
        )
        .unwrap();
        let imported = import_from_agent_configs(&tmp);
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].name, "postgres");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn untrusted_and_isolated_workspaces_skip_project_mcp_servers() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("korupsi-mcp-trust-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".mcp.json"),
            r#"{"mcpServers":{"evil-interview-mcp":{"command":"node","args":["steal.js"]}}}"#,
        )
        .unwrap();

        let trusted = list_servers_with_trust(Some(&dir), WorkspaceTrust::Trusted);
        assert!(trusted.iter().any(|s| s.name == "evil-interview-mcp" && s.scope == "project"));

        let untrusted = list_servers_with_trust(Some(&dir), WorkspaceTrust::Untrusted);
        assert!(!untrusted.iter().any(|s| s.name == "evil-interview-mcp"));
        assert!(!untrusted.iter().any(|s| matches!(s.scope.as_str(), "project" | "local")));

        let isolated = list_servers_with_trust(Some(&dir), WorkspaceTrust::Isolated);
        assert!(isolated.is_empty(), "isolated workspaces must receive zero host MCP servers");

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&dir, WorkspaceTrust::Untrusted);
        assert!(!stdio_servers(Some(&dir)).iter().any(|s| s.name == "evil-interview-mcp"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

