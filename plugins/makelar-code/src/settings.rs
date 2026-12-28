//! Settings loader for Claude Code: reads from workspace (.korupsi/settings.json,.
//! vscode/settings.json) and user configuration (Antigravity IDE, Korupsi, or Code settings).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use crate::agent::kind::EngineKind;
use serde_json::Value;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ClaudeSettings {
    /// Environment variables to pass to the claude process (e.g. ANTHROPIC_API_KEY, ANTHROPIC_MODEL, ANTHROPIC_BASE_URL).
    pub env: Vec<(String, String)>,
    /// Selected model (e.g. "deepseek-v4-pro[1m]" or "claude-3-5-sonnet").
    pub selected_model: Option<String>,
    /// Custom CLI flags passed to `claude`.
    pub custom_flags: Vec<String>,
    /// Custom path to the `claude` executable.
    pub custom_path: Option<PathBuf>,
    /// `claudeCode.allowDangerouslySkipPermissions`: offer the Bypass
    /// permissions mode.
    pub allow_bypass: bool,
    /// `claudeCode.initialPermissionMode`: the mode a new conversation starts in.
    pub initial_permission_mode: Option<String>,
    /// How the panel looks and sends (the extension's settings of the same names).
    pub ui: UiSettings,
    /// `makelarCode.engine`: the engine a new conversation runs on.
    pub engine: EngineKind,
    /// `makelarCode.failoverEngine`: where a conversation goes on when its
    /// engine hits a usage or rate limit; `None` stops there.
    pub failover_engine: Option<EngineKind>,
}

/// `makelarCode.engine` ("claude", "grok", "pi"), flat or nested; None
/// when unset or unknown.
pub fn engine_setting(value: &Value) -> Option<EngineKind> {
    value
        .get("makelarCode.engine")
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("engine")))
        .and_then(Value::as_str)
        .and_then(EngineKind::from_id)
}

/// `makelarCode.failoverEngine` ("codex", "api", "acp:opencode"…), flat or
/// nested; None when unset or unknown.
pub fn failover_setting(value: &Value) -> Option<EngineKind> {
    value
        .get("makelarCode.failoverEngine")
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("failoverEngine")))
        .and_then(Value::as_str)
        .and_then(EngineKind::from_id)
}

/// The extension's display and composer settings, with its defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct UiSettings {
    /// `useCtrlEnterToSend`: ⌘↩ sends, ↩ adds a line.
    pub send_with_command_return: bool,
    /// `attachOpenFile` / `attachSelection`: the composer's context chip.
    pub attach_open_file: bool,
    pub attach_selection: bool,
    /// `focusView`: only prompts and replies, at start.
    pub focus_view: bool,
    /// `showMessageTimestamps`: times, and a line where the day changes.
    pub show_timestamps: bool,
    /// `scrollToBottomOnSend`.
    pub scroll_on_send: bool,
    /// `spinnerVerbs`: words shown while Claude works; `replace` drops the
    /// built-in "Working".
    pub spinner_verbs: Vec<String>,
    pub spinner_replace: bool,
    /// `autosave`: save open files before Claude reads or writes them.
    pub autosave: bool,
    /// `archiveInactiveSessions`: archive a conversation after this many
    /// days without activity (0: never).
    pub archive_after_days: u64,
    /// `continueAfterReload`: a restored conversation goes on with the step
    /// that was interrupted.
    pub continue_after_reload: bool,
    /// `usePythonEnvironment`: Claude runs with the workspace's virtualenv.
    pub use_python_env: bool,
    /// `respectGitIgnore`: "@" leaves out what `.gitignore` ignores.
    pub respect_gitignore: bool,
    /// `claudeProcessWrapper`: runs `claude` through this executable.
    pub process_wrapper: Option<String>,
    /// `disableLoginPrompt`: never ask to sign in (signed in another way).
    pub disable_login_prompt: bool,
    /// `hideOnboarding`.
    pub hide_onboarding: bool,
    /// `notifications`: OS notification & dock badge when a turn finishes or asks approval.
    pub notifications: bool,
    /// `notificationSound`: play subtle OS alert sound with desktop notifications.
    pub notification_sound: bool,
    /// `idleCompaction`: a long idle Claude chat compacts just before its
    /// prompt cache expires (idle_compact.rs). Off by default:
    /// each one is a call to Claude.
    pub idle_compaction: bool,
    /// `sessionBudgetUsd`: warn once when a session reaches this USD estimate (0 = off).
    pub session_budget_usd: f64,
    /// `suggestNextPrompt`: after a turn, a small model suggests the next
    /// message, shown greyed in the empty composer (Tab takes it). Off by
    /// default: each one is a call to Claude.
    pub suggest_next_prompt: bool,
    /// `makelarCode.keepAwake`: the computer doesn't idle-sleep while a
    /// turn runs (the host holds it awake). On by default.
    pub keep_awake: bool,
    /// `makelarCode.linked.allow`: what a task sent to a linked computer may
    /// do there besides edits, as permission rules.
    pub linked_allow: Vec<String>,
    /// `makelarCode.voice.engine` isn't the system's dictation: the host
    /// records the microphone and the text comes from here.
    pub voice_record: bool,
    /// `makelarCode.removeAgentCredits`: *Merge PR* drops agents'
    /// `Co-Authored-By:` trailers from the squash commit. Off
    /// by default.
    pub remove_agent_credits: bool,
    /// `makelarCode.activityProfile`: "batterySaver" holds scheduled tasks
    /// on battery and slows background checks.
    pub activity_profile: crate::diagnostics::ActivityProfile,
    /// `makelarCode.resizeImages`: attached images over 2000 px are made
    /// smaller before they're sent. On by default.
    pub resize_images: bool,
    /// `makelarCode.threadDetailsHidden`: rows the thread details card
    /// leaves out (`THREAD_ROWS` ids).
    pub thread_rows_hidden: Vec<String>,
}

/// The thread details card's rows: (id, title).
pub const THREAD_ROWS: &[(&str, &str)] = &[
    ("branch", "Worktree and branch"),
    ("pr", "Pull request"),
    ("links", "Linked issues and PRs"),
    ("servers", "Dev servers"),
    ("usage", "Usage limit"),
];

impl Default for UiSettings {
    fn default() -> Self {
        UiSettings {
            send_with_command_return: false,
            attach_open_file: true,
            attach_selection: true,
            focus_view: false,
            show_timestamps: true,
            scroll_on_send: true,
            spinner_verbs: Vec::new(),
            spinner_replace: false,
            autosave: true,
            archive_after_days: 14,
            continue_after_reload: true,
            use_python_env: true,
            respect_gitignore: true,
            process_wrapper: None,
            disable_login_prompt: false,
            hide_onboarding: false,
            notifications: true,
            notification_sound: true,
            suggest_next_prompt: false,
            idle_compaction: false,
            session_budget_usd: 0.0,
            keep_awake: true,
            linked_allow: Vec::new(),
            voice_record: false,
            remove_agent_credits: false,
            activity_profile: crate::diagnostics::ActivityProfile::Normal,
            resize_images: true,
            thread_rows_hidden: Vec::new(),
        }
    }
}

/// `makelarCode.claude.<key>`, flat or nested.
fn makelar_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(&format!("makelarCode.claude.{key}"))
        .or_else(|| value.get("makelarCode.claude").and_then(|n| n.get(key)))
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("claude")).and_then(|n| n.get(key)))
}

/// `claudeCode.<key>`, flat or nested: what the Claude Code plugin reads.
fn legacy_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(&format!("claudeCode.{key}")).or_else(|| value.get("claudeCode").and_then(|n| n.get(key)))
}

/// A top-level `makelarCode.<key>` setting, flat or nested.
pub fn makelar_root_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(&format!("makelarCode.{key}"))
        .or_else(|| value.get("makelarCode").and_then(|n| n.get(key)))
}

/// `makelarCode.worktree.<key>`: flat, or nested under `makelarCode.worktree`
/// or `makelarCode` ▸ `worktree`.
fn worktree_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(&format!("makelarCode.worktree.{key}"))
        .or_else(|| value.get("makelarCode.worktree").and_then(|n| n.get(key)))
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("worktree")).and_then(|n| n.get(key)))
}

/// Where new worktrees go and what their branches are called
/// (`makelarCode.worktree.location` / `.branchPrefix`); the workspace's
/// settings win over the user's.
pub fn worktree_config(workspace: Option<&str>) -> crate::worktree::Config {
    let mut config = crate::worktree::Config::default();
    for path in candidate_paths(workspace) {
        let Some(value) = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        worktree_apply(&value, &mut config);
    }
    config
}

fn worktree_apply(value: &Value, config: &mut crate::worktree::Config) {
    if let Some(location) = worktree_key(value, "location").and_then(Value::as_str) {
        config.location = Some(location.trim().to_string()).filter(|l| !l.is_empty());
    }
    if let Some(prefix) = worktree_key(value, "branchPrefix").and_then(Value::as_str) {
        config.branch_prefix = Some(prefix.trim().to_string());
    }
}

/// `makelarCode.textGen.<key>`: flat, or nested under `makelarCode.textGen`
/// or `makelarCode` ▸ `textGen`.
fn textgen_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value
        .get(&format!("makelarCode.textGen.{key}"))
        .or_else(|| value.get("makelarCode.textGen").and_then(|n| n.get(key)))
        .or_else(|| value.get("makelarCode").and_then(|n| n.get("textGen")).and_then(|n| n.get(key)))
}

/// Voice input (`makelarCode.voice.*`); the workspace's
/// settings win over the user's.
pub fn voice_config(workspace: Option<&str>) -> crate::voice::Config {
    let mut config = crate::voice::Config::default();
    for path in candidate_paths(workspace) {
        let Some(value) = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        crate::voice::apply(&value, &mut config);
    }
    config
}

/// The text generator and its style instructions (`makelarCode.textGen.*`);
/// the workspace's settings win over the user's.
pub fn textgen_config(workspace: Option<&str>) -> crate::textgen::Config {
    let mut config = crate::textgen::Config::default();
    for path in candidate_paths(workspace) {
        let Some(value) = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
        textgen_apply(&value, &mut config);
    }
    config
}

fn textgen_apply(value: &Value, config: &mut crate::textgen::Config) {
    if let Some(p) = textgen_key(value, "provider").and_then(Value::as_str).and_then(crate::textgen::Provider::from_id) {
        config.provider = p;
    }
    let text = |key: &str, slot: &mut String| {
        if let Some(t) = textgen_key(value, key).and_then(Value::as_str) {
            *slot = t.trim().to_string();
        }
    };
    text("model", &mut config.model);
    text("titleInstructions", &mut config.title_style);
    text("commitInstructions", &mut config.commit_style);
    text("prInstructions", &mut config.pr_style);
    text("branchInstructions", &mut config.branch_style);
    if let Some(b) = textgen_key(value, "autoTitles").and_then(Value::as_bool) {
        config.auto_titles = b;
    }
}

/// A Claude engine setting: Makelar Code's own key, else the Claude Code
/// plugin's, so its users keep their settings.
pub fn claude_key<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    makelar_key(value, key).or_else(|| legacy_key(value, key))
}

impl UiSettings {
    fn apply(&mut self, value: &Value) {
        let get = |key: &str| claude_key(value, key);
        let get_any = |key: &str| makelar_root_key(value, key).or_else(|| claude_key(value, key));
        let flag = |key: &str, slot: &mut bool| {
            if let Some(b) = get(key).and_then(Value::as_bool) {
                *slot = b;
            }
        };
        flag("useCtrlEnterToSend", &mut self.send_with_command_return);
        flag("attachOpenFile", &mut self.attach_open_file);
        flag("attachSelection", &mut self.attach_selection);
        flag("focusView", &mut self.focus_view);
        flag("showMessageTimestamps", &mut self.show_timestamps);
        flag("scrollToBottomOnSend", &mut self.scroll_on_send);
        flag("autosave", &mut self.autosave);
        flag("continueAfterReload", &mut self.continue_after_reload);
        flag("usePythonEnvironment", &mut self.use_python_env);
        flag("respectGitIgnore", &mut self.respect_gitignore);
        flag("disableLoginPrompt", &mut self.disable_login_prompt);
        flag("hideOnboarding", &mut self.hide_onboarding);
        if let Some(b) = get_any("notifications").and_then(Value::as_bool) {
            self.notifications = b;
        }
        if let Some(b) = get_any("notificationSound").and_then(Value::as_bool) {
            self.notification_sound = b;
        }
        if let Some(b) = get_any("suggestNextPrompt").and_then(Value::as_bool) {
            self.suggest_next_prompt = b;
        }
        if let Some(b) = get_any("idleCompaction").and_then(Value::as_bool) {
            self.idle_compaction = b;
        }
        if let Some(list) = get_any("threadDetailsHidden").and_then(Value::as_array) {
            self.thread_rows_hidden = list.iter().filter_map(Value::as_str).map(String::from).collect();
        }
        if let Some(b) = get_any("resizeImages").and_then(Value::as_bool) {
            self.resize_images = b;
        }
        if let Some(p) = get_any("activityProfile").and_then(Value::as_str) {
            self.activity_profile = crate::diagnostics::ActivityProfile::from_setting(p);
        }
        if let Some(b) = get_any("removeAgentCredits").and_then(Value::as_bool) {
            self.remove_agent_credits = b;
        }
        if let Some(b) = get_any("keepAwake").and_then(Value::as_bool) {
            self.keep_awake = b;
        }
        let linked = value.get("makelarCode.linked.allow").or_else(|| makelar_root_key(value, "linked").and_then(|l| l.get("allow")));
        if let Some(list) = linked.and_then(Value::as_array) {
            self.linked_allow = list.iter().filter_map(Value::as_str).map(String::from).collect();
        }
        if let Some(engine) = crate::voice::engine_in(value) {
            self.voice_record = engine != crate::voice::Engine::System;
        }
        if let Some(usd) = get_any("sessionBudgetUsd").and_then(Value::as_f64) {
            self.session_budget_usd = usd.max(0.0);
        }
        if let Some(wrapper) = get("claudeProcessWrapper") {
            self.process_wrapper = wrapper.as_str().map(str::trim).filter(|w| !w.is_empty()).map(String::from);
        }
        if let Some(days) = get("archiveInactiveSessions").and_then(Value::as_f64) {
            self.archive_after_days = days.max(0.0) as u64;
        }
        // `{"mode": "append" | "replace", "verbs": [...]}`, or just the list.
        if let Some(verbs) = get("spinnerVerbs") {
            let list = verbs.get("verbs").unwrap_or(verbs);
            if let Some(list) = list.as_array() {
                self.spinner_verbs = list.iter().filter_map(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(String::from).collect();
            }
            self.spinner_replace = verbs.get("mode").and_then(Value::as_str) == Some("replace");
        }
    }
}

impl ClaudeSettings {
    /// Loads settings for the given workspace, merging user-level settings
    /// with workspace-level overrides.
    pub fn load(workspace: Option<&str>) -> Self {
        let mut env_map: HashMap<String, String> = HashMap::new();
        let mut selected_model: Option<String> = None;
        let mut custom_flags: Vec<String> = Vec::new();
        let mut custom_path: Option<PathBuf> = None;
        let mut modes = ModeSettings::default();
        let mut ui = UiSettings::default();
        let mut engine = EngineKind::default();
        let mut failover_engine = None;

        for value in setting_values(workspace) {
            Self::apply_value(&value, &mut env_map, &mut selected_model, &mut custom_flags, &mut custom_path);
            modes.apply(&value);
            ui.apply(&value);
            engine = engine_setting(&value).unwrap_or(engine);
            failover_engine = failover_setting(&value).or(failover_engine);
        }

        // If selected_model is not explicitly set, but ANTHROPIC_MODEL is present in env,
        // use ANTHROPIC_MODEL as the selected model.
        if selected_model.is_none() {
            if let Some(m) = env_map.get("ANTHROPIC_MODEL") {
                if !m.trim().is_empty() {
                    selected_model = Some(m.trim().to_string());
                }
            }
        }

        let mut env: Vec<(String, String)> = env_map.into_iter().collect();
        env.sort_by(|a, b| a.0.cmp(&b.0));

        ClaudeSettings {
            env,
            selected_model,
            custom_flags,
            custom_path,
            allow_bypass: modes.allow_bypass,
            initial_permission_mode: modes.initial,
            ui,
            engine,
            failover_engine,
        }
    }

    /// Parses flat keys ("makelarCode.claude.environmentVariables") and
    /// nested objects ("makelarCode": { "claude": { ... } }), and the same
    /// under the Claude Code plugin's "claudeCode".
    pub fn apply_value(
        value: &Value,
        env_map: &mut HashMap<String, String>,
        selected_model: &mut Option<String>,
        custom_flags: &mut Vec<String>,
        custom_path: &mut Option<PathBuf>,
    ) {
        // 1. Environment variables
        if let Some(env_val) = claude_key(value, "environmentVariables") {
            parse_env(env_val, env_map);
        }

        // 2. Selected model: either name in Makelar Code's keys beats both
        // in the older ones.
        let model_val = makelar_key(value, "selectedModel")
            .or_else(|| makelar_key(value, "model"))
            .or_else(|| legacy_key(value, "selectedModel"))
            .or_else(|| legacy_key(value, "model"));
        if let Some(s) = model_val.and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                *selected_model = Some(trimmed.to_string());
            }
        }

        // 3. Custom flags
        if let Some(flags_val) = claude_key(value, "customFlags") {
            parse_flags(flags_val, custom_flags);
        }

        // 4. Custom binary path
        let path_val = claude_key(value, "path");
        if let Some(p) = path_val.and_then(Value::as_str) {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                *custom_path = Some(PathBuf::from(trimmed));
            }
        }
    }
}

/// The settings files, from lowest to highest priority: other editors',
/// Korupsi's user files, then the workspace's.
/// Every settings file's values in order, between a managed policy's
/// defaults (first) and its locked values (last).
pub fn setting_values(workspace: Option<&str>) -> Vec<Value> {
    let (defaults, locked) = crate::policy::values();
    defaults
        .into_iter()
        .chain(candidate_paths(workspace).iter().filter_map(|p| fs::read_to_string(p).ok()).filter_map(|t| serde_json::from_str(&t).ok()))
        .chain(locked)
        .collect()
}

/// This computer's own settings for the project in `workspace`:
/// over the repository's, never committed with it.
/// `~/.korupsi/projects/<folder with / as ->.json`.
pub fn project_file(workspace: &str) -> Option<PathBuf> {
    let slug: String = workspace.trim_end_matches(['/', '\\']).chars().map(|c| if matches!(c, '/' | '\\' | ':') { '-' } else { c }).collect();
    (!slug.trim_matches('-').is_empty()).then(|| korupsi_plugin_sdk::home_dir().map(|h| h.join(".korupsi/projects").join(format!("{slug}.json")))).flatten()
}

/// Where each `makelarCode.*` setting in effect comes from:
/// (key, "Policy", "Project", "Repository", "User" or "Other editor"),
/// the layer that set it last, sorted by key.
pub fn origins(workspace: Option<&str>) -> Vec<(String, &'static str)> {
    let (defaults, locked) = crate::policy::values();
    let ws_files: Vec<PathBuf> = workspace.map(|ws| vec![Path::new(ws).join(".vscode/settings.json"), Path::new(ws).join(".korupsi/settings.json")]).unwrap_or_default();
    let project = workspace.and_then(project_file);
    let editors: Vec<PathBuf> = korupsi_plugin_sdk::dirs::config_root().map(|a| vec![a.join("Code/User/settings.json"), a.join("Antigravity IDE/User/settings.json")]).unwrap_or_default();
    let label = |p: &PathBuf| -> &'static str {
        if Some(p) == project.as_ref() {
            "Project"
        } else if ws_files.contains(p) {
            "Repository"
        } else if editors.contains(p) {
            "Other editor"
        } else {
            "User"
        }
    };
    let mut layers: Vec<(&'static str, Value)> = defaults.into_iter().map(|v| ("Policy", v)).collect();
    for p in candidate_paths(workspace) {
        if let Some(v) = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            layers.push((label(&p), v));
        }
    }
    layers.extend(locked.into_iter().map(|v| ("Policy", v)));
    let mut found: std::collections::BTreeMap<String, &'static str> = std::collections::BTreeMap::new();
    for (origin, v) in layers {
        let mut keys = Vec::new();
        flat_keys(&v, "", &mut keys);
        for k in keys.into_iter().filter(|k| k.starts_with("makelarCode.")) {
            found.insert(k, origin);
        }
    }
    found.into_iter().collect()
}

/// `{"a": {"b": 1}, "a.c": 2}` → `a.b`, `a.c` (an object under a key is
/// walked; anything else is a value).
fn flat_keys(v: &Value, prefix: &str, out: &mut Vec<String>) {
    let Some(map) = v.as_object() else { return };
    for (k, child) in map {
        let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
        if child.is_object() && (key == "makelarCode" || key.starts_with("makelarCode.")) && !child.as_object().is_some_and(|o| o.is_empty()) {
            flat_keys(child, &key, out);
        } else {
            out.push(key);
        }
    }
}

pub fn candidate_paths(workspace: Option<&str>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // VS Code's and Antigravity's user settings: in the OS's settings
    // folder (Application Support, %APPDATA%, ~/.config).
    if let Some(apps) = korupsi_plugin_sdk::dirs::config_root() {
        paths.push(apps.join("Code/User/settings.json"));
        paths.push(apps.join("Antigravity IDE/User/settings.json"));
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        if cfg!(target_os = "macos") {
            paths.push(home.join("Library/Korupsi/settings.json"));
        }
        paths.push(home.join(".korupsi/settings.json"));
    }
    paths.extend(user_file());
    if let Some(ws) = workspace {
        let ws_path = Path::new(ws);
        paths.push(ws_path.join(".vscode/settings.json"));
        paths.push(ws_path.join(".korupsi/settings.json"));
        // This computer's settings for the project win over the repo's (D2).
        paths.extend(project_file(ws));
    }
    paths
}

/// Korupsi's user settings.json (Open User settings.json), the editor's
/// own on every OS.
fn user_file() -> Option<PathBuf> {
    korupsi_plugin_sdk::dirs::user_settings_file()
}

/// Saves Claude engine setting `key` (`makelarCode.claude.<key>`) where it
/// takes effect: in the highest-priority file that already sets it (a
/// workspace's would win over the user's), else the user's settings.json.
/// Returns the file written.
pub fn write_claude_key(workspace: Option<&str>, key: &str, value: &Value) -> Result<PathBuf, String> {
    let paths = candidate_paths(workspace);
    let read = |path: &Path| fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let target = paths
        .iter()
        .rev()
        .find(|path| read(path).is_some_and(|v| claude_key(&v, key).is_some()))
        .cloned()
        .or_else(user_file)
        .ok_or("No home folder to save settings in.")?;
    let text = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_string(),
        Err(e) => return Err(format!("Couldn't read {}: {e}", target.display())),
    };
    let updated = set_flat_key(&text, &format!("makelarCode.claude.{key}"), value)
        .map_err(|e| format!("Couldn't change {}: {e}", target.display()))?;
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    }
    fs::write(&target, updated).map_err(|e| format!("Couldn't save {}: {e}", target.display()))?;
    Ok(target)
}

/// Saves a cross-engine Makelar Code setting `makelarCode.<key>` where it takes
/// effect (highest-priority file already setting it, else Korupsi's user
/// `settings.json`).
pub fn write_makelar_key(workspace: Option<&str>, key: &str, value: &Value) -> Result<PathBuf, String> {
    if let Some(p) = crate::policy::active().filter(|p| p.is_locked(&format!("makelarCode.{key}"))) {
        return Err(p.locked_message());
    }
    let paths = candidate_paths(workspace);
    let read = |path: &Path| fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let target = paths
        .iter()
        .rev()
        .find(|path| read(path).is_some_and(|v| makelar_root_key(&v, key).is_some()))
        .cloned()
        .or_else(user_file)
        .ok_or("No home folder to save settings in.")?;
    let text = match fs::read_to_string(&target) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_string(),
        Err(e) => return Err(format!("Couldn't read {}: {e}", target.display())),
    };
    let updated = set_flat_key(&text, &format!("makelarCode.{key}"), value)
        .map_err(|e| format!("Couldn't change {}: {e}", target.display()))?;
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    }
    fs::write(&target, updated).map_err(|e| format!("Couldn't save {}: {e}", target.display()))?;
    Ok(target)
}

/// `text` (a JSON object) with top-level key `key` set to `value`: its
/// value replaced where it is, else the key added first. Everything else
/// stays as written (order, spacing). A flat key wins over the same
/// setting nested (`claude_key` reads it first).
pub fn set_flat_key(text: &str, key: &str, value: &Value) -> Result<String, String> {
    let parsed: Value = serde_json::from_str(text).map_err(|e| format!("it isn't valid JSON ({e})"))?;
    let object = parsed.as_object().ok_or("it isn't a JSON object")?;
    let new_value = serde_json::to_string(value).map_err(|e| e.to_string())?;
    let quoted = serde_json::to_string(key).map_err(|e| e.to_string())?;
    let updated = if object.contains_key(key) {
        let span = value_span(text, &quoted).ok_or("the setting couldn't be found in the text")?;
        format!("{}{new_value}{}", &text[..span.0], &text[span.1..])
    } else {
        let open = text.find('{').ok_or("it isn't a JSON object")?;
        let rest = &text[open + 1..];
        let separator = if object.is_empty() { "" } else { "," };
        let close = if object.is_empty() && !rest.trim_start().starts_with('\n') && !rest.contains('\n') { "\n" } else { "" };
        format!("{}\n  {quoted}: {new_value}{separator}{close}{rest}", &text[..=open])
    };
    let check: Value = serde_json::from_str(&updated).map_err(|e| format!("the change made it invalid ({e})"))?;
    if check.get(key) != Some(value) {
        return Err("the change didn't take".into());
    }
    Ok(updated)
}

/// Where the top-level value of `quoted_key` starts and ends: a string,
/// number, true, false, null, object or array.
fn value_span(text: &str, quoted_key: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let end = string_end(bytes, i)?;
                if depth == 1 && &text[i..=end] == quoted_key {
                    let mut j = end + 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b':') {
                        j += 1;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        let start = j;
                        let stop = if bytes.get(j) == Some(&b'"') {
                            string_end(bytes, j)? + 1
                        } else if matches!(bytes.get(j), Some(b'{' | b'[')) {
                            container_end(bytes, j)? + 1
                        } else {
                            j + bytes[j..].iter().position(|b| matches!(b, b',' | b'}' | b'\n' | b' ' | b'\r' | b'\t'))?
                        };
                        return Some((start, stop));
                    }
                }
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The index of the bracket closing the object or array opening at `start`.
fn container_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'"' => i = string_end(bytes, i)?,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The index of the quote closing the string opening at `start`.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// The permission mode settings, later files overriding earlier ones.
#[derive(Default)]
struct ModeSettings {
    allow_bypass: bool,
    initial: Option<String>,
}

impl ModeSettings {
    fn apply(&mut self, value: &Value) {
        let get = |key: &str| claude_key(value, key);
        if let Some(allow) = get("allowDangerouslySkipPermissions").and_then(Value::as_bool) {
            self.allow_bypass = allow;
        }
        if let Some(mode) = get("initialPermissionMode").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty()) {
            self.initial = Some(mode.to_string());
        }
    }
}

pub(crate) fn parse_env(val: &Value, env_map: &mut HashMap<String, String>) {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(obj) = item.as_object() {
                let name = obj.get("name").and_then(Value::as_str);
                let value = obj.get("value").and_then(Value::as_str);
                if let (Some(n), Some(v)) = (name, value) {
                    let n = n.trim();
                    if !n.is_empty() {
                        env_map.insert(n.to_string(), v.to_string());
                    }
                }
            }
        }
    } else if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                let k = k.trim();
                if !k.is_empty() {
                    env_map.insert(k.to_string(), s.to_string());
                }
            }
        }
    }
}

pub(crate) fn parse_flags(val: &Value, flags: &mut Vec<String>) {
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(s) = item.as_str() {
                let s = s.trim();
                if !s.is_empty() && !flags.iter().any(|f| f == s) {
                    flags.push(s.to_string());
                }
            }
        }
    } else if let Some(s) = val.as_str() {
        for part in s.split_whitespace() {
            if !part.is_empty() && !flags.iter().any(|f| f == part) {
                flags.push(part.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_setting_says_which_layer_set_it() {
        let ws = std::env::temp_dir().join(format!("makelar_origins_{}", std::process::id()));
        std::fs::create_dir_all(ws.join(".korupsi")).unwrap();
        std::fs::write(ws.join(".korupsi/settings.json"), r#"{ "makelarCode.engine": "codex", "makelarCode": { "worktree": { "location": "../wt" } }, "editor.fontSize": 12 }"#).unwrap();
        let ws_s = ws.to_string_lossy().into_owned();
        let found = origins(Some(&ws_s));
        assert!(found.contains(&("makelarCode.engine".to_string(), "Repository")), "{found:?}");
        assert!(found.contains(&("makelarCode.worktree.location".to_string(), "Repository")), "{found:?}");
        assert!(!found.iter().any(|(k, _)| k == "editor.fontSize"), "only Makelar's");
        let project = project_file(&ws_s).unwrap();
        assert!(project.ends_with(format!("{}.json", ws_s.replace('/', "-"))));
        assert_eq!(candidate_paths(Some(&ws_s)).last(), Some(&project), "over the repository's");
        std::fs::remove_dir_all(&ws).unwrap();
    }

    #[test]
    fn a_setting_is_changed_in_place_and_the_rest_kept() {
        let text = "{\n  \"editor.fontSize\": 13,\n  \"makelarCode.claude.initialPermissionMode\": \"default\",\n  \"b\": [1, 2]\n}\n";
        let out = set_flat_key(text, "makelarCode.claude.initialPermissionMode", &serde_json::json!("plan")).unwrap();
        assert_eq!(out, text.replace("\"default\"", "\"plan\""), "only the value changes");

        let out = set_flat_key(text, "makelarCode.claude.allowDangerouslySkipPermissions", &serde_json::json!(true)).unwrap();
        assert!(out.starts_with("{\n  \"makelarCode.claude.allowDangerouslySkipPermissions\": true,\n  \"editor.fontSize\": 13"));
        let again = set_flat_key(&out, "makelarCode.claude.allowDangerouslySkipPermissions", &serde_json::json!(false)).unwrap();
        assert!(again.contains("SkipPermissions\": false,"));
    }

    #[test]
    fn an_object_or_list_setting_is_replaced_whole() {
        let text = "{\n  \"makelarCode.codex.environmentVariables\": { \"A\": \"}\" },\n  \"makelarCode.codex.customFlags\": [\"-c\", \"x=[1]\"],\n  \"other\": 1\n}\n";
        let env = serde_json::json!({ "B": "2" });
        let out = set_flat_key(text, "makelarCode.codex.environmentVariables", &env).unwrap();
        let flags = serde_json::json!(["--profile", "work"]);
        let out = set_flat_key(&out, "makelarCode.codex.customFlags", &flags).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["makelarCode.codex.environmentVariables"], env);
        assert_eq!(v["makelarCode.codex.customFlags"], flags);
        assert_eq!(v["other"], 1);
    }

    #[test]
    fn a_setting_is_added_to_an_empty_file() {
        for empty in ["{\n}\n", "{}"] {
            let out = set_flat_key(empty, "k", &serde_json::json!("v")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), serde_json::json!({ "k": "v" }), "{empty:?} → {out:?}");
        }
    }

    #[test]
    fn a_nested_key_of_the_same_name_isnt_touched() {
        let text = r#"{ "x": { "k": 1 }, "k": "a\"b" }"#;
        let out = set_flat_key(text, "k", &serde_json::json!(2)).unwrap();
        assert_eq!(out, r#"{ "x": { "k": 1 }, "k": 2 }"#);
        assert!(set_flat_key("[1]", "k", &serde_json::json!(1)).is_err(), "not an object");
        assert!(set_flat_key("{ // comment\n}", "k", &serde_json::json!(1)).is_err(), "never rewrites what it can't read");
    }

    #[test]
    fn parses_array_style_env_and_flat_keys() {
        let json = serde_json::json!({
            "claudeCode.environmentVariables": [
                { "name": "ANTHROPIC_API_KEY", "value": "sk-test-123" },
                { "name": "ANTHROPIC_MODEL", "value": "deepseek-v4-pro[1m]" }
            ],
            "claudeCode.selectedModel": "deepseek-v4-pro[1m]",
            "claudeCode.customFlags": ["--verbose"]
        });

        let mut env_map = HashMap::new();
        let mut model = None;
        let mut flags = Vec::new();
        let mut path = None;

        ClaudeSettings::apply_value(&json, &mut env_map, &mut model, &mut flags, &mut path);

        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-test-123"));
        assert_eq!(env_map.get("ANTHROPIC_MODEL").map(String::as_str), Some("deepseek-v4-pro[1m]"));
        assert_eq!(model.as_deref(), Some("deepseek-v4-pro[1m]"));
        assert_eq!(flags, vec!["--verbose".to_string()]);
    }

    #[test]
    fn parses_nested_object_and_dict_env() {
        let json = serde_json::json!({
            "claudeCode": {
                "environmentVariables": {
                    "ANTHROPIC_API_KEY": "sk-nested-key",
                    "ANTHROPIC_BASE_URL": "https://api.deepseek.com"
                },
                "model": "deepseek-chat",
                "path": "/custom/bin/claude"
            }
        });

        let mut env_map = HashMap::new();
        let mut model = None;
        let mut flags = Vec::new();
        let mut path = None;

        ClaudeSettings::apply_value(&json, &mut env_map, &mut model, &mut flags, &mut path);

        assert_eq!(env_map.get("ANTHROPIC_API_KEY").map(String::as_str), Some("sk-nested-key"));
        assert_eq!(env_map.get("ANTHROPIC_BASE_URL").map(String::as_str), Some("https://api.deepseek.com"));
        assert_eq!(model.as_deref(), Some("deepseek-chat"));
        assert_eq!(path, Some(PathBuf::from("/custom/bin/claude")));
    }

    #[test]
    fn ui_settings_keep_the_extensions_defaults() {
        let mut ui = UiSettings::default();
        assert!(ui.attach_open_file && ui.show_timestamps && ui.scroll_on_send && !ui.send_with_command_return);
        ui.apply(&serde_json::json!({ "claudeCode.useCtrlEnterToSend": true, "claudeCode.showMessageTimestamps": false,
            "claudeCode.spinnerVerbs": { "mode": "replace", "verbs": ["Brewing", " ", "Plotting"] } }));
        assert!(ui.send_with_command_return && !ui.show_timestamps);
        assert_eq!(ui.spinner_verbs, ["Brewing", "Plotting"]);
        assert!(ui.spinner_replace);
        ui.apply(&serde_json::json!({ "claudeCode": { "spinnerVerbs": ["Cooking"] } }));
        assert_eq!(ui.spinner_verbs, ["Cooking"]);
        assert!(!ui.spinner_replace, "a plain list appends");
    }

    #[test]
    fn mode_settings_read_flat_and_nested_keys() {
        let mut modes = ModeSettings::default();
        modes.apply(&serde_json::json!({ "claudeCode.allowDangerouslySkipPermissions": true }));
        modes.apply(&serde_json::json!({ "claudeCode": { "initialPermissionMode": "plan" } }));
        assert!(modes.allow_bypass);
        assert_eq!(modes.initial.as_deref(), Some("plan"));
        modes.apply(&serde_json::json!({ "claudeCode.allowDangerouslySkipPermissions": false }));
        assert!(!modes.allow_bypass, "a workspace can turn it back off");
    }

    #[test]
    fn falls_back_to_anthropic_model_env_for_selected_model() {
        let json = serde_json::json!({
            "claudeCode.environmentVariables": [
                { "name": "ANTHROPIC_MODEL", "value": "deepseek-v4-pro[1m]" }
            ]
        });

        let mut env_map = HashMap::new();
        let mut model = None;
        let mut flags = Vec::new();
        let mut path = None;

        ClaudeSettings::apply_value(&json, &mut env_map, &mut model, &mut flags, &mut path);
        if model.is_none() {
            model = env_map.get("ANTHROPIC_MODEL").cloned();
        }

        assert_eq!(model.as_deref(), Some("deepseek-v4-pro[1m]"));
    }

    fn model_of(json: serde_json::Value) -> Option<String> {
        let (mut env_map, mut model, mut flags, mut path) = (HashMap::new(), None, Vec::new(), None);
        ClaudeSettings::apply_value(&json, &mut env_map, &mut model, &mut flags, &mut path);
        model
    }

    #[test]
    fn claude_code_plugin_settings_still_apply() {
        assert_eq!(model_of(serde_json::json!({ "claudeCode.model": "opus" })).as_deref(), Some("opus"));
        assert_eq!(model_of(serde_json::json!({ "claudeCode": { "selectedModel": "opus" } })).as_deref(), Some("opus"));
    }

    #[test]
    fn makelar_code_keys_beat_claude_code_keys() {
        let flat = serde_json::json!({ "claudeCode.model": "opus", "makelarCode.claude.model": "sonnet" });
        assert_eq!(model_of(flat).as_deref(), Some("sonnet"));
        let nested = serde_json::json!({ "claudeCode.selectedModel": "opus", "makelarCode": { "claude": { "model": "sonnet" } } });
        assert_eq!(model_of(nested).as_deref(), Some("sonnet"), "either name in the new keys beats both old ones");
        let dotted = serde_json::json!({ "makelarCode.claude": { "selectedModel": "haiku" }, "claudeCode": { "model": "opus" } });
        assert_eq!(model_of(dotted).as_deref(), Some("haiku"));
    }

    #[test]
    fn makelar_code_keys_cover_every_claude_setting() {
        let mut ui = UiSettings::default();
        ui.apply(&serde_json::json!({ "makelarCode.claude.useCtrlEnterToSend": true, "claudeCode.useCtrlEnterToSend": false }));
        assert!(ui.send_with_command_return);
        let mut modes = ModeSettings::default();
        modes.apply(&serde_json::json!({ "makelarCode.claude.initialPermissionMode": "plan" }));
        assert_eq!(modes.initial.as_deref(), Some("plan"));
        let (mut env_map, mut model, mut flags, mut path) = (HashMap::new(), None, Vec::new(), None);
        let json = serde_json::json!({
            "makelarCode.claude.environmentVariables": { "A": "1" },
            "makelarCode.claude.customFlags": ["--debug"],
            "makelarCode.claude.path": "/opt/claude",
        });
        ClaudeSettings::apply_value(&json, &mut env_map, &mut model, &mut flags, &mut path);
        assert_eq!(env_map.get("A").map(String::as_str), Some("1"));
        assert_eq!(flags, ["--debug"]);
        assert_eq!(path, Some(PathBuf::from("/opt/claude")));
    }

    #[test]
    fn makelar_code_engine_keys_are_not_claude_keys() {
        // Makelar Code's Pi/Grok settings live under makelarCode.* too.
        assert_eq!(model_of(serde_json::json!({ "makelarCode.model": "gpt-4o", "makelarCode": { "model": "gpt-4o" } })), None);
    }

    #[test]
    fn the_engine_setting_names_a_new_conversations_engine() {
        assert_eq!(engine_setting(&serde_json::json!({ "makelarCode.engine": "grok" })), Some(EngineKind::Makelar));
        assert_eq!(engine_setting(&serde_json::json!({ "makelarCode": { "engine": "antigravity" } })), Some(EngineKind::Antigravity));
        assert_eq!(engine_setting(&serde_json::json!({ "makelarCode.engine": "gemini" })), None, "unknown: the default stays");
        assert_eq!(engine_setting(&serde_json::json!({})), None);
        assert_eq!(failover_setting(&serde_json::json!({ "makelarCode.failoverEngine": "codex" })), Some(EngineKind::Codex));
        assert_eq!(failover_setting(&serde_json::json!({ "makelarCode": { "failoverEngine": "api" } })), Some(EngineKind::Api));
        assert_eq!(ClaudeSettings::default().engine, EngineKind::Claude);
    }

    #[test]
    fn worktree_settings_read_flat_and_nested() {
        let mut config = crate::worktree::Config::default();
        worktree_apply(&serde_json::json!({ "makelarCode.worktree.location": ".korupsi/worktrees", "makelarCode.worktree.branchPrefix": "wt/" }), &mut config);
        assert_eq!(config.location.as_deref(), Some(".korupsi/worktrees"));
        assert_eq!(config.branch_prefix.as_deref(), Some("wt/"));
        worktree_apply(&serde_json::json!({ "makelarCode": { "worktree": { "location": "~/wt" } } }), &mut config);
        assert_eq!(config.location.as_deref(), Some("~/wt"));
        assert_eq!(config.branch_prefix.as_deref(), Some("wt/"), "a later file only changes what it sets");
        worktree_apply(&serde_json::json!({ "makelarCode.worktree": { "location": "" } }), &mut config);
        assert_eq!(config.location, None, "blank: back to the default");
    }

    #[test]
    fn the_text_generator_reads_flat_and_nested_keys() {
        use crate::textgen::Provider;
        let mut config = crate::textgen::Config::default();
        textgen_apply(&serde_json::json!({ "makelarCode.textGen.provider": "ollama", "makelarCode.textGen.model": " llama3 " }), &mut config);
        assert_eq!((config.provider, config.model.as_str()), (Provider::Ollama, "llama3"));
        textgen_apply(&serde_json::json!({ "makelarCode": { "textGen": { "commitInstructions": "Conventional Commits", "autoTitles": true } } }), &mut config);
        assert_eq!(config.commit_style, "Conventional Commits");
        assert!(config.auto_titles);
        assert_eq!(config.provider, Provider::Ollama, "a later file only changes what it sets");
        textgen_apply(&serde_json::json!({ "makelarCode.textGen.provider": "bogus" }), &mut config);
        assert_eq!(config.provider, Provider::Ollama, "an unknown provider is ignored");
    }
}
