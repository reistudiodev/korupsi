//! Claude Code's stream-json output (`claude --output-format stream-json
//! --verbose --include-partial-messages --permission-prompt-tool stdio`),
//! reduced to what the panel shows. Unknown messages and fields are
//! ignored, so newer Claude Code versions keep working.

use serde_json::Value;

pub use crate::event::*;

/// Parses one line into the events the panel shows (often none).
pub fn parse(line: &str) -> Vec<Event> {
    let Ok(m) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    match m["type"].as_str() {
        Some("system") if m["subtype"] == "init" => {
            let mut mcp_servers = Vec::new();
            if let Some(list) = m.get("mcp_servers").or_else(|| m.get("mcpServers")).and_then(Value::as_array) {
                for s in list {
                    let name = s.get("name").or_else(|| s.get("server")).and_then(Value::as_str).unwrap_or_default();
                    let status = s.get("status").and_then(Value::as_str).unwrap_or("connected");
                    if !name.is_empty() {
                        mcp_servers.push((name.to_string(), status.to_string()));
                    }
                }
            } else if let Some(map) = m.get("mcp_servers").or_else(|| m.get("mcpServers")).and_then(Value::as_object) {
                for (name, conf) in map {
                    let status = conf.get("status").and_then(Value::as_str).unwrap_or("connected");
                    mcp_servers.push((name.clone(), status.to_string()));
                }
            }
            let mut events = vec![Event::Init {
                model: m["model"].as_str().unwrap_or_default().to_string(),
                session_id: m["session_id"].as_str().unwrap_or_default().to_string(),
                mcp_servers,
            }];
            if let Some(cwd) = m["cwd"].as_str().filter(|c| !c.is_empty()) {
                events.push(Event::Cwd(cwd.to_string()));
            }
            events
        }
        Some("system") if m["subtype"] == "thinking_tokens" => {
            vec![Event::ThinkingTokens(m["estimated_tokens_delta"].as_u64().unwrap_or(0))]
        }
        // A subagent's partial messages aren't the reply being written.
        Some("stream_event") if !m["parent_tool_use_id"].is_null() => Vec::new(),
        Some("stream_event") => {
            let event = &m["event"];
            match (event["type"].as_str(), event["delta"]["type"].as_str()) {
                (Some("content_block_delta"), Some("thinking_delta")) => {
                    event["delta"]["thinking"].as_str().filter(|t| !t.is_empty()).map(|t| Event::ThinkingText(t.to_string())).into_iter().collect()
                }
                (Some("content_block_delta"), Some("text_delta")) => {
                    vec![Event::TextDelta(event["delta"]["text"].as_str().unwrap_or_default().to_string())]
                }
                (Some("content_block_start"), _) if event["content_block"]["type"] == "thinking" => vec![Event::Thinking],
                (Some("message_delta"), _) => {
                    event["usage"]["output_tokens"].as_u64().map(Event::OutputTokens).into_iter().collect()
                }
                _ => Vec::new(),
            }
        }
        Some("command_lifecycle") => match (m["command_uuid"].as_str(), m["state"].as_str()) {
            (Some(uuid), Some(state)) => vec![Event::CommandLifecycle { uuid: uuid.to_string(), state: state.to_string() }],
            _ => Vec::new(),
        },
        Some("system") if matches!(m["subtype"].as_str(), Some("task_started" | "task_updated" | "task_notification")) => task_event(&m),
        // A subagent's own messages: its steps, not the conversation's.
        Some("assistant" | "user") if m["parent_tool_use_id"].is_string() => subagent_steps(&m),
        Some("assistant") => {
            let main_agent = m["parent_tool_use_id"].is_null();
            let mut events: Vec<Event> = blocks(&m).iter().filter_map(assistant_block).collect();
            if main_agent {
                let has_text = events.iter().any(|e| matches!(e, Event::Text(_)));
                if let Some(uuid) = m["uuid"].as_str().filter(|u| has_text && !u.is_empty()) {
                    events.push(Event::MessageUuid(uuid.to_string()));
                }
                for b in blocks(&m) {
                    if b["type"] == "tool_use" && b["name"] == TODO_TOOL {
                        events.push(Event::Todos(todos(&b["input"])));
                    }
                }
            }
            let u = &m["message"]["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            let input_tokens = n("input_tokens");
            let output_tokens = n("output_tokens");
            let cache_read_tokens = n("cache_read_input_tokens");
            let cache_creation_tokens = n("cache_creation_input_tokens");
            let thinking_tokens = n("thinking_tokens");
            let tokens = input_tokens + cache_read_tokens + cache_creation_tokens + output_tokens;
            // A subagent's messages (parent_tool_use_id set) have a context of their own.
            if main_agent && tokens > 0 {
                events.push(Event::ContextTokens(tokens));
                if let Some(ttl) = cache_ttl(&u["cache_creation"]) {
                    events.push(Event::PromptCacheTtl(ttl));
                }
            }
            if let Some(model) = m["message"]["model"].as_str().filter(|s| !s.is_empty()) {
                if tokens + thinking_tokens > 0 {
                    events.push(Event::AssistantUsage(ModelUsageStats {
                        model: model.to_string(),
                        input_tokens,
                        output_tokens,
                        cache_read_tokens,
                        cache_creation_tokens,
                        thinking_tokens,
                        cost_usd: 0.0,
                        context_window: 0,
                    }));
                }
            }
            events
        }
        Some("rate_limit_event") => {
            if let Some(info) = m.get("rate_limit_info") {
                let mut update = RateLimitUpdate {
                    overage_enabled: info.get("overageEnabled").and_then(Value::as_bool),
                    ..RateLimitUpdate::default()
                };
                if let Some(win) = info.get("unifiedWindows") {
                    if let Some(fh) = win.get("five_hour") {
                        if let Some(util) = fh.get("utilization").and_then(Value::as_f64) {
                            let pct = if util <= 1.0 { (util * 100.0).round() } else { util.round() };
                            update.five_hour_used_pct = Some(pct.clamp(0.0, 100.0) as u8);
                        }
                        update.five_hour_resets_at = fh.get("resetsAt").and_then(Value::as_u64);
                    }
                    if let Some(sd) = win.get("seven_day") {
                        if let Some(util) = sd.get("utilization").and_then(Value::as_f64) {
                            let pct = if util <= 1.0 { (util * 100.0).round() } else { util.round() };
                            update.weekly_used_pct = Some(pct.clamp(0.0, 100.0) as u8);
                        }
                        update.weekly_resets_at = sd.get("resetsAt").and_then(Value::as_u64);
                    }
                }
                if update.five_hour_used_pct.is_none() && update.weekly_used_pct.is_none() {
                    if let Some(util) = info.get("utilization").and_then(Value::as_f64) {
                        let pct = if util <= 1.0 { (util * 100.0).round() } else { util.round() } as u8;
                        let resets_at = info.get("resetsAt").and_then(Value::as_u64);
                        match info.get("rateLimitType").and_then(Value::as_str) {
                            Some("five_hour") => {
                                update.five_hour_used_pct = Some(pct.min(100));
                                update.five_hour_resets_at = resets_at;
                            }
                            Some("seven_day") => {
                                update.weekly_used_pct = Some(pct.min(100));
                                update.weekly_resets_at = resets_at;
                            }
                            _ => {}
                        }
                    }
                }
                if update.five_hour_used_pct.is_some() || update.weekly_used_pct.is_some() || update.overage_enabled.is_some() {
                    return vec![Event::RateLimit(update)];
                }
            }
            Vec::new()
        }
        Some("user") => blocks(&m)
            .iter()
            .filter(|b| b["type"] == "tool_result")
            .map(|b| Event::ToolResult {
                tool_use_id: b["tool_use_id"].as_str().unwrap_or_default().to_string(),
                output: tool_output(&b["content"]),
                is_error: b["is_error"].as_bool().unwrap_or(false),
            })
            .collect(),
        Some("control_request") if m["request"]["subtype"] == "can_use_tool" => {
            let r = &m["request"];
            vec![Event::PermissionRequest {
                request_id: m["request_id"].as_str().unwrap_or_default().to_string(),
                tool_name: r["tool_name"].as_str().unwrap_or_default().to_string(),
                input: r["input"].clone(),
                suggestions: r["permission_suggestions"].clone(),
            }]
        }
        Some("control_cancel_request") => {
            vec![Event::PermissionCancelled { request_id: m["request_id"].as_str().unwrap_or_default().to_string() }]
        }
        Some("control_response") => {
            let r = &m["response"];
            let error = (r["subtype"] == "error")
                .then(|| r["error"].as_str().unwrap_or("request failed").to_string());
            vec![Event::ControlResponse {
                request_id: r["request_id"].as_str().unwrap_or_default().to_string(),
                error,
                response: r["response"].clone(),
            }]
        }
        Some("result") => {
            let mut events = Vec::new();
            let model_usage = parse_model_usage_map(&m["modelUsage"]);
            if !model_usage.is_empty() {
                events.push(Event::ModelUsage(model_usage));
            }
            let u = &m["usage"];
            let n = |k: &str| u[k].as_u64().unwrap_or(0);
            let input = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens");
            if input + n("output_tokens") > 0 {
                events.push(Event::TurnTokens { input, output: n("output_tokens") });
            }
            events.push(Event::Result {
                is_error: m["is_error"].as_bool().unwrap_or(false) || m["subtype"] != "success",
                text: m["result"].as_str().unwrap_or_default().to_string(),
                cost_usd: m["total_cost_usd"].as_f64(),
                duration_ms: m["duration_ms"].as_u64(),
                // Per model; the largest window is the main model's (helpers are smaller).
                context_window: m["modelUsage"]
                    .as_object()
                    .and_then(|models| models.values().filter_map(|u| u["contextWindow"].as_u64()).max()),
            });
            events
        }
        _ => Vec::new(),
    }
}

fn task_event(m: &Value) -> Vec<Event> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let task_id = text(&m["task_id"]);
    if task_id.is_empty() {
        return Vec::new();
    }
    match m["subtype"].as_str() {
        Some("task_started") => vec![Event::TaskStarted {
            task_id,
            tool_use_id: text(&m["tool_use_id"]),
            description: text(&m["description"]),
            kind: text(&m["task_type"]),
            backgrounded: m["is_backgrounded"].as_bool().unwrap_or(false),
        }],
        Some("task_updated") => m["patch"]["status"]
            .as_str()
            .map(|status| Event::TaskStatus { task_id, status: status.to_string(), output_file: None })
            .into_iter()
            .collect(),
        _ => vec![Event::TaskStatus {
            task_id,
            status: m["status"].as_str().unwrap_or("completed").to_string(),
            output_file: m["output_file"].as_str().map(str::to_string),
        }],
    }
}

/// A subagent's message as lines: what it wrote, the tools it ran, what
/// they returned (its prompt, already shown, is left out).
fn subagent_steps(m: &Value) -> Vec<Event> {
    let parent = m["parent_tool_use_id"].as_str().unwrap_or_default().to_string();
    let first_line = |t: &str| -> String {
        let line = t.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
        let mut short: String = line.chars().take(160).collect();
        if line.chars().count() > 160 {
            short.push('…');
        }
        short
    };
    blocks(m)
        .iter()
        .filter_map(|b| {
            let line = match b["type"].as_str()? {
                "text" => first_line(b["text"].as_str()?),
                "tool_use" => {
                    let input = &b["input"];
                    let about = ["description", "command", "file_path", "pattern", "url", "query"]
                        .iter()
                        .find_map(|k| input[*k].as_str())
                        .map(first_line)
                        .unwrap_or_default();
                    format!("→ {} {about}", b["name"].as_str().unwrap_or("tool")).trim_end().to_string()
                }
                "tool_result" => {
                    let out = first_line(&tool_output(&b["content"]));
                    let mark = if b["is_error"].as_bool().unwrap_or(false) { "✗" } else { "←" };
                    if out.is_empty() { return None } else { format!("{mark} {out}") }
                }
                _ => return None,
            };
            (!line.is_empty()).then(|| Event::SubagentStep { parent: parent.clone(), line })
        })
        .collect()
}

fn blocks(m: &Value) -> &[Value] {
    m["message"]["content"].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn parse_model_usage_map(val: &Value) -> Vec<ModelUsageStats> {
    let Some(map) = val.as_object() else { return Vec::new() };
    let mut list: Vec<ModelUsageStats> = map
        .iter()
        .map(|(model, u)| {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            ModelUsageStats {
                model: model.clone(),
                input_tokens: n("inputTokens"),
                output_tokens: n("outputTokens"),
                cache_read_tokens: n("cacheReadInputTokens"),
                cache_creation_tokens: n("cacheCreationInputTokens"),
                thinking_tokens: n("thinkingTokens"),
                cost_usd: u.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0),
                context_window: n("contextWindow"),
            }
        })
        .collect();
    list.sort_by(|a, b| b.total_tokens().cmp(&a.total_tokens()).then_with(|| a.model.cmp(&b.model)));
    list
}

fn assistant_block(b: &Value) -> Option<Event> {
    match b["type"].as_str()? {
        "text" => Some(Event::Text(b["text"].as_str().unwrap_or_default().to_string())),
        "tool_use" => Some(Event::ToolUse {
            id: b["id"].as_str().unwrap_or_default().to_string(),
            name: b["name"].as_str().unwrap_or_default().to_string(),
            input: b["input"].clone(),
        }),
        _ => None,
    }
}

/// Tool results are a string or a list of `{type: "text", text}` blocks.
fn tool_output(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

// ── Messages to Claude ───────────────────────────────────────────────────

pub fn user_message(text: &str) -> Value {
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } })
}

/// A user message that can include text and attached images encoded as base64
/// image blocks according to the Anthropic Messages API format.
pub fn user_message_with_images(text: &str, images: &[crate::image::PreparedImage]) -> Value {
    if images.is_empty() {
        return user_message(text);
    }
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(serde_json::json!({
            "type": "text",
            "text": text,
        }));
    }
    for img in images {
        content.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": img.media_type,
                "data": img.data,
            }
        }));
    }
    serde_json::json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content,
        }
    })
}

/// How the user answered a permission request.
pub enum Answer<'a> {
    Allow,
    /// Allow and add Claude Code's suggested rules, so it doesn't ask again.
    AllowAlways(&'a Value),
    Deny(&'a str),
}

pub fn permission_response(request_id: &str, answer: Answer<'_>, input: &Value) -> Value {
    let response = match answer {
        Answer::Allow => serde_json::json!({ "behavior": "allow", "updatedInput": input }),
        Answer::AllowAlways(rules) => {
            serde_json::json!({ "behavior": "allow", "updatedInput": input, "updatedPermissions": rules })
        }
        Answer::Deny(message) => serde_json::json!({ "behavior": "deny", "message": message }),
    };
    serde_json::json!({
        "type": "control_response",
        "response": { "subtype": "success", "request_id": request_id, "response": response },
    })
}

/// `message` with a uuid: Claude Code then reports its lifecycle
/// (`command_lifecycle`) and can cancel it while it waits in the queue.
pub fn with_uuid(mut message: Value, uuid: &str) -> Value {
    message["uuid"] = Value::String(uuid.to_string());
    message
}

/// A control request; `request` holds its `subtype` and fields.
pub fn control_request(request_id: &str, request: Value) -> Value {
    serde_json::json!({ "type": "control_request", "request_id": request_id, "request": request })
}

/// Stops the turn; `cancel_queued` also drops the messages waiting for it.
pub fn interrupt(request_id: &str, cancel_queued: bool) -> Value {
    let mut request = serde_json::json!({ "subtype": "interrupt" });
    if cancel_queued {
        request["cancel_queued"] = Value::Bool(true);
    }
    control_request(request_id, request)
}

/// A random (version 4) UUID, for the messages we send.
pub fn new_uuid() -> String {
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes));
    if read.is_err() {
        // Unique enough without /dev/urandom: time and a counter.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bytes[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
        bytes[8..].copy_from_slice(&(n ^ std::process::id() as u64).to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// Switches the permission mode of a running session.
pub fn set_permission_mode(request_id: &str, mode: &str) -> Value {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "set_permission_mode", "mode": mode },
    })
}

/// Asks Claude Code what it offers (commands, models…) without starting a
/// turn: answered right away, nothing is sent to the model.
pub fn initialize(request_id: &str) -> Value {
    serde_json::json!({ "type": "control_request", "request_id": request_id, "request": { "subtype": "initialize" } })
}

/// A slash command: built in, a skill, or from `.claude/commands`.
#[derive(Debug, Clone, PartialEq)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
    /// "<model>", "[low|medium|high]"… empty when it takes none.
    pub argument_hint: String,
}

/// Commands that only make sense in the terminal UI, or that are gone.
fn is_offered(name: &str, description: &str) -> bool {
    const TERMINAL_ONLY: &[&str] = &["color", "focus", "heapdump", "workflow-launch-exec"];
    !name.is_empty()
        && !name.starts_with("__")
        && !TERMINAL_ONLY.contains(&name)
        && !description.starts_with("(removed)")
        && !description.starts_with("Renamed to")
}

/// The commands in the answer to [`initialize`] `request_id`; `None` for
/// any other line.
pub fn slash_commands(line: &str, request_id: &str) -> Option<Vec<SlashCommand>> {
    let m: Value = serde_json::from_str(line).ok()?;
    let r = &m["response"];
    if m["type"] != "control_response" || r["request_id"] != request_id {
        return None;
    }
    let commands = r["response"]["commands"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut ranked: Vec<(Source, SlashCommand)> = commands
        .iter()
        .filter_map(|c| {
            let name = c["name"].as_str().unwrap_or_default();
            let description = c["description"].as_str().unwrap_or_default();
            if !is_offered(name, description) {
                return None;
            }
            let (source, description) = source(description);
            let command = SlashCommand {
                name: invocation(name),
                description: description.to_string(),
                argument_hint: c["argumentHint"].as_str().unwrap_or_default().to_string(),
            };
            Some((source, command))
        })
        .collect();
    // Claude Code's own commands first, as in its terminal UI; the order
    // within a group is kept.
    ranked.sort_by_key(|(source, _)| *source);
    Some(ranked.into_iter().map(|(_, c)| c).collect())
}

/// A model Claude Code offers (`initialize`'s `models`): what `--model`
/// takes, its name, and the model that is (an alias's).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelOption {
    pub value: String,
    pub label: String,
    pub resolved: String,
}

/// The models in the answer to [`initialize`] `request_id`; `None` for any
/// other line or an answer without them (an older Claude Code).
pub fn models(line: &str, request_id: &str) -> Option<Vec<ModelOption>> {
    let m: Value = serde_json::from_str(line).ok()?;
    let r = &m["response"];
    if m["type"] != "control_response" || r["request_id"] != request_id {
        return None;
    }
    let models: Vec<ModelOption> = r["response"]["models"]
        .as_array()?
        .iter()
        .filter_map(|o| {
            let value = o["value"].as_str().filter(|v| !v.is_empty())?;
            Some(ModelOption {
                value: value.to_string(),
                label: o["displayName"].as_str().unwrap_or(value).to_string(),
                resolved: o["resolvedModel"].as_str().unwrap_or(value).to_string(),
            })
        })
        .collect();
    (!models.is_empty()).then_some(models)
}

/// What to type for a command. A project skill reports the `name:` of its
/// SKILL.md ("Explore Codebase") but is invoked by its folder, which by
/// convention is that name in kebab case (`/explore-codebase`).
fn invocation(name: &str) -> String {
    if name.contains(char::is_whitespace) {
        name.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>().join("-")
    } else {
        name.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    BuiltIn,
    Project,
    User,
    Plugin,
}

/// Where a command comes from, told by its description: "… (project)",
/// "… (user)" or "(plugin-name) …". Returns the description without the
/// "(project)" / "(user)" tag.
fn source(description: &str) -> (Source, &str) {
    if let Some(rest) = description.strip_suffix(" (project)") {
        (Source::Project, rest)
    } else if let Some(rest) = description.strip_suffix(" (user)") {
        (Source::User, rest)
    } else if description.starts_with('(') && !description.starts_with("(removed)") {
        (Source::Plugin, description)
    } else {
        (Source::BuiltIn, description)
    }
}

/// The prompt cache's lifetime from a call's `usage.cache_creation`
/// (`ephemeral_1h_input_tokens` / `ephemeral_5m_input_tokens`); `None` when
/// the call wrote nothing to it.
fn cache_ttl(creation: &Value) -> Option<u64> {
    let n = |k: &str| creation[k].as_u64().unwrap_or(0);
    if n("ephemeral_1h_input_tokens") > 0 {
        Some(3600)
    } else if n("ephemeral_5m_input_tokens") > 0 {
        Some(300)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ask_user_question_is_read_and_answered() {
        let input = serde_json::json!({"questions": [
            {"question": "Which login?", "header": "Auth", "multiSelect": false,
             "options": [{"label": "Email", "description": "Password login"}, {"label": "OAuth", "description": ""}]},
            {"question": "Extras?", "header": "Extras", "multiSelect": true, "options": [{"label": "2FA"}, {"label": "SSO"}]}
        ]});
        let qs = ask_questions(&input);
        assert_eq!(qs.len(), 2);
        assert_eq!(qs[0].options[0], ("Email".to_string(), "Password login".to_string()));
        assert!(!qs[0].multi && qs[1].multi);
        let answered = ask_answered_input(&input, &[("Which login?".into(), "Email".into()), ("Extras?".into(), "2FA, SSO".into())]);
        assert_eq!(answered["answers"]["Extras?"], "2FA, SSO");
        assert_eq!(answered["questions"], input["questions"], "questions sent back unchanged");
    }

    #[test]
    fn context_comes_from_the_main_agents_usage_and_the_window_from_model_usage() {
        let main = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[],"usage":{"input_tokens":10,"cache_read_input_tokens":40000,"cache_creation_input_tokens":500,"output_tokens":90}}}"#;
        assert_eq!(parse(main), [Event::ContextTokens(40600)]);
        let cached = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[],"usage":{"input_tokens":10,"cache_creation_input_tokens":500,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":500}}}}"#;
        assert_eq!(parse(cached), [Event::ContextTokens(510), Event::PromptCacheTtl(3600)]);
        let sub = r#"{"type":"assistant","parent_tool_use_id":"t1","message":{"content":[],"usage":{"input_tokens":10}}}"#;
        assert!(parse(sub).is_empty(), "a subagent's context isn't the conversation's");
        let result = r#"{"type":"result","subtype":"success","result":"ok","modelUsage":{"claude-haiku":{"contextWindow":200000},"claude-opus-5-5":{"contextWindow":1000000}}}"#;
        let parsed = parse(result);
        assert!(parsed.iter().any(|e| matches!(e, Event::Result { context_window: Some(1_000_000), .. })));
        assert!(parsed.iter().any(|e| matches!(e, Event::ModelUsage(stats) if stats.len() == 2)));
        let with_usage = r#"{"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":5,"cache_read_input_tokens":1200,"cache_creation_input_tokens":300,"output_tokens":420}}"#;
        assert!(parse(with_usage).contains(&Event::TurnTokens { input: 1505, output: 420 }));
    }

    use super::*;

    #[test]
    fn models_are_read_from_the_initialize_answer() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"k1","response":{"models":[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)"},{"value":"claude-fable-5-2","displayName":"Fable 5.2"},{"displayName":"no value"}]}}}"#;
        let models = models(line, "k1").expect("an answer");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0], ModelOption { value: "default".into(), label: "Default (recommended)".into(), resolved: "claude-opus-5-5".into() });
        assert_eq!(models[1].resolved, "claude-fable-5-2");
        assert_eq!(super::models(line, "other"), None);
        assert_eq!(super::models(r#"{"type":"control_response","response":{"request_id":"k1","response":{}}}"#, "k1"), None);
    }

    #[test]
    fn slash_commands_are_read_from_the_initialize_answer() {
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"k1","response":{"commands":[
            {"name":"compact","description":"Free up context","argumentHint":"<instructions>"},
            {"name":"color","description":"Set the prompt bar color","argumentHint":""},
            {"name":"agents","description":"(removed) Manage subagents","argumentHint":""},
            {"name":"__remote","description":"internal","argumentHint":""}]}}}"#;
        let commands = slash_commands(line, "k1").expect("an answer");
        assert_eq!(
            commands,
            vec![SlashCommand {
                name: "compact".into(),
                description: "Free up context".into(),
                argument_hint: "<instructions>".into()
            }]
        );
    }

    #[test]
    fn skills_named_with_spaces_are_typed_by_their_folder_name() {
        assert_eq!(invocation("macOS Native UI"), "macos-native-ui");
        assert_eq!(invocation("design:ux-copy"), "design:ux-copy");
    }

    #[test]
    fn built_in_commands_come_before_skills_and_plugins() {
        let line = r#"{"type":"control_response","response":{"request_id":"k1","response":{"commands":[
            {"name":"lint","description":"Run the linters (user)"},
            {"name":"design:critique","description":"(design) Get feedback"},
            {"name":"deploy","description":"Ship it (project)"},
            {"name":"init","description":"Initialize a CLAUDE.md"}]}}}"#;
        let commands = slash_commands(line, "k1").expect("an answer");
        let order: Vec<(&str, &str)> = commands.iter().map(|c| (c.name.as_str(), c.description.as_str())).collect();
        assert_eq!(
            order,
            [
                ("init", "Initialize a CLAUDE.md"),
                ("deploy", "Ship it"),
                ("lint", "Run the linters"),
                ("design:critique", "(design) Get feedback")
            ]
        );
    }

    #[test]
    fn other_lines_are_not_a_command_list() {
        assert_eq!(slash_commands(r#"{"type":"control_response","response":{"request_id":"other"}}"#, "k1"), None);
    }

    const FIXTURE: &str = include_str!("../../plugins/makelar-code/tests/fixtures/write-denied-then-allowed.jsonl");

    fn all_events() -> Vec<Event> {
        FIXTURE.lines().flat_map(parse).collect()
    }

    #[test]
    fn recorded_session_yields_the_expected_story() {
        let events = all_events();
        assert!(matches!(events.first(), Some(Event::Init { .. })));
        let tools: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                Event::ToolUse { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(tools, ["Read", "Write", "Write"]);
        let permissions = events.iter().filter(|e| matches!(e, Event::PermissionRequest { .. })).count();
        assert_eq!(permissions, 2);
        assert!(matches!(events.last(), Some(Event::Result { is_error: false, cost_usd: Some(_), .. })));
    }

    #[test]
    fn denied_tool_comes_back_as_an_error_result() {
        let errors = all_events()
            .into_iter()
            .filter(|e| matches!(e, Event::ToolResult { is_error: true, .. }))
            .count();
        assert_eq!(errors, 1);
    }

    #[test]
    fn streamed_deltas_spell_the_final_text() {
        let events = all_events();
        let streamed: String = events
            .iter()
            .filter_map(|e| match e {
                Event::TextDelta(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let final_text = events.iter().rev().find_map(|e| match e {
            Event::Text(t) => Some(t.clone()),
            _ => None,
        });
        assert_eq!(Some(streamed), final_text);
    }

    #[test]
    fn token_counts_are_reported() {
        let events = all_events();
        let exact: u64 = events
            .iter()
            .filter_map(|e| match e {
                Event::OutputTokens(n) => Some(*n),
                _ => None,
            })
            .sum();
        assert_eq!(exact, 139 + 393 + 192 + 85, "one per message, from message_delta usage");
        assert!(events.iter().any(|e| matches!(e, Event::ThinkingTokens(n) if *n > 0)));
    }

    #[test]
    fn a_cancelled_request_is_parsed() {
        let events = parse(r#"{"type":"control_cancel_request","request_id":"r1"}"#);
        assert!(matches!(&events[..], [Event::PermissionCancelled { request_id }] if request_id == "r1"));
    }

    #[test]
    fn unknown_lines_are_ignored() {
        assert!(parse(r#"{"type":"rate_limit_event"}"#).is_empty());
        assert!(parse("not json").is_empty());
    }

    #[test]
    fn deny_response_has_the_sdk_shape() {
        let r = permission_response("abc", Answer::Deny("no"), &Value::Null);
        assert_eq!(r["response"]["request_id"], "abc");
        assert_eq!(r["response"]["response"]["behavior"], "deny");
    }

    #[test]
    fn always_allow_sends_the_suggested_rules_back() {
        let rules = serde_json::json!([{ "type": "addRules", "rules": [{ "toolName": "Write" }] }]);
        let r = permission_response("abc", Answer::AllowAlways(&rules), &Value::Null);
        assert_eq!(r["response"]["response"]["updatedPermissions"], rules);
    }

    #[test]
    fn permission_requests_carry_suggestions() {
        let suggestions = all_events().into_iter().find_map(|e| match e {
            Event::PermissionRequest { suggestions, .. } => Some(suggestions),
            _ => None,
        });
        assert!(suggestions.is_some_and(|s| !s.is_null()), "the recorded Write requests include suggestions");
    }

    #[test]
    fn control_responses_report_errors() {
        let ok = parse(r#"{"type":"control_response","response":{"subtype":"success","request_id":"m1","response":{"cancelled":true}}}"#);
        assert_eq!(
            ok,
            [Event::ControlResponse { request_id: "m1".into(), error: None, response: serde_json::json!({ "cancelled": true }) }]
        );
        let err = parse(r#"{"type":"control_response","response":{"subtype":"error","request_id":"m2","error":"bad mode"}}"#);
        assert_eq!(err, [Event::ControlResponse { request_id: "m2".into(), error: Some("bad mode".into()), response: Value::Null }]);
    }

    /// Recorded from Claude Code 2.1.316: a message sent mid-turn.
    #[test]
    fn queued_messages_report_their_lifecycle() {
        let line = r#"{"type":"command_lifecycle","command_uuid":"d1539af9-b49a-4a6d-b520-74cd9f5df1b8","state":"started","uuid":"ffd9","session_id":"56d3"}"#;
        assert_eq!(
            parse(line),
            [Event::CommandLifecycle { uuid: "d1539af9-b49a-4a6d-b520-74cd9f5df1b8".into(), state: "started".into() }]
        );
        let message = with_uuid(user_message("hi"), "u1");
        assert_eq!(message["uuid"], "u1");
        assert_eq!(message["message"]["content"], "hi");
    }

    #[test]
    fn main_agent_text_carries_its_uuid_and_todos_are_read() {
        let line = r#"{"type":"assistant","uuid":"a-1","parent_tool_use_id":null,"message":{"content":[
            {"type":"text","text":"Done."},
            {"type":"tool_use","id":"t1","name":"TodoWrite","input":{"todos":[
                {"content":"Write tests","activeForm":"Writing tests","status":"in_progress"},
                {"content":"Ship","activeForm":"Shipping","status":"pending"},
                {"content":"","status":"pending"}]}}]}}"#;
        let events = parse(line);
        assert!(events.contains(&Event::MessageUuid("a-1".into())));
        let todos = events.iter().find_map(|e| match e {
            Event::Todos(t) => Some(t.clone()),
            _ => None,
        });
        let todos = todos.expect("a to-do list");
        assert_eq!(todos.len(), 2, "empty entries are dropped");
        assert_eq!(todos[0].status, TodoStatus::InProgress);
        assert_eq!(todos[0].active_form, "Writing tests");

        let sub = r#"{"type":"assistant","uuid":"a-2","parent_tool_use_id":"t9","message":{"content":[{"type":"text","text":"x"}]}}"#;
        assert!(!parse(sub).iter().any(|e| matches!(e, Event::MessageUuid(_))), "a subagent's text isn't rated");
    }

    /// Recorded from Claude Code 2.1.310 with `--forward-subagent-text`.
    #[test]
    fn subagents_and_background_tasks_are_followed() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"a0a3","tool_use_id":"toolu_01","description":"Answer simple arithmetic question","subagent_type":"general-purpose","is_backgrounded":false,"task_type":"local_agent"}"#;
        assert_eq!(
            parse(started),
            [Event::TaskStarted { task_id: "a0a3".into(), tool_use_id: "toolu_01".into(), description: "Answer simple arithmetic question".into(), kind: "local_agent".into(), backgrounded: false }]
        );
        let updated = r#"{"type":"system","subtype":"task_updated","task_id":"a0a3","patch":{"status":"completed","end_time":1}}"#;
        assert_eq!(parse(updated), [Event::TaskStatus { task_id: "a0a3".into(), status: "completed".into(), output_file: None }]);
        let note = r#"{"type":"system","subtype":"task_notification","task_id":"b3j6","tool_use_id":"toolu_02","status":"completed","output_file":"/tmp/b3j6.output"}"#;
        assert_eq!(parse(note), [Event::TaskStatus { task_id: "b3j6".into(), status: "completed".into(), output_file: Some("/tmp/b3j6.output".into()) }]);

        let sub = r#"{"type":"assistant","parent_tool_use_id":"toolu_01","message":{"content":[{"type":"thinking","thinking":""},{"type":"text","text":"4"},{"type":"tool_use","id":"t","name":"Bash","input":{"command":"ls -la\nmore"}}]}}"#;
        assert_eq!(parse(sub), [
            Event::SubagentStep { parent: "toolu_01".into(), line: "4".into() },
            Event::SubagentStep { parent: "toolu_01".into(), line: "→ Bash ls -la".into() },
        ]);
        let prompt = r#"{"type":"user","parent_tool_use_id":"toolu_01","message":{"role":"user","content":"What is 2+2?"}}"#;
        assert!(parse(prompt).is_empty(), "the prompt is shown already");
        let partial = r#"{"type":"stream_event","parent_tool_use_id":"toolu_01","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"4"}}}"#;
        assert!(parse(partial).is_empty(), "never streamed into the main reply");
        let thinking = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Let me see"}}}"#;
        assert_eq!(parse(thinking), [Event::ThinkingText("Let me see".into())]);
    }

    #[test]
    fn uuids_are_version_4() {
        let a = new_uuid();
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(a, new_uuid());
    }

    #[test]
    fn interrupt_can_drop_the_queue() {
        assert!(interrupt("k", false)["request"].get("cancel_queued").is_none());
        assert_eq!(interrupt("k", true)["request"]["cancel_queued"], true);
    }

    #[test]
    fn mode_switch_message_shape() {
        let m = set_permission_mode("m1", "plan");
        assert_eq!(m["request"]["subtype"], "set_permission_mode");
        assert_eq!(m["request"]["mode"], "plan");
    }

    #[test]
    fn user_message_with_images_format() {
        let plain = user_message_with_images("hello", &[]);
        assert_eq!(plain["message"]["content"], "hello");

        let img = crate::image::PreparedImage {
            path: "/path/test.png".to_string(),
            media_type: "image/png".to_string(),
            data: "iVBORw0KGgoAAAANSUhEUg==".to_string(),
        };
        let with_img = user_message_with_images("look at this", &[img]);
        let content = with_img["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "look at this");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["source"]["data"], "iVBORw0KGgoAAAANSUhEUg==");
    }

    #[test]
    fn init_parses_mcp_servers() {
        let line = r#"{"type":"system","subtype":"init","model":"claude-3-7-sonnet","session_id":"s1","mcp_servers":[{"name":"postgres","status":"connected"},{"name":"memory","status":"connecting"}]}"#;
        let evs = parse(line);
        assert_eq!(
            evs,
            vec![Event::Init {
                model: "claude-3-7-sonnet".into(),
                session_id: "s1".into(),
                mcp_servers: vec![
                    ("postgres".into(), "connected".into()),
                    ("memory".into(), "connecting".into()),
                ]
            }]
        );
    }
}

