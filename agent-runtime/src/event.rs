//! What every engine reports, in one shape: the events the panel's state
//! takes (`State::apply`), and the tools it knows how to show.
//!
//! The tool vocabulary is Claude Code's (`Edit`/`Write` with `file_path`,
//! `TodoWrite`, `AskUserQuestion`…): the panel already shows those, so an
//! engine with other names translates its tools into these.

use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelUsageStats {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub thinking_tokens: u64,
    pub cost_usd: f64,
    pub context_window: u64,
}

impl ModelUsageStats {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_creation_tokens + self.thinking_tokens
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateLimitUpdate {
    pub five_hour_used_pct: Option<u8>,
    pub five_hour_resets_at: Option<u64>,
    pub weekly_used_pct: Option<u8>,
    pub weekly_resets_at: Option<u64>,
    pub overage_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Session started: model in use, id to resume it later, and connected MCP servers.
    Init { model: String, session_id: String, mcp_servers: Vec<(String, String)> },
    /// A piece of the reply being written.
    TextDelta(String),
    /// A finished block of the reply.
    Text(String),
    /// Claude decided to use a tool.
    ToolUse { id: String, name: String, input: Value },
    /// The tool's outcome.
    ToolResult { tool_use_id: String, output: String, is_error: bool },
    /// Claude needs the user's OK before using a tool. `suggestions` are
    /// Claude Code's "don't ask again" rules for this kind of call.
    PermissionRequest { request_id: String, tool_name: String, input: Value, suggestions: Value },
    /// Claude Code no longer waits for the answer to request `request_id`.
    PermissionCancelled { request_id: String },
    /// Claude Code answered one of our control requests (e.g. a mode switch);
    /// `response` is its payload (null when there's none).
    ControlResponse { request_id: String, error: Option<String>, response: Value },
    /// The uuid of the main agent's message whose text just arrived: what a
    /// rating names.
    MessageUuid(String),
    /// The main agent's to-do list (TodoWrite's input), as it now stands.
    Todos(Vec<Todo>),
    /// A message we sent was queued, started or finished by Claude Code
    /// (`command_lifecycle`): how a message typed mid-turn is steered in.
    CommandLifecycle { uuid: String, state: String },
    /// The folder the session works in (`init`'s `cwd`): a worktree's when
    /// started with `--worktree`.
    Cwd(String),
    /// Text of the main agent's thinking, when Claude Code sends it (with
    /// `showThinkingSummaries`; often it sends none).
    ThinkingText(String),
    /// A step of the subagent started by tool call `parent` (with
    /// `--forward-subagent-text`), as one line.
    SubagentStep { parent: String, line: String },
    /// A subagent or background command started (`task_started`).
    TaskStarted { task_id: String, tool_use_id: String, description: String, kind: String, backgrounded: bool },
    /// Its status changed ("running", "completed", "failed", "killed"…);
    /// `output_file` once it ended (`task_updated` / `task_notification`).
    TaskStatus { task_id: String, status: String, output_file: Option<String> },
    /// End of a turn. `context_window`: the main model's, when reported.
    Result { is_error: bool, text: String, cost_usd: Option<f64>, duration_ms: Option<u64>, context_window: Option<u64> },
    /// The turn's tokens in (prompt and cache) and out, from `result.usage`;
    /// comes just before its `Result`.
    TurnTokens { input: u64, output: u64 },
    /// Authoritative per-model token & cost breakdown from `result.modelUsage`.
    ModelUsage(Vec<ModelUsageStats>),
    /// Incremental token counts for a single assistant message.
    AssistantUsage(ModelUsageStats),
    /// Live rate limit window update from `rate_limit_event`.
    RateLimit(RateLimitUpdate),
    /// Tokens of context the last model call used (prompt + cache + reply):
    /// how full the conversation is.
    ContextTokens(u64),
    /// How long the prompt cache the last call wrote lives, in seconds
    /// (Claude: 300 on API keys, 3600 on subscriptions); sent only when the
    /// call wrote to the cache.
    PromptCacheTtl(u64),
    /// The model started thinking (Claude Code doesn't send the thoughts
    /// themselves, only how much thinking happens).
    Thinking,
    /// Estimated tokens of thinking since the last report.
    ThinkingTokens(u64),
    /// Exact output tokens of a finished message.
    OutputTokens(u64),
    /// A line worth showing in the conversation (a retry, an engine's
    /// warning or error).
    Notice { text: String, is_error: bool },
}

/// The tool Claude keeps its to-do list with.
pub const TODO_TOOL: &str = "TodoWrite";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// One entry of TodoWrite's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Todo {
    pub content: String,
    /// "Running the tests": what's shown while it's in progress.
    pub active_form: String,
    pub status: TodoStatus,
}

pub fn todos(input: &Value) -> Vec<Todo> {
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
    input["todos"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|t| Todo {
                    content: text(&t["content"]),
                    active_form: text(&t["activeForm"]),
                    status: match t["status"].as_str() {
                        Some("completed") => TodoStatus::Completed,
                        Some("in_progress") => TodoStatus::InProgress,
                        _ => TodoStatus::Pending,
                    },
                })
                .filter(|t| !t.content.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// One question of an AskUserQuestion call.
#[derive(Debug, Clone, PartialEq)]
pub struct AskQuestion {
    /// Short label ("Auth method").
    pub header: String,
    pub question: String,
    /// (label, description).
    pub options: Vec<(String, String)>,
    pub multi: bool,
}

/// The tool Claude uses to ask the user (it arrives as a permission request).
pub const ASK_TOOL: &str = "AskUserQuestion";
/// Asks the user for a password, token or key: typed into a
/// hidden field, kept out of the conversation.
pub const SECRET_TOOL: &str = "request_secret";
/// Links the conversation to the issue or pull request it's about:
/// the host keeps the link, the sidebar and Inspector show it.
pub const LINK_TOOL: &str = "link_issue";
/// Puts the conversation in a sidebar chat group, or takes it out:
/// the host keeps it, as the user's Move to Group.
pub const GROUP_TOOL: &str = "set_chat_group";

/// Whether tool `name` is `tool`, bare or as an MCP server's
/// (`mcp__makelar__<tool>`).
pub fn is_host_tool(name: &str, tool: &str) -> bool {
    name == tool || name.strip_prefix("mcp__").and_then(|n| n.split_once("__")).is_some_and(|(_, t)| t == tool)
}

pub fn ask_questions(input: &Value) -> Vec<AskQuestion> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    input["questions"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .map(|q| AskQuestion {
                    header: text(&q["header"]),
                    question: text(&q["question"]),
                    options: q["options"]
                        .as_array()
                        .map(|os| os.iter().map(|o| (text(&o["label"]), text(&o["description"]))).collect())
                        .unwrap_or_default(),
                    multi: q["multiSelect"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// AskUserQuestion's input with the user's answers added: Claude Code reads
/// `answers` (question text → chosen labels, several joined by ", ").
pub fn ask_answered_input(input: &Value, answers: &[(String, String)]) -> Value {
    let mut out = input.clone();
    out["answers"] = answers.iter().map(|(q, a)| (q.clone(), Value::String(a.clone()))).collect::<serde_json::Map<_, _>>().into();
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_tools_are_known_bare_or_over_mcp() {
        assert!(super::is_host_tool("set_chat_group", super::GROUP_TOOL));
        assert!(super::is_host_tool("mcp__makelar__set_chat_group", super::GROUP_TOOL));
        assert!(!super::is_host_tool("mcp__makelar__set_chat_groups", super::GROUP_TOOL));
        assert!(!super::is_host_tool("Bash", super::GROUP_TOOL));
    }
}
