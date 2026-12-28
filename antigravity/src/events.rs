//! Parser for Google Antigravity (`agy`) CLI stream-json events.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
}

impl Usage {
    pub fn parse(val: &Value) -> Option<Self> {
        let u = val.as_object()?;
        Some(Usage {
            input_tokens: u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
            thinking_tokens: u.get("thinking_tokens").and_then(Value::as_u64).unwrap_or(0),
            cache_read_tokens: u.get("cache_read_tokens").and_then(Value::as_u64).unwrap_or(0),
            total_tokens: u.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.thinking_tokens += other.thinking_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.total_tokens += other.total_tokens;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Init {
        conversation_id: String,
        cwd: String,
        tools: Vec<String>,
        permission_mode: String,
    },
    UserInput {
        step_index: usize,
    },
    TextDelta {
        step_index: usize,
        delta: String,
    },
    ThinkingDelta {
        step_index: usize,
        delta: String,
    },
    ResponseEnd {
        step_index: usize,
        duration: Option<f64>,
        usage: Option<Usage>,
    },
    ToolStart {
        step_index: usize,
        name: String,
        parameters: Value,
    },
    ToolEnd {
        step_index: usize,
        name: String,
        output: String,
        duration: Option<f64>,
        is_error: bool,
    },
    PermissionRequest {
        request_id: String,
        tool_name: String,
        input: Value,
    },
    Result {
        conversation_id: String,
        status: String,
        response: String,
        duration: f64,
        usage: Usage,
    },
    Notice {
        text: String,
        is_error: bool,
    },
    AuthRequired {
        url: String,
    },
}

pub fn parse(line: &str) -> Vec<Event> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    if let Some(idx) = trimmed.find("https://accounts.google.com/o/oauth2/auth") {
        let url_part = &trimmed[idx..];
        let clean_url = url_part.split_whitespace().next().unwrap_or(url_part);
        return vec![Event::AuthRequired { url: clean_url.to_string() }];
    }

    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return vec![Event::Notice { text: trimmed.to_string(), is_error: false }];
    };

    let Some(event_type) = val.get("event").and_then(Value::as_str) else {
        return Vec::new();
    };

    match event_type {
        "init" => {
            let conv_id = val.get("conversation_id").and_then(Value::as_str).unwrap_or_default().to_string();
            let init_obj = val.get("init");
            let cwd = init_obj.and_then(|i| i.get("cwd")).and_then(Value::as_str).unwrap_or_default().to_string();
            let tools = init_obj
                .and_then(|i| i.get("tools"))
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default();
            let permission_mode = init_obj
                .and_then(|i| i.get("permission_mode"))
                .and_then(Value::as_str)
                .unwrap_or("accept-edits")
                .to_string();

            vec![Event::Init {
                conversation_id: conv_id,
                cwd,
                tools,
                permission_mode,
            }]
        }
        "step_update" => {
            let Some(step) = val.get("step_update") else { return Vec::new() };
            let step_index = step.get("step_index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let state = step.get("state").and_then(Value::as_str).unwrap_or("ACTIVE");
            let step_type = step.get("step_type").and_then(Value::as_str).unwrap_or_default();

            match step_type {
                "user_input" => vec![Event::UserInput { step_index }],
                "agent_response" => {
                    let mut events = Vec::new();
                    if let Some(delta) = step.get("text_delta").and_then(Value::as_str) {
                        if !delta.is_empty() {
                            events.push(Event::TextDelta {
                                step_index,
                                delta: delta.to_string(),
                            });
                        }
                    }
                    if let Some(thought) = step.get("thinking_delta").and_then(Value::as_str) {
                        if !thought.is_empty() {
                            events.push(Event::ThinkingDelta {
                                step_index,
                                delta: thought.to_string(),
                            });
                        }
                    }
                    if state == "DONE" {
                        let duration = step.get("duration_seconds").and_then(Value::as_f64);
                        let usage = step.get("usage").and_then(Usage::parse);
                        events.push(Event::ResponseEnd {
                            step_index,
                            duration,
                            usage,
                        });
                    }
                    events
                }
                "thought" => {
                    if let Some(delta) = step.get("thinking_delta").or_else(|| step.get("text_delta")).and_then(Value::as_str) {
                        vec![Event::ThinkingDelta {
                            step_index,
                            delta: delta.to_string(),
                        }]
                    } else {
                        Vec::new()
                    }
                }
                "tool" => {
                    let tool_name = step.get("tool_name").and_then(Value::as_str).unwrap_or("tool").to_string();
                    let tool_info = step.get("tool_info");
                    let parameters = tool_info
                        .and_then(|ti| ti.get("parameters"))
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));

                    // Permission gate check: ask_permission / ask_custom_permission
                    if tool_name == "ask_permission" || tool_name == "ask_custom_permission" {
                        let request_id = format!("step-{}", step_index);
                        return vec![Event::PermissionRequest {
                            request_id,
                            tool_name: parameters.get("tool_name").and_then(Value::as_str).unwrap_or("command").to_string(),
                            input: parameters,
                        }];
                    }

                    if state == "ACTIVE" {
                        vec![Event::ToolStart {
                            step_index,
                            name: tool_name,
                            parameters,
                        }]
                    } else {
                        let output = tool_info
                            .and_then(|ti| ti.get("output").or_else(|| ti.get("result")).or_else(|| ti.get("error")))
                            .map(|v| if let Some(s) = v.as_str() { s.to_string() } else { v.to_string() })
                            .unwrap_or_default();
                        let duration = step.get("duration_seconds").and_then(Value::as_f64);
                        let is_error = state == "ERROR" || tool_info.is_some_and(|ti| ti.get("error").is_some());
                        vec![Event::ToolEnd {
                            step_index,
                            name: tool_name,
                            output,
                            duration,
                            is_error,
                        }]
                    }
                }
                "permission_request" | "ask_permission" => {
                    let request_id = step.get("request_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("step-{}", step_index));
                    let tool_name = step.get("tool_name").and_then(Value::as_str).unwrap_or("command").to_string();
                    let input = step.get("input").cloned().unwrap_or_else(|| serde_json::json!({}));
                    vec![Event::PermissionRequest {
                        request_id,
                        tool_name,
                        input,
                    }]
                }
                _ => Vec::new(),
            }
        }
        "result" => {
            let Some(res) = val.get("result") else { return Vec::new() };
            let conv_id = res.get("conversation_id").and_then(Value::as_str).unwrap_or_default().to_string();
            let status = res.get("status").and_then(Value::as_str).unwrap_or("SUCCESS").to_string();
            let response = res.get("response").and_then(Value::as_str).unwrap_or_default().to_string();
            let duration = res.get("duration_seconds").and_then(Value::as_f64).unwrap_or(0.0);
            let usage = res.get("usage").and_then(Usage::parse).unwrap_or_default();

            vec![Event::Result {
                conversation_id: conv_id,
                status,
                response,
                duration,
                usage,
            }]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_init_event() {
        let raw = r#"{"event":"init","conversation_id":"abc-123","init":{"cwd":"/test","tools":["read_file","write_to_file"],"permission_mode":"accept-edits"}}"#;
        let events = parse(raw);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0],
            Event::Init {
                conversation_id: "abc-123".into(),
                cwd: "/test".into(),
                tools: vec!["read_file".into(), "write_to_file".into()],
                permission_mode: "accept-edits".into(),
            }
        );
    }

    #[test]
    fn parses_user_input_and_text_delta() {
        let raw_user = r#"{"event":"step_update","step_update":{"conversation_id":"abc-123","step_index":0,"state":"DONE","step_type":"user_input"}}"#;
        assert_eq!(parse(raw_user), vec![Event::UserInput { step_index: 0 }]);

        let raw_delta = r#"{"event":"step_update","step_update":{"conversation_id":"abc-123","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello world"}}"#;
        assert_eq!(parse(raw_delta), vec![Event::TextDelta { step_index: 1, delta: "Hello world".into() }]);

        let raw_done = r#"{"event":"step_update","step_update":{"conversation_id":"abc-123","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"\n","duration_seconds":1.5,"usage":{"input_tokens":100,"output_tokens":20,"thinking_tokens":5,"cache_read_tokens":50,"total_tokens":120}}}"#;
        let done_events = parse(raw_done);
        assert_eq!(done_events.len(), 2);
        assert_eq!(done_events[0], Event::TextDelta { step_index: 1, delta: "\n".into() });
        assert!(matches!(done_events[1], Event::ResponseEnd { step_index: 1, duration: Some(1.5), usage: Some(_) }));
    }

    #[test]
    fn parses_tool_lifecycle() {
        let raw_start = r#"{"event":"step_update","step_update":{"conversation_id":"abc","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"src/lib.rs"}}}}"#;
        let start = parse(raw_start);
        assert_eq!(start.len(), 1);
        assert!(matches!(&start[0], Event::ToolStart { step_index: 2, name, .. } if name == "read_file"));

        let raw_end = r#"{"event":"step_update","step_update":{"conversation_id":"abc","step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","duration_seconds":0.05,"tool_info":{"name":"read_file","output":"pub fn test() {}"}}}"#;
        let end = parse(raw_end);
        assert_eq!(end.len(), 1);
        assert_eq!(
            end[0],
            Event::ToolEnd {
                step_index: 2,
                name: "read_file".into(),
                output: "pub fn test() {}".into(),
                duration: Some(0.05),
                is_error: false,
            }
        );
    }

    #[test]
    fn parses_result_event() {
        let raw = r#"{"event":"result","result":{"conversation_id":"abc","status":"SUCCESS","response":"All done","duration_seconds":4.2,"usage":{"input_tokens":500,"output_tokens":50,"thinking_tokens":0,"cache_read_tokens":100,"total_tokens":550}}}"#;
        let events = parse(raw);
        assert_eq!(events.len(), 1);
        if let Event::Result { status, response, duration, usage, .. } = &events[0] {
            assert_eq!(status, "SUCCESS");
            assert_eq!(response, "All done");
            assert_eq!(*duration, 4.2);
            assert_eq!(usage.total_tokens, 550);
        } else {
            panic!("Expected Event::Result");
        }
    }
}
