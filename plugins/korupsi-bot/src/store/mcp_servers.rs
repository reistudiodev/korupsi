//! External MCP server registry (`korupsi-bot-shared/mcp-servers.json`) and
//! one-box paste parser.
//!
//! Secrets (env values & HTTP header values) are **write-only**: `mcp-servers.json`
//! records only key names (`env_keys`, `header_keys`), while values live in the
//! OS Keychain via `agent_backends::keychain`. Placeholder values (`$TOKEN`,
//! `${CF_ID}`, `YOUR_API_KEY`, `<token>`) are never saved as literal secrets.

use std::fs;
use std::path::PathBuf;

use agent_backends::keychain;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{atomic_write, sanitize_slug, Store};

/// Splits a shell command line into tokens respecting quotes and backslash escapes.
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
                args.push(std::mem::take(&mut current));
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    Http {
        url: String,
        #[serde(default)]
        sse: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalMcpServer {
    pub id: String,
    pub name: String,
    pub transport: McpTransport,
    /// Environment variable names for stdio servers (values stored in Keychain).
    #[serde(default)]
    pub env_keys: Vec<String>,
    /// Header names for HTTP/SSE servers, e.g. `"Authorization"` (values stored in Keychain).
    #[serde(default)]
    pub header_keys: Vec<String>,
    /// Stays `false` until handshake test passes, or when switched off by the user.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_test_ok: Option<bool>,
    #[serde(default)]
    pub last_tool_count: usize,
    #[serde(default)]
    pub last_error: Option<String>,
    /// Env/header keys whose pasted value was a placeholder (`$VAR`, `YOUR_API_KEY`) and still need a value.
    #[serde(default)]
    pub missing_secrets: Vec<String>,
    #[serde(default)]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMcpPaste {
    pub server: ExternalMcpServer,
    /// Concrete `(kind: "env"|"hdr", key, secret_value)` pairs extracted from the paste.
    pub concrete_secrets: Vec<(&'static str, String, String)>,
}

pub fn servers_path(store: &Store) -> PathBuf {
    store.root().join("mcp-servers.json")
}

pub fn load_servers(store: &Store) -> Vec<ExternalMcpServer> {
    fs::read_to_string(servers_path(store))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_servers(store: &Store, servers: &[ExternalMcpServer]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(servers).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&servers_path(store), json.as_bytes()))
}

fn keychain_account(server_id: &str, kind: &str, key: &str) -> String {
    format!("kbot-mcp:{server_id}:{kind}:{key}")
}

pub fn set_secret(server_id: &str, kind: &str, key: &str, val: &str) -> Result<(), String> {
    keychain::set(&keychain_account(server_id, kind, key), val.trim())
}

pub fn get_secret(server_id: &str, kind: &str, key: &str) -> Option<String> {
    keychain::get(&keychain_account(server_id, kind, key))
        .or_else(|| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
}

pub fn delete_server_secrets(server: &ExternalMcpServer) {
    for k in &server.env_keys {
        keychain::delete(&keychain_account(&server.id, "env", k));
    }
    for k in &server.header_keys {
        keychain::delete(&keychain_account(&server.id, "hdr", k));
    }
}

/// Detects shell variables (`$TOKEN`, `${CF_ID}`) and documentation placeholders
/// (`YOUR_API_KEY`, `<token>`, `Bearer <token>`, `...`) so they are never saved literally.
pub fn is_placeholder_value(raw: &str) -> bool {
    let v = raw.trim();
    if v.is_empty() {
        return true;
    }
    let stripped = v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")).map(str::trim).unwrap_or(v);
    if stripped.is_empty()
        || stripped.starts_with('$')
        || (stripped.contains("${") && stripped.contains('}'))
        || (stripped.starts_with('<') && stripped.ends_with('>'))
        || stripped == "..."
        || stripped == "…"
    {
        return true;
    }
    let up = stripped.to_ascii_uppercase();
    up.starts_with("YOUR_")
        || up.contains("YOUR_API_KEY")
        || up.contains("YOUR_TOKEN")
        || up.contains("REPLACE_ME")
        || up.contains("INSERT_")
        || up == "XXX"
        || up == "TODO"
}

/// Parses a one-box MCP paste:
/// - URL (`https://.../mcp` or `https://.../sse`)
/// - `claude mcp add ...` / `claude mcp add-json ...`
/// - `mcpServers` JSON or single-server JSON object
/// - `npx` / `uvx` / `docker run` / local command line
pub fn parse_mcp_paste(raw: &str, explicit_name: Option<&str>) -> Result<ParsedMcpPaste, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste an MCP server URL, `claude mcp add …` command, `npx`/`uvx` command, or `mcpServers` JSON.".into());
    }

    // 1. JSON block (`{"mcpServers": ...}` or direct server object).
    if trimmed.starts_with('{') {
        let v: Value = serde_json::from_str(trimmed).map_err(|e| format!("Invalid MCP JSON: {e}"))?;
        if let Some(map) = v.get("mcpServers").and_then(Value::as_object) {
            let (name, conf) = map.iter().next().ok_or("`mcpServers` JSON object is empty.")?;
            return from_json_server(explicit_name.filter(|s| !s.trim().is_empty()).unwrap_or(name), conf);
        }
        let name = explicit_name
            .filter(|s| !s.trim().is_empty())
            .or_else(|| v.get("name").and_then(Value::as_str))
            .unwrap_or("custom-mcp");
        return from_json_server(name, &v);
    }

    // 2. Direct HTTP/HTTPS URL.
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let clean_url = strip_url_query_tokens(trimmed)?;
        let sse = clean_url.ends_with("/sse") || clean_url.contains("/sse?");
        let inferred = explicit_name
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| infer_name_from_url(&clean_url));
        let id = sanitize_slug(&inferred);
        return Ok(ParsedMcpPaste {
            server: ExternalMcpServer {
                id,
                name: inferred,
                transport: McpTransport::Http { url: clean_url, sse },
                env_keys: Vec::new(),
                header_keys: Vec::new(),
                enabled: false,
                last_test_ok: None,
                last_tool_count: 0,
                last_error: None,
                missing_secrets: Vec::new(),
                revision: 1,
            },
            concrete_secrets: Vec::new(),
        });
    }

    // 3. `claude mcp add` or `claude mcp add-json` or plain command line (`npx`, `uvx`, `docker run`, etc.).
    let tokens = parse_shell_args(trimmed);
    if tokens.is_empty() {
        return Err("Could not parse command tokens.".into());
    }
    if tokens.len() >= 3 && tokens[0] == "claude" && tokens[1] == "mcp" {
        if tokens[2] == "add-json" && tokens.len() >= 5 {
            let v: Value = serde_json::from_str(&tokens[4]).map_err(|e| format!("Invalid JSON in `claude mcp add-json`: {e}"))?;
            return from_json_server(&tokens[3], &v);
        }
        if tokens[2] == "add" {
            return parse_claude_mcp_add(&tokens[3..], explicit_name);
        }
    }

    // 4. Plain stdio command (`npx -y @modelcontextprotocol/server-github`, `uvx ...`, `docker run ...`).
    let mut idx = 0usize;
    let mut env_pairs = Vec::new();
    while idx < tokens.len() && tokens[idx].contains('=') && !tokens[idx].starts_with('-') {
        if let Some((k, v)) = tokens[idx].split_once('=') {
            if !k.is_empty() {
                env_pairs.push((k.to_string(), v.to_string()));
                idx += 1;
                continue;
            }
        }
        break;
    }
    if idx >= tokens.len() {
        return Err("Missing executable command.".into());
    }
    let command = tokens[idx].clone();
    let args = tokens[idx + 1..].to_vec();
    let inferred = explicit_name
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| infer_name_from_cmd(&command, &args));
    build_stdio_paste(&inferred, command, args, env_pairs)
}

fn strip_url_query_tokens(url: &str) -> Result<String, String> {
    if url.contains("token=") || url.contains("api_key=") || url.contains("apikey=") {
        return Err("Put tokens in the `Authorization` header rather than the URL query string.".into());
    }
    Ok(url.trim().to_string())
}

fn parse_claude_mcp_add(rest: &[String], explicit_name: Option<&str>) -> Result<ParsedMcpPaste, String> {
    let mut transport = "stdio".to_string();
    let mut env_pairs: Vec<(String, String)> = Vec::new();
    let mut header_pairs: Vec<(String, String)> = Vec::new();
    let mut positional: Vec<String> = Vec::new();
    let mut after_sep = false;
    let mut i = 0usize;

    while i < rest.len() {
        let tok = &rest[i];
        if after_sep {
            positional.push(tok.clone());
            i += 1;
            continue;
        }
        match tok.as_str() {
            "--" => after_sep = true,
            "-t" | "--transport" if i + 1 < rest.len() => {
                transport = rest[i + 1].to_ascii_lowercase();
                i += 1;
            }
            "-s" | "--scope" if i + 1 < rest.len() => {
                i += 1;
            }
            "-e" | "--env" if i + 1 < rest.len() => {
                if let Some((k, v)) = rest[i + 1].split_once('=') {
                    env_pairs.push((k.trim().into(), v.trim().into()));
                }
                i += 1;
            }
            "-H" | "--header" if i + 1 < rest.len() => {
                if let Some((k, v)) = rest[i + 1].split_once(':') {
                    header_pairs.push((k.trim().into(), v.trim().into()));
                }
                i += 1;
            }
            _ if tok.starts_with("--transport=") => {
                transport = tok.trim_start_matches("--transport=").to_ascii_lowercase();
            }
            _ if tok.starts_with("--header=") => {
                if let Some((k, v)) = tok.trim_start_matches("--header=").split_once(':') {
                    header_pairs.push((k.trim().into(), v.trim().into()));
                }
            }
            _ => positional.push(tok.clone()),
        }
        i += 1;
    }

    if positional.len() < 2 {
        return Err("`claude mcp add` requires `<name>` and `<url-or-command>`.".into());
    }
    let name = explicit_name.filter(|s| !s.trim().is_empty()).unwrap_or(&positional[0]);
    let target = &positional[1];
    if transport == "http" || transport == "sse" || target.starts_with("http://") || target.starts_with("https://") {
        let clean_url = strip_url_query_tokens(target)?;
        let sse = transport == "sse" || clean_url.ends_with("/sse");
        return build_http_paste(name, clean_url, sse, header_pairs);
    }
    build_stdio_paste(name, target.clone(), positional[2..].to_vec(), env_pairs)
}

fn from_json_server(name: &str, conf: &Value) -> Result<ParsedMcpPaste, String> {
    if let Some(url) = conf.get("url").and_then(Value::as_str) {
        let clean_url = strip_url_query_tokens(url)?;
        let sse = conf.get("type").and_then(Value::as_str).is_some_and(|t| t.eq_ignore_ascii_case("sse")) || clean_url.ends_with("/sse");
        let headers: Vec<(String, String)> = conf
            .get("headers")
            .and_then(Value::as_object)
            .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
            .unwrap_or_default();
        return build_http_paste(name, clean_url, sse, headers);
    }
    let cmd = conf
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("MCP JSON entry must have either `command` or `url`.")?;
    let args: Vec<String> = conf
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let env_pairs: Vec<(String, String)> = conf
        .get("env")
        .and_then(Value::as_object)
        .map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect())
        .unwrap_or_default();
    build_stdio_paste(name, cmd.trim().to_string(), args, env_pairs)
}

fn build_stdio_paste(name: &str, command: String, args: Vec<String>, env_pairs: Vec<(String, String)>) -> Result<ParsedMcpPaste, String> {
    let id = sanitize_slug(name);
    let mut env_keys = Vec::new();
    let mut missing_secrets = Vec::new();
    let mut concrete_secrets = Vec::new();

    for (k, v) in env_pairs {
        if !env_keys.contains(&k) {
            env_keys.push(k.clone());
        }
        if is_placeholder_value(&v) {
            missing_secrets.push(k);
        } else {
            concrete_secrets.push(("env", k, v));
        }
    }

    Ok(ParsedMcpPaste {
        server: ExternalMcpServer {
            id,
            name: name.trim().to_string(),
            transport: McpTransport::Stdio { command, args },
            env_keys,
            header_keys: Vec::new(),
            enabled: false,
            last_test_ok: None,
            last_tool_count: 0,
            last_error: None,
            missing_secrets,
            revision: 1,
        },
        concrete_secrets,
    })
}

fn build_http_paste(name: &str, url: String, sse: bool, headers: Vec<(String, String)>) -> Result<ParsedMcpPaste, String> {
    let id = sanitize_slug(name);
    let mut header_keys = Vec::new();
    let mut missing_secrets = Vec::new();
    let mut concrete_secrets = Vec::new();

    for (k, v) in headers {
        if !header_keys.contains(&k) {
            header_keys.push(k.clone());
        }
        if is_placeholder_value(&v) {
            missing_secrets.push(k);
        } else {
            concrete_secrets.push(("hdr", k, v));
        }
    }

    Ok(ParsedMcpPaste {
        server: ExternalMcpServer {
            id,
            name: name.trim().to_string(),
            transport: McpTransport::Http { url, sse },
            env_keys: Vec::new(),
            header_keys,
            enabled: false,
            last_test_ok: None,
            last_tool_count: 0,
            last_error: None,
            missing_secrets,
            revision: 1,
        },
        concrete_secrets,
    })
}

fn infer_name_from_url(url: &str) -> String {
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    let host = without_scheme.split('/').next().unwrap_or("remote-mcp").split(':').next().unwrap_or("remote-mcp");
    let parts: Vec<&str> = host.split('.').filter(|p| !matches!(*p, "www" | "mcp" | "api" | "com" | "io" | "sh" | "ai" | "dev" | "org")).collect();
    parts.first().copied().unwrap_or(host).to_string()
}

fn infer_name_from_cmd(cmd: &str, args: &[String]) -> String {
    for a in args.iter().rev() {
        if a.starts_with('-') {
            continue;
        }
        let tail = a.rsplit('/').next().unwrap_or(a);
        let stripped = tail.trim_start_matches("server-").trim_start_matches("mcp-server-").trim_end_matches("-mcp");
        let slug = sanitize_slug(stripped);
        if !slug.is_empty() && slug != "y" {
            return slug;
        }
    }
    sanitize_slug(std::path::Path::new(cmd).file_stem().and_then(|s| s.to_str()).unwrap_or("mcp-server"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composios_own_claude_mcp_add_command_pastes_as_is() {
        // As docs.composio.dev gives it for Claude Code, with a real-looking key.
        let p = parse_mcp_paste(
            r#"claude mcp add --scope user --transport http composio https://connect.composio.dev/mcp --header "x-consumer-api-key: ck_live_1234567890abcdef""#,
            None,
        )
        .unwrap();
        assert_eq!(p.server.name, "composio");
        assert!(matches!(&p.server.transport, McpTransport::Http { url, .. } if url == "https://connect.composio.dev/mcp"), "{:?}", p.server.transport);
        assert_eq!(p.server.header_keys, ["x-consumer-api-key"]);
        assert_eq!(p.concrete_secrets, [("hdr", "x-consumer-api-key".to_string(), "ck_live_1234567890abcdef".to_string())]);
        // With the docs' placeholder: the key is asked for, never saved literally.
        let p = parse_mcp_paste(r#"claude mcp add --transport http composio https://connect.composio.dev/mcp --header "x-consumer-api-key: YOUR_API_KEY""#, None).unwrap();
        assert!(p.concrete_secrets.is_empty());
        assert_eq!(p.server.missing_secrets, ["x-consumer-api-key"]);
    }

    #[test]
    fn parses_claude_mcp_add_json_npx_and_detects_placeholders() {
        let p1 = parse_mcp_paste(
            r#"claude mcp add --transport http cloudflare https://mcp.cloudflare.com/mcp --header "Authorization: Bearer $CF_TOKEN""#,
            None,
        )
        .unwrap();
        assert_eq!(p1.server.id, "cloudflare");
        assert_eq!(p1.server.header_keys, vec!["Authorization"]);
        assert_eq!(p1.server.missing_secrets, vec!["Authorization"]);
        assert!(p1.concrete_secrets.is_empty());

        let p2 = parse_mcp_paste("npx -y @modelcontextprotocol/server-filesystem /tmp", None).unwrap();
        assert_eq!(p2.server.name, "tmp");

        let p3 = parse_mcp_paste(
            r#"{"mcpServers":{"github":{"command":"npx","args":["-y","@modelcontextprotocol/server-github"],"env":{"GITHUB_TOKEN":"YOUR_API_KEY","REAL_ENV":"ok123"}}}}"#,
            None,
        )
        .unwrap();
        assert_eq!(p3.server.id, "github");
        assert_eq!(p3.server.missing_secrets, vec!["GITHUB_TOKEN"]);
        assert_eq!(p3.concrete_secrets.len(), 1);
        assert_eq!(p3.concrete_secrets[0].1, "REAL_ENV");

        // Rejects secret tokens inside URL query parameters.
        assert!(parse_mcp_paste("https://example.com/mcp?api_key=secret", None).is_err());
    }
}
