//! The conversation as the panel shows it, built from Claude's events.
//! `apply` reports what changed so the renderer can patch one item
//! instead of resending the whole conversation for every streamed token.

use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agent::caps::Capabilities;
use crate::agent::kind::EngineKind;
use crate::agent::op::Op;
use crate::events::{self, AskQuestion, Event, ModelOption, SlashCommand, Todo, TodoStatus};

/// Longest tool output kept for display.
const MAX_OUTPUT_CHARS: usize = 4_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Pending,
    Allowed,
    /// Allowed, and Claude Code won't ask again for this kind of call.
    AllowedAlways,
    Denied,
    /// Never answered: Claude Code stopped waiting for it (it cancelled the
    /// request, the turn ended or it exited), so it can't be answered now.
    Expired,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    /// `at`: seconds since 1970, shown as the time it was sent.
    User { text: String, images: Vec<String>, at: f64, checkpoint: Option<crate::checkpoint::Checkpoint> },
    /// Claude thought before answering; `secs` once it finished.
    Thought { secs: Option<f64> },
    Assistant { text: String, streaming: bool },
    Tool { tool_use_id: String, name: String, input: Value, outcome: Option<(String, bool)> },
    /// `suggestions`: Claude Code's "don't ask again" rules (may be null).
    Permission { request_id: String, tool_name: String, input: Value, suggestions: Value, decision: Decision },
    Notice { text: String, is_error: bool },
    /// A side question (`/btw …`): answered from the conversation without
    /// becoming part of it. `answer` None while waiting.
    #[expect(dead_code, reason = "rows of the old inline /btw; side_chat.rs answers it now")]
    Aside { question: String, answer: Option<String>, failed: bool },
}

/// A subagent or background command Claude Code runs (`task_started`).
#[derive(Debug, Clone, PartialEq)]
pub struct BgTask {
    pub task_id: String,
    pub tool_use_id: String,
    pub description: String,
    /// "local_bash", "local_agent"…
    pub kind: String,
    /// "running", "completed", "failed", "killed"…
    pub status: String,
    pub backgrounded: bool,
    pub output_file: Option<String>,
}

impl BgTask {
    pub fn running(&self) -> bool {
        matches!(self.status.as_str(), "running" | "pending" | "")
    }
}

/// Claude Code's permission modes (`--permission-mode`) the panel offers,
/// as the extension names them. "Ask before edits" is `manual` in current
/// versions and `default` in older ones; only the ones the installed
/// version accepts are shown.
pub const PERMISSION_MODES: &[(&str, &str)] = &[
    ("manual", "Ask before edits"),
    ("default", "Ask before edits"),
    ("acceptEdits", "Edit automatically"),
    ("plan", "Plan mode"),
    ("auto", "Auto"),
    ("bypassPermissions", "Bypass permissions"),
];

/// A message typed while Claude works: sent to Claude Code at once, which
/// holds it and steers it into the turn at the next step.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
    pub uuid: String,
    pub text: String,
    pub images: Vec<String>,
}

/// A usage limit stopped the conversation: when it resets,
/// and what to do then.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimitHold {
    /// Seconds since 1970.
    pub resets_at: u64,
    /// Whether the reset time came from the engine (else a guess).
    pub known: bool,
    pub plan: LimitPlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitPlan {
    /// Offered: Resume at reset / Snooze until reset.
    Offered,
    /// "Continue" goes out by itself at the reset.
    Resume,
    /// A notification at the reset; nothing is sent.
    Snooze,
}

/// What one of our control requests asked, for reading its answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    McpStatus,
    /// Enable, disable, reconnect or sign out of `server`; `done` says it
    /// afterwards ("Disabled").
    McpAction { server: String, done: &'static str },
    McpAuth { server: String },
    PermissionRules,
    /// The Customize screen's lists.
    Skills,
    Hooks,
    Memory,
    /// Agents and output styles (`initialize`).
    Initialize,
    /// `export_conversation`: the transcript as text, to save.
    Export,
    /// A background task's output, for the Tasks view.
    TaskOutput { task_id: String },
    /// A title Claude Code made up for the conversation.
    Title,
    /// Settings ▸ status screens.
    Sandbox,
    Status,
    Context,
    Chrome,
    /// Feedback sent (`submit_feedback`).
    Feedback,
    /// Remote Control on (its session URL) or off.
    Remote { enabled: bool },
    /// Claude Code's findings about settings files (`get_settings`): for
    /// the file open in the editor, or for Settings ▸ Settings Files.
    SettingsErrors { path: Option<String> },
    /// Answers we don't need (a rating, a cancelled message).
    Ignore,
}

/// Id prefix of the control requests `State::control` makes.
const CONTROL_PREFIX: &str = "korupsi-ctl-";

/// Id prefix of our mode-switch control requests.
pub use agent_runtime::claude::MODE_REQUEST_PREFIX;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Success,
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubagentNode {
    pub id: String,
    pub name: String,
    pub prompt: String,
    /// The short task the Agent tool was given ("description").
    pub description: String,
    /// The model it asked for ("sonnet", "haiku"…); None inherits the chat's.
    pub model: Option<String>,
    pub status: SubagentStatus,
    /// Unix seconds it started, so the host can count while it runs.
    pub started_at: Option<f64>,
    pub duration_secs: Option<f64>,
    pub tokens: u64,
    pub output: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Stable id: "i0", "i1"… (the panel's node ids).
    pub id: String,
    pub kind: ItemKind,
}

/// What a change touched.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Nothing,
    /// One item was updated in place.
    Item(String),
    /// Items were added or the header changed: redraw everything.
    Full,
    /// Only the activity line (elapsed time, tokens) changed.
    Status,
}

/// Items in the panel at once. SwiftUI's cost is per item on screen and off
/// (a long conversation's thousands of items took seconds to lay out, and
/// hundreds of ms for each redraw), while keeping them here is cheap. So
/// `items` holds everything and only this many reach the panel. The same
/// window as the old Makelar panel (plugins/korupsi-agent, removed).
pub const CHAT_WINDOW: usize = 120;
/// How far the window moves when the user nears one of its ends. Less than
/// the window, so what's on screen is still there afterwards.
pub const CHAT_PAGE: usize = 50;

/// Share of the context window from which a fresh conversation is worth
/// suggesting: every message resends it all.
pub const CONTEXT_FULL: f64 = 0.8;

/// `State::transcript`: what a turn's steps show (Focus View aside).
pub const TRANSCRIPT_NORMAL: u8 = 0;
pub const TRANSCRIPT_VERBOSE: u8 = 1;
pub const TRANSCRIPT_QUIET: u8 = 2;

/// The mode after (Focus View, transcript) for ⌃O: Normal → Verbose →
/// Hide Successful → Focus View → Normal.
pub fn next_transcript_mode(focus: bool, transcript: u8) -> (bool, u8) {
    match (focus, transcript) {
        (true, _) => (false, TRANSCRIPT_NORMAL),
        (false, TRANSCRIPT_NORMAL) => (false, TRANSCRIPT_VERBOSE),
        (false, TRANSCRIPT_VERBOSE) => (false, TRANSCRIPT_QUIET),
        (false, _) => (true, TRANSCRIPT_NORMAL),
    }
}

/// What the Devices page shows.
#[derive(Debug, Default, Clone)]
pub struct DevicesPage {
    pub list: Vec<crate::devices::Device>,
    pub missing: Vec<String>,
    pub busy: Option<String>,
    pub message: Option<(String, bool)>,
}

/// An engine's own session of a chat that moved on to another engine.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineSeen {
    pub session_id: String,
    /// The id of the last row it saw (None: the chat was empty).
    pub last_item: Option<String>,
}

/// Where a fork left its original chat.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ForkPoint {
    /// The original's session (None: it had none yet).
    pub parent: Option<String>,
    pub parent_title: String,
    /// The last row the original already has: what comes after is the
    /// fork's own, moved up after each merge.
    pub after: Option<String>,
}

/// `/status` sections: (title, (label, value) rows).
pub type StatusRows = Vec<(String, Vec<(String, String)>)>;

/// Turns an effort level into the action that sets it.
type EffortAction = Box<dyn Fn(&str) -> String>;

#[derive(Debug, Default)]
pub struct State {
    pub items: Vec<Item>,
    /// A turn is running (activity line, Stop button).
    pub running: bool,
    /// When the current thinking started (a "Thought" item is open).
    thinking_since: Option<Instant>,
    /// When the current turn started, and its output tokens so far:
    /// exact for finished messages, estimated for the one being written.
    pub(crate) turn_since: Option<Instant>,
    turn_tokens: u64,
    /// The finished turn's tokens in and out (`Event::TurnTokens`), shown
    /// with "Done".
    turn_usage: Option<(u64, u64)>,
    live_tokens: u64,
    /// Model reported by Claude for this session.
    pub model: String,
    /// "default" or a model id: what the user picked.
    pub chosen_model: String,
    /// Custom model configured via settings (e.g. "deepseek-v4-pro[1m]").
    pub custom_model: Option<String>,
    /// One of `PERMISSION_MODES`.
    pub permission_mode: String,
    /// Modes the installed Claude Code accepts (empty until it's found).
    pub available_modes: Vec<String>,
    /// "default" or an effort level.
    pub chosen_effort: String,
    /// Effort levels this Claude Code accepts (from `claude --help`).
    pub effort_levels: Vec<String>,
    /// A mode switch was refused mid-turn: restart with the new mode before
    /// the next message.
    pub restart_needed: bool,
    pub session_id: Option<String>,
    pub total_cost_usd: f64,
    /// Whether the per-session budget warning notice was already shown.
    pub budget_warned: bool,
    /// Cumulative `(input, output, cache_read, cache_write, cost_usd)` already
    /// appended to `usage.jsonl` for this session so each turn logs its delta.
    pub logged_usage: (u64, u64, u64, u64, f64),
    /// Active `⌘K` inline edit streaming into `editor/inlineEditUpdate`.
    pub inline_edit_active: bool,
    pub inline_edit_buf: String,
    /// Cross-engine memory preamble already injected into this session's first turn.
    pub memory_injected: bool,
    /// When this tab was spawned by a scheduled task (`scheduler.rs`), its id
    /// and optional hard USD budget cap (`max_budget_usd`).
    pub scheduled_task_id: Option<String>,
    pub scheduled_budget_usd: Option<f64>,
    pub scheduled_budget_stopped: bool,
    /// Scheduled prompts this tab still owes a run record:
    /// a one-thread schedule's chat also has turns of its own.
    pub scheduled_runs: u32,
    /// The session's estimated cost when the scheduled run began: the
    /// budget cap is per run in a chat that carries on.
    pub scheduled_cost_base: f64,
    /// Cross-project Mission Control full-text search query & results.
    pub mission_query: String,
    pub mission_hits: Vec<crate::search_index::SearchHit>,
    /// Tokens the conversation fills now (last model call) and the model's
    /// window, once a turn reported it.
    pub context_tokens: u64,
    pub context_window: Option<u64>,
    /// Idle compaction (idle_compact.rs): when Claude was last
    /// called (epoch seconds), its prompt cache's lifetime, and the call a
    /// compaction was already sent after.
    pub last_call_at: Option<u64>,
    pub cache_ttl: Option<u64>,
    pub idle_compacted_for: Option<u64>,
    /// The "conversation is nearly full" tip was dismissed; it comes back
    /// once the context has dropped below `CONTEXT_FULL` and filled again.
    pub context_tip_hidden: bool,
    /// AskUserQuestion: the option picked per single-choice question, until
    /// the answer is sent; then the answers, shown on the card.
    pub ask_picks: HashMap<String, Vec<Option<usize>>>,
    pub ask_answers: HashMap<String, Vec<(String, String)>>,
    /// Files attached to a pending AskUserQuestion answer.
    pub ask_files: HashMap<String, Vec<String>>,
    /// Original and proposed content for Edit/Write tools, keyed by tool_use_id.
    pub tool_snapshots: HashMap<String, (String, String)>,
    /// `thread_launch` calls waiting for their result: tool id → the
    /// folder the new chat works in (it joins this chat's group).
    pub launches: HashMap<String, String>,
    /// Workspace folder, for showing short paths.
    pub workspace: Option<String>,
    /// Claude Code isn't installed or couldn't start.
    pub unavailable: Option<String>,
    /// What typing "/" offers (asked of Claude Code once both it and the
    /// workspace are known).
    pub commands: Vec<SlashCommand>,
    /// The models Claude Code offers, asked with the commands; empty until
    /// then (or from a Claude Code that doesn't say), when `MODELS` stands in.
    pub models: Vec<ModelOption>,
    /// The editor sent `initialize` (the workspace is known).
    pub initialized: bool,
    pub commands_requested: bool,
    /// Past conversation history panel is open.
    pub history_open: bool,
    pub history_query: String,
    pub sessions: Vec<crate::history::SessionSummary>,
    /// The sidebar's projects, pins and grouping, and the
    /// other projects' recent conversations: (folder, summary, running, unread).
    pub projects: crate::projects::Projects,
    pub other_sessions: Vec<(String, crate::history::SessionSummary, bool, bool, Option<String>)>,
    /// The worktree's Pull Request, as Check PR Status last found it
    /// (the thread details card).
    pub pr_status: Option<crate::worktree::PrStatus>,
    /// The workspace's worktrees, measured by git on a worker
    /// (`refresh_worktrees`); shared by the tabs.
    pub worktrees: Vec<crate::worktree::Status>,
    /// What this conversation changed, measured on a worker
    /// (`refresh_changes`), and the file previewed in the host's list.
    pub changes: Vec<crate::changes::FileChange>,
    /// What isn't committed where the chat works: the repository it's
    /// in first, then those inside its folder; empty outside git.
    pub git_changes: Vec<crate::changes::GitChanges>,
    pub changes_preview: Option<Value>,
    /// Bumped by each measuring: an older one that ends later is dropped.
    pub changes_generation: u64,
    /// The Changes tab's commit box: a message the chat's model drafted
    /// from the uncommitted diff, whether one is being drafted or the
    /// commit is running, and the last failure.
    pub commit_draft: Option<String>,
    pub commit_busy: bool,
    /// The next message suggested after the last turn,
    /// greyed in the empty composer; dropped when anything is sent.
    pub suggestion: Option<String>,
    /// The side chat (`/btw`, ⌘;): asked aside, never in the conversation.
    pub side: crate::side_chat::SideChat,
    /// The source-control hub (diffs, PRs, issues, links).
    pub scm: crate::scm_view::ScmState,
    /// Automations (webhook triggers, durable workflows, worktree cleanup).
    pub automation: crate::automation_view::AutoState,
    /// A PR or issue this new conversation is about, linked once it has a
    /// session id.
    pub pending_link: Option<crate::session_meta::LinkedItem>,
    /// A `/workflow` running in this conversation (Tasks ▸ Stop).
    pub workflow: Option<crate::background::WorkflowRun>,
    pub commit_error: Option<String>,
    /// The repository the draft, busy and error are about.
    pub commit_root: Option<String>,
    /// Settings / MCP panel is open.
    pub settings_open: bool,
    pub mcp_servers: Vec<crate::mcp::McpServer>,
    /// Image paths attached to the composer before being sent.
    pub pending_images: Vec<String>,
    pub auth_status: crate::claude::AuthStatus,
    pub subagents: Vec<SubagentNode>,
    pub agent_map_open: bool,
    pub selected_agent_id: Option<String>,
    pub graph_available: bool,
    pub graph_status: Option<String>,
    pub graph_building: bool,
    /// Where the panel's window on `items` ends; None follows the newest.
    pub chat_end: Option<usize>,
    pub usage_open: bool,
    pub refreshing_usage: bool,
    pub quota: crate::claude::ClaudeQuotaStatus,
    pub session_model_usage: Vec<crate::events::ModelUsageStats>,
    pub workspace_model_usage: Vec<crate::events::ModelUsageStats>,
    /// Messages typed while Claude works, until it takes them.
    pub queued: Vec<Queued>,
    /// Send now: the queue goes out one by one from here at
    /// the end of each turn, even on an engine that queues itself.
    pub drain_queue: bool,
    /// When the plan's limits reset (seconds since 1970; `rate_limit_event`).
    pub five_hour_resets_at: Option<u64>,
    pub weekly_resets_at: Option<u64>,
    /// A usage limit stopped the turn.
    pub limit: Option<LimitHold>,
    /// The project's actions (`.korupsi/actions.json`).
    pub scripts: Vec<crate::project_actions::Script>,
    /// The worktree's setup scripts have been started (once per tab).
    pub worktree_setup_started: bool,
    /// Queued messages the user took back, until Claude Code confirms: one
    /// it had already taken still shows.
    pub withdrawn: Vec<Queued>,
    /// Messages we send for Claude alone (a note after a partial review):
    /// not shown as yours when they start.
    pub silent: HashSet<String>,
    /// The main agent's to-do list.
    pub todos: Vec<Todo>,
    /// Reply item id → Claude Code's message uuid (what a rating names), and
    /// the rating given ("positive" / "negative").
    pub reply_uuids: HashMap<String, String>,
    /// The conversation so far, for an engine starting afresh after a
    /// rewind or fork it can't do itself (agy can't cut its own memory):
    /// the next message carries it as context.
    pub seed_context: Option<String>,
    /// What happened elsewhere for the next message to carry:
    /// the turns since a resumed engine last saw this chat, a fork merged
    /// back, a side chat merged in.
    pub handoff_context: Option<String>,
    /// Engine id → its own session of this chat and the last row it saw,
    /// so switching back to it resumes that and sends only the rest.
    pub engine_seen: HashMap<String, EngineSeen>,
    /// The chat this tab was forked from, for Merge Back.
    pub fork_point: Option<ForkPoint>,
    /// A rewind Codex's app server does in its own memory when it starts
    /// again.
    pub codex_revert: Option<agent_runtime::codex_app_server::Revert>,
    /// `makelarCode.failoverEngine` (`settings.rs`).
    pub failover_engine: Option<EngineKind>,
    /// This turn already moved to the failover engine (once per message).
    pub failed_over: bool,
    /// The last turn ended in an error (wakes a snoozed chat).
    pub last_turn_failed: bool,
    pub ratings: HashMap<String, String>,
    /// The reply just copied (its button says so for a moment).
    pub copied: Option<String>,
    /// Control requests waiting for an answer, by request id.
    controls: HashMap<String, Control>,
    next_control: u64,
    /// What to ask the engine, sent by whoever holds it next.
    pub outbox: Vec<Op>,
    /// The engine this tab runs on, and what it can do: what the panel offers.
    pub engine: EngineKind,
    pub caps: Capabilities,
    /// Settings ▸ the tab shown ("general", "claude", "antigravity", "makelar").
    pub settings_provider: String,
    /// Settings ▸ Claude Code ▸ the pane shown ("general", "permissions", "mcp", "account").
    pub settings_pane: String,
    /// The engine a new conversation starts on (the picker's choice).
    pub default_engine: EngineKind,
    /// Antigravity's model.
    pub antigravity_model: String,
    /// The models `agy models` offers the signed-in account (empty until
    /// checked: then agy's built-in list).
    pub agy_models: Vec<antigravity::agy::ModelChoice>,
    /// Antigravity's thinking effort: empty for agy's default.
    pub antigravity_effort: String,
    /// Selected model for Codex CLI (`"default"` or model id).
    pub codex_model: String,
    /// Selected model per ACP preset id (`"gemini" -> "gemini-2.5-pro"`).
    pub acp_models: HashMap<String, String>,
    /// Antigravity's context window, as set in Settings (agy doesn't say).
    pub antigravity_window: Option<u64>,
    /// Settings ▸ General: from what percent of the context window to
    /// suggest a fresh start (None: `CONTEXT_FULL`, 0: never).
    pub context_tip_at: Option<u8>,
    /// Makelar's connections and behavior, read when its Settings open.
    pub makelar_settings: Option<agent_backends::settings::Settings>,
    /// Antigravity's access settings, read when its Settings open.
    pub agy_settings: Option<antigravity::settings::AntigravitySettings>,
    /// The skills agy loads for this workspace (Settings ▸ Antigravity);
    /// what "/" offers an Antigravity tab.
    pub agy_skills: Vec<antigravity::skills::Skill>,
    /// Cross-engine progressive skills & conditional rules index.
    pub custom_index: agent_runtime::skills::CustomizationIndex,
    /// Cross-engine hooks discovered across ~/.korupsi, .agents, and .claude.
    pub cross_hooks: agent_runtime::hooks::HookRegistry,
    /// Disabled skill & rule names persisted without editing source files.
    pub disabled_skills: HashSet<String>,
    pub disabled_rules: HashSet<String>,
    /// OS-level sandbox & per-project security policy.
    pub sandbox_policy: agent_runtime::sandbox::SandboxPolicy,
    /// Active cross-engine Swarm board for this tab & modal toggle.
    pub swarm_board: Option<std::sync::Arc<agent_runtime::swarm::SwarmBoard>>,
    pub swarm_open: bool,
    /// Pi-style non-destructive DAG Session Tree & `/tree` modal toggle.
    pub session_tree: crate::session_tree::SessionTree,
    pub tree_open: bool,
    /// A Gemini API key is saved: Antigravity runs on it, not the sign-in.
    pub agy_api_key: bool,
    /// The quota and credits agy reported (Settings ▸ Antigravity ▸ Usage).
    pub agy_usage: Option<Result<antigravity::usage::Usage, String>>,
    pub agy_usage_loading: bool,
    /// Every other engine's plan limits (`engine_limits`), and when they
    /// were asked (Unix seconds).
    pub engine_limits: Option<Vec<crate::engine_limits::EngineLimits>>,
    pub engine_limits_at: u64,
    pub engine_limits_loading: bool,
    /// The usage dashboard's span in days (0 = 30).
    pub usage_span: u64,
    /// Whether Antigravity and Makelar can run now (Claude Code's comes
    /// from `unavailable` and `auth_status`); checked in the background.
    pub engine_checks: Vec<crate::engine::status::EngineStatus>,
    /// Engines turned off in their settings (`makelarCode.<engine>.enabled`):
    /// left out of the picker unless this chat runs on one.
    pub hidden_engines: Vec<EngineKind>,
    /// Pages to open in the browser (MCP sign-in).
    pub open_urls: Vec<String>,
    /// `mcp_servers` came from the running session (with status).
    pub mcp_live: bool,
    pub mcp_loading: bool,
    /// The outcome of the last MCP change, shown in Settings.
    pub mcp_message: Option<(String, bool)>,
    /// The Add Server form's transport: "stdio", "http" or "sse".
    pub mcp_transport: String,
    /// Permission rules, once the session listed them.
    pub rules: Option<Vec<crate::permissions::Rule>>,
    pub rules_loading: bool,
    pub rules_message: Option<(String, bool)>,
    /// `claudeCode.allowDangerouslySkipPermissions`.
    pub allow_bypass: bool,
    /// The user message a host's Rewind sheet offers to go back to
    /// (`host_sheets::rewind_value`).
    pub rewind_offer: Option<String>,
    /// `initialPermissionMode`: the mode a new conversation starts in.
    pub initial_mode: Option<String>,
    /// The plugin's own folder (remembered modes).
    pub data_dir: Option<String>,
    /// The file a diff review showed, by permission request: what a partly
    /// accepted change is applied to.
    pub reviewed_originals: HashMap<String, String>,
    /// The title the user gave this conversation.
    pub custom_title: Option<String>,
    /// Renamed before Claude Code knew the conversation: tell it once it does.
    pub rename_pending: bool,
    /// The rename field is shown (header), or for which past conversation.
    pub renaming: bool,
    pub history_renaming: Option<String>,
    /// The next start resumes into a copy (`--fork-session`): a forked tab.
    pub fork_next: bool,
    /// A fork from a reply: the copy ends at this message of Claude Code's
    /// (`--resume-session-at`), with the next start only.
    pub resume_at: Option<String>,
    /// Files to show in Finder (an export).
    pub reveal_paths: Vec<String>,
    /// The Customize screen and its lists, read when it opens.
    pub customize_open: bool,
    pub customize_section: String,
    pub customize_message: Option<(String, bool)>,
    pub plugins: Option<crate::customize::Plugins>,
    pub plugins_loading: bool,
    pub plugin_query: String,
    pub skills: Option<Vec<crate::customize::Skill>>,
    pub skill_query: String,
    pub hooks: Option<crate::customize::Hooks>,
    pub hook_event: String,
    pub memory: Option<crate::customize::Memory>,
    pub agents: Option<Vec<crate::customize::Agent>>,
    pub styles: Option<crate::customize::Styles>,
    /// Customize lists asked of the session, not yet answered.
    pub customize_pending: usize,
    /// Display and composer settings.
    pub ui: crate::settings::UiSettings,
    /// `/goal`: what this conversation keeps going for.
    pub goal: Option<crate::goal::Goal>,
    /// Only prompts and replies (Focus View).
    pub focus_view: bool,
    /// How much of a turn's steps shows outside Focus View:
    /// `TRANSCRIPT_NORMAL` folds a finished turn's reads into one line,
    /// `TRANSCRIPT_VERBOSE` folds nothing, `TRANSCRIPT_QUIET` hides the
    /// steps that succeeded (failures, edits and running steps stay).
    pub transcript: u8,
    /// The to-do strip above the composer is open (a window drawing its
    /// own chrome starts it folded to one line).
    pub todos_open: bool,
    /// The host draws the panel's header itself when the panel fills a
    /// window (Vibe mode says so in `panel:opened`): the header, tab strip
    /// and their bars go, and the host gets `_toolbar` instead.
    pub host_chrome: bool,
    /// Files and folders attached to the next message (as @-mentions).
    pub pending_files: Vec<String>,
    /// API keys pasted into the composer, to check and secure before
    /// sending: (name, value).
    pub pasted_keys: Vec<(String, String)>,
    /// What Claude thought, by Thought item, when Claude Code sends it.
    pub thought_texts: HashMap<String, String>,
    /// A subagent's steps, by the tool call that started it.
    pub subagent_steps: HashMap<String, Vec<String>>,
    /// Subagents and background commands, in start order.
    pub tasks: Vec<BgTask>,
    /// When each task (by tool use id) started, and when Claude Code was
    /// last asked to move it to the background for a waiting message
    /// (`steer_background_due`).
    pub task_started_at: HashMap<String, Instant>,
    pub steer_asked: HashMap<String, Instant>,
    pub tasks_open: bool,
    /// The output shown in the Tasks view: (task id, text).
    pub task_output: Option<(String, String)>,
    /// Bookmarked replies (`bookmark_key` of their text).
    pub bookmarks: HashSet<String>,
    /// Where the session works (a worktree's folder), once Claude Code said.
    pub session_cwd: Option<String>,
    /// Start the next session in a new worktree of this name.
    pub worktree_name: Option<String>,
    /// Settings ▸ General ▸ Text Generation ▸ Test: running, and how it went.
    pub textgen_testing: bool,
    pub textgen_test: Option<(String, bool)>,
    /// Settings ▸ General ▸ Voice: a model downloading or a test running,
    /// and how the last step went.
    pub voice_busy: Option<String>,
    pub voice_outcome: Option<(String, bool)>,
    /// `worktree_name` is a stand-in: the text generator names the worktree
    /// from the first message before it is made.
    pub worktree_auto: bool,
    /// What that name is asked from: the message that starts the session.
    pub worktree_hint: Option<String>,
    /// The worktree name field is shown.
    pub worktree_naming: bool,
    /// Restored with a turn that was running: the next start goes on with
    /// it, and the activity line shows once Claude Code does.
    pub continue_pending: bool,
    pub awaiting_resume: bool,
    /// A title was asked of Claude Code (once per conversation).
    pub title_requested: bool,
    /// The tab finished something while not shown.
    pub unread: bool,
    /// Archived, grouped and unread conversations, closed tabs (shared by
    /// the tabs; written by the panel).
    pub meta: crate::session_meta::SessionMeta,
    /// MCP servers and skills off in this chat before it has a session id
    /// to keep them under (tool_overrides.rs).
    pub tools_off: Vec<String>,
    /// History: "all", "unread", "open", "archived", or "group:<name>".
    pub history_filter: String,
    /// The workspace's git branch and its local branches.
    pub git_branch: Option<String>,
    pub git_branches: Vec<String>,
    /// A worktree tab's own branch.
    pub worktree_branch: Option<String>,
    /// A merge, push or worktree removal is running.
    pub git_busy: bool,
    /// Watched pull requests: (chat, PR number, what it saw).
    pub pr_watched: Vec<(String, u64, String)>,
    /// A push is running: set it to stop the push.
    pub push_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// History: the conversation a new group is being named for.
    pub history_grouping: Option<String>,
    /// Settings: the sandbox, `/status`, Claude in Chrome, fast mode.
    pub sandbox: Option<crate::extras::Sandbox>,
    pub status_rows: Option<StatusRows>,
    pub chrome: Option<crate::extras::Chrome>,
    /// Fast mode: "on" / "off", and why it can't be turned on.
    pub fast_mode: Option<(String, Option<String>)>,
    /// The outcome of the last settings change, shown in Settings.
    pub settings_message: Option<(String, bool)>,
    /// Google's sign-in page, while Antigravity's sign-in waits for its code.
    pub agy_sign_in_url: Option<String>,
    /// The settings files checked: (label, path, problems).
    pub settings_check: Option<Vec<(String, String, Vec<String>)>>,
    /// What fills the context window (Usage).
    pub context_usage: Option<crate::extras::ContextUsage>,
    /// Signed in from the panel: the account is read again.
    pub login_finished: bool,
    /// Remote Control: available, and the session's URL while on.
    pub remote_available: bool,
    pub remote_url: Option<String>,
    /// Claude Design: signed in, or the page to sign in on.
    pub design_signed_in: Option<bool>,
    pub design_url: Option<String>,
    /// The feedback form is open; how sending went.
    pub feedback_open: bool,
    pub feedback_message: Option<(String, bool)>,
    /// Context going with the next message: (label, text), e.g. terminal
    /// output or browser tabs.
    pub extra_context: Vec<(String, String)>,
    /// The onboarding checklist was dismissed.
    pub onboarding_hidden: bool,
    /// The Welcome page: every engine, what it needs, and the
    /// conversations from elsewhere that continue here.
    pub welcome_open: bool,
    /// Folders agents worked in outside the app, not projects yet:
    /// None until Welcome has looked.
    pub outside: Option<Vec<crate::outside::Found>>,
    /// The Devices page: Simulators and Android devices.
    pub devices: Option<DevicesPage>,
    /// The Diagnostics page, as last read: processes, log errors.
    pub diagnostics: Option<(Vec<crate::diagnostics::Proc>, Vec<String>)>,
    /// The ACP Registry page (`/acp`).
    pub acp_registry: Option<crate::acp_registry_page::RegistryPage>,
    /// Requests for the editor, sent by whoever flushes the outbox.
    pub editor_requests: Vec<(String, Value)>,
    /// Cloud sessions (History ▸ Cloud), or why they couldn't be listed.
    pub remote_sessions: Option<Vec<crate::remote::RemoteSession>>,
    pub remote_error: Option<String>,
    pub remote_loading: bool,
    /// Bring this cloud session here when the tab's session starts.
    pub teleport_id: Option<String>,
    /// What `/usage-credits` said.
    pub credits_message: Option<(String, bool)>,
    /// Stable draft identifier before an engine assigns `session_id` (used for live phone sync).
    pub draft_id: u64,
    /// Unix timestamp (seconds) when this unsaved conversation was opened.
    pub draft_created_at: f64,
    next_id: usize,
}

/// Steps kept per subagent.
const MAX_SUBAGENT_STEPS: usize = 200;

/// A reply's bookmark key: a hash of its text (FNV-1a), the same after the
/// conversation is reopened.
pub fn bookmark_key(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.trim().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

impl State {
    pub fn new() -> Self {
        let auth_status = crate::claude::AuthStatus::default();
        let quota = crate::claude::fetch_quota_status(&auth_status);
        State {
            chosen_model: "default".into(),
            permission_mode: "manual".into(),
            chosen_effort: "default".into(),
            mcp_transport: "stdio".into(),
            customize_section: "plugins".into(),
            history_filter: "all".into(),
            auth_status,
            quota,
            draft_id: crate::phone_sync::next_draft_id(),
            draft_created_at: crate::phone_sync::now_secs(),
            ..State::default()
        }
    }

    /// The model menu's choices, as (`--model` value, name).
    pub fn model_options(&self) -> Vec<(String, String)> {
        if self.models.is_empty() {
            crate::view::MODELS.iter().map(|(id, label)| (id.to_string(), label.to_string())).collect()
        } else {
            self.models.iter().map(|m| (m.value.clone(), m.label.clone())).collect()
        }
    }

    /// Antigravity's models: what `agy models` listed, else its built-in list.
    pub fn agy_model_options(&self) -> Vec<(String, String)> {
        if self.agy_models.is_empty() {
            crate::engine::antigravity::models().iter().map(|(id, label)| (id.to_string(), label.to_string())).collect()
        } else {
            self.agy_models.iter().map(|m| (m.id.clone(), m.label.clone())).collect()
        }
    }

    /// What the Orchestrator's Planner and Executor can run on (agy's list,
    /// else its built-in one).
    pub fn agy_orchestrator_roles(&self) -> Vec<(String, String)> {
        let models = if self.agy_models.is_empty() {
            self.agy_model_options().into_iter().map(|(id, label)| antigravity::agy::ModelChoice { id, label, efforts: Vec::new() }).collect()
        } else {
            self.agy_models.clone()
        };
        antigravity::agy::orchestrator_role_options(&models)
    }

    /// The thinking efforts agy lists for model `id` (none before it's asked).
    pub fn agy_efforts(&self, id: &str) -> Vec<String> {
        self.agy_models.iter().find(|m| m.id == id).map(|m| m.efforts.clone()).unwrap_or_default()
    }

    /// The effort agy runs model `id` on: the one picked if it has it,
    /// else Medium, else its first; empty for a model without efforts.
    pub fn agy_effort_for(&self, id: &str) -> String {
        let efforts = self.agy_efforts(id);
        [self.antigravity_effort.as_str(), "medium"]
            .into_iter()
            .find(|e| efforts.iter().any(|x| x == e))
            .map(str::to_string)
            .or_else(|| efforts.first().cloned())
            .unwrap_or_default()
    }

    /// The action that moves the thinking effort one level `up` or down
    /// (⌃⇧. / ⌃⇧,), and the new level; None at the end or for
    /// an engine without levels. Claude's "default" counts as Medium (else
    /// the middle level).
    pub fn effort_step(&self, up: bool) -> Option<(String, String)> {
        let (levels, current, action): (Vec<String>, String, EffortAction) = if self.engine == EngineKind::Antigravity {
            let id = antigravity::agy::normalize_model_id(&self.antigravity_model);
            let current = self.agy_effort_for(&id);
            (self.agy_efforts(&id), current, Box::new(move |e| format!("agy_pick:{id}@{e}")))
        } else {
            (self.effort_levels.clone(), self.chosen_effort.clone(), Box::new(|e| format!("effort:{e}")))
        };
        let at = levels.iter().position(|l| *l == current).or_else(|| levels.iter().position(|l| l == "medium")).unwrap_or(levels.len() / 2);
        let to = if up { at + 1 } else { at.checked_sub(1)? };
        let level = levels.get(to)?;
        Some((action(level), level.clone()))
    }

    /// The name of Antigravity's model, else its id.
    pub fn agy_model_label(&self) -> String {
        let id = antigravity::agy::normalize_model_id(&self.antigravity_model);
        self.agy_model_options().into_iter().find(|(m, _)| *m == id).map_or_else(|| antigravity::agy::format_model_name(&id), |(_, label)| label)
    }

    /// The name of model `id`: an offered model's (by its value or the
    /// model it is, so a full id saved earlier still reads "Opus 5.5"),
    /// else `MODELS`'.
    pub fn model_label(&self, id: &str) -> Option<String> {
        let offered = self.models.iter().find(|m| m.value == id).or_else(|| self.models.iter().find(|m| m.resolved == id && m.value != "default"));
        offered.map(|m| m.label.clone()).or_else(|| crate::view::MODELS.iter().find(|(m, _)| *m == id).map(|(_, label)| label.to_string()))
    }

    pub fn apply_settings(&mut self, settings: &crate::settings::ClaudeSettings) {
        self.ui = settings.ui.clone();
        settings.ui.activity_profile.set_current();
        agent_runtime::linked::set_allowed_rules(settings.ui.linked_allow.clone());
        crate::image::set_resize(settings.ui.resize_images);
        self.failover_engine = settings.failover_engine;
        self.allow_bypass = settings.allow_bypass;
        self.initial_mode = settings.initial_permission_mode.clone();
        if !self.allow_bypass && self.permission_mode == "bypassPermissions" {
            self.permission_mode = self.ask_mode().to_string();
        }
        if let Some(custom) = &settings.selected_model {
            self.custom_model = Some(custom.clone());
            if self.chosen_model == "default" || self.chosen_model.is_empty() {
                self.chosen_model = custom.clone();
            }
        } else {
            if self.custom_model.as_deref() == Some(self.chosen_model.as_str()) {
                self.chosen_model = "default".into();
            }
            self.custom_model = None;
        }
    }

    /// A new tab's state: the same workspace, Claude Code and settings, no
    /// conversation.
    /// A chat this one started (`thread_launch`'s result, `{"id": …}`)
    /// goes in this chat's group, in this folder's list and in its own
    /// folder's.
    fn adopt_child(&mut self, cwd: &str, output: &str) {
        let (Some(session), Some(dir), Some(ws)) = (self.session_id.clone(), self.data_dir.clone(), self.workspace.clone()) else { return };
        let Some(child) = serde_json::from_str::<Value>(output.trim()).ok().and_then(|v| v["id"].as_str().map(String::from)) else { return };
        let dir = std::path::Path::new(&dir);
        let mut meta = crate::session_meta::SessionMeta::load(dir, &ws);
        let Some(group) = meta.group_of(&session).map(String::from) else { return };
        meta.set_group(&child, Some(&group));
        meta.save(dir, &ws);
        self.meta = meta;
        if !cwd.is_empty() && cwd != ws {
            let mut theirs = crate::session_meta::SessionMeta::load(dir, cwd);
            theirs.set_group(&child, Some(&group));
            theirs.save(dir, cwd);
        }
    }

    pub fn for_new_tab(&self) -> State {
        let mut s = State::new();
        s.workspace = self.workspace.clone();
        s.data_dir = self.data_dir.clone();
        s.pr_watched = self.pr_watched.clone();
        s.initialized = self.initialized;
        s.commands_requested = self.commands_requested;
        s.commands = self.commands.clone();
        s.models = self.models.clone();
        s.unavailable = self.unavailable.clone();
        s.effort_levels = self.effort_levels.clone();
        s.available_modes = self.available_modes.clone();
        s.allow_bypass = self.allow_bypass;
        s.custom_model = self.custom_model.clone();
        s.chosen_model = self.chosen_model.clone();
        s.chosen_effort = self.chosen_effort.clone();
        s.permission_mode = self.permission_mode.clone();
        s.auth_status = self.auth_status.clone();
        s.quota = self.quota.clone();
        s.five_hour_resets_at = self.five_hour_resets_at;
        s.weekly_resets_at = self.weekly_resets_at;
        s.scripts = self.scripts.clone();
        s.sessions = self.sessions.clone();
        s.worktrees = self.worktrees.clone();
        s.mcp_servers = self.mcp_servers.clone();
        s.graph_available = self.graph_available;
        s.graph_status = self.graph_status.clone();
        s.workspace_model_usage = self.workspace_model_usage.clone();
        s.ui = self.ui.clone();
        s.focus_view = self.focus_view;
        s.transcript = self.transcript;
        s.host_chrome = self.host_chrome;
        s.meta = self.meta.clone();
        s.git_branch = self.git_branch.clone();
        s.git_branches = self.git_branches.clone();
        s.onboarding_hidden = self.onboarding_hidden;
        s.remote_available = self.remote_available;
        s.fast_mode = self.fast_mode.clone();
        // A new tab runs on what this one does.
        s.set_engine(self.engine);
        s.default_engine = self.default_engine;
        s.antigravity_model = self.antigravity_model.clone();
        s.agy_models = self.agy_models.clone();
        s.antigravity_effort = self.antigravity_effort.clone();
        s.codex_model = self.codex_model.clone();
        s.acp_models = self.acp_models.clone();
        s.antigravity_window = self.antigravity_window;
        s.context_tip_at = self.context_tip_at;
        s.engine_checks = self.engine_checks.clone();
        s.hidden_engines = self.hidden_engines.clone();
        s.custom_index = self.custom_index.clone();
        s.cross_hooks = self.cross_hooks.clone();
        s.disabled_skills = self.disabled_skills.clone();
        s.disabled_rules = self.disabled_rules.clone();
        s.sandbox_policy = self.sandbox_policy.clone();
        s
    }

    /// Selected model for Codex or an ACP engine (`"default"` when unset).
    pub fn runtime_model(&self) -> String {
        match self.engine {
            EngineKind::Codex => {
                if self.codex_model.is_empty() { "default".into() } else { self.codex_model.clone() }
            }
            EngineKind::Acp(_) => self
                .engine
                .acp_preset()
                .and_then(|p| self.acp_models.get(p.id))
                .filter(|m| !m.is_empty())
                .cloned()
                .unwrap_or_else(|| "default".into()),
            _ => "default".into(),
        }
    }

    /// The models a chat on `kind` can be started with, `(id, label)`;
    /// empty for engines whose model comes from their own settings
    /// (Makelar, API, Pi, Custom CLI).
    pub fn model_choices_for(&self, kind: EngineKind) -> Vec<(String, String)> {
        let presets = |list: &[(&str, &str)]| list.iter().map(|(id, l)| ((*id).to_string(), (*l).to_string())).collect::<Vec<_>>();
        match kind {
            EngineKind::Claude => self.model_options(),
            EngineKind::Antigravity => self.agy_model_options(),
            EngineKind::Codex => presets(crate::engine::runtime::CODEX_MODELS),
            EngineKind::Acp(_) => kind.acp_preset().map(|p| presets(crate::engine::runtime::acp_model_presets(p.id))).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// The model chosen now for chats on `kind` ("" for engines without
    /// one here, see `model_choices_for`).
    pub fn model_for(&self, kind: EngineKind) -> String {
        match kind {
            EngineKind::Claude => self.chosen_model.clone(),
            EngineKind::Antigravity => self.antigravity_model.clone(),
            EngineKind::Codex => if self.codex_model.is_empty() { "default".into() } else { self.codex_model.clone() },
            EngineKind::Acp(_) => kind.acp_preset().and_then(|p| self.acp_models.get(p.id)).filter(|m| !m.is_empty()).cloned().unwrap_or_else(|| "default".into()),
            _ => String::new(),
        }
    }

    /// This tab's model for `kind`, before its session starts (a scheduled
    /// task's own model). The saved choice stays as it was.
    pub fn set_model_for(&mut self, kind: EngineKind, model: &str) {
        if model.is_empty() {
            return;
        }
        match kind {
            EngineKind::Claude => self.chosen_model = model.to_string(),
            EngineKind::Antigravity => self.antigravity_model = model.to_string(),
            EngineKind::Codex => self.codex_model = model.to_string(),
            EngineKind::Acp(_) => {
                if let Some(p) = kind.acp_preset() {
                    self.acp_models.insert(p.id.to_string(), model.to_string());
                }
            }
            _ => {}
        }
    }

    /// Model menu options `(id, label)` for Codex or an ACP engine.
    pub fn runtime_model_options(&self) -> Vec<(String, String)> {
        let presets: &[(&str, &str)] = match self.engine {
            EngineKind::Codex => crate::engine::runtime::CODEX_MODELS,
            EngineKind::Acp(_) => self
                .engine
                .acp_preset()
                .map(|p| crate::engine::runtime::acp_model_presets(p.id))
                .unwrap_or(&[("default", "Default model")]),
            _ => &[("default", "Default model")],
        };
        let mut out: Vec<(String, String)> = presets.iter().map(|(id, lbl)| ((*id).to_string(), (*lbl).to_string())).collect();
        let current = self.runtime_model();
        if current != "default" && !out.iter().any(|(id, _)| id == &current) {
            out.push((current.clone(), current));
        }
        out
    }

    /// Whether `kind` can run now, and the fix when it can't.
    /// The engines the pickers offer: the core ones, installed ACP CLIs / Pi /
    /// Custom CLI when ready, and this conversation's and the default's.
    pub fn offered_engines(&self) -> Vec<EngineKind> {
        let mut out: Vec<EngineKind> = EngineKind::CORE.into_iter().filter(|k| !self.hidden_engines.contains(k)).collect();
        for c in &self.engine_checks {
            if matches!(c.kind, EngineKind::Acp(_) | EngineKind::Pi | EngineKind::Custom) && c.ready && !out.contains(&c.kind) && !self.hidden_engines.contains(&c.kind) {
                out.push(c.kind);
            }
        }
        for kind in [self.engine, self.default_engine] {
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
        // A managed policy's engines only.
        if let Some(p) = crate::policy::active() {
            out.retain(|k| p.allows_engine(&k.id()));
        }
        out
    }

    /// Every engine the header's menu lists, as Settings ▸ Engine does:
    /// the ones not ready yet too, which lead to their settings.
    pub fn menu_engines(&self) -> Vec<EngineKind> {
        let mut out: Vec<EngineKind> = EngineKind::all().into_iter().filter(|k| !self.hidden_engines.contains(k)).collect();
        for kind in [self.engine, self.default_engine] {
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
        out
    }

    pub fn engine_status(&self, kind: EngineKind) -> crate::engine::status::EngineStatus {
        use crate::engine::status::EngineStatus;
        if kind == EngineKind::Claude {
            let (ready, detail, fix) = match (&self.unavailable, self.auth_status.logged_in) {
                (Some(reason), _) => (false, reason.lines().next().unwrap_or("Not installed").to_string(), Some(("Try Again".to_string(), "retry".to_string()))),
                (None, false) => (false, "Not signed in".to_string(), Some(("Sign In…".to_string(), "engine_sign_in:claude".to_string()))),
                (None, true) => (true, self.auth_status.display_identity(), None),
            };
            let asks = !matches!(self.permission_mode.as_str(), "bypassPermissions" | "auto");
            return EngineStatus { kind, ready, detail, fix, asks };
        }
        self.engine_checks.iter().find(|c| c.kind == kind).cloned().unwrap_or(EngineStatus { kind, ready: false, detail: "Checking…".into(), fix: None, asks: true })
    }

    /// This conversation in another tab: the same items, continuing in a
    /// copy of the session (`--fork-session`) from its next message.
    pub fn fork(&self) -> State {
        let mut s = self.for_new_tab();
        s.items = self.items.clone();
        s.next_id = self.next_id;
        s.session_id = self.session_id.clone();
        s.fork_next = self.session_id.is_some();
        s.custom_title = Some(format!("{} (fork)", self.conversation_title()));
        s.total_cost_usd = self.total_cost_usd;
        s.budget_warned = self.budget_warned;
        s.logged_usage = self.logged_usage;
        s.context_tokens = self.context_tokens;
        s.context_window = self.context_window;
        s.tool_snapshots = self.tool_snapshots.clone();
        s.ask_answers = self.ask_answers.clone();
        s.todos = self.todos.clone();
        s.session_model_usage = self.session_model_usage.clone();
        s.rename_pending = true;
        s.bookmarks = self.bookmarks.clone();
        s.session_cwd = self.session_cwd.clone();
        s.title_requested = true;
        s.fork_point = Some(ForkPoint {
            parent: self.session_id.clone(),
            parent_title: self.conversation_title(),
            after: self.items.last().map(|i| i.id.clone()),
        });
        // Only Claude Code copies a session: another engine starts a new
        // conversation, told what was said.
        if self.engine != EngineKind::Claude {
            s.session_id = None;
            s.fork_next = false;
            s.seed_context = Some(transcript_text(&s.items)).filter(|t| !t.trim().is_empty());
        }
        s
    }

    /// A copy of the conversation up to and including reply `item_id`
    /// (Fork from Here): Claude Code resumes it cut at that reply's
    /// message, into a new session. None when the reply's message isn't
    /// known (not saved yet) or there's no session.
    /// The last finished agent reply a fork can end at (`/fork`).
    pub fn last_forkable_reply(&self) -> Option<String> {
        self.items.iter().rev().find_map(|i| match &i.kind {
            ItemKind::Assistant { text, streaming: false } if !text.trim().is_empty() && (self.engine != EngineKind::Claude || self.reply_uuids.contains_key(&i.id)) => Some(i.id.clone()),
            _ => None,
        })
    }

    pub fn fork_at(&self, item_id: &str) -> Option<State> {
        // Other engines: a new conversation that's told what was said.
        if self.engine != EngineKind::Claude {
            let end = self.items.iter().position(|i| i.id == item_id)?;
            let mut s = self.fork();
            s.items.truncate(end + 1);
            s.todos = Vec::new();
            s.reply_uuids.clear();
            s.bookmarks.retain(|id| s.items.iter().any(|i| &i.id == id));
            s.session_id = None;
            s.fork_next = false;
            s.seed_context = Some(transcript_text(&s.items));
            s.fork_at_row(item_id);
            return Some(s);
        }
        let uuid = self.reply_uuids.get(item_id)?.clone();
        let end = self.items.iter().position(|i| i.id == item_id)?;
        self.session_id.as_ref()?;
        let mut s = self.fork();
        s.items.truncate(end + 1);
        s.todos = Vec::new();
        s.reply_uuids.retain(|id, _| s.items.iter().any(|i| &i.id == id));
        s.bookmarks.retain(|id| s.items.iter().any(|i| &i.id == id));
        s.resume_at = Some(uuid);
        s.fork_at_row(item_id);
        Some(s)
    }

    /// A fork cut at row `id`: what follows it is the fork's own.
    fn fork_at_row(&mut self, id: &str) {
        if let Some(point) = &mut self.fork_point {
            point.after = Some(id.to_owned());
        }
    }

    /// Asks the session for the Customize screen's lists.
    pub fn request_customize(&mut self) {
        let asks = [
            (Control::Skills, "get_skills_dialog"),
            (Control::Hooks, "get_hooks_listing"),
            (Control::Memory, "get_memory_dialog"),
            (Control::Initialize, "initialize"),
        ];
        for (kind, subtype) in asks {
            let msg = self.control(kind, serde_json::json!({ "subtype": subtype }));
            self.outbox.push(msg);
        }
        self.customize_pending = 4;
    }

    /// `path` made absolute: relative ones are in the folder the session
    /// works in (a worktree's, else the workspace).
    pub fn full_path(&self, path: &str) -> String {
        if path.starts_with('/') {
            return path.to_string();
        }
        match self.session_cwd.as_deref().or(self.workspace.as_deref()) {
            Some(dir) => format!("{}/{path}", dir.trim_end_matches('/')),
            None => path.to_string(),
        }
    }

    /// The repository at `root` in the Changes lists; the first one for
    /// an empty `root` (a host that names none).
    pub fn git_repo(&self, root: &str) -> Option<&crate::changes::GitChanges> {
        if root.is_empty() {
            return self.git_changes.first();
        }
        self.git_changes.iter().find(|g| g.root == root)
    }

    /// The worktree this tab works in (not the workspace itself).
    pub fn worktree_dir(&self) -> Option<String> {
        self.session_cwd.clone().filter(|c| Some(c) != self.workspace.as_ref())
    }

    /// Total tokens across all models in this session.
    pub fn session_tokens(&self) -> u64 {
        crate::meter::session_tokens(&self.session_model_usage)
    }

    /// Authoritative session cost when reported by the engine, otherwise
    /// estimated from per-model token counts.
    pub fn session_estimated_cost(&self) -> f64 {
        if self.total_cost_usd > 0.0 {
            self.total_cost_usd
        } else {
            crate::meter::session_estimated_cost(&self.session_model_usage)
        }
    }

    /// Marks the currently loaded session's usage as already persisted so
    /// resuming a historical transcript doesn't double-log past turns.
    pub fn sync_logged_usage(&mut self) {
        let (mut inp, mut out, mut cr, mut cw) = (0u64, 0u64, 0u64, 0u64);
        for m in &self.session_model_usage {
            inp += m.input_tokens;
            out += m.output_tokens;
            cr += m.cache_read_tokens;
            cw += m.cache_creation_tokens;
        }
        self.logged_usage = (inp, out, cr, cw, self.session_estimated_cost());
    }

    /// Computes the token/cost delta since the last finished turn and advances
    /// `self.logged_usage`.
    pub fn take_turn_usage_record(&mut self) -> Option<crate::meter::TurnUsageRecord> {
        let (mut inp, mut out, mut cr, mut cw) = (0u64, 0u64, 0u64, 0u64);
        for m in &self.session_model_usage {
            inp += m.input_tokens;
            out += m.output_tokens;
            cr += m.cache_read_tokens;
            cw += m.cache_creation_tokens;
        }
        let est_cost = self.session_estimated_cost();
        let (li, lo, lcr, lcw, lcost) = self.logged_usage;
        let d_in = inp.saturating_sub(li);
        let d_out = out.saturating_sub(lo);
        let d_cr = cr.saturating_sub(lcr);
        let d_cw = cw.saturating_sub(lcw);
        let d_cost = (est_cost - lcost).max(0.0);
        self.logged_usage = (inp, out, cr, cw, est_cost);
        if d_in == 0 && d_out == 0 && d_cr == 0 && d_cost <= 0.0 {
            return None;
        }
        let model = if !self.model.is_empty() {
            self.model.clone()
        } else if let Some(last) = self.session_model_usage.last() {
            last.model.clone()
        } else {
            self.chosen_model.clone()
        };
        Some(crate::meter::TurnUsageRecord {
            engine: self.engine.id(),
            model,
            workspace: self.workspace.clone().unwrap_or_default(),
            session_id: self.session_id.clone().unwrap_or_default(),
            input: d_in,
            output: d_out,
            cache_read: d_cr,
            cache_write: d_cw,
            cost_usd: d_cost,
        })
    }

    pub fn conversation_title(&self) -> String {
        if let Some(title) = &self.custom_title {
            return title.clone();
        }
        for item in &self.items {
            if let ItemKind::User { text, .. } = &item.kind {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let first_line = trimmed.lines().next().unwrap_or(trimmed);
                    let mut s: String = first_line.chars().take(22).collect();
                    if first_line.chars().count() > 22 {
                        s.push('…');
                    }
                    return s;
                }
            }
        }
        "New Conversation".to_string()
    }

    pub fn recent_sessions(&self) -> Vec<crate::history::SessionSummary> {
        let mut res = self.sessions.clone();
        res.truncate(8);
        res
    }

    pub fn push(&mut self, kind: ItemKind) -> Change {
        let id = format!("i{}", self.next_id);
        self.next_id += 1;
        self.items.push(Item { id, kind });
        Change::Full
    }

    pub fn clear(&mut self) {
        self.chat_end = None;
        self.items.clear();
        self.changes.clear();
        self.changes_preview = None;
        self.running = false;
        self.thinking_since = None;
        self.turn_since = None;
        self.session_id = None;
        self.handoff_context = None;
        self.engine_seen.clear();
        self.fork_point = None;
        self.codex_revert = None;
        self.total_cost_usd = 0.0;
        self.budget_warned = false;
        self.logged_usage = (0, 0, 0, 0, 0.0);
        self.inline_edit_active = false;
        self.inline_edit_buf.clear();
        self.memory_injected = false;
        self.scheduled_task_id = None;
        self.scheduled_budget_usd = None;
        self.scheduled_budget_stopped = false;
        self.scheduled_runs = 0;
        self.scheduled_cost_base = 0.0;
        self.task_started_at.clear();
        self.steer_asked.clear();
        self.swarm_board = None;
        self.swarm_open = false;
        self.session_tree = crate::session_tree::SessionTree::default();
        self.tree_open = false;
        self.context_tokens = 0;
        self.context_window = None;
        self.last_call_at = None;
        self.idle_compacted_for = None;
        self.context_tip_hidden = false;
        self.ask_picks.clear();
        self.ask_answers.clear();
        self.tool_snapshots.clear();
        self.history_open = false;
        self.settings_open = false;
        self.usage_open = false;
        self.agent_map_open = false;
        self.selected_agent_id = None;
        self.subagents.clear();
        self.pending_images.clear();
        self.session_model_usage.clear();
        self.queued.clear();
        self.withdrawn.clear();
        self.silent.clear();
        self.todos.clear();
        self.reply_uuids.clear();
        self.ratings.clear();
        self.copied = None;
        // The session that would answer is gone.
        self.controls.clear();
        self.outbox.clear();
        self.reviewed_originals.clear();
        self.mcp_live = false;
        self.mcp_loading = false;
        self.rules_loading = false;
        self.custom_title = None;
        self.rename_pending = false;
        self.renaming = false;
        self.fork_next = false;
        self.resume_at = None;
        self.customize_open = false;
        self.customize_pending = 0;
        self.pending_files.clear();
        self.thought_texts.clear();
        self.subagent_steps.clear();
        self.tasks.clear();
        self.tasks_open = false;
        self.task_output = None;
        self.bookmarks.clear();
        self.session_cwd = None;
        self.worktree_name = None;
        self.worktree_auto = false;
        self.worktree_hint = None;
        self.worktree_naming = false;
        self.continue_pending = false;
        self.awaiting_resume = false;
        self.title_requested = false;
        self.unread = false;
        self.draft_id = crate::phone_sync::next_draft_id();
        self.draft_created_at = crate::phone_sync::now_secs();
    }

    /// Files Claude changed (since user item `from`, or in the whole
    /// conversation): (path, before, now), the "before" from the first
    /// checkpoint that recorded each file. Unchanged ones are left out.
    pub fn changed_files(&self, from: Option<&str>) -> Vec<(String, String, String)> {
        Self::compare_with_disk(self.change_baselines(from))
    }

    /// Each file Claude changed (since user item `from`) and its text
    /// before; cheap, so it's taken under the lock and compared after.
    pub fn change_baselines(&self, from: Option<&str>) -> Vec<(String, String)> {
        let start = from.and_then(|id| self.items.iter().position(|i| i.id == id)).unwrap_or(0);
        let mut before: Vec<(String, String)> = Vec::new();
        for item in &self.items[start..] {
            if let ItemKind::User { checkpoint: Some(cp), .. } = &item.kind {
                let mut paths: Vec<&String> = cp.file_snapshots.keys().collect();
                paths.sort();
                for path in paths {
                    if !before.iter().any(|(p, _)| p == path) {
                        before.push((path.clone(), cp.file_snapshots[path].clone().unwrap_or_default()));
                    }
                }
            }
        }
        before
    }

    /// The files of `baselines` whose text on disk differs: (path, before, now).
    pub fn compare_with_disk(baselines: Vec<(String, String)>) -> Vec<(String, String, String)> {
        baselines
            .into_iter()
            .filter_map(|(path, old)| {
                let now = crate::workfs::read(std::path::Path::new(&path)).unwrap_or_default();
                (now != old).then_some((path, old, now))
            })
            .collect()
    }


    /// The word shown while Claude works: the built-in "Working" and the
    /// user's `spinnerVerbs`, a different one each turn.
    pub fn spinner_verb(&self) -> String {
        let mut verbs: Vec<&str> = if self.ui.spinner_replace { Vec::new() } else { vec!["Working"] };
        verbs.extend(self.ui.spinner_verbs.iter().map(String::as_str));
        if verbs.is_empty() {
            return "Working".into();
        }
        let turn = self.items.iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).count();
        verbs[turn % verbs.len()].to_string()
    }

    /// Is the reply in item `item_id` bookmarked?
    pub fn is_bookmarked(&self, item_id: &str) -> bool {
        self.reply_text(item_id).is_some_and(|t| self.bookmarks.contains(&bookmark_key(t)))
    }

    /// The bookmarked replies on hand: (item id, first line).
    pub fn bookmarked(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::Assistant { text, streaming: false } if self.bookmarks.contains(&bookmark_key(text)) => {
                    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim().trim_start_matches('#').trim();
                    let mut short: String = line.chars().take(60).collect();
                    if line.chars().count() > 60 {
                        short.push('…');
                    }
                    Some((i.id.clone(), short))
                }
                _ => None,
            })
            .collect()
    }

    /// Moves the window so item `item_id` is on screen (near its end).
    pub fn show_item(&mut self, item_id: &str) -> bool {
        let Some(idx) = self.items.iter().position(|i| i.id == item_id) else { return false };
        let end = (idx + 4).min(self.items.len());
        self.chat_end = (end < self.items.len()).then_some(end.max(CHAT_WINDOW.min(self.items.len())));
        true
    }

    /// A control request: registered, so its answer is read, and returned
    /// to be sent.
    pub fn control(&mut self, kind: Control, request: Value) -> Op {
        self.next_control += 1;
        let id = format!("{CONTROL_PREFIX}{}", self.next_control);
        match kind {
            Control::McpStatus => self.mcp_loading = true,
            Control::PermissionRules => self.rules_loading = true,
            _ => {}
        }
        self.controls.insert(id.clone(), kind);
        Op::Control { request_id: id, request }
    }

    /// Takes a queued message back (before Claude Code takes it): the
    /// request to cancel it, and its text and images for the composer.
    /// Claude Code holds the queued messages it was sent; take them back
    /// (cancel, then new ids so its "cancelled" doesn't drop them here) so
    /// they go out from the panel, one per turn, in the panel's order.
    /// Whether it held them.
    pub fn take_back_queue(&mut self) -> bool {
        self.drain_queue = true;
        if !(self.engine == EngineKind::Claude && self.caps.queue) {
            return false;
        }
        let old: Vec<String> = self.queued.iter().map(|q| q.uuid.clone()).collect();
        for id in old {
            let request = self.control(Control::Ignore, serde_json::json!({ "subtype": "cancel_async_message", "message_uuid": id }));
            self.outbox.push(request);
        }
        for q in self.queued.iter_mut() {
            q.uuid = crate::events::new_uuid();
        }
        true
    }

    /// Steering: a message waits for Claude Code (it holds it
    /// but hasn't read it) while a shell command or subagent runs in the
    /// foreground. Once that has run for `STEER_GRACE`, Claude Code is
    /// asked to move it to the background, so it reads the message while
    /// the work goes on; asked again every `STEER_RETRY` while it stays in
    /// the foreground, for at most `STEER_WINDOW`. The requests to send.
    pub fn steer_background_due(&mut self, now: Instant) -> Vec<Op> {
        let waiting = self.running && self.engine == EngineKind::Claude && self.caps.queue && !self.drain_queue && !self.queued.is_empty();
        if !waiting {
            self.steer_asked.clear();
            return Vec::new();
        }
        let due: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.running() && !t.backgrounded && matches!(t.kind.as_str(), "local_bash" | "local_agent"))
            .filter(|t| {
                let Some(started) = self.task_started_at.get(&t.tool_use_id) else { return false };
                let ran = now.saturating_duration_since(*started);
                let asked = self.steer_asked.get(&t.tool_use_id).map(|at| now.saturating_duration_since(*at));
                ran >= STEER_GRACE && ran <= STEER_GRACE + STEER_WINDOW && asked.is_none_or(|a| a >= STEER_RETRY)
            })
            .map(|t| t.tool_use_id.clone())
            .collect();
        due.into_iter()
            .map(|id| {
                self.steer_asked.insert(id.clone(), now);
                self.control(Control::Ignore, serde_json::json!({ "subtype": "background_tasks", "tool_use_id": id }))
            })
            .collect()
    }

    /// Moves queued message `uuid` one place earlier. Whether
    /// Claude Code had to give the queue back (the outbox needs a flush).
    pub fn move_queued_up(&mut self, uuid: &str) -> Option<bool> {
        let pos = self.queued.iter().position(|q| q.uuid == uuid).filter(|&p| p > 0)?;
        self.queued.swap(pos - 1, pos);
        Some(self.take_back_queue())
    }

    pub fn withdraw(&mut self, uuid: &str) -> Option<(Op, Queued)> {
        let pos = self.queued.iter().position(|q| q.uuid == uuid)?;
        let q = self.queued.remove(pos);
        self.withdrawn.push(q.clone());
        let request = self.control(Control::Ignore, serde_json::json!({ "subtype": "cancel_async_message", "message_uuid": uuid }));
        Some((request, q))
    }

    /// Asks the session for what Settings shows: MCP servers, permission
    /// rules, the sandbox, `/status`, Chrome, fast mode.
    pub fn request_live_config(&mut self) {
        let caps = &self.caps;
        let asks = [
            (caps.mcp_runtime, Control::McpStatus, "mcp_status"),
            (caps.permission_rules, Control::PermissionRules, "list_permission_rules"),
            (caps.sandbox, Control::Sandbox, "get_sandbox_dialog"),
            (caps.login, Control::Status, "get_status"),
            (caps.remote, Control::Chrome, "get_chrome_dialog"),
            (caps.slash_commands || caps.customize, Control::Initialize, "initialize"),
        ];
        // Only what the engine answers: an unanswered ask keeps its spinner.
        for (_, kind, subtype) in asks.into_iter().filter(|(offered, ..)| *offered) {
            let msg = self.control(kind, serde_json::json!({ "subtype": subtype }));
            self.outbox.push(msg);
        }
    }

    /// Makes this tab `kind`'s: the panel offers what that engine can do.
    pub fn set_engine(&mut self, kind: EngineKind) {
        self.engine = kind;
        self.caps = kind.caps();
        if kind == EngineKind::Antigravity {
            self.agy_skills = antigravity::skills::list(self.workspace.as_deref().map(std::path::Path::new));
        }
        // A new Antigravity conversation starts in agy's Agent Mode
        // (Settings ▸ Antigravity); the chat box changes it from there.
        if kind == EngineKind::Antigravity && self.items.is_empty() && self.session_id.is_none() {
            let agent_mode = antigravity::settings::AntigravitySettings::load(self.workspace.as_deref()).agent_mode;
            self.permission_mode = crate::engine::antigravity::panel_mode(&agent_mode).unwrap_or(self.ask_mode()).to_string();
        }
    }

    /// What typing "/" offers: Claude Code's commands, or discovered skills
    /// across all non-Claude engines.
    pub fn slash_menu(&self) -> Vec<SlashCommand> {
        if !self.caps.slash_commands {
            return Vec::new();
        }
        match self.engine {
            EngineKind::Claude => self.commands.clone(),
            EngineKind::Antigravity => {
                let mut out: Vec<SlashCommand> = self
                    .agy_skills
                    .iter()
                    .map(|skill| SlashCommand { name: skill.name.clone(), description: skill.description.clone(), argument_hint: String::new() })
                    .collect();
                for sk in self.custom_index.skills.iter().filter(|s| s.enabled) {
                    if !out.iter().any(|c| c.name == sk.name) {
                        out.push(SlashCommand { name: sk.name.clone(), description: sk.description.clone(), argument_hint: String::new() });
                    }
                }
                out
            }
            other => {
                let mut out: Vec<SlashCommand> = self
                    .custom_index
                    .skills
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|sk| SlashCommand { name: sk.name.clone(), description: sk.description.clone(), argument_hint: String::new() })
                    .collect();
                if other == EngineKind::Api {
                    out.push(SlashCommand {
                        name: "compact".into(),
                        description: "Compact older conversation context into a summary".into(),
                        argument_hint: String::new(),
                    });
                    out.push(SlashCommand {
                        name: "swarm".into(),
                        description: "Launch a cross-engine multi-worker Swarm with a shared board".into(),
                        argument_hint: "<goal>".into(),
                    });
                    out.push(SlashCommand {
                        name: "workflow".into(),
                        description: "Run a multi-stage DAG workflow (pr-review, batch-refactor, bug-triage)".into(),
                        argument_hint: "[name] [input]".into(),
                    });
                    out.push(SlashCommand {
                        name: "tree".into(),
                        description: "Open the non-destructive Session Tree DAG navigator".into(),
                        argument_hint: String::new(),
                    });
                    out.push(SlashCommand {
                        name: "reload".into(),
                        description: "Hot-reload extensions, skills, rules, hooks, and sandbox policies".into(),
                        argument_hint: String::new(),
                    });
                    out.push(SlashCommand {
                        name: "daemon".into(),
                        description: "Inspect or control headless makelar-daemon (status, sessions, attach, install, phone)".into(),
                        argument_hint: "[status|sessions|attach <id>|install|uninstall|phone]".into(),
                    });
                    out.push(SlashCommand {
                        name: "share".into(),
                        description: "Export a secret-redacted transcript (HTML, Markdown, or GitHub Gist)".into(),
                        argument_hint: "[html|md|gist]".into(),
                    });
                }
                out
            }
        }
    }

    /// `text` as the engine takes it. Non-Claude engines have no native
    /// `/skill` loader of their own: a message starting with a discovered skill
    /// name expands to a direct SKILL.md instruction.
    pub fn engine_prompt(&self, text: &str) -> String {
        if self.engine == EngineKind::Claude {
            return text.to_string();
        }
        let Some(rest) = text.strip_prefix('/') else { return text.to_string() };
        let (name, rest) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let found: Option<(&str, &std::path::Path)> = if self.engine == EngineKind::Antigravity {
            self.agy_skills
                .iter()
                .find(|s| s.name == name)
                .map(|s| (s.name.as_str(), s.path.as_path()))
                .or_else(|| {
                    self.custom_index
                        .skills
                        .iter()
                        .find(|s| s.enabled && s.name == name)
                        .map(|s| (s.name.as_str(), s.path.as_path()))
                })
        } else {
            self.custom_index
                .skills
                .iter()
                .find(|s| s.enabled && s.name == name)
                .map(|s| (s.name.as_str(), s.path.as_path()))
        };
        let Some((sname, spath)) = found else { return text.to_string() };
        let ask = format!("Use the `{sname}` skill ({}).", spath.display());
        match rest.trim() {
            "" => ask,
            rest => format!("{ask}\n\n{rest}"),
        }
    }

    /// The text of the extra context attached to the next message.
    pub fn take_extra_context(&mut self) -> String {
        std::mem::take(&mut self.extra_context)
            .into_iter()
            .map(|(label, text)| format!("<context source=\"{label}\">\n{text}\n</context>"))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Rates a reply ("positive" / "negative"; the same again clears it):
    /// the request for Claude Code, if the reply has a uuid.
    pub fn rate(&mut self, item_id: &str, sentiment: &str) -> Option<Op> {
        let uuid = self.reply_uuids.get(item_id)?.clone();
        let cleared = self.ratings.get(item_id).is_some_and(|s| s == sentiment);
        if cleared {
            self.ratings.remove(item_id);
        } else {
            self.ratings.insert(item_id.to_string(), sentiment.to_string());
        }
        Some(self.control(
            Control::Ignore,
            serde_json::json!({
                "subtype": "message_rated",
                "messageUuid": uuid,
                "sentiment": sentiment,
                "surface": "assistant_text",
                "cleared": cleared,
            }),
        ))
    }

    /// A reply's text (what Copy copies).
    pub fn reply_text(&self, item_id: &str) -> Option<&str> {
        match &self.item(item_id)?.kind {
            ItemKind::Assistant { text, .. } => Some(text),
            _ => None,
        }
    }

    /// The to-do list, while there's something left on it.
    pub fn open_todos(&self) -> Option<&[Todo]> {
        let open = self.todos.iter().any(|t| t.status != TodoStatus::Completed);
        open.then_some(self.todos.as_slice())
    }

    /// The tool and input of permission request `request_id`.
    pub fn permission_request(&self, request_id: &str) -> Option<(String, Value)> {
        self.items.iter().rev().find_map(|i| match &i.kind {
            ItemKind::Permission { request_id: rid, tool_name, input, .. } if rid == request_id => {
                Some((tool_name.clone(), input.clone()))
            }
            _ => None,
        })
    }

    /// The mode a new conversation starts in, if `wanted` is one offered
    /// ("default" names "Ask before edits" in every version).
    pub fn starting_mode(&self, wanted: &str) -> Option<&'static str> {
        if matches!(wanted, "default" | "manual") {
            return Some(self.ask_mode());
        }
        self.offered_modes().into_iter().map(|(id, _)| id).find(|id| *id == wanted)
    }

    /// The user sent `text` (and optional `images` / `checkpoint`): a new turn starts.
    /// The items the panel shows.
    pub fn chat_range(&self) -> std::ops::Range<usize> {
        let end = self.chat_end.unwrap_or(self.items.len()).min(self.items.len());
        end.saturating_sub(CHAT_WINDOW)..end
    }

    /// Moves the window toward the start. False when it's already there.
    pub fn chat_older(&mut self) -> bool {
        let range = self.chat_range();
        if range.start == 0 {
            return false;
        }
        self.chat_end = Some(range.end.saturating_sub(CHAT_PAGE).max(CHAT_WINDOW));
        true
    }

    /// Find in chat past the loaded part: moves the window so
    /// it ends at the newest item before it holding `query` (any case).
    /// False when there's none.
    pub fn chat_find_older(&mut self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return false;
        }
        let start = self.chat_range().start;
        let found = self.items[..start.min(self.items.len())].iter().rposition(|item| {
            let text = match &item.kind {
                ItemKind::User { text, .. } | ItemKind::Assistant { text, .. } | ItemKind::Notice { text, .. } => text.as_str(),
                _ => "",
            };
            text.to_lowercase().contains(&q)
        });
        let Some(at) = found else { return false };
        self.chat_end = Some((at + 1).max(CHAT_WINDOW).min(self.items.len()));
        true
    }

    /// Moves the window toward the newest items, following them once there.
    pub fn chat_newer(&mut self) -> bool {
        let Some(end) = self.chat_end else { return false };
        let next = end + CHAT_PAGE;
        self.chat_end = (next < self.items.len()).then_some(next);
        true
    }

    pub fn begin_turn(&mut self, text: String, images: Vec<String>, checkpoint: Option<crate::checkpoint::Checkpoint>) -> Change {
        self.last_turn_failed = false;
        self.turn_usage = None;
        self.chat_end = None;
        let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
        self.running = true;
        self.failed_over = false;
        // A new turn: whatever a usage limit had planned is moot.
        self.limit = None;
        self.turn_since = Some(Instant::now());
        self.turn_tokens = 0;
        self.live_tokens = 0;
        self.pending_images.clear();
        self.push(ItemKind::User { text, images, at, checkpoint })
    }

    /// Records a file's state before modification in the active turn's checkpoint.
    pub fn record_file_for_active_turn(&mut self, path: &std::path::Path) {
        for item in self.items.iter_mut().rev() {
            if let ItemKind::User { checkpoint: Some(ref mut cp), .. } = item.kind {
                cp.record_file(path);
                break;
            }
        }
    }

    /// The MCP servers and skills off in this chat.
    pub fn chat_tools_off(&self) -> Vec<String> {
        let mut off = self.tools_off.clone();
        for e in self.session_id.as_deref().and_then(|id| self.meta.tools_off.get(id)).into_iter().flatten() {
            if !off.contains(e) {
                off.push(e.clone());
            }
        }
        off
    }

    /// Rewinds the conversation, code, or both to the chosen user message.
    pub fn rewind_turn(&mut self, user_item_id: &str, mode: RewindMode) -> Option<crate::checkpoint::Checkpoint> {
        let idx = self.items.iter().position(|it| it.id == user_item_id)?;
        let checkpoint = match &self.items[idx].kind {
            ItemKind::User { checkpoint, .. } => checkpoint.clone(),
            _ => None,
        };

        if matches!(mode, RewindMode::Both | RewindMode::ConversationOnly) {
            // Codex's app server goes back in its own memory: the newest
            // turns, from this message on, are dropped when it starts
            // again. Only for a chat it always had (its turns are these).
            let codex_native = self.engine == EngineKind::Codex && self.caps.rewind && self.engine_seen.is_empty() && self.session_id.is_some();
            if codex_native {
                let turns = self.items[idx..].iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).count();
                self.codex_revert = Some(agent_runtime::codex_app_server::Revert { turns, fallback: transcript_text(&self.items[..idx]) });
            } else if self.engine != EngineKind::Claude {
                // An engine that can't go back in its own memory starts a
                // new conversation, told what was said up to here.
                self.seed_context = Some(transcript_text(&self.items[..idx]));
                self.session_id = None;
            }
            self.chat_end = None;
            self.items.truncate(idx + 1);
            self.running = false;
            self.turn_since = None;
            self.thinking_since = None;
        }

        checkpoint
    }

    /// The text of the next message to an engine: the conversation it's
    /// to go on from first, when it starts afresh (`seed_context`).
    /// Messages wait here (not in the engine) for the next turn: the
    /// engine can't take one mid-turn, and one is waiting.
    pub fn has_local_queue(&self) -> bool {
        (!self.caps.queue || self.drain_queue) && !self.queued.is_empty() && !self.running
    }

    /// When the limit that stopped a turn resets: the weekly one when it's
    /// spent, else the 5-hour one; (time, known). Unknown: in an hour.
    pub fn limit_reset(&self, now: u64) -> (u64, bool) {
        let weekly_spent = self.quota.weekly.used_pct.is_some_and(|p| p >= 100);
        let at = if weekly_spent { self.weekly_resets_at.or(self.five_hour_resets_at) } else { self.five_hour_resets_at.or(self.weekly_resets_at) };
        // Milliseconds from some writers.
        match at.map(|t| if t > 100_000_000_000 { t / 1000 } else { t }).filter(|&t| t > now) {
            Some(t) => (t, true),
            None => (now + 3600, false),
        }
    }

    /// Where this conversation goes on after `error` ended its turn: the
    /// failover engine, when the error is a usage or rate limit, one is
    /// set, it isn't this one, and this message hasn't moved already.
    pub fn failover_for(&self, error: &str) -> Option<EngineKind> {
        let to = self.failover_engine.filter(|&e| e != self.engine)?;
        (!self.failed_over && agent_runtime::failover::is_quota_or_rate_limit_error(error)).then_some(to)
    }

    /// The conversation's first message (its first 1000 characters), what
    /// its title is made from.
    pub fn first_prompt(&self) -> Option<String> {
        self.items.iter().find_map(|i| match &i.kind {
            ItemKind::User { text, .. } if !text.trim().is_empty() => Some(text.chars().take(1000).collect::<String>()),
            _ => None,
        })
    }

    /// Moves the conversation to `to` for the last message: the chat says
    /// so, the new engine gets what came before as context, and the
    /// message to send again is returned.
    pub fn fail_over(&mut self, to: EngineKind) -> Option<String> {
        let at = self.items.iter().rposition(|i| matches!(i.kind, ItemKind::User { .. }))?;
        let ItemKind::User { text, .. } = &self.items[at].kind else { return None };
        let text = text.clone();
        let from = self.engine.label();
        self.seed_context = Some(transcript_text(&self.items[..at])).filter(|t| !t.trim().is_empty());
        self.failed_over = true;
        self.session_id = None;
        self.set_engine(to);
        self.push(ItemKind::Notice { text: format!("{from} hit a usage limit: {} goes on with your last message.", to.label()), is_error: false });
        Some(text)
    }

    /// Continues this conversation on engine `to`: it starts
    /// afresh with a handoff of what came before (`handoff_text`), the
    /// whole of it in `full` for it to read. False while a turn runs or
    /// when it's already on `to`.
    pub fn switch_engine(&mut self, to: EngineKind, full: Option<&str>) -> bool {
        if self.running || to == self.engine || self.items.is_empty() {
            return false;
        }
        let from = self.engine.label();
        // Kept so switching back resumes it.
        if let Some(id) = self.session_id.take() {
            self.engine_seen.insert(self.engine.id(), EngineSeen { session_id: id, last_item: self.items.last().map(|i| i.id.clone()) });
        }
        let back = self.engine_seen.get(&to.id()).filter(|_| resumes_own_session(to)).and_then(|seen| {
            let at = match &seen.last_item {
                Some(id) => self.items.iter().position(|i| &i.id == id)? + 1,
                None => 0,
            };
            Some((seen.session_id.clone(), at))
        });
        self.set_engine(to);
        let text = match back {
            Some((session, at)) => {
                let delta = recent_turns(&self.items[at..], HANDOFF_BUDGET);
                self.session_id = Some(session);
                self.seed_context = None;
                if delta.is_empty() {
                    format!("Back with {}: it resumes its own session, which already has the whole chat.", to.label())
                } else {
                    self.queue_handoff(format!("While you were away, this chat went on with {from}. What happened since you last saw it:\n\n{delta}"));
                    format!("Back with {}: it resumes its own session, and your next message brings it only what happened with {from} since.", to.label())
                }
            }
            None => {
                self.seed_context = Some(handoff_text(&self.items, full)).filter(|t| !t.trim().is_empty());
                let more = full.map(|f| format!(" The whole chat is in {f} for it to read."));
                format!("Continues with {} (was {from}). With your next message it gets your first request, the latest turns and command results.{}", to.label(), more.unwrap_or_default())
            }
        };
        self.push(ItemKind::Notice { text, is_error: false });
        true
    }

    /// Adds `text` to what the next message carries.
    pub fn queue_handoff(&mut self, text: String) {
        self.handoff_context = Some(match self.handoff_context.take() {
            Some(before) => format!("{before}\n\n{text}"),
            None => text,
        });
    }

    /// What this fork did since it left its original (or since its last
    /// merge), for Merge Back; None when there's nothing new.
    pub fn fork_delta(&self) -> Option<String> {
        let point = self.fork_point.as_ref()?;
        let at = match &point.after {
            Some(id) => self.items.iter().position(|i| &i.id == id)? + 1,
            None => 0,
        };
        Some(recent_turns(&self.items[at..], HANDOFF_BUDGET)).filter(|d| !d.is_empty())
    }

    /// After a merge: only what follows goes in the next one.
    pub fn fork_merged(&mut self) {
        let last = self.items.iter().rev().find(|i| !matches!(i.kind, ItemKind::Notice { .. })).map(|i| i.id.clone());
        if let Some(point) = &mut self.fork_point {
            point.after = last.or(point.after.take());
        }
    }

    pub fn take_seeded(&mut self, prompt: String) -> String {
        let prompt = match self.handoff_context.take() {
            Some(handoff) if !handoff.trim().is_empty() => format!("<context_handoff>\n{handoff}\n</context_handoff>\n\n{prompt}"),
            _ => prompt,
        };
        match self.seed_context.take() {
            Some(seed) if !seed.trim().is_empty() => format!(
                "<earlier_conversation>\n{seed}\n</earlier_conversation>\n\nThe conversation above already happened (rewound, forked, or with another agent). Go on from it.\n\n{prompt}"
            ),
            _ => prompt,
        }
    }

    pub fn is_thinking(&self) -> bool {
        self.thinking_since.is_some()
    }

    /// The activity line: what's happening, and "12s · 450 tokens".
    pub fn activity(&self) -> (String, String) {
        let doing = if self.pending_permissions() > 0 {
            "Waiting for your answer…".to_string()
        } else if self.is_thinking() {
            "Thinking…".to_string()
        } else {
            match self.items.last().map(|i| &i.kind) {
                Some(ItemKind::Tool { name, outcome: None, .. }) => format!("Running {name}…"),
                Some(ItemKind::Assistant { streaming: true, .. }) => "Writing…".to_string(),
                _ => format!("{}…", self.spinner_verb()),
            }
        };
        let secs = self.turn_since.map_or(0, |t| t.elapsed().as_secs());
        let tokens = self.turn_tokens + self.live_tokens;
        let detail = if tokens > 0 { format!("{secs}s · {tokens} tokens") } else { format!("{secs}s") };
        (doing, detail)
    }

    /// Ends an open "Thought" item; true if one was open.
    fn finish_thinking(&mut self) -> bool {
        let Some(since) = self.thinking_since.take() else { return false };
        let elapsed = since.elapsed().as_secs_f64();
        if let Some(Item { kind: ItemKind::Thought { secs }, .. }) =
            self.items.iter_mut().rev().find(|i| matches!(i.kind, ItemKind::Thought { secs: None }))
        {
            *secs = Some(elapsed);
        }
        true
    }

    pub fn apply(&mut self, event: Event) -> Change {
        // Restored mid-turn: Claude Code going on shows as a running turn.
        if self.awaiting_resume && matches!(event, Event::Thinking | Event::TextDelta(_) | Event::Text(_) | Event::ToolUse { .. }) {
            self.awaiting_resume = false;
            self.running = true;
            self.turn_since = Some(Instant::now());
        }
        // Anything Claude produces ends its thinking; the thought item then
        // changes too, so redraw fully (rare: once per thought).
        let produces = matches!(event, Event::TextDelta(_) | Event::Text(_) | Event::ToolUse { .. } | Event::Result { .. });
        let thought_closed = produces && self.finish_thinking();
        let change = self.apply_event(event);
        if thought_closed { Change::Full } else { change }
    }

    fn apply_event(&mut self, event: Event) -> Change {
        match event {
            Event::Init { model, session_id, mcp_servers } => {
                self.model = model;
                // A teleported session is here now: from now on it's resumed.
                self.teleport_id = None;
                // A forked start reports the copy's id: from now on it's its own.
                self.fork_next = false;
                self.resume_at = None;
                if std::mem::take(&mut self.rename_pending) {
                    if let Some(title) = self.custom_title.clone() {
                        let rename = self.control(
                            Control::Ignore,
                            serde_json::json!({ "subtype": "rename_session", "title": title, "source": "host", "session_id": session_id }),
                        );
                        self.outbox.push(rename);
                    }
                }
                if let Some(item) = self.pending_link.take() {
                    if let (Some(dir), Some(ws)) = (self.data_dir.clone(), self.workspace.clone()) {
                        let mut meta = crate::session_meta::SessionMeta::load(std::path::Path::new(&dir), &ws);
                        meta.link(&session_id, item);
                        meta.save(std::path::Path::new(&dir), &ws);
                        self.meta = meta;
                    }
                }
                self.session_id = Some(session_id);
                for (name, status) in mcp_servers {
                    if let Some(srv) = self.mcp_servers.iter_mut().find(|s| s.name == name) {
                        srv.status = status;
                    } else {
                        let mut server = crate::mcp::McpServer::new(name, "", Vec::new(), "local");
                        server.status = status;
                        self.mcp_servers.push(server);
                    }
                }
                Change::Full
            }
            Event::Thinking => {
                if self.thinking_since.is_some() {
                    return Change::Nothing;
                }
                self.thinking_since = Some(Instant::now());
                self.push(ItemKind::Thought { secs: None })
            }
            Event::ThinkingTokens(n) => {
                self.live_tokens += n;
                Change::Status
            }
            Event::Notice { text, is_error } => self.push(ItemKind::Notice { text, is_error }),
            Event::TurnTokens { input, output } => {
                self.turn_usage = Some((input, output));
                Change::Nothing
            }
            Event::OutputTokens(n) => {
                self.turn_tokens += n;
                self.live_tokens = 0;
                Change::Status
            }
            Event::TextDelta(delta) => {
                // ~4 characters per token until the exact count arrives.
                self.live_tokens += (delta.len() as u64).div_ceil(4);
                if let Some(Item { id, kind: ItemKind::Assistant { text, streaming: true } }) = self.items.last_mut() {
                    text.push_str(&delta);
                    return Change::Item(id.clone());
                }
                self.push(ItemKind::Assistant { text: delta, streaming: true })
            }
            Event::Text(final_text) => {
                // The finished block replaces what was streamed (same text,
                // but authoritative).
                if let Some(Item { id, kind: ItemKind::Assistant { text, streaming } }) = self.items.last_mut() {
                    if *streaming {
                        *text = final_text;
                        *streaming = false;
                        return Change::Item(id.clone());
                    }
                }
                self.push(ItemKind::Assistant { text: final_text, streaming: false })
            }
            Event::ToolUse { id, name, input } => {
                self.finish_streaming();
                // An agent linked this chat to an issue or PR.
                if name == agent_runtime::event::LINK_TOOL {
                    if let Some(item) = crate::session_meta::LinkedItem::from_tool(&input) {
                        match (self.session_id.clone(), self.data_dir.clone(), self.workspace.clone()) {
                            (Some(session), Some(dir), Some(ws)) => {
                                let mut meta = crate::session_meta::SessionMeta::load(std::path::Path::new(&dir), &ws);
                                meta.link(&session, item);
                                meta.save(std::path::Path::new(&dir), &ws);
                                self.meta = meta;
                            }
                            _ => self.pending_link = Some(item),
                        }
                    }
                }
                // An agent started another chat: it joins this
                // chat's group once its id comes back.
                if agent_runtime::event::is_host_tool(&name, "thread_launch") {
                    self.launches.insert(id.clone(), input["cwd"].as_str().unwrap_or_default().to_string());
                }
                // An agent put this chat in a sidebar group.
                if agent_runtime::event::is_host_tool(&name, agent_runtime::event::GROUP_TOOL) {
                    if let (Some(session), Some(dir), Some(ws)) = (self.session_id.clone(), self.data_dir.clone(), self.workspace.clone()) {
                        let group = input["group"].as_str().map(str::trim).filter(|g| !g.is_empty());
                        let mut meta = crate::session_meta::SessionMeta::load(std::path::Path::new(&dir), &ws);
                        meta.set_group(&session, group);
                        meta.save(std::path::Path::new(&dir), &ws);
                        self.meta = meta;
                    }
                }
                if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit") {
                    if let Some(d) = crate::diff::prepare_diff(self.workspace.as_deref(), &name, &input) {
                        self.tool_snapshots.insert(id.clone(), (d.original, d.proposed));
                    }
                }
                if matches!(name.as_str(), "Task" | "Agent" | "subagent" | "dispatch_agent") {
                    let prompt = input.get("prompt")
                        .or_else(|| input.get("description"))
                        .or_else(|| input.get("task"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name_str = input.get("subagent_type")
                        .or_else(|| input.get("name"))
                        .and_then(Value::as_str)
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            let first = prompt.lines().next().unwrap_or("Subagent");
                            if first.chars().count() > 28 {
                                format!("{}…", first.chars().take(28).collect::<String>())
                            } else if first.is_empty() {
                                "Subagent".to_string()
                            } else {
                                first.to_string()
                            }
                        });
                    let field = |k: &str| input.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string);
                    self.subagents.push(SubagentNode {
                        id: id.clone(),
                        name: name_str,
                        prompt,
                        description: field("description").unwrap_or_default(),
                        model: field("model"),
                        status: SubagentStatus::Running,
                        started_at: Some(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())),
                        duration_secs: None,
                        tokens: 0,
                        output: None,
                    });
                }
                // The question card shows AskUserQuestion; a tool row would repeat it.
                if name == events::ASK_TOOL {
                    return Change::Full;
                }
                self.push(ItemKind::Tool { tool_use_id: id, name, input, outcome: None })
            }
            Event::ToolResult { tool_use_id, output, is_error } => {
                if let Some(cwd) = self.launches.remove(&tool_use_id).filter(|_| !is_error) {
                    self.adopt_child(&cwd, &output);
                }
                let output = truncate(&output);
                if let Some(node) = self.subagents.iter_mut().find(|n| n.id == tool_use_id) {
                    node.status = if is_error { SubagentStatus::Failed } else { SubagentStatus::Success };
                    node.output = Some(output.clone());
                    if let Some(start) = node.started_at {
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(start, |d| d.as_secs_f64());
                        node.duration_secs = Some((now - start).max(0.0));
                    }
                }
                for item in self.items.iter_mut().rev() {
                    if let ItemKind::Tool { tool_use_id: tid, outcome, .. } = &mut item.kind {
                        if *tid == tool_use_id {
                            *outcome = Some((output, is_error));
                            return Change::Item(item.id.clone());
                        }
                    }
                }
                Change::Nothing
            }
            Event::PermissionRequest { request_id, tool_name, input, suggestions } => {
                self.push(ItemKind::Permission { request_id, tool_name, input, suggestions, decision: Decision::Pending })
            }
            Event::PermissionCancelled { request_id } => {
                if self.expire_pending(Some(&request_id)) { Change::Full } else { Change::Nothing }
            }
            Event::ControlResponse { request_id, error: Some(error), .. } if request_id.starts_with(MODE_REQUEST_PREFIX) => {
                self.restart_needed = true;
                self.push(ItemKind::Notice {
                    text: format!("Couldn't switch the mode during this turn ({error}). It applies from your next message."),
                    is_error: false,
                })
            }
            Event::ControlResponse { request_id, error, response } => match self.controls.remove(&request_id) {
                Some(kind) => self.control_answered(kind, error, &response),
                None => Change::Nothing,
            },
            Event::MessageUuid(uuid) => {
                let reply = self.items.iter().rev().find(|i| matches!(i.kind, ItemKind::Assistant { .. }));
                match reply {
                    Some(item) if !self.reply_uuids.contains_key(&item.id) => {
                        let id = item.id.clone();
                        self.reply_uuids.insert(id.clone(), uuid);
                        Change::Item(id)
                    }
                    _ => Change::Nothing,
                }
            }
            Event::Todos(todos) => {
                self.todos = todos;
                Change::Full
            }
            Event::CommandLifecycle { uuid, state } => self.lifecycle(&uuid, &state),
            Event::Cwd(cwd) => {
                let differs = self.workspace.as_deref() != Some(cwd.as_str());
                self.session_cwd = Some(cwd);
                if differs { Change::Full } else { Change::Nothing }
            }
            Event::ThinkingText(text) => {
                let open = self.items.iter().rev().find(|i| matches!(i.kind, ItemKind::Thought { secs: None }));
                match open.map(|i| i.id.clone()) {
                    Some(id) => {
                        self.thought_texts.entry(id.clone()).or_default().push_str(&text);
                        Change::Item(id)
                    }
                    None => Change::Nothing,
                }
            }
            Event::SubagentStep { parent, line } => {
                let steps = self.subagent_steps.entry(parent.clone()).or_default();
                steps.push(line);
                if steps.len() > MAX_SUBAGENT_STEPS {
                    steps.remove(0);
                }
                self.tool_item(&parent).map_or(Change::Nothing, Change::Item)
            }
            Event::TaskStarted { task_id, tool_use_id, description, kind, backgrounded } => {
                self.task_started_at.entry(tool_use_id.clone()).or_insert_with(Instant::now);
                self.tasks.retain(|t| t.task_id != task_id);
                self.tasks.push(BgTask { task_id, tool_use_id, description, kind, status: "running".into(), backgrounded, output_file: None });
                Change::Full
            }
            Event::TaskStatus { task_id, status, output_file } => {
                let Some(task) = self.tasks.iter_mut().find(|t| t.task_id == task_id) else { return Change::Nothing };
                task.status = status;
                if output_file.is_some() {
                    task.output_file = output_file;
                }
                Change::Full
            }
            Event::PromptCacheTtl(secs) => {
                self.cache_ttl = Some(secs);
                Change::Nothing
            }
            Event::ContextTokens(n) => {
                self.context_tokens = n;
                // A call served from the cache refreshes it too.
                self.last_call_at = Some(crate::scheduler::now_secs());
                if self.context_used().is_some_and(|used| used < self.context_full()) {
                    self.context_tip_hidden = false;
                }
                Change::Nothing
            }
            Event::AssistantUsage(mut stat) => {
                if stat.cost_usd == 0.0 {
                    stat.cost_usd = crate::meter::estimate_cost_usd(
                        &stat.model,
                        stat.input_tokens,
                        stat.output_tokens,
                        stat.cache_read_tokens,
                        stat.cache_creation_tokens,
                    );
                }
                if let Some(existing) = self.session_model_usage.iter_mut().find(|m| m.model == stat.model) {
                    existing.input_tokens += stat.input_tokens;
                    existing.output_tokens += stat.output_tokens;
                    existing.cache_read_tokens += stat.cache_read_tokens;
                    existing.cache_creation_tokens += stat.cache_creation_tokens;
                    existing.thinking_tokens += stat.thinking_tokens;
                    existing.cost_usd += stat.cost_usd;
                } else {
                    self.session_model_usage.push(stat);
                }
                if self.usage_open {
                    Change::Full
                } else {
                    Change::Nothing
                }
            }
            Event::ModelUsage(mut stats) => {
                for stat in &mut stats {
                    if stat.cost_usd == 0.0 {
                        stat.cost_usd = crate::meter::estimate_cost_usd(
                            &stat.model,
                            stat.input_tokens,
                            stat.output_tokens,
                            stat.cache_read_tokens,
                            stat.cache_creation_tokens,
                        );
                    }
                }
                self.session_model_usage = stats;
                if self.usage_open {
                    Change::Full
                } else {
                    Change::Nothing
                }
            }
            Event::RateLimit(update) => {
                if let Some(overage) = update.overage_enabled {
                    self.quota.extra_usage_enabled = overage;
                }
                if update.five_hour_resets_at.is_some() {
                    self.five_hour_resets_at = update.five_hour_resets_at;
                }
                if update.weekly_resets_at.is_some() {
                    self.weekly_resets_at = update.weekly_resets_at;
                }
                if let Some(used) = update.five_hour_used_pct {
                    let phrase = crate::claude::format_reset_time(None, update.five_hour_resets_at);
                    self.quota.five_hour = crate::claude::build_quota_limit("Current Session (5-Hour Limit)", used, &phrase, false);
                }
                if let Some(used) = update.weekly_used_pct {
                    let phrase = crate::claude::format_reset_time(None, update.weekly_resets_at);
                    self.quota.weekly = crate::claude::build_quota_limit("Weekly Limit (7-Day All Models)", used, &phrase, true);
                }
                if self.usage_open || self.settings_open || crate::host_settings::is_shown() {
                    Change::Full
                } else {
                    Change::Nothing
                }
            }
            Event::Result { is_error, text, cost_usd, duration_ms, context_window } => {
                self.last_turn_failed = is_error;
                if context_window.is_some() {
                    self.context_window = context_window;
                }
                self.running = false;
                self.awaiting_resume = false;
                self.turn_since = None;
                self.finish_streaming();
                // Claude Code waits on a request until it's answered: one
                // still pending at the turn's end was dropped (a stop, a
                // message sent meanwhile) and would block "Waiting for your
                // answer…" on every turn after.
                self.expire_pending(None);
                self.total_cost_usd += cost_usd.unwrap_or(0.0);
                let est_cost = self.session_estimated_cost();
                if self.ui.session_budget_usd > 0.0
                    && est_cost >= self.ui.session_budget_usd
                    && !self.budget_warned
                {
                    self.budget_warned = true;
                    self.push(ItemKind::Notice {
                        text: format!(
                            "Session budget reached: ~${:.2} (limit ${:.2}).",
                            est_cost, self.ui.session_budget_usd
                        ),
                        is_error: false,
                    });
                }
                // A title for the conversation, once, from its first message.
                if self.caps.titles && self.custom_title.is_none() && !self.title_requested && self.session_id.is_some() {
                    if let Some(first) = self.first_prompt() {
                        self.title_requested = true;
                        let ask = self.control(Control::Title, serde_json::json!({ "subtype": "generate_session_title", "description": first, "persist": true }));
                        self.outbox.push(ask);
                    }
                }
                // The inspector's breakdown of the window, fresh for this turn.
                if self.engine == EngineKind::Claude && self.session_id.is_some() {
                    let ask = self.control(Control::Context, serde_json::json!({ "subtype": "get_context_usage" }));
                    self.outbox.push(ask);
                }
                if is_error {
                    let who = if self.engine == EngineKind::Claude { "Claude" } else { self.engine.label() };
                    let text = if text.is_empty() { format!("{who} stopped with an error.") } else { text };
                    self.push(ItemKind::Notice { text, is_error: true })
                } else {
                    let secs = duration_ms.map(|ms| format!(" · {:.1}s", ms as f64 / 1000.0)).unwrap_or_default();
                    let cost = cost_usd.map(|c| format!(" · ${c:.4}")).unwrap_or_default();
                    let tokens = self.turn_usage.take().map(|(i, o)| format!(" · {} in / {} out", short_count(i), short_count(o))).unwrap_or_default();
                    self.push(ItemKind::Notice { text: format!("Done{secs}{tokens}{cost}"), is_error: false })
                }
            }
        }
    }

    /// The tool row of tool call `tool_use_id`.
    fn tool_item(&self, tool_use_id: &str) -> Option<String> {
        self.items.iter().rev().find_map(|i| match &i.kind {
            ItemKind::Tool { tool_use_id: tid, .. } if tid == tool_use_id => Some(i.id.clone()),
            _ => None,
        })
    }

    /// The running task started by tool call `tool_use_id` (to stop it).
    pub fn task_for_tool(&self, tool_use_id: &str) -> Option<&BgTask> {
        self.tasks.iter().find(|t| t.tool_use_id == tool_use_id)
    }

    /// The engine's process ended (or another took its place): what it ran
    /// in the background ends with it, and no `task_notification` will say so.
    pub fn end_background_tasks(&mut self) {
        for task in self.tasks.iter_mut().filter(|t| t.running()) {
            task.status = "stopped".into();
        }
    }

    /// Tasks still running in the background.
    pub fn background_running(&self) -> usize {
        self.tasks.iter().filter(|t| t.running() && t.backgrounded).count()
    }

    /// A queued message's progress: once Claude Code takes it, it joins the
    /// conversation where Claude picked it up.
    fn lifecycle(&mut self, uuid: &str, state: &str) -> Change {
        match state {
            "started" => {
                if self.silent.remove(uuid) {
                    return Change::Nothing;
                }
                let q = if let Some(pos) = self.queued.iter().position(|q| q.uuid == uuid) {
                    self.queued.remove(pos)
                } else if let Some(pos) = self.withdrawn.iter().position(|q| q.uuid == uuid) {
                    self.withdrawn.remove(pos)
                } else {
                    return Change::Nothing;
                };
                // Queued behind a turn that ended: it starts the next one.
                if !self.running {
                    self.running = true;
                    self.turn_since = Some(Instant::now());
                    self.turn_tokens = 0;
                    self.live_tokens = 0;
                }
                self.finish_streaming();
                self.chat_end = None;
                let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
                self.push(ItemKind::User { text: q.text, images: q.images, at, checkpoint: None })
            }
            "cancelled" | "canceled" | "discarded" | "failed" | "completed" => {
                self.silent.remove(uuid);
                self.withdrawn.retain(|q| q.uuid != uuid);
                let before = self.queued.len();
                self.queued.retain(|q| q.uuid != uuid);
                if self.queued.len() == before { Change::Nothing } else { Change::Full }
            }
            _ => Change::Nothing,
        }
    }

    /// Reads the answer to one of our control requests.
    fn control_answered(&mut self, kind: Control, error: Option<String>, response: &Value) -> Change {
        let visible = |s: &State| if s.settings_open || crate::host_settings::is_shown() { Change::Full } else { Change::Nothing };
        match kind {
            Control::McpStatus => {
                self.mcp_loading = false;
                match error {
                    None => {
                        self.mcp_servers = crate::mcp::parse_status(response);
                        self.mcp_live = true;
                    }
                    Some(e) => self.mcp_message = Some((format!("Couldn't read the MCP servers: {e}"), true)),
                }
            }
            Control::McpAction { server, done } => {
                self.mcp_message = Some(match error {
                    None => (format!("{done} {server}."), false),
                    Some(e) => (format!("{server}: {e}"), true),
                });
                let refresh = self.control(Control::McpStatus, serde_json::json!({ "subtype": "mcp_status" }));
                self.outbox.push(refresh);
            }
            Control::McpAuth { server } => {
                self.mcp_message = Some(match (error, response["authUrl"].as_str()) {
                    (Some(e), _) => (format!("Couldn't sign in to {server}: {e}"), true),
                    (None, Some(url)) => {
                        self.open_urls.push(url.to_string());
                        (format!("Finish signing in to {server} in your browser, then press Refresh."), false)
                    }
                    (None, None) => {
                        let refresh = self.control(Control::McpStatus, serde_json::json!({ "subtype": "mcp_status" }));
                        self.outbox.push(refresh);
                        (format!("Signed in to {server}."), false)
                    }
                });
            }
            Control::PermissionRules => {
                self.rules_loading = false;
                match error {
                    None => self.rules = Some(crate::permissions::parse_rules(response)),
                    Some(e) => self.rules_message = Some((format!("Couldn't read the permission rules: {e}"), true)),
                }
            }
            Control::Skills | Control::Hooks | Control::Memory | Control::Initialize => {
                self.customize_pending = self.customize_pending.saturating_sub(1);
                if let Some(e) = error {
                    self.customize_message = Some((format!("Claude Code didn't answer: {e}"), true));
                } else {
                    match kind {
                        Control::Skills => self.skills = Some(crate::customize::parse_skills(response)),
                        Control::Hooks => self.hooks = Some(crate::customize::parse_hooks(response)),
                        Control::Memory => self.memory = Some(crate::customize::parse_memory(response)),
                        _ => {
                            let ws = self.workspace.as_deref().map(std::path::Path::new);
                            let (agents, styles) = crate::customize::parse_initialize(response, ws);
                            self.agents = Some(agents);
                            self.styles = Some(styles);
                            if let Some(state) = response["fast_mode_state"].as_str() {
                                let reason = response["fast_mode_disabled_reason"].as_str().map(str::to_string);
                                self.fast_mode = Some((state.to_string(), reason));
                            }
                            self.remote_available = response["remote_control_available"].as_bool().unwrap_or(false);
                        }
                    }
                }
                return if self.customize_open || self.settings_open || crate::host_settings::is_customize_shown() { Change::Full } else { Change::Nothing };
            }
            Control::Sandbox | Control::Status | Control::Chrome | Control::Context => {
                if let Some(e) = error {
                    if !matches!(kind, Control::Context) {
                        self.settings_message = Some((format!("Claude Code didn't answer: {e}"), true));
                    }
                } else {
                    match kind {
                        Control::Sandbox => self.sandbox = Some(crate::extras::parse_sandbox(response)),
                        Control::Status => self.status_rows = Some(crate::extras::parse_status(response)),
                        Control::Chrome => self.chrome = Some(crate::extras::parse_chrome(response)),
                        _ => self.context_usage = Some(crate::extras::parse_context(response)),
                    }
                }
                // The context breakdown is also in the inspector's `_context`.
                return if self.settings_open || self.usage_open || crate::host_settings::is_shown() || matches!(kind, Control::Context) { Change::Full } else { Change::Nothing };
            }
            Control::SettingsErrors { path } => {
                let errors = if error.is_none() { crate::extras::settings_errors(response) } else { Vec::new() };
                match path {
                    // The file open in the editor: its problems above it.
                    Some(path) => {
                        let text = std::fs::read_to_string(&path).unwrap_or_default();
                        let problems: Vec<Value> = match crate::extras::syntax_problem(&text) {
                            Some((line, message)) => vec![serde_json::json!({ "line": line, "message": message })],
                            None => errors
                                .iter()
                                .filter(|(file, ..)| *file == path)
                                .map(|(_, key, message)| {
                                    let line = crate::extras::line_of_path(&text, key);
                                    serde_json::json!({ "line": line, "message": format!("{key}: {message}") })
                                })
                                .collect(),
                        };
                        self.editor_requests.push(("editor/setProblems".into(), serde_json::json!({ "path": path, "problems": problems })));
                        return Change::Nothing;
                    }
                    None => {
                        let ws = self.workspace.as_deref().map(std::path::Path::new);
                        let report = crate::extras::settings_files(ws)
                            .into_iter()
                            .filter_map(|(label, file)| {
                                let text = std::fs::read_to_string(&file).ok()?;
                                let file = file.to_string_lossy().to_string();
                                let problems = match crate::extras::syntax_problem(&text) {
                                    Some((line, message)) => vec![format!("Line {}: {message}", line + 1)],
                                    None => errors.iter().filter(|(f, ..)| *f == file).map(|(_, key, message)| format!("{key}: {message}")).collect(),
                                };
                                Some((label.to_string(), file, problems))
                            })
                            .collect();
                        self.settings_check = Some(report);
                        return if self.settings_open || crate::host_settings::is_shown() { Change::Full } else { Change::Nothing };
                    }
                }
            }
            Control::Feedback => {
                self.feedback_message = Some(match error {
                    None => ("Thanks: your feedback was sent to Anthropic.".into(), false),
                    Some(e) => (format!("Couldn't send it: {e}"), true),
                });
                return Change::Full;
            }
            Control::Remote { enabled } => {
                match (error, enabled) {
                    (Some(e), _) => self.settings_message = Some((format!("Remote Control: {e}"), true)),
                    (None, true) => {
                        let url = response["session_url"].as_str().or_else(|| response["connect_url"].as_str()).map(str::to_string);
                        if let Some(u) = &url {
                            self.open_urls.push(u.clone());
                        }
                        self.remote_url = url;
                        self.settings_message = Some(("Remote Control is on: continue this conversation from claude.ai or the Claude app.".into(), false));
                    }
                    (None, false) => {
                        self.remote_url = None;
                        self.settings_message = Some(("Remote Control is off.".into(), false));
                    }
                }
                return Change::Full;
            }
            Control::Export => {
                let text = response["text"].as_str().unwrap_or_default();
                let notice = match (error, text.trim().is_empty()) {
                    (Some(e), _) => (format!("Couldn't export the conversation: {e}"), true),
                    (None, true) => ("Nothing to export yet: send a message first.".to_string(), false),
                    (None, false) => {
                        let name = response["default_filename"].as_str().unwrap_or("conversation.txt");
                        match crate::history::save_export(text, name) {
                            Ok(path) => {
                                let shown = path.to_string_lossy().to_string();
                                self.reveal_paths.push(shown.clone());
                                (format!("Exported to {shown}."), false)
                            }
                            Err(e) => (e, true),
                        }
                    }
                };
                return self.push(ItemKind::Notice { text: notice.0, is_error: notice.1 });
            }
            Control::TaskOutput { task_id } => {
                let text = match error {
                    Some(e) => format!("Couldn't read the output: {e}"),
                    None => {
                        let out = response["output"].as_str().unwrap_or_default().to_string();
                        if response["truncated"].as_bool().unwrap_or(false) { format!("…\n{out}") } else { out }
                    }
                };
                self.task_output = Some((task_id, text));
                return if self.tasks_open { Change::Full } else { Change::Nothing };
            }
            Control::Title => {
                let title = response["title"].as_str().map(str::trim).filter(|t| !t.is_empty());
                return match (error, title) {
                    (None, Some(title)) if self.custom_title.is_none() => {
                        self.custom_title = Some(title.to_string());
                        Change::Full
                    }
                    _ => Change::Nothing,
                };
            }
            Control::Ignore => return Change::Nothing,
        }
        visible(self)
    }

    /// Records the user's answer to a pending request; returns its tool
    /// input and suggested rules to send back.
    pub fn decide(&mut self, request_id: &str, answer: Decision) -> Option<(Value, Value, Change)> {
        for item in self.items.iter_mut().rev() {
            if let ItemKind::Permission { request_id: rid, input, suggestions, decision, .. } = &mut item.kind {
                if rid == request_id && *decision == Decision::Pending {
                    *decision = answer;
                    return Some((input.clone(), suggestions.clone(), Change::Item(item.id.clone())));
                }
            }
        }
        None
    }

    /// The modes to offer: those the installed Claude Code accepts (one
    /// "Ask before edits"), in the extension's order.
    pub fn offered_modes(&self) -> Vec<(&'static str, &'static str)> {
        let ask = self.ask_mode();
        PERMISSION_MODES
            .iter()
            .copied()
            .filter(|(id, _)| match *id {
                "manual" | "default" => *id == ask,
                // Only when the user turned it on in settings.
                "bypassPermissions" if !self.allow_bypass => false,
                // Above a managed policy's limit.
                m if crate::policy::active().is_some_and(|p| !p.allows_mode(m)) => false,
                other => self.available_modes.is_empty() || self.available_modes.iter().any(|m| m == other),
            })
            .collect()
    }

    /// The "Ask before edits" mode id of the installed version.
    pub fn ask_mode(&self) -> &'static str {
        if self.available_modes.iter().any(|m| m == "default") && !self.available_modes.iter().any(|m| m == "manual") {
            "default"
        } else {
            "manual"
        }
    }

    /// Records what the installed Claude Code accepts, keeping the chosen
    /// mode if it's still valid.
    pub fn set_available_modes(&mut self, modes: Vec<String>) {
        self.available_modes = modes;
        if !self.offered_modes().iter().any(|(id, _)| *id == self.permission_mode) {
            self.permission_mode = self.ask_mode().to_string();
        }
    }

    pub fn mode_label(&self) -> &'static str {
        PERMISSION_MODES
            .iter()
            .find(|(id, _)| *id == self.permission_mode)
            .map_or("Ask before edits", |&(_, label)| label)
    }

    /// Share of the context window in use, once both are known.
    pub fn context_used(&self) -> Option<f64> {
        let window = self.context_window.or(self.antigravity_window.filter(|_| self.engine == EngineKind::Antigravity))?;
        (self.context_tokens > 0 && window > 0).then(|| self.context_tokens as f64 / window as f64)
    }

    /// The share of the context window that counts as nearly full.
    pub fn context_full(&self) -> f64 {
        match self.context_tip_at {
            Some(p) if p > 0 => f64::from(p) / 100.0,
            _ => CONTEXT_FULL,
        }
    }

    /// Whether to suggest compacting or a new conversation: nearly full,
    /// between turns, not dismissed, not turned off in Settings.
    pub fn context_tip(&self) -> bool {
        self.context_tip_at != Some(0) && !self.running && !self.context_tip_hidden && self.context_used().is_some_and(|used| used >= self.context_full())
    }

    /// The questions of a pending or answered AskUserQuestion request.
    pub fn ask_questions(&self, request_id: &str) -> Vec<AskQuestion> {
        self.items
            .iter()
            .find_map(|i| match &i.kind {
                ItemKind::Permission { request_id: rid, input, .. } if rid == request_id => Some(events::ask_questions(input)),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Picks option `option` of single-choice question `question`.
    pub fn ask_pick(&mut self, request_id: &str, question: usize, option: usize) -> Change {
        let count = self.ask_questions(request_id).len();
        let picks = self.ask_picks.entry(request_id.to_string()).or_insert_with(|| vec![None; count]);
        match picks.get_mut(question) {
            Some(slot) => *slot = Some(option),
            None => return Change::Nothing,
        }
        self.items
            .iter()
            .find(|i| matches!(&i.kind, ItemKind::Permission { request_id: rid, .. } if rid == request_id))
            .map_or(Change::Nothing, |i| Change::Item(i.id.clone()))
    }

    /// Marks request `request_id` (every one, when None) still waiting as
    /// expired. True when any was.
    pub fn expire_pending(&mut self, request_id: Option<&str>) -> bool {
        let mut any = false;
        for item in &mut self.items {
            if let ItemKind::Permission { request_id: rid, decision, .. } = &mut item.kind {
                if *decision == Decision::Pending && request_id.is_none_or(|id| id == rid) {
                    *decision = Decision::Expired;
                    any = true;
                }
            }
        }
        any
    }

    pub fn pending_permissions(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(&i.kind, ItemKind::Permission { decision: Decision::Pending, .. }))
            .count()
    }

    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    /// Shows `items` (a saved conversation, numbered from i0). New items
    /// are numbered after them: a reused id would patch the old row and
    /// the new one would never show.
    pub fn load_items(&mut self, items: Vec<Item>) {
        let after = items.iter().filter_map(|i| i.id.strip_prefix('i')?.parse::<usize>().ok()).max().map_or(0, |n| n + 1);
        self.next_id = self.next_id.max(after);
        self.items = items;
    }

    fn finish_streaming(&mut self) {
        if let Some(Item { kind: ItemKind::Assistant { streaming, .. }, .. }) = self.items.last_mut() {
            *streaming = false;
        }
    }
}

fn truncate(text: &str) -> String {
    match text.char_indices().nth(MAX_OUTPUT_CHARS) {
        Some((cut, _)) => format!("{}\n… ({} more characters)", &text[..cut], text.len() - cut),
        None => text.to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RewindMode {
    Both,
    CodeOnly,
    ConversationOnly,
}

/// A conversation as plain text, newest kept when it's long: what an
/// engine starting afresh is told was said (your messages, the replies,
/// the tools used).
/// What another engine gets of a conversation it continues,
/// in about `HANDOFF_BUDGET` characters: the first request whole (up to a
/// point), then the latest turns, newest kept first, each reply and
/// command result shortened; `full`: where the rest can be read.
pub fn handoff_text(items: &[Item], full: Option<&str>) -> String {
    let first_at = items.iter().position(|i| matches!(i.kind, ItemKind::User { .. }));
    let mut out = String::new();
    if let Some(ItemKind::User { text, .. }) = first_at.map(|n| &items[n].kind) {
        out.push_str(&format!("The first request:\nUser: {}\n\n", cut_tail(text, 3_000)));
    }
    let rest = recent_turns(&items[first_at.map_or(0, |n| n + 1)..], HANDOFF_BUDGET.saturating_sub(out.len()));
    if !rest.is_empty() {
        out.push_str("Then, most recently:\n");
        out.push_str(&rest);
    }
    if let Some(full) = full {
        out.push_str(&format!("\n\nThe whole conversation is in {full}: read it when you need more."));
    }
    out
}

/// About how many characters a handoff carries.
const HANDOFF_BUDGET: usize = 16_000;

/// Engines that resume their own session of a chat by its id, with what
/// it had in it (the API engine's memory is gone once it stops).
fn resumes_own_session(kind: EngineKind) -> bool {
    matches!(kind, EngineKind::Claude | EngineKind::Codex | EngineKind::Pi)
}

/// `text`'s last `max` characters, "…" in front when cut.
fn cut_tail(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let tail: String = text.chars().rev().take(max).collect::<Vec<_>>().into_iter().rev().collect();
    format!("…{tail}")
}

/// `items` as turns to read, newest kept first within `budget`
/// characters, each reply and command result shortened.
pub fn recent_turns(items: &[Item], budget: usize) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut used = 0;
    for item in items.iter().rev() {
        let part = match &item.kind {
            ItemKind::User { text, .. } => format!("User: {}", cut_tail(text, 2_000)),
            ItemKind::Assistant { text, .. } if !text.trim().is_empty() => format!("Assistant: {}", cut_tail(text, 2_500)),
            ItemKind::Tool { name, input, outcome, .. } => {
                let target = input["command"].as_str().or(input["file_path"].as_str()).or(input["path"].as_str()).unwrap_or_default();
                let result = match (name.as_str(), outcome) {
                    // What commands printed matters; other tools' output is in the files.
                    ("Bash" | "run_command", Some((out, failed))) => format!("\n{}{}", if *failed { "(failed) " } else { "" }, cut_tail(out.trim(), 1_200)),
                    _ => String::new(),
                };
                format!("(used {name}{}){result}", if target.is_empty() { String::new() } else { format!(" on {}", cut_tail(target, 200)) })
            }
            _ => continue,
        };
        if used + part.len() > budget {
            parts.push("(earlier turns left out)".into());
            break;
        }
        used += part.len() + 2;
        parts.push(part);
    }
    parts.reverse();
    parts.join("\n\n")
}

/// Steering: how long a foreground command or subagent runs
/// before Claude Code is asked to background it for a waiting message,
/// how often that's asked again, and until when.
pub const STEER_GRACE: std::time::Duration = std::time::Duration::from_secs(3);
pub const STEER_RETRY: std::time::Duration = std::time::Duration::from_secs(5);
pub const STEER_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

/// Whether the last turn (after the last user message) said anything.
pub fn replied_this_turn(items: &[Item]) -> bool {
    let start = items.iter().rposition(|i| matches!(i.kind, ItemKind::User { .. })).map_or(0, |n| n + 1);
    items[start..].iter().any(|i| matches!(&i.kind, ItemKind::Assistant { text, .. } if !text.trim().is_empty()))
}

pub fn transcript_text(items: &[Item]) -> String {
    const MAX: usize = 24_000;
    let mut parts: Vec<String> = Vec::new();
    for item in items {
        match &item.kind {
            ItemKind::User { text, .. } => parts.push(format!("User: {text}")),
            ItemKind::Assistant { text, .. } if !text.is_empty() => parts.push(format!("Assistant: {text}")),
            ItemKind::Tool { name, input, .. } => {
                let target = input["file_path"].as_str().or(input["path"].as_str()).or(input["command"].as_str()).unwrap_or_default();
                parts.push(format!("(used {name}{})", if target.is_empty() { String::new() } else { format!(" on {target}") }));
            }
            _ => {}
        }
    }
    let mut out = String::new();
    for part in parts.iter().rev() {
        if out.len() + part.len() > MAX {
            out.insert_str(0, "(earlier messages left out)\n\n");
            break;
        }
        out.insert_str(0, &format!("{part}\n\n"));
    }
    out.trim_end().to_string()
}

/// 950, 12.3k, 1.2M: a token count for a status line.
pub fn short_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_turn_replied_only_with_text_after_the_last_message() {
        use super::{replied_this_turn, Item, ItemKind};
        let item = |n: usize, kind: ItemKind| Item { id: format!("i{n}"), kind };
        let user = |n| item(n, ItemKind::User { text: "check".into(), images: Vec::new(), at: 0.0, checkpoint: None });
        let said = |n, t: &str| item(n, ItemKind::Assistant { text: t.into(), streaming: false });
        assert!(!replied_this_turn(&[said(0, "earlier answer"), user(1)]));
        assert!(!replied_this_turn(&[user(0), said(1, "  \n")]));
        assert!(replied_this_turn(&[user(0), said(1, "Found 2 failures")]));
    }

    #[test]
    fn ctrl_o_cycles_the_transcript_modes_and_comes_back() {
        let mut mode = (false, TRANSCRIPT_NORMAL);
        let mut seen = Vec::new();
        for _ in 0..4 {
            mode = next_transcript_mode(mode.0, mode.1);
            seen.push(mode);
        }
        assert_eq!(seen, vec![(false, TRANSCRIPT_VERBOSE), (false, TRANSCRIPT_QUIET), (true, TRANSCRIPT_NORMAL), (false, TRANSCRIPT_NORMAL)]);
    }


    #[test]
    fn models_come_from_claude_code_with_the_list_standing_in() {
        let mut s = State::default();
        assert_eq!(s.model_options().len(), crate::view::MODELS.len());
        assert_eq!(s.model_label("claude-opus-5-5").as_deref(), Some("Opus 5.5"));
        let offered = |value: &str, label: &str, resolved: &str| ModelOption { value: value.into(), label: label.into(), resolved: resolved.into() };
        s.models = vec![offered("default", "Default (recommended)", "claude-opus-5-5"), offered("opus", "Opus 5.5", "claude-opus-5-5"), offered("claude-fable-5-2", "Fable 5.2", "claude-fable-5-2")];
        assert_eq!(s.model_options()[2], ("claude-fable-5-2".to_string(), "Fable 5.2".to_string()));
        // A full id chosen before reads as the alias that is it.
        assert_eq!(s.model_label("claude-opus-5-5").as_deref(), Some("Opus 5.5"));
        assert_eq!(s.model_label("default").as_deref(), Some("Default (recommended)"));
        assert_eq!(s.model_label("claude-haiku-5-5").as_deref(), Some("Haiku 5.5"));
    }

    /// What `op` is on Claude Code's wire: what these tests check.
    fn wire(op: &Op) -> Value {
        crate::engine::claude_wire::message(op).expect("sent as a message")
    }

    #[test]
    fn ask_user_question_shows_as_a_card_not_a_tool_row() {
        let mut state = State::new();
        state.apply(Event::ToolUse { id: "t1".into(), name: events::ASK_TOOL.into(), input: Value::Null });
        assert!(state.items.iter().all(|i| !matches!(i.kind, ItemKind::Tool { .. })));
        let input = serde_json::json!({"questions": [{"question": "A or B?", "options": [{"label": "A"}, {"label": "B"}]}, {"question": "C?", "options": [{"label": "C"}]}]});
        state.apply(Event::PermissionRequest { request_id: "r1".into(), tool_name: events::ASK_TOOL.into(), input, suggestions: Value::Null });
        assert_eq!(state.ask_questions("r1").len(), 2);
        assert!(matches!(state.ask_pick("r1", 0, 1), Change::Item(_)));
        assert_eq!(state.ask_picks["r1"], vec![Some(1), None]);
        assert!(matches!(state.ask_pick("r1", 5, 0), Change::Nothing), "no such question");
    }

    use super::*;
    use crate::events::parse;

    const FIXTURE: &str = include_str!("../tests/fixtures/write-denied-then-allowed.jsonl");

    fn replay() -> (State, Vec<Change>) {
        let mut state = State::new();
        state.begin_turn("Read main.rs, then create notes.md".into(), Vec::new(), None);
        let changes = FIXTURE.lines().flat_map(parse).map(|e| state.apply(e)).collect();
        (state, changes)
    }

    #[test]
    fn an_agent_puts_its_chat_in_a_group() {
        let dir = std::env::temp_dir().join(format!("korupsi-group-tool-{}", std::process::id()));
        let mut s = State::new();
        s.session_id = Some("s1".into());
        s.data_dir = Some(dir.to_string_lossy().into_owned());
        s.workspace = Some("/w".into());
        let call = |group: &str| Event::ToolUse { id: "t".into(), name: "mcp__makelar__set_chat_group".into(), input: serde_json::json!({ "group": group }) };
        s.apply(call(" Auth "));
        assert_eq!(s.meta.group_of("s1"), Some("Auth"));
        assert_eq!(crate::session_meta::SessionMeta::load(&dir, "/w").group_of("s1"), Some("Auth"), "kept on disk");
        s.apply(call(""));
        assert_eq!(s.meta.group_of("s1"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effort_steps_one_level_and_stops_at_the_ends() {
        let mut s = State::new();
        s.engine = EngineKind::Claude;
        assert_eq!(s.effort_step(true), None, "no levels: nothing");
        s.effort_levels = ["low", "medium", "high", "max"].map(String::from).to_vec();
        s.chosen_effort = "default".into();
        assert_eq!(s.effort_step(true), Some(("effort:high".into(), "high".into())), "default counts as medium");
        s.chosen_effort = "low".into();
        assert_eq!(s.effort_step(false), None);
        s.chosen_effort = "max".into();
        assert_eq!(s.effort_step(true), None);
        assert_eq!(s.effort_step(false).unwrap().0, "effort:high");

        s.engine = EngineKind::Antigravity;
        s.antigravity_model = "gemini-3-pro".into();
        s.agy_models = vec![antigravity::agy::ModelChoice { id: "gemini-3-pro".into(), label: "Gemini 3 Pro".into(), efforts: vec!["low".into(), "high".into()] }];
        s.antigravity_effort = "low".into();
        assert_eq!(s.effort_step(true).unwrap().0, "agy_pick:gemini-3-pro@high");
    }

    #[test]
    fn replay_builds_one_item_per_step() {
        let (state, _) = replay();
        let kinds: Vec<&str> = state
            .items
            .iter()
            .map(|i| match &i.kind {
                ItemKind::User { .. } => "user",
                ItemKind::Thought { .. } => "thought",
                ItemKind::Assistant { .. } => "assistant",
                ItemKind::Tool { .. } => "tool",
                ItemKind::Permission { .. } => "permission",
                ItemKind::Notice { .. } => "notice",
                ItemKind::Aside { .. } => "aside",
            })
            .collect();
        assert_eq!(kinds, ["user", "tool", "thought", "tool", "permission", "tool", "permission", "assistant", "notice"]);
        assert!(!state.running);
        assert!(state.session_id.is_some());
    }

    #[test]
    fn thought_gets_its_duration_when_claude_moves_on() {
        let (state, _) = replay();
        assert!(state.items.iter().any(|i| matches!(i.kind, ItemKind::Thought { secs: Some(_) })));
        assert!(!state.is_thinking());
    }

    #[test]
    fn activity_says_what_is_happening() {
        let mut state = State::new();
        state.begin_turn("hi".into(), Vec::new(), None);
        state.apply(Event::Thinking);
        assert_eq!(state.activity().0, "Thinking…");
        state.apply(Event::ThinkingTokens(50));
        assert!(state.activity().1.ends_with("50 tokens"), "{}", state.activity().1);
        state.apply(Event::ToolUse { id: "t".into(), name: "Bash".into(), input: Value::Null });
        assert_eq!(state.activity().0, "Running Bash…");
        state.apply(Event::OutputTokens(120));
        assert!(state.activity().1.ends_with("120 tokens"), "exact count replaces the estimate");
    }

    #[test]
    fn streaming_patches_the_same_item() {
        let (_, changes) = replay();
        let patches = changes.iter().filter(|c| matches!(c, Change::Item(_))).count();
        let full = changes.iter().filter(|c| **c == Change::Full).count();
        assert!(patches > full, "deltas should patch: {patches} patches vs {full} full renders");
    }

    #[test]
    fn tools_get_their_outcome() {
        let (state, _) = replay();
        let outcomes: Vec<bool> = state
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                ItemKind::Tool { outcome: Some((_, is_error)), .. } => Some(*is_error),
                _ => None,
            })
            .collect();
        assert_eq!(outcomes, [false, true, false], "read ok, denied write, allowed write");
    }

    #[test]
    fn decide_answers_a_pending_request_once() {
        let mut state = State::new();
        state.apply(Event::PermissionRequest {
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            input: serde_json::json!({ "command": "ls" }),
            suggestions: serde_json::json!([{ "type": "addRules" }]),
        });
        assert_eq!(state.pending_permissions(), 1);
        let (_, suggestions, _) = state.decide("r1", Decision::AllowedAlways).expect("pending request");
        assert_eq!(suggestions[0]["type"], "addRules");
        assert!(state.decide("r1", Decision::Denied).is_none(), "already answered");
        assert_eq!(state.pending_permissions(), 0);
    }

    fn ask_permission(state: &mut State, request_id: &str) {
        state.apply(Event::PermissionRequest {
            request_id: request_id.into(),
            tool_name: "AskUserQuestion".into(),
            input: serde_json::json!({ "questions": [] }),
            suggestions: Value::Null,
        });
    }

    #[test]
    fn a_request_left_at_the_turns_end_stops_waiting() {
        let mut state = State::new();
        state.begin_turn("hi".into(), Vec::new(), None);
        ask_permission(&mut state, "r1");
        assert_eq!(state.activity().0, "Waiting for your answer…");
        state.apply(Event::Result { is_error: true, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
        assert_eq!(state.pending_permissions(), 0);
        assert!(state.decide("r1", Decision::Allowed).is_none(), "nobody waits for the answer");
        state.begin_turn("again".into(), Vec::new(), None);
        assert_ne!(state.activity().0, "Waiting for your answer…");
    }

    #[test]
    fn another_engine_gets_a_budgeted_handoff() {
        let mut s = State::new();
        s.begin_turn("Build the parser".into(), Vec::new(), None);
        s.apply(Event::Text("x".repeat(9_000)));
        s.apply(Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
        for n in 0..12 {
            s.begin_turn(format!("step {n}"), Vec::new(), None);
            s.apply(Event::ToolUse { id: format!("t{n}"), name: "Bash".into(), input: serde_json::json!({ "command": "cargo test" }) });
            s.apply(Event::ToolResult { tool_use_id: format!("t{n}"), output: format!("test result {n}"), is_error: false });
            s.apply(Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
        }
        let text = handoff_text(&s.items, Some("/tmp/full.md"));
        assert!(text.starts_with("The first request:\nUser: Build the parser"));
        assert!(text.contains("step 11") && text.contains("test result 11"), "the latest turn and its output");
        assert!(text.len() < 17_000 && text.ends_with("read it when you need more."));
        assert!(s.switch_engine(EngineKind::Api, Some("/tmp/full.md")));
        assert_eq!(s.engine, EngineKind::Api);
        assert!(s.session_id.is_none() && s.seed_context.is_some());
        assert!(!s.switch_engine(EngineKind::Api, None), "already there");
    }

    fn finish(s: &mut State, prompt: &str, reply: &str) {
        s.begin_turn(prompt.into(), Vec::new(), None);
        s.apply(Event::Text(reply.into()));
        s.apply(Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
    }

    #[test]
    fn switching_back_resumes_the_engine_with_only_what_it_missed() {
        let mut s = State::new();
        s.session_id = Some("claude-1".into());
        finish(&mut s, "Build the parser", "Built it.");
        assert!(s.switch_engine(EngineKind::Codex, None));
        assert!(s.session_id.is_none() && s.seed_context.is_some(), "Codex never had it: the full handoff");
        let _ = s.take_seeded("go".into());
        s.session_id = Some("codex-1".into());
        finish(&mut s, "Add a lexer test", "Added lexer_handles_tabs.");
        assert!(s.switch_engine(EngineKind::Claude, None));
        assert_eq!(s.session_id.as_deref(), Some("claude-1"), "its own session resumes");
        assert!(s.seed_context.is_none());
        let sent = s.take_seeded("Now the docs".into());
        assert!(sent.starts_with("<context_handoff>\nWhile you were away, this chat went on with Codex"));
        assert!(sent.contains("Add a lexer test") && sent.contains("lexer_handles_tabs"));
        assert!(!sent.contains("Build the parser"), "what Claude already saw isn't sent again");
        assert!(sent.ends_with("Now the docs"));
        assert!(s.take_seeded("again".into()) == "again", "told once");
        // And back to Codex: only Claude's turns since.
        finish(&mut s, "Now the docs", "Wrote README.");
        assert!(s.switch_engine(EngineKind::Codex, None));
        assert_eq!(s.session_id.as_deref(), Some("codex-1"));
        let sent = s.take_seeded("ship it".into());
        assert!(sent.contains("Wrote README.") && !sent.contains("lexer_handles_tabs"));
    }

    #[test]
    fn an_engine_without_a_lasting_session_gets_the_full_handoff_again() {
        let mut s = State::new();
        s.set_engine(EngineKind::Api);
        s.session_id = Some("api-1".into());
        finish(&mut s, "Build the parser", "Built it.");
        assert!(s.switch_engine(EngineKind::Claude, None));
        s.session_id = Some("claude-1".into());
        finish(&mut s, "More", "Done.");
        assert!(s.switch_engine(EngineKind::Api, None));
        assert!(s.session_id.is_none() && s.seed_context.as_deref().is_some_and(|t| t.contains("Build the parser")));
    }

    #[test]
    fn codex_as_an_app_server_rewinds_its_own_memory() {
        let mut s = State::new();
        s.set_engine(EngineKind::Codex);
        s.caps.rewind = true;
        s.session_id = Some("thr".into());
        finish(&mut s, "Build the parser", "Built it.");
        finish(&mut s, "Add tests", "Added.");
        finish(&mut s, "Refactor", "Done.");
        let second = s.items.iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).nth(1).unwrap().id.clone();
        s.rewind_turn(&second, RewindMode::ConversationOnly);
        assert_eq!(s.session_id.as_deref(), Some("thr"), "its own thread goes on");
        assert!(s.seed_context.is_none());
        let revert = s.codex_revert.clone().unwrap();
        assert_eq!(revert.turns, 2, "this message's turn and the one after");
        assert!(revert.fallback.contains("Build the parser") && !revert.fallback.contains("Add tests"));
        // Without the app server (exec): a new conversation, told what was said.
        let mut s = State::new();
        s.set_engine(EngineKind::Codex);
        s.session_id = Some("thr".into());
        finish(&mut s, "Build the parser", "Built it.");
        finish(&mut s, "Add tests", "Added.");
        let second = s.items.iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).nth(1).unwrap().id.clone();
        s.rewind_turn(&second, RewindMode::ConversationOnly);
        assert!(s.codex_revert.is_none() && s.session_id.is_none() && s.seed_context.is_some());
    }

    #[test]
    fn a_fork_merges_back_only_its_own_new_turns() {
        let mut s = State::new();
        s.session_id = Some("parent".into());
        finish(&mut s, "Build the parser", "Built it.");
        let mut fork = s.fork();
        assert_eq!(fork.fork_point.as_ref().and_then(|p| p.parent.as_deref()), Some("parent"));
        assert!(fork.fork_delta().is_none(), "nothing new yet");
        finish(&mut fork, "Try a Pratt parser", "Pratt version passes.");
        let delta = fork.fork_delta().unwrap();
        assert!(delta.contains("Try a Pratt parser") && delta.contains("Pratt version passes."));
        assert!(!delta.contains("Build the parser"));
        fork.fork_merged();
        assert!(fork.fork_delta().is_none());
        finish(&mut fork, "Benchmark it", "2x faster.");
        let delta = fork.fork_delta().unwrap();
        assert!(delta.contains("2x faster.") && !delta.contains("Pratt version passes."));
        s.queue_handoff("first".into());
        s.queue_handoff("second".into());
        assert!(s.take_seeded("hi".into()).starts_with("<context_handoff>\nfirst\n\nsecond\n</context_handoff>"));
    }

    #[test]
    fn a_reopened_conversation_numbers_new_items_after_its_own() {
        let mut state = State::new();
        let mut saved = State::new();
        for n in 0..5 {
            saved.begin_turn(format!("old {n}"), Vec::new(), None);
        }
        state.clear();
        state.load_items(saved.items);
        state.begin_turn("new".into(), Vec::new(), None);
        let new_id = &state.items.last().unwrap().id;
        assert_eq!(state.items.iter().filter(|i| &i.id == new_id).count(), 1, "{new_id} is reused");
        assert!(matches!(&state.item(new_id).unwrap().kind, ItemKind::User { text, .. } if text == "new"));
    }

    #[test]
    fn a_cancelled_request_stops_waiting() {
        let mut state = State::new();
        ask_permission(&mut state, "r1");
        ask_permission(&mut state, "r2");
        assert_eq!(state.apply(Event::PermissionCancelled { request_id: "r1".into() }), Change::Full);
        assert_eq!(state.pending_permissions(), 1, "only r1");
        assert_eq!(state.apply(Event::PermissionCancelled { request_id: "r1".into() }), Change::Nothing);
    }

    #[test]
    fn refused_mode_switch_schedules_a_restart() {
        let mut state = State::new();
        state.apply(Event::ControlResponse { request_id: format!("{MODE_REQUEST_PREFIX}1"), error: Some("busy".into()), response: Value::Null });
        assert!(state.restart_needed);
        assert!(matches!(&state.items[0].kind, ItemKind::Notice { is_error: false, .. }));
    }

    #[test]
    fn mode_labels_match_the_extension() {
        let mut state = State::new();
        assert_eq!(state.mode_label(), "Ask before edits");
        state.permission_mode = "acceptEdits".into();
        assert_eq!(state.mode_label(), "Edit automatically");
    }

    #[test]
    fn current_versions_offer_manual_and_auto() {
        let mut state = State::new();
        state.set_available_modes(
            ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"].map(String::from).to_vec(),
        );
        let ids: Vec<&str> = state.offered_modes().iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["manual", "acceptEdits", "plan", "auto"]);
        assert_eq!(state.permission_mode, "manual");
    }

    #[test]
    fn older_versions_ask_with_default() {
        let mut state = State::new();
        state.set_available_modes(["default", "acceptEdits", "plan"].map(String::from).to_vec());
        let ids: Vec<&str> = state.offered_modes().iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["default", "acceptEdits", "plan"]);
        assert_eq!(state.permission_mode, "default", "manual isn't valid there");
    }

    fn queue(state: &mut State, uuid: &str, text: &str) {
        state.queued.push(Queued { uuid: uuid.into(), text: text.into(), images: Vec::new() });
    }

    #[test]
    fn a_queued_message_joins_the_turn_when_claude_takes_it() {
        let mut state = State::new();
        state.begin_turn("first".into(), Vec::new(), None);
        queue(&mut state, "q1", "also this");
        assert_eq!(state.apply(Event::CommandLifecycle { uuid: "q1".into(), state: "queued".into() }), Change::Nothing);
        assert_eq!(state.apply(Event::CommandLifecycle { uuid: "q1".into(), state: "started".into() }), Change::Full);
        assert!(state.queued.is_empty());
        assert!(matches!(&state.items.last().unwrap().kind, ItemKind::User { text, checkpoint: None, .. } if text == "also this"));
        assert!(state.running);
    }

    #[test]
    fn a_message_queued_behind_a_finished_turn_starts_the_next() {
        let mut state = State::new();
        queue(&mut state, "q1", "next");
        state.apply(Event::CommandLifecycle { uuid: "q1".into(), state: "started".into() });
        assert!(state.running, "the activity line shows again");
    }

    #[test]
    fn notes_for_claude_and_withdrawn_messages() {
        let mut state = State::new();
        state.silent.insert("n1".into());
        assert_eq!(state.apply(Event::CommandLifecycle { uuid: "n1".into(), state: "started".into() }), Change::Nothing);
        assert!(state.items.is_empty(), "a note isn't shown as yours");

        queue(&mut state, "q1", "never mind");
        let (request, q) = state.withdraw("q1").expect("queued");
        assert_eq!(wire(&request)["request"]["subtype"], "cancel_async_message");
        assert_eq!(wire(&request)["request"]["message_uuid"], "q1");
        assert_eq!(q.text, "never mind");
        assert!(state.queued.is_empty());
        // Too late: Claude Code had already taken it, so it still shows.
        state.apply(Event::CommandLifecycle { uuid: "q1".into(), state: "started".into() });
        assert!(matches!(&state.items.last().unwrap().kind, ItemKind::User { text, .. } if text == "never mind"));
    }

    #[test]
    fn replies_are_rated_by_their_uuid() {
        let mut state = State::new();
        state.apply(Event::Text("Hello".into()));
        let id = state.items[0].id.clone();
        assert_eq!(state.rate(&id, "positive"), None, "no uuid yet");
        assert_eq!(state.apply(Event::MessageUuid("m-1".into())), Change::Item(id.clone()));
        let request = state.rate(&id, "positive").expect("a request");
        assert_eq!(wire(&request)["request"]["messageUuid"], "m-1");
        assert_eq!(wire(&request)["request"]["surface"], "assistant_text");
        assert_eq!(wire(&request)["request"]["cleared"], false);
        assert_eq!(state.ratings[&id], "positive");
        let again = state.rate(&id, "positive").unwrap();
        assert_eq!(wire(&again)["request"]["cleared"], true, "the same rating again clears it");
        assert!(!state.ratings.contains_key(&id));
        assert_eq!(state.reply_text(&id), Some("Hello"));
    }

    #[test]
    fn mcp_and_rules_come_from_the_session() {
        let mut state = State::new();
        state.settings_open = true;
        state.request_live_config();
        let asked: Vec<String> = state.outbox.iter().map(|m| wire(m)["request"]["subtype"].as_str().unwrap().to_string()).collect();
        assert_eq!(asked, ["mcp_status", "list_permission_rules", "get_sandbox_dialog", "get_status", "get_chrome_dialog", "initialize"]);
        assert!(state.mcp_loading && state.rules_loading);
        let id = |m: &Op| wire(m)["request_id"].as_str().unwrap().to_string();
        let (mcp, rules) = (id(&state.outbox[0]), id(&state.outbox[1]));
        let status = serde_json::json!({ "mcpServers": [{ "name": "sentry", "status": "needs-auth",
            "config": { "type": "http", "url": "https://mcp.sentry.dev/mcp" }, "transport": "http", "scope": "user" }] });
        assert_eq!(state.apply(Event::ControlResponse { request_id: mcp, error: None, response: status }), Change::Full);
        assert!(state.mcp_live && !state.mcp_loading);
        assert_eq!(state.mcp_servers[0].status, "needs-auth");
        let listed = serde_json::json!({ "state": { "rules": [{ "behavior": "deny", "source": "userSettings", "rule": "Bash(rm:*)", "editability": "persistent" }] } });
        state.apply(Event::ControlResponse { request_id: rules, error: None, response: listed });
        assert_eq!(state.rules.as_ref().unwrap()[0].rule, "Bash(rm:*)");

        state.outbox.clear();
        let auth = state.control(Control::McpAuth { server: "sentry".into() }, serde_json::json!({ "subtype": "mcp_authenticate" }));
        state.apply(Event::ControlResponse { request_id: id(&auth), error: None, response: serde_json::json!({ "authUrl": "https://auth.example/x" }) });
        assert_eq!(state.open_urls, ["https://auth.example/x"]);

        let toggle = state.control(Control::McpAction { server: "sentry".into(), done: "Disabled" }, serde_json::json!({}));
        state.apply(Event::ControlResponse { request_id: id(&toggle), error: None, response: Value::Null });
        assert_eq!(state.mcp_message, Some(("Disabled sentry.".into(), false)));
        assert_eq!(state.outbox.len(), 1, "the status is asked for again");
    }

    #[test]
    fn bypass_is_offered_only_when_turned_on() {
        let mut state = State::new();
        state.set_available_modes(["acceptEdits", "auto", "bypassPermissions", "manual", "plan"].map(String::from).to_vec());
        assert!(!state.offered_modes().iter().any(|(id, _)| *id == "bypassPermissions"));
        assert_eq!(state.starting_mode("bypassPermissions"), None);
        let mut settings = crate::settings::ClaudeSettings { allow_bypass: true, ..Default::default() };
        state.apply_settings(&settings);
        assert_eq!(state.starting_mode("bypassPermissions"), Some("bypassPermissions"));
        state.permission_mode = "bypassPermissions".into();
        settings.allow_bypass = false;
        state.apply_settings(&settings);
        assert_eq!(state.permission_mode, "manual", "turning it off leaves the mode");
        assert_eq!(state.starting_mode("default"), Some("manual"));
    }

    #[test]
    fn the_todo_panel_shows_while_work_is_left() {
        let mut state = State::new();
        let todo = |status| crate::events::Todo { content: "x".into(), active_form: "Doing x".into(), status };
        state.apply(Event::Todos(vec![todo(TodoStatus::Completed), todo(TodoStatus::InProgress)]));
        assert_eq!(state.open_todos().map(<[_]>::len), Some(2));
        state.apply(Event::Todos(vec![todo(TodoStatus::Completed)]));
        assert!(state.open_todos().is_none());
    }

    #[test]
    fn a_fork_from_a_reply_ends_there_and_resumes_cut_at_its_message() {
        let mut state = State::new();
        state.begin_turn("First".into(), Vec::new(), None);
        state.session_id = Some("s1".into());
        state.push(ItemKind::Assistant { text: "One".into(), streaming: false });
        let reply = state.items.last().unwrap().id.clone();
        state.begin_turn("Second".into(), Vec::new(), None);
        state.push(ItemKind::Assistant { text: "Two".into(), streaming: false });
        assert!(state.fork_at(&reply).is_none(), "its message isn't known yet");

        state.reply_uuids.insert(reply.clone(), "m-1".into());
        let fork = state.fork_at(&reply).expect("a copy");
        assert_eq!(fork.items.last().map(|i| i.id.as_str()), Some(reply.as_str()), "ends at the reply");
        assert_eq!(fork.items.len(), 2);
        assert_eq!(fork.resume_at.as_deref(), Some("m-1"));
        assert!(fork.fork_next);
        assert_eq!(state.items.len(), 4, "the original stays");

        let mut fork = fork;
        fork.apply(Event::Init { model: "m".into(), session_id: "s2".into(), mcp_servers: Vec::new() });
        assert!(fork.resume_at.is_none(), "only the first start is cut");
    }

    #[test]
    fn a_fork_keeps_the_conversation_and_resumes_into_a_copy() {
        let mut state = State::new();
        state.workspace = Some("/w".into());
        state.begin_turn("Plan the parser".into(), Vec::new(), None);
        state.session_id = Some("s1".into());
        let fork = state.fork();
        assert_eq!(fork.items.len(), 1);
        assert!(fork.fork_next && fork.rename_pending);
        assert_eq!(fork.conversation_title(), "Plan the parser (fork)");
        assert_eq!(fork.workspace.as_deref(), Some("/w"));
        let mut fork = fork;
        fork.apply(Event::Init { model: "m".into(), session_id: "s2".into(), mcp_servers: Vec::new() });
        assert!(!fork.fork_next, "it has its own id now");
        assert_eq!(fork.session_id.as_deref(), Some("s2"));
        let rename = fork.outbox.last().expect("the copy gets its title");
        assert_eq!(wire(rename)["request"]["subtype"], "rename_session");
        assert_eq!(wire(rename)["request"]["session_id"], "s2");
        let empty = state.for_new_tab();
        assert!(empty.resume_at.is_none());
        assert!(empty.items.is_empty() && empty.session_id.is_none());
    }

    #[test]
    fn customize_lists_come_from_the_session() {
        let mut state = State::new();
        state.customize_open = true;
        state.request_customize();
        assert_eq!(state.customize_pending, 4);
        let ids: Vec<String> = state.outbox.iter().map(|m| wire(m)["request_id"].as_str().unwrap().to_string()).collect();
        state.apply(Event::ControlResponse { request_id: ids[0].clone(), error: None, response: serde_json::json!({ "skills": [{ "name": "pdf", "state": "on" }] }) });
        state.apply(Event::ControlResponse { request_id: ids[3].clone(), error: None,
            response: serde_json::json!({ "agents": [{ "name": "claude", "description": "Built in" }], "output_style": "default", "available_output_styles": ["default"] }) });
        assert_eq!(state.skills.as_ref().unwrap()[0].name, "pdf");
        assert_eq!(state.agents.as_ref().unwrap()[0].name, "claude");
        assert_eq!(state.styles.as_ref().unwrap().current, "default");
        assert_eq!(state.customize_pending, 2);
        assert_eq!(
            state.apply(Event::ControlResponse { request_id: ids[1].clone(), error: Some("nope".into()), response: Value::Null }),
            Change::Full
        );
        assert!(state.customize_message.as_ref().is_some_and(|(m, err)| m.contains("nope") && *err));
    }

    #[test]
    fn an_empty_export_says_so() {
        let mut state = State::new();
        let msg = state.control(Control::Export, serde_json::json!({ "subtype": "export_conversation" }));
        let id = wire(&msg)["request_id"].as_str().unwrap().to_string();
        state.apply(Event::ControlResponse { request_id: id, error: None, response: serde_json::json!({ "text": "", "default_filename": "c.txt" }) });
        assert!(matches!(&state.items[0].kind, ItemKind::Notice { text, is_error: false } if text.starts_with("Nothing to export")));
        assert!(state.reveal_paths.is_empty());
    }

    #[test]
    fn a_tab_runs_on_its_own_model_per_engine() {
        let mut s = State { antigravity_model: "gemini-4-neon".into(), ..State::default() };
        assert_eq!(s.model_for(EngineKind::Antigravity), "gemini-4-neon");
        assert_eq!(s.model_for(EngineKind::Codex), "default");
        assert_eq!(s.model_for(EngineKind::Api), "", "its model is in its own settings");
        assert!(s.model_choices_for(EngineKind::Api).is_empty());
        assert!(!s.model_choices_for(EngineKind::Codex).is_empty());
        s.set_model_for(EngineKind::Codex, "gpt-5-codex");
        s.set_model_for(EngineKind::Antigravity, "");
        assert_eq!((s.model_for(EngineKind::Codex).as_str(), s.antigravity_model.as_str()), ("gpt-5-codex", "gemini-4-neon"), "empty leaves it");
        s.set_engine(EngineKind::Codex);
        assert_eq!(s.runtime_model(), "gpt-5-codex", "what the session starts with");
    }

    #[test]
    fn a_waiting_message_asks_claude_to_background_a_long_command() {
        use std::time::Duration;
        let mut s = State { caps: crate::agent::caps::Capabilities::claude(), ..State::default() };
        s.begin_turn("Build it".into(), Vec::new(), None);
        s.apply(Event::TaskStarted { task_id: "b1".into(), tool_use_id: "t1".into(), description: "cargo build".into(), kind: "local_bash".into(), backgrounded: false });
        let t0 = Instant::now();
        assert!(s.steer_background_due(t0 + Duration::from_secs(10)).is_empty(), "no message waits");
        s.queued.push(Queued { uuid: "q1".into(), text: "also run the tests".into(), images: Vec::new() });
        assert!(s.steer_background_due(t0 + Duration::from_millis(500)).is_empty(), "too soon");
        let asks = s.steer_background_due(t0 + Duration::from_secs(4));
        assert_eq!(asks.len(), 1);
        assert!(format!("{:?}", asks[0]).contains("background_tasks") && format!("{:?}", asks[0]).contains("t1"));
        assert!(s.steer_background_due(t0 + Duration::from_secs(6)).is_empty(), "asked a moment ago");
        assert_eq!(s.steer_background_due(t0 + Duration::from_secs(10)).len(), 1, "asked again");
        assert!(s.steer_background_due(t0 + Duration::from_secs(30)).is_empty(), "gave up");
        s.task_started_at.insert("t1".into(), t0);
        s.steer_asked.clear();
        s.tasks[0].backgrounded = true;
        assert!(s.steer_background_due(t0 + Duration::from_secs(4)).is_empty(), "already in the background");
    }

    #[test]
    fn tasks_and_subagent_steps_are_followed() {
        let mut state = State::new();
        state.begin_turn("go".into(), Vec::new(), None);
        state.apply(Event::ToolUse { id: "t1".into(), name: "Agent".into(), input: serde_json::json!({ "description": "Count" }) });
        state.apply(Event::TaskStarted { task_id: "a1".into(), tool_use_id: "t1".into(), description: "Count".into(), kind: "local_agent".into(), backgrounded: false });
        let tool_item = state.items.last().unwrap().id.clone();
        assert_eq!(state.apply(Event::SubagentStep { parent: "t1".into(), line: "→ Bash ls".into() }), Change::Item(tool_item));
        assert_eq!(state.task_for_tool("t1").unwrap().task_id, "a1");
        assert_eq!(state.background_running(), 0, "a subagent in the foreground isn't a background task");
        state.apply(Event::TaskStarted { task_id: "b1".into(), tool_use_id: "t2".into(), description: "sleep".into(), kind: "local_bash".into(), backgrounded: true });
        assert_eq!(state.background_running(), 1);
        state.apply(Event::TaskStatus { task_id: "b1".into(), status: "completed".into(), output_file: Some("/tmp/b1".into()) });
        assert_eq!(state.background_running(), 0);
        assert_eq!(state.tasks[1].output_file.as_deref(), Some("/tmp/b1"));

        let ask = state.control(Control::TaskOutput { task_id: "b1".into() }, serde_json::json!({ "subtype": "get_task_output" }));
        state.tasks_open = true;
        let id = wire(&ask)["request_id"].as_str().unwrap().to_string();
        assert_eq!(state.apply(Event::ControlResponse { request_id: id, error: None, response: serde_json::json!({ "output": "finished", "truncated": true }) }), Change::Full);
        assert_eq!(state.task_output, Some(("b1".into(), "…\nfinished".into())));
    }

    #[test]
    fn background_work_stops_showing_when_its_engine_ends() {
        let mut state = State::default();
        state.apply(Event::TaskStarted { task_id: "b1".into(), tool_use_id: "t1".into(), description: "cargo build".into(), kind: "local_bash".into(), backgrounded: true });
        state.apply(Event::TaskStarted { task_id: "b2".into(), tool_use_id: "t2".into(), description: "tests".into(), kind: "local_bash".into(), backgrounded: true });
        state.apply(Event::TaskStatus { task_id: "b2".into(), status: "completed".into(), output_file: None });
        assert_eq!(state.background_running(), 1);
        state.end_background_tasks();
        assert_eq!(state.background_running(), 0, "no notification will come for b1");
        assert_eq!(state.tasks[1].status, "completed", "a finished one keeps its status");
    }

    #[test]
    fn thinking_text_goes_to_its_thought() {
        let mut state = State::new();
        state.begin_turn("hi".into(), Vec::new(), None);
        assert_eq!(state.apply(Event::ThinkingText("lost".into())), Change::Nothing, "no thought open");
        state.apply(Event::Thinking);
        state.apply(Event::ThinkingText("Let me ".into()));
        state.apply(Event::ThinkingText("see.".into()));
        let id = state.items.last().unwrap().id.clone();
        assert_eq!(state.thought_texts[&id], "Let me see.");
    }

    #[test]
    fn bookmarks_follow_the_reply_text() {
        let mut state = State::new();
        state.apply(Event::Text("## Plan\nStep one".into()));
        let id = state.items[0].id.clone();
        assert!(!state.is_bookmarked(&id));
        state.bookmarks.insert(bookmark_key("## Plan\nStep one"));
        assert!(state.is_bookmarked(&id));
        assert_eq!(state.bookmarked(), [(id.clone(), "Plan".to_string())]);
        assert_eq!(bookmark_key(" same "), bookmark_key("same"), "stable and trimmed");
        assert!(state.show_item(&id));
    }

    #[test]
    fn spinner_verbs_append_or_replace() {
        let mut state = State::new();
        assert_eq!(state.spinner_verb(), "Working");
        state.ui.spinner_verbs = vec!["Brewing".into()];
        state.begin_turn("a".into(), Vec::new(), None);
        assert_eq!(state.spinner_verb(), "Brewing", "turn 1 of [Working, Brewing]");
        state.ui.spinner_replace = true;
        state.begin_turn("b".into(), Vec::new(), None);
        assert_eq!(state.spinner_verb(), "Brewing");
    }

    #[test]
    fn changed_files_compare_the_first_snapshot_with_now() {
        let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("claude_changes_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.rs"), dir.join("b.rs"));
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "same\n").unwrap();
        let mut state = State::new();
        state.begin_turn("first".into(), Vec::new(), Some(crate::checkpoint::Checkpoint::new(None)));
        state.record_file_for_active_turn(&a);
        state.record_file_for_active_turn(&b);
        std::fs::write(&a, "two\n").unwrap();
        state.begin_turn("second".into(), Vec::new(), Some(crate::checkpoint::Checkpoint::new(None)));
        state.record_file_for_active_turn(&a);
        std::fs::write(&a, "three\n").unwrap();
        let all = state.changed_files(None);
        assert_eq!(all.len(), 1, "b is unchanged");
        assert_eq!((all[0].1.as_str(), all[0].2.as_str()), ("one\n", "three\n"), "before the first turn, against now");
        let second = state.items[1].id.clone();
        let since = state.changed_files(Some(&second));
        assert_eq!(since[0].1, "two\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn antigravity_forks_and_rewinds_by_a_new_conversation_told_what_was_said() {
        let mut state = State::new();
        state.set_engine(EngineKind::Antigravity);
        state.session_id = Some("agy-1".into());
        state.begin_turn("Add a login page".into(), Vec::new(), None);
        state.apply(Event::Text("Added login.tsx.".into()));
        state.running = false;
        let reply = state.items.iter().find(|i| matches!(i.kind, ItemKind::Assistant { .. })).unwrap().id.clone();
        state.begin_turn("Now make it blue".into(), Vec::new(), None);
        state.apply(Event::Text("Done, it's blue.".into()));
        state.running = false;
        assert!(state.caps.rewind, "agy rewinds too");

        // Fork from the first reply: no uuid needed, a fresh conversation.
        let mut forked = state.fork_at(&reply).expect("agy forks");
        assert_eq!(forked.session_id, None);
        let first = forked.take_seeded("Use green".into());
        assert!(first.contains("User: Add a login page") && first.contains("Assistant: Added login.tsx.") && !first.contains("make it blue"), "{first}");
        assert!(first.ends_with("Use green"));
        assert_eq!(forked.take_seeded("again".into()), "again", "told once");

        // Rewind the conversation to that reply: the same, in this tab.
        let next = state.items.iter().find(|i| matches!(&i.kind, ItemKind::User { text, .. } if text == "Now make it blue")).unwrap().id.clone();
        state.rewind_turn(&next, RewindMode::ConversationOnly);
        assert_eq!(state.session_id, None, "agy starts a new conversation");
        let seeded = state.take_seeded("Use red".into());
        assert!(seeded.contains("Added login.tsx.") && !seeded.contains("it's blue"), "{seeded}");
    }

    #[test]
    fn a_title_is_asked_once_after_the_first_turn() {
        let mut state = State::new();
        state.begin_turn("Fix the flaky parser test".into(), Vec::new(), None);
        state.session_id = Some("s1".into());
        state.apply(Event::Result { is_error: false, text: "ok".into(), cost_usd: None, duration_ms: None, context_window: None });
        let ask = state.outbox.iter().find(|m| wire(m)["request"]["subtype"] == "generate_session_title").cloned().expect("a title request");
        assert_eq!(wire(&ask)["request"]["description"], "Fix the flaky parser test");
        assert_eq!(wire(&ask)["request"]["persist"], true);
        let id = wire(&ask)["request_id"].as_str().unwrap().to_string();
        state.apply(Event::ControlResponse { request_id: id, error: None, response: serde_json::json!({ "title": "Flaky parser test" }) });
        assert_eq!(state.conversation_title(), "Flaky parser test");
        state.outbox.clear();
        state.begin_turn("more".into(), Vec::new(), None);
        state.apply(Event::Result { is_error: false, text: "ok".into(), cost_usd: None, duration_ms: None, context_window: None });
        assert!(!state.outbox.iter().any(|m| wire(m)["request"]["subtype"] == "generate_session_title"), "once");
    }

    #[test]
    fn the_context_breakdown_is_asked_after_each_turn() {
        let mut state = State::new();
        state.session_id = Some("s1".into());
        for _ in 0..2 {
            state.outbox.clear();
            state.begin_turn("hi".into(), Vec::new(), None);
            state.apply(Event::Result { is_error: false, text: "ok".into(), cost_usd: None, duration_ms: None, context_window: None });
            assert!(state.outbox.iter().any(|m| wire(m)["request"]["subtype"] == "get_context_usage"));
        }
    }

    #[test]
    fn a_restored_turn_shows_once_claude_code_goes_on() {
        let mut state = State::new();
        state.awaiting_resume = true;
        state.apply(Event::Init { model: "m".into(), session_id: "s".into(), mcp_servers: Vec::new() });
        assert!(!state.running, "nothing to go on with yet");
        state.apply(Event::ToolUse { id: "t".into(), name: "Bash".into(), input: Value::Null });
        assert!(state.running && !state.awaiting_resume);
        state.workspace = Some("/w".into());
        assert_eq!(state.apply(Event::Cwd("/w/.claude/worktrees/x".into())), Change::Full);
        assert_eq!(state.session_cwd.as_deref(), Some("/w/.claude/worktrees/x"));
        assert_eq!(state.full_path("src/a.rs"), "/w/.claude/worktrees/x/src/a.rs", "relative paths are in the worktree");
        assert_eq!(state.full_path("/etc/hosts"), "/etc/hosts");
    }

    fn answer(state: &mut State, kind: Control, response: Value) -> Change {
        let msg = state.control(kind, serde_json::json!({}));
        let id = wire(&msg)["request_id"].as_str().unwrap().to_string();
        state.apply(Event::ControlResponse { request_id: id, error: None, response })
    }

    #[test]
    fn settings_screens_and_remote_control() {
        let mut state = State::new();
        state.settings_open = true;
        answer(&mut state, Control::Sandbox, serde_json::json!({ "supported": true, "mode": "regular", "excluded_commands": [] }));
        answer(&mut state, Control::Status, serde_json::json!({ "sections": [{ "title": "Session", "rows": [{ "label": "Version", "value": "2.1.310" }] }] }));
        answer(&mut state, Control::Initialize, serde_json::json!({ "fast_mode_state": "off", "fast_mode_disabled_reason": "extra_usage_disabled", "remote_control_available": true }));
        assert_eq!(state.sandbox.as_ref().unwrap().mode, "regular");
        assert_eq!(state.status_rows.as_ref().unwrap()[0].0, "Session");
        assert_eq!(state.fast_mode, Some(("off".into(), Some("extra_usage_disabled".into()))));
        assert!(state.remote_available);
        answer(&mut state, Control::Remote { enabled: true }, serde_json::json!({ "session_url": "https://claude.ai/code/s1" }));
        assert_eq!(state.remote_url.as_deref(), Some("https://claude.ai/code/s1"));
        answer(&mut state, Control::Remote { enabled: false }, Value::Null);
        assert!(state.remote_url.is_none());
        answer(&mut state, Control::Feedback, serde_json::json!({ "feedback_id": "f1" }));
        assert!(state.feedback_message.as_ref().is_some_and(|(m, err)| m.starts_with("Thanks") && !err));
    }

    #[test]
    fn extra_context_goes_with_the_next_message_once() {
        let mut state = State::new();
        state.extra_context.push(("terminal".into(), "$ cargo test\nok".into()));
        let text = state.take_extra_context();
        assert!(text.starts_with("<context source=\"terminal\">") && text.contains("cargo test"));
        assert!(state.take_extra_context().is_empty());
    }

    #[test]
    fn settings_problems_go_above_the_file_and_into_settings() {
        let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("claude_settings_check_{nanos}"));
        std::fs::create_dir_all(ws.join(".claude")).unwrap();
        let file = ws.join(".claude/settings.json");
        std::fs::write(&file, "{\n  \"permissions\": {\n    \"allow\": \"Read\"\n  }\n}").unwrap();
        let path = file.to_string_lossy().to_string();
        let mut state = State::new();
        state.workspace = Some(ws.to_string_lossy().to_string());
        let errors = serde_json::json!({ "errors": [{ "file": path, "path": "permissions.allow", "message": "Expected array, but received string" }] });
        answer(&mut state, Control::SettingsErrors { path: Some(path.clone()) }, errors.clone());
        let (method, params) = state.editor_requests.pop().expect("problems for the editor");
        assert_eq!(method, "editor/setProblems");
        assert_eq!(params["problems"][0]["line"], 2);
        assert_eq!(params["problems"][0]["message"], "permissions.allow: Expected array, but received string");
        answer(&mut state, Control::SettingsErrors { path: None }, errors);
        let report = state.settings_check.clone().unwrap();
        assert_eq!(report[0].2, ["permissions.allow: Expected array, but received string"]);
        std::fs::write(&file, "{ \"a\": 1, }").unwrap();
        answer(&mut state, Control::SettingsErrors { path: Some(path) }, serde_json::json!({ "errors": [] }));
        let (_, params) = state.editor_requests.pop().unwrap();
        assert!(params["problems"][0]["message"].as_str().unwrap().contains("trailing comma"), "{params}");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn a_teleported_tab_resumes_once_it_is_here() {
        let mut state = State::new();
        state.teleport_id = Some("session_1".into());
        state.apply(Event::Init { model: "m".into(), session_id: "s".into(), mcp_servers: Vec::new() });
        assert!(state.teleport_id.is_none());
    }

    #[test]
    fn long_output_is_truncated() {
        let long = "x".repeat(MAX_OUTPUT_CHARS + 10);
        assert!(truncate(&long).ends_with("(10 more characters)"));
    }

    #[test]
    fn a_dismissed_context_tip_returns_after_the_context_shrinks() {
        let mut state = State { context_window: Some(100), ..State::default() };
        state.apply(Event::ContextTokens(85));
        assert!(state.context_tip());
        state.context_tip_hidden = true;
        state.apply(Event::ContextTokens(90));
        assert!(!state.context_tip(), "stays dismissed while still full");
        state.apply(Event::ContextTokens(30));
        state.apply(Event::ContextTokens(81));
        assert!(state.context_tip(), "compacted, then full again");
    }

    #[test]
    fn the_context_tip_follows_settings() {
        let mut state = State { context_window: Some(100), context_tokens: 75, ..State::default() };
        assert!(!state.context_tip(), "below the default 80%");
        state.context_tip_at = Some(70);
        assert!(state.context_tip());
        state.context_tip_at = Some(0);
        assert!(!state.context_tip(), "turned off");
    }

    #[test]
    fn antigravity_uses_the_window_set_in_settings() {
        let mut state = State { context_tokens: 900_000, ..State::default() };
        state.set_engine(EngineKind::Antigravity);
        assert_eq!(state.context_used(), None, "agy doesn't report its window");
        state.antigravity_window = Some(1_000_000);
        assert_eq!(state.context_used(), Some(0.9));
        state.set_engine(EngineKind::Claude);
        assert_eq!(state.context_used(), None, "only Antigravity's tabs");
    }

    #[test]
    fn antigravity_offers_its_skills_on_slash() {
        let mut state = State {
            commands: vec![SlashCommand { name: "compact".into(), description: "Claude's.".into(), argument_hint: String::new() }],
            ..State::default()
        };
        state.set_engine(EngineKind::Antigravity);
        state.agy_skills = vec![antigravity::skills::Skill {
            name: "deploy".into(),
            description: "Ship it.".into(),
            scope: antigravity::skills::Scope::Workspace,
            plugin: None,
            path: "/ws/.agents/skills/deploy/SKILL.md".into(),
        }];
        let names: Vec<String> = state.slash_menu().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["deploy"], "agy's skills, not Claude Code's commands");
        assert_eq!(
            state.engine_prompt("/deploy to staging\nnow"),
            "Use the `deploy` skill (/ws/.agents/skills/deploy/SKILL.md).\n\nto staging\nnow"
        );
        assert_eq!(state.engine_prompt("/deploy"), "Use the `deploy` skill (/ws/.agents/skills/deploy/SKILL.md).");
        assert_eq!(state.engine_prompt("/unknown x"), "/unknown x", "not a skill: sent as typed");
        state.set_engine(EngineKind::Claude);
        assert_eq!(state.slash_menu()[0].name, "compact");
        assert_eq!(state.engine_prompt("/deploy"), "/deploy", "Claude Code runs its own");
    }

    #[test]
    fn a_limit_resets_when_the_engine_said() {
        let mut s = State::default();
        let now = 1_800_000_000;
        assert_eq!(s.limit_reset(now), (now + 3600, false), "unknown: in an hour");
        s.five_hour_resets_at = Some(now + 600);
        s.weekly_resets_at = Some(now + 90_000);
        assert_eq!(s.limit_reset(now), (now + 600, true));
        s.quota.weekly.used_pct = Some(100);
        assert_eq!(s.limit_reset(now), (now + 90_000, true), "a spent week waits for the week");
        s.weekly_resets_at = Some((now + 90_000) * 1000);
        assert_eq!(s.limit_reset(now), (now + 90_000, true), "milliseconds too");
        s.weekly_resets_at = None;
        s.five_hour_resets_at = Some(now - 5);
        assert!(!s.limit_reset(now).1, "a time gone by is no answer");
    }

    #[test]
    fn send_now_drains_the_queue_from_the_panel() {
        let mut s = State::default();
        s.caps.queue = true;
        s.queued.push(Queued { uuid: "q".into(), text: "next".into(), images: Vec::new() });
        assert!(!s.has_local_queue(), "Claude Code holds it");
        s.drain_queue = true;
        assert!(s.has_local_queue());
    }

    #[test]
    fn a_rate_limit_moves_the_conversation_once() {
        let mut s = State::new();
        s.set_engine(EngineKind::Claude);
        s.begin_turn("Fix the bug".into(), Vec::new(), None);
        s.push(ItemKind::Assistant { text: "Looking…".into(), streaming: false });
        assert_eq!(s.failover_for("HTTP 429 Too Many Requests"), None, "no failover engine set");
        s.failover_engine = Some(EngineKind::Codex);
        assert_eq!(s.failover_for("SyntaxError"), None, "not a limit");
        assert_eq!(s.failover_for("You've hit your limit · resets 5pm"), Some(EngineKind::Codex));
        let again = s.fail_over(EngineKind::Codex);
        assert_eq!(again.as_deref(), Some("Fix the bug"));
        assert_eq!(s.engine, EngineKind::Codex);
        assert!(s.session_id.is_none());
        assert_eq!(s.failover_for("429"), None, "once per message, and Codex is the failover itself");
        s.failover_engine = Some(EngineKind::Api);
        assert_eq!(s.failover_for("429"), None, "once per message");
        s.begin_turn("Next".into(), Vec::new(), None);
        assert_eq!(s.failover_for("429"), Some(EngineKind::Api), "a new message may move again");
    }

    #[test]
    fn engines_without_a_queue_keep_messages_here() {
        let mut s = State::new();
        s.set_engine(EngineKind::Codex);
        assert!(!s.caps.queue);
        s.running = true;
        s.queued.push(Queued { uuid: "q".into(), text: "next".into(), images: Vec::new() });
        assert!(!s.has_local_queue(), "not while the turn runs");
        s.running = false;
        assert!(s.has_local_queue());
        s.set_engine(EngineKind::Claude);
        assert!(!s.has_local_queue(), "Claude Code holds its own queue");
    }

    #[test]
    fn other_engines_fork_into_a_conversation_told_what_was_said() {
        let mut s = State::new();
        s.set_engine(EngineKind::Codex);
        s.session_id = Some("thread-1".into());
        s.begin_turn("Add a test".into(), Vec::new(), None);
        s.push(ItemKind::Assistant { text: "Added it.".into(), streaming: false });
        let f = s.fork();
        assert_eq!(f.engine, EngineKind::Codex);
        assert!(f.session_id.is_none() && !f.fork_next, "a new Codex thread");
        assert!(f.seed_context.as_deref().is_some_and(|c| c.contains("Add a test") && c.contains("Added it.")));
        assert_eq!(f.items.len(), s.items.len(), "the chat shows what came before");
    }
}
