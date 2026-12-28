//! Pi's RPC records (`pi --mode rpc`, one JSON object per line) as the
//! events the panel cares about, and the commands it sends back.
//! Wire format: Pi's packages/coding-agent/docs/{rpc,rpc-commands,json,rpc-extension-ui}.md

use serde_json::{json, Value};

/// Title prefix of the approval questions asked by
/// ai-agent/extensions/korupsi-approval.ts.
pub const APPROVAL_MARKER: &str = "korupsi:approve ";

/// Title prefix of the questions asked by ai-agent/extensions/ask-user.ts.
pub const ASK_MARKER: &str = "korupsi:ask ";

/// One choice in an ask_user question.
#[derive(Debug, Clone, PartialEq)]
pub struct AskOption {
    pub label: String,
    pub description: String,
}

/// Tokens and cost of one assistant response, as Pi reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: f64,
    /// What the cached prompt tokens would have cost at the input price,
    /// minus what they did cost.
    pub cache_saved: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Answer to one of our commands (matched by `id`).
    Response { id: Option<String>, command: String, success: bool, error: Option<String>, data: Value },
    AgentStart,
    /// Pi has nothing more to do for this prompt.
    Settled { aborted: bool },
    ThinkingStart,
    ThinkingDelta(String),
    ThinkingEnd,
    TextStart,
    TextDelta(String),
    /// Final text of the block, replacing the streamed deltas.
    TextEnd(String),
    /// An assistant response finished.
    AssistantEnd { model: String, usage: Usage, error: Option<String> },
    ToolStart { id: String, name: String, args: Value },
    ToolUpdate { id: String, output: String },
    ToolEnd { id: String, output: String, is_error: bool },
    /// A tool call the approval extension wants the user to decide.
    Approval { request_id: String, tool: String, input: Value },
    /// The model asks the user something (ask_user): answered with
    /// `ask_answer`, or dismissed with `ui_cancel`.
    Ask { request_id: String, question: String, options: Vec<AskOption>, multi: bool, allow_custom: bool },
    /// Any other extension dialog: select, confirm, input or editor.
    Question { request_id: String, method: String, title: String, message: String, options: Vec<String> },
    /// Something worth a line in the conversation (retry, compaction, extension error).
    Notice { text: String, is_error: bool },
}

pub fn parse(line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let s = |key: &str| v[key].as_str().unwrap_or_default().to_string();
    let event = match v["type"].as_str().unwrap_or_default() {
        "response" => Event::Response {
            id: v["id"].as_str().map(str::to_string),
            command: s("command"),
            success: v["success"].as_bool().unwrap_or(false),
            error: v["error"].as_str().map(str::to_string),
            data: v["data"].clone(),
        },
        "agent_start" => Event::AgentStart,
        "agent_settled" => Event::Settled { aborted: v["aborted"].as_bool().unwrap_or(false) },
        "message_update" => return message_update(&v["assistantMessageEvent"]),
        "message_end" if v["message"]["role"] == "assistant" => {
            let m = &v["message"];
            let error = (m["stopReason"] == "error").then(|| m["errorMessage"].as_str().unwrap_or("The model returned an error.").to_string());
            Event::AssistantEnd { model: m["model"].as_str().unwrap_or_default().to_string(), usage: usage(&m["usage"]), error }
        }
        "tool_execution_start" => Event::ToolStart { id: s("toolCallId"), name: s("toolName"), args: v["args"].clone() },
        "tool_execution_update" => Event::ToolUpdate { id: s("toolCallId"), output: result_text(&v["partialResult"]) },
        "tool_execution_end" => Event::ToolEnd {
            id: s("toolCallId"),
            output: result_text(&v["result"]),
            is_error: v["isError"].as_bool().unwrap_or(false),
        },
        "extension_ui_request" => return ui_request(&v),
        "auto_retry_start" => Event::Notice {
            text: format!(
                "Retrying ({}/{}): {}",
                v["attempt"].as_u64().unwrap_or(0),
                v["maxAttempts"].as_u64().unwrap_or(0),
                v["errorMessage"].as_str().unwrap_or_default()
            ),
            is_error: false,
        },
        "auto_retry_end" if v["success"] == false => {
            Event::Notice { text: v["finalError"].as_str().unwrap_or("Retry failed.").to_string(), is_error: true }
        }
        "compaction_start" => Event::Notice { text: "Compacting the conversation…".into(), is_error: false },
        "extension_error" => Event::Notice { text: format!("Extension error: {}", s("error")), is_error: true },
        _ => return Vec::new(),
    };
    vec![event]
}

fn message_update(e: &Value) -> Vec<Event> {
    let text = |key: &str| e[key].as_str().unwrap_or_default().to_string();
    let event = match e["type"].as_str().unwrap_or_default() {
        "thinking_start" => Event::ThinkingStart,
        "thinking_delta" => Event::ThinkingDelta(text("delta")),
        "thinking_end" => Event::ThinkingEnd,
        "text_start" => Event::TextStart,
        "text_delta" => Event::TextDelta(text("delta")),
        "text_end" => Event::TextEnd(text("content")),
        _ => return Vec::new(),
    };
    vec![event]
}

fn ui_request(v: &Value) -> Vec<Event> {
    let request_id = v["id"].as_str().unwrap_or_default().to_string();
    let method = v["method"].as_str().unwrap_or_default();
    let title = v["title"].as_str().unwrap_or_default();
    if method == "select" {
        if let Some(p) = title.strip_prefix(ASK_MARKER).and_then(|j| serde_json::from_str::<Value>(j).ok()) {
            let options = p["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| AskOption {
                    label: o["label"].as_str().unwrap_or_default().to_string(),
                    description: o["description"].as_str().unwrap_or_default().to_string(),
                })
                .filter(|o| !o.label.is_empty())
                .collect::<Vec<_>>();
            return vec![Event::Ask {
                request_id,
                question: p["question"].as_str().unwrap_or_default().to_string(),
                multi: p["multiSelect"].as_bool().unwrap_or(false),
                // No options means an open question: the field is the only way to answer.
                allow_custom: p["allowCustom"].as_bool().unwrap_or(true) || options.is_empty(),
                options,
            }];
        }
        if let Some(payload) = title.strip_prefix(APPROVAL_MARKER).and_then(|j| serde_json::from_str::<Value>(j).ok()) {
            return vec![Event::Approval {
                request_id,
                tool: payload["tool"].as_str().unwrap_or_default().to_string(),
                input: payload["input"].clone(),
            }];
        }
    }
    match method {
        "select" | "confirm" | "input" | "editor" => vec![Event::Question {
            request_id,
            method: method.to_string(),
            title: title.to_string(),
            message: v["message"].as_str().unwrap_or_default().to_string(),
            options: v["options"].as_array().map(|o| o.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        }],
        "notify" => vec![Event::Notice {
            text: v["message"].as_str().unwrap_or_default().to_string(),
            is_error: v["notifyType"] == "error",
        }],
        // Status lines, widgets, titles: TUI decorations the panel doesn't draw.
        _ => Vec::new(),
    }
}

fn usage(u: &Value) -> Usage {
    let n = |key: &str| u[key].as_u64().unwrap_or(0);
    let price = |key: &str| u["cost"][key].as_f64().unwrap_or(0.0);
    let (input, cache_read) = (n("input"), n("cacheRead"));
    // Pi reports cost per kind of token; the input price per token comes from
    // this response itself, so it stays right for any model.
    let cache_saved = if input > 0 { (cache_read as f64 * price("input") / input as f64 - price("cacheRead")).max(0.0) } else { 0.0 };
    Usage { input, output: n("output"), cache_read, cache_write: n("cacheWrite"), cost: price("total"), cache_saved }
}

/// The text blocks of a tool result (`{content: [{type: "text", text}]}`).
fn result_text(result: &Value) -> String {
    match &result["content"] {
        Value::Array(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

pub fn prompt(id: &str, message: &str) -> Value {
    json!({ "id": id, "type": "prompt", "message": message })
}

pub fn abort(id: &str) -> Value {
    json!({ "id": id, "type": "abort" })
}

/// Asks which thinking levels the current model supports (`data.levels`).
pub fn get_thinking_levels(id: &str) -> Value {
    json!({ "id": id, "type": "get_available_thinking_levels" })
}

/// Asks for the session id (answered with `data.sessionId`).
pub fn get_state(id: &str) -> Value {
    json!({ "id": id, "type": "get_state" })
}

/// Answer to a `select` (the chosen option) or `input` (the text).
pub fn ui_value(request_id: &str, value: &str) -> Value {
    json!({ "type": "extension_ui_response", "id": request_id, "value": value })
}

/// Answer to an ask_user question: the picked options and/or the user's own text.
pub fn ask_answer(request_id: &str, answers: &[String], custom: Option<&str>) -> Value {
    let value = json!({ "answers": answers, "custom": custom });
    ui_value(request_id, &value.to_string())
}

pub fn ui_confirm(request_id: &str, confirmed: bool) -> Value {
    json!({ "type": "extension_ui_response", "id": request_id, "confirmed": confirmed })
}

pub fn ui_cancel(request_id: &str) -> Value {
    json!({ "type": "extension_ui_response", "id": request_id, "cancelled": true })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_text_and_thinking() {
        let delta = r#"{"type":"message_update","usage":{},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hel"}}"#;
        assert_eq!(parse(delta), [Event::TextDelta("Hel".into())]);
        let thinking = r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"hm"}}"#;
        assert_eq!(parse(thinking), [Event::ThinkingDelta("hm".into())]);
    }

    #[test]
    fn assistant_end_carries_usage_and_errors() {
        let line = r#"{"type":"message_end","message":{"role":"assistant","model":"deepseek-flash","stopReason":"stop",
            "usage":{"input":100,"output":20,"cacheRead":300,"cacheWrite":0,"totalTokens":420,"cost":{"total":0.0012}}}}"#;
        let usage = Usage { input: 100, output: 20, cache_read: 300, cache_write: 0, cost: 0.0012, cache_saved: 0.0 };
        assert_eq!(parse(line), [Event::AssistantEnd { model: "deepseek-flash".into(), usage, error: None }]);

        let failed = r#"{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"401","usage":{}}}"#;
        assert!(matches!(&parse(failed)[0], Event::AssistantEnd { error: Some(e), .. } if e == "401"));
    }

    #[test]
    fn cache_savings_use_the_responses_own_prices() {
        // 1,000 fresh tokens for $0.0003 ($0.30/M); 9,000 cached for $0.000054.
        let u = usage(&serde_json::json!({"input": 1000, "cacheRead": 9000, "cost": {"input": 0.0003, "cacheRead": 0.000054, "total": 0.0004}}));
        assert!((u.cache_saved - (0.0027 - 0.000054)).abs() < 1e-12, "{}", u.cache_saved);
        assert_eq!(usage(&serde_json::json!({"cacheRead": 9000})).cache_saved, 0.0, "no input price to compare with");
    }

    #[test]
    fn user_message_end_is_ignored() {
        assert!(parse(r#"{"type":"message_end","message":{"role":"user","content":"hi"}}"#).is_empty());
    }

    #[test]
    fn tool_lifecycle() {
        let start = r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls"}}"#;
        assert_eq!(parse(start), [Event::ToolStart { id: "c1".into(), name: "bash".into(), args: json!({"command": "ls"}) }]);
        let end = r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"a\nb"}]},"isError":false}"#;
        assert_eq!(parse(end), [Event::ToolEnd { id: "c1".into(), output: "a\nb".into(), is_error: false }]);
    }

    #[test]
    fn approval_select_becomes_an_approval() {
        let line = json!({
            "type": "extension_ui_request", "id": "u1", "method": "select",
            "title": format!("{APPROVAL_MARKER}{}", json!({"tool": "bash", "input": {"command": "rm x"}})),
            "options": ["Allow", "Always Allow", "Deny"],
        });
        assert_eq!(
            parse(&line.to_string()),
            [Event::Approval { request_id: "u1".into(), tool: "bash".into(), input: json!({"command": "rm x"}) }]
        );
    }

    #[test]
    fn ask_select_becomes_an_ask() {
        let payload = json!({
            "question": "Which login?",
            "options": [{"label": "Email", "description": "Password login"}, {"label": "OAuth"}],
            "multiSelect": true,
            "allowCustom": false,
        });
        let line = json!({"type": "extension_ui_request", "id": "u9", "method": "select",
            "title": format!("{ASK_MARKER}{payload}"), "options": ["Email", "OAuth"]});
        assert_eq!(
            parse(&line.to_string()),
            [Event::Ask {
                request_id: "u9".into(),
                question: "Which login?".into(),
                options: vec![
                    AskOption { label: "Email".into(), description: "Password login".into() },
                    AskOption { label: "OAuth".into(), description: String::new() },
                ],
                multi: true,
                allow_custom: false,
            }]
        );
        let open = json!({"type": "extension_ui_request", "id": "u10", "method": "select",
            "title": format!("{ASK_MARKER}{}", json!({"question": "Name?", "allowCustom": false})), "options": []});
        assert!(matches!(&parse(&open.to_string())[0], Event::Ask { allow_custom: true, .. }), "an open question always takes text");
    }

    #[test]
    fn ask_answer_carries_answers_and_custom_text() {
        let v = ask_answer("u9", &["Email".into()], Some("and magic links"));
        let inner: Value = serde_json::from_str(v["value"].as_str().unwrap()).unwrap();
        assert_eq!(inner, json!({"answers": ["Email"], "custom": "and magic links"}));
    }

    #[test]
    fn other_dialogs_become_questions() {
        let line = r#"{"type":"extension_ui_request","id":"u2","method":"confirm","title":"Clear?","message":"Sure?"}"#;
        assert_eq!(
            parse(line),
            [Event::Question { request_id: "u2".into(), method: "confirm".into(), title: "Clear?".into(), message: "Sure?".into(), options: vec![] }]
        );
        let status = r#"{"type":"extension_ui_request","id":"u3","method":"setStatus","statusKey":"k"}"#;
        assert!(parse(status).is_empty());
    }

    #[test]
    fn responses_keep_their_id() {
        let line = r#"{"id":"k1","type":"response","command":"prompt","success":false,"error":"busy"}"#;
        assert!(matches!(&parse(line)[0], Event::Response { id: Some(id), success: false, error: Some(e), .. } if id == "k1" && e == "busy"));
    }

    #[test]
    fn garbage_is_ignored() {
        assert!(parse("not json").is_empty());
        assert!(parse(r#"{"type":"queue_update"}"#).is_empty());
    }
}
