//! Korupsi plugin: Korupsi Bot — local-first multi-agent roster,
//! Chief of Staff delegation, global skills library, persistent memory, and
//! portable `team.md` playbooks.
//!
//! Invoked normally by `plugin-host` to run the declarative panel, or with
//! `--harness-mcp --bot-id <id>` as the runtime-agnostic MCP stdio bridge
//! injected into every launched agent CLI, `--external-mcp` for Claude
//! Desktop / Cursor, or `run` / `team apply` as a headless CLI.

mod browser;
mod harness;
mod ingress;
mod runtime;
mod state;
mod store;
mod view;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_runtime::RuntimeKind;
use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::editor;
use korupsi_plugin_sdk::protocol::InitializeParams;
use korupsi_plugin_sdk::view::Node;
use serde_json::{json, Value};

use crate::harness::broker;
use crate::harness::{lock, parse_custom_protocol, Harness};
use crate::state::{AppState, Screen};
use crate::store::playbook;
use crate::harness::scheduler::RunEnd;
use crate::state::run_lane_key;
use crate::store::roster::{self, BotRole, CustomCliConfig, NewBotInput, TrustPolicy};
use crate::store::routines::{self, RoutineSpec, RunStatus, RunTrigger};
use crate::store::skills;
use crate::store::Store;

/// The Profile's model menu entry that shows a field for any model ID.
pub const CUSTOM_MODEL: &str = "__custom__";

/// The engines' model lists were asked for (or are being asked for).
static MODELS_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct KorupsiBotPlugin {
    harness: Arc<Harness>,
    /// The person's clicks and keys on the Browser Panel during Take
    /// Control, replayed in order by one worker (started on first use).
    browser_input: Option<std::sync::mpsc::Sender<(String, String, browser::session::UserInput)>>,
}

impl KorupsiBotPlugin {
    fn new() -> Self {
        let store = Store::new(Store::resolve_shared_dir(None));
        let state = AppState::new(store);
        Self { harness: Harness::new(state), browser_input: None }
    }

    /// Settings → CLI Engines: installed versions, then the newest releases.
    fn check_cli_versions_async(&self) {
        {
            let mut s = lock(&self.harness.state);
            if s.cli_checking {
                return;
            }
            s.cli_checking = true;
        }
        let harness = Arc::clone(&self.harness);
        std::thread::spawn(move || {
            let paths = lock(&harness.state).config.cli_paths.clone();
            let mut rows = harness::cli_updates::probe(&paths);
            lock(&harness.state).cli_rows = rows.clone();
            harness.request_render();
            harness::cli_updates::fill_latest(&mut rows);
            let mut s = lock(&harness.state);
            s.cli_rows = rows;
            s.cli_checking = false;
            drop(s);
            harness.request_render();
        });
    }

    fn refresh_engines_async(&self) {
        // Profile → Voice: the system's voices, asked once in the background.
        std::thread::spawn(|| {
            let _ = harness::system_voices();
        });
        let harness = Arc::clone(&self.harness);
        std::thread::spawn(move || {
            let status = harness::probe_engine_availability();
            lock(&harness.state).engine_status = status;
            harness.request_render();
        });
        // The engines' model lists: once a session (asking starts `claude`),
        // again only on "Refresh".
        if !MODELS_ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let harness = Arc::clone(&self.harness);
            std::thread::spawn(move || {
                let (models, claude_default) = harness::probe_engine_models();
                let mut s = lock(&harness.state);
                for (kind, list) in models {
                    s.engine_models.insert(kind, list);
                }
                if claude_default.is_some() {
                    s.claude_default_model = claude_default;
                }
                drop(s);
                harness.request_render();
            });
        }
    }

    fn sync_host_ui(&self, ui: &mut Ui) {
        let s = lock(&self.harness.state);
        if s.host_chrome {
            ui.set_value("_bot_host", s.host_snapshot());
        }
    }
}

/// Replays Browser Panel input in arrival order, then refreshes the
/// preview: at once, and again shortly after for pages that load or animate.
fn spawn_browser_input_worker(h: Arc<Harness>) -> std::sync::mpsc::Sender<(String, String, browser::session::UserInput)> {
    let (tx, rx) = std::sync::mpsc::channel::<(String, String, browser::session::UserInput)>();
    std::thread::spawn(move || {
        while let Ok(first) = rx.recv() {
            let mut bots = Vec::new();
            for (bot_id, tab_key, input) in std::iter::once(first).chain(rx.try_iter()) {
                let _ = h.browser.user_input(&tab_key, &input);
                if !bots.contains(&bot_id) {
                    bots.push(bot_id);
                }
            }
            for bot_id in bots {
                h.refresh_browser_preview(&bot_id);
                let h = Arc::clone(&h);
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(700));
                    h.refresh_browser_preview(&bot_id);
                });
            }
        }
    });
    tx
}

impl App for KorupsiBotPlugin {
    fn on_initialize(&mut self, params: &InitializeParams) {
        let plugin_data = params.data_directory.as_deref().map(PathBuf::from);
        let shared_root = Store::resolve_shared_dir(plugin_data.as_deref());
        let store = Store::new(shared_root);
        // Bots never follow the host window's project folder (`params.workspace`):
        // each works in its own or its thread's folder, the same in every window.
        let state = AppState::new(store);
        *lock(&self.harness.state) = state;
        if let Some(dir) = plugin_data {
            self.harness.init_chat_log(&dir);
        }
        let _ = self.harness.ensure_bridge();
        let _ = self.harness.ensure_webhook_server();
        let _ = self.harness.ensure_bot_api_server();
        self.harness.start_scheduler();
        self.refresh_engines_async();
    }

    fn on_panel_opened(&mut self, params: &Value, ui: &mut Ui) {
        let host_chrome = params["hostChrome"].as_i64().is_some_and(|v| v > 0);
        {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.host_chrome = host_chrome;
            // In 3-pane hostChrome mode, land straight inside an active bot
            // conversation alongside the host's Left Roster ().
            if host_chrome && s.screen == Screen::Roster {
                if let Some(primary) = s.primary_bot_id() {
                    s.open_chat(&primary);
                }
            }
        }
        self.sync_host_ui(ui);
        self.refresh_engines_async();
    }

    fn view(&self) -> Node {
        let s = lock(&self.harness.state);
        if let Some(bot_id) = s.active_chat_bot_id() {
            let blocks = view::chat::chat_blocks(&s, bot_id);
            if let Some(cl) = lock(&self.harness.chat_log).as_mut() {
                let _ = cl.sync_blocks(blocks);
            }
        }
        view::render_root(&s)
    }

    fn on_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        self.handle_action(action, values, ui);
        self.sync_host_ui(ui);
    }

    fn on_editor_reply(&mut self, tag: &str, reply: editor::Reply, ui: &mut Ui) {
        self.handle_editor_reply(tag, reply, ui);
        self.sync_host_ui(ui);
    }
}

/// Says how a thread change went (`Harness::change_thread`), from a
/// dialog's callback.
fn thread_toast(harness: &Arc<Harness>, done: Result<(), String>, ok: &str) {
    let mut s = lock(&harness.state);
    s.status_toast = match done {
        Ok(()) if ok.is_empty() => None,
        Ok(()) => Some((ok.into(), false)),
        Err(e) => Some((e, true)),
    };
    drop(s);
    harness.request_render();
}

impl KorupsiBotPlugin {
    /// Shows the bot's chat after a thread change, or why it didn't happen.
    fn after_thread_change(&self, bot_id: &str, done: Result<(), String>, ok: &str) {
        let mut s = lock(&self.harness.state);
        if done.is_ok() {
            s.open_chat(bot_id);
        }
        s.status_toast = match done {
            Ok(()) if ok.is_empty() => None,
            Ok(()) => Some((ok.into(), false)),
            Err(e) => Some((e, true)),
        };
    }

    /// Opens the chat a link names. An unknown bot opens nothing; an unknown
    /// thread of a known bot shows that bot's open thread instead.
    fn open_link(&self, rest: &str) {
        let Some((bot_id, thread_id)) = store::threads::parse_chat_link(rest) else {
            lock(&self.harness.state).status_toast = Some(("That link doesn't name a bot.".into(), true));
            return;
        };
        let (name, open_tid, known) = {
            let s = lock(&self.harness.state);
            let Some(bot) = s.bot(&bot_id) else {
                drop(s);
                lock(&self.harness.state).status_toast = Some(("That bot is no longer here.".into(), true));
                return;
            };
            let known = thread_id.as_ref().is_none_or(|t| bot.threads.iter().any(|x| &x.id == t) || &bot.thread_id == t);
            (bot.name.clone(), bot.thread_id.clone(), known)
        };
        match thread_id {
            Some(tid) if known && tid != open_tid => {
                let done = self.harness.change_thread(&bot_id, |store, bot| store::threads::switch_thread(store, bot, &tid));
                self.after_thread_change(&bot_id, done, "");
            }
            Some(_) if !known => {
                let mut s = lock(&self.harness.state);
                s.open_chat(&bot_id);
                s.status_toast = Some((format!("That thread was removed, so {name} is shown."), true));
            }
            _ => lock(&self.harness.state).open_chat(&bot_id),
        }
    }

    fn handle_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        if action == "chat_log_reader" {
            lock(&self.harness.state).host_chat_log_ready = true;
            return;
        }
        if action == "chat_log_failed" {
            lock(&self.harness.state).host_chat_log_ready = false;
            return;
        }
        if action == "dismiss_toast" {
            lock(&self.harness.state).status_toast = None;
            return;
        }

        // ── Navigation ───────────────────────────────────────────────────
        match action {
            "open_roster" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Roster;
                s.confirm_delete_bot = None;
                return;
            }
            "open_new_bot" => {
                let mut s = lock(&self.harness.state);
                s.new_bot_role_cos = false;
                s.new_bot_engine = s.config.default_engine;
                s.screen = Screen::NewBot;
                return;
            }
            "open_skills" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Skills;
                return;
            }
            "open_playbook_import" => {
                let mut s = lock(&self.harness.state);
                s.playbook_engine = s.config.default_engine;
                s.screen = Screen::PlaybookImport;
                return;
            }
            "open_settings" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Settings;
                let first = s.cli_rows.is_empty();
                drop(s);
                if first {
                    self.check_cli_versions_async();
                }
                return;
            }
            "share_dismiss" => {
                lock(&self.harness.state).share_card = None;
                return;
            }
            "share_reveal" => {
                if let Some(c) = &lock(&self.harness.state).share_card {
                    korupsi_plugin_sdk::sys::reveal(&c.report.folder_path);
                }
                ui.skip_render();
                return;
            }
            "share_copy_path" => {
                let mut s = lock(&self.harness.state);
                if let Some(path) = s.share_card.as_ref().map(|c| c.report.folder_path.display().to_string()) {
                    editor::set_clipboard(&path);
                    s.status_toast = Some(("Copied the template folder's path.".into(), false));
                }
                return;
            }
            "share_save_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("share_save".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Save the template into this folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return;
            }
            "share_copy_link" | "share_open_link" => {
                let mut s = lock(&self.harness.state);
                let Some(url) = s.share_card.as_ref().and_then(|c| c.published.as_ref()).and_then(|p| p.url.clone()) else { return };
                if action == "share_open_link" {
                    korupsi_plugin_sdk::sys::open_url(&url);
                } else {
                    editor::set_clipboard(&url);
                    s.status_toast = Some(("Copied the link. Import & Share Templates → GitHub URL takes it.".into(), false));
                }
                return;
            }
            "share_upload_page" => {
                let (repo, folder) = (val_str(values, "share_repo"), val_str(values, "share_repo_folder"));
                match harness::publish_template::upload_page(&repo, &folder) {
                    Some(url) => korupsi_plugin_sdk::sys::open_url(&url),
                    None => lock(&self.harness.state).status_toast = Some(("Name a GitHub repository as owner/repo first.".into(), true)),
                }
                return;
            }
            "share_publish" => {
                let target = harness::publish_template::PublishTarget {
                    repo: val_str(values, "share_repo").trim().to_string(),
                    folder: val_str(values, "share_repo_folder").trim().to_string(),
                    direct: val_bool(values, "share_direct"),
                };
                let (folder, slug, label) = {
                    let mut s = lock(&self.harness.state);
                    s.config.share_repo = target.repo.clone();
                    s.config.share_repo_folder = target.folder.clone();
                    let cfg = s.config.clone();
                    let _ = s.store.save_config(&cfg);
                    let Some(card) = s.share_card.as_mut().filter(|c| !c.publishing) else { return };
                    card.publishing = true;
                    card.publish_error = None;
                    (card.report.folder_path.clone(), card.slug.clone(), card.label.clone())
                };
                let harness = Arc::clone(&self.harness);
                std::thread::spawn(move || {
                    let done = harness::publish_template::publish(&folder, &slug, &label, &target);
                    let mut s = lock(&harness.state);
                    if let Some(card) = s.share_card.as_mut().filter(|c| c.slug == slug) {
                        card.publishing = false;
                        match done {
                            Ok(p) => card.published = Some(p),
                            Err(e) => card.publish_error = Some(e),
                        }
                    }
                    drop(s);
                    harness.request_render();
                });
                return;
            }
            "check_cli_versions" => {
                self.check_cli_versions_async();
                return;
            }
            "open_automations" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Automations;
                return;
            }
            "open_mcp_servers" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::McpServers;
                return;
            }
            "open_templates" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.selected_preset_id = None;
                s.screen = Screen::Templates;
                return;
            }
            "open_today" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Today;
                return;
            }
            "today_range" => {
                lock(&self.harness.state).today_range_week = val_str(values, "today_range") == "week";
                return;
            }
            "open_team_map" => {
                lock(&self.harness.state).screen = Screen::TeamMap;
                return;
            }
            "open_insights" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.run_sentinel();
                s.screen = Screen::Insights;
                return;
            }
            "sentinel_scan" => {
                lock(&self.harness.state).run_sentinel();
                return;
            }
            "toggle_interface_mode" => {
                let mut s = lock(&self.harness.state);
                s.config.interface_mode = if s.config.interface_mode.is_advanced() {
                    crate::view::insights::InterfaceMode::Simple
                } else {
                    crate::view::insights::InterfaceMode::Advanced
                };
                let cfg = s.config.clone();
                if let Err(e) = s.store.save_config(&cfg) {
                    s.status_toast = Some((e, true));
                }
                return;
            }
            "save_usage_caps" => {
                let parse = |key: &str| -> Result<Option<f64>, String> {
                    let raw = val_str(values, key);
                    let raw = raw.trim().trim_start_matches('$');
                    if raw.is_empty() {
                        return Ok(None);
                    }
                    raw.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| Some(v).filter(|v| *v > 0.0))
                        .ok_or_else(|| format!("`{raw}` isn't a dollar amount."))
                };
                let mut s = lock(&self.harness.state);
                match (parse("cap_daily_usd"), parse("cap_monthly_usd")) {
                    (Ok(daily), Ok(monthly)) => {
                        s.config.usage_caps.daily_usd = daily;
                        s.config.usage_caps.monthly_usd = monthly;
                        let cfg = s.config.clone();
                        s.status_toast = Some(match s.store.save_config(&cfg) {
                            Ok(()) => ("Spending caps saved.".into(), false),
                            Err(e) => (e, true),
                        });
                    }
                    (Err(e), _) | (_, Err(e)) => s.status_toast = Some((e, true)),
                }
                return;
            }
            "save_safety_floor" => {
                let mut s = lock(&self.harness.state);
                s.config.safety_floor_rules = val_str(values, "safety_floor_box")
                    .split([',', '\n'])
                    .map(|r| r.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|r| !r.is_empty())
                    .collect();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => (format!("Safety floor saved ({} rule{} of your own).", cfg.safety_floor_rules.len(), if cfg.safety_floor_rules.len() == 1 { "" } else { "s" }), false),
                    Err(e) => (e, true),
                });
                return;
            }
            "save_cmd_allowlist" => {
                let mut s = lock(&self.harness.state);
                s.config.command_allowlist = val_str(values, "cmd_allowlist_box")
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => (format!("Command allowlist saved ({} prefixes).", cfg.command_allowlist.len()), false),
                    Err(e) => (e, true),
                });
                return;
            }
            "create_backup_now" => {
                let store = lock(&self.harness.state).store.clone();
                let done = crate::store::backup::create_backup(&store, None);
                let mut s = lock(&self.harness.state);
                s.status_toast = Some(match done {
                    Ok((path, m)) => {
                        korupsi_plugin_sdk::sys::reveal(&path);
                        (
                            format!(
                                "Backup saved to {} ({} bot(s), {} message(s), {}). Keep it private: conversations aren't redacted.",
                                path.display(),
                                m.bots,
                                m.messages,
                                crate::store::backup::format_bytes(m.bytes)
                            ),
                            false,
                        )
                    }
                    Err(e) => (format!("Backup failed: {e}"), true),
                });
                return;
            }
            "choose_restore_backup" => {
                lock(&self.harness.state).pending_file_picker = Some("restore_backup".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select a Korupsi Bot backup folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return;
            }
            "cancel_restore_backup" => {
                lock(&self.harness.state).pending_restore = None;
                return;
            }
            "confirm_restore_backup" => {
                let Some((dir, _)) = lock(&self.harness.state).pending_restore.take() else { return };
                let done = self.harness.restore_backup(&dir);
                let mut s = lock(&self.harness.state);
                s.status_toast = Some(match done {
                    Ok(r) => (
                        format!(
                            "Restored {} bot(s) from the backup. {} routine(s) arrived paused. What was here before is kept in {}.",
                            r.manifest.bots,
                            r.routines_paused,
                            r.safety_copy.display()
                        ),
                        false,
                    ),
                    Err(e) => (format!("Restore failed: {e}"), true),
                });
                return;
            }
            "toggle_bot_api" => {
                let enabled = {
                    let mut s = lock(&self.harness.state);
                    s.config.bot_api_enabled = !s.config.bot_api_enabled;
                    let cfg = s.config.clone();
                    if let Err(e) = s.store.save_config(&cfg) {
                        s.status_toast = Some((e, true));
                        return;
                    }
                    cfg.bot_api_enabled
                };
                let msg = if enabled {
                    match self.harness.ensure_bot_api_server() {
                        Some(port) => (format!("Local Bot API listening on 127.0.0.1:{port}. Copy a bot's key to call it."), false),
                        None => ("Couldn't start the local Bot API.".into(), true),
                    }
                } else {
                    *lock(&self.harness.bot_api_server) = None;
                    ("Local Bot API turned off.".into(), false)
                };
                lock(&self.harness.state).status_toast = Some(msg);
                return;
            }
            "pair_phone_companion" => {
                let res = self.harness.start_phone_pairing();
                let mut s = lock(&self.harness.state);
                match res {
                    Ok((code, uri)) => {
                        s.phone_pairing_code = Some(code);
                        s.phone_pairing_uri = Some(uri);
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
                return;
            }
            "open_rooms" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.creating_room = s.rooms.is_empty();
                let first = s.rooms.first().map(|r| r.id.clone());
                s.screen = Screen::Rooms { room_id: first };
                return;
            }
            "open_new_room_form" => {
                let mut s = lock(&self.harness.state);
                s.creating_room = true;
                s.screen = Screen::Rooms { room_id: None };
                return;
            }
            "cancel_new_room" => {
                let mut s = lock(&self.harness.state);
                s.creating_room = false;
                let first = s.rooms.first().map(|r| r.id.clone());
                s.screen = Screen::Rooms { room_id: first };
                return;
            }
            "create_room" => {
                let name = val_str(values, "new_room_name");
                let mode = store::rooms::RoomRoutingMode::from_id(&val_str(values, "new_room_mode"))
                    .unwrap_or(store::rooms::RoomRoutingMode::Auto);
                let lead = Some(val_str(values, "new_room_lead")).filter(|l| !l.trim().is_empty());
                let inst = val_str(values, "new_room_inst");
                let (store, members) = {
                    let s = lock(&self.harness.state);
                    let mems: Vec<String> = s
                        .bots
                        .iter()
                        .filter(|b| !b.archived && val_bool(values, &format!("new_room_mem_{}", b.id)))
                        .map(|b| b.id.clone())
                        .collect();
                    (s.store.clone(), mems)
                };
                match store::rooms::create_room(&store, &name, members, lead, mode, inst, None) {
                    Ok(room) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.creating_room = false;
                        s.screen = Screen::Rooms { room_id: Some(room.id) };
                        s.status_toast = Some((format!("Created group '{}'.", room.name), false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "save_team_memory" => {
                let text = val_str(values, "profile_team_memory_edit");
                let store = lock(&self.harness.state).store.clone();
                match harness::memory_upkeep::write_team_memory(&store, &text) {
                    Ok(red) => {
                        let note = if red > 0 {
                            format!("Saved team-memory.md ({red} secret(s) redacted).")
                        } else {
                            "Saved shared team-memory.md.".into()
                        };
                        lock(&self.harness.state).status_toast = Some((note, false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "cancel_preset_draft" => {
                lock(&self.harness.state).selected_preset_id = None;
                return;
            }
            "create_nib_vera_pair" => {
                let (store, primary, alt, defaults) = {
                    let s = lock(&self.harness.state);
                    let primary = s.config.default_engine;
                    let ready: Vec<RuntimeKind> = s.engine_status.iter().filter(|(_, ready, _)| *ready).map(|(k, _, _)| *k).collect();
                    let alt = Some(store::presets::checker_engine(primary, &ready));
                    let dept = if s.config.new_bot_defaults.department.trim().is_empty() {
                        "Editorial".to_string()
                    } else {
                        s.config.new_bot_defaults.department.clone()
                    };
                    let mut defs = s.config.new_bot_defaults.clone();
                    defs.department = dept;
                    (s.store.clone(), primary, alt, defs)
                };
                match store::presets::create_nib_and_vera_pair(&store, &defaults.department, primary, alt, &defaults) {
                    Ok((nib, vera)) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.open_chat(&nib.id);
                        s.status_toast = Some((
                            format!("Added {} ({}) + {} ({}).", nib.name, nib.engine.label(), vera.name, vera.engine.label()),
                            false,
                        ));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "save_new_bot_defaults" => {
                let mut s = lock(&self.harness.state);
                let dept = val_str(values, "def_bot_dept");
                s.config.new_bot_defaults.department = if dept.trim().is_empty() { "General".into() } else { dept.trim().to_string() };
                let model = val_str(values, "def_bot_model");
                s.config.new_bot_defaults.model = if model.trim().is_empty() { "default".into() } else { model.trim().to_string() };
                if let Some(trust) = TrustPolicy::from_id(&val_str(values, "def_bot_trust")) {
                    s.config.new_bot_defaults.trust = trust;
                }
                s.config.new_bot_defaults.instructions_prefix = val_str(values, "def_bot_inst").trim().to_string();
                s.config.new_bot_defaults.starter_memory = val_str(values, "def_bot_mem").trim().to_string();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => ("Saved defaults for future bots.".into(), false),
                    Err(e) => (e, true),
                });
                return;
            }
            "show_hidden_helper" => {
                let mut s = lock(&self.harness.state);
                let ids: Vec<String> = s.bots.iter().filter(|b| b.hidden_from_sidebar).map(|b| b.id.clone()).collect();
                for id in ids {
                    s.update_bot(&id, |b| b.hidden_from_sidebar = false);
                }
                s.status_toast = Some(("Hidden bots are back in the sidebar.".into(), false));
                return;
            }
            "add_mcp_server" => {
                let raw = val_str(values, "mcp_paste_box");
                let explicit = val_str(values, "mcp_new_name");
                let explicit_opt = (!explicit.trim().is_empty()).then_some(explicit.trim());
                let parsed = match store::mcp_servers::parse_mcp_paste(&raw, explicit_opt) {
                    Ok(p) => p,
                    Err(e) => {
                        lock(&self.harness.state).status_toast = Some((e, true));
                        return;
                    }
                };
                for (kind, k, v) in &parsed.concrete_secrets {
                    let _ = store::mcp_servers::set_secret(&parsed.server.id, kind, k, v);
                }
                let mut srv = parsed.server;
                let toast = if srv.missing_secrets.is_empty() {
                    match harness::mcp_external::probe_server(&srv) {
                        Ok(cnt) => {
                            srv.enabled = true;
                            srv.last_test_ok = Some(true);
                            srv.last_tool_count = cnt;
                            srv.last_error = None;
                            (format!("Connected {}: {cnt} tools.", srv.name), false)
                        }
                        Err(err) => {
                            srv.enabled = false;
                            srv.last_test_ok = Some(false);
                            srv.last_error = Some(err.clone());
                            (format!("Saved {}, but off: {err}", srv.name), true)
                        }
                    }
                } else {
                    (
                        format!("Saved {}: enter secret value(s) for {} to turn it on.", srv.name, srv.missing_secrets.join(", ")),
                        false,
                    )
                };
                let store = lock(&self.harness.state).store.clone();
                let mut list = store::mcp_servers::load_servers(&store);
                match list.iter().position(|x| x.id == srv.id) {
                    Some(i) => list[i] = srv,
                    None => list.push(srv),
                }
                let _ = store::mcp_servers::save_servers(&store, &list);
                ui.set_value("mcp_paste_box", "");
                ui.set_value("mcp_new_name", "");
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
                return;
            }
            "routine_when_changed" => {
                lock(&self.harness.state).routine_form_when = val_str(values, "rt_when");
                return;
            }
            "copy_webhook_secret" => {
                if let Some(sec) = lock(&self.harness.state).last_webhook_secret_banner.clone() {
                    editor::set_clipboard(&sec);
                    lock(&self.harness.state).status_toast = Some(("Copied webhook details.".into(), false));
                }
                return;
            }
            "dismiss_webhook_secret" => {
                lock(&self.harness.state).last_webhook_secret_banner = None;
                return;
            }
            "mark_runs_seen" => {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                for bot in s.bots.clone() {
                    let mut runs = routines::load_runs(&store, &bot.id);
                    if runs.iter().any(|r| r.is_problem()) {
                        runs.iter_mut().for_each(|r| r.seen = true);
                        let _ = routines::save_runs(&store, &bot.id, &mut runs);
                    }
                }
                s.automation_problems = 0;
                return;
            }
            "filter_roster" => {
                lock(&self.harness.state).roster_search = val_str(values, "roster_search");
                return;
            }
            "run_threads_search" => {
                lock(&self.harness.state).threads_search_query = val_str(values, "threads_search_q");
                return;
            }
            "cancel_rename_thread" => {
                lock(&self.harness.state).renaming_thread = None;
                return;
            }
            "toggle_new_bot_cos" => {
                lock(&self.harness.state).new_bot_role_cos = val_bool(values, "new_bot_cos");
                return;
            }
            "set_new_bot_engine" => {
                if let Some(k) = RuntimeKind::from_id(&val_str(values, "new_bot_engine")) {
                    lock(&self.harness.state).new_bot_engine = k;
                }
                return;
            }
            "set_playbook_engine" => {
                if let Some(k) = RuntimeKind::from_id(&val_str(values, "playbook_engine")) {
                    lock(&self.harness.state).playbook_engine = k;
                }
                return;
            }
            "create_bot" => {
                let name = val_str(values, "new_bot_name");
                let title = val_str(values, "new_bot_title");
                let dept = val_str(values, "new_bot_dept");
                let soul_raw = val_str(values, "new_bot_soul");
                let is_cos = val_bool(values, "new_bot_cos");
                let engine = RuntimeKind::from_id(&val_str(values, "new_bot_engine"))
                    .unwrap_or_else(|| lock(&self.harness.state).new_bot_engine);
                let (store, defaults) = {
                    let s = lock(&self.harness.state);
                    (s.store.clone(), s.config.new_bot_defaults.clone())
                };
                let soul = match (soul_raw.trim().is_empty(), defaults.instructions_prefix.trim().is_empty()) {
                    (true, true) => String::new(),
                    (false, true) => soul_raw,
                    (true, false) => defaults.instructions_prefix.clone(),
                    (false, false) => format!("{}\n\n{}", soul_raw.trim(), defaults.instructions_prefix.trim()),
                };
                let mut skill_ids = defaults.skill_ids.clone();
                if is_cos && !skill_ids.iter().any(|x| x == "team-handoff") {
                    skill_ids.push("team-handoff".into());
                }
                match roster::create_bot(
                    &store,
                    NewBotInput {
                        name,
                        title,
                        department: dept,
                        icon: if is_cos { "crown".into() } else { "person.circle".into() },
                        role: BotRole::Member,
                        engine,
                        soul_md: soul,
                        cwd: None,
                        skill_ids,
                    },
                ) {
                    Ok(mut bot) => {
                        bot.trust = defaults.trust;
                        if !defaults.model.trim().is_empty() {
                            bot.model = defaults.model.clone();
                        }
                        if !defaults.effort.trim().is_empty() {
                            bot.effort = defaults.effort.clone();
                        }
                        let _ = roster::save_bot(&store, &bot);
                        if !defaults.starter_memory.trim().is_empty() {
                            let _ = roster::write_memory(&store, &bot.id, &format!("# {} — Memory\n\n{}\n", bot.name, defaults.starter_memory.trim()));
                        }
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        if is_cos {
                            s.toggle_chief(&bot.id);
                        }
                        s.open_chat(&bot.id);
                        s.status_toast = Some((format!("Created bot '{}'.", bot.name), false));
                        drop(s);
                        self.harness.maybe_suggest_setup(&bot.id);
                    }
                    Err(e) => {
                        lock(&self.harness.state).status_toast = Some((e, true));
                    }
                }
                return;
            }
            "add_claude_endpoint" => {
                let name = val_str(values, "claude_ep_name");
                let url = val_str(values, "claude_ep_url");
                let key = val_str(values, "claude_ep_key");
                let name = name.trim().to_string();
                let url = url.trim().to_string();
                if name.is_empty() || !(url.starts_with("https://") || url.starts_with("http://")) {
                    lock(&self.harness.state).status_toast = Some(("Enter a name and a valid http(s):// ANTHROPIC_BASE_URL.".into(), true));
                    return;
                }
                let id = format!("cep-{}", store::sanitize_slug(&name));
                if !key.trim().is_empty() {
                    let _ = agent_backends::keychain::set(&store::claude_endpoint_keychain_name(&id), key.trim());
                }
                let mut s = lock(&self.harness.state);
                s.config.claude_endpoints.retain(|e| e.id != id);
                s.config.claude_endpoints.push(store::ClaudeEndpoint { id, name: name.clone(), base_url: url });
                let cfg = s.config.clone();
                let saved = s.store.save_config(&cfg);
                s.status_toast = Some(match saved {
                    Ok(()) => (format!("Saved Claude endpoint “{name}”."), false),
                    Err(e) => (e, true),
                });
                ui.set_value("claude_ep_name", "");
                ui.set_value("claude_ep_url", "");
                ui.set_value("claude_ep_key", "");
                return;
            }
            "save_settings" => {
                let mut s = lock(&self.harness.state);
                if let Some(eng) = RuntimeKind::from_id(&val_str(values, "cfg_default_engine")) {
                    s.config.default_engine = eng;
                }
                if let Ok(c) = val_str(values, "cfg_max_concurrent").parse::<usize>() {
                    s.config.max_concurrent_bots = c.clamp(1, 16);
                }
                if let Ok(d) = val_str(values, "cfg_max_depth").parse::<usize>() {
                    s.config.max_delegation_depth = d.clamp(1, 8);
                }
                s.config.skill_authoring = val_bool(values, "cfg_skill_authoring");
                s.config.auto_learn_skills = val_bool(values, "cfg_auto_learn");
                s.config.suggest_replies = val_bool(values, "cfg_suggest_replies");
                s.config.department_skill_sharing = store::DepartmentSkillSharing::from_id(&val_str(values, "cfg_dept_sharing"));
                s.config.webhooks_enabled = val_bool(values, "cfg_webhooks");
                if let Ok(days) = val_str(values, "cfg_thread_retention_days").parse::<u32>() {
                    s.config.closed_thread_retention_days = days.min(365);
                }
                for (key, field) in [
                    ("claude", "cli_path_claude"),
                    ("codex", "cli_path_codex"),
                    ("grok", "cli_path_grok"),
                    ("antigravity", "cli_path_antigravity"),
                    ("acp", "cli_path_acp"),
                ] {
                    let v = val_str(values, field);
                    if v.trim().is_empty() {
                        s.config.cli_paths.remove(key);
                    } else {
                        s.config.cli_paths.insert(key.into(), v.trim().to_string());
                    }
                }
                let cfg = s.config.clone();
                let webhooks_on = cfg.webhooks_enabled;
                match s.store.save_config(&cfg) {
                    Ok(()) => {
                        s.status_toast = Some(("Settings saved.".into(), false));
                        s.screen = Screen::Roster;
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
                drop(s);
                if webhooks_on {
                    let _ = self.harness.ensure_webhook_server();
                } else {
                    *lock(&self.harness.webhook_server) = None;
                }
                return;
            }
            "create_skill" => {
                let name = val_str(values, "new_skill_name");
                let desc = val_str(values, "new_skill_desc");
                let body = val_str(values, "new_skill_body");
                if name.trim().is_empty() || body.trim().is_empty() {
                    lock(&self.harness.state).status_toast = Some(("Skill name and instructions are required.".into(), true));
                    return;
                }
                let store = lock(&self.harness.state).store.clone();
                match skills::save_skill(&store, &name, &desc, &body) {
                    Ok(skill) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.status_toast = Some((format!("Saved skill '/{}'.", skill.slash_name()), false));
                        ui.set_value("new_skill_name", "");
                        ui.set_value("new_skill_desc", "");
                        ui.set_value("new_skill_body", "");
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "import_skill_file" => {
                lock(&self.harness.state).pending_file_picker = Some("skill".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select SKILL.md", "multiple": false }));
                ui.skip_render();
                return;
            }
            "save_about_me" => {
                let text = val_str(values, "about_me_text");
                let mut s = lock(&self.harness.state);
                let done = store::about_me::write(&s.store, &text);
                s.status_toast = Some(match done {
                    Ok(()) => ("Saved About me: every bot reads it from its next turn.".into(), false),
                    Err(e) => (e, true),
                });
                return;
            }
            "install_github_skill" => {
                let url = val_str(values, "skill_github_url");
                let store = lock(&self.harness.state).store.clone();
                let done = skills::install_github_skill(&store, &url);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(match done {
                    Ok(skill) => {
                        let warn = skills::scan_skill_warnings(&skill.body);
                        let note = if warn.is_empty() { String::new() } else { format!(" Check its {} warning(s) first.", warn.len()) };
                        (format!("Installed '/{}' from GitHub, switched off.{note}", skill.slash_name()), !warn.is_empty())
                    }
                    Err(e) => (e, true),
                });
                return;
            }
            "import_skill_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("skill".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Skill Folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return;
            }
            "choose_playbook_file" => {
                lock(&self.harness.state).pending_file_picker = Some("playbook".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select team.md / bot.md Playbook", "multiple": false }));
                ui.skip_render();
                return;
            }
            "choose_playbook_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("playbook_folder".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Template Folder (team.md + skills/)", "multiple": false, "folders": true }));
                ui.skip_render();
                return;
            }
            "fetch_playbook_url" => {
                let url = val_str(values, "playbook_github_url");
                match playbook::fetch_github_playbook(&url) {
                    Ok(raw) => {
                        ui.set_value("playbook_markdown", raw.clone());
                        let mut s = lock(&self.harness.state);
                        s.playbook_draft_text = raw.clone();
                        match playbook::parse_team_md(&raw) {
                            Ok(pb) => {
                                s.playbook_preview = Some(pb);
                                s.status_toast = Some(("Fetched Markdown from GitHub — review preview below.".into(), false));
                            }
                            Err(e) => s.status_toast = Some((e, true)),
                        }
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "preview_playbook" => {
                let raw = val_str(values, "playbook_markdown");
                let mut s = lock(&self.harness.state);
                s.playbook_draft_text = raw.clone();
                match playbook::parse_team_md(&raw) {
                    Ok(pb) => {
                        s.playbook_preview = Some(pb);
                        s.status_toast = None;
                    }
                    Err(e) => {
                        s.playbook_preview = None;
                        s.status_toast = Some((e, true));
                    }
                }
                return;
            }
            "apply_playbook" => {
                let (store, preview, engine) = {
                    let s = lock(&self.harness.state);
                    (s.store.clone(), s.playbook_preview.clone(), s.playbook_engine)
                };
                let Some(pb) = preview else {
                    lock(&self.harness.state).status_toast = Some(("Preview a team.md playbook first.".into(), true));
                    return;
                };
                match playbook::apply_playbook(&store, &pb, engine, None) {
                    Ok(created) => {
                        let first_id = created.first().map(|b| b.id.clone());
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.playbook_preview = None;
                        s.playbook_draft_text.clear();
                        if pb.kind == playbook::PlaybookKind::Preset {
                            s.screen = Screen::Templates;
                            s.status_toast = Some((format!("Saved template '{}' to Ready-Made Bots.", pb.name), false));
                        } else {
                            s.status_toast = Some((format!("Imported '{}' ({} bots; routines paused).", pb.name, created.len()), false));
                            if let Some(id) = first_id {
                                s.open_chat(&id);
                            } else {
                                s.screen = Screen::Roster;
                            }
                        }
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return;
            }
            "cancel_delete_bot" => {
                lock(&self.harness.state).confirm_delete_bot = None;
                return;
            }
            "cancel_edit_skill" => {
                lock(&self.harness.state).editing_skill_id = None;
                return;
            }
            "reveal_data_dir" => {
                let root = lock(&self.harness.state).store.root().to_path_buf();
                korupsi_plugin_sdk::sys::reveal(&root);
                ui.skip_render();
                return;
            }
            "refresh_engines" => {
                MODELS_ASKED.store(false, std::sync::atomic::Ordering::Relaxed);
                self.refresh_engines_async();
                lock(&self.harness.state).status_toast = Some(("Refreshing local BYOA CLI detection…".into(), false));
                return;
            }
            _ => {}
        }

        // ── Parameterized actions (`verb:arg` or `verb:a:b`) ─────────────
        if let Some(bot_id) = action.strip_prefix("open_bot:") {
            lock(&self.harness.state).open_chat(bot_id);
            self.harness.maybe_suggest_setup(bot_id);
            return;
        }
        if let Some(id) = action.strip_prefix("copy_cli_install:") {
            let mut s = lock(&self.harness.state);
            if let Some(row) = s.cli_rows.iter().find(|r| r.id == id) {
                editor::set_clipboard(&row.install);
                let msg = format!("Copied: {}", row.install);
                s.status_toast = Some((msg, false));
            }
            return;
        }
        if let Some(id) = action.strip_prefix("update_cli:") {
            let command = {
                let mut s = lock(&self.harness.state);
                if s.cli_updating.is_some() {
                    return;
                }
                if s.live.values().any(|l| l.busy) {
                    s.status_toast = Some(("A bot is working. Update its CLI when every bot is idle.".into(), true));
                    return;
                }
                let Some(cmd) = s.cli_rows.iter().find(|r| r.id == id).and_then(|r| r.update.clone()) else { return };
                s.cli_updating = Some(id.to_string());
                cmd
            };
            let harness = Arc::clone(&self.harness);
            let id = id.to_string();
            std::thread::spawn(move || {
                let done = harness::cli_updates::run_update(&command);
                let paths = lock(&harness.state).config.cli_paths.clone();
                let mut rows = harness::cli_updates::probe(&paths);
                harness::cli_updates::fill_latest(&mut rows);
                let status = harness::probe_engine_availability();
                let mut s = lock(&harness.state);
                let label = rows.iter().find(|r| r.id == id).map(|r| r.label.clone()).unwrap_or(id.clone());
                let now = rows.iter().find(|r| r.id == id).and_then(|r| r.version.clone());
                s.status_toast = Some(match done {
                    Ok(_) => (format!("{label} updated{}.", now.map(|v| format!(" — now {v}")).unwrap_or_default()), false),
                    Err(e) => (e, true),
                });
                s.cli_rows = rows;
                s.engine_status = status;
                s.cli_updating = None;
                drop(s);
                harness.request_render();
            });
            return;
        }
        if let Some(ep_id) = action.strip_prefix("delete_claude_endpoint:") {
            agent_backends::keychain::delete(&store::claude_endpoint_keychain_name(ep_id));
            let mut s = lock(&self.harness.state);
            s.config.claude_endpoints.retain(|e| e.id != ep_id);
            let cfg = s.config.clone();
            let _ = s.store.save_config(&cfg);
            let bot_ids: Vec<String> = s
                .bots
                .iter()
                .filter(|b| b.claude_endpoint_id.as_deref() == Some(ep_id))
                .map(|b| b.id.clone())
                .collect();
            for bid in bot_ids {
                s.update_bot(&bid, |b| b.claude_endpoint_id = None);
            }
            s.status_toast = Some(("Removed Claude custom endpoint.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("clear_inspector_log:") {
            if let Some(live) = lock(&self.harness.state).live.get_mut(bot_id) {
                live.inspector_events.clear();
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("open_profile:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.confirm_delete_bot = None;
            s.profile_open_sections = std::collections::HashSet::from(["identity".to_string()]);
            s.profile_search.clear();
            let mem_snap = roster::read_memory(&s.store, bot_id);
            s.profile_memory_snapshot = Some((bot_id.to_string(), mem_snap));
            s.screen = Screen::Profile { bot_id: bot_id.to_string() };
            return;
        }
        if let Some(bot_id) = action.strip_prefix("send_chat:") {
            let mut text = val_str(values, "chat_input");
            if let Some(ctx) = values.get("chat_inputContext").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                if !text.trim().is_empty() {
                    text = format!("@{ctx}\n\n{text}");
                }
            }
            ui.set_value("chat_input", "");
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.send_prompt(&bot_id, "You", &text);
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("stop_bot:") {
            self.harness.stop_bot(bot_id);
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("stop_thread:").and_then(|r| r.split_once(':')) {
            self.harness.stop_thread(bot_id, thread_id);
            lock(&self.harness.state).status_toast = Some(("Stopped thread.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("attach_doc:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("doc:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Attach Document(s)", "multiple": true }));
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("export_chat:") {
            let mut s = lock(&self.harness.state);
            let Some(bot) = s.bot(bot_id).cloned() else { return };
            let title = bot
                .threads
                .iter()
                .find(|t| t.id == bot.thread_id)
                .map_or_else(|| "Conversation".to_string(), |t| t.title.clone());
            let entries = s.live.get(bot_id).map(|l| l.transcript.clone()).unwrap_or_default();
            let raw_md = store::transcript::export_transcript_markdown(&bot.name, &title, &entries);
            let vault_clean = store::vault::scrub_vault_secrets(&s.store, &bot.id, &raw_md);
            let (md, _) = harness::memory_upkeep::redact_memory_secrets(&vault_clean);
            let export_dir = s.store.root().join("exports");
            let _ = std::fs::create_dir_all(&export_dir);
            let out_path = export_dir.join(format!("{}-{}.md", bot.id, bot.thread_id));
            let _ = store::atomic_write(&out_path, md.as_bytes());
            editor::set_clipboard(&md);
            s.status_toast = Some((format!("Exported Markdown to {} (and copied).", out_path.display()), false));
            return;
        }
        if let Some(rest) = action.strip_prefix("pick_card_opt:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, entry_id, idx_s) = (parts[0], parts[1], parts[2]);
                let idx = idx_s.parse::<usize>().unwrap_or(0);
                let chosen_opt = {
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    let mut picked: Option<String> = None;
                    if let Some(live) = s.live.get_mut(bot_id) {
                        if let Some(e) = live.transcript.iter_mut().find(|e| e.id == entry_id) {
                            if let Some(store::transcript::InteractiveCard::Options { options, chosen, .. }) = e.card.as_mut() {
                                if let Some(opt) = options.get(idx).cloned() {
                                    *chosen = Some(opt.clone());
                                    picked = Some(opt);
                                }
                            }
                        }
                        if picked.is_some() {
                            let _ = store::transcript::rewrite_transcript(&store, bot_id, &live.transcript);
                        }
                    }
                    picked
                };
                if let Some(opt_text) = chosen_opt {
                    let harness = Arc::clone(&self.harness);
                    let bid = bot_id.to_string();
                    std::thread::spawn(move || {
                        let _ = harness.send_prompt(&bid, "You", &opt_text);
                    });
                }
            }
            return;
        }
        if let Some((_, entry_id)) = action.strip_prefix("table_search:").and_then(|r| r.split_once(':')) {
            let q = val_str(values, &format!("table_search_{entry_id}"));
            lock(&self.harness.state).table_views.entry(entry_id.to_string()).or_default().0 = q;
            return;
        }
        if let Some((_, entry_id)) = action.strip_prefix("table_wrap:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let v = s.table_views.entry(entry_id.to_string()).or_default();
            v.1 = !v.1;
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("save_card_csv:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let card = s.live.get(bot_id).and_then(|l| l.transcript.iter().find(|e| e.id == entry_id)).and_then(|e| match &e.card {
                Some(store::transcript::InteractiveCard::DataTable { title, csv_raw, .. }) => Some((title.clone(), csv_raw.clone())),
                _ => None,
            });
            if let Some((title, csv)) = card {
                let path = s.store.root().join("exports").join(format!("{}-{}.csv", store::sanitize_slug(&title), chrono::Local::now().format("%Y%m%d-%H%M%S")));
                s.status_toast = Some(match store::atomic_write(&path, csv.as_bytes()) {
                    Ok(()) => {
                        korupsi_plugin_sdk::sys::reveal(&path);
                        (format!("Saved {}.", path.display()), false)
                    }
                    Err(e) => (e, true),
                });
            }
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("copy_card_csv:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            if let Some(csv) = s
                .live
                .get(bot_id)
                .and_then(|l| l.transcript.iter().find(|e| e.id == entry_id))
                .and_then(|e| match &e.card {
                    Some(store::transcript::InteractiveCard::DataTable { csv_raw, .. }) => Some(csv_raw.clone()),
                    _ => None,
                })
            {
                editor::set_clipboard(&csv);
                s.status_toast = Some(("Copied CSV to clipboard.".into(), false));
            }
            return;
        }
        if action == "mark_notifications_read" {
            let store = lock(&self.harness.state).store.clone();
            let _ = crate::store::notifications::mark_read(&store, &[]);
            return;
        }
        // A file a bot handed over (`attach_file`): its kept copy.
        for (prefix, reveal) in [("open_attachment:", false), ("reveal_attachment:", true)] {
            if let Some((bot_id, entry_id)) = action.strip_prefix(prefix).and_then(|r| r.split_once(':')) {
                let store = lock(&self.harness.state).store.clone();
                match crate::store::attachments::kept_path(&store, bot_id, entry_id) {
                    Some(p) if reveal => korupsi_plugin_sdk::sys::reveal(&p),
                    Some(p) => korupsi_plugin_sdk::sys::open_path(&p),
                    None => lock(&self.harness.state).status_toast = Some(("That file is no longer kept.".into(), true)),
                }
                return;
            }
        }
        if let Some(rest) = action.strip_prefix("react_msg:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, entry_id, emoji) = (parts[0], parts[1], parts[2]);
                let pending_action = {
                    let mut s = lock(&self.harness.state);
                    s.toggle_reaction(bot_id, entry_id, emoji);
                    if emoji == "👍" || emoji == "👎" {
                        s.pending_approvals
                            .iter()
                            .find(|a| a.bot_id == bot_id)
                            .map(|a| (a.id.clone(), a.questions.first().cloned(), emoji == "👍"))
                    } else {
                        None
                    }
                };
                // Thumbs-up / thumbs-down also resolves an open approval or Yes/No question for this bot!
                if let Some((apr_id, q_opt, approve)) = pending_action {
                    if let Some(q) = q_opt {
                        let answer = q
                            .options
                            .get(if approve { 0 } else { 1 })
                            .map(|(l, _)| l.clone())
                            .unwrap_or_else(|| if approve { "Yes".into() } else { "No".into() });
                        self.harness.answer_ask_question(&apr_id, &[(q.question, answer)]);
                    } else {
                        self.harness.resolve_approval(&apr_id, approve, false);
                    }
                }
            }
            return;
        }
        if action == "stop_speaking" {
            let stopped = self.harness.stop_speaking();
            if stopped {
                lock(&self.harness.state).status_toast = Some(("Stopped reading aloud.".into(), false));
            }
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("read_aloud_msg:").and_then(|r| r.split_once(':')) {
            let text = lock(&self.harness.state)
                .live
                .get(bot_id)
                .and_then(|l| l.transcript.iter().find(|e| e.id == entry_id))
                .map(|e| e.text.clone())
                .unwrap_or_default();
            let voice = lock(&self.harness.state).bot(bot_id).and_then(|b| b.voice.clone());
            match self.harness.read_aloud(&text, voice.as_deref()) {
                Ok(()) => lock(&self.harness.state).status_toast = Some(("Reading message aloud…".into(), false)),
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("toggle_pin_msg:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).toggle_pin_entry(bot_id, entry_id);
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("retry_msg:").and_then(|r| r.split_once(':')) {
            let prompt_to_retry = {
                let s = lock(&self.harness.state);
                s.live.get(bot_id).and_then(|l| {
                    let pos = l.transcript.iter().position(|e| e.id == entry_id)?;
                    l.transcript[..=pos]
                        .iter()
                        .rev()
                        .find(|e| e.kind == store::transcript::EntryKind::User)
                        .map(|e| e.text.clone())
                })
            };
            if let Some(text) = prompt_to_retry {
                let harness = Arc::clone(&self.harness);
                let bid = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bid, "You", &text);
                });
            }
            return;
        }
        if let Some((restore_files, rest)) = action
            .strip_prefix("rewind_to_msg:")
            .map(|r| (false, r))
            .or_else(|| action.strip_prefix("rewind_files_msg:").map(|r| (true, r)))
        {
            if let Some((bot_id, entry_id)) = rest.split_once(':') {
                self.harness.restart_bot_session(bot_id);
                let mut s = lock(&self.harness.state);
                match s.rewind_and_branch(bot_id, entry_id, restore_files) {
                    Ok(rewound_text) => {
                        ui.set_value("chat_input", rewound_text);
                        s.status_toast = Some((
                            if restore_files {
                                "Branched into a fresh thread and restored workspace files.".into()
                            } else {
                                "Branched into a fresh thread before that message.".into()
                            },
                            false,
                        ));
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
            }
            return;
        }
        if let Some((bot_id, idx_s)) = action.strip_prefix("steer_queued:").and_then(|r| r.split_once(':')) {
            let idx = idx_s.parse::<usize>().unwrap_or(0);
            let steered = {
                let mut s = lock(&self.harness.state);
                s.live.get_mut(bot_id).and_then(|l| {
                    (idx < l.queued_prompts.len()).then(|| l.queued_prompts.remove(idx))
                })
            };
            if let Some(msg) = steered {
                let harness = Arc::clone(&self.harness);
                let bid = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bid, "You", &format!("/steer {msg}"));
                });
            }
            return;
        }
        if let Some((bot_id, idx_s)) = action.strip_prefix("cancel_queued:").and_then(|r| r.split_once(':')) {
            let idx = idx_s.parse::<usize>().unwrap_or(0);
            let mut s = lock(&self.harness.state);
            if let Some(l) = s.live.get_mut(bot_id) {
                if idx < l.queued_prompts.len() {
                    l.queued_prompts.remove(idx);
                }
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("restart_bot:") {
            self.harness.restart_bot_session(bot_id);
            lock(&self.harness.state).status_toast = Some(("Bot process restarted.".into(), false));
            return;
        }
        // Threads (`store::threads`). "reset_thread" is the old name of New Thread.
        if let Some(bot_id) = action.strip_prefix("reset_thread:").or_else(|| action.strip_prefix("new_thread:")) {
            let done = self.harness.new_thread(bot_id, None);
            self.after_thread_change(bot_id, done, "New thread.");
            return;
        }
        // A `korupsi://korupsi-bot/<bot>[/<thread>]` link opened from outside the
        // app: shows that chat and nothing else (no message, no new thread).
        if let Some(rest) = action.strip_prefix("open_link:") {
            self.open_link(rest);
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("open_thread:").and_then(|r| r.split_once(':')) {
            let done = self.harness.change_thread(bot_id, |store, bot| store::threads::switch_thread(store, bot, thread_id));
            self.after_thread_change(bot_id, done, "");
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("toggle_thread_pin:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).update_bot(bot_id, |b| store::threads::toggle_pin(b, thread_id));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("open_all_threads:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.screen = Screen::Threads { bot_id: (!bot_id.trim().is_empty()).then(|| bot_id.trim().to_string()) };
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("jump_thread:").and_then(|r| r.split_once(':')) {
            let done = self.harness.change_thread(bot_id, |store, bot| store::threads::switch_thread(store, bot, thread_id));
            self.after_thread_change(bot_id, done, "");
            return;
        }
        if let Some(rest) = action.strip_prefix("snooze_thread:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, thread_id, hours) = (parts[0], parts[1], parts[2].parse::<u64>().unwrap_or(1).max(1));
                let until = store::now_secs().saturating_add(hours * 3_600);
                let mut s = lock(&self.harness.state);
                let mut res = Ok(());
                s.update_bot(bot_id, |b| res = store::threads::snooze_thread(b, thread_id, Some(until)));
                s.status_toast = Some(match res {
                    Ok(()) => (format!("Thread snoozed for {hours}h."), false),
                    Err(e) => (e, true),
                });
            }
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("unsnooze_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let mut res = Ok(());
            s.update_bot(bot_id, |b| res = store::threads::snooze_thread(b, thread_id, None));
            s.status_toast = Some(match res {
                Ok(()) => ("Thread unsnoozed.".into(), false),
                Err(e) => (e, true),
            });
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("start_rename_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.renaming_thread = Some((bot_id.to_string(), thread_id.to_string()));
            if !matches!(s.screen, Screen::Threads { .. }) {
                s.screen = Screen::Threads { bot_id: Some(bot_id.to_string()) };
            }
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("save_rename_thread:").and_then(|r| r.split_once(':')) {
            let new_title = val_str(values, "rename_thread_title");
            let mut s = lock(&self.harness.state);
            let mut outcome = Ok(());
            s.update_bot(bot_id, |b| outcome = store::threads::rename_thread(b, thread_id, &new_title));
            match outcome {
                Ok(()) => {
                    s.renaming_thread = None;
                    s.status_toast = Some(("Thread renamed.".into(), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("set_main_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let mut res = Ok(());
            s.update_bot(bot_id, |b| res = store::threads::set_main_thread(b, thread_id));
            s.status_toast = Some(match res {
                Ok(()) => ("Set as main thread.".into(), false),
                Err(e) => (e, true),
            });
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("toggle_close_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let now_closed = s.bot(bot_id).and_then(|b| b.threads.iter().find(|t| t.id == thread_id)).is_none_or(|t| !t.closed);
            s.update_bot(bot_id, |b| {
                let _ = store::threads::set_closed(b, thread_id, now_closed);
            });
            s.status_toast = Some((
                if now_closed { "Conversation closed.".into() } else { "Conversation reopened.".into() },
                false,
            ));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("delete_closed_threads:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let mut removed = 0usize;
            s.update_bot(bot_id, |b| removed = store::threads::delete_closed_threads(&store, b));
            s.status_toast = Some((format!("Deleted {removed} closed conversation(s)."), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("create_thread_folder:") {
            let name = val_str(values, &format!("new_folder_name_{bot_id}"));
            let mut s = lock(&self.harness.state);
            let mut res = Ok(String::new());
            s.update_bot(bot_id, |b| res = store::threads::create_folder(b, &name));
            match res {
                Ok(_) => {
                    ui.set_value(&format!("new_folder_name_{bot_id}"), "");
                    s.status_toast = Some(("Created thread folder.".into(), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, folder_id)) = action.strip_prefix("delete_thread_folder:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| store::threads::delete_folder(b, folder_id));
            s.status_toast = Some(("Folder removed (conversations kept).".into(), false));
            return;
        }
        if let Some(rest) = action.strip_prefix("move_thread_folder:") {
            let mut parts = rest.splitn(3, ':');
            if let (Some(bot_id), Some(tid), Some(fid)) = (parts.next(), parts.next(), parts.next()) {
                let mut s = lock(&self.harness.state);
                s.update_bot(bot_id, |b| {
                    let _ = store::threads::move_to_folder(b, tid, (!fid.is_empty()).then_some(fid));
                });
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("copy_bot_link:") {
            let mut s = lock(&self.harness.state);
            if let Some(thread_id) = s.bot(bot_id).map(|b| b.thread_id.clone()) {
                let link = store::threads::chat_link(bot_id, &thread_id);
                editor::set_clipboard(&link);
                s.status_toast = Some((format!("Copied link: {link}"), false));
            }
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("copy_thread_link:").and_then(|r| r.split_once(':')) {
            let link = store::threads::chat_link(bot_id, thread_id);
            editor::set_clipboard(&link);
            lock(&self.harness.state).status_toast = Some((format!("Copied link: {link}"), false));
            return;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("clear_thread_model:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                let _ = store::threads::set_thread_model(b, thread_id, None);
            });
            s.status_toast = Some(("Thread now follows its bot's model.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("switch_all_thread_models:") {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let mut count = 0usize;
            s.update_bot(bot_id, |b| count = store::threads::reset_all_thread_models(b));
            s.status_toast = Some((format!("Switched {count} thread(s) back onto this bot's model."), false));
            return;
        }
        if let Some(rest) = action.strip_prefix("set_thread_trust:") {
            let mut parts = rest.splitn(3, ':');
            if let (Some(bot_id), Some(tid), Some(mode)) = (parts.next(), parts.next(), parts.next()) {
                let override_trust = if mode == "bot" { None } else { TrustPolicy::from_id(mode) };
                let effective = {
                    let mut s = lock(&self.harness.state);
                    let mut eff = TrustPolicy::default();
                    s.update_bot(bot_id, |b| {
                        let _ = store::threads::set_thread_trust(b, tid, override_trust);
                        eff = store::threads::effective_open_thread_trust(b);
                    });
                    eff
                };
                let live_ok = self.harness.set_live_permission_mode(bot_id, effective);
                lock(&self.harness.state).status_toast = Some((
                    if live_ok {
                        format!("Approval mode set to {} (applied live).", effective.label())
                    } else {
                        format!("Approval mode set to {}.", effective.label())
                    },
                    false,
                ));
            }
            return;
        }
        // `ask_delete_thread:<bot>:<thread>`; `ask_clear_thread:<bot>` is the open one.
        let delete_one = action
            .strip_prefix("ask_delete_thread:")
            .and_then(|r| r.split_once(':'))
            .map(|(b, t)| (b.to_string(), t.to_string()))
            .or_else(|| {
                let bot_id = action.strip_prefix("ask_clear_thread:")?;
                let open = lock(&self.harness.state).bot(bot_id)?.thread_id.clone();
                Some((bot_id.to_string(), open))
            });
        if let Some((bot_id, thread_id)) = delete_one {
            let title = lock(&self.harness.state)
                .bot(&bot_id)
                .and_then(|b| b.threads.iter().find(|t| t.id == thread_id).map(|t| t.title.clone()))
                .unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            editor::confirm(
                &format!("Delete the thread “{title}”?"),
                "Its messages are deleted. SOUL.md, MEMORY.md and the bot's other threads are kept.",
                &["Delete", "Cancel"],
                move |choice| {
                    if choice.as_deref() == Some("Delete") {
                        let done = harness.change_thread(&bot_id, |store, bot| store::threads::delete_thread(store, bot, &thread_id));
                        thread_toast(&harness, done, "Deleted the thread.");
                    }
                },
            );
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("ask_delete_all_threads:") {
            let name = lock(&self.harness.state).bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            editor::confirm(
                &format!("Delete all of {name}'s threads?"),
                "Every conversation with this bot is deleted and a new empty thread opens. SOUL.md and MEMORY.md are kept.",
                &["Delete All", "Cancel"],
                move |choice| {
                    if choice.as_deref() == Some("Delete All") {
                        let done = harness.change_thread(&bot_id, store::threads::delete_all_threads);
                        thread_toast(&harness, done, "Deleted all threads.");
                    }
                },
            );
            ui.skip_render();
            return;
        }
        if let Some(sample) = action.strip_prefix("load_sample_playbook:") {
            let md = match sample {
                "research" => view::playbook::SAMPLE_RESEARCH_TEAM,
                _ => view::playbook::SAMPLE_ENGINEERING_TEAM,
            };
            ui.set_value("playbook_markdown", md);
            let mut s = lock(&self.harness.state);
            s.playbook_draft_text = md.to_string();
            match playbook::parse_team_md(md) {
                Ok(pb) => {
                    s.playbook_preview = Some(pb);
                    s.status_toast = None;
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if action == "toggle_browser_preview_active" {
            let active_id = {
                let s = lock(&self.harness.state);
                s.active_chat_bot_id().map(str::to_string).or_else(|| s.last_bot_id.clone())
            };
            if let Some(bot_id) = active_id {
                let now_open = {
                    let mut s = lock(&self.harness.state);
                    // Ensure the bot has at least the built-in browser enabled when the user opens Screen.
                    if s.bot(&bot_id).is_some_and(|b| b.chrome_profile.as_deref().is_none_or(|p| p.trim().is_empty())) {
                        s.update_bot(&bot_id, |b| b.chrome_profile = Some(crate::browser::BUILTIN_PROFILE.to_string()));
                    }
                    let live = s.live.entry(bot_id.clone()).or_default();
                    if live.browser_popped_out {
                        drop(s);
                        self.harness.pop_in_browser(&bot_id);
                        return;
                    }
                    live.browser_preview_open = !live.browser_preview_open;
                    if !live.browser_preview_open {
                        live.browser_fullscreen = false;
                    }
                    live.browser_preview_open
                };
                if now_open {
                    self.harness.start_browser_preview_ticker(&bot_id);
                }
            }
            return;
        }
        if action == "open_builtin_browser_active" {
            let active = {
                let s = lock(&self.harness.state);
                s.active_chat_bot_id().map(str::to_string).or_else(|| s.last_bot_id.clone())
            };
            if let Some(bot_id) = active {
                self.harness.pop_out_browser(&bot_id);
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("browser_pop_in:") {
            self.harness.pop_in_browser(bot_id);
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_browser_preview:") {
            let now_open = {
                let mut s = lock(&self.harness.state);
                let live = s.live.entry(bot_id.to_string()).or_default();
                if live.browser_popped_out {
                    drop(s);
                    self.harness.pop_in_browser(bot_id);
                    return;
                }
                live.browser_preview_open = !live.browser_preview_open;
                if !live.browser_preview_open {
                    live.browser_fullscreen = false;
                }
                live.browser_preview_open
            };
            if now_open {
                self.harness.start_browser_preview_ticker(bot_id);
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_browser_fullscreen:") {
            let mut s = lock(&self.harness.state);
            let live = s.live.entry(bot_id.to_string()).or_default();
            live.browser_preview_open = true;
            live.browser_fullscreen = !live.browser_fullscreen;
            return;
        }
        if let Some(bot_id) = action.strip_prefix("new_browser_tab:") {
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || {
                match h.browser.new_tab(&bid, &tab_key, &profile, &store_root, None) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return;
        }
        if let Some((bot_id, target_id)) = action.strip_prefix("switch_browser_tab:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let tid = target_id.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.switch_tab(&tab_key, &tid);
                h.refresh_browser_preview(&bid);
            });
            return;
        }
        if let Some((bot_id, target_id)) = action.strip_prefix("close_browser_tab_id:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let tid = target_id.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.close_tab_by_id(&tab_key, &tid);
                h.refresh_browser_preview(&bid);
            });
            return;
        }
        if let Some((bot_id, url)) = action.strip_prefix("browser_go_url:").and_then(|r| r.split_once(':')) {
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let target_url = url.to_string();
            std::thread::spawn(move || {
                match h.browser.navigate(&bid, &tab_key, &profile, &store_root, &target_url) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("browser_go:") {
            let url = val_str(values, "browser_url_input");
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || {
                match h.browser.navigate(&bid, &tab_key, &profile, &store_root, &url) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return;
        }
        if let Some((bot_id, nav_cmd)) = action.strip_prefix("browser_nav:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let cmd = nav_cmd.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.nav_action(&tab_key, &cmd);
                h.refresh_browser_preview(&bid);
            });
            return;
        }
        if let Some((bot_id, input)) = action.strip_prefix("browser_input:").and_then(|r| r.split_once(':')) {
            // Only while the person holds the browser: the bot's own turn
            // must not be interleaved with stray clicks.
            let Some(input) = browser::session::UserInput::parse(input).filter(|_| self.harness.browser.is_control_held(bot_id)) else { return };
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let tx = self.browser_input.get_or_insert_with(|| spawn_browser_input_worker(Arc::clone(&self.harness)));
            let _ = tx.send((bot_id.to_string(), tab_key, input));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("refresh_browser_preview:") {
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || h.refresh_browser_preview(&bid));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("take_browser_control:") {
            self.harness.browser.set_control_held(bot_id, true);
            let mut s = lock(&self.harness.state);
            s.live.entry(bot_id.to_string()).or_default().browser_control_held = true;
            // The chat's "You have control" banner says it (and stays until Return to Bot).
            s.status_toast = None;
            return;
        }
        if let Some(bot_id) = action.strip_prefix("release_browser_control:") {
            self.harness.browser.set_control_held(bot_id, false);
            let mut s = lock(&self.harness.state);
            s.live.entry(bot_id.to_string()).or_default().browser_control_held = false;
            s.status_toast = Some(("Returned browser control to the bot.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("open_builtin_browser:") {
            self.harness.pop_out_browser(bot_id);
            return;
        }
        if let Some(pid) = action.strip_prefix("open_shared_browser:") {
            let store_root = lock(&self.harness.state).store.root().to_path_buf();
            let profile = format!("{}{pid}", crate::browser::BUILTIN_SHARED_PREFIX);
            let h = Arc::clone(&self.harness);
            std::thread::spawn(move || {
                match h.browser.open_builtin_window(&store_root, "", &profile, None) {
                    Ok(()) => lock(&h.state).status_toast = Some(("Opened shared browser profile window (logins & cookies are saved for every bot using it).".into(), false)),
                    Err(e) => lock(&h.state).status_toast = Some((e, true)),
                }
                h.request_render();
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("close_builtin_browser:") {
            let (store_root, profile) = {
                let s = lock(&self.harness.state);
                let prof = s
                    .bot(bot_id)
                    .and_then(|b| b.chrome_profile.clone())
                    .filter(|p| crate::browser::is_builtin_profile(p))
                    .unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (s.store.root().to_path_buf(), prof)
            };
            let (pool_key, _) = crate::browser::builtin_profile_key_and_dir(&store_root, bot_id, &profile);
            // Closed for good: the window watcher doesn't bring it back.
            lock(&self.harness.state).live.entry(bot_id.to_string()).or_default().browser_popped_out = false;
            self.harness.browser.stop_builtin(&pool_key);
            self.harness.browser.forget_profile(&profile);
            lock(&self.harness.state).status_toast = Some(("Closed built-in browser.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("create_browser_profile:") {
            let field = if bot_id.is_empty() { "settings_browser_profile_name" } else { "new_browser_profile_name" };
            let name = val_str(values, field).trim().to_string();
            if name.is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter a name for the shared browser profile.".into(), true));
                return;
            }
            let id = store::sanitize_slug(&name);
            let mut s = lock(&self.harness.state);
            if !s.config.browser_profiles.iter().any(|p| p.id == id) {
                s.config.browser_profiles.push(store::BrowserProfileSpec { id: id.clone(), name: name.clone() });
                let cfg = s.config.clone();
                let _ = s.store.save_config(&cfg);
            }
            if !bot_id.is_empty() {
                let prof_val = format!("{}{id}", crate::browser::BUILTIN_SHARED_PREFIX);
                s.update_bot(bot_id, |b| b.chrome_profile = Some(prof_val));
                drop(s);
                self.harness.restart_bot_session(bot_id);
                lock(&self.harness.state).status_toast = Some((format!("Created and assigned shared browser profile “{name}”."), false));
            } else {
                s.status_toast = Some((format!("Created shared browser profile “{name}”."), false));
            }
            ui.set_value(field, "");
            return;
        }
        if let Some(pid) = action.strip_prefix("ask_delete_browser_profile:") {
            lock(&self.harness.state).confirm_profile_delete = Some(pid.to_string());
            return;
        }
        if action == "cancel_delete_browser_profile" {
            lock(&self.harness.state).confirm_profile_delete = None;
            return;
        }
        if let Some(pid) = action.strip_prefix("delete_browser_profile:") {
            let safe = store::sanitize_slug(pid);
            let target_val = format!("{}{safe}", crate::browser::BUILTIN_SHARED_PREFIX);
            // Its window, if popped out, closes for good (not back to the panel).
            {
                let mut s = lock(&self.harness.state);
                s.confirm_profile_delete = None;
                let users: Vec<String> = s.bots.iter().filter(|b| b.chrome_profile.as_deref() == Some(target_val.as_str())).map(|b| b.id.clone()).collect();
                for bid in &users {
                    let live = s.live.entry(bid.clone()).or_default();
                    live.browser_popped_out = false;
                    live.browser_control_held = false;
                    self.harness.browser.set_control_held(bid, false);
                }
            }
            self.harness.browser.stop_builtin(&format!("shared:{safe}"));
            self.harness.browser.forget_profile(&target_val);
            let mut s = lock(&self.harness.state);
            let name = s.config.browser_profiles.iter().find(|p| p.id == safe).map_or(safe.clone(), |p| p.name.clone());
            let profile_dir = s.store.root().join("browser-profiles").join(&safe);
            let _ = std::fs::remove_dir_all(&profile_dir);
            s.config.browser_profiles.retain(|p| p.id != safe);
            let cfg = s.config.clone();
            let _ = s.store.save_config(&cfg);
            // Its bots keep a browser: their own built-in one.
            let affected: Vec<String> = s
                .bots
                .iter()
                .filter(|b| b.chrome_profile.as_deref() == Some(target_val.as_str()))
                .map(|b| b.id.clone())
                .collect();
            for bid in &affected {
                s.update_bot(bid, |b| b.chrome_profile = Some(crate::browser::BUILTIN_PROFILE.to_string()));
            }
            s.status_toast = Some((
                match affected.len() {
                    0 => format!("Deleted shared profile “{name}”."),
                    n => format!("Deleted shared profile “{name}” — {n} bot(s) now use their own Built-in Browser."),
                },
                false,
            ));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_chrome_profile:") {
            let pick = val_str(values, "profile_chrome").trim().to_string();
            // The engine lists its tools once: restart it so the browser tools come or go.
            self.harness.restart_bot_session(bot_id);
            if !crate::browser::is_builtin_profile(&pick) {
                self.harness.browser.stop_builtin(&format!("bot:{bot_id}"));
            }
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.chrome_profile = (!pick.is_empty()).then(|| pick.clone());
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            let toast = if pick.is_empty() {
                "Browser off for this bot.".into()
            } else if pick == crate::browser::BUILTIN_PROFILE {
                "This bot now uses its own Built-in Browser profile.".into()
            } else if let Some(pid) = pick.strip_prefix(crate::browser::BUILTIN_SHARED_PREFIX) {
                let pname = s.config.browser_profiles.iter().find(|p| p.id == pid).map_or(pid, |p| p.name.as_str());
                format!("This bot now uses shared browser profile “{pname}”.")
            } else {
                format!("This bot now browses in Chrome profile “{pick}”.")
            };
            s.status_toast = Some((toast, false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_bot_cwd:") {
            let cwd_raw = val_str(values, "cwd").trim().to_string();
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.cwd = if cwd_raw.is_empty() { None } else { Some(cwd_raw.clone()) };
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            s.status_toast = Some((
                if cwd_raw.is_empty() {
                    "Cleared working folder (using the bot's own folder).".into()
                } else {
                    format!("Working folder set to {cwd_raw}.")
                },
                false,
            ));
            return;
        }
        if let Some(rest) = action.strip_prefix("set_bot_trust:") {
            if let Some((bot_id, trust_id)) = rest.split_once(':') {
                if let Some(trust) = TrustPolicy::from_id(trust_id) {
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    if let Some(bot) = s.bot_mut(bot_id) {
                        bot.trust = trust;
                        let clone = bot.clone();
                        let _ = roster::save_bot(&store, &clone);
                    }
                    s.status_toast = Some((format!("Trust policy set to {}.", trust.label()), false));
                }
            }
            return;
        }
        if let Some(rest) = action.strip_prefix("set_bot_engine:") {
            if let Some((bot_id, eng_id)) = rest.split_once(':') {
                if let Some(kind) = RuntimeKind::from_id(eng_id) {
                    self.harness.restart_bot_session(bot_id);
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    if let Some(bot) = s.bot_mut(bot_id) {
                        bot.engine = kind;
                        bot.session_id = None;
                        let clone = bot.clone();
                        let _ = roster::save_bot(&store, &clone);
                    }
                    if let Some(live) = s.live.get_mut(bot_id) {
                        live.caps = kind.caps();
                    }
                    s.status_toast = Some((format!("Switched engine to {}.", kind.label()), false));
                }
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("profile_engine_changed:") {
            let mut switched = false;
            if let Some(kind) = RuntimeKind::from_id(&val_str(values, "profile_engine")) {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                if let Some(bot) = s.bot_mut(bot_id).filter(|b| b.engine != kind) {
                    // One engine's model ID means nothing to another.
                    bot.engine = kind;
                    bot.model = "default".into();
                    bot.session_id = None;
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                    switched = true;
                }
                if switched {
                    s.profile_custom_model = None;
                }
            }
            if switched {
                ui.set_value("profile_model_pick", "default");
                ui.set_value("profile_model", "default");
                self.harness.restart_bot_session(bot_id);
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("profile_model_pick:") {
            let custom = val_str(values, "profile_model_pick") == CUSTOM_MODEL;
            lock(&self.harness.state).profile_custom_model = custom.then(|| bot_id.to_string());
            return;
        }
        if let Some(bot_id) = action.strip_prefix("save_profile:") {
            let versions_store = lock(&self.harness.state).store.clone();
            store::profile_versions::note(&versions_store, bot_id, "Earlier");
            let mut restarted = false;
            {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                let was_cos = s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff);
                let want_cos = match val_str(values, "profile_role").as_str() {
                    "chief" => true,
                    "member" => false,
                    _ if values.contains_key("profile_cos") => val_bool(values, "profile_cos"),
                    _ => was_cos,
                };
                let new_dept = {
                    let d = val_str(values, "profile_dept");
                    if d.trim().is_empty() {
                        s.bot(bot_id).map(|b| b.department.clone()).unwrap_or_else(|| "General".into())
                    } else {
                        d.trim().to_string()
                    }
                };
                if !want_cos {
                    if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, &new_dept) {
                        s.status_toast = Some((e, true));
                        return;
                    }
                }
                let has_model_list = s.bot(bot_id).and_then(|b| s.model_options(b)).is_some();
                s.profile_custom_model = None;
                if let Some(bot) = s.bot_mut(bot_id) {
                    let prev_engine = bot.engine;
                    let prev_model = bot.model.clone();
                    let name = val_str(values, "profile_name");
                    if !name.trim().is_empty() {
                        bot.name = name.trim().to_string();
                    }
                    if values.contains_key("profile_title") {
                        bot.title = val_str(values, "profile_title").trim().to_string();
                    }
                    bot.department = new_dept;
                    // A typed #RRGGBB wins over the swatch.
                    if values.contains_key("profile_color") || values.contains_key("profile_color_hex") {
                        let hex = val_str(values, "profile_color_hex");
                        let hex = hex.trim();
                        let color = if hex.len() == 7 && hex.starts_with('#') && hex[1..].chars().all(|c| c.is_ascii_hexdigit()) {
                            hex.to_string()
                        } else {
                            val_str(values, "profile_color")
                        };
                        bot.color = (!color.trim().is_empty()).then(|| color.trim().to_string());
                    }
                    if values.contains_key("profile_pinned") {
                        bot.pinned = val_bool(values, "profile_pinned");
                    }
                    if let Some(eng) = RuntimeKind::from_id(&val_str(values, "profile_engine")) {
                        bot.engine = eng;
                    }
                    // A picked model, else (no list, or "Custom ID…") the typed one.
                    if values.contains_key("profile_model_pick") || values.contains_key("profile_model") {
                        let pick = val_str(values, "profile_model_pick");
                        let model = if has_model_list && !pick.is_empty() && pick != CUSTOM_MODEL { pick } else { val_str(values, "profile_model") };
                        bot.model = if model.trim().is_empty() { "default".into() } else { model.trim().to_string() };
                    }
                    let effort = val_str(values, "profile_effort");
                    if !effort.is_empty() {
                        bot.effort = effort;
                    }
                    if let Some(trust) = TrustPolicy::from_id(&val_str(values, "profile_trust")) {
                        bot.trust = trust;
                    }
                    if values.contains_key("profile_cwd") {
                        let cwd = val_str(values, "profile_cwd");
                        bot.cwd = (!cwd.trim().is_empty()).then(|| cwd.trim().to_string());
                    }
                    if bot.engine == RuntimeKind::Acp {
                        let p = val_str(values, "profile_acp_preset");
                        if !p.trim().is_empty() {
                            bot.acp_preset = Some(p.trim().to_string());
                        }
                    }
                    if bot.engine == RuntimeKind::Api {
                        let p = val_str(values, "profile_api_provider");
                        if !p.trim().is_empty() {
                            bot.api_provider = Some(p.trim().to_string());
                        }
                        if values.contains_key("profile_api_base_url") {
                            let base = val_str(values, "profile_api_base_url");
                            bot.api_base_url = (!base.trim().is_empty()).then(|| base.trim().to_string());
                        }
                        if values.contains_key("profile_claude_endpoint") {
                            let ep = val_str(values, "profile_claude_endpoint");
                            bot.claude_endpoint_id = (!ep.trim().is_empty()).then(|| ep.trim().to_string());
                        }
                    }
                    if values.contains_key("profile_fb_engine") {
                        let fb_eng = val_str(values, "profile_fb_engine");
                        bot.failover.fallback_engine = if fb_eng == "none" || fb_eng.is_empty() {
                            None
                        } else {
                            RuntimeKind::from_id(&fb_eng)
                        };
                    }
                    if values.contains_key("profile_fb_model") {
                        let fb_mod = val_str(values, "profile_fb_model");
                        bot.failover.fallback_model = (!fb_mod.trim().is_empty()).then(|| fb_mod.trim().to_string());
                    }
                    if bot.engine == RuntimeKind::Custom && values.contains_key("profile_custom_bin") {
                        let bin = val_str(values, "profile_custom_bin");
                        let args: Vec<String> = val_str(values, "profile_custom_args")
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                        let protocol = parse_custom_protocol(&val_str(values, "profile_custom_proto"));
                        bot.custom_cli = Some(CustomCliConfig { binary: bin, args, protocol });
                    }
                    restarted = bot.engine != prev_engine || bot.model != prev_model;
                    if restarted {
                        bot.session_id = None;
                    }
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                }
                if want_cos != was_cos {
                    s.toggle_chief(bot_id);
                }
                s.status_toast = Some(("Bot profile saved.".into(), false));
                s.open_chat(bot_id);
            }
            store::profile_versions::note(&versions_store, bot_id, "You");
            // A new name gets its own setup suggestions.
            self.harness.maybe_suggest_setup(bot_id);
            if restarted {
                self.harness.restart_bot_session(bot_id);
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("refresh_acp_models:") {
            let (preset_id, cli_paths) = {
                let s = lock(&self.harness.state);
                let p = s.bot(bot_id).and_then(|b| b.acp_preset.clone()).unwrap_or_else(|| "opencode".into());
                (p, s.config.cli_paths.clone())
            };
            let toast = match agent_runtime::acp::find_preset(&preset_id) {
                Some(preset) => match agent_runtime::acp::locate_preset_binary(preset.id, cli_paths.get(preset.id).map(String::as_str)) {
                    Some(bin) => {
                        let args: Vec<String> = preset.default_args.iter().map(|s| (*s).to_string()).collect();
                        match agent_runtime::acp::discover_acp_models(&bin, &args, &[]) {
                            Ok(models) => {
                                let toast = format!("{} offers {} model(s): pick one under Model.", preset.label, models.len());
                                let mut s = lock(&self.harness.state);
                                s.engine_models.insert(RuntimeKind::Acp, models.into_iter().map(|m| (m.clone(), m)).collect());
                                s.acp_models_preset = Some(preset.id.to_string());
                                (toast, false)
                            }
                            Err(e) => (e, true),
                        }
                    }
                    None => (format!("{} (`{}`) is not installed yet.", preset.label, preset.binary), true),
                },
                None => (format!("Unknown ACP preset '{preset_id}'."), true),
            };
            lock(&self.harness.state).status_toast = Some(toast);
            return;
        }
        if let Some((bot_id, prov_id)) = action.strip_prefix("save_api_provider_key:").and_then(|r| r.split_once(':')) {
            let raw_key = val_str(values, "profile_api_key");
            if raw_key.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter an API key first.".into(), true));
                return;
            }
            let acct = agent_runtime::openai_compat::find_api_provider(prov_id)
                .map_or_else(|| format!("kbot-api:{prov_id}"), |p| p.keychain_account.to_string());
            match agent_backends::keychain::set(&acct, raw_key.trim()) {
                Ok(()) => {
                    ui.set_value("profile_api_key", "");
                    self.harness.restart_bot_session(bot_id);
                    lock(&self.harness.state).status_toast = Some((format!("Saved API key for '{prov_id}' in OS Keychain."), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, grp)) = action.strip_prefix("toggle_tool_group:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.disabled_tool_groups.iter().any(|d| d.eq_ignore_ascii_case(grp)) {
                    b.disabled_tool_groups.retain(|d| !d.eq_ignore_ascii_case(grp));
                } else {
                    b.disabled_tool_groups.push(grp.to_string());
                }
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_pin:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.pinned = !bot.pinned;
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_unread:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.unread = if bot.unread > 0 { 0 } else { 1 };
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            return;
        }
        if action == "mark_all_read" {
            lock(&self.harness.state).mark_all_read();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_chief:") {
            let mut s = lock(&self.harness.state);
            s.toggle_chief(bot_id);
            let chief = s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff);
            let name = s.bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            s.status_toast = Some((
                if chief { format!("{name} is now the Chief of Staff.") } else { format!("{name} is no longer the Chief of Staff.") },
                false,
            ));
            return;
        }
        // `move_bot:<id>:<department>` ("" leaves its department for General).
        if let Some((bot_id, dept)) = action.strip_prefix("move_bot:").and_then(|r| r.split_once(':')) {
            let dept = if dept.trim().is_empty() { "General".to_string() } else { dept.trim().to_string() };
            let mut s = lock(&self.harness.state);
            if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, &dept) {
                s.status_toast = Some((e, true));
                return;
            }
            if s.update_bot(bot_id, |b| b.department = dept.clone()) {
                s.status_toast = Some((format!("Moved to {dept}."), false));
            }
            return;
        }
        if let Some(pid) = action.strip_prefix("select_preset:") {
            let mut s = lock(&self.harness.state);
            let all = store::presets::list_all_presets(&s.store);
            if let Some(p) = all.iter().find(|x| x.id == pid) {
                ui.set_value("preset_bot_name", p.bot_name.as_str());
                ui.set_value("preset_bot_dept", s.config.new_bot_defaults.department.as_str());
                ui.set_value("preset_bot_engine", s.config.default_engine.id());
                s.selected_preset_id = Some(p.id.clone());
                s.screen = Screen::Templates;
            }
            return;
        }
        if let Some(pid) = action.strip_prefix("confirm_create_preset:") {
            let override_name = val_str(values, "preset_bot_name");
            let override_dept = val_str(values, "preset_bot_dept");
            let engine = RuntimeKind::from_id(&val_str(values, "preset_bot_engine"))
                .unwrap_or_else(|| lock(&self.harness.state).config.default_engine);
            let (store, defaults) = {
                let s = lock(&self.harness.state);
                (s.store.clone(), s.config.new_bot_defaults.clone())
            };
            let all = store::presets::list_all_presets(&store);
            let Some(preset) = all.iter().find(|x| x.id == pid) else { return };
            match store::presets::create_bot_from_preset(&store, preset, Some(&override_name), Some(&override_dept), engine, &defaults) {
                Ok(bot) => {
                    let mut s = lock(&self.harness.state);
                    s.selected_preset_id = None;
                    s.reload_from_disk();
                    s.open_chat(&bot.id);
                    s.status_toast = Some((format!("Created '{}' from template.", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(pid) = action.strip_prefix("remove_preset:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = store::presets::remove_imported_preset(&store, pid);
            let mut s = lock(&self.harness.state);
            if s.selected_preset_id.as_deref() == Some(pid) {
                s.selected_preset_id = None;
            }
            s.status_toast = Some(("Removed imported template.".into(), false));
            return;
        }
        if let Some(idx) = action.strip_prefix("forget_about_me_line:").and_then(|i| i.parse::<usize>().ok()) {
            let mut s = lock(&self.harness.state);
            let text = store::about_me::read(&s.store);
            if let Some(line) = text.lines().nth(idx).filter(|l| store::about_me::is_learned(l)) {
                let fact = store::about_me::learned_fact(line).to_string();
                let done = store::about_me::forget(&s.store, &fact);
                s.status_toast = Some(match done {
                    Ok(_) => ("Forgotten; no bot learns it again.".into(), false),
                    Err(e) => (e, true),
                });
            }
            return;
        }
        if let Some(term) = action.strip_prefix("unforget_about_me:") {
            let s = lock(&self.harness.state);
            let _ = store::about_me::unforget(&s.store, term);
            return;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_browser_evidence:") {
            let dir = {
                let s = lock(&self.harness.state);
                let thread = s.bot(bot_id).map(|b| b.thread_id.clone()).unwrap_or_default();
                crate::browser::evidence::dir_for(&s.store.bot_dir(bot_id), &format!("chat:{bot_id}:{thread}"))
            };
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("use_suggested_reply:") {
            let text = lock(&self.harness.state).live.get_mut(bot_id).and_then(|l| l.suggested_reply.take());
            if let Some(text) = text {
                let harness = Arc::clone(&self.harness);
                let bot_id = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bot_id, "You", &text);
                });
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("dismiss_suggested_reply:") {
            if let Some(l) = lock(&self.harness.state).live.get_mut(bot_id) {
                l.suggested_reply = None;
            }
            return;
        }
        if let Some((bot_id, idx)) = action.strip_prefix("setup_job:").and_then(|r| r.split_once(':')) {
            let job = idx.parse::<usize>().ok().and_then(|i| lock(&self.harness.state).setup_jobs(bot_id).get(i).cloned());
            if let Some(job) = job {
                let harness = Arc::clone(&self.harness);
                let bot_id = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bot_id, "You", &format!("/setup {job}"));
                });
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("quick_setup:") {
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.send_prompt(&bot_id, "You", "/setup");
            });
            return;
        }
        if let Some(dept) = action.strip_prefix("open_dept:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            let inst = roster::load_roster(&s.store).department_instructions.get(dept).cloned().unwrap_or_default();
            ui.set_value("dept_rename_to", dept);
            ui.set_value("dept_shared_inst", inst);
            s.screen = Screen::Department { name: dept.to_string() };
            return;
        }
        if let Some(dept) = action.strip_prefix("toggle_pause_dept:") {
            let (store, now_paused, dept_bots) = {
                let s = lock(&self.harness.state);
                let mut r = roster::load_roster(&s.store);
                let was_paused = r.paused_departments.iter().any(|d| d.eq_ignore_ascii_case(dept));
                if was_paused {
                    r.paused_departments.retain(|d| !d.eq_ignore_ascii_case(dept));
                } else {
                    r.paused_departments.push(dept.to_string());
                }
                let _ = roster::save_roster(&s.store, &r);
                let bots_in_dept: Vec<String> = s
                    .bots
                    .iter()
                    .filter(|b| b.department.eq_ignore_ascii_case(dept))
                    .map(|b| b.id.clone())
                    .collect();
                (s.store.clone(), !was_paused, bots_in_dept)
            };
            let _ = store;
            if now_paused {
                for id in &dept_bots {
                    self.harness.stop_bot(id);
                    self.harness.cancel_runs_of(id, "Its department was paused.");
                }
            }
            lock(&self.harness.state).status_toast = Some((
                if now_paused { format!("Department '{dept}' paused.") } else { format!("Department '{dept}' resumed.") },
                false,
            ));
            return;
        }
        if let Some(dept) = action.strip_prefix("rename_dept:") {
            let new_name = val_str(values, "dept_rename_to");
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            match roster::rename_department(&store, &mut s.bots, dept, &new_name) {
                Ok(clean) => {
                    s.screen = Screen::Department { name: clean.clone() };
                    s.status_toast = Some((format!("Renamed department to '{clean}'."), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(dept) = action.strip_prefix("save_dept_inst:") {
            let text = val_str(values, "dept_shared_inst").trim().to_string();
            let dept_bot_ids: Vec<String> = {
                let s = lock(&self.harness.state);
                let mut r = roster::load_roster(&s.store);
                if text.is_empty() {
                    r.department_instructions.remove(dept);
                } else {
                    r.department_instructions.insert(dept.to_string(), text);
                }
                let _ = roster::save_roster(&s.store, &r);
                s.bots.iter().filter(|b| b.department.eq_ignore_ascii_case(dept)).map(|b| b.id.clone()).collect()
            };
            for id in dept_bot_ids {
                self.harness.restart_bot_session(&id);
            }
            lock(&self.harness.state).status_toast = Some(("Saved shared department instructions.".into(), false));
            return;
        }
        if let Some((dept, bot_id)) = action.strip_prefix("toggle_dept_member:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let currently_in = s.bot(bot_id).is_some_and(|b| b.department.eq_ignore_ascii_case(dept));
            let dest = if currently_in { "General" } else { dept };
            if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, dest) {
                s.status_toast = Some((e, true));
                return;
            }
            s.update_bot(bot_id, |b| b.department = dest.to_string());
            return;
        }
        if let Some(dept) = action.strip_prefix("quick_bot_in_dept:") {
            let name = val_str(values, "dept_quick_bot_name");
            if name.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Give the new bot a name.".into(), true));
                return;
            }
            let (store, engine, defaults) = {
                let s = lock(&self.harness.state);
                (s.store.clone(), s.config.default_engine, s.config.new_bot_defaults.clone())
            };
            match roster::create_bot(
                &store,
                NewBotInput {
                    name,
                    title: String::new(),
                    department: dept.to_string(),
                    icon: "person.circle".into(),
                    role: BotRole::Member,
                    engine,
                    soul_md: defaults.instructions_prefix.clone(),
                    cwd: None,
                    skill_ids: defaults.skill_ids.clone(),
                },
            ) {
                Ok(mut bot) => {
                    bot.trust = defaults.trust;
                    let _ = roster::save_bot(&store, &bot);
                    ui.set_value("dept_quick_bot_name", "");
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Added '{}' to {dept}.", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(dept) = action.strip_prefix("delete_dept:") {
            let dept_bot_ids: Vec<String> = lock(&self.harness.state)
                .bots
                .iter()
                .filter(|b| b.department.eq_ignore_ascii_case(dept))
                .map(|b| b.id.clone())
                .collect();
            for id in &dept_bot_ids {
                self.harness.stop_bot(id);
                self.harness.cancel_runs_of(id, "Its department was deleted.");
            }
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            match roster::delete_department(&store, &mut s.bots, dept) {
                Ok(moved) => {
                    s.screen = Screen::Roster;
                    s.status_toast = Some((format!("Deleted '{dept}' ({moved} bot(s) moved to General)."), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if action == "profile_doc_tab" {
            lock(&self.harness.state).profile_doc_tab = val_str(values, "profile_doc_tab");
            return;
        }
        if let Some(sec_id) = action.strip_prefix("profile_toggle_sec:") {
            let mut s = lock(&self.harness.state);
            let was_open = s.profile_open_sections.contains(sec_id);
            if s.profile_solo_mode {
                s.profile_open_sections.clear();
                if !was_open {
                    s.profile_open_sections.insert(sec_id.to_string());
                }
            } else if was_open {
                s.profile_open_sections.remove(sec_id);
            } else {
                s.profile_open_sections.insert(sec_id.to_string());
            }
            return;
        }
        if action == "profile_expand_all" {
            let mut s = lock(&self.harness.state);
            s.profile_solo_mode = false;
            for sec in ["identity", "soul", "skills", "memory", "model", "permissions", "access", "automations", "history", "manage"] {
                s.profile_open_sections.insert(sec.to_string());
            }
            return;
        }
        if action == "profile_collapse_all" {
            lock(&self.harness.state).profile_open_sections.clear();
            return;
        }
        if action == "profile_solo_mode" {
            let mut s = lock(&self.harness.state);
            s.profile_solo_mode = !s.profile_solo_mode;
            if s.profile_solo_mode && s.profile_open_sections.len() > 1 {
                if let Some(keep) = s.profile_open_sections.iter().next().cloned() {
                    s.profile_open_sections.clear();
                    s.profile_open_sections.insert(keep);
                }
            }
            return;
        }
        if action == "profile_search_submit" {
            lock(&self.harness.state).profile_search = val_str(values, "profile_search").trim().to_string();
            return;
        }
        if action == "profile_search_clear" {
            lock(&self.harness.state).profile_search.clear();
            ui.set_value("profile_search", "");
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_chief_scope:") {
            let all = val_str(values, "chief_scope") != "some";
            lock(&self.harness.state).update_bot(bot_id, |b| b.manages_all_departments = all);
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_chief_all_depts:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.manages_all_departments = !b.manages_all_departments);
            return;
        }
        if let Some((bot_id, dept)) = action.strip_prefix("toggle_also_charge:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.also_in_charge_of.iter().any(|d| d.eq_ignore_ascii_case(dept)) {
                    b.also_in_charge_of.retain(|d| !d.eq_ignore_ascii_case(dept));
                } else {
                    b.also_in_charge_of.push(dept.to_string());
                }
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("clear_peer_limits:") {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.allowed_peers = None);
            s.status_toast = Some(("Bot can now consult & delegate to every peer on the roster.".into(), false));
            return;
        }
        if let Some((bot_id, peer_id)) = action.strip_prefix("toggle_allowed_peer:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let all_peers: Vec<String> = s
                .bots
                .iter()
                .filter(|b| !b.archived && b.id != bot_id)
                .map(|b| b.id.clone())
                .collect();
            s.update_bot(bot_id, |b| {
                let mut list = b.allowed_peers.clone().unwrap_or_else(|| all_peers.clone());
                if list.iter().any(|p| p == peer_id) {
                    list.retain(|p| p != peer_id);
                } else {
                    list.push(peer_id.to_string());
                }
                b.allowed_peers = if all_peers.iter().all(|p| list.contains(p)) { None } else { Some(list) };
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_hide_bot:") {
            let mut s = lock(&self.harness.state);
            let mut now_hidden = false;
            s.update_bot(bot_id, |b| {
                b.hidden_from_sidebar = !b.hidden_from_sidebar;
                now_hidden = b.hidden_from_sidebar;
            });
            if now_hidden && (s.active_chat_bot_id() == Some(bot_id) || matches!(&s.screen, Screen::Profile { bot_id: p } if p == bot_id)) {
                s.last_bot_id = None;
                let fallback = s.bots.iter().find(|b| !b.archived && !b.hidden_from_sidebar).map(|b| b.id.clone());
                match fallback {
                    Some(next) => s.open_chat(&next),
                    None => s.screen = Screen::Roster,
                }
            }
            s.status_toast = Some((
                if now_hidden { "Hidden from sidebar (restore anytime via Roster → Show Hidden).".into() } else { "Shown in sidebar.".into() },
                false,
            ));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_pause:") {
            let mut s = lock(&self.harness.state);
            let mut paused = false;
            s.update_bot(bot_id, |b| {
                b.paused = !b.paused;
                paused = b.paused;
            });
            let name = s.bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            s.status_toast = Some((
                if paused { format!("{name} is paused: it takes no new work until resumed.") } else { format!("{name} resumed.") },
                false,
            ));
            drop(s);
            if paused {
                // Everything it's doing stops: its chat's turn and its automations' runs.
                self.harness.stop_bot(bot_id);
                self.harness.cancel_runs_of(bot_id, "Its bot was paused.");
            }
            return;
        }
        if action == "toggle_pause_all" {
            let mut s = lock(&self.harness.state);
            s.config.all_paused = !s.config.all_paused;
            let cfg = s.config.clone();
            let saved = s.store.save_config(&cfg);
            s.status_toast = Some(match saved {
                Err(e) => (e, true),
                Ok(()) if cfg.all_paused => ("Every bot is paused: none takes new work until resumed.".into(), false),
                Ok(()) => ("Every bot resumed.".into(), false),
            });
            let ids: Vec<String> = if cfg.all_paused { s.bots.iter().map(|b| b.id.clone()).collect() } else { Vec::new() };
            drop(s);
            for id in ids {
                self.harness.stop_bot(&id);
                self.harness.cancel_runs_of(&id, "Every bot was paused.");
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("copy_session_id:") {
            let mut s = lock(&self.harness.state);
            match s.bot(bot_id).and_then(|b| b.session_id.clone()) {
                Some(id) => {
                    editor::set_clipboard(&id);
                    s.status_toast = Some(("Copied the conversation ID.".into(), false));
                }
                None => s.status_toast = Some(("This bot has no conversation yet: send it a message first.".into(), true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("archive_bot:") {
            let mut s = lock(&self.harness.state);
            if s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff) {
                s.status_toast = Some(("The Chief of Staff can't be archived: make another bot Chief of Staff first.".into(), true));
                return;
            }
            if s.bots.iter().filter(|b| !b.archived).count() <= 1 {
                s.status_toast = Some(("The last bot can't be archived.".into(), true));
                return;
            }
            s.update_bot(bot_id, |b| {
                b.archived = true;
                b.pinned = false;
            });
            if s.active_chat_bot_id() == Some(bot_id) || s.last_bot_id.as_deref() == Some(bot_id) {
                s.last_bot_id = None;
                match s.primary_bot_id() {
                    Some(next) => s.open_chat(&next),
                    None => s.screen = Screen::Roster,
                }
            }
            s.status_toast = Some(("Archived. Find it under Archived in the roster.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("unarchive_bot:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.archived = false);
            s.open_chat(bot_id);
            return;
        }
        if let Some(bot_id) = action.strip_prefix("new_thread_in_folder:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("thread_cwd:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Choose the New Thread's Working Folder", "multiple": false, "folders": true }));
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("publish_bot:") {
            let store = lock(&self.harness.state).store.clone();
            let Some(bot) = lock(&self.harness.state).bot(bot_id).cloned() else { return };
            match playbook::export_template_folder(&store, &bot.name, std::slice::from_ref(&bot)) {
                Ok(report) => {
                    let mut s = lock(&self.harness.state);
                    s.share_card = Some(crate::state::ShareCard::new(&bot.name, report));
                    s.screen = Screen::PlaybookImport;
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("duplicate_bot:") {
            let store = lock(&self.harness.state).store.clone();
            match roster::duplicate_bot(&store, bot_id) {
                Ok(copy) => {
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Duplicated as '{}'.", copy.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("ask_delete_bot:") {
            let mut s = lock(&self.harness.state);
            s.confirm_delete_bot = Some(bot_id.to_string());
            s.screen = Screen::Profile { bot_id: bot_id.to_string() };
            return;
        }
        if let Some(bot_id) = action.strip_prefix("confirm_delete_bot:") {
            self.harness.cancel_runs_of(bot_id, "Its bot was deleted.");
            self.harness.restart_bot_session(bot_id);
            let store = lock(&self.harness.state).store.clone();
            match roster::delete_bot(&store, bot_id) {
                Ok(()) => {
                    let mut s = lock(&self.harness.state);
                    s.live.remove(bot_id);
                    s.confirm_delete_bot = None;
                    s.reload_from_disk();
                    s.screen = Screen::Roster;
                    s.status_toast = Some(("Bot deleted.".into(), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("reset_bot_rules:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.always_allow_tools.clear();
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            s.status_toast = Some(("Cleared per-bot Always Allow rules.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_bot_all_mcp:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.use_all_mcp_servers = !b.use_all_mcp_servers);
            return;
        }
        if let Some((bot_id, srv_id)) = action.strip_prefix("toggle_bot_mcp:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.mcp_server_ids.iter().any(|x| x == srv_id) {
                    b.mcp_server_ids.retain(|x| x != srv_id);
                } else {
                    b.mcp_server_ids.push(srv_id.to_string());
                }
            });
            return;
        }
        if let Some(srv_id) = action.strip_prefix("toggle_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                if !srv.enabled && !srv.missing_secrets.is_empty() {
                    lock(&self.harness.state).status_toast = Some(("Enter the missing key values first.".into(), true));
                    return;
                }
                srv.enabled = !srv.enabled;
                srv.revision += 1;
                let _ = store::mcp_servers::save_servers(&store, &list);
            }
            lock(&self.harness.state).reload_from_disk();
            return;
        }
        if let Some(srv_id) = action.strip_prefix("test_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                let toast = match harness::mcp_external::probe_server(srv) {
                    Ok(cnt) => {
                        srv.enabled = true;
                        srv.last_test_ok = Some(true);
                        srv.last_tool_count = cnt;
                        srv.last_error = None;
                        srv.revision += 1;
                        (format!("Connected {}: {cnt} tools.", srv.name), false)
                    }
                    Err(e) => {
                        srv.enabled = false;
                        srv.last_test_ok = Some(false);
                        srv.last_error = Some(e.clone());
                        (format!("{}: {e}", srv.name), true)
                    }
                };
                let _ = store::mcp_servers::save_servers(&store, &list);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
            }
            return;
        }
        if let Some(srv_id) = action.strip_prefix("save_mcp_secrets:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(srv) = list.iter_mut().find(|x| x.id == srv_id) {
                for k in srv.env_keys.clone() {
                    let field = format!("mcp_sec_{srv_id}_env_{k}");
                    let val = val_str(values, &field);
                    if !val.trim().is_empty() && store::mcp_servers::set_secret(srv_id, "env", &k, &val).is_ok() {
                        srv.missing_secrets.retain(|m| m != &k);
                        ui.set_value(&field, "");
                    }
                }
                for k in srv.header_keys.clone() {
                    let field = format!("mcp_sec_{srv_id}_hdr_{k}");
                    let val = val_str(values, &field);
                    if !val.trim().is_empty() && store::mcp_servers::set_secret(srv_id, "hdr", &k, &val).is_ok() {
                        srv.missing_secrets.retain(|m| m != &k);
                        ui.set_value(&field, "");
                    }
                }
                let toast = if srv.missing_secrets.is_empty() {
                    match harness::mcp_external::probe_server(srv) {
                        Ok(cnt) => {
                            srv.enabled = true;
                            srv.last_test_ok = Some(true);
                            srv.last_tool_count = cnt;
                            srv.last_error = None;
                            srv.revision += 1;
                            (format!("Connected {}: {cnt} tools.", srv.name), false)
                        }
                        Err(e) => {
                            srv.enabled = false;
                            srv.last_test_ok = Some(false);
                            srv.last_error = Some(e.clone());
                            (format!("Saved keys, but test failed: {e}"), true)
                        }
                    }
                } else {
                    (format!("Still missing: {}", srv.missing_secrets.join(", ")), true)
                };
                let _ = store::mcp_servers::save_servers(&store, &list);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
            }
            return;
        }
        if let Some(srv_id) = action.strip_prefix("delete_mcp_server:") {
            let store = lock(&self.harness.state).store.clone();
            let mut list = store::mcp_servers::load_servers(&store);
            if let Some(i) = list.iter().position(|x| x.id == srv_id) {
                let removed = list.remove(i);
                store::mcp_servers::delete_server_secrets(&removed);
                let _ = store::mcp_servers::save_servers(&store, &list);
            }
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.status_toast = Some(("MCP server removed.".into(), false));
            return;
        }
        if let Some(rest) = action.strip_prefix("toggle_bot_skill:") {
            if let Some((bot_id, skill_id)) = rest.split_once(':') {
                let checked = val_bool(values, &format!("skill_assign_{skill_id}"));
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                if let Some(bot) = s.bot_mut(bot_id) {
                    if checked {
                        if !bot.skill_ids.iter().any(|id| id == skill_id) {
                            bot.skill_ids.push(skill_id.to_string());
                        }
                    } else {
                        bot.skill_ids.retain(|id| id != skill_id);
                    }
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                }
            }
            return;
        }
        if let Some((bot_id, at)) = action.strip_prefix("restore_profile_version:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            let done = at.parse::<u64>().map_err(|e| e.to_string()).and_then(|at| store::profile_versions::restore(&store, bot_id, at));
            match done {
                Ok(bot) => {
                    self.harness.restart_bot_session(bot_id);
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Restored {}'s earlier profile (applies on the next turn).", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("save_soul:") {
            let text = val_str(values, "profile_soul_edit");
            let store = lock(&self.harness.state).store.clone();
            store::profile_versions::note(&store, bot_id, "Earlier");
            match roster::write_soul(&store, bot_id, &text) {
                Ok(()) => {
                    store::profile_versions::note(&store, bot_id, "You");
                    self.harness.restart_bot_session(bot_id);
                    lock(&self.harness.state).status_toast = Some(("Saved SOUL.md (applies on next turn).".into(), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("save_memory:") {
            let text = val_str(values, "profile_memory_edit");
            let (store, base_snap) = {
                let s = lock(&self.harness.state);
                let snap = s
                    .profile_memory_snapshot
                    .as_ref()
                    .filter(|(id, _)| id == bot_id)
                    .map(|(_, content)| content.clone());
                (s.store.clone(), snap)
            };
            let (to_save, preserved) = if let Some(base) = base_snap {
                let current = roster::read_memory(&store, bot_id);
                harness::memory_upkeep::merge_concurrent_memory_edit(&base, &current, &text)
            } else {
                (text, 0)
            };
            let ymd = harness::memory_upkeep::today_ymd(store::now_secs());
            match harness::memory_upkeep::update_memory_bounded(&store, bot_id, &to_save, &ymd) {
                Ok(rep) => {
                    let mut extras = Vec::new();
                    if preserved > 0 {
                        extras.push(format!("{preserved} concurrent bot line(s) preserved"));
                    }
                    if rep.redacted_secrets > 0 {
                        extras.push(format!("{} secret(s) redacted", rep.redacted_secrets));
                    }
                    if rep.archived_lines > 0 {
                        extras.push(format!("{} older bullet(s) archived", rep.archived_lines));
                    }
                    let msg = if extras.is_empty() {
                        "Saved MEMORY.md.".into()
                    } else {
                        format!("Saved MEMORY.md ({}).", extras.join(", "))
                    };
                    let fresh = roster::read_memory(&store, bot_id);
                    let mut s = lock(&self.harness.state);
                    s.profile_memory_snapshot = Some((bot_id.to_string(), fresh));
                    s.status_toast = Some((msg, false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("dream_memory:") {
            let store = lock(&self.harness.state).store.clone();
            let ymd = harness::memory_upkeep::today_ymd(store::now_secs());
            match harness::memory_upkeep::dream_upkeep(&store, bot_id, &ymd) {
                Ok((dedup, exp)) => {
                    lock(&self.harness.state).status_toast = Some((
                        format!("Dream upkeep finished: {dedup} duplicate(s) removed, {exp} expired bullet(s) archived."),
                        false,
                    ));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("open_page:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let page = s.live.get(bot_id).and_then(|l| l.transcript.iter().find(|e| e.id == entry_id)).and_then(|e| match &e.card {
                Some(store::transcript::InteractiveCard::Html { title, body }) => Some((title.clone(), body.clone())),
                _ => None,
            });
            let Some((title, body)) = page else { return };
            let path = s.store.bot_dir(bot_id).join("pages").join(format!("{}.html", store::sanitize_slug(entry_id)));
            match store::atomic_write(&path, body.as_bytes()) {
                Ok(()) => {
                    korupsi_plugin_sdk::sys::open_path(&path);
                    s.live.entry(bot_id.to_string()).or_default().open_page = Some((entry_id.to_string(), title));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("close_page:") {
            if let Some(l) = lock(&self.harness.state).live.get_mut(bot_id) {
                l.open_page = None;
            }
            return;
        }
        if let Some(room_id) = action.strip_prefix("save_room_bulletin:") {
            let text = val_str(values, &format!("room_bulletin_{room_id}"));
            let store = lock(&self.harness.state).store.clone();
            let done = store::rooms::set_bulletin(&store, room_id, &text, "You");
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            if let Err(e) = done {
                s.status_toast = Some((e, true));
            }
            return;
        }
        if let Some(room_id) = action.strip_prefix("open_room:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.creating_room = false;
            s.screen = Screen::Rooms { room_id: Some(room_id.to_string()) };
            return;
        }
        if let Some(room_id) = action.strip_prefix("delete_room:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = store::rooms::delete_room(&store, room_id);
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            let first = s.rooms.first().map(|r| r.id.clone());
            s.creating_room = first.is_none();
            s.screen = Screen::Rooms { room_id: first };
            s.status_toast = Some(("Group deleted.".into(), false));
            return;
        }
        if let Some((room_id, mode_id)) = action.strip_prefix("set_room_mode:").and_then(|r| r.split_once(':')) {
            if let Some(mode) = store::rooms::RoomRoutingMode::from_id(mode_id) {
                let store = lock(&self.harness.state).store.clone();
                if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                    room.routing_mode = mode;
                    let _ = store::rooms::save_room(&store, &room);
                }
                lock(&self.harness.state).reload_from_disk();
            }
            return;
        }
        if let Some(room_id) = action.strip_prefix("new_room_thread:") {
            let store = lock(&self.harness.state).store.clone();
            if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                let _ = store::rooms::new_room_thread(&store, &mut room, "New Topic");
            }
            lock(&self.harness.state).reload_from_disk();
            return;
        }
        if let Some((room_id, tid)) = action.strip_prefix("open_room_thread:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                room.open_thread_id = tid.to_string();
                let _ = store::rooms::save_room(&store, &room);
            }
            lock(&self.harness.state).reload_from_disk();
            return;
        }
        if let Some((room_id, cmd_text)) = action.strip_prefix("room_cmd:").and_then(|r| r.split_once(':')) {
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            let cmd = cmd_text.to_string();
            std::thread::spawn(move || {
                let _ = harness.post_room_message(&rid, "You", &cmd);
            });
            return;
        }
        if let Some(room_id) = action.strip_prefix("send_room_chat:") {
            let text = val_str(values, "room_chat_input");
            ui.set_value("room_chat_input", "");
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.post_room_message(&rid, "You", &text);
            });
            return;
        }
        if let Some(room_id) = action.strip_prefix("start_room_goal:") {
            let goal = val_str(values, "room_goal_text");
            let done_when = val_str(values, "room_goal_done");
            let rounds = val_str(values, "room_goal_rounds").parse::<u32>().unwrap_or(4);
            if goal.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter a goal description first.".into(), true));
                return;
            }
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            std::thread::spawn(move || {
                if let Err(e) = harness.run_room_goal(&rid, &goal, &done_when, rounds) {
                    lock(&harness.state).status_toast = Some((e, true));
                    harness.render_now();
                }
            });
            lock(&self.harness.state).status_toast = Some(("Started Goal Run in background…".into(), false));
            return;
        }
        // ── Profile: Usage, Library, Visibility, Voice & Alerts (view/profile_more.rs) ──
        if let Some(bot_id) = action.strip_prefix("save_bot_caps:") {
            use crate::view::profile_more::parse_cap;
            let mut s = lock(&self.harness.state);
            match (parse_cap(&val_str(values, "bot_cap_daily")), parse_cap(&val_str(values, "bot_cap_monthly"))) {
                (Ok(daily), Ok(monthly)) => {
                    s.update_bot(bot_id, |b| {
                        b.usage_caps.daily_usd = daily;
                        b.usage_caps.monthly_usd = monthly;
                    });
                    s.status_toast = Some(("Spending caps saved.".into(), false));
                }
                (Err(e), _) | (_, Err(e)) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if action == "library_search_submit" {
            lock(&self.harness.state).library_search = val_str(values, "library_search").trim().to_string();
            return;
        }
        if action == "skill_filter_submit" {
            lock(&self.harness.state).skill_filter = val_str(values, "skill_filter").trim().to_string();
            return;
        }
        if action == "skill_filter_clear" {
            lock(&self.harness.state).skill_filter.clear();
            ui.set_value("skill_filter", "");
            return;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_bot_cwd:") {
            let dir = std::path::PathBuf::from(lock(&self.harness.state).bot_cwd(bot_id));
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return;
        }
        for (prefix, what) in [("open_library_file:", 0), ("reveal_library_file:", 1), ("trash_library_file:", 2)] {
            let Some((bot_id, path)) = action.strip_prefix(prefix).and_then(|r| r.split_once(':')) else { continue };
            let mut s = lock(&self.harness.state);
            // Only the bot's own files, whatever the action says.
            let Some(file) = crate::view::profile_more::library_target(&s, bot_id, path) else {
                s.status_toast = Some(("That file is no longer in this bot's library.".into(), true));
                return;
            };
            match what {
                0 => {
                    drop(s);
                    open_external_text(&file);
                    ui.skip_render();
                }
                1 => {
                    drop(s);
                    korupsi_plugin_sdk::sys::reveal(&file);
                    ui.skip_render();
                }
                _ => {
                    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    s.status_toast = Some(match korupsi_plugin_sdk::sys::move_to_trash(&file) {
                        Ok(()) => (format!("Moved {name} to the Trash."), false),
                        Err(e) => (format!("Couldn't move {name} to the Trash: {e}"), true),
                    });
                }
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_sidebar_visible:") {
            let mut s = lock(&self.harness.state);
            let mut hidden = false;
            s.update_bot(bot_id, |b| {
                b.hidden_from_sidebar = !b.hidden_from_sidebar;
                hidden = b.hidden_from_sidebar;
            });
            s.status_toast = Some((if hidden { "Hidden from the sidebar. Roster → Show Hidden brings it back." } else { "Shown in the sidebar." }.into(), false));
            return;
        }
        if let Some((bot_id, peer_id)) = action.strip_prefix("toggle_reachable:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let peers: Vec<String> = s.bots.iter().filter(|b| !b.archived && b.id != bot_id).map(|b| b.id.clone()).collect();
            s.update_bot(bot_id, |b| {
                let mut list = b.reachable_by.clone().unwrap_or_else(|| peers.clone());
                if list.iter().any(|p| p == peer_id) {
                    list.retain(|p| p != peer_id);
                } else {
                    list.push(peer_id.to_string());
                }
                b.reachable_by = if peers.iter().all(|p| list.contains(p)) { None } else { Some(list) };
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("clear_reach_limits:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.reachable_by = None);
            s.status_toast = Some(("Every bot may reach it again.".into(), false));
            return;
        }
        if let Some((bot_id, field)) = action.strip_prefix("set_bot_alert:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).update_bot(bot_id, |b| match field {
                "needs_you" => b.alerts.needs_you = !b.alerts.needs_you,
                "reports" => b.alerts.reports = !b.alerts.reports,
                "failures" => b.alerts.failures = !b.alerts.failures,
                "done" => b.alerts.done = !b.alerts.done,
                "auto_speak" => b.auto_speak = !b.auto_speak,
                _ => {}
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_bot_voice:") {
            let voice = val_str(values, "profile_voice");
            lock(&self.harness.state).update_bot(bot_id, |b| b.voice = (!voice.is_empty() && voice != "default").then_some(voice.clone()));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("test_bot_voice:") {
            let (name, voice) = {
                let s = lock(&self.harness.state);
                let b = s.bot(bot_id);
                (b.map(|b| b.name.clone()).unwrap_or_default(), b.and_then(|b| b.voice.clone()))
            };
            if let Err(e) = self.harness.read_aloud(&format!("Hi, I'm {name}. This is how my replies sound."), voice.as_deref()) {
                lock(&self.harness.state).status_toast = Some((e, true));
            }
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_bot_dir:") {
            let dir = lock(&self.harness.state).store.bot_dir(bot_id);
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return;
        }
        if let Some(path) = action.strip_prefix("open_workspace_file:") {
            editor::request_with("editor/openFile", json!({ "path": path }), |_| {});
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("clear_memory:") {
            let store = lock(&self.harness.state).store.clone();
            let name = lock(&self.harness.state).bot(bot_id).map(|b| b.name.clone()).unwrap_or_else(|| bot_id.to_string());
            let _ = roster::write_memory(&store, bot_id, &format!("# {name} — Memory\n\n"));
            lock(&self.harness.state).status_toast = Some(("MEMORY.md cleared.".into(), false));
            return;
        }
        if let Some(bot_id) = action.strip_prefix("open_soul_file:") {
            let path = roster::soul_path(&lock(&self.harness.state).store, bot_id);
            open_external_text(&path);
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("open_memory_file:") {
            let path = roster::memory_path(&lock(&self.harness.state).store, bot_id);
            open_external_text(&path);
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("attach_image:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("image:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Attach Images", "multiple": true, "images": true }));
            ui.skip_render();
            return;
        }
        if let Some(bot_id) = action.strip_prefix("choose_bot_cwd:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("cwd:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Working Folder", "multiple": false }));
            ui.skip_render();
            return;
        }
        // Automations: run one now, in a conversation of its own.
        if let Some(days_s) = action.strip_prefix("set_auto_window:") {
            if let Ok(d) = days_s.parse::<u8>() {
                lock(&self.harness.state).automations_window_days = match d {
                    1 => 1,
                    3 => 3,
                    _ => 7,
                };
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("set_auto_bot:") {
            lock(&self.harness.state).automations_bot_filter = (!bot_id.trim().is_empty()).then(|| bot_id.trim().to_string());
            return;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("run_routine:").and_then(|r| r.split_once(':')) {
            let toast = match self.harness.run_now(bot_id, routine_id, RunTrigger::Manual) {
                Ok(_) => ("Started. Its result will appear in the bot's chat when it's done.".to_string(), false),
                Err(e) => (e, true),
            };
            lock(&self.harness.state).status_toast = Some(toast);
            return;
        }
        if let Some(bot_id) = action.strip_prefix("new_routine:") {
            let mut s = lock(&self.harness.state);
            for (id, value) in view::automations::editor_values(None, store::now_secs()) {
                ui.set_value(&id, value);
            }
            s.routine_form_when = "days".into();
            s.screen = Screen::EditRoutine { bot_id: bot_id.to_string(), routine_id: None };
            return;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("edit_routine:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let list = s.routines_for(bot_id);
            let Some(routine) = list.iter().find(|r| r.id == routine_id) else { return };
            let values = view::automations::editor_values(Some(routine), store::now_secs());
            if let Some((_, kind)) = values.iter().find(|(id, _)| id == "rt_when") {
                s.routine_form_when = kind.as_str().unwrap_or("days").to_string();
            }
            for (id, value) in values {
                ui.set_value(&id, value);
            }
            s.screen = Screen::EditRoutine { bot_id: bot_id.to_string(), routine_id: Some(routine_id.to_string()) };
            return;
        }
        if let Some(rest) = action.strip_prefix("save_routine:") {
            let (bot_id, routine_id) = match rest.split_once(':') {
                Some((b, r)) => (b, Some(r)),
                None => (rest, None),
            };
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let now = store::now_secs();
            let mut list = routines::load_routines(&store, bot_id);
            let base = match routine_id {
                Some(id) => list.iter().find(|r| r.id == id).cloned(),
                None => Some(RoutineSpec { enabled: true, created_secs: now, ..RoutineSpec::default() }),
            };
            let Some(base) = base else { return };
            match routine_from_form(values, base, now) {
                Ok(mut routine) => {
                    if routine.id.is_empty() {
                        routine.id = routines::new_routine_id(&list, &routine.name);
                    }
                    let is_webhook = val_str(values, "rt_when") == "webhook";
                    let mut created_secret = None;
                    if is_webhook {
                        if routine.webhook_id.is_none() {
                            let (hid, sec, verifier) = ingress::webhooks::generate_credentials();
                            routine.webhook_id = Some(hid);
                            routine.webhook_secret_hash = Some(verifier);
                            created_secret = Some(sec);
                        }
                        routine.when = None;
                        routine.reschedule(now);
                    } else {
                        routine.webhook_id = None;
                        routine.webhook_secret_hash = None;
                    }
                    let next = routine.next_run_secs.map(|at| routines::format_when(at, now));
                    let message = match next {
                        Some(next) => format!("Saved “{}”: {} · next run {next}.", routine.name, routine.schedule),
                        None => format!("Saved “{}”: {}.", routine.name, routine.schedule),
                    };
                    let saved_hook_id = routine.webhook_id.clone();
                    match list.iter().position(|r| r.id == routine.id) {
                        Some(i) => list[i] = routine,
                        None => list.push(routine),
                    }
                    s.status_toast = Some(match routines::save_routines(&store, bot_id, &list) {
                        Ok(()) => {
                            s.screen = Screen::Automations;
                            (message, false)
                        }
                        Err(e) => (e, true),
                    });
                    drop(s);
                    if let (Some(hid), Some(sec)) = (saved_hook_id, created_secret) {
                        let port = self.harness.ensure_webhook_server().unwrap_or_else(|| self.harness.webhook_port());
                        lock(&self.harness.state).last_webhook_secret_banner =
                            Some(ingress::webhooks::format_secret_banner(port, &hid, &sec));
                    }
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("rotate_webhook:").and_then(|r| r.split_once(':')) {
            let port = self.harness.ensure_webhook_server().unwrap_or_else(|| self.harness.webhook_port());
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let mut list = routines::load_routines(&store, bot_id);
            if let Some(r) = list.iter_mut().find(|r| r.id == routine_id) {
                let (hid, sec, verifier) = ingress::webhooks::generate_credentials();
                r.webhook_id = Some(hid.clone());
                r.webhook_secret_hash = Some(verifier);
                r.revision += 1;
                r.updated_secs = store::now_secs();
                r.reschedule(r.updated_secs);
                if let Err(e) = routines::save_routines(&store, bot_id, &list) {
                    s.status_toast = Some((e, true));
                } else {
                    s.last_webhook_secret_banner = Some(ingress::webhooks::format_secret_banner(port, &hid, &sec));
                    s.screen = Screen::Automations;
                    s.status_toast = Some(("Rotated webhook address and secret (copy the new secret once).".into(), false));
                }
            }
            return;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("toggle_routine:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let now = store::now_secs();
            let mut list = routines::load_routines(&store, bot_id);
            let Some(r) = list.iter_mut().find(|r| r.id == routine_id) else { return };
            if !r.enabled && r.is_done(now) {
                s.status_toast = Some(("That time is already past. Edit the automation and choose a later one.".into(), true));
                return;
            }
            r.enabled = !r.enabled;
            r.revision += 1;
            r.updated_secs = now;
            r.reschedule(now);
            let message = match (r.enabled, r.next_run_secs) {
                (true, Some(next)) => format!("“{}” is on: next run {}.", r.name, routines::format_when(next, now)),
                (true, None) => format!("“{}” is on.", r.name),
                (false, _) => format!("“{}” is paused.", r.name),
            };
            s.status_toast = Some(match routines::save_routines(&store, bot_id, &list) {
                Ok(()) => (message, false),
                Err(e) => (e, true),
            });
            return;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("ask_delete_routine:").and_then(|r| r.split_once(':')) {
            let name = lock(&self.harness.state).routines_for(bot_id).into_iter().find(|r| r.id == routine_id).map(|r| r.name).unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            let (bot_id, routine_id) = (bot_id.to_string(), routine_id.to_string());
            editor::confirm(
                &format!("Delete the automation “{name}”?"),
                "It stops running, and its run log goes with it. The bot's chats keep what it already posted.",
                &["Delete", "Cancel"],
                move |choice| {
                    if choice.as_deref() != Some("Delete") {
                        return;
                    }
                    // A run of it that's working stops first.
                    let working: Vec<String> = lock(&harness.state).run_lanes.iter().filter(|(_, l)| l.routine_id == routine_id).map(|(k, _)| k.clone()).collect();
                    for key in working {
                        harness.end_run(&key, RunEnd::Cancelled("Its automation was deleted.".into()));
                    }
                    let mut s = lock(&harness.state);
                    let store = s.store.clone();
                    let mut list = routines::load_routines(&store, &bot_id);
                    list.retain(|r| r.id != routine_id);
                    let mut runs = routines::load_runs(&store, &bot_id);
                    for run in runs.iter().filter(|r| r.routine_id == routine_id) {
                        let _ = std::fs::remove_file(routines::run_transcript_path(&store, &bot_id, &run.id));
                    }
                    runs.retain(|r| r.routine_id != routine_id);
                    let saved = routines::save_routines(&store, &bot_id, &list).and_then(|()| routines::save_runs(&store, &bot_id, &mut runs));
                    s.status_toast = Some(match saved {
                        Ok(()) => (format!("Deleted “{name}”."), false),
                        Err(e) => (e, true),
                    });
                    if matches!(s.screen, Screen::EditRoutine { .. }) {
                        s.screen = Screen::Automations;
                    }
                    drop(s);
                    harness.request_render();
                },
            );
            ui.skip_render();
            return;
        }
        if let Some((bot_id, run_id)) = action.strip_prefix("open_run:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.status_toast = None;
            s.screen = Screen::Run { bot_id: bot_id.to_string(), run_id: run_id.to_string() };
            // Opening a run that went wrong is seeing it.
            let store = s.store.clone();
            let mut runs = routines::load_runs(&store, bot_id);
            if let Some(run) = runs.iter_mut().find(|r| r.id == run_id && r.is_problem()) {
                run.seen = true;
                let _ = routines::save_runs(&store, bot_id, &mut runs);
                s.automation_problems = s.automation_problems.saturating_sub(1);
            }
            return;
        }
        if let Some((bot_id, run_id)) = action.strip_prefix("stop_run:").and_then(|r| r.split_once(':')) {
            let key = run_lane_key(run_id);
            if lock(&self.harness.state).run_lanes.contains_key(&key) {
                self.harness.end_run(&key, RunEnd::Cancelled("Stopped by you.".into()));
            } else {
                // Not started yet: it won't.
                let store = lock(&self.harness.state).store.clone();
                let mut runs = routines::load_runs(&store, bot_id);
                if let Some(run) = runs.iter_mut().find(|r| r.id == run_id && r.status == RunStatus::Queued) {
                    run.status = RunStatus::Cancelled;
                    run.error = Some("Stopped by you.".into());
                    run.finished_secs = Some(store::now_secs());
                    run.seen = true;
                    let _ = routines::save_runs(&store, bot_id, &mut runs);
                }
            }
            return;
        }
        if let Some((bot_id, change_id)) = action.strip_prefix("undo_change:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            if change_id.starts_with("chg-") {
                match store::changes::undo_change(&store, bot_id, change_id) {
                    Ok((line, restart_target)) => {
                        for id in std::iter::once(bot_id).chain(restart_target.as_deref()) {
                            store::profile_versions::note(&store, id, "Undo");
                        }
                        if let Some(target_id) = restart_target {
                            self.harness.restart_bot_session(&target_id);
                        }
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        mark_change_undone(&mut s, bot_id, change_id);
                        s.status_toast = Some((line, false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
            } else {
                let mut s = lock(&self.harness.state);
                match routines::undo_change(&store, bot_id, change_id, store::now_secs()) {
                    Ok(line) => {
                        mark_change_undone(&mut s, bot_id, change_id);
                        s.status_toast = Some((line, false));
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
            }
            return;
        }
        if let Some(dept) = action.strip_prefix("export_dept:") {
            let store = lock(&self.harness.state).store.clone();
            let matching: Vec<_> = lock(&self.harness.state)
                .bots
                .iter()
                .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(dept))
                .cloned()
                .collect();
            match playbook::export_template_folder(&store, dept, &matching) {
                Ok(report) => {
                    let mut s = lock(&self.harness.state);
                    s.share_card = Some(crate::state::ShareCard::new(dept, report));
                    s.screen = Screen::PlaybookImport;
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }

        // ── Skill actions ────────────────────────────────────────────────
        if let Some(draft_id) = action.strip_prefix("approve_skill_draft:") {
            let store = lock(&self.harness.state).store.clone();
            match skills::approve_draft(&store, draft_id) {
                Ok(s) => {
                    let mut st = lock(&self.harness.state);
                    st.reload_from_disk();
                    st.status_toast = Some((format!("Approved skill '/{}' to library.", s.slash_name()), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(draft_id) = action.strip_prefix("discard_skill_draft:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = skills::discard_draft(&store, draft_id);
            let mut st = lock(&self.harness.state);
            st.reload_from_disk();
            st.status_toast = Some(("Draft skill discarded.".into(), false));
            return;
        }
        if let Some(draft_id) = action.strip_prefix("open_skill_draft_file:") {
            let path = lock(&self.harness.state).store.skills_review_dir().join(draft_id).join("SKILL.md");
            open_external_text(&path);
            ui.skip_render();
            return;
        }
        if let Some(skill_id) = action.strip_prefix("edit_skill:") {
            lock(&self.harness.state).editing_skill_id = Some(skill_id.to_string());
            return;
        }
        if let Some(skill_id) = action.strip_prefix("save_skill_edit:") {
            let desc = val_str(values, "edit_skill_desc");
            let body = val_str(values, "edit_skill_body");
            let (store, name) = {
                let s = lock(&self.harness.state);
                let name = s.skills.iter().find(|k| k.id == skill_id).map(|k| k.name.clone()).unwrap_or_else(|| skill_id.to_string());
                (s.store.clone(), name)
            };
            match skills::save_skill(&store, &name, &desc, &body) {
                Ok(_) => {
                    let mut st = lock(&self.harness.state);
                    st.editing_skill_id = None;
                    st.reload_from_disk();
                    st.status_toast = Some((format!("Updated skill '{name}'."), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(skill_id) = action.strip_prefix("open_skill_file:") {
            let path = lock(&self.harness.state).store.skills_library_dir().join(skill_id).join("SKILL.md");
            open_external_text(&path);
            ui.skip_render();
            return;
        }
        if let Some(skill_id) = action.strip_prefix("toggle_skill_enabled:") {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            meta.enabled = !meta.enabled;
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            let mut st = lock(&self.harness.state);
            st.reload_from_disk();
            st.status_toast = Some((
                if meta.enabled { format!("Switched on skill '/{skill_id}'.") } else { format!("Switched off skill '/{skill_id}'.") },
                false,
            ));
            return;
        }
        if let Some(skill_id) = action.strip_prefix("toggle_skill_all:") {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            meta.assign_all = !meta.assign_all;
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            lock(&self.harness.state).reload_from_disk();
            return;
        }
        if let Some((skill_id, dept)) = action.strip_prefix("toggle_skill_dept:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            let mut meta = skills::load_skill_meta(&store, skill_id);
            if meta.departments.iter().any(|d| d.eq_ignore_ascii_case(dept)) {
                meta.departments.retain(|d| !d.eq_ignore_ascii_case(dept));
            } else {
                meta.departments.push(dept.to_string());
            }
            let _ = skills::save_skill_meta(&store, skill_id, &meta);
            lock(&self.harness.state).reload_from_disk();
            return;
        }
        if let Some(skill_id) = action.strip_prefix("delete_skill:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = skills::delete_skill(&store, skill_id);
            let mut st = lock(&self.harness.state);
            if st.editing_skill_id.as_deref() == Some(skill_id) {
                st.editing_skill_id = None;
            }
            st.reload_from_disk();
            st.status_toast = Some(("Skill deleted.".into(), false));
            return;
        }

        // ── AskUserQuestion & Permission Broker inline cards ─────────────
        if let Some(rest) = action.strip_prefix("answer_ask:") {
            let mut parts = rest.split(':');
            if let (Some(apr_id), Some(qi_s), Some(oi_s)) = (parts.next(), parts.next(), parts.next()) {
                if let (Ok(qi), Ok(oi)) = (qi_s.parse::<usize>(), oi_s.parse::<usize>()) {
                    let pair = {
                        let s = lock(&self.harness.state);
                        s.pending_approvals.iter().find(|a| a.id == apr_id).and_then(|a| {
                            let q = a.questions.get(qi)?;
                            let (opt_label, _) = q.options.get(oi)?;
                            Some((q.question.clone(), opt_label.clone()))
                        })
                    };
                    if let Some((question, answer)) = pair {
                        self.harness.answer_ask_question(apr_id, &[(question, answer)]);
                    }
                }
            }
            return;
        }
        if let Some(apr_id) = action.strip_prefix("answer_ask_custom:") {
            let custom = val_str(values, &format!("ask_custom_{apr_id}")).trim().to_string();
            if custom.is_empty() {
                return;
            }
            let question = {
                let s = lock(&self.harness.state);
                s.pending_approvals
                    .iter()
                    .find(|a| a.id == apr_id)
                    .and_then(|a| a.questions.first().map(|q| q.question.clone()))
                    .unwrap_or_else(|| "Answer".into())
            };
            self.harness.answer_ask_question(apr_id, &[(question, custom)]);
            return;
        }

        // ── Inbox, Vault & Bot API (Insights screen) ─────────────────────
        if let Some(tab) = action.strip_prefix("set_inbox_tab:") {
            lock(&self.harness.state).inbox_tab = tab.to_string();
            return;
        }
        if let Some(req_id) = action.strip_prefix("fulfill_credential:") {
            let value = val_str(values, &format!("cred_val_{req_id}"));
            let mut s = lock(&self.harness.state);
            let Some(req) = s.credential_requests.iter().find(|c| c.id == req_id && !c.fulfilled).cloned() else { return };
            if value.trim().is_empty() {
                s.status_toast = Some(("Paste the secret value first.".into(), true));
                return;
            }
            let store = s.store.clone();
            match crate::store::vault::store_secret(&store, &req.bot_id, &req.secret_name, value.trim()) {
                Ok(()) => {
                    if let Some(c) = s.credential_requests.iter_mut().find(|c| c.id == req_id) {
                        c.fulfilled = true;
                    }
                    s.push_notice(
                        &req.bot_id,
                        format!("🔑 `{}` saved to the vault. Use `vault_handle` to read it.", req.secret_name),
                        false,
                    );
                    crate::view::insights::append_activity(&store, &req.bot_id, "credential", &format!("Stored `{}` in the vault", req.secret_name));
                    s.status_toast = Some((format!("Saved `{}` encrypted.", req.secret_name), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return;
        }
        if let Some(bot_id) = action.strip_prefix("store_vault_secret:") {
            let name = val_str(values, "vault_new_name");
            let value = val_str(values, "vault_new_val");
            let mut s = lock(&self.harness.state);
            if name.trim().is_empty() || value.trim().is_empty() {
                s.status_toast = Some(("Enter both a secret name and its value.".into(), true));
                return;
            }
            let store = s.store.clone();
            s.status_toast = Some(match crate::store::vault::store_secret(&store, bot_id, name.trim(), value.trim()) {
                Ok(()) => {
                    crate::view::insights::append_activity(&store, bot_id, "credential", &format!("Stored `{}` in the vault", name.trim()));
                    (format!("Saved `{}` encrypted.", name.trim()), false)
                }
                Err(e) => (e, true),
            });
            return;
        }
        if let Some((bot_id, name)) = action.strip_prefix("delete_vault_secret:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            s.status_toast = Some(match crate::store::vault::delete_secret(&store, bot_id, name) {
                Ok(true) => {
                    crate::view::insights::append_activity(&store, bot_id, "credential", &format!("Removed `{name}` from the vault"));
                    (format!("Removed `{name}`."), false)
                }
                Ok(false) => (format!("`{name}` wasn't in the vault."), true),
                Err(e) => (e, true),
            });
            return;
        }
        if let Some(bot_id) = action.strip_prefix("copy_bot_api_key:") {
            let key = crate::ingress::bot_api::get_or_create_bot_api_key(bot_id);
            editor::set_clipboard(&key);
            lock(&self.harness.state).status_toast = Some(("Bot API key copied.".into(), false));
            return;
        }

        // ── Permission Broker inline cards ───────────────────────────────
        if let Some(apr_id) = action.strip_prefix("approve_allow:") {
            self.harness.resolve_approval(apr_id, true, false);
            return;
        }
        if let Some(apr_id) = action.strip_prefix("approve_always:") {
            self.harness.resolve_approval(apr_id, true, true);
            return;
        }
        if let Some(apr_id) = action.strip_prefix("approve_deny:") {
            self.harness.resolve_approval(apr_id, false, false);
            return;
        }
        if let Some(apr_id) = action.strip_prefix("approve_diff:") {
            let diff_req = {
                let s = lock(&self.harness.state);
                s.pending_approvals.iter().find(|a| a.id == apr_id).and_then(|a| {
                    let hint = a.diff_hint.as_ref()?;
                    let ws = s.bot_cwd(&a.bot_id);
                    let proposed = broker::compute_proposed_content(hint, Some(&ws))?;
                    Some((hint.path.clone(), proposed, a.summary.clone()))
                })
            };
            if let Some((path, proposed, title)) = diff_req {
                editor::request_tagged(
                    &format!("diff:{apr_id}"),
                    "editor/showDiff",
                    json!({ "path": path, "proposed": proposed, "title": title, "apply": false }),
                );
                ui.skip_render();
            } else {
                lock(&self.harness.state).status_toast = Some(("Diff preview unavailable for this edit.".into(), true));
            }
        }
    }

    fn handle_editor_reply(&mut self, tag: &str, reply: editor::Reply, ui: &mut Ui) {
        if tag == "choose_file" {
            let purpose = lock(&self.harness.state).pending_file_picker.take();
            let paths: Vec<String> = match reply {
                Ok(v) => v["paths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|p| p.as_str().map(str::to_string))
                    .collect(),
                Err(_) => Vec::new(),
            };
            let Some(first) = paths.first().cloned() else { return };
            match purpose.as_deref() {
                Some(p) if p.starts_with("image:") => {
                    let bot_id = p.trim_start_matches("image:");
                    lock(&self.harness.state).live.entry(bot_id.to_string()).or_default().attached_images.extend(paths);
                }
                Some(p) if p.starts_with("doc:") => {
                    let bot_id = p.trim_start_matches("doc:");
                    let mut s = lock(&self.harness.state);
                    let added_bytes: u64 = paths
                        .iter()
                        .filter_map(|fp| std::fs::metadata(fp).ok().map(|m| m.len()))
                        .sum();
                    if added_bytes > crate::state::MAX_ATTACHMENTS_BYTES {
                        s.status_toast = Some(("Selected file(s) exceed the 512 MiB limit.".into(), true));
                    } else {
                        let count = paths.len();
                        let media: Vec<String> = paths.iter().filter(|p| store::attachment_contents::kind_of(Path::new(p)).is_some()).cloned().collect();
                        s.live.entry(bot_id.to_string()).or_default().attached_files.extend(paths);
                        s.status_toast = Some((format!("Attached {count} file(s)."), false));
                        if !media.is_empty() {
                            // Videos become frames, maps outlines: off the UI thread.
                            let work = s.store.bot_dir(bot_id).join("attachments-read");
                            let (harness, bot_id) = (Arc::clone(&self.harness), bot_id.to_string());
                            std::thread::spawn(move || {
                                for file in media {
                                    let Some(p) = store::attachment_contents::prepare(Path::new(&file), &work) else { continue };
                                    let mut s = lock(&harness.state);
                                    let live = s.live.entry(bot_id.clone()).or_default();
                                    live.attached_notes.push(p.note);
                                    live.attached_images.extend(p.images);
                                    if let Some(new_path) = p.replaces_with {
                                        if let Some(slot) = live.attached_files.iter_mut().find(|f| **f == file) {
                                            *slot = new_path;
                                        }
                                    }
                                }
                                harness.request_render();
                            });
                        }
                    }
                }
                Some(p) if p.starts_with("cwd:") => {
                    let bot_id = p.trim_start_matches("cwd:");
                    let dir = Path::new(&first);
                    let folder = if dir.is_file() { dir.parent().unwrap_or(dir) } else { dir };
                    let folder_str = folder.to_string_lossy().into_owned();
                    ui.set_value("profile_cwd", folder_str.clone());
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    if let Some(bot) = s.bot_mut(bot_id) {
                        bot.cwd = Some(folder_str);
                        let clone = bot.clone();
                        let _ = roster::save_bot(&store, &clone);
                    }
                }
                // "New thread in a working folder…": the bot works there from
                // a fresh thread.
                Some(p) if p.starts_with("thread_cwd:") => {
                    let bot_id = p.trim_start_matches("thread_cwd:").to_string();
                    let dir = Path::new(&first);
                    let folder = if dir.is_file() { dir.parent().unwrap_or(dir) } else { dir };
                    let folder_str = folder.to_string_lossy().into_owned();
                    let done = self.harness.new_thread(&bot_id, Some(folder_str.clone()));
                    self.after_thread_change(&bot_id, done, &format!("New thread in {folder_str}."));
                }
                Some("playbook") => {
                    match std::fs::read_to_string(&first) {
                        Ok(raw) => {
                            let mut s = lock(&self.harness.state);
                            s.playbook_draft_text = raw.clone();
                            ui.set_value("playbook_markdown", raw.clone());
                            match playbook::parse_team_md(&raw) {
                                Ok(pb) => {
                                    s.playbook_preview = Some(pb);
                                    s.status_toast = None;
                                }
                                Err(e) => s.status_toast = Some((e, true)),
                            }
                        }
                        Err(e) => lock(&self.harness.state).status_toast = Some((format!("Cannot read file: {e}"), true)),
                    }
                }
                Some("share_save") => {
                    let mut s = lock(&self.harness.state);
                    if let Some(card) = s.share_card.clone() {
                        let dest = PathBuf::from(&first).join(&card.slug);
                        s.status_toast = Some(match playbook::copy_template_folder(&card.report.folder_path, &dest) {
                            Ok(()) => {
                                korupsi_plugin_sdk::sys::reveal(&dest);
                                (format!("Saved the template to {}.", dest.display()), false)
                            }
                            Err(e) => (e, true),
                        });
                    }
                }
                Some("restore_backup") => {
                    let dir = PathBuf::from(&first);
                    let mut s = lock(&self.harness.state);
                    match crate::store::backup::inspect_backup(&dir) {
                        Ok(m) => s.pending_restore = Some((dir, m)),
                        Err(e) => s.status_toast = Some((e, true)),
                    }
                }
                Some("playbook_folder") => {
                    let (store, engine) = {
                        let s = lock(&self.harness.state);
                        (s.store.clone(), s.playbook_engine)
                    };
                    match playbook::import_template_folder(&store, Path::new(&first), engine) {
                        Ok((pb, created, sk_cnt)) => {
                            let first_id = created.first().map(|b| b.id.clone());
                            let mut s = lock(&self.harness.state);
                            s.reload_from_disk();
                            if pb.kind == playbook::PlaybookKind::Preset {
                                s.screen = Screen::Templates;
                                s.status_toast = Some((format!("Imported template '{}' ({sk_cnt} skill(s) added switched off).", pb.name), false));
                            } else {
                                s.status_toast = Some((
                                    format!("Imported '{}' ({} bot(s), {sk_cnt} skill(s) switched off, routines paused).", pb.name, created.len()),
                                    false,
                                ));
                                if let Some(id) = first_id {
                                    s.open_chat(&id);
                                } else {
                                    s.screen = Screen::Roster;
                                }
                            }
                        }
                        Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                    }
                }
                Some("skill") => {
                    let store = lock(&self.harness.state).store.clone();
                    match skills::import_skill_file(&store, Path::new(&first)) {
                        Ok(skill) => {
                            let mut s = lock(&self.harness.state);
                            s.reload_from_disk();
                            s.status_toast = Some((format!("Imported skill '/{}'.", skill.slash_name()), false));
                        }
                        Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(apr_id) = tag.strip_prefix("diff:") {
            if let Ok(v) = reply {
                if v["accepted"].as_bool() == Some(true) {
                    self.harness.resolve_approval(apr_id, true, false);
                }
            }
        }
    }
}

fn open_external_text(path: &Path) {
    if harness::context::is_valid_path(path) {
        korupsi_plugin_sdk::sys::open_text(path);
    }
}

/// The automation editor's fields over `base`: what was there, or a new one.
fn routine_from_form(values: &Values, mut base: RoutineSpec, now: u64) -> Result<RoutineSpec, String> {
    let name = val_str(values, "rt_name").trim().to_string();
    let prompt = val_str(values, "rt_prompt").trim().to_string();
    if name.is_empty() {
        return Err("Give the automation a name.".into());
    }
    if prompt.is_empty() {
        return Err("Write what each run does.".into());
    }
    let days: Vec<&str> = view::automations::DAY_FIELDS
        .iter()
        .filter(|(d, _)| val_bool(values, &format!("rt_day_{d}")))
        .map(|(d, _)| routines::day_name(*d))
        .collect();
    let optional = |key: &str| Some(val_str(values, key).trim().to_string()).filter(|v| !v.is_empty());
    let args = match val_str(values, "rt_when").as_str() {
        "manual" | "webhook" => None,
        "once" => {
            let at = optional("rt_once").and_then(|t| routines::parse_moment(&t)).ok_or("Give the date and time as YYYY-MM-DD HH:MM.")?;
            Some(json!({ "type": "once", "at": routines::rfc3339(at) }))
        }
        "interval" => {
            let every: u64 = val_str(values, "rt_every").trim().parse().map_err(|_| "Pick an interval of 5 to 1440 minutes (whole minutes only).")?;
            // Unchanged start: the interval keeps its alignment.
            let kept = match &base.when {
                Some(routines::Schedule::Interval { anchor_at, .. }) if optional("rt_start").as_deref() == Some(&routines::local(*anchor_at).format("%H:%M").to_string()) => Some(*anchor_at),
                _ => None,
            };
            let start = match kept {
                Some(at) => at,
                None => match optional("rt_start") {
                    Some(t) => routines::today_at(&t, now).ok_or("Starting time must use HH:MM.")?,
                    None => routines::next_minute(now),
                },
            };
            let mut v = json!({ "type": "interval", "every_minutes": every, "starts_at": routines::rfc3339(start) });
            if !days.is_empty() && days.len() < 7 {
                v["weekdays"] = json!(days);
            }
            if let (Some(from), Some(until)) = (optional("rt_window_start"), optional("rt_window_end")) {
                v["window_start"] = json!(from);
                v["window_end"] = json!(until);
            } else if optional("rt_window_start").is_some() || optional("rt_window_end").is_some() {
                return Err("Give both the From and Until times, or neither.".into());
            }
            if let Some(end) = optional("rt_ends") {
                let at = routines::parse_moment(&end).ok_or("Give the end as YYYY-MM-DD HH:MM.")?;
                v["ends_at"] = json!(routines::rfc3339(at));
            }
            Some(v)
        }
        _ => {
            if days.is_empty() {
                return Err("Choose at least one day.".into());
            }
            Some(json!({ "type": "daily", "time": val_str(values, "rt_time").trim(), "weekdays": days }))
        }
    };
    let when = match args {
        Some(v) => Some(routines::schedule_from_args(&v, now, None)?),
        None => None,
    };
    let timeout = match optional("rt_timeout") {
        Some(t) => Some(
            t.parse::<u32>()
                .ok()
                .filter(|m| (routines::MIN_TIMEOUT_MINUTES..=routines::MAX_TIMEOUT_MINUTES).contains(m))
                .ok_or("A run limit is 5 to 240 minutes.")?,
        ),
        None => None,
    };
    // A one-time automation saved with a new time turns back on.
    if base.is_done(now) && matches!(when, Some(routines::Schedule::Once { at }) if at > now) {
        base.enabled = true;
    }
    base.name = name;
    base.prompt = prompt;
    base.when = when;
    base.continuity = val_bool(values, "rt_continuity");
    base.run_on_startup = val_bool(values, "rt_startup");
    base.timeout_minutes = timeout;
    base.model_override = optional("rt_model");
    base.results_thread_id = optional("rt_results");
    base.revision += 1;
    base.updated_secs = now;
    base.reschedule(now);
    Ok(base)
}

/// Shows "Undone" on the line of change `change_id` in `bot_id`'s chat.
fn mark_change_undone(s: &mut AppState, bot_id: &str, change_id: &str) {
    let store = s.store.clone();
    crate::view::insights::append_activity(&store, bot_id, "undo", &format!("Undid change {change_id}"));
    let is_line = |e: &store::transcript::TranscriptEntry| e.change.as_ref().is_some_and(|c| c.change_id == change_id);
    if let Some(live) = s.live.get_mut(bot_id) {
        if let Some(entry) = live.transcript.iter_mut().find(|e| is_line(e)) {
            if let Some(c) = entry.change.as_mut() {
                c.undone = true;
            }
            let _ = store::transcript::rewrite_transcript(&store, bot_id, &live.transcript);
            return;
        }
    }
    // The line is in a thread that isn't open.
    let Some(bot) = s.bot(bot_id).cloned() else { return };
    for thread in bot.threads.iter().filter(|t| t.id != bot.thread_id) {
        let path = store::threads::parked_path(&store, bot_id, &thread.id);
        let mut entries = store::transcript::load_from(&path);
        if let Some(entry) = entries.iter_mut().find(|e| is_line(e)) {
            if let Some(c) = entry.change.as_mut() {
                c.undone = true;
            }
            let _ = store::transcript::rewrite_to(&path, &entries);
            return;
        }
    }
}

fn val_str(values: &Values, key: &str) -> String {
    values.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn val_bool(values: &Values, key: &str) -> bool {
    values.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--harness-mcp") {
        let bot_id = args
            .windows(2)
            .find(|w| w[0] == "--bot-id")
            .map(|w| w[1].as_str())
            .unwrap_or("unknown");
        harness::mcp_bridge::run_mcp_stdio_bridge(bot_id);
        return;
    }
    if args.iter().any(|a| a == "--external-mcp") {
        ingress::external_mcp::run_external_mcp_stdio();
        return;
    }
    match ingress::cli::parse(&args[1..]) {
        Some(Ok(cmd)) => std::process::exit(ingress::cli::execute(Store::new(Store::resolve_shared_dir(None)), cmd)),
        Some(Err(e)) => {
            eprintln!("{e}\n{}", ingress::cli::USAGE);
            std::process::exit(2);
        }
        None => {}
    }
    run_app(KorupsiBotPlugin::new());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;

    #[test]
    fn all_declarative_screens_render_valid_json() {
        let dir = std::env::temp_dir().join(format!("kbot-ui-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut state = AppState::new(store);
        let bot_id = state.bots[0].id.clone();

        for screen in [
            Screen::Roster,
            Screen::Chat { bot_id: bot_id.clone() },
            Screen::Profile { bot_id },
            Screen::NewBot,
            Screen::Skills,
            Screen::PlaybookImport,
            Screen::Settings,
            Screen::Automations,
            Screen::McpServers,
            Screen::Threads { bot_id: None },
            Screen::Templates,
            Screen::Department { name: "Engineering".into() },
            Screen::Rooms { room_id: None },
            Screen::EditRoutine { bot_id: state.bots[0].id.clone(), routine_id: None },
            Screen::Run { bot_id: state.bots[0].id.clone(), run_id: "gone".into() },
        ] {
            state.screen = screen.clone();
            let json = view::render_root(&state).to_json();
            assert_eq!(json["type"], "vstack", "screen {screen:?} must render root vstack");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn temp_state(tag: &str) -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kbot-{tag}-{}-{}", std::process::id(), now_secs()));
        (AppState::new(Store::new(dir.clone())), dir)
    }

    #[test]
    fn one_chief_of_staff_at_a_time() {
        let (mut state, dir) = temp_state("chief");
        let ids: Vec<String> = state.bots.iter().map(|b| b.id.clone()).collect();
        state.toggle_chief(&ids[0]);
        state.toggle_chief(&ids[1]);
        let chiefs: Vec<&str> =
            state.bots.iter().filter(|b| b.role == BotRole::ChiefOfStaff).map(|b| b.id.as_str()).collect();
        assert_eq!(chiefs, [ids[1].as_str()]);
        state.toggle_chief(&ids[1]);
        assert!(state.bots.iter().all(|b| b.role == BotRole::Member));
        // Saved: a reload keeps it.
        state.toggle_chief(&ids[0]);
        state.reload_from_disk();
        assert_eq!(state.bot(&ids[0]).unwrap().role, BotRole::ChiefOfStaff);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paused_bots_take_no_new_turns() {
        let (mut state, dir) = temp_state("pause");
        let id = state.bots[0].id.clone();
        assert!(state.paused_reason(&id).is_none());
        state.update_bot(&id, |b| b.paused = true);
        assert!(state.paused_reason(&id).unwrap().contains("is paused"));
        state.update_bot(&id, |b| b.paused = false);
        state.config.all_paused = true;
        assert!(state.paused_reason(&id).unwrap().contains("Every bot"));

        let harness = Harness::new(state);
        assert!(harness.send_prompt(&id, "You", "hello").is_err());
        let s = lock(&harness.state);
        let tx = &s.live[&id].transcript;
        assert!(!tx.iter().any(|e| e.text == "hello"), "a paused bot's message isn't sent");
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn snapshot_lists_archived_bots_last_with_departments() {
        let (mut state, dir) = temp_state("archive");
        let id = state.bots[0].id.clone();
        state.update_bot(&id, |b| {
            b.archived = true;
            b.department = "Ops".into();
        });
        let snap = state.host_snapshot();
        let bots = snap["bots"].as_array().unwrap();
        assert_eq!(bots.last().unwrap()["id"], id.as_str());
        assert_eq!(bots.last().unwrap()["archived"], true);
        // An archived bot's department isn't offered to move to.
        assert!(!snap["departments"].as_array().unwrap().iter().any(|d| d == "Ops"));
        assert_eq!(snap["allPaused"], false);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn archived_bots_survive_a_reload_and_can_come_back() {
        let (mut state, dir) = temp_state("unarchive");
        let id = state.bots[1].id.clone();
        state.update_bot(&id, |b| b.archived = true);
        state.reload_from_disk();
        assert!(state.bot(&id).is_some_and(|b| b.archived), "still listed, under Archived");
        assert!(state.update_bot(&id, |b| b.archived = false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicating_the_chief_makes_a_member() {
        let (mut state, dir) = temp_state("dup");
        let id = state.bots[0].id.clone();
        state.toggle_chief(&id);
        let copy = roster::duplicate_bot(&state.store, &id).unwrap();
        assert_eq!(copy.role, BotRole::Member);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn manifest_is_valid_declarative_plugin_with_zero_idle_timeout() {
        let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin.json");
        let raw = std::fs::read_to_string(&manifest_path).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["name"], "korupsi-bot");
        assert_eq!(v["entry"], "korupsi-bot");
        assert_eq!(v["ui"]["type"], "declarative");
        assert_eq!(v["ui"]["panel"], "inspector");
        assert_eq!(v["permissions"]["fullAccess"], true);
        assert_eq!(v["permissions"]["editor"], "edit");
        assert_eq!(v["limits"]["idleSecs"], 0);
        let logo = Path::new(env!("CARGO_MANIFEST_DIR")).join(v["ui"]["logo"].as_str().unwrap());
        assert!(logo.is_file(), "logo asset must exist at {}", logo.display());
    }

    #[test]
    fn interactive_actions_create_bot_import_playbook_and_run_mcp_tools() {
        let dir = std::env::temp_dir().join(format!("kbot-flow-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut plugin = KorupsiBotPlugin { harness: Harness::new(AppState::new(store)), browser_input: None };
        let mut ui = Ui::default();

        // Create a new bot via UI action.
        let mut vals = Values::new();
        vals.insert("new_bot_name".into(), json!("Docs Writer"));
        vals.insert("new_bot_title".into(), json!("Writes clear guides"));
        vals.insert("new_bot_dept".into(), json!("Docs"));
        vals.insert("new_bot_engine".into(), json!("codex"));
        vals.insert("new_bot_cos".into(), json!(false));
        vals.insert("new_bot_soul".into(), json!("Write concise docs."));
        plugin.on_action("create_bot", &vals, &mut ui);
        assert!(lock(&plugin.harness.state).bot("docs-writer").is_some());

        // Exercise live Unix-socket MCP bridge tools against the harness.
        let bridge = plugin.harness.ensure_bridge().expect("bridge must start");
        let listed = harness::mcp_bridge::call_bridge(&bridge.addr, &bridge.token, "chief-of-staff", "roster_list_bots", json!({})).unwrap();
        assert!(listed.contains("docs-writer"));

        harness::mcp_bridge::call_bridge(
            &bridge.addr,
            &bridge.token,
            "docs-writer",
            "memory_append",
            json!({ "note": "Use active voice." }),
        )
        .unwrap();
        let mem = harness::mcp_bridge::call_bridge(&bridge.addr, &bridge.token, "docs-writer", "memory_read", json!({})).unwrap();
        assert!(mem.contains("Use active voice."));

        harness::mcp_bridge::call_bridge(
            &bridge.addr,
            &bridge.token,
            "docs-writer",
            "skill_draft",
            json!({ "name": "Changelog", "description": "Draft changelogs", "body": "Group by Added/Fixed." }),
        )
        .unwrap();
        assert_eq!(lock(&plugin.harness.state).skill_drafts.len(), 1);
        plugin.on_action("approve_skill_draft:changelog", &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).skill_drafts.is_empty());
        assert!(lock(&plugin.harness.state).skills.iter().any(|s| s.id == "changelog"));

        harness::mcp_bridge::call_bridge(
            &bridge.addr,
            &bridge.token,
            "docs-writer",
            "routine_propose",
            json!({ "name": "Weekly Docs Sweep", "schedule": "Fridays 16:00", "prompt": "Audit README links." }),
        )
        .unwrap();
        let routines = lock(&plugin.harness.state).routines_for("docs-writer");
        assert_eq!(routines.len(), 1);
        assert!(!routines[0].enabled, "proposed routines must be paused by default");

        // Verify AskUserQuestion card, live Todos, inline skill edit, and reset_thread.
        {
            let mut s = lock(&plugin.harness.state);
            s.open_chat("docs-writer");
            s.apply_event(
                "docs-writer",
                agent_runtime::Event::Todos(vec![
                    agent_runtime::Todo { content: "Draft docs".into(), active_form: "Drafting docs".into(), status: agent_runtime::TodoStatus::InProgress },
                    agent_runtime::Todo { content: "Publish".into(), active_form: "Publish".into(), status: agent_runtime::TodoStatus::Pending },
                ]),
            );
            s.apply_event(
                "docs-writer",
                agent_runtime::Event::PermissionRequest {
                    request_id: "ask-1".into(),
                    tool_name: agent_runtime::event::ASK_TOOL.into(),
                    input: json!({
                        "questions": [{
                            "header": "Target",
                            "question": "Which format should we use?",
                            "options": [
                                { "label": "Markdown", "description": "Standard .md docs" },
                                { "label": "HTML", "description": "Static web page" }
                            ],
                            "multiSelect": false
                        }]
                    }),
                    suggestions: Value::Null,
                },
            );
            let rendered = view::render_root(&s).to_json().to_string();
            assert!(rendered.contains("Tasks (0/2)"));
            assert!(rendered.contains("Which format should we use?"));
            assert!(rendered.contains("Markdown"));
        }
        let ask_id = lock(&plugin.harness.state).pending_approvals[0].id.clone();
        plugin.on_action(&format!("answer_ask:{ask_id}:0:0"), &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).pending_approvals.is_empty());

        plugin.on_action("reset_thread:docs-writer", &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).live["docs-writer"].todos.is_empty());

        // Verify hostChrome 3-pane mode auto-opens primary bot, emits `_bot_host`,
        // omits narrow chat header, and supports folder-optional cwd & trust actions.
        lock(&plugin.harness.state).screen = Screen::Roster;
        let mut hc_ui = Ui::default();
        plugin.on_panel_opened(&json!({ "type": "panel:opened", "hostChrome": 1 }), &mut hc_ui);
        assert!(lock(&plugin.harness.state).host_chrome);
        assert!(matches!(lock(&plugin.harness.state).screen, Screen::Chat { .. }));
        let snap = lock(&plugin.harness.state).host_snapshot();
        assert_eq!(snap["screen"], "chat");
        assert!(snap["bots"].as_array().is_some_and(|b| b.len() >= 3));
        let hc_view = plugin.view().to_json().to_string();
        assert!(!hc_view.contains("Back to Bot Roster"), "hostChrome hides redundant narrow header");

        let mut cwd_vals = Values::new();
        cwd_vals.insert("cwd".into(), json!("/tmp/custom-repo"));
        plugin.on_action("set_bot_cwd:docs-writer", &cwd_vals, &mut hc_ui);
        assert_eq!(lock(&plugin.harness.state).bot("docs-writer").unwrap().cwd.as_deref(), Some("/tmp/custom-repo"));
        plugin.on_action("set_bot_cwd:docs-writer", &Values::new(), &mut hc_ui);
        assert_eq!(lock(&plugin.harness.state).bot("docs-writer").unwrap().cwd, None);

        plugin.on_action("set_bot_trust:docs-writer:auto-edit", &Values::new(), &mut hc_ui);
        assert_eq!(lock(&plugin.harness.state).bot("docs-writer").unwrap().trust, TrustPolicy::AutoEdit);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn departments_chief_create_bot_undo_and_share_mcp_tools() {
        let dir = std::env::temp_dir().join(format!("kbot-f7-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut plugin = KorupsiBotPlugin { harness: Harness::new(AppState::new(store.clone())), browser_input: None };
        let mut ui = Ui::default();

        // Executive has chief-of-staff; Engineering can ALSO have its own Chief of Staff simultaneously!
        plugin.on_action("toggle_chief:code-reviewer", &Values::new(), &mut ui);
        assert_eq!(lock(&plugin.harness.state).bot("chief-of-staff").unwrap().role, BotRole::ChiefOfStaff);
        assert_eq!(lock(&plugin.harness.state).bot("code-reviewer").unwrap().role, BotRole::ChiefOfStaff);

        // Pausing a department blocks turns for bots in that department.
        plugin.on_action("toggle_pause_dept:Engineering", &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).paused_reason("code-reviewer").unwrap().contains("paused"));
        plugin.on_action("toggle_pause_dept:Engineering", &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).paused_reason("code-reviewer").is_none());

        // Chief creates a specialist via MCP `create_bot`, then Undoes it via `undo_change:`.
        let bridge = plugin.harness.ensure_bridge().unwrap();
        let created_out = harness::mcp_bridge::call_bridge(
            &bridge.addr,
            &bridge.token,
            "chief-of-staff",
            "create_bot",
            json!({ "name": "Data Scout", "department": "Analytics", "title": "SQL specialist" }),
        )
        .unwrap();
        assert!(created_out.contains("data-scout"));
        assert!(lock(&plugin.harness.state).bot("data-scout").is_some());

        let chg_id = store::changes::load_changes(&store, "chief-of-staff")
            .last()
            .unwrap()
            .id
            .clone();
        plugin.on_action(&format!("undo_change:chief-of-staff:{chg_id}"), &Values::new(), &mut ui);
        assert!(lock(&plugin.harness.state).bot("data-scout").is_none(), "Undo removes newly created unused bot");

        // MCP `share` exports a department package folder cleanly.
        let export_out = harness::mcp_bridge::call_bridge(
            &bridge.addr,
            &bridge.token,
            "chief-of-staff",
            "share",
            json!({ "action": "export_department", "department": "Engineering" }),
        )
        .unwrap();
        assert!(export_out.contains("Engineering"));
        assert!(store.playbooks_dir().join("engineering/bot.md").is_file() || store.playbooks_dir().join("engineering/team.md").is_file());

        let _ = std::fs::remove_dir_all(dir);
    }
}
