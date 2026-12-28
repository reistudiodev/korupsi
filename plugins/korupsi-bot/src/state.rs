//! Panel state and pure event reducer for Korupsi Bot.
//!
//! All mutations to bot transcripts, streaming buffers, unread counts, and
//! pending approvals live here so state transitions are deterministic and
//! thoroughly unit-testable without spawning external CLIs.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_runtime::event::{ask_questions, ASK_TOOL};
use agent_runtime::{Capabilities, Event, RuntimeKind, Todo};
use serde_json::Value;

use crate::harness::broker::{self, ApprovalSource, PendingApproval, PolicyDecision};
use crate::harness::delegation::DelegationTracker;
use crate::store::playbook::Playbook;
use crate::store::roster::{self, BotConfig, RoutineSpec};
use crate::store::skills::{self, Skill};
use crate::store::threads;
use crate::store::transcript::{self, DelegationStatus, EntryKind, TranscriptEntry};
use crate::store::{now_secs, GlobalConfig, Store};

static ENTRY_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_id(prefix: &str) -> String {
    format!("{prefix}-{}-{}", now_secs(), ENTRY_SEQ.fetch_add(1, Ordering::Relaxed))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Roster,
    Chat { bot_id: String },
    Profile { bot_id: String },
    NewBot,
    Skills,
    PlaybookImport,
    Settings,
    /// Every bot's automations and their runs.
    Automations,
    /// The editor of one automation; `routine_id` `None` makes a new one.
    EditRoutine { bot_id: String, routine_id: Option<String> },
    /// The conversation one run worked in, out of the bot's chat.
    Run { bot_id: String, run_id: String },
    /// External MCP server registry.
    McpServers,
    /// All threads, thread folders & full-text message search.
    Threads { bot_id: Option<String> },
    /// Ready-made bot templates, Nib + Vera pair, & new-bot defaults.
    Templates,
    /// Department management screen.
    Department { name: String },
    /// Multi-bot Groups / Rooms screen.
    Rooms { room_id: Option<String> },
    /// Unified Inbox, Usage Caps & Insights, Vault, Doctor/Sentinel (`Screen::Insights`).
    Insights,
    /// What the bots finished, what only the person can do, time saved.
    Today,
    /// The team map: departments, their bots, and who hands work to whom
    /// (the Slint host draws it natively from `_bot_host`).
    TeamMap,
}

/// One "who hands work to whom" line of the team map: the latest delegation
/// from one bot to another.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamEdge {
    pub from: String,
    pub to: String,
    /// `running`, `queued` (waiting for approval) or `connected` (done).
    pub state: &'static str,
    pub reason: String,
    pub at: u64,
}

/// Maximum number of concurrent live thread lanes allowed per bot.
pub const MAX_LIVE_THREADS_PER_BOT: usize = 3;

/// A run of an automation working in a conversation of its own: its key in
/// `live` and in the harness's engines is `run:<run id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLane {
    pub bot_id: String,
    pub run_id: String,
    pub routine_id: String,
    pub routine_name: String,
}

/// A concurrent non-open thread working in parallel (`thr:<bot_id>:<thread_id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadLane {
    pub bot_id: String,
    pub thread_id: String,
    pub engine_override: Option<RuntimeKind>,
    pub model_override: Option<String>,
    pub cwd: Option<String>,
}

/// Claude Code's models until it has listed its own (as makelar-code's).
const CLAUDE_MODELS: &[(&str, &str)] = &[
    ("claude-fable-5-1", "Fable 5.1"),
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];

const CODEX_MODELS: &[(&str, &str)] = &[
    ("gpt-5.3-codex", "GPT-5.3 Codex"),
    ("gpt-5.2-codex", "GPT-5.2 Codex"),
    ("o4-mini", "o4-mini"),
    ("o3", "o3"),
];

const GROK_MODELS: &[(&str, &str)] = &[
    ("grok-4", "Grok 4"),
    ("grok-3", "Grok 3"),
    ("grok-3-mini", "Grok 3 Mini"),
];

fn owned(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(v, l)| ((*v).to_string(), (*l).to_string())).collect()
}

/// The key of run `run_id`'s conversation.
pub fn run_lane_key(run_id: &str) -> String {
    format!("run:{run_id}")
}

pub fn is_run_key(key: &str) -> bool {
    key.starts_with("run:")
}

pub fn thread_lane_key(bot_id: &str, thread_id: &str) -> String {
    format!("thr:{bot_id}:{thread_id}")
}

/// Maximum cumulative attachment size per workspace (512 MiB).
pub const MAX_ATTACHMENTS_BYTES: u64 = 512 * 1024 * 1024;

/// Live runtime state for one bot in memory.
#[derive(Debug, Default)]
pub struct BotLive {
    pub transcript: Vec<TranscriptEntry>,
    pub busy: bool,
    pub activity_label: String,
    pub streaming_assistant_id: Option<String>,
    pub streaming_thinking_id: Option<String>,
    pub active_generation: u64,
    pub caps: Capabilities,
    pub attached_images: Vec<String>,
    pub attached_files: Vec<String>,
    pub queued_prompts: Vec<String>,
    pub turn_checkpoint: Option<agent_backends::checkpoint::Checkpoint>,
    pub run_steps: Vec<String>,
    /// This turn's AI steps and tool uses with tokens, cost and time ("Steps of this run").
    pub trace: crate::runtime::trace::RunTrace,
    /// What attached videos, audio and maps were read as (notes for the
    /// next message; their frames go into `attached_images`).
    pub attached_notes: Vec<String>,
    /// The person's likely next message, offered above the composer.
    pub suggested_reply: Option<String>,
    /// The page (a `show_html` card: entry id, title) the person has open
    /// while typing, so "this" can mean it.
    pub open_page: Option<(String, String)>,
    /// Counts the person's turns, so a late watcher knows its turn is gone.
    pub turn_seq: u64,
    /// The AI sent something this turn (text, thinking, a tool call, a question).
    pub ai_answered: bool,
    /// The first-reply rescue notice up in this turn (its entry id).
    pub rescue_entry: Option<String>,
    /// The person asked for something whose "done" hasn't been sent: held while
    /// the bot waits on teammates or a queued message continues it.
    pub done_owed: bool,
    pub last_usage: Option<transcript::TurnUsageSummary>,
    pub status_banner: Option<(String, bool)>,
    pub context_tokens: u64,
    pub todos: Vec<Todo>,
    /// Ring buffer of recent engine events for the Live Inspector (capped at 80).
    pub inspector_events: std::collections::VecDeque<String>,
    /// Whether the optional embedded Live Browser Preview panel is open in chat.
    pub browser_preview_open: bool,
    /// Whether the embedded Browser Panel is expanded to fullscreen inside the plugin.
    pub browser_fullscreen: bool,
    /// Latest captured live-preview frame for this bot's active browser tab.
    pub browser_preview_frame: Option<crate::browser::session::BrowserPreviewFrame>,
    /// True while the user clicked "Take Control" on the browser preview panel.
    pub browser_control_held: bool,
    /// The browser is popped out into its own window (the panel is closed
    /// meanwhile; one live view at a time).
    pub browser_popped_out: bool,
    /// Reopen the panel when the window closes (it was open at pop-out, or
    /// the person asked to bring the browser back).
    pub browser_back_to_panel: bool,
}

/// A template just exported (Import & Share Templates): what it holds, and
/// where it was published.
#[derive(Debug, Clone)]
pub struct ShareCard {
    pub label: String,
    pub slug: String,
    pub report: crate::store::playbook::ExportReport,
    /// The exported `bot.md` / `team.md`, read back.
    pub playbook: Option<crate::store::playbook::Playbook>,
    pub skills: usize,
    pub publishing: bool,
    pub published: Option<crate::harness::publish_template::Published>,
    pub publish_error: Option<String>,
}

impl ShareCard {
    pub fn new(label: &str, report: crate::store::playbook::ExportReport) -> Self {
        let dir = &report.folder_path;
        let main = ["bot.md", "team.md"].iter().map(|f| dir.join(f)).find(|p| p.is_file());
        let playbook = main.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| crate::store::playbook::parse_team_md(&t).ok());
        let skills = std::fs::read_dir(dir.join("skills")).map(|r| r.flatten().filter(|e| e.path().is_dir()).count()).unwrap_or(0);
        let slug = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| crate::store::sanitize_slug(label));
        Self { label: label.to_string(), slug, report, playbook, skills, publishing: false, published: None, publish_error: None }
    }
}

/// Result of applying an engine [`Event`] so the harness knows whether to
/// auto-answer a permission request or notify a waiting delegation caller.
#[derive(Debug, Default)]
pub struct ApplyOutcome {
    pub auto_allow_request: Option<(String, Value)>,
    pub finished_reply: Option<Result<String, String>>,
    pub next_queued_prompt: Option<String>,
    pub needs_full_render: bool,
    /// What the finished turn cost, when the engine said.
    pub cost_usd: Option<f64>,
    /// A run's card was added or settled: its run is waiting, or working again.
    pub approvals_changed: bool,
}

pub struct AppState {
    pub store: Store,
    pub config: GlobalConfig,
    pub screen: Screen,
    pub roster_search: String,
    pub bots: Vec<BotConfig>,
    pub skills: Vec<Skill>,
    pub skill_drafts: Vec<Skill>,
    pub mcp_servers: Vec<crate::store::mcp_servers::ExternalMcpServer>,
    pub live: HashMap<String, BotLive>,
    pub pending_approvals: Vec<PendingApproval>,
    pub delegations: DelegationTracker,
    pub expanded_tools: HashSet<String>,
    pub playbook_preview: Option<Playbook>,
    pub playbook_draft_text: String,
    pub status_toast: Option<(String, bool)>,
    /// A shared browser profile waiting on "Delete" being confirmed (its id).
    pub confirm_profile_delete: Option<String>,
    pub host_chat_log_ready: bool,
    pub chat_log_path: Option<String>,
    /// Tracks which `editor/chooseFiles` tag is in flight (`image:<bot>`, `cwd:<bot>`, `playbook`, `skill`).
    pub pending_file_picker: Option<String>,
    /// A checked backup waiting for "Replace with This Backup" (Insights).
    pub pending_restore: Option<(std::path::PathBuf, crate::store::backup::BackupManifest)>,
    /// The last Sentinel scan of the bots' conversations: when, and what it found.
    pub sentinel_issues: Option<(u64, Vec<crate::store::sentinel::Issue>)>,
    /// Today shows the last 7 days instead of today.
    pub today_range_week: bool,
    /// Setup suggestions written for a bot: for which name, and the jobs.
    pub setup_suggestions: HashMap<String, (String, Vec<String>)>,
    /// Bots whose setup suggestions are being written.
    pub setup_suggesting: HashSet<String>,
    /// Data table cards: the person's search and whether long cells wrap, by entry id.
    pub table_views: HashMap<String, (String, bool)>,
    /// The card shown after a bot or department was exported as a template.
    pub share_card: Option<ShareCard>,
    /// Settings → CLI Engines: versions found by the last check.
    pub cli_rows: Vec<crate::harness::cli_updates::CliRow>,
    /// A version check is running.
    pub cli_checking: bool,
    /// The CLI being updated now.
    pub cli_updating: Option<String>,
    /// Confirmation guard for destructive bot delete (`Some(bot_id)`).
    pub confirm_delete_bot: Option<String>,
    /// Cached draft values when creating a new bot or skill.
    pub new_bot_role_cos: bool,
    /// The Profile's open file tab: "soul", "memory" or "team".
    pub profile_doc_tab: String,
    /// Which collapsible accordion sections are currently expanded on `Screen::Profile`.
    pub profile_open_sections: HashSet<String>,
    /// When true, opening one Profile accordion section closes all others.
    pub profile_solo_mode: bool,
    /// Search/filter query on `Screen::Profile`.
    pub profile_search: String,
    /// The Profile's Library filter.
    pub library_search: String,
    /// The Profile's Skills filter.
    pub skill_filter: String,
    /// Snapshot of `(bot_id, MEMORY.md)` when Profile opened, so saving never clobbers concurrent bot writes.
    pub profile_memory_snapshot: Option<(String, String)>,
    pub new_bot_engine: RuntimeKind,
    pub playbook_engine: RuntimeKind,
    /// Inline skill editor open for this skill ID on `Screen::Skills`.
    pub editing_skill_id: Option<String>,
    /// Fast cached availability of local BYOA CLIs `(kind, ready, detail)`.
    pub engine_status: Vec<(RuntimeKind, bool, String)>,
    /// True when the host draws its own 3-pane Agent workspace chrome (`hostChrome: 1`).
    pub host_chrome: bool,
    /// Most recently viewed bot ID so the 3-pane inspector retains context while viewing Skills/Settings.
    pub last_bot_id: Option<String>,
    /// Runs working now, by their conversation's key (`run:<id>`).
    pub run_lanes: HashMap<String, RunLane>,
    /// Concurrent background threads working now (`thr:<bot_id>:<thread_id>`).
    pub thread_lanes: HashMap<String, ThreadLane>,
    /// The automation editor's "When" choice: `days`, `interval`, `once`, `webhook` or `manual`.
    pub routine_form_when: String,
    /// Runs that failed or were missed and that the person hasn't seen.
    pub automation_problems: usize,
    /// Calendar horizon on the Automations page: `1` (24h), `3` (3 days), or `7` (week).
    pub automations_window_days: u8,
    /// Optional bot ID filter on the Automations page (`None` shows every bot).
    pub automations_bot_filter: Option<String>,
    /// One-time plaintext webhook URL/Bearer shown right after creating or rotating a webhook.
    pub last_webhook_secret_banner: Option<String>,
    /// Query on the `Threads` & full-text search screen.
    pub threads_search_query: String,
    /// Thread currently being renamed inline `(bot_id, thread_id)`.
    pub renaming_thread: Option<(String, String)>,
    /// Preset ID currently open as an editable review draft on `Screen::Templates`.
    pub selected_preset_id: Option<String>,
    /// Multi-bot Groups / Rooms persisted in `<store>/rooms/`.
    pub rooms: Vec<crate::store::rooms::Room>,
    /// True when the "New Group" creation form is open on `Screen::Rooms`.
    pub creating_room: bool,
    /// Unified Inbox tab: `needs_you`, `fyi`, or `done`.
    pub inbox_tab: String,
    /// Open `request_credential` cards waiting for the person.
    pub credential_requests: Vec<crate::store::vault::CredentialRequest>,
    /// Current Mobile Companion 6-digit pairing code (shown on Insights).
    pub phone_pairing_code: Option<String>,
    pub phone_pairing_uri: Option<String>,
    /// The models each engine offers, as `(--model value, name)`, from the
    /// CLI itself (Claude Code's `initialize`, `agy models`, an ACP preset's
    /// discovery); an engine missing here uses its built-in list.
    pub engine_models: HashMap<RuntimeKind, Vec<(String, String)>>,
    /// What Claude Code's "default" resolves to (`claude-opus-5-5`).
    pub claude_default_model: Option<String>,
    /// The ACP preset the `Acp` models in `engine_models` came from.
    pub acp_models_preset: Option<String>,
    /// The Profile shows a free model ID field ("Custom ID…" picked) for this bot.
    pub profile_custom_model: Option<String>,
}

impl AppState {
    pub fn new(store: Store) -> Self {
        let _ = store.init();
        let config = store.load_config();
        let default_engine = config.default_engine;
        let mut state = Self {
            store,
            config,
            screen: Screen::Roster,
            roster_search: String::new(),
            bots: Vec::new(),
            skills: Vec::new(),
            skill_drafts: Vec::new(),
            mcp_servers: Vec::new(),
            live: HashMap::new(),
            pending_approvals: Vec::new(),
            delegations: DelegationTracker::default(),
            expanded_tools: HashSet::new(),
            playbook_preview: None,
            playbook_draft_text: String::new(),
            status_toast: None,
            confirm_profile_delete: None,
            host_chat_log_ready: false,
            chat_log_path: None,
            pending_file_picker: None,
            pending_restore: None,
            sentinel_issues: None,
            cli_rows: Vec::new(),
            share_card: None,
            table_views: HashMap::new(),
            setup_suggestions: HashMap::new(),
            today_range_week: false,
            setup_suggesting: HashSet::new(),
            cli_checking: false,
            cli_updating: None,
            confirm_delete_bot: None,
            new_bot_role_cos: false,
            profile_doc_tab: "memory".into(),
            profile_open_sections: HashSet::from(["identity".to_string()]),
            profile_solo_mode: false,
            profile_search: String::new(),
            library_search: String::new(),
            skill_filter: String::new(),
            profile_memory_snapshot: None,
            new_bot_engine: default_engine,
            playbook_engine: default_engine,
            editing_skill_id: None,
            engine_status: Vec::new(),
            host_chrome: false,
            last_bot_id: None,
            run_lanes: HashMap::new(),
            thread_lanes: HashMap::new(),
            routine_form_when: "days".into(),
            automation_problems: 0,
            automations_window_days: 7,
            automations_bot_filter: None,
            last_webhook_secret_banner: None,
            threads_search_query: String::new(),
            renaming_thread: None,
            selected_preset_id: None,
            rooms: Vec::new(),
            creating_room: false,
            inbox_tab: "needs_you".into(),
            credential_requests: Vec::new(),
            phone_pairing_code: None,
            phone_pairing_uri: None,
            engine_models: HashMap::new(),
            claude_default_model: None,
            acp_models_preset: None,
            profile_custom_model: None,
        };
        state.reload_from_disk();
        state
    }

    pub fn reload_from_disk(&mut self) {
        self.config = self.store.load_config();
        self.bots = roster::load_bots(&self.store);
        self.skills = skills::list_library(&self.store);
        self.skill_drafts = skills::list_review_drafts(&self.store);
        self.mcp_servers = crate::store::mcp_servers::load_servers(&self.store);
        self.rooms = crate::store::rooms::load_rooms(&self.store);
        for bot in &self.bots {
            let entry = self.live.entry(bot.id.clone()).or_insert_with(|| BotLive {
                transcript: transcript::load_transcript(&self.store, &bot.id),
                caps: bot.engine.caps(),
                ..BotLive::default()
            });
            entry.caps = bot.engine.caps();
        }
    }

    /// Scans the bots' conversations for grouped failures (Insights → Doctor).
    pub fn run_sentinel(&mut self) {
        let bots: Vec<(String, String)> = self.bots.iter().map(|b| (b.id.clone(), b.name.clone())).collect();
        let now = now_secs();
        self.sentinel_issues = Some((now, crate::store::sentinel::scan(&self.store, &bots, now)));
    }

    pub fn bot(&self, bot_id: &str) -> Option<&BotConfig> {
        self.bots.iter().find(|b| b.id == bot_id)
    }

    /// The folder a bot works in: its own (or its open thread's) folder when
    /// set, otherwise its private folder in the shared store. Never the
    /// host window's project, so a bot behaves the same in every window.
    pub fn bot_cwd(&self, bot_id: &str) -> String {
        self.bot(bot_id)
            .and_then(|b| b.cwd.clone())
            .filter(|c| !c.trim().is_empty())
            .unwrap_or_else(|| self.store.bot_dir(bot_id).to_string_lossy().into_owned())
    }

    pub fn bot_mut(&mut self, bot_id: &str) -> Option<&mut BotConfig> {
        self.bots.iter_mut().find(|b| b.id == bot_id)
    }

    /// The models `bot`'s engine offers, "default" first, as `(--model
    /// value, name)`; `None` for an engine without a list (its model is
    /// typed). ACP's come from "Discover Models" for the bot's own preset.
    pub fn model_options(&self, bot: &BotConfig) -> Option<Vec<(String, String)>> {
        let found = self.engine_models.get(&bot.engine).filter(|m| !m.is_empty());
        let listed: Vec<(String, String)> = match bot.engine {
            RuntimeKind::Claude => found.cloned().unwrap_or_else(|| owned(CLAUDE_MODELS)),
            RuntimeKind::Antigravity => found.cloned().unwrap_or_else(|| owned(agent_runtime::antigravity::models())),
            RuntimeKind::Codex => found.cloned().unwrap_or_else(|| owned(CODEX_MODELS)),
            RuntimeKind::Grok => found.cloned().unwrap_or_else(|| owned(GROK_MODELS)),
            RuntimeKind::Acp => {
                let preset = bot.acp_preset.as_deref().unwrap_or("opencode");
                found.filter(|_| self.acp_models_preset.as_deref() == Some(preset))?.clone()
            }
            RuntimeKind::Api => {
                if let Some(live) = found {
                    live.clone()
                } else {
                    let pid = bot.api_provider.as_deref().unwrap_or("ollama");
                    let preset = agent_runtime::openai_compat::find_api_provider(pid)?;
                    vec![(preset.default_model.to_string(), format!("{} (provider default)", preset.default_model))]
                }
            }
            RuntimeKind::Custom => return None,
        };
        let default_id = match bot.engine {
            RuntimeKind::Claude => self.claude_default_model.clone(),
            RuntimeKind::Antigravity => Some(agent_runtime::antigravity::DEFAULT_MODEL.to_string()),
            RuntimeKind::Codex => Some(CODEX_MODELS[0].0.to_string()),
            RuntimeKind::Grok => Some(GROK_MODELS[0].0.to_string()),
            RuntimeKind::Api => {
                let pid = bot.api_provider.as_deref().unwrap_or("ollama");
                agent_runtime::openai_compat::find_api_provider(pid).map(|p| p.default_model.to_string())
            }
            _ => None,
        };
        let default_label = match default_id {
            Some(id) => {
                let name = listed.iter().find(|(v, _)| *v == id).map_or(id.as_str(), |(_, l)| l.as_str());
                format!("Default ({name})")
            }
            None => "Default".to_string(),
        };
        let mut out = vec![("default".to_string(), default_label)];
        out.extend(listed.into_iter().filter(|(v, _)| v != "default"));
        Some(out)
    }

    /// Why `bot_id` can't take a new turn now: it, its department, or every bot is paused.
    pub fn paused_reason(&self, bot_id: &str) -> Option<String> {
        let bot = self.bot(bot_id);
        let name = bot.map_or(bot_id, |b| b.name.as_str());
        if self.config.all_paused {
            Some(format!("Every bot is paused, so {name} didn't start. Choose Resume Every Bot from a bot's menu."))
        } else if bot.is_some_and(|b| b.paused) {
            Some(format!("{name} is paused. Choose Resume Bot from its menu to send work again."))
        } else if let Some(dept) = bot.map(|b| b.department.as_str()) {
            let roster_meta = roster::load_roster(&self.store);
            if roster_meta.paused_departments.iter().any(|d| d.eq_ignore_ascii_case(dept)) {
                Some(format!("Department '{dept}' is paused, so {name} didn't start. Resume the department first."))
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Changes `bot_id` with `f` and saves it; false when there's no such bot.
    pub fn update_bot(&mut self, bot_id: &str, f: impl FnOnce(&mut BotConfig)) -> bool {
        let store = self.store.clone();
        let Some(bot) = self.bot_mut(bot_id) else { return false };
        f(bot);
        let clone = bot.clone();
        if let Err(e) = roster::save_bot(&store, &clone) {
            self.status_toast = Some((e, true));
        }
        true
    }

    /// Toggles `bot_id` as Chief of Staff for its department (:
    /// each department can have at most one Chief of Staff). Any previous Chief in the
    /// same department becomes a member, and `dept` is removed from other Chiefs' `also_in_charge_of`.
    pub fn toggle_chief(&mut self, bot_id: &str) {
        let Some((was_chief, dept)) = self.bot(bot_id).map(|b| (b.role == roster::BotRole::ChiefOfStaff, b.department.clone())) else {
            return;
        };
        if !was_chief {
            let same_dept_chiefs: Vec<String> = self
                .bots
                .iter()
                .filter(|b| b.id != bot_id && b.role == roster::BotRole::ChiefOfStaff && b.department.eq_ignore_ascii_case(&dept))
                .map(|b| b.id.clone())
                .collect();
            for id in same_dept_chiefs {
                self.update_bot(&id, |b| {
                    b.role = roster::BotRole::Member;
                    b.also_in_charge_of.clear();
                    b.manages_all_departments = false;
                });
            }
            let other_chiefs: Vec<String> = self
                .bots
                .iter()
                .filter(|b| b.id != bot_id && b.role == roster::BotRole::ChiefOfStaff)
                .map(|b| b.id.clone())
                .collect();
            for id in other_chiefs {
                self.update_bot(&id, |b| {
                    b.also_in_charge_of.retain(|d| !d.eq_ignore_ascii_case(&dept));
                });
            }
        }
        self.update_bot(bot_id, |b| {
            if was_chief {
                b.role = roster::BotRole::Member;
                b.also_in_charge_of.clear();
                b.manages_all_departments = false;
            } else {
                b.role = roster::BotRole::ChiefOfStaff;
            }
        });
    }

    /// The departments bots are in, and the roster's own list, A–Z.
    /// The latest delegation between each pair of bots in the last 30 days,
    /// newest first: running and queued ones first.
    pub fn team_edges(&self) -> Vec<TeamEdge> {
        let since = now_secs().saturating_sub(30 * 86_400);
        let mut latest: HashMap<(String, String), TeamEdge> = HashMap::new();
        for bot in self.bots.iter().filter(|b| !b.archived) {
            let Some(live) = self.live.get(&bot.id) else { continue };
            for e in live.transcript.iter().filter(|e| e.kind == EntryKind::Delegation && e.timestamp_secs >= since) {
                let Some(to) = e.delegation_bot_id.clone() else { continue };
                let state = match e.delegation_status {
                    Some(transcript::DelegationStatus::Running) => "running",
                    Some(transcript::DelegationStatus::PendingApproval) => "queued",
                    _ => "connected",
                };
                let edge = TeamEdge { from: bot.id.clone(), to: to.clone(), state, reason: preview_line(&e.text), at: e.timestamp_secs };
                let key = (bot.id.clone(), to);
                if latest.get(&key).is_none_or(|old| old.at <= edge.at) {
                    latest.insert(key, edge);
                }
            }
        }
        let rank = |s: &str| match s {
            "running" => 0,
            "queued" => 1,
            _ => 2,
        };
        let mut out: Vec<TeamEdge> = latest.into_values().collect();
        out.sort_by(|a, b| rank(a.state).cmp(&rank(b.state)).then(b.at.cmp(&a.at)));
        out
    }

    /// The first-reply rescue: when
    /// the person's turn `seq` on `key` is still running and its AI has sent
    /// nothing at all, one notice offering another AI or a look at the AI's
    /// setup. True when it was posted.
    pub fn post_first_reply_rescue(&mut self, key: &str, seq: u64) -> bool {
        let owner = self.lane_owner(key);
        let Some(bot) = self.bot(&owner) else { return false };
        let (name, ai) = (bot.name.clone(), crate::harness::bot_engine_label(bot));
        let ai = ai.split(" · ").next().unwrap_or(&ai).to_string();
        let Some(live) = self.live.get_mut(key) else { return false };
        if !live.busy || live.turn_seq != seq || live.ai_answered || live.rescue_entry.is_some() {
            return false;
        }
        let id = next_id("rescue");
        let mut entry = TranscriptEntry::notice(id.clone(), format!("{name} hasn't heard back from {ai} yet."), false);
        entry.rescue = Some(transcript::RescueMark { ai, over: false });
        // Not saved while it waits: once the AI answers it goes away.
        live.transcript.push(entry);
        live.rescue_entry = Some(id);
        true
    }

    /// The AI answered: a waiting rescue notice has nothing left to ask.
    fn settle_rescue(&mut self, key: &str) {
        let Some(live) = self.live.get_mut(key) else { return };
        live.ai_answered = true;
        if let Some(id) = live.rescue_entry.take() {
            live.transcript.retain(|e| e.id != id);
        }
    }

    /// The turn ended without a word from its AI: the notice stays, as history.
    fn end_rescue(&mut self, key: &str, bot_name: &str) {
        let path = self.lane_path(key);
        let Some(live) = self.live.get_mut(key) else { return };
        let Some(id) = live.rescue_entry.take() else { return };
        if let Some(e) = live.transcript.iter_mut().find(|e| e.id == id) {
            if let Some(mark) = e.rescue.as_mut() {
                mark.over = true;
                e.text = format!("{bot_name} didn't hear back from {}.", mark.ai);
            }
            e.done = true;
            let _ = transcript::append_to(&path, e);
        }
    }

    /// Done notice: whether the end of this
    /// turn on `key` is the end of the job the person asked for. Not while
    /// the bot waits on teammates it handed work to, nor when the person's
    /// queued message continues it; the job's real end tells instead.
    pub fn take_done_notice(&mut self, key: &str, queued_next: bool) -> bool {
        if key.contains(':') && !key.starts_with("thr:") {
            return false;
        }
        let owner = self.lane_owner(key);
        let owed = self.live.get(key).is_some_and(|l| l.done_owed);
        if !owed || queued_next {
            return false;
        }
        let ledger = crate::runtime::load_ledger(&self.store);
        let waits_on_team = ledger.assignments.iter().any(|a| {
            a.caller_bot_id.as_deref() == Some(owner.as_str())
                && a.reply_mode == crate::runtime::ReplyMode::Resume
                && !a.status.is_terminal()
        });
        if waits_on_team {
            return false;
        }
        if let Some(l) = self.live.get_mut(key) {
            l.done_owed = false;
        }
        true
    }

    pub fn departments(&self) -> Vec<String> {
        let mut all: Vec<String> = roster::load_roster(&self.store).departments;
        all.extend(self.bots.iter().filter(|b| !b.archived).map(|b| b.department.clone()));
        all.retain(|d| !d.trim().is_empty());
        all.sort_by_key(|d| d.to_lowercase());
        all.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        all
    }

    /// Clears every bot's unread count.
    pub fn mark_all_read(&mut self) {
        let ids: Vec<String> = self.bots.iter().filter(|b| b.unread > 0).map(|b| b.id.clone()).collect();
        for id in ids {
            self.update_bot(&id, |b| b.unread = 0);
        }
    }

    pub fn active_chat_bot_id(&self) -> Option<&str> {
        match &self.screen {
            Screen::Chat { bot_id } => Some(bot_id.as_str()),
            _ => None,
        }
    }

    pub fn open_chat(&mut self, bot_id: &str) {
        if let Some(bot) = self.bot_mut(bot_id) {
            if bot.unread > 0 {
                bot.unread = 0;
                let clone = bot.clone();
                let _ = roster::save_bot(&self.store, &clone);
            }
        }
        if !self.live.contains_key(bot_id) {
            let caps = self.bot(bot_id).map(|b| b.engine.caps()).unwrap_or_default();
            let tx = transcript::load_transcript(&self.store, bot_id);
            self.live.insert(bot_id.to_string(), BotLive { transcript: tx, caps, ..BotLive::default() });
        }
        self.last_bot_id = Some(bot_id.to_string());
        self.screen = Screen::Chat { bot_id: bot_id.to_string() };
        self.status_toast = None;
    }

    /// Best bot to open by default in 3-pane Agent mode: last active, else
    /// Chief of Staff, else first pinned, else first non-archived bot.
    pub fn primary_bot_id(&self) -> Option<String> {
        if let Some(id) = &self.last_bot_id {
            if self.bots.iter().any(|b| !b.archived && b.id == *id) {
                return Some(id.clone());
            }
        }
        if let Some(cos) = self.bots.iter().find(|b| !b.archived && b.role == roster::BotRole::ChiefOfStaff) {
            return Some(cos.id.clone());
        }
        if let Some(pinned) = self.bots.iter().find(|b| !b.archived && b.pinned) {
            return Some(pinned.id.clone());
        }
        self.bots.iter().find(|b| !b.archived).map(|b| b.id.clone())
    }

    /// Structured state snapshot published under `_bot_host` when the host
    /// renders the native 3-pane desktop chrome.
    pub fn host_snapshot(&self) -> Value {
        let (screen_name, screen_bot) = match &self.screen {
            Screen::Roster => ("roster", None),
            Screen::Chat { bot_id } => ("chat", Some(bot_id.as_str())),
            Screen::Profile { bot_id } => ("profile", Some(bot_id.as_str())),
            Screen::NewBot => ("new_bot", None),
            Screen::Skills => ("skills", None),
            Screen::PlaybookImport => ("import", None),
            Screen::Settings => ("settings", None),
            Screen::Automations => ("automations", None),
            Screen::EditRoutine { bot_id, .. } => ("routine", Some(bot_id.as_str())),
            Screen::Run { bot_id, .. } => ("run", Some(bot_id.as_str())),
            Screen::McpServers => ("mcp", None),
            Screen::Threads { bot_id } => ("threads", bot_id.as_deref()),
            Screen::Templates => ("templates", None),
            Screen::Department { .. } => ("department", None),
            Screen::Rooms { .. } => ("rooms", None),
            Screen::Insights => ("insights", None),
            Screen::TeamMap => ("team_map", None),
            Screen::Today => ("today", None),
        };
        let active_bot_id = screen_bot
            .map(str::to_string)
            .or_else(|| self.last_bot_id.clone())
            .or_else(|| self.primary_bot_id())
            .unwrap_or_default();

        // Archived bots come last; hidden built-in helper is omitted unless active.
        let mut ordered: Vec<&BotConfig> = self
            .bots
            .iter()
            .filter(|b| !b.hidden_from_sidebar || b.id == active_bot_id)
            .collect();
        ordered.sort_by(|a, b| {
            a.archived
                .cmp(&b.archived)
                .then_with(|| b.pinned.cmp(&a.pinned))
                .then_with(|| a.department.to_lowercase().cmp(&b.department.to_lowercase()))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        let bots_json: Vec<Value> = ordered
            .iter()
            .map(|bot| {
                let live = self.live.get(&bot.id);
                let busy = live.is_some_and(|l| l.busy);
                let activity = live.map(|l| l.activity_label.as_str()).unwrap_or_default();
                let messages_count = live.map(|l| l.transcript.len()).unwrap_or(0);
                let pending = self.pending_approvals_count(&bot.id);
                let effective_cwd = self.bot_cwd(&bot.id);
                serde_json::json!({
                    "id": bot.id,
                    "name": bot.name,
                    "title": bot.title,
                    "icon": bot.icon,
                    "color": bot.color,
                    "isBuiltinHelper": bot.is_builtin_helper,
                    "department": bot.department,
                    "section": if bot.pinned { "Pinned" } else { bot.department.as_str() },
                    "role": if bot.role == roster::BotRole::ChiefOfStaff { "cos" } else { "member" },
                    "engine": bot.engine.id(),
                    "engineLabel": crate::harness::bot_engine_label(bot),
                    "model": bot.model,
                    "pinned": bot.pinned,
                    "paused": bot.paused,
                    "archived": bot.archived,
                    "hasSession": bot.session_id.is_some(),
                    "threadCount": bot.threads.len(),
                    "busy": busy,
                    "activity": activity,
                    "pendingApprovals": pending,
                    "unread": bot.unread,
                    // The last message only: the title has its own place.
                    "preview": bot.last_preview,
                    "cwd": effective_cwd,
                    "hasOwnCwd": bot.cwd.is_some(),
                    "trust": bot.trust.id(),
                    "trustLabel": bot.trust.label(),
                    "skillsCount": bot.skill_ids.len(),
                    "messagesCount": messages_count,
                    "lastActivity": bot.last_activity_secs,
                    "active": bot.id == active_bot_id,
                })
            })
            .collect();

        let approvals_json: Vec<Value> = self
            .pending_approvals
            .iter()
            .map(|a| {
                let bot_name = self.bot(&a.bot_id).map(|b| b.name.as_str()).unwrap_or(&a.bot_id);
                serde_json::json!({
                    "id": a.id,
                    "botId": a.bot_id,
                    "botName": bot_name,
                    "summary": a.summary,
                })
            })
            .collect();

        let engines_json: Vec<Value> = self
            .engine_status
            .iter()
            .map(|(kind, ready, detail)| {
                serde_json::json!({
                    "id": kind.id(),
                    "label": kind.label(),
                    "ready": ready,
                    "detail": detail,
                })
            })
            .collect();

        let active_live = (!active_bot_id.is_empty()).then(|| self.live.get(&active_bot_id)).flatten();
        let browser_preview_open = active_live.is_some_and(|l| l.browser_preview_open);
        let browser_preview_json = {
            let frame = active_live.and_then(|l| l.browser_preview_frame.as_ref());
            let tabs_json: Vec<Value> = frame
                .map(|f| {
                    f.tabs
                        .iter()
                        .take(8)
                        .map(|t| {
                            serde_json::json!({
                                "id": t.target_id,
                                "title": if t.title.trim().is_empty() { "New Tab" } else { t.title.as_str() },
                                "url": t.url,
                                "active": t.active,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            serde_json::json!({
                "open": browser_preview_open,
                "fullscreen": active_live.is_some_and(|l| l.browser_fullscreen),
                "held": active_live.is_some_and(|l| l.browser_control_held),
                "botId": active_bot_id,
                "title": frame.map_or("", |f| f.title.as_str()),
                "url": frame.map_or("", |f| f.url.as_str()),
                "framePath": frame.map(|f| f.path.to_string_lossy().into_owned()).unwrap_or_default(),
                "tabs": tabs_json,
            })
        };

        serde_json::json!({
            "screen": screen_name,
            "activeBotId": active_bot_id,
            "browserPreviewOpen": browser_preview_open,
            "browserPreview": browser_preview_json,
            "totalApprovals": self.pending_approvals.len(),
            "credentialRequests": self.credential_requests.iter().filter(|c| !c.fulfilled).count(),
            "skillDrafts": self.skill_drafts.len(),
            "skillsCount": self.skills.len(),
            "mcpCount": self.mcp_servers.iter().filter(|m| m.enabled).count(),
            "activeCount": self.delegations.busy_count(),
            "maxConcurrent": self.config.max_concurrent_bots,
            "bots": bots_json,
            // The open bot's threads, listed under it in the roster.
            "activeThreads": self.bot(&active_bot_id).map(|bot| {
                crate::store::threads::ordered(bot)
                    .into_iter()
                    .map(|t| serde_json::json!({
                        "id": t.id,
                        "title": t.title,
                        "pinned": t.pinned,
                        "open": t.id == bot.thread_id,
                        "updated": t.updated_secs,
                    }))
                    .collect::<Vec<_>>()
            }).unwrap_or_default(),
            "departments": self.departments(),
            "rooms": self.rooms.iter().map(|r| serde_json::json!({
                "id": r.id,
                "name": r.name,
                "members": r.member_bot_ids.len(),
                "mode": r.routing_mode.id(),
            })).collect::<Vec<_>>(),
            "allPaused": self.config.all_paused,
            "automationProblems": self.automation_problems,
            "anyUnread": self.bots.iter().any(|b| !b.archived && b.unread > 0),
            "approvals": approvals_json,
            "teamEdges": if matches!(self.screen, Screen::TeamMap) {
                self.team_edges().iter().map(|e| serde_json::json!({
                    "from": e.from, "to": e.to, "state": e.state, "reason": e.reason, "at": e.at,
                })).collect::<Vec<_>>()
            } else {
                Vec::new()
            },
            "engines": engines_json,
        })
    }

    /// The skills of the project `bot_id` works in (`.claude/skills`, …).
    pub fn project_skills(&self, bot_id: &str) -> Vec<crate::store::native_skills::ProjectSkill> {
        let cwd = self.bot_cwd(self.lane_owner(bot_id).as_str());
        crate::store::native_skills::project_skills(std::path::Path::new(&cwd), self.store.root())
    }

    /// The skills `/name` runs for `bot_id`: its library skills, then the
    /// project's (a name the library has stays the library's).
    pub fn slash_skills(&self, bot_id: &str) -> Vec<Skill> {
        let mut out = self.assigned_skills(bot_id);
        for p in self.project_skills(bot_id).into_iter().filter(|p| !p.model_only) {
            if !out.iter().any(|s| s.slash_name() == p.skill.slash_name()) {
                out.push(p.skill);
            }
        }
        out
    }

    /// The jobs a new bot's empty chat offers: the ones written for its
    /// current name, else fixed ones that fit its department.
    pub fn setup_jobs(&self, bot_id: &str) -> Vec<String> {
        let Some(bot) = self.bot(bot_id) else { return Vec::new() };
        match self.setup_suggestions.get(bot_id) {
            Some((name, jobs)) if *name == bot.name => jobs.clone(),
            _ => crate::harness::setup_suggestions::fixed_suggestions(&bot.title, &bot.department),
        }
    }

    pub fn assigned_skills(&self, bot_id: &str) -> Vec<Skill> {
        let Some(bot) = self.bot(bot_id) else {
            return Vec::new();
        };
        self.skills
            .iter()
            .filter(|s| s.applies_to_bot(&bot.department, &bot.skill_ids))
            .cloned()
            .collect()
    }

    pub fn routines_for(&self, bot_id: &str) -> Vec<RoutineSpec> {
        roster::load_routines(&self.store, bot_id)
    }

    pub fn pending_approvals_count(&self, bot_id: &str) -> usize {
        self.pending_approvals.iter().filter(|a| a.bot_id == bot_id).count()
    }

    pub fn push_user_message(&mut self, bot_id: &str, author: &str, text: &str) {
        let entry = TranscriptEntry::user(next_id("u"), author, text);
        let _ = transcript::append_entry(&self.store, bot_id, &entry);
        self.update_bot(bot_id, |b| crate::store::threads::touch_open_thread(b, text));
        let eff_ws = Some(self.bot_cwd(bot_id));
        let cp = agent_backends::checkpoint::create_checkpoint(eff_ws.as_deref().map(std::path::Path::new));
        let live = self.live.entry(bot_id.to_string()).or_default();
        live.transcript.push(entry);
        live.busy = true;
        live.activity_label = "Thinking…".into();
        live.streaming_assistant_id = None;
        live.streaming_thinking_id = None;
        live.status_banner = None;
        live.run_steps.clear();
        live.trace = crate::runtime::trace::RunTrace::new();
        live.turn_seq += 1;
        live.suggested_reply = None;
        live.ai_answered = false;
        live.rescue_entry = None;
        if author == "You" {
            live.done_owed = true;
        }
        live.turn_checkpoint = Some(cp);
        self.delegations.mark_busy(bot_id);

        if let Some(bot) = self.bot_mut(bot_id) {
            bot.last_activity_secs = now_secs();
            bot.last_preview = preview_line(text);
            let clone = bot.clone();
            let _ = roster::save_bot(&self.store, &clone);
        }
    }

    /// The bot whose conversation `key` is: a run's bot, a thread lane's bot, else `key` itself.
    pub fn lane_owner(&self, key: &str) -> String {
        if let Some(l) = self.run_lanes.get(key) {
            return l.bot_id.clone();
        }
        if let Some(tl) = self.thread_lanes.get(key) {
            return tl.bot_id.clone();
        }
        key.to_string()
    }

    /// The file conversation `key` writes to: a run's own, a parked thread's file, else the bot's open transcript.
    pub(crate) fn lane_path(&self, key: &str) -> PathBuf {
        if let Some(l) = self.run_lanes.get(key) {
            return crate::store::routines::run_transcript_path(&self.store, &l.bot_id, &l.run_id);
        }
        if let Some(tl) = self.thread_lanes.get(key) {
            return threads::parked_path(&self.store, &tl.bot_id, &tl.thread_id);
        }
        transcript::transcript_path(&self.store, key)
    }

    /// Number of concurrently busy threads currently running for `bot_id` (capped at `MAX_LIVE_THREADS_PER_BOT`).
    pub fn live_thread_count(&self, bot_id: &str) -> usize {
        let open_busy = usize::from(self.live.get(bot_id).is_some_and(|l| l.busy));
        let bg_busy = self
            .thread_lanes
            .iter()
            .filter(|(k, tl)| tl.bot_id == bot_id && self.live.get(*k).is_some_and(|l| l.busy))
            .count();
        open_busy + bg_busy
    }

    /// Checks whether another busy lane is currently working in the same folder `cwd`.
    pub fn detect_cwd_contention(&self, cwd: Option<&str>, exclude_key: &str) -> Option<String> {
        let target_cwd = cwd?.trim();
        if target_cwd.is_empty() {
            return None;
        }
        for (k, live) in &self.live {
            if k == exclude_key || !live.busy {
                continue;
            }
            let other_cwd = match self.thread_lanes.get(k).and_then(|tl| tl.cwd.clone()) {
                Some(cwd) => cwd,
                None => self.bot_cwd(&self.lane_owner(k)),
            };
            if other_cwd.trim() == target_cwd {
                let owner = self.lane_owner(k);
                let name = self.bot(&owner).map_or(owner.as_str(), |b| b.name.as_str());
                return Some(format!("Note: {name} also has an active turn in `{target_cwd}` — use a separate folder or Git worktree to avoid conflicting edits."));
            }
        }
        None
    }

    /// A run's conversation that finished: whatever its engine still says is dropped.
    fn gone_run(&self, key: &str) -> bool {
        is_run_key(key) && !self.run_lanes.contains_key(key)
    }

    /// Posts `entry` (an automation's report or line) into thread `thread_id`
    /// of `bot_id`, its main thread when that's gone: the open thread's chat,
    /// or a parked thread's file. `context` is how that thread's session reads
    /// it with the next message. Marks the bot unread unless the person has
    /// that chat open. Returns `(thread, entry id)`.
    pub fn post_to_thread(&mut self, bot_id: &str, thread_id: Option<&str>, entry: TranscriptEntry, context: Option<String>) -> Option<(String, String)> {
        let bot = self.bot(bot_id)?.clone();
        let target = threads::existing_or_open(&bot, thread_id);
        let open = target == bot.thread_id;
        transcript::append_to(&threads::thread_path(&self.store, &bot, &target), &entry).ok()?;
        if open {
            self.live.entry(bot_id.to_string()).or_default().transcript.push(entry.clone());
        }
        let viewing = open && self.active_chat_bot_id() == Some(bot_id);
        let preview = preview_line(&entry.text);
        let now = now_secs();
        let thread = target.clone();
        self.update_bot(bot_id, |b| {
            if let Some(t) = b.threads.iter_mut().find(|t| t.id == thread) {
                t.updated_secs = now;
                if !open {
                    t.preview = preview.clone();
                }
                if let Some(c) = context {
                    t.pending_context.push(c);
                    let excess = t.pending_context.len().saturating_sub(10);
                    t.pending_context.drain(..excess);
                }
            }
            if open {
                b.last_preview = preview;
            }
            b.last_activity_secs = now;
            if !viewing {
                b.unread = b.unread.saturating_add(1);
            }
        });
        Some((target, entry.id))
    }

    pub fn push_notice(&mut self, bot_id: &str, text: impl Into<String>, is_error: bool) {
        if self.gone_run(bot_id) {
            return;
        }
        let text = text.into();
        let entry = TranscriptEntry::notice(next_id("n"), text.clone(), is_error);
        let _ = transcript::append_to(&self.lane_path(bot_id), &entry);
        let live = self.live.entry(bot_id.to_string()).or_default();
        live.transcript.push(entry);
        if is_error {
            live.status_banner = Some((text, true));
        }
    }

    pub fn push_delegation_card(
        &mut self,
        from_bot_id: &str,
        to_bot_id: &str,
        to_bot_name: &str,
        prompt: &str,
        status: DelegationStatus,
    ) -> String {
        let id = next_id("del");
        let entry = TranscriptEntry {
            id: id.clone(),
            timestamp_secs: now_secs(),
            kind: EntryKind::Delegation,
            author: format!("Delegated to {to_bot_name}"),
            text: prompt.to_string(),
            tool_name: Some("Delegation".into()),
            tool_use_id: Some(id.clone()),
            tool_input: None,
            tool_output: None,
            is_error: matches!(status, DelegationStatus::Failed | DelegationStatus::Denied),
            done: matches!(status, DelegationStatus::Completed | DelegationStatus::Failed | DelegationStatus::Denied),
            delegation_bot_id: Some(to_bot_id.to_string()),
            delegation_bot_name: Some(to_bot_name.to_string()),
            delegation_status: Some(status),
            automation: None,
            change: None,
            reactions: Vec::new(),
            pinned: false,
            card: None,
            usage: None,
            deletion_request: None,
            file: None,
            rescue: None,
        };
        let _ = transcript::append_entry(&self.store, from_bot_id, &entry);
        self.live.entry(from_bot_id.to_string()).or_default().transcript.push(entry);
        id
    }

    pub fn push_interactive_card(&mut self, bot_id: &str, text: &str, card: transcript::InteractiveCard) -> String {
        let bot_name = self.bot(bot_id).map(|b| b.name.clone()).unwrap_or_else(|| bot_id.to_string());
        let id = next_id("card");
        let mut entry = TranscriptEntry::assistant(id.clone(), bot_name, text, true);
        entry.card = Some(card);
        let _ = transcript::append_entry(&self.store, bot_id, &entry);
        self.live.entry(bot_id.to_string()).or_default().transcript.push(entry);
        id
    }

    pub fn toggle_reaction(&mut self, bot_id: &str, entry_id: &str, emoji: &str) {
        let store = self.store.clone();
        if let Some(live) = self.live.get_mut(bot_id) {
            if let Some(e) = live.transcript.iter_mut().find(|e| e.id == entry_id) {
                if e.reactions.iter().any(|r| r == emoji) {
                    e.reactions.retain(|r| r != emoji);
                } else {
                    e.reactions.push(emoji.to_string());
                }
                let _ = transcript::rewrite_transcript(&store, bot_id, &live.transcript);
            }
        }
    }

    pub fn toggle_pin_entry(&mut self, bot_id: &str, entry_id: &str) {
        let store = self.store.clone();
        if let Some(live) = self.live.get_mut(bot_id) {
            if let Some(e) = live.transcript.iter_mut().find(|e| e.id == entry_id) {
                e.pinned = !e.pinned;
                let _ = transcript::rewrite_transcript(&store, bot_id, &live.transcript);
            }
        }
    }

    /// Rewinds & branches `bot_id` at `entry_id`:
    /// creates a fresh thread containing entries strictly before `entry_id`,
    /// clears `session_id` so the engine **never** resumes the stale session,
    /// optionally restores workspace files from `turn_checkpoint`, and returns
    /// the rewound message text so the user can edit & send on the new branch.
    pub fn rewind_and_branch(&mut self, bot_id: &str, entry_id: &str, restore_files: bool) -> Result<String, String> {
        let (prefix_entries, target_text, cp_opt) = {
            let live = self.live.get(bot_id).ok_or("No active transcript.")?;
            let idx = live.transcript.iter().position(|e| e.id == entry_id).ok_or("Message not found.")?;
            let target = live.transcript[idx].text.clone();
            let prefix = live.transcript[..idx].to_vec();
            (prefix, target, live.turn_checkpoint.clone())
        };

        if restore_files {
            if let Some(cp) = cp_opt {
                let eff_ws = Some(self.bot_cwd(bot_id));
                agent_backends::checkpoint::restore_code(eff_ws.as_deref().map(std::path::Path::new), &cp)?;
            }
        }

        let store = self.store.clone();
        let bot = self.bot_mut(bot_id).ok_or("Bot not found.")?;
        let new_tid = threads::new_thread(&store, bot, None)?;
        bot.session_id = None;
        if let Some(tm) = bot.threads.iter_mut().find(|t| t.id == new_tid) {
            tm.session_id = None;
            tm.title = format!("Branch · {}", preview_line(&target_text));
        }
        let clone = bot.clone();
        roster::save_bot(&store, &clone)?;
        transcript::rewrite_transcript(&store, bot_id, &prefix_entries)?;

        let live = self.live.entry(bot_id.to_string()).or_default();
        live.transcript = prefix_entries;
        live.busy = false;
        live.activity_label.clear();
        live.todos.clear();
        Ok(target_text)
    }

    pub fn update_delegation_card(&mut self, from_bot_id: &str, card_id: &str, status: DelegationStatus, output: Option<String>) {
        if let Some(live) = self.live.get_mut(from_bot_id) {
            if let Some(entry) = live.transcript.iter_mut().find(|e| e.id == card_id) {
                entry.delegation_status = Some(status);
                entry.done = matches!(status, DelegationStatus::Completed | DelegationStatus::Failed | DelegationStatus::Denied);
                entry.is_error = matches!(status, DelegationStatus::Failed | DelegationStatus::Denied);
                if let Some(out) = output {
                    entry.tool_output = Some(out);
                }
            }
            let _ = transcript::rewrite_transcript(&self.store, from_bot_id, &live.transcript);
        }
    }

    /// Appends one line to `key`'s bounded Live Inspector log (max 80 entries).
    pub fn push_inspector_event(&mut self, key: &str, line: String) {
        let live = self.live.entry(key.to_string()).or_default();
        if live.inspector_events.len() >= 80 {
            live.inspector_events.pop_front();
        }
        live.inspector_events.push_back(line);
    }

    /// Applies one canonical engine [`Event`] to the conversation `key`: a
    /// bot's own (its id), or a run of one of its automations (`run:<id>`),
    /// which writes to the run's own file and leaves the bot's chat alone.
    pub fn apply_event(&mut self, key: &str, event: Event) -> ApplyOutcome {
        let mut outcome = ApplyOutcome::default();
        if self.gone_run(key) {
            return outcome;
        }
        let run = self.run_lanes.get(key).cloned();
        let bot_id = self.lane_owner(key);
        let bot_name = self.bot(&bot_id).map(|b| b.name.clone()).unwrap_or_else(|| bot_id.clone());
        let is_viewing = run.is_none() && self.active_chat_bot_id() == Some(bot_id.as_str());
        let path = self.lane_path(key);

        if let Some(ev_line) = summarize_inspector_event(&event) {
            self.push_inspector_event(&bot_id, ev_line);
        }
        if is_ai_output(&event) {
            self.settle_rescue(key);
        }

        match event {
            // A run works in a fresh session every time; only the bot's own chat resumes.
            Event::Init { session_id, .. } if !session_id.is_empty() && run.is_none() => {
                self.update_bot(&bot_id, |b| b.session_id = Some(session_id));
            }
            Event::Init { .. } => {}
            Event::Thinking => {
                let live = self.live.entry(key.to_string()).or_default();
                live.busy = true;
                live.activity_label = "Thinking…".into();
                if live.streaming_thinking_id.is_none() {
                    let id = next_id("th");
                    live.streaming_thinking_id = Some(id.clone());
                    live.transcript.push(thinking_entry(id, bot_name));
                }
            }
            Event::ThinkingText(delta) => {
                let live = self.live.entry(key.to_string()).or_default();
                let id = live.streaming_thinking_id.clone().unwrap_or_else(|| {
                    let id = next_id("th");
                    live.streaming_thinking_id = Some(id.clone());
                    live.transcript.push(thinking_entry(id.clone(), bot_name));
                    id
                });
                if let Some(e) = live.transcript.iter_mut().find(|e| e.id == id) {
                    e.text.push_str(&delta);
                }
            }
            Event::TextDelta(delta) => {
                let live = self.live.entry(key.to_string()).or_default();
                live.busy = true;
                live.activity_label = "Writing…".into();
                if let Some(tid) = live.streaming_thinking_id.take() {
                    if let Some(t) = live.transcript.iter_mut().find(|e| e.id == tid) {
                        t.done = true;
                    }
                }
                let id = live.streaming_assistant_id.clone().unwrap_or_else(|| {
                    let id = next_id("a");
                    live.streaming_assistant_id = Some(id.clone());
                    live.transcript.push(TranscriptEntry::assistant(id.clone(), bot_name, "", false));
                    id
                });
                if let Some(e) = live.transcript.iter_mut().find(|e| e.id == id) {
                    e.text.push_str(&delta);
                }
            }
            Event::Text(full) => {
                let full = crate::store::vault::scrub_vault_secrets(&self.store, &bot_id, &full);
                let live = self.live.entry(key.to_string()).or_default();
                if let Some(tid) = live.streaming_thinking_id.take() {
                    if let Some(t) = live.transcript.iter_mut().find(|e| e.id == tid) {
                        t.done = true;
                    }
                }
                let entry_to_save = if let Some(id) = live.streaming_assistant_id.take() {
                    live.transcript.iter_mut().find(|e| e.id == id).map(|e| {
                        e.text = full.clone();
                        e.done = true;
                        e.clone()
                    })
                } else {
                    let e = TranscriptEntry::assistant(next_id("a"), bot_name, full.clone(), true);
                    live.transcript.push(e.clone());
                    Some(e)
                };
                if let Some(e) = entry_to_save {
                    let _ = transcript::append_to(&path, &e);
                }
                if run.is_none() {
                    self.update_bot(&bot_id, |bot| {
                        bot.last_activity_secs = now_secs();
                        bot.last_preview = preview_line(&full);
                        if !is_viewing {
                            bot.unread = bot.unread.saturating_add(1);
                        }
                    });
                }
                outcome.needs_full_render = true;
            }
            Event::ToolUse { id, name, input } => {
                let eff_ws = Some(self.bot_cwd(&bot_id));
                let live = self.live.entry(key.to_string()).or_default();
                live.busy = true;
                live.activity_label = format!("Running {name}…");
                live.streaming_assistant_id = None;
                let summary = broker::summarize_tool(&name, &input);
                if live.run_steps.len() < 50 {
                    live.run_steps.push(summary.clone());
                }
                let repeat_notice = live.trace.tool_use(&id, &name, &input, &summary);
                if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit") {
                    if let (Some(cp), Some(raw_p)) = (live.turn_checkpoint.as_mut(), input["file_path"].as_str().or_else(|| input["path"].as_str())) {
                        let p = std::path::Path::new(raw_p);
                        let resolved = if p.is_absolute() {
                            p.to_path_buf()
                        } else if let Some(ws) = &eff_ws {
                            std::path::Path::new(ws).join(p)
                        } else {
                            p.to_path_buf()
                        };
                        agent_backends::checkpoint::record_file(cp, &resolved);
                    }
                }
                let mut entry = TranscriptEntry::notice(next_id("tool"), summary, false);
                entry.kind = EntryKind::ToolCall;
                entry.author = bot_name;
                entry.tool_name = Some(name.clone());
                entry.tool_use_id = Some(id);
                entry.tool_input = Some(input.clone());
                entry.done = false;
                live.transcript.push(entry);
                let mut ledger = crate::runtime::load_ledger(&self.store);
                if ledger.note_live_tool_use(&bot_id, &name, &input) {
                    let _ = crate::runtime::save_ledger(&self.store, &ledger);
                }
                if let Some(msg) = repeat_notice {
                    self.push_notice(key, msg, false);
                }
                outcome.needs_full_render = true;
            }
            Event::ToolResult { tool_use_id, output, is_error } => {
                let mut ledger = crate::runtime::load_ledger(&self.store);
                let tripped = ledger.note_live_tool_result(&bot_id, is_error, &output);
                let _ = crate::runtime::save_ledger(&self.store, &ledger);
                let live = self.live.entry(key.to_string()).or_default();
                live.trace.tool_result(&tool_use_id, is_error);
                if let Some(e) = live.transcript.iter_mut().rev().find(|e| e.tool_use_id.as_deref() == Some(tool_use_id.as_str())) {
                    e.tool_output = Some(output);
                    e.is_error = is_error;
                    e.done = true;
                    let _ = transcript::append_to(&path, e);
                }
                live.activity_label = "Thinking…".into();
                if let Some(msg) = tripped {
                    self.push_notice(key, msg, true);
                }
                outcome.needs_full_render = true;
            }
            Event::PermissionRequest { request_id, tool_name, input, suggestions } => {
                let is_ask = tool_name == ASK_TOOL;
                let questions = if is_ask { ask_questions(&input) } else { Vec::new() };
                let decision = if is_ask {
                    PolicyDecision::AskUser
                } else {
                    let (allowlist, floor) = (self.config.command_allowlist.clone(), self.config.safety_floor_rules.clone());
                    self.bot(&bot_id)
                        .map(|b| broker::evaluate_policy_with_input(b, &tool_name, &input, &allowlist, &floor))
                        .unwrap_or(PolicyDecision::AskUser)
                };
                if decision == PolicyDecision::AutoAllow {
                    outcome.auto_allow_request = Some((request_id, input));
                } else {
                    let summary = if is_ask {
                        questions.first().map(|q| q.question.clone()).unwrap_or_else(|| "Bot has a question for you".into())
                    } else {
                        let summary = broker::summarize_tool(&tool_name, &input);
                        match broker::floor_reason(&tool_name, &input, &self.config.safety_floor_rules) {
                            Some(why) => format!("Safety floor: {why}. {summary}"),
                            None => summary,
                        }
                    };
                    let diff_hint = broker::extract_diff_hint(&tool_name, &input);
                    self.pending_approvals.push(PendingApproval {
                        id: next_id("apr"),
                        bot_id: bot_id.clone(),
                        tool_name,
                        summary,
                        input,
                        suggestions,
                        diff_hint,
                        questions,
                        source: ApprovalSource::Engine { request_id },
                        engine_key: key.to_string(),
                        origin: run.as_ref().map(|r| r.routine_name.clone()),
                    });
                    if let Some(live) = self.live.get_mut(key) {
                        live.activity_label = if is_ask { "Waiting for your answer…".into() } else { "Waiting for approval…".into() };
                    }
                    outcome.needs_full_render = true;
                    outcome.approvals_changed = true;
                }
            }
            Event::Todos(todos) => {
                self.live.entry(key.to_string()).or_default().todos = todos;
                outcome.needs_full_render = true;
            }
            Event::PermissionCancelled { request_id } => {
                self.pending_approvals.retain(|a| match &a.source {
                    ApprovalSource::Engine { request_id: rid } => a.engine_key != key || rid != &request_id,
                    _ => true,
                });
                outcome.needs_full_render = true;
                outcome.approvals_changed = true;
            }
            Event::ContextTokens(tokens) => {
                if let Some(live) = self.live.get_mut(key) {
                    live.context_tokens = tokens;
                }
            }
            Event::AssistantUsage(stats) => {
                let summary = transcript::TurnUsageSummary {
                    uncached_input: stats.input_tokens,
                    cached_input: stats.cache_read_tokens + stats.cache_creation_tokens,
                    output: stats.output_tokens,
                    cost_usd: stats.cost_usd,
                };
                if let Some(live) = self.live.get_mut(key) {
                    live.trace.ai_usage(
                        crate::runtime::trace::StepTokens { input: summary.uncached_input, cached: summary.cached_input, output: summary.output },
                        Some(stats.cost_usd),
                    );
                    live.last_usage = Some(summary.clone());
                    if let Some(last_ast) = live.transcript.iter_mut().rev().find(|e| e.kind == EntryKind::Assistant) {
                        last_ast.usage = Some(summary);
                    }
                }
                self.update_bot(&bot_id, |bot| {
                    bot.total_tokens = bot.total_tokens.saturating_add(stats.total_tokens());
                    bot.total_cost_usd += stats.cost_usd;
                });
            }
            Event::Notice { text, is_error } => {
                self.push_notice(key, text, is_error);
                outcome.needs_full_render = true;
            }
            Event::Result { is_error, text, cost_usd, .. } => {
                let live = self.live.entry(key.to_string()).or_default();
                if let Some(id) = live.streaming_assistant_id.take() {
                    if let Some(e) = live.transcript.iter_mut().find(|e| e.id == id) {
                        if !e.done {
                            e.done = true;
                            let _ = transcript::append_to(&path, e);
                        }
                    }
                }
                if let Some(id) = live.streaming_thinking_id.take() {
                    if let Some(e) = live.transcript.iter_mut().find(|e| e.id == id) {
                        e.done = true;
                    }
                }
                live.busy = false;
                live.activity_label.clear();
                live.trace.finish(cost_usd);
                let silent = !live.ai_answered;
                if !live.queued_prompts.is_empty() {
                    outcome.next_queued_prompt = Some(live.queued_prompts.remove(0));
                }
                self.delegations.mark_idle(key);

                if silent {
                    self.end_rescue(key, &bot_name);
                }
                if is_error && !text.trim().is_empty() {
                    self.push_notice(key, text.clone(), true);
                }

                self.update_bot(&bot_id, |bot| {
                    if let Some(cost) = cost_usd {
                        bot.total_cost_usd += cost;
                    }
                    bot.last_activity_secs = now_secs();
                });

                let final_text = self
                    .live
                    .get(key)
                    .and_then(|l| l.transcript.iter().rev().find(|e| e.kind == EntryKind::Assistant && !e.text.trim().is_empty()))
                    .map(|e| e.text.clone())
                    .unwrap_or_else(|| text.clone());

                outcome.cost_usd = cost_usd;
                outcome.finished_reply = Some(if is_error { Err(if text.is_empty() { "Bot turn failed".into() } else { text }) } else { Ok(final_text) });
                outcome.needs_full_render = true;
            }
            _ => {}
        }

        outcome
    }

    pub fn on_engine_exit(&mut self, bot_id: &str, generation: u64, stderr: String) {
        if self.gone_run(bot_id) {
            return;
        }
        let stale = self.live.get(bot_id).is_some_and(|l| l.active_generation != generation && l.active_generation != 0);
        if stale {
            return;
        }
        if let Some(live) = self.live.get_mut(bot_id) {
            live.busy = false;
            live.activity_label.clear();
            live.streaming_assistant_id = None;
            live.streaming_thinking_id = None;
        }
        self.delegations.mark_idle(bot_id);
        self.pending_approvals.retain(|a| a.engine_key != bot_id);
        if !stderr.trim().is_empty() {
            self.push_notice(bot_id, format!("Engine stopped: {}", stderr.trim()), true);
        }
    }
}

/// A thinking block, open while the bot thinks.
/// What the AI itself sends: any of it means it has answered, however little.
fn is_ai_output(event: &Event) -> bool {
    matches!(
        event,
        Event::TextDelta(_)
            | Event::Text(_)
            | Event::Thinking
            | Event::ThinkingText(_)
            | Event::ThinkingTokens(_)
            | Event::ToolUse { .. }
            | Event::Todos(_)
            | Event::PermissionRequest { .. }
    )
}

fn thinking_entry(id: String, author: String) -> TranscriptEntry {
    let mut entry = TranscriptEntry::notice(id, String::new(), false);
    entry.kind = EntryKind::Thinking;
    entry.author = author;
    entry.done = false;
    entry
}

pub fn preview_line(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    if first.chars().count() <= 64 {
        first.to_string()
    } else {
        let mut s: String = first.chars().take(64).collect();
        s.push('…');
        s
    }
}

fn summarize_inspector_event(event: &Event) -> Option<String> {
    let ts = crate::store::routines::local(now_secs()).format("%H:%M:%S");
    match event {
        Event::Init { session_id, model, mcp_servers } => {
            let sid = if session_id.is_empty() { "-" } else { session_id.as_str() };
            Some(format!("[{ts}] INIT model={model} session={sid} mcp={}", mcp_servers.len()))
        }
        Event::ToolUse { name, input, .. } => {
            let hint = preview_line(&input.to_string());
            Some(format!("[{ts}] TOOL_CALL {name} {hint}"))
        }
        Event::ToolResult { tool_use_id, is_error, output } => {
            let tag = if *is_error { "ERR" } else { "OK" };
            let snippet = preview_line(output);
            Some(format!("[{ts}] TOOL_RESULT ({tag}) {tool_use_id}: {snippet}"))
        }
        Event::PermissionRequest { tool_name, .. } => Some(format!("[{ts}] PERMISSION_REQ {tool_name}")),
        Event::PermissionCancelled { request_id } => Some(format!("[{ts}] PERMISSION_CANCELLED {request_id}")),
        Event::Notice { text, is_error } => {
            let tag = if *is_error { "ERR" } else { "INFO" };
            Some(format!("[{ts}] NOTICE ({tag}) {}", preview_line(text)))
        }
        Event::Result { is_error, cost_usd, duration_ms, text, .. } => {
            let tag = if *is_error { "ERR" } else { "DONE" };
            let cost = cost_usd.map_or(String::new(), |c| format!(" ${c:.4}"));
            let dur = duration_ms.map_or(String::new(), |d| format!(" {d}ms"));
            let extra = if text.trim().is_empty() { String::new() } else { format!(" · {}", preview_line(text)) };
            Some(format!("[{ts}] RESULT ({tag}){cost}{dur}{extra}"))
        }
        Event::AssistantUsage(u) => Some(format!(
            "[{ts}] USAGE in={} cache={} out={}",
            u.input_tokens,
            u.cache_read_tokens + u.cache_creation_tokens,
            u.output_tokens
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rescue_state(name: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("kbot-{name}-{}-{}", std::process::id(), now_secs()));
        let mut state = AppState::new(Store::new(dir.clone()));
        state.bots = vec![BotConfig { id: "ada".into(), name: "Ada".into(), engine: RuntimeKind::Claude, ..BotConfig::default() }];
        (state, dir)
    }

    fn rescues(state: &AppState) -> Vec<TranscriptEntry> {
        state.live.get("ada").map(|l| l.transcript.iter().filter(|e| e.rescue.is_some()).cloned().collect()).unwrap_or_default()
    }

    #[test]
    fn a_silent_ai_gets_one_rescue_notice_that_goes_when_it_answers() {
        let (mut state, dir) = rescue_state("rescue");
        state.push_user_message("ada", "You", "Draft the plan");
        let seq = state.live["ada"].turn_seq;
        assert!(state.post_first_reply_rescue("ada", seq));
        assert!(!state.post_first_reply_rescue("ada", seq), "one notice per turn");
        let r = rescues(&state);
        assert_eq!(r.len(), 1);
        assert!(r[0].text.starts_with("Ada hasn't heard back from Claude"), "{}", r[0].text);
        assert!(!r[0].rescue.as_ref().unwrap().over);
        // The AI's first word: the notice has nothing left to ask.
        state.apply_event("ada", Event::TextDelta("Here".into()));
        assert!(rescues(&state).is_empty());
        // A later watcher of an old turn says nothing.
        state.push_user_message("ada", "You", "And the budget");
        assert!(!state.post_first_reply_rescue("ada", seq));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_turn_that_ends_without_a_word_keeps_the_notice_as_history() {
        let (mut state, dir) = rescue_state("rescue-over");
        state.push_user_message("ada", "You", "Draft the plan");
        let seq = state.live["ada"].turn_seq;
        assert!(state.post_first_reply_rescue("ada", seq));
        state.apply_event("ada", Event::Result { is_error: true, text: "No response".into(), cost_usd: None, duration_ms: None, context_window: None });
        let r = rescues(&state);
        assert_eq!(r.len(), 1);
        assert!(r[0].rescue.as_ref().unwrap().over);
        assert!(r[0].text.starts_with("Ada didn't hear back from Claude"), "{}", r[0].text);
        // Saved: it is history now.
        assert!(std::fs::read_to_string(state.lane_path("ada")).unwrap().contains("didn't hear back"));
        // An answered turn never posts: the AI spoke first.
        state.push_user_message("ada", "You", "Again");
        state.apply_event("ada", Event::Thinking);
        assert!(!state.post_first_reply_rescue("ada", state.live["ada"].turn_seq));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn done_waits_for_teammates_and_queued_messages() {
        let (mut state, dir) = rescue_state("done");
        // A turn nobody asked for (a teammate's request) owes nothing.
        state.push_user_message("ada", "[From Bo]", "Check this");
        assert!(!state.take_done_notice("ada", false));
        // The person's turn, with a queued follow-up: held.
        state.push_user_message("ada", "You", "Write it");
        assert!(!state.take_done_notice("ada", true));
        // Handed to a teammate that will report back: held until that's settled.
        let mut ledger = crate::runtime::load_ledger(&state.store);
        let (child, _) = ledger
            .spawn_assignment(None, Some("ada"), "bo", "main", crate::runtime::Origin::Person, crate::runtime::AssignmentMode::Work, crate::runtime::ReplyMode::Resume, crate::store::roster::TrustPolicy::Ask, "Find sources", 3)
            .unwrap();
        crate::runtime::save_ledger(&state.store, &ledger).unwrap();
        assert!(!state.take_done_notice("ada", false));
        let mut ledger = crate::runtime::load_ledger(&state.store);
        ledger.assignments.iter_mut().find(|a| a.id == child).unwrap().status = crate::runtime::AssignmentStatus::Completed;
        crate::runtime::save_ledger(&state.store, &ledger).unwrap();
        // The job's real end: once.
        assert!(state.take_done_notice("ada", false));
        assert!(!state.take_done_notice("ada", false));
        // A routine run never notifies as "done".
        assert!(!state.take_done_notice("run:r1", false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn team_edges_keep_the_latest_delegation_per_pair_live_first() {
        let dir = std::env::temp_dir().join(format!("kbot-edges-{}-{}", std::process::id(), now_secs()));
        let mut state = AppState::new(Store::new(dir.clone()));
        let bot = |id: &str| BotConfig { id: id.into(), name: id.into(), ..BotConfig::default() };
        state.bots = vec![bot("chief"), bot("ada"), bot("bo")];
        state.push_delegation_card("chief", "ada", "ada", "Write the brief", DelegationStatus::Completed);
        state.push_delegation_card("chief", "ada", "ada", "Fix the brief", DelegationStatus::Running);
        state.push_delegation_card("ada", "bo", "bo", "Check sources", DelegationStatus::PendingApproval);
        let edges = state.team_edges();
        assert_eq!(edges.len(), 2, "{edges:?}");
        assert_eq!((edges[0].from.as_str(), edges[0].to.as_str(), edges[0].state, edges[0].reason.as_str()), ("chief", "ada", "running", "Fix the brief"));
        assert_eq!((edges[1].from.as_str(), edges[1].state), ("ada", "queued"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn model_options_list_the_engines_own_models_default_first() {
        let dir = std::env::temp_dir().join(format!("kbot-models-{}-{}", std::process::id(), now_secs()));
        let mut state = AppState::new(Store::new(dir.clone()));
        let mut bot = BotConfig { engine: RuntimeKind::Claude, ..BotConfig::default() };

        // Before Claude Code answers: the built-in list, a plain "Default".
        let built_in = state.model_options(&bot).unwrap();
        assert_eq!(built_in[0], ("default".to_string(), "Default".to_string()));
        assert!(built_in.iter().any(|(v, _)| v == "claude-opus-5-5"));

        // Its own list, "default" named after what it resolves to, not twice.
        state.engine_models.insert(
            RuntimeKind::Claude,
            vec![("default".into(), "Default (recommended)".into()), ("claude-fable-5-2".into(), "Fable 5.2".into())],
        );
        state.claude_default_model = Some("claude-fable-5-2".into());
        assert_eq!(
            state.model_options(&bot).unwrap(),
            vec![("default".to_string(), "Default (Fable 5.2)".to_string()), ("claude-fable-5-2".to_string(), "Fable 5.2".to_string())]
        );

        bot.engine = RuntimeKind::Antigravity;
        assert!(state.model_options(&bot).unwrap()[0].1.starts_with("Default ("));

        // ACP: only the preset the models were discovered for.
        bot.engine = RuntimeKind::Acp;
        assert_eq!(state.model_options(&bot), None);
        state.engine_models.insert(RuntimeKind::Acp, vec![("m1".into(), "m1".into())]);
        state.acp_models_preset = Some("opencode".into());
        assert_eq!(state.model_options(&bot).unwrap().len(), 2);
        bot.acp_preset = Some("gemini".into());
        assert_eq!(state.model_options(&bot), None);

        // Free-form custom CLI engine falls back to plain text input.
        bot.engine = RuntimeKind::Custom;
        assert_eq!(state.model_options(&bot), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn state_reduces_streaming_tools_permissions_and_unread() {
        let dir = std::env::temp_dir().join(format!("kbot-state-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut state = AppState::new(store);
        let bot_id = state.bots[0].id.clone();

        // While viewing Roster, incoming reply increments unread.
        state.push_user_message(&bot_id, "You", "Check status");
        state.apply_event(&bot_id, Event::TextDelta("All ".into()));
        state.apply_event(&bot_id, Event::TextDelta("green.".into()));
        state.apply_event(&bot_id, Event::Text("All green.".into()));
        assert_eq!(state.bot(&bot_id).unwrap().unread, 1);

        // Permission request under default Ask policy queues an inline card.
        let perm = state.apply_event(
            &bot_id,
            Event::PermissionRequest {
                request_id: "req1".into(),
                tool_name: "Bash".into(),
                input: json!({"command": "cargo test"}),
                suggestions: Value::Null,
            },
        );
        assert!(perm.auto_allow_request.is_none());
        assert_eq!(state.pending_approvals_count(&bot_id), 1);

        // Opening chat clears unread badge.
        state.open_chat(&bot_id);
        assert_eq!(state.bot(&bot_id).unwrap().unread, 0);

        let done = state.apply_event(
            &bot_id,
            Event::Result { is_error: false, text: String::new(), cost_usd: Some(0.01), duration_ms: Some(400), context_window: None },
        );
        assert_eq!(done.finished_reply.unwrap().unwrap(), "All green.");
        assert!(!state.live[&bot_id].busy);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rewind_and_branch_clears_session_restores_files_and_drains_queued_prompts() {
        let dir = std::env::temp_dir().join(format!("kbot-rewind-{}-{}", std::process::id(), now_secs()));
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let target_file = ws.join("hello.txt");
        std::fs::write(&target_file, "v1-clean").unwrap();

        let store = Store::new(dir.join("store"));
        let mut state = AppState::new(store);
        let bot_id = state.bots[0].id.clone();
        state.bots[0].cwd = Some(ws.to_string_lossy().into_owned());

        state.push_user_message(&bot_id, "You", "First message");
        state.apply_event(&bot_id, Event::Init { session_id: "sess-stale-123".into(), model: "sonnet".into(), mcp_servers: Vec::new() });
        state.apply_event(&bot_id, Event::Text("First reply".into()));
        let _ = state.apply_event(&bot_id, Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
        assert_eq!(state.bot(&bot_id).unwrap().session_id.as_deref(), Some("sess-stale-123"));

        // Second turn modifies hello.txt after ToolUse records checkpoint, plus queues a follow-up prompt.
        state.push_user_message(&bot_id, "You", "Overwrite hello.txt");
        let second_entry_id = state.live[&bot_id].transcript.last().unwrap().id.clone();
        state.live.get_mut(&bot_id).unwrap().queued_prompts.push("Queued follow-up".into());
        state.apply_event(
            &bot_id,
            Event::ToolUse {
                id: "tu-1".into(),
                name: "Write".into(),
                input: json!({ "file_path": target_file.to_string_lossy() }),
            },
        );
        std::fs::write(&target_file, "v2-dirty").unwrap();
        let res = state.apply_event(
            &bot_id,
            Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None },
        );
        assert_eq!(res.next_queued_prompt.as_deref(), Some("Queued follow-up"));

        // Toggle reaction + pin on first entry.
        let first_id = state.live[&bot_id].transcript[0].id.clone();
        state.toggle_reaction(&bot_id, &first_id, "👍");
        state.toggle_pin_entry(&bot_id, &first_id);
        assert_eq!(state.live[&bot_id].transcript[0].reactions, vec!["👍"]);
        assert!(state.live[&bot_id].transcript[0].pinned);

        // Rewind & branch before `second_entry_id` with `restore_files = true`.
        let rewound = state.rewind_and_branch(&bot_id, &second_entry_id, true).unwrap();
        assert_eq!(rewound, "Overwrite hello.txt");
        assert!(state.bot(&bot_id).unwrap().session_id.is_none(), "session_id must be cleared on branch");
        assert_eq!(std::fs::read_to_string(&target_file).unwrap(), "v1-clean", "checkpoint restored file");
        assert_eq!(state.live[&bot_id].transcript.len(), 2, "only entries before rewound turn remain");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn live_inspector_records_significant_events_and_caps_at_80() {
        let dir = std::env::temp_dir().join(format!("kbot-insp-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let mut state = AppState::new(store);
        let bot_id = state.bots[0].id.clone();

        state.apply_event(&bot_id, Event::TextDelta("ignored delta".into()));
        assert!(state.live[&bot_id].inspector_events.is_empty());

        for i in 0..95 {
            state.apply_event(
                &bot_id,
                Event::ToolUse { id: format!("t-{i}"), name: "Bash".into(), input: json!({ "cmd": i }) },
            );
        }
        assert_eq!(state.live[&bot_id].inspector_events.len(), 80);
        assert!(state.live[&bot_id].inspector_events.back().unwrap().contains("TOOL_CALL Bash"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn model_options_cover_codex_grok_and_api_providers_with_default_first() {
        let dir = std::env::temp_dir().join(format!("kbot-modopt-{}-{}", std::process::id(), now_secs()));
        let state = AppState::new(Store::new(dir.clone()));

        let codex = BotConfig { engine: RuntimeKind::Codex, ..BotConfig::default() };
        let codex_opts = state.model_options(&codex).unwrap();
        assert_eq!(codex_opts[0].0, "default");
        assert!(codex_opts[0].1.contains("GPT-5.3 Codex"));

        let grok = BotConfig { engine: RuntimeKind::Grok, ..BotConfig::default() };
        let grok_opts = state.model_options(&grok).unwrap();
        assert_eq!(grok_opts[0].0, "default");
        assert!(grok_opts[0].1.contains("Grok 4"));

        let api = BotConfig { engine: RuntimeKind::Api, api_provider: Some("openrouter".into()), ..BotConfig::default() };
        let api_opts = state.model_options(&api).unwrap();
        assert_eq!(api_opts[0].0, "default");
        assert!(api_opts[0].1.contains("anthropic/claude-sonnet-4"));

        let _ = std::fs::remove_dir_all(dir);
    }
}
