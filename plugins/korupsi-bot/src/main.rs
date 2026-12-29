//! Korupsi plugin: Korupsi Bot — local-first multi-agent roster,
//! Chief of Staff delegation, global skills library, persistent memory, and
//! portable `team.md` playbooks.
//!
//! Invoked normally by `plugin-host` to run the declarative panel, or with
//! `--harness-mcp --bot-id <id>` as the runtime-agnostic MCP stdio bridge
//! injected into every launched agent CLI, `--external-mcp` for Claude
//! Desktop / Cursor, or `run` / `team apply` as a headless CLI.

mod actions;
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

        // In this order: an action belongs to the first area that takes it.
        type Handler = fn(&mut KorupsiBotPlugin, &str, &Values, &mut Ui) -> bool;
        const AREAS: &[Handler] = &[
            KorupsiBotPlugin::navigate,
            KorupsiBotPlugin::chat_action,
            KorupsiBotPlugin::thread_action,
            KorupsiBotPlugin::browser_action,
            KorupsiBotPlugin::bot_action,
            KorupsiBotPlugin::department_action,
            KorupsiBotPlugin::profile_action,
            KorupsiBotPlugin::lifecycle_action,
            KorupsiBotPlugin::mcp_action,
            KorupsiBotPlugin::memory_action,
            KorupsiBotPlugin::room_action,
            KorupsiBotPlugin::profile_more_action,
            KorupsiBotPlugin::skill_action,
            KorupsiBotPlugin::ask_action,
            KorupsiBotPlugin::inbox_action,
            KorupsiBotPlugin::approval_action,
        ];
        for area in AREAS {
            if area(self, action, values, ui) {
                return;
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
