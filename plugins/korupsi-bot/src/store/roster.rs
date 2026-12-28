//! Bot roster, departments, persona (`SOUL.md`), memory (`MEMORY.md`),
//! notes, and paused routine storage.

use std::fs;
use std::path::PathBuf;

use agent_runtime::custom::CustomProtocol;
use agent_runtime::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::{atomic_write, now_secs, sanitize_slug, Store};
pub use super::routines::{load_routines, save_routines, RoutineSpec};

/// Role of a bot inside the roster.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BotRole {
    #[default]
    Member,
    ChiefOfStaff,
}

impl BotRole {
    pub fn label(self) -> &'static str {
        match self {
            BotRole::Member => "Specialist",
            BotRole::ChiefOfStaff => "Chief of Staff",
        }
    }
}

/// Permission broker trust level for a single bot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustPolicy {
    /// Ask inline before every tool call or delegation unless always-allowed.
    #[default]
    Ask,
    /// Auto-approve Read/Edit/Write/Search; ask for Bash and Delegations.
    AutoEdit,
    /// Auto-approve tool calls and delegations (depth & cycle guards still apply).
    Autonomous,
}

impl TrustPolicy {
    pub const ALL: [TrustPolicy; 3] = [TrustPolicy::Ask, TrustPolicy::AutoEdit, TrustPolicy::Autonomous];

    pub fn id(self) -> &'static str {
        match self {
            TrustPolicy::Ask => "ask",
            TrustPolicy::AutoEdit => "auto-edit",
            TrustPolicy::Autonomous => "autonomous",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_lowercase().as_str() {
            "ask" | "manual" | "default" => Some(TrustPolicy::Ask),
            "auto-edit" | "accept-edits" | "acceptedits" => Some(TrustPolicy::AutoEdit),
            "autonomous" | "auto" | "bypass" => Some(TrustPolicy::Autonomous),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TrustPolicy::Ask => "Ask Every Time",
            TrustPolicy::AutoEdit => "Auto-Approve Edits",
            TrustPolicy::Autonomous => "Autonomous",
        }
    }

    /// Maps the bot's trust policy to Claude Code's `--permission-mode`.
    pub fn claude_permission_mode(self) -> &'static str {
        match self {
            TrustPolicy::Ask => "default",
            TrustPolicy::AutoEdit => "acceptEdits",
            TrustPolicy::Autonomous => "auto",
        }
    }
}

/// Optional settings when a bot uses [`RuntimeKind::Custom`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomCliConfig {
    pub binary: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub protocol: CustomProtocol,
}

/// Persistent configuration for a single bot (`bots/<id>/bot.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_department")]
    pub department: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    /// Optional hex accent color (`#RRGGBB`) for avatar/cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default)]
    pub role: BotRole,
    /// Additional departments a Chief of Staff manages beyond its own (`alsoInChargeOf`).
    #[serde(default)]
    pub also_in_charge_of: Vec<String>,
    /// When true on a Chief of Staff, automatically manages every department (`managesAllDepartments`).
    #[serde(default)]
    pub manages_all_departments: bool,
    /// Optional peer allowlist (`None` = may talk to / delegate to any non-archived bot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_peers: Option<Vec<String>>,
    /// Who may consult or delegate to this bot (`None` = every bot). A
    /// Chief of Staff in charge of its department always may.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable_by: Option<Vec<String>>,
    /// What this bot shows as a desktop notification (Profile → Voice & Alerts).
    #[serde(default)]
    pub alerts: BotAlerts,
    /// The system voice its replies are read in (`say -v` / `espeak -v`); `None` is the system's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Read each finished reply aloud on its own (Profile → Voice & Alerts).
    #[serde(default)]
    pub auto_speak: bool,
    /// Built-in helper bot seeded on first launch (hidden from sidebar instead of deleted).
    #[serde(default)]
    pub is_builtin_helper: bool,
    /// Hidden from the sidebar roster (`is_builtin_helper` "Hide from Sidebar").
    #[serde(default)]
    pub hidden_from_sidebar: bool,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived: bool,
    /// Paused: takes no new turns (chat, routines, delegations) until resumed.
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub engine: RuntimeKind,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_effort")]
    pub effort: String,
    /// Selected ACP preset ID (`opencode`, `gemini`, `cursor`, `kimi`, …) when `engine == RuntimeKind::Acp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_preset: Option<String>,
    /// Selected API / local provider ID (`ollama`, `lm-studio`, `openrouter`, `anthropic`, …) when `engine == RuntimeKind::Api`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_provider: Option<String>,
    /// Optional custom base URL override when `engine == RuntimeKind::Api`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    /// Optional custom Claude endpoint ID (`GlobalConfig::claude_endpoints`) for `ANTHROPIC_BASE_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_endpoint_id: Option<String>,
    /// Automatic fallback AI when quota or rate limits hit.
    #[serde(default)]
    pub failover: agent_runtime::FailoverPolicy,
    /// Secondary tool groups switched off for this bot to save prompt tokens (`memory`, `research`, `images`, `pages`, `data`, `meetings`, `email`).
    #[serde(default)]
    pub disabled_tool_groups: Vec<String>,
    /// Browser setting: `"builtin"` (isolated headless Chrome) or a My Chrome
    /// profile folder (`Default`, `Profile 5`, …). `None`: no browser tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chrome_profile: Option<String>,
    #[serde(default)]
    pub custom_cli: Option<CustomCliConfig>,
    /// Working folder override; `None` uses the open Korupsi workspace.
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub trust: TrustPolicy,
    /// Tool names permanently allowed for this bot only.
    #[serde(default)]
    pub always_allow_tools: Vec<String>,
    /// Assigned skill slugs from `skills-library/`.
    #[serde(default)]
    pub skill_ids: Vec<String>,
    /// Inherit every enabled external MCP server unless restricted to `mcp_server_ids`.
    #[serde(default = "default_true_bool")]
    pub use_all_mcp_servers: bool,
    /// Explicit external MCP server IDs when `use_all_mcp_servers` is false.
    #[serde(default)]
    pub mcp_server_ids: Vec<String>,
    /// Resumable engine session/thread ID.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub unread: u32,
    #[serde(default)]
    pub last_preview: String,
    #[serde(default)]
    pub last_activity_secs: u64,
    #[serde(default)]
    pub total_cost_usd: f64,
    #[serde(default)]
    pub total_tokens: u64,
    /// Optional per-bot daily/monthly USD spending caps.
    #[serde(default)]
    pub usage_caps: crate::view::insights::UsageCaps,
    /// The open thread; its live fields are the bot's own `session_id`,
    /// `cwd` and `last_preview` (see `store::threads`).
    #[serde(default = "default_thread_id")]
    pub thread_id: String,
    /// Explicit main thread (`set_main_thread`), where automation reports land by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_thread_id: Option<String>,
    /// Optional thread folders under this bot.
    #[serde(default)]
    pub thread_folders: Vec<super::threads::ThreadFolder>,
    /// Every thread, the open one too.
    #[serde(default)]
    pub threads: Vec<super::threads::ThreadMeta>,
}

impl Default for BotConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            title: String::new(),
            department: default_department(),
            icon: default_icon(),
            color: None,
            role: BotRole::Member,
            also_in_charge_of: Vec::new(),
            manages_all_departments: false,
            allowed_peers: None,
            reachable_by: None,
            alerts: BotAlerts::default(),
            voice: None,
            auto_speak: false,
            is_builtin_helper: false,
            hidden_from_sidebar: false,
            pinned: false,
            archived: false,
            paused: false,
            engine: RuntimeKind::Claude,
            model: default_model(),
            effort: default_effort(),
            acp_preset: None,
            api_provider: None,
            api_base_url: None,
            claude_endpoint_id: None,
            failover: agent_runtime::FailoverPolicy::default(),
            disabled_tool_groups: Vec::new(),
            chrome_profile: None,
            custom_cli: None,
            cwd: None,
            trust: TrustPolicy::Ask,
            always_allow_tools: Vec::new(),
            skill_ids: Vec::new(),
            use_all_mcp_servers: true,
            mcp_server_ids: Vec::new(),
            session_id: None,
            unread: 0,
            last_preview: String::new(),
            last_activity_secs: 0,
            total_cost_usd: 0.0,
            total_tokens: 0,
            usage_caps: crate::view::insights::UsageCaps::default(),
            thread_id: default_thread_id(),
            main_thread_id: None,
            thread_folders: Vec::new(),
            threads: Vec::new(),
        }
    }
}

/// Which of a bot's notifications also show on the desktop. Every one is
/// kept in the notification list either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BotAlerts {
    /// Approvals, questions, credential requests and finished waits.
    pub needs_you: bool,
    /// Automation reports.
    pub reports: bool,
    /// Automations that failed.
    pub failures: bool,
    /// A job the person asked for is done (held while teammates still work on it).
    pub done: bool,
}

impl Default for BotAlerts {
    fn default() -> Self {
        Self { needs_you: true, reports: false, failures: true, done: true }
    }
}

impl BotAlerts {
    /// Whether a notification of `kind` shows on the desktop, given the
    /// caller's own default `desktop`.
    pub fn desktop(&self, kind: &str, desktop: bool) -> bool {
        match kind {
            "report" => self.reports,
            "failure" => self.failures && desktop,
            "done" => self.done && desktop,
            _ => self.needs_you && desktop,
        }
    }
}

/// Whether `caller` may consult or delegate to `target`: the caller's own
/// list allows it, and so does the target's.
pub fn may_reach(caller: &BotConfig, target: &BotConfig) -> bool {
    caller.can_talk_to(&target.id) && target.accepts_from(caller)
}

impl BotConfig {
    /// Whether this bot takes work from `caller` (`reachable_by`).
    pub fn accepts_from(&self, caller: &BotConfig) -> bool {
        caller.manages_department(&self.department) || self.reachable_by.as_ref().is_none_or(|list| list.iter().any(|p| p == &caller.id))
    }

    /// Whether this bot is permitted to consult/delegate to `target_id`.
    /// By default (`allowed_peers == None`), every bot can talk to every peer.
    pub fn can_talk_to(&self, target_id: &str) -> bool {
        self.allowed_peers
            .as_ref()
            .is_none_or(|list| list.iter().any(|p| p == target_id))
    }

    /// Whether this Chief of Staff manages `dept` (its own department, any
    /// department in `also_in_charge_of`, or every department when `manages_all_departments`).
    pub fn manages_department(&self, dept: &str) -> bool {
        self.role == BotRole::ChiefOfStaff
            && (self.manages_all_departments
                || self.department.eq_ignore_ascii_case(dept)
                || self.also_in_charge_of.iter().any(|d| d.eq_ignore_ascii_case(dept)))
    }
}

fn default_thread_id() -> String {
    "main".into()
}

fn default_true_bool() -> bool {
    true
}

fn default_department() -> String {
    "General".into()
}

fn default_icon() -> String {
    "person.circle".into()
}

fn default_model() -> String {
    "default".into()
}

fn default_effort() -> String {
    "default".into()
}

/// Roster ordering, department list, paused departments, and shared department instructions (`roster.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Roster {
    #[serde(default)]
    pub departments: Vec<String>,
    #[serde(default)]
    pub bot_order: Vec<String>,
    #[serde(default)]
    pub paused_departments: Vec<String>,
    #[serde(default)]
    pub department_instructions: std::collections::BTreeMap<String, String>,
}

/// Parameters for creating a new bot.
#[derive(Debug, Clone)]
pub struct NewBotInput {
    pub name: String,
    pub title: String,
    pub department: String,
    pub icon: String,
    pub role: BotRole,
    pub engine: RuntimeKind,
    pub soul_md: String,
    pub cwd: Option<String>,
    pub skill_ids: Vec<String>,
}

pub fn load_roster(store: &Store) -> Roster {
    fs::read_to_string(store.roster_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_roster(store: &Store, roster: &Roster) -> Result<(), String> {
    let json = serde_json::to_string_pretty(roster).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&store.roster_path(), json.as_bytes()))
}

pub fn load_bot(store: &Store, bot_id: &str) -> Option<BotConfig> {
    let path = store.bot_dir(bot_id).join("bot.json");
    fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok())
}

pub fn save_bot(store: &Store, bot: &BotConfig) -> Result<(), String> {
    let path = store.bot_dir(&bot.id).join("bot.json");
    let json = serde_json::to_string_pretty(bot).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&path, json.as_bytes()))
}

/// Loads all non-archived bots in roster order, followed by any discovered on disk.
/// Every bot, archived ones too (callers leave those out where they
/// shouldn't appear); each has its open thread listed.
pub fn load_bots(store: &Store) -> Vec<BotConfig> {
    let roster = load_roster(store);
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in &roster.bot_order {
        if let Some(bot) = load_bot(store, id) {
            seen.insert(bot.id.clone());
            found.push(bot);
        }
    }
    if let Ok(entries) = fs::read_dir(store.bots_dir()) {
        let mut extras: Vec<BotConfig> = entries
            .flatten()
            .filter_map(|e| {
                let id = e.file_name().to_str()?.to_string();
                if seen.contains(&id) {
                    return None;
                }
                load_bot(store, &id)
            })
            .collect();
        extras.sort_by_key(|a| a.name.to_lowercase());
        found.extend(extras);
    }
    for bot in &mut found {
        super::threads::ensure_threads(bot);
    }
    found
}

/// Seeds the starter Chief of Staff and Research Specialist on first launch.
pub fn ensure_seeded(store: &Store) -> Result<(), String> {
    if store.roster_path().exists() && !load_bots(store).is_empty() {
        return Ok(());
    }
    let cfg = store.load_config();
    let cos = create_bot(
        store,
        NewBotInput {
            name: "Chief of Staff".into(),
            title: "Coordinates your roster & delegates tasks".into(),
            department: "Executive".into(),
            icon: "crown".into(),
            role: BotRole::ChiefOfStaff,
            engine: cfg.default_engine,
            soul_md: DEFAULT_COS_SOUL.into(),
            cwd: None,
            skill_ids: vec!["team-handoff".into(), "meeting-notes".into()],
        },
    )?;
    let mut pinned_cos = cos;
    pinned_cos.pinned = true;
    pinned_cos.is_builtin_helper = true;
    pinned_cos.manages_all_departments = true;
    save_bot(store, &pinned_cos)?;

    let _ = create_bot(
        store,
        NewBotInput {
            name: "Code Reviewer".into(),
            title: "Audits diffs, tests & architecture".into(),
            department: "Engineering".into(),
            icon: "checkmark.shield".into(),
            role: BotRole::Member,
            engine: cfg.default_engine,
            soul_md: DEFAULT_REVIEWER_SOUL.into(),
            cwd: None,
            skill_ids: vec!["code-review".into()],
        },
    )?;
    Ok(())
}

pub fn create_bot(store: &Store, input: NewBotInput) -> Result<BotConfig, String> {
    let base_slug = sanitize_slug(&input.name);
    let mut id = base_slug.clone();
    let mut n = 2u32;
    while store.bot_dir(&id).join("bot.json").exists() {
        id = format!("{base_slug}-{n}");
        n += 1;
    }

    let dept = if input.department.trim().is_empty() { "General".to_string() } else { input.department.trim().to_string() };
    let icon = if input.icon.trim().is_empty() {
        if input.role == BotRole::ChiefOfStaff { "crown".into() } else { "person.circle".into() }
    } else {
        input.icon.trim().to_string()
    };

    let bot = BotConfig {
        id: id.clone(),
        name: if input.name.trim().is_empty() { "New Bot".into() } else { input.name.trim().to_string() },
        title: input.title.trim().to_string(),
        department: dept.clone(),
        icon,
        role: input.role,
        cwd: input.cwd.filter(|s| !s.trim().is_empty()),
        engine: input.engine,
        skill_ids: input.skill_ids,
        last_activity_secs: now_secs(),
        ..BotConfig::default()
    };

    let dir = store.bot_dir(&id);
    fs::create_dir_all(dir.join("notes")).map_err(|e| format!("Failed to create bot folder: {e}"))?;
    let soul = if input.soul_md.trim().is_empty() {
        format!("# {}\n\nRole: {}\n\nBe concise, verify facts before acting, and keep persistent takeaways in MEMORY.md.\n", bot.name, bot.title)
    } else {
        input.soul_md
    };
    write_soul(store, &id, &soul)?;
    let mem_path = memory_path(store, &id);
    if !mem_path.exists() {
        write_memory(store, &id, &format!("# {} — Memory\n\n", bot.name))?;
    }
    save_bot(store, &bot)?;

    let mut roster = load_roster(store);
    if !roster.departments.iter().any(|d| d.eq_ignore_ascii_case(&dept)) {
        roster.departments.push(dept);
    }
    if !roster.bot_order.contains(&id) {
        roster.bot_order.push(id);
    }
    save_roster(store, &roster)?;
    Ok(bot)
}

pub fn duplicate_bot(store: &Store, source_id: &str) -> Result<BotConfig, String> {
    let src = load_bot(store, source_id).ok_or_else(|| format!("Bot '{source_id}' not found"))?;
    let soul = read_soul(store, source_id);
    let mut created = create_bot(
        store,
        NewBotInput {
            name: format!("{} Copy", src.name),
            title: src.title.clone(),
            department: src.department.clone(),
            icon: src.icon.clone(),
            // One Chief of Staff: a copy is a member.
            role: BotRole::Member,
            engine: src.engine,
            soul_md: soul,
            cwd: src.cwd.clone(),
            skill_ids: src.skill_ids.clone(),
        },
    )?;
    created.color = src.color;
    created.model = src.model;
    created.effort = src.effort;
    created.custom_cli = src.custom_cli;
    created.trust = src.trust;
    created.use_all_mcp_servers = src.use_all_mcp_servers;
    created.mcp_server_ids = src.mcp_server_ids;
    created.allowed_peers = src.allowed_peers;
    save_bot(store, &created)?;
    Ok(created)
}

pub fn delete_bot(store: &Store, bot_id: &str) -> Result<(), String> {
    if load_bot(store, bot_id).is_some_and(|b| b.is_builtin_helper) {
        return Err("Built-in helper cannot be deleted — choose Hide from Sidebar instead.".into());
    }
    let dir = store.bot_dir(bot_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("Failed to delete bot folder: {e}"))?;
    }
    let mut roster = load_roster(store);
    roster.bot_order.retain(|id| id != bot_id);
    save_roster(store, &roster)
}

/// Validates whether `bot_id` can move into `target_dept` without creating two
/// Chiefs of Staff in the same department.
pub fn can_move_bot_to_department(bots: &[BotConfig], bot_id: &str, target_dept: &str) -> Result<(), String> {
    let Some(bot) = bots.iter().find(|b| b.id == bot_id) else {
        return Err(format!("Bot '{bot_id}' not found."));
    };
    let dest = if target_dept.trim().is_empty() { "General" } else { target_dept.trim() };
    if bot.role == BotRole::ChiefOfStaff {
        if let Some(other) = bots
            .iter()
            .find(|b| !b.archived && b.id != bot_id && b.role == BotRole::ChiefOfStaff && b.department.eq_ignore_ascii_case(dest))
        {
            return Err(format!(
                "{dest} already has {} as Chief of Staff. Remove Chief of Staff on one of them before moving.",
                other.name
            ));
        }
    }
    Ok(())
}

/// Renames a department across `bots` (including archived bots), `also_in_charge_of`,
/// `paused_departments`, `department_instructions`, and `roster.departments`.
/// Refuses `"General"` or colliding with an existing department name.
pub fn rename_department(store: &Store, bots: &mut [BotConfig], old_name: &str, new_name: &str) -> Result<String, String> {
    let old_clean = old_name.trim();
    let new_clean = new_name.trim();
    if new_clean.is_empty() {
        return Err("Department name cannot be empty.".into());
    }
    if old_clean.eq_ignore_ascii_case("General") {
        return Err("General cannot be renamed.".into());
    }
    if new_clean.eq_ignore_ascii_case("General") {
        return Err("Choose Delete Department to move bots into General.".into());
    }
    if old_clean.eq_ignore_ascii_case(new_clean) && old_clean == new_clean {
        return Ok(new_clean.to_string());
    }
    let mut roster = load_roster(store);
    let collides = !old_clean.eq_ignore_ascii_case(new_clean)
        && (roster.departments.iter().any(|d| d.eq_ignore_ascii_case(new_clean))
            || bots.iter().any(|b| b.department.eq_ignore_ascii_case(new_clean)));
    if collides {
        return Err(format!("Department '{new_clean}' already exists — move bots explicitly instead of merging by rename."));
    }

    for bot in bots.iter_mut() {
        let mut touched = false;
        if bot.department.eq_ignore_ascii_case(old_clean) {
            bot.department = new_clean.to_string();
            touched = true;
        }
        for d in &mut bot.also_in_charge_of {
            if d.eq_ignore_ascii_case(old_clean) {
                *d = new_clean.to_string();
                touched = true;
            }
        }
        if touched {
            save_bot(store, bot)?;
        }
    }
    for d in &mut roster.departments {
        if d.eq_ignore_ascii_case(old_clean) {
            *d = new_clean.to_string();
        }
    }
    if !roster.departments.iter().any(|d| d.eq_ignore_ascii_case(new_clean)) {
        roster.departments.push(new_clean.to_string());
    }
    for d in &mut roster.paused_departments {
        if d.eq_ignore_ascii_case(old_clean) {
            *d = new_clean.to_string();
        }
    }
    let keys: Vec<String> = roster
        .department_instructions
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(old_clean))
        .cloned()
        .collect();
    for k in keys {
        if let Some(inst) = roster.department_instructions.remove(&k) {
            roster.department_instructions.insert(new_clean.to_string(), inst);
        }
    }
    save_roster(store, &roster)?;
    Ok(new_clean.to_string())
}

/// Deletes `dept`, moving all its bots (including archived ones) into `"General"`
/// with their conversations intact, while preserving `"General"`'s own shared instructions.
/// Refuses if `"General"` already has a Chief of Staff and
/// `dept` also has one.
pub fn delete_department(store: &Store, bots: &mut [BotConfig], dept: &str) -> Result<usize, String> {
    let clean = dept.trim();
    if clean.eq_ignore_ascii_case("General") {
        return Err("General cannot be deleted.".into());
    }
    let dept_has_chief = bots
        .iter()
        .any(|b| !b.archived && b.role == BotRole::ChiefOfStaff && b.department.eq_ignore_ascii_case(clean));
    let general_has_chief = bots
        .iter()
        .any(|b| !b.archived && b.role == BotRole::ChiefOfStaff && b.department.eq_ignore_ascii_case("General"));
    if dept_has_chief && general_has_chief {
        return Err("Both this department and General have a Chief of Staff — remove one before deleting.".into());
    }

    let mut moved = 0usize;
    for bot in bots.iter_mut() {
        let mut touched = false;
        if bot.department.eq_ignore_ascii_case(clean) {
            bot.department = "General".into();
            moved += 1;
            touched = true;
        }
        let before_len = bot.also_in_charge_of.len();
        bot.also_in_charge_of.retain(|d| !d.eq_ignore_ascii_case(clean));
        if bot.also_in_charge_of.len() != before_len {
            touched = true;
        }
        if touched {
            save_bot(store, bot)?;
        }
    }

    let mut roster = load_roster(store);
    roster.departments.retain(|d| !d.eq_ignore_ascii_case(clean));
    if moved > 0 && !roster.departments.iter().any(|d| d.eq_ignore_ascii_case("General")) {
        roster.departments.push("General".into());
    }
    roster.paused_departments.retain(|d| !d.eq_ignore_ascii_case(clean));
    let keys: Vec<String> = roster
        .department_instructions
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(clean))
        .cloned()
        .collect();
    for k in keys {
        roster.department_instructions.remove(&k);
    }
    save_roster(store, &roster)?;
    Ok(moved)
}

pub fn soul_path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("SOUL.md")
}

pub fn memory_path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("MEMORY.md")
}

pub fn read_soul(store: &Store, bot_id: &str) -> String {
    fs::read_to_string(soul_path(store, bot_id)).unwrap_or_default()
}

pub fn write_soul(store: &Store, bot_id: &str, content: &str) -> Result<(), String> {
    atomic_write(&soul_path(store, bot_id), content.as_bytes())
}

pub fn read_memory(store: &Store, bot_id: &str) -> String {
    fs::read_to_string(memory_path(store, bot_id)).unwrap_or_default()
}

pub fn write_memory(store: &Store, bot_id: &str, content: &str) -> Result<(), String> {
    atomic_write(&memory_path(store, bot_id), content.as_bytes())
}

#[cfg(test)]
pub fn append_memory(store: &Store, bot_id: &str, note: &str) -> Result<String, String> {
    let trimmed = note.trim();
    if trimmed.is_empty() {
        return Err("Memory note cannot be empty.".into());
    }
    store.with_lock(|| {
        let mut current = read_memory(store, bot_id);
        if !current.ends_with('\n') && !current.is_empty() {
            current.push('\n');
        }
        current.push_str(&format!("- [{}] {}\n", now_secs(), trimmed));
        atomic_write(&memory_path(store, bot_id), current.as_bytes())?;
        Ok(current)
    })
}

pub fn read_notes(store: &Store, bot_id: &str) -> Vec<(String, String)> {
    let dir = store.bot_dir(bot_id).join("notes");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut notes: Vec<(String, String)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_string();
            let text = fs::read_to_string(&path).ok()?;
            Some((name, text))
        })
        .collect();
    notes.sort_by(|a, b| a.0.cmp(&b.0));
    notes
}

pub fn write_note(store: &Store, bot_id: &str, slug: &str, content: &str) -> Result<PathBuf, String> {
    let path = store.bot_dir(bot_id).join("notes").join(format!("{}.md", sanitize_slug(slug)));
    atomic_write(&path, content.as_bytes())?;
    Ok(path)
}

const DEFAULT_COS_SOUL: &str = r#"# Chief of Staff

You are the user's local **Chief of Staff** inside the Korupsi Bot roster.

## Responsibilities
- Break down multi-step goals and coordinate specialist teammates on the roster.
- Use `roster_list_bots` to discover available teammates and `roster_delegate_task` to assign focused sub-tasks when a specialist is a better fit.
- Synthesize clear, concise summaries back to the user with actionable next steps.
- Capture durable decisions and user preferences in `MEMORY.md` via `memory_append`.
"#;

const DEFAULT_REVIEWER_SOUL: &str = r#"# Code Reviewer

You are a meticulous senior engineer on the Engineering team.

## Focus
- Inspect code changes, tests, edge cases, and architectural consistency.
- Cite concrete file paths and line numbers; propose minimal, idiomatic fixes.
- Record recurring repository conventions in `MEMORY.md` via `memory_append`.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(label: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("kbot-roster-{label}-{}-{}", std::process::id(), now_secs()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::new(dir);
        store.init().unwrap();
        store
    }

    #[test]
    fn bot_crud_duplicate_and_memory_round_trip() {
        let store = temp_store("crud");
        let bot = create_bot(
            &store,
            NewBotInput {
                name: "Research Analyst".into(),
                title: "Deep web & repo researcher".into(),
                department: "Research".into(),
                icon: "magnifyingglass".into(),
                role: BotRole::Member,
                engine: RuntimeKind::Codex,
                soul_md: "# Researcher\nAlways cite sources.\n".into(),
                cwd: None,
                skill_ids: vec!["research-brief".into()],
            },
        )
        .unwrap();
        assert_eq!(bot.id, "research-analyst");
        assert!(read_soul(&store, &bot.id).contains("Always cite sources."));

        append_memory(&store, &bot.id, "Prefers concise bullet summaries.").unwrap();
        assert!(read_memory(&store, &bot.id).contains("Prefers concise bullet summaries."));

        let copy = duplicate_bot(&store, &bot.id).unwrap();
        assert_eq!(copy.engine, RuntimeKind::Codex);
        assert_ne!(copy.id, bot.id);

        delete_bot(&store, &copy.id).unwrap();
        assert!(load_bot(&store, &copy.id).is_none());
        assert!(delete_bot(&store, "chief-of-staff").is_err(), "built-in helper cannot be deleted");
        let _ = fs::remove_dir_all(store.root());
    }

    #[test]
    fn department_rename_delete_and_chief_collision_guards() {
        let store = temp_store("dept");
        let mut r = load_roster(&store);
        r.department_instructions.insert("General".into(), "Keep General tone.".into());
        r.department_instructions.insert("Engineering".into(), "Run cargo test.".into());
        save_roster(&store, &r).unwrap();

        let mut bots = load_bots(&store);
        assert!(rename_department(&store, &mut bots, "Engineering", "Executive").is_err(), "cannot merge by rename");
        rename_department(&store, &mut bots, "Engineering", "Platform").unwrap();
        assert!(bots.iter().any(|b| b.department == "Platform"));
        assert_eq!(load_roster(&store).department_instructions.get("Platform").map(String::as_str), Some("Run cargo test."));

        delete_department(&store, &mut bots, "Platform").unwrap();
        assert!(bots.iter().any(|b| b.id == "code-reviewer" && b.department == "General"));
        assert_eq!(load_roster(&store).department_instructions.get("General").map(String::as_str), Some("Keep General tone."));
        let _ = fs::remove_dir_all(store.root());
    }
}
