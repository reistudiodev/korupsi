//! Makelar Code in a native Korupsi panel, running on Claude Code. This
//! process drives the user's own `claude` (stream-json mode, the interface
//! Claude Code offers for editors), turns its events into a conversation,
//! and describes that as native UI. Every edit or command Claude wants comes
//! back as an Allow / Deny card, according to the permission mode the user
//! picked. More engines follow.

mod goal;
mod idle_compact;
mod tool_overrides;
mod handoff;
mod artifacts;
mod attachment;
mod audit;
mod automation_view;
mod background;
mod boost;
mod bookmarks;
mod changes;
mod chat_log;
mod checkpoint;
mod claude;
mod cli_updater;
mod agent;
mod dev_ports;
mod refs;
mod devices;
mod diagnostics;
mod acp_registry_page;
mod korupsi_mcp;
mod diff;
mod engine;
mod engine_pages;
mod engine_limits;
mod events;
mod extras;
mod forge;
mod graph;
mod history;
mod hub;
mod hub_actions;
mod host_settings;
mod host_sheets;
mod image;
mod issues;
mod links;
mod local_rules;
mod policy;
mod outside;
mod pr_watch;
mod mcp_oauth;
mod mcp;
mod memory;
mod mentions;
mod meter;
mod modes;
mod permissions;
mod actions;
mod phone_sync;
mod projects;
mod project_actions;
mod remote;
mod render;
mod review_guide;
mod scheduler;
mod scm;
mod scm_view;
mod search_index;
mod customize;
mod customize_view;
mod session_meta;
mod session_tree;
mod side_chat;
mod settings;
mod state;
mod swarm_view;
mod tabs;
mod textgen;
mod triage;
mod view;
mod voice;
mod webhook_triggers;
mod worktree;
mod workfs;
mod worktree_cleanup;
#[cfg(test)]
mod replay;

use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::protocol::InitializeParams;
use korupsi_plugin_sdk::view::Node;
use serde_json::Value;

use agent::op::{Op, Reply};
use claude::{Install, Session, StartOptions};
use agent::kind::EngineKind;
use engine::Engine;
use render::Renderer;
use settings::ClaudeSettings;
use state::{Change, Control, Decision, ItemKind, Queued, State};
use tabs::{Conv, Tabs};

/// This plugin's id (`plugin.json` `name`): its folders are named after it.
pub const PLUGIN_ID: &str = "makelar-code";

const DENIED_MESSAGE: &str = "The user declined this in Korupsi.";
const PARTLY_REJECTED_MESSAGE: &str = "The user accepted only part of this change. Ask which parts to keep, or propose a smaller change.";
const KEEP_PLANNING_MESSAGE: &str = "The user wants to keep planning. Refine the plan before changing anything.";
const ASK_DISMISSED_MESSAGE: &str = "The user dismissed the question without answering. Don't guess: stop and wait for their next message.";

/// No response from Claude during a running turn for this long: stop it.
const STALL: Duration = Duration::from_secs(10 * 60);
/// Stop the background process after this long without prompt to free RAM.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

struct ClaudePanel {
    /// The shown tab's conversation (see `tabs`): swapped when another
    /// tab is shown, so the rest of the panel works on "the" conversation.
    state: Arc<Mutex<State>>,
    session: Arc<Mutex<Option<Engine>>>,
    last_activity: Arc<Mutex<Instant>>,
    tabs: Tabs,
    /// Found once, on a background thread at startup.
    install: Arc<Mutex<Option<Install>>>,
    settings: Arc<Mutex<ClaudeSettings>>,
    renderer: Renderer,
    /// Claude Design's sign-in, while it waits for a pasted code.
    design_login: Arc<Mutex<Option<std::process::ChildStdin>>>,
    /// Antigravity's Google sign-in, while it runs in the browser.
    agy_login: Arc<Mutex<Option<antigravity::agy::BrowserLogin>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn value<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The message with the composer's context chip ("src/main.rs#L10-20") as
/// an @-mention, which Claude Code reads the file for; unless the message
/// already mentions it.
/// A goal waits for this turn's verdict: active, not paused, the turn
/// over, and no message of the user's waiting to go first.
fn goal_due(s: &State) -> bool {
    s.goal.as_ref().is_some_and(|g| !g.paused) && !s.running && s.queued.is_empty()
}

fn with_context(text: String, context: &str) -> String {
    let mention = format!("@{context}");
    if context.is_empty() || text.contains(&mention) {
        return text;
    }
    format!("{text}\n\n{mention}")
}

/// Appends attached file references (and small UTF-8 excerpts) to an
/// AskUserQuestion answer.
fn append_ask_attachments(mut answer: String, paths: &[String]) -> String {
    if paths.is_empty() {
        return answer;
    }
    answer.push_str("\n\nAttached files:");
    for p in paths {
        answer.push_str(&format!("\n- {p}"));
        if let Ok(bytes) = std::fs::read(p) {
            if bytes.len() <= 8192 {
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    answer.push_str("\n```\n");
                    answer.push_str(text.trim_end());
                    answer.push_str("\n```");
                }
            }
        }
    }
    answer
}

/// Whether Antigravity, Codex, Makelar… can run, into every tab's picker:
/// each engine on its own thread, shown as soon as it's known (a slow one
/// doesn't hold up the rest), then kept for the next start.
fn run_engine_checks(data_dir: Option<&str>, workspace: Option<&str>, tabs: &Tabs, renderer: &Renderer) {
    let hidden: Vec<EngineKind> = EngineKind::all().into_iter().filter(|k| !engine::config::EngineConfig::load(*k, workspace).enabled).collect();
    for conv in tabs.all() {
        lock(&conv.state).hidden_engines = hidden.clone();
    }
    renderer.mark(Change::Full);

    let publish = |check: engine::status::EngineStatus| {
        for conv in tabs.all() {
            let mut s = lock(&conv.state);
            match s.engine_checks.iter_mut().find(|c| c.kind == check.kind) {
                Some(old) => *old = check.clone(),
                None => s.engine_checks.push(check.clone()),
            }
        }
        renderer.mark(Change::Full);
        check
    };
    let makelar_data = data_dir.map(|dir| engine::makelar::data_dir(Path::new(dir)));
    let checks: Vec<engine::status::EngineStatus> = std::thread::scope(|scope| {
        let mut jobs: Vec<std::thread::ScopedJoinHandle<'_, engine::status::EngineStatus>> = Vec::new();
        jobs.push(scope.spawn(|| {
            let agy = publish(engine::status::antigravity());
            // The account's models (`agy models` asks Google): only once
            // signed in, and after the picker already shows it's ready.
            if agy.ready {
                let models = antigravity::agy::locate(None).map(|i| antigravity::agy::list_model_choices(&i)).unwrap_or_default();
                if let Some(dir) = data_dir {
                    engine::model_cache::ModelCache::store_antigravity(Path::new(dir), &models);
                }
                if !models.is_empty() {
                    for conv in tabs.all() {
                        lock(&conv.state).agy_models = models.clone();
                    }
                    renderer.mark(Change::Full);
                }
            }
            agy
        }));
        jobs.push(scope.spawn(|| publish(engine::status::codex(workspace))));
        jobs.push(scope.spawn(|| publish(engine::status::custom(workspace))));
        if let Some(makelar_data) = makelar_data.as_deref() {
            jobs.push(scope.spawn(|| publish(engine::status::makelar(makelar_data, workspace))));
            jobs.push(scope.spawn(|| publish(engine::status::api(makelar_data, workspace))));
            jobs.push(scope.spawn(|| publish(engine::status::pi(makelar_data, workspace))));
        }
        for kind in EngineKind::all().into_iter().filter(|k| matches!(k, EngineKind::Acp(_))) {
            let publish = &publish;
            jobs.push(scope.spawn(move || publish(engine::status::acp(kind, workspace))));
        }
        jobs.into_iter().filter_map(|j| j.join().ok()).collect()
    });
    if let Some(dir) = data_dir {
        engine::status::save_cache(Path::new(dir), &checks);
    }
}

impl ClaudePanel {
    /// Asks the side chat off the message thread: Claude
    /// Code in print mode, read-only tools, the chat's folder. False when
    /// there's nothing to ask or a turn is still answered.
    fn side_ask(&self, question: &str) -> bool {
        let (asked, prompt, cwd, model) = {
            let mut s = lock(&self.state);
            if !s.side.ask(question) {
                return false;
            }
            let prompt = s.side.prompt(&state::transcript_text(&s.items));
            let cwd = s.session_cwd.clone().or_else(|| s.workspace.clone());
            // The chat's Claude model when it is Claude's; else the fast one.
            let model = if s.engine == EngineKind::Claude && !s.chosen_model.is_empty() { s.chosen_model.clone() } else { textgen::FAST_MODEL.to_owned() };
            (s.side.turns.len() - 1, prompt, cwd, model)
        };
        self.renderer.mark(Change::Full);
        let (state, renderer, install) = (self.state.clone(), self.renderer.clone(), lock(&self.install).clone());
        std::thread::spawn(move || {
            let answer = install
                .map_or_else(claude::locate, Ok)
                .map_err(|_| "The side chat needs Claude Code; install it in Settings ▸ General.".to_owned())
                .and_then(|install| {
                    let cwd = cwd.map(std::path::PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(textgen::scratch_dir);
                    textgen::claude_once_with(&install, &cwd, &model, &prompt, Duration::from_secs(180), side_chat::TOOLS)
                });
            lock(&state).side.answered(asked, answer);
            renderer.mark(Change::Full);
        });
        true
    }

    /// A commit message for what changed at `root`, from the text
    /// generator, into the commit sheet's draft.
    fn generate_commit_message(&self, root: &str) {
        let root = {
            let mut s = lock(&self.state);
            let Some(root) = s.git_repo(root).map(|g| g.root.clone()) else { return };
            if s.commit_busy {
                return;
            }
            s.commit_busy = true;
            s.commit_error = None;
            s.commit_draft = None;
            s.commit_root = Some(root.clone());
            root
        };
        self.renderer.mark(Change::Full);
        let (config, env) = textgen_env(&self.state, &self.install);
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let diff = commit_diff(&root);
            let result = if diff.trim().is_empty() {
                Err("Nothing to commit.".to_string())
            } else {
                textgen::generate(&config, &env, Some(Path::new(&root)), &textgen::commit_request(&diff, &config.commit_style), 400, Duration::from_secs(120))
            };
            let mut s = lock(&state);
            s.commit_busy = false;
            match result {
                Ok(text) => s.commit_draft = Some(text),
                Err(e) => s.commit_error = Some(e),
            }
            drop(s);
            renderer.mark(Change::Full);
        });
    }

    /// Runs a push as a [`Self::git_job`] its Cancel button can stop; what
    /// was committed first stays.
    fn push_job(&self, job: impl FnOnce(&AtomicBool) -> Result<String, String> + Send + 'static) {
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        self.git_job(move || {
            let cancel = Arc::new(AtomicBool::new(false));
            lock(&state).push_cancel = Some(cancel.clone());
            renderer.mark(Change::Full);
            let result = job(&cancel);
            lock(&state).push_cancel = None;
            result
        });
    }

    /// Stages everything where the chat works and commits it, then pushes
    /// the branch when `push` (Commit & Push).
    fn commit_all(&self, root: &str, message: String, push: bool) {
        let root = {
            let mut s = lock(&self.state);
            let Some(root) = s.git_repo(root).map(|g| g.root.clone()) else { return };
            if message.is_empty() || s.commit_busy {
                return;
            }
            s.commit_busy = true;
            s.commit_error = None;
            s.commit_root = Some(root.clone());
            root
        };
        self.renderer.mark(Change::Full);
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let git = |args: &[&str]| {
                std::process::Command::new("git").args(args).current_dir(&root).output().map_err(|e| e.to_string()).and_then(|o| {
                    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
                })
            };
            let result = git(&["add", "-A"]).and_then(|_| git(&["commit", "-m", &message]));
            if result.is_ok() {
                lock(&state).commit_draft = None;
            }
            let pushed = match result {
                Ok(()) if push => {
                    let cancel = Arc::new(AtomicBool::new(false));
                    lock(&state).push_cancel = Some(cancel.clone());
                    refresh_changes(&state, &renderer);
                    renderer.mark(Change::Full);
                    let pushed = worktree::push_current(Path::new(&root), &cancel);
                    lock(&state).push_cancel = None;
                    refresh_branch(&state);
                    pushed.map(drop).map_err(|e| if e == worktree::PUSH_CANCELLED { format!("{e} The commit stays.") } else { e })
                }
                Ok(()) => Ok(()),
                Err(e) => Err(if e.is_empty() { "The commit failed.".into() } else { e }),
            };
            {
                let mut s = lock(&state);
                s.commit_busy = false;
                if let Err(e) = pushed {
                    s.commit_error = Some(e);
                }
            }
            refresh_changes(&state, &renderer);
            renderer.mark(Change::Full);
        });
    }

    fn new() -> Self {
        let first = Conv::new(State::new());
        let tabs = Tabs::new(first.clone());
        let renderer = Renderer::start(tabs.clone());
        let panel = ClaudePanel {
            state: first.state,
            session: first.session,
            last_activity: first.last_activity,
            tabs,
            install: Arc::new(Mutex::new(None)),
            settings: Arc::new(Mutex::new(ClaudeSettings::default())),
            renderer,
            design_login: Arc::new(Mutex::new(None)),
            agy_login: Arc::new(Mutex::new(None)),
        };
        panel.locate_in_background();
        panel.tick_activity();
        panel
    }

    /// Shows `conv` (already the tabs' active one): read now if it had
    /// finished something meanwhile.
    fn show(&mut self, conv: Conv) {
        let seen = {
            let mut s = lock(&conv.state);
            std::mem::take(&mut s.unread).then(|| s.session_id.clone()).flatten()
        };
        // Each tab keeps its own list of conversations: the one shown so far
        // has the newest, the other's may predate conversations started since.
        if !Arc::ptr_eq(&self.state, &conv.state) {
            let sessions = lock(&self.state).sessions.clone();
            lock(&conv.state).sessions = sessions;
        }
        self.state = conv.state;
        self.session = conv.session;
        self.last_activity = conv.last_activity;
        if let Some(id) = seen {
            update_meta(&self.tabs, |m| {
                m.unread.remove(&id);
            });
        }
        // Vibe has no tab strip: a finished conversation left behind goes
        // (it stays in the sidebar's history).
        if lock(&self.state).host_chrome {
            self.tabs.close_idle();
        }
        save_tabs(&self.tabs);
        refresh_sessions(&self.state, &self.tabs);
        self.renderer.mark(Change::Full);
    }

    /// At startup: archives long-inactive conversations and, when
    /// `continueAfterReload` is enabled, lazily restores the previously open
    /// tabs without spawning engine processes until the user interacts.
    fn restore_tabs(&mut self) {
        refresh_branch(&self.state);
        let (dir, ws, sessions, days, continue_after_reload) = {
            let s = lock(&self.state);
            let sessions: Vec<(String, u64)> = s.sessions.iter().map(|x| (x.id.clone(), x.timestamp)).collect();
            (s.data_dir.clone(), s.workspace.clone(), sessions, s.ui.archive_after_days, s.ui.continue_after_reload)
        };
        let (Some(dir), Some(ws)) = (dir, ws) else { return };
        let mut meta = session_meta::SessionMeta::load(Path::new(&dir), &ws);
        let prev_tabs = meta.open_tabs.clone();
        let prev_active = meta.active_tab;
        let prev_running = meta.running.clone();
        meta.archive_inactive(&sessions, days, if continue_after_reload { &prev_tabs } else { &[] });

        // Crash-loop guard: clear running flags on disk immediately before
        // restoring; a turn is taken up again at most MAX_RESUMES times (O2).
        meta.running.clear();
        let mut resume_tries: std::collections::HashMap<String, Option<u32>> = std::collections::HashMap::new();
        for id in prev_running.iter().filter(|id| prev_tabs.contains(id)) {
            resume_tries.insert(id.clone(), meta.resume_try(id));
        }
        let valid_ids: std::collections::HashSet<&str> = sessions.iter().map(|(id, _)| id.as_str()).collect();
        let to_restore: Vec<String> = if continue_after_reload {
            prev_tabs
                .into_iter()
                .filter(|id| valid_ids.contains(id.as_str()))
                .take(tabs::MAX_TABS)
                .collect()
        } else {
            Vec::new()
        };

        if to_restore.is_empty() {
            meta.open_tabs.clear();
            meta.active_tab = 0;
            meta.save(Path::new(&dir), &ws);
            lock(&self.state).meta = meta;
            return;
        }

        meta.open_tabs = to_restore.clone();
        meta.active_tab = prev_active.min(to_restore.len().saturating_sub(1));
        meta.save(Path::new(&dir), &ws);
        lock(&self.state).meta = meta;

        // Lazily load transcripts into tabs (first into initial tab, rest into new tabs).
        for (idx, session_id) in to_restore.iter().enumerate() {
            if idx > 0 {
                let tab = lock(&self.state).for_new_tab();
                if !self.open_tab(tab) {
                    break;
                }
            }
            self.open_saved(session_id);
            if prev_running.contains(session_id) {
                let mut s = lock(&self.state);
                // Goes on by itself once its engine starts.
                let text = match resume_tries.get(session_id).copied().flatten() {
                    Some(n) => {
                        s.continue_pending = true;
                        format!("The app stopped during this turn: going on with it (try {n} of {}).", session_meta::MAX_RESUMES)
                    }
                    None => format!(
                        "The app stopped during this turn {} times in a row, so it isn't taken up again by itself. Send a message to continue.",
                        session_meta::MAX_RESUMES
                    ),
                };
                s.push(ItemKind::Notice { text, is_error: false });
            }
        }
        // Claude Code already found: start them now (else when it is).
        if lock(&self.install).is_some() {
            continue_interrupted_turns(&self.shared());
        }
        let target_active = prev_active.min(self.tabs.all().len().saturating_sub(1));
        if let Some(conv) = self.tabs.select(target_active) {
            self.show(conv);
        }
    }

    /// Opens `state` in a new tab and shows it; false when all tabs are in use.
    fn open_tab(&mut self, state: State) -> bool {
        let conv = Conv::new(state);
        if !self.tabs.open(conv.clone()) {
            lock(&self.state).push(ItemKind::Notice {
                text: format!("All {} tabs are still working: wait for one to finish or close one.", tabs::MAX_TABS),
                is_error: true,
            });
            return false;
        }
        self.show(conv);
        true
    }

    /// For every tab, once a second: refresh the activity line while
    /// running, stop stuck turns after STALL, and stop idle processes after
    /// IDLE_TIMEOUT to keep memory low.
    fn tick_activity(&self) {
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        let (install, settings) = (self.install.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let mut cli_tick: u32 = 0;
            loop {
            std::thread::sleep(Duration::from_secs(1));
            cli_tick = cli_tick.wrapping_add(1);
            // Auto-update provider CLIs once/day strictly when all agents are idle.
            if cli_tick % 60 == 30 {
                let active_turns = tabs.all().iter().filter(|c| lock(&c.state).running).count();
                let st = cli_updater::load_state();
                if cli_updater::should_auto_update(st.last_check, crate::session_meta::now(), active_turns, st.enabled) {
                    std::thread::spawn(move || {
                        let _ = cli_updater::update_installed();
                    });
                }
            }
            for conv in tabs.all() {
                // A usage limit's reset came: go on, or remind.
                let due = lock(&conv.state).limit.filter(|h| h.plan != crate::state::LimitPlan::Offered && scheduler::now_secs() >= h.resets_at + 15);
                if let Some(hold) = due {
                    remember_limit(&tabs, &conv.state, None);
                    if hold.plan == crate::state::LimitPlan::Resume {
                        let shared = Shared { conv: conv.clone(), tabs: tabs.clone(), install: install.clone(), settings: settings.clone(), renderer: renderer.clone() };
                        resume_after_limit(&shared);
                    } else {
                        let (title, sid, sound) = {
                            let mut s = lock(&conv.state);
                            s.limit = None;
                            (s.conversation_title(), s.session_id.clone(), s.ui.notification_sound)
                        };
                        korupsi_plugin_sdk::send_notify("Usage Limit Reset", &format!("“{title}” can go on now."), "attention", sid.as_deref(), sound);
                        renderer.mark(Change::Full);
                    }
                }
                // A long idle Claude chat compacts while its cache is warm.
                if cli_tick.is_multiple_of(15) && idle_compact_due(&conv.state) {
                    {
                        let mut s = lock(&conv.state);
                        s.idle_compacted_for = s.last_call_at;
                        s.queued.insert(0, Queued { uuid: events::new_uuid(), text: "/compact".into(), images: Vec::new() });
                    }
                    renderer.mark(Change::Full);
                    let shared = Shared { conv: conv.clone(), tabs: tabs.clone(), install: install.clone(), settings: settings.clone(), renderer: renderer.clone() };
                    std::thread::spawn(move || shared.send_next_queued());
                }
                let (running, has_session) = {
                    let s = lock(&conv.state);
                    (s.running, lock(&conv.session).is_some())
                };
                let elapsed = lock(&conv.last_activity).elapsed();
                let shown = tabs.is_active(&conv.state);
                // A message waits behind a long command.
                if running {
                    let asks = lock(&conv.state).steer_background_due(Instant::now());
                    if !asks.is_empty() {
                        lock(&conv.state).outbox.extend(asks);
                        flush_outbox(&conv.state, &conv.session);
                    }
                }
                if running {
                    if elapsed > STALL {
                        if let Some(engine) = lock(&conv.session).as_ref() {
                            let _ = engine.send(&Op::Interrupt { cancel_queued: false });
                        }
                        let mut s = lock(&conv.state);
                        s.running = false;
                        let who = s.engine.label();
                        s.push(ItemKind::Notice {
                            text: format!("{who} was silent for {} minutes and was stopped.", STALL.as_secs() / 60),
                            is_error: true,
                        });
                        renderer.mark(Change::Full);
                    } else if shown {
                        renderer.mark(Change::Status);
                    }
                } else if has_session && elapsed > IDLE_TIMEOUT {
                    // The session resumes cleanly when the next prompt is sent.
                    lock(&conv.session).take();
                }
            }
            // Vibe: a conversation that finished out of sight closes now.
            let shown = tabs.active();
            if lock(&shown.state).host_chrome && tabs.close_idle() {
                save_tabs(&tabs);
                refresh_sessions(&shown.state, &tabs);
                renderer.mark(Change::Full);
            }
            }
        });
    }

    /// Finding `claude` asks the login shell and reads `claude --help`
    /// (up to a few seconds on a slow shell): never on the message loop.
    /// Checks in the background whether Antigravity and Makelar can run
    /// (finding agy and grok, the sign-in, the connection's key), for the
    /// picker in every tab.
    fn check_engines(&self) {
        let (data_dir, workspace) = {
            let s = lock(&self.state);
            (s.data_dir.clone(), s.workspace.clone())
        };
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        std::thread::spawn(move || run_engine_checks(data_dir.as_deref(), workspace.as_deref(), &tabs, &renderer));
    }

    /// Keeps what was picked (`engines.json`), in every tab.
    fn save_choice(&self, change: impl FnOnce(&mut engine::choice::Choice)) {
        let Some(dir) = lock(&self.state).data_dir.clone() else { return };
        let mut choice = engine::choice::Choice::load(Path::new(&dir));
        change(&mut choice);
        if let Err(e) = choice.save(Path::new(&dir)) {
            eprintln!("makelar-code: can't save the engine choice: {e}");
        }
        for conv in self.tabs.all() {
            let mut s = lock(&conv.state);
            if let Some(kind) = choice.engine {
                s.default_engine = kind;
            }
            if let Some(model) = &choice.claude_model {
                s.chosen_model = model.clone();
            }
            if let Some(effort) = &choice.claude_effort {
                s.chosen_effort = effort.clone();
            }
            if let Some(model) = &choice.antigravity_model {
                s.antigravity_model = model.clone();
            }
            if let Some(effort) = &choice.antigravity_effort {
                s.antigravity_effort = effort.clone();
            }
            if let Some(model) = &choice.codex_model {
                s.codex_model = model.clone();
            }
            s.acp_models = choice.acp_models.clone();
            s.context_tip_at = choice.context_tip;
            s.antigravity_window = choice.antigravity_window;
            if let Some(to) = choice.failover_engine() {
                s.failover_engine = to;
            }
        }
    }

    /// `kind` runs new conversations from now on, and this one: this tab
    /// when it has none yet, else a new tab (a conversation keeps its engine).
    fn choose_engine(&mut self, kind: EngineKind, ui: &mut Ui) {
        self.save_choice(|c| c.engine = Some(kind));
        let (empty, current) = {
            let s = lock(&self.state);
            (s.items.is_empty() && s.session_id.is_none() && !s.running, s.engine)
        };
        if empty {
            if current != kind {
                lock(&self.session).take();
                lock(&self.state).set_engine(kind);
            }
        } else {
            let mut tab = lock(&self.state).for_new_tab();
            tab.set_engine(kind);
            let mut reused = false;
            let all = self.tabs.all();
            if all.len() >= tabs::MAX_TABS {
                // All tabs are full: reuse an existing idle empty tab (preferring
                // one already on `kind`) so switching engines from Settings works.
                let is_empty = |c: &Conv| {
                    let s = lock(&c.state);
                    s.items.is_empty() && s.session_id.is_none() && !s.running
                };
                let reuse = all
                    .iter()
                    .position(|c| is_empty(c) && lock(&c.state).engine == kind)
                    .or_else(|| all.iter().position(is_empty));
                if let Some(conv) = reuse.and_then(|n| self.tabs.select(n)) {
                    {
                        let mut s = lock(&conv.state);
                        if s.engine != kind {
                            lock(&conv.session).take();
                            s.set_engine(kind);
                        }
                    }
                    self.show(conv);
                    reused = true;
                }
            }
            if !reused {
                self.open_tab(tab);
            }
        }
        self.refresh_engine_info();
        ui.set_value("engine_choice", kind.id());
    }

    /// What Settings shows about Antigravity and Makelar: each has its tab
    /// there, whatever engine the shown conversation runs on.
    /// Antigravity's Google sign-in: agy opens Google's page in the
    /// browser; once it's done, every tab's engine check runs again.
    fn agy_sign_in(&self) {
        if antigravity::agy::check_auth_status().is_authenticated {
            lock(&self.state).settings_message = Some(("Antigravity is already signed in.".into(), false));
            self.check_engines();
            return;
        }
        if let Some(old) = lock(&self.agy_login).take() {
            old.cancel();
        }
        // No download here (the UI thread): the engine check gets agy first.
        let install = match crate::engine::agy_install::find() {
            Ok(install) => install,
            Err(why) => {
                lock(&self.state).settings_message = Some((format!("{why}. Install it from antigravity.google/cli, then try again."), true));
                return;
            }
        };
        let say = |tabs: &Tabs, text: String, is_error: bool| {
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                s.settings_message = Some((text.clone(), is_error));
                s.agy_sign_in_url = None;
            }
        };
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        let (tabs2, renderer2, slot) = (self.tabs.clone(), self.renderer.clone(), self.agy_login.clone());
        let (data_dir, workspace) = {
            let s = lock(&self.state);
            (s.data_dir.clone(), s.workspace.clone())
        };
        let started = antigravity::agy::BrowserLogin::start(
            &install,
            move |url| {
                for conv in tabs.all() {
                    let mut s = lock(&conv.state);
                    s.agy_sign_in_url = Some(url.clone());
                    s.settings_message = None;
                }
                renderer.mark(Change::Full);
            },
            move |auth| {
                lock(&slot).take();
                if auth.is_authenticated {
                    let who = auth.account_email.unwrap_or(auth.details);
                    say(&tabs2, format!("Signed in to Antigravity as {who}."), false);
                } else {
                    say(&tabs2, "Signing in didn't finish: Antigravity waits one minute for Google's code. Press Sign In with Google… to try again.".into(), true);
                }
                run_engine_checks(data_dir.as_deref(), workspace.as_deref(), &tabs2, &renderer2);
            },
        );
        let mut s = lock(&self.state);
        match started {
            Ok(login) => {
                *lock(&self.agy_login) = Some(login);
                s.settings_message = Some(("Opening Google's sign-in page in your browser…".into(), false));
            }
            Err(e) => s.settings_message = Some((format!("Couldn't start signing in: {e}"), true)),
        }
    }

    /// Signs Antigravity out (agy's own /logout), then checks again.
    fn agy_sign_out(&self) {
        let Ok(install) = crate::engine::agy_install::find() else { return };
        if let Some(login) = lock(&self.agy_login).take() {
            login.cancel();
        }
        // A running conversation keeps its sign-in: end it first.
        if lock(&self.state).engine == EngineKind::Antigravity && !lock(&self.state).running {
            lock(&self.session).take();
        }
        lock(&self.state).settings_message = Some(("Signing out of Antigravity…".into(), false));
        let (data_dir, workspace) = {
            let s = lock(&self.state);
            (s.data_dir.clone(), s.workspace.clone())
        };
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let message = match antigravity::agy::sign_out(&install) {
                Ok(()) => ("Signed out of Antigravity.".to_string(), false),
                Err(e) => (e, true),
            };
            for conv in tabs.all() {
                lock(&conv.state).settings_message = Some(message.clone());
            }
            run_engine_checks(data_dir.as_deref(), workspace.as_deref(), &tabs, &renderer);
        });
    }

    fn refresh_engine_info(&self) {
        let mut s = lock(&self.state);
        let ws = s.workspace.clone();
        let dir = s.data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d)));
        s.makelar_settings = dir.as_deref().map(|d| agent_backends::settings::Settings::load(Some(d), ws.as_deref()));
        s.agy_settings = Some(antigravity::settings::AntigravitySettings::load(ws.as_deref()));
        s.agy_skills = antigravity::skills::list(ws.as_deref().map(Path::new));
        s.agy_api_key = engine::agy_key::get().is_some();
    }

    /// Settings ▸ Antigravity ▸ Usage: asks agy for the quota and credits
    /// (a few seconds), for every tab.
    fn refresh_agy_usage(&self) {
        {
            let mut s = lock(&self.state);
            if s.agy_usage_loading {
                return;
            }
            s.agy_usage_loading = true;
        }
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let usage = engine::agy_install::locate().and_then(|install| antigravity::usage::fetch(&install));
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                s.agy_usage = Some(usage.clone());
                s.agy_usage_loading = false;
            }
            renderer.mark(Change::Full);
        });
    }

    /// Asks every engine set up here for its plan limits (Plan & Usage):
    /// at most once a minute unless `force`; Antigravity's too.
    fn refresh_engine_limits(&self, force: bool) {
        let (data, ws) = {
            let mut s = lock(&self.state);
            if s.engine_limits_loading || (!force && s.engine_limits.is_some() && crate::session_meta::now() < s.engine_limits_at + 60) {
                return;
            }
            s.engine_limits_loading = true;
            (s.data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d))), s.workspace.clone())
        };
        if force || lock(&self.state).agy_usage.is_none() {
            self.refresh_agy_usage();
        }
        let (tabs, renderer) = (self.tabs.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let limits = engine_limits::fetch_all(data, ws);
            let at = crate::session_meta::now();
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                s.engine_limits = Some(limits.clone());
                s.engine_limits_at = at;
                s.engine_limits_loading = false;
            }
            renderer.mark(Change::Full);
        });
    }

    /// Changes Makelar's settings and saves them where Makelar keeps them;
    /// the next message starts it on them, continuing the conversation.
    fn change_makelar(&self, ui: &mut Ui, change: impl FnOnce(&mut agent_backends::settings::Settings) -> Result<String, String>) {
        let (dir, ws) = {
            let s = lock(&self.state);
            (s.data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d))), s.workspace.clone())
        };
        let Some(dir) = dir else { return };
        let mut settings = agent_backends::settings::Settings::load(Some(&dir), ws.as_deref());
        let outcome = change(&mut settings);
        if outcome.is_ok() {
            settings.save(Some(&dir));
            let form = engine::makelar_setup::form_for(&settings);
            ui.set_value("mk_name", form.name.as_str());
            ui.set_value("mk_api_type", form.api_type.as_str());
            ui.set_value("mk_base_url", form.base_url.as_str());
            ui.set_value("mk_model", form.model.as_str());
            ui.set_value("mk_api_key", "");
        }
        {
            let mut s = lock(&self.state);
            s.settings_message = Some(match outcome {
                Ok(done) => (done, false),
                Err(e) => (e, true),
            });
            if s.engine == EngineKind::Makelar {
                if s.running {
                    s.restart_needed = true;
                } else {
                    drop(s);
                    lock(&self.session).take();
                }
            }
        }
        // Every tab on Makelar starts on them from its next message.
        for conv in self.tabs.all() {
            let mut s = lock(&conv.state);
            if s.engine == EngineKind::Makelar {
                s.restart_needed = true;
            }
        }
        self.refresh_engine_info();
        self.check_engines();
    }

    /// Changes Antigravity's access settings (`~/.gemini/…` and the
    /// workspace's `.gemini/settings.json`, as its own panel did).
    fn change_agy(&self, change: impl FnOnce(&mut antigravity::settings::AntigravitySettings)) {
        let ws = lock(&self.state).workspace.clone();
        let mut settings = antigravity::settings::AntigravitySettings::load(ws.as_deref());
        change(&mut settings);
        let message = match settings.save(ws.as_deref()) {
            Ok(()) => ("Saved. Applies from the next message.".to_string(), false),
            Err(e) => (format!("Couldn't save Antigravity's settings: {e}"), true),
        };
        lock(&self.state).settings_message = Some(message);
        if lock(&self.state).engine == EngineKind::Antigravity && !lock(&self.state).running {
            lock(&self.session).take();
        }
        self.refresh_engine_info();
        self.check_engines();
    }

    /// A Gemini API key saved or removed: the next message starts agy on it.
    fn agy_key_changed(&self, outcome: Result<String, String>) {
        let message = match outcome {
            Ok(text) => (text, false),
            Err(e) => (e, true),
        };
        {
            let mut s = lock(&self.state);
            s.settings_message = Some(message);
            if s.engine == EngineKind::Antigravity && !s.running {
                drop(s);
                lock(&self.session).take();
            }
        }
        self.refresh_engine_info();
        self.check_engines();
    }

    fn locate_in_background(&self) {
        let shared = self.shared();
        let (install, tabs, renderer, settings) = (self.install.clone(), self.tabs.clone(), self.renderer.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let custom_path = lock(&settings).custom_path.clone();
            let found = claude::locate_with_custom(custom_path.as_deref());
            let auth = claude::check_auth_status(found.as_ref().ok());
            let quota = claude::fetch_quota_status(&auth);
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                match &found {
                    Ok(i) => {
                        s.unavailable = None;
                        s.effort_levels = i.effort.levels();
                        s.set_available_modes(i.permission_modes.clone());
                    }
                    Err(reason) => s.unavailable = Some(reason.clone()),
                }
                s.auth_status = auth.clone();
                s.quota = quota.clone();
            }
            *lock(&install) = found.ok();
            renderer.mark(Change::Full);
            // Settings opened before Claude Code was found: read them now.
            let shown = Shared { conv: tabs.active(), ..shared };
            if lock(&shown.conv.state).settings_open {
                shown.refresh_live_config();
                renderer.mark(Change::Full);
            }
            continue_interrupted_turns(&shown);
            load_commands(&install, &tabs, &renderer);
        });
    }

    /// The running session, started when needed (see `Shared::ensure_session`).
    fn ensure_session(&mut self) -> bool {
        self.shared().ensure_session()
    }

    fn shared(&self) -> Shared {
        Shared {
            conv: Conv { state: self.state.clone(), session: self.session.clone(), last_activity: self.last_activity.clone() },
            tabs: self.tabs.clone(),
            install: self.install.clone(),
            settings: self.settings.clone(),
            renderer: self.renderer.clone(),
        }
    }

    /// Runs `f` on `conv` as if it were shown (an answer that belongs to
    /// another tab), then returns to the shown one.
    fn on_conv<R>(&mut self, conv: Conv, f: impl FnOnce(&mut Self) -> R) -> R {
        let shown = Conv { state: self.state.clone(), session: self.session.clone(), last_activity: self.last_activity.clone() };
        self.state = conv.state;
        self.session = conv.session;
        self.last_activity = conv.last_activity;
        let result = f(self);
        self.state = shown.state;
        self.session = shown.session;
        self.last_activity = shown.last_activity;
        result
    }

    /// A `/goal` command, or the Goal bar's buttons.
    fn goal_command(&mut self, cmd: Result<goal::Command, String>, ui: &mut Ui) {
        let note = |s: &mut State, text: String, is_error: bool| {
            s.push(ItemKind::Notice { text, is_error });
        };
        match cmd {
            Err(e) => note(&mut lock(&self.state), e, true),
            Ok(goal::Command::Show) => {
                let mut s = lock(&self.state);
                let text = match &s.goal {
                    Some(g) => format!("Goal: {} ({}){}", g.objective, g.status(), g.check.as_deref().map(|c| format!(" · checked with `{c}`")).unwrap_or_default()),
                    None => "No goal. Set one: /goal all tests pass --check \"cargo test\"".into(),
                };
                note(&mut s, text, false);
            }
            Ok(goal::Command::Pause) => {
                let mut s = lock(&self.state);
                if let Some(g) = s.goal.as_mut() {
                    g.paused = true;
                }
            }
            Ok(goal::Command::Clear) => {
                let mut s = lock(&self.state);
                if s.goal.take().is_some() {
                    note(&mut s, "Goal cleared.".into(), false);
                }
            }
            Ok(goal::Command::Resume) => {
                let follow = {
                    let mut s = lock(&self.state);
                    let running = s.running;
                    match s.goal.as_mut() {
                        Some(g) => {
                            g.paused = false;
                            (!running).then(|| g.follow_up("resumed after a pause"))
                        }
                        None => None,
                    }
                };
                if let Some(text) = follow {
                    return self.send(text, ui);
                }
            }
            Ok(goal::Command::Set(g)) => {
                let opening = g.opening();
                {
                    let mut s = lock(&self.state);
                    let how = g.check.as_deref().map(|c| format!("until `{c}` passes")).unwrap_or_else(|| "until it says it's met".into());
                    note(&mut s, format!("Goal set: {} — it keeps going {how}, at most {} turns. Stop pauses it.", g.objective, g.max), false);
                    s.goal = Some(g);
                }
                return self.send(opening, ui);
            }
        }
        self.renderer.mark(Change::Full);
    }

    fn send(&mut self, text: String, ui: &mut Ui) {
        lock(&self.state).suggestion = None;
        let trimmed = text.trim();
        let current_engine = lock(&self.state).engine;
        // `/tree` Non-Destructive Session Tree navigator & `/tree label <name>` bookmark.
        if trimmed == "/tree" || trimmed.starts_with("/tree ") {
            ui.set_value("input", "");
            let arg = trimmed.strip_prefix("/tree").unwrap_or_default().trim();
            let mut s = lock(&self.state);
            if let Some(label) = arg.strip_prefix("label ").map(str::trim).filter(|l| !l.is_empty()) {
                if let Some(leaf) = s.session_tree.active_leaf.clone() {
                    if s.session_tree.set_label(&leaf, label) {
                        if let (Some(dir), Some(sid)) = (s.data_dir.as_deref(), s.session_id.as_deref()) {
                            let path = session_tree::SessionTree::store_path(Path::new(dir), sid);
                            let _ = s.session_tree.save(&path);
                        }
                        s.push(ItemKind::Notice {
                            text: format!("Bookmarked session tree node `{leaf}` as “{label}”."),
                            is_error: false,
                        });
                    }
                } else {
                    s.push(ItemKind::Notice {
                        text: "No turns in the session tree yet to label.".into(),
                        is_error: false,
                    });
                }
            } else {
                s.tree_open = true;
                s.swarm_open = false;
                s.customize_open = false;
                s.settings_open = false;
            }
            return;
        }
        // `/reload` Hot-reload extensions, skills, rules, hooks & sandbox.
        if trimmed == "/reload" || trimmed.starts_with("/reload ") {
            ui.set_value("input", "");
            self.hot_reload_harness();
            return;
        }
        // `/daemon` Headless daemon client & OS background service control.
        if trimmed == "/daemon" || trimmed.starts_with("/daemon ") {
            ui.set_value("input", "");
            self.handle_daemon_command(trimmed.strip_prefix("/daemon").unwrap_or_default().trim());
            return;
        }
        // `/share` Clean transcript exporter with vault + secret redaction.
        if trimmed == "/share" || trimmed.starts_with("/share ") {
            ui.set_value("input", "");
            self.handle_share_command(trimmed.strip_prefix("/share").unwrap_or_default().trim());
            return;
        }
        // `/workflow` DAG runner.
        if current_engine != EngineKind::Claude && (trimmed == "/workflow" || trimmed.starts_with("/workflow ")) {
            ui.set_value("input", "");
            self.handle_workflow_command(trimmed.strip_prefix("/workflow").unwrap_or_default().trim());
            return;
        }
        // `/swarm <goal>` Cross-Engine Swarm launcher.
        let text = if current_engine != EngineKind::Claude && (trimmed == "/swarm" || trimmed.starts_with("/swarm ")) {
            let goal = trimmed.strip_prefix("/swarm").unwrap_or_default().trim();
            if goal.is_empty() {
                lock(&self.state).push(ItemKind::Notice {
                    text: "Usage: `/swarm <goal>` — starts a cross-engine Swarm board with parallel workers.".into(),
                    is_error: false,
                });
                ui.set_value("input", "");
                return;
            }
            match self.start_swarm_board(goal) {
                Ok(prompt) => prompt,
                Err(e) => {
                    lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                    ui.set_value("input", "");
                    return;
                }
            }
        } else {
            text
        };
        let (running, queues) = {
            let s = lock(&self.state);
            (s.running, s.caps.queue)
        };
        let draining = lock(&self.state).drain_queue;
        if running && queues && !draining {
            return self.queue_message(text, ui);
        }
        if running {
            // An engine that can't take a message mid-turn: it waits above
            // the composer here and goes out when the turn ends.
            let images = std::mem::take(&mut lock(&self.state).pending_images);
            lock(&self.state).queued.push(Queued { uuid: events::new_uuid(), text, images });
            ui.set_value("input", "");
            return;
        }
        {
            let mut s = lock(&self.state);
            if s.worktree_auto && s.session_cwd.is_none() {
                s.worktree_hint = Some(text.clone());
            }
        }
        if !self.ensure_session() {
            return;
        }
        *lock(&self.last_activity) = Instant::now();
        let images = lock(&self.state).pending_images.clone();
        let prepared = image::prepare_images(&images);
        let cp = checkpoint::create_checkpoint(lock(&self.state).workspace.as_deref().map(std::path::Path::new));
        {
            let mut s = lock(&self.state);
            let ord = Some(s.items.iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).count());
            s.session_tree.append("user", &text, ord);
            s.begin_turn(text.clone(), images, Some(cp));
        }
        let msg = {
            let mut s = lock(&self.state);
            let mut prompt = s.engine_prompt(&text);
            if !s.memory_injected && !cfg!(test) {
                s.memory_injected = true;
                let mem = memory::build_full_preamble(
                    s.workspace.as_deref().map(Path::new),
                    s.engine != EngineKind::Claude,
                    &[],
                    &s.disabled_skills,
                    &s.disabled_rules,
                );
                if !mem.is_empty() {
                    prompt = format!("{mem}\n\n{prompt}");
                }
            }
            Op::prompt(&s.take_seeded(prompt), &prepared)
        };
        let sent = lock(&self.session).as_ref().map(|engine| engine.send(&msg));
        if let Some(Err(e)) = sent {
            let mut s = lock(&self.state);
            s.running = false;
            let who = s.engine.label();
            s.push(ItemKind::Notice { text: format!("Couldn't reach {who}: {e}"), is_error: true });
        }
        ui.set_value("input", "");
    }

    /// Hot-reloads extensions, skills, rules, hooks, and sandbox policies
    /// without restarting Korupsi.
    fn hot_reload_harness(&mut self) {
        self.refresh_customize();
        let ws = lock(&self.state).session_cwd.clone().or_else(|| lock(&self.state).workspace.clone());
        let bus = agent_runtime::ext::ExtensionBus::discover_and_load(ws.as_deref().map(Path::new));
        let summary = bus.summary();
        if !lock(&self.state).running {
            lock(&self.session).take();
        }
        let ext_info = if summary.is_empty() {
            "0 extensions".to_string()
        } else {
            summary
                .iter()
                .map(|(n, st, t)| format!("{n} ({st}, {t} tools)"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (skills_n, rules_n, hooks_n) = {
            let s = lock(&self.state);
            (s.custom_index.skills.len(), s.custom_index.rules.len(), s.cross_hooks.entries.len())
        };
        lock(&self.state).push(ItemKind::Notice {
            text: format!("Reloaded harness: {skills_n} skill(s), {rules_n} rule(s), {hooks_n} hook(s), extensions: {ext_info}."),
            is_error: false,
        });
    }

    /// Starts a Cross-Engine Swarm board on this tab and
    /// returns the coordinator prompt to send to the engine.
    fn start_swarm_board(&mut self, goal: &str) -> Result<String, String> {
        let (dir, ws, sandbox_policy) = {
            let s = lock(&self.state);
            (s.data_dir.clone(), s.session_cwd.clone().or_else(|| s.workspace.clone()), s.sandbox_policy.clone())
        };
        let data_dir = dir.ok_or("Swarm needs the plugin's data folder.")?;
        let cwd = ws.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let makelar_data = engine::makelar::data_dir(Path::new(&data_dir));
        let settings = agent_backends::settings::Settings::load(Some(&makelar_data), ws.as_deref());
        let exec = engine::runtime::api_endpoint(&settings)
            .ok()
            .map(|ep| engine::runtime::build_cross_engine_executor(ep, Some(sandbox_policy)));
        let board = agent_runtime::swarm::SwarmBoard::create(Path::new(&data_dir), goal, cwd, exec)?;
        {
            let mut s = lock(&self.state);
            s.swarm_board = Some(board);
            s.push(ItemKind::Notice {
                text: format!("Started Cross-Engine Swarm for “{goal}”. Open the Swarm button in the header to monitor workers & merge branches."),
                is_error: false,
            });
        }
        // Restart idle API session so `swarm_*` tools are registered with the engine.
        if !lock(&self.state).running {
            lock(&self.session).take();
        }
        Ok(format!(
            "You are the Coordinator of a Cross-Engine Swarm.\nGoal: {goal}\n\nUse `swarm_add` (with `workspace: \"worktree\"` for parallel editors, and optional `engine`/`model` overrides) to delegate slices to named workers, `swarm_status` to check progress, and `swarm_post` to coordinate. Summarize results when all workers complete."
        ))
    }

    /// `/boost`: the task in a new worktree, worker and
    /// challenger on two engines, the verdict from `--check` and a
    /// read-only judge; a summary card in the chat at the end.
    fn boost_command(&mut self, typed: &str, args: Result<boost::Args, String>) {
        let fail = |this: &Self, text: String| {
            lock(&this.state).push(ItemKind::Notice { text, is_error: true });
        };
        let args = match args {
            Ok(a) => a,
            Err(e) => return fail(self, e),
        };
        let (ws, dir, sandbox_policy, chat, busy) = {
            let s = lock(&self.state);
            (s.session_cwd.clone().or_else(|| s.workspace.clone()), s.data_dir.clone(), s.sandbox_policy.clone(), s.engine.id(), s.running || s.workflow.is_some())
        };
        if busy {
            return fail(self, "Wait for this turn (or the workflow running) to finish, then /boost.".into());
        }
        let Some(ws) = ws else { return fail(self, "/boost needs a folder.".into()) };
        // Who can take part.
        let claude = lock(&self.install).clone().map_or_else(claude::locate, Ok).ok();
        let codex = agent_runtime::codex::locate(None).is_ok();
        let endpoint = dir.as_deref().and_then(|d| {
            let settings = agent_backends::settings::Settings::load(Some(&engine::makelar::data_dir(Path::new(d))), Some(&ws));
            engine::runtime::api_endpoint(&settings).ok()
        });
        let mut available = Vec::new();
        if claude.is_some() {
            available.push("claude");
        }
        if codex {
            available.push("codex");
        }
        if endpoint.is_some() {
            available.push("api");
        }
        let (worker, challenger) = match boost::pick_engines(&args, &chat, &available) {
            Ok(e) => e,
            Err(e) => return fail(self, e),
        };
        // Its own worktree, so the folder stays as it is.
        let name = format!("boost-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        let made = match worktree::create(Path::new(&ws), &name, &settings::worktree_config(Some(&ws))) {
            Ok(m) => m,
            Err(e) => return fail(self, format!("/boost works in a new git worktree: {e}")),
        };
        let wt = made.dir;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        {
            let mut s = lock(&self.state);
            s.workflow = Some(background::WorkflowRun { name: format!("boost · {worker} vs {challenger}"), cancel: cancel.clone() });
            s.begin_turn(typed.trim().to_owned(), Vec::new(), None);
        }
        self.renderer.mark(Change::Full);
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let api = endpoint.map(|ep| engine::runtime::build_cross_engine_executor(ep, Some(sandbox_policy)));
            let stage = |role: boost::Role, engine: &str, prompt: &str| -> Result<String, String> {
                match engine {
                    "claude" => {
                        let install = claude.as_ref().ok_or("Claude Code isn't installed.")?;
                        let extra: &[&str] = if role.writes() { &["--permission-mode", "acceptEdits"] } else { &["--tools", side_chat::TOOLS] };
                        textgen::claude_run(install, &wt, "", prompt, boost::STAGE_TIMEOUT, extra, Some(&cancel))
                    }
                    "codex" => engine::runtime::run_codex_once(prompt, "", &wt, !role.writes(), &cancel, Arc::new(|_| {})),
                    _ => {
                        let exec = api.as_ref().ok_or("No API connection.")?;
                        let spec = agent_runtime::subagent::SubagentSpec {
                            role: format!("Boost {}", role.title()),
                            prompt: prompt.to_owned(),
                            engine: None,
                            model: None,
                            workspace_mode: agent_runtime::subagent::WorkspaceMode::Inherit,
                            read_only: !role.writes(),
                            wait: true,
                        };
                        exec(&spec, &wt, &cancel, Arc::new(|_| {}))
                    }
                }
            };
            let check = |cmd: &str| goal::run_check(cmd, &wt, Duration::from_secs(600));
            let rounds = args.rounds;
            let progress = |round: u32, role: boost::Role| {
                let todos: Vec<events::Todo> = (1..=rounds)
                    .flat_map(|r| [boost::Role::Worker, boost::Role::Challenger, boost::Role::Judge].map(move |x| (r, x)))
                    .filter(|(r, _)| *r <= round)
                    .map(|(r, x)| {
                        let status = if (r, x) == (round, role) { events::TodoStatus::InProgress } else { events::TodoStatus::Completed };
                        events::Todo { content: format!("Round {r}: {}", x.title()), active_form: format!("Round {r}: {}…", x.title()), status }
                    })
                    .collect();
                lock(&state).apply(events::Event::Todos(todos));
                renderer.mark(Change::Full);
            };
            let result = boost::run(&args, (&worker, &challenger), &stage, &check, &progress, &cancel);
            let diffstat = {
                let git = |a: &[&str]| std::process::Command::new("git").args(a).current_dir(&wt).output().ok();
                let _ = git(&["add", "-A"]);
                git(&["diff", "--cached", "--stat", "HEAD"]).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
            };
            let branch = worktree::branch(&wt);
            let mut s = lock(&state);
            s.workflow = None;
            match result {
                Ok(outcome) => {
                    s.apply(events::Event::Text(boost::report(&args, (&worker, &challenger), &outcome, &wt, branch.as_deref(), &diffstat)));
                    s.apply(events::Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
                }
                Err(e) => {
                    s.apply(events::Event::Result { is_error: true, text: format!("{e} The worktree stays at {}.", wt.display()), cost_usd: None, duration_ms: None, context_window: None });
                }
            }
            drop(s);
            renderer.mark(Change::Full);
        });
    }

    /// Lists or executes a multi-stage workflow DAG.
    fn handle_workflow_command(&mut self, args: &str) {
        let (ws, dir, sandbox_policy) = {
            let s = lock(&self.state);
            (s.session_cwd.clone().or_else(|| s.workspace.clone()), s.data_dir.clone(), s.sandbox_policy.clone())
        };
        let workflows = agent_runtime::workflow::discover_workflows(ws.as_deref().map(Path::new));
        if args.is_empty() {
            let list: String = workflows
                .iter()
                .map(|w| format!("- `/workflow {}` — {}", w.name, w.description))
                .collect::<Vec<_>>()
                .join("\n");
            lock(&self.state).push(ItemKind::Notice {
                text: format!("Available Workflows:\n{list}"),
                is_error: false,
            });
            return;
        }
        let (name, input) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        let Some(spec) = workflows.into_iter().find(|w| w.name.eq_ignore_ascii_case(name)) else {
            lock(&self.state).push(ItemKind::Notice {
                text: format!("Unknown workflow `{name}`. Type `/workflow` to list available workflows."),
                is_error: true,
            });
            return;
        };
        let Some(data_dir) = dir else {
            lock(&self.state).push(ItemKind::Notice { text: "Workflow runner needs the plugin's data folder.".into(), is_error: true });
            return;
        };
        let makelar_data = engine::makelar::data_dir(Path::new(&data_dir));
        let settings = agent_backends::settings::Settings::load(Some(&makelar_data), ws.as_deref());
        let endpoint = match engine::runtime::api_endpoint(&settings) {
            Ok(ep) => ep,
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice { text: format!("Workflow runner needs a configured API connection: {e}"), is_error: true });
                return;
            }
        };
        let cwd = ws.as_deref().map(std::path::PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let cross_exec = engine::runtime::build_cross_engine_executor(endpoint, Some(sandbox_policy));
        let step_exec: agent_runtime::workflow::WorkflowStepExecutor = Arc::new(move |prompt, eng, mdl, read_only, cancel| {
            cross_exec(
                &agent_runtime::subagent::SubagentSpec {
                    role: "Workflow Stage".into(),
                    prompt: prompt.to_string(),
                    engine: eng.map(str::to_string),
                    model: mdl.map(str::to_string),
                    workspace_mode: agent_runtime::subagent::WorkspaceMode::Inherit,
                    read_only,
                    wait: true,
                },
                &cwd,
                cancel,
                Arc::new(|_| {}),
            )
        });
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        let user_input = input.trim().to_string();
        {
            let mut s = lock(&state);
            s.begin_turn(format!("/workflow {} {}", spec.name, user_input), Vec::new(), None);
        }
        renderer.mark(Change::Full);
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        lock(&state).workflow = Some(background::WorkflowRun { name: spec.name.clone(), cancel: cancel.clone() });
        std::thread::spawn(move || {
            let st_ev = Arc::clone(&state);
            let ren_ev = renderer.clone();
            let on_ev: Arc<dyn Fn(events::Event) + Send + Sync> = Arc::new(move |e| {
                lock(&st_ev).apply(e);
                ren_ev.mark(Change::Full);
            });
            let result = agent_runtime::workflow::run_workflow(&spec, &user_input, Some(Path::new(&data_dir)), step_exec, None, on_ev, &cancel);
            lock(&state).workflow = None;
            match result {
                Ok(report) => {
                    let mut s = lock(&state);
                    s.apply(events::Event::Text(format!("## Workflow `{}` Completed\n\n{}", report.workflow_name, report.final_output)));
                    s.apply(events::Event::Result { is_error: false, text: String::new(), cost_usd: None, duration_ms: None, context_window: None });
                }
                Err(err) => {
                    let mut s = lock(&state);
                    s.apply(events::Event::Result { is_error: true, text: err, cost_usd: None, duration_ms: None, context_window: None });
                }
            }
            renderer.mark(Change::Full);
        });
    }

    /// A message typed while Claude works goes to Claude Code at once: it
    /// holds it and steers it into the turn at the next step (or starts the
    /// next turn with it). Until then it waits above the composer.
    fn queue_message(&mut self, text: String, ui: &mut Ui) {
        let images = std::mem::take(&mut lock(&self.state).pending_images);
        let prepared = image::prepare_images(&images);
        let uuid = events::new_uuid();
        let msg = Op::Prompt { text: lock(&self.state).engine_prompt(&text), images: prepared, uuid: Some(uuid.clone()) };
        lock(&self.state).queued.push(Queued { uuid: uuid.clone(), text, images });
        *lock(&self.last_activity) = Instant::now();
        let sent = lock(&self.session).as_ref().map(|engine| engine.send(&msg));
        if !matches!(sent, Some(Ok(()))) {
            let mut s = lock(&self.state);
            if let Some(pos) = s.queued.iter().position(|q| q.uuid == uuid) {
                let q = s.queued.remove(pos);
                ui.set_value("input", q.text);
                s.pending_images = q.images;
            }
            let who = s.engine.label();
            s.push(ItemKind::Notice { text: format!("Couldn't queue the message: {who} isn't running."), is_error: true });
            return;
        }
        ui.set_value("input", "");
    }

    /// Send now: queued message `uuid` goes first, and the
    /// turn stops so it goes out at once. From here the queue goes out one
    /// message per turn from the panel (Claude Code's own queue is taken
    /// back: it can't be reordered).
    fn steer_now(&mut self, uuid: &str) {
        let (running, claude) = {
            let mut s = lock(&self.state);
            let Some(pos) = s.queued.iter().position(|q| q.uuid == uuid) else { return };
            let q = s.queued.remove(pos);
            s.queued.insert(0, q);
            let claude = s.take_back_queue();
            (s.running, claude)
        };
        if claude {
            self.flush(false);
        }
        if running {
            if let Some(engine) = lock(&self.session).as_ref() {
                let _ = engine.send(&Op::Interrupt { cancel_queued: claude });
            }
        } else {
            let shared = self.shared();
            std::thread::spawn(move || shared.send_next_queued());
        }
    }

    /// One of the project's actions, in a terminal in the
    /// chat's folder.
    fn run_script(&mut self, n: &str) {
        let (script, cwd) = {
            let s = lock(&self.state);
            (n.parse::<usize>().ok().and_then(|n| s.scripts.get(n).cloned()), s.session_cwd.clone().or_else(|| s.workspace.clone()))
        };
        let (Some(script), Some(cwd)) = (script, cwd) else { return };
        // Stopped on settle, or with a page to open: run here, not in a terminal.
        if script.managed() {
            let dir = Path::new(&cwd);
            let text = match project_actions::start_managed(&script, &project_actions::root_of(dir), dir) {
                Ok(log) => {
                    let mut t = format!("Started “{}”", script.name);
                    if script.stop_on_settle {
                        t.push_str(" (stops when this chat is settled)");
                    }
                    t.push_str(&format!(". Output: [{}]({})", log.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), log.display()));
                    if let Some(url) = &script.preview_url {
                        t.push_str(&format!(" · [Open {url}]({url})"));
                        if script.auto_open_preview {
                            project_actions::open_preview(url);
                        }
                    }
                    (t, false)
                }
                Err(e) => (format!("Couldn't run “{}”: {e}", script.name), true),
            };
            lock(&self.state).push(ItemKind::Notice { text: text.0, is_error: text.1 });
            return;
        }
        if let Err(e) = extras::open_in_terminal(&cwd, &script.command) {
            lock(&self.state).push(ItemKind::Notice { text: format!("Couldn't run “{}”: {e}", script.name), is_error: true });
        }
    }

    /// A chat was settled: its folder's `stopOnSettle` actions
    /// stop and its `runOnSettle` ones run.
    fn on_settled(&self, session: &str) {
        let folder = {
            let s = lock(&self.state);
            let summary = s.sessions.iter().find(|x| x.id == session);
            let open = self.tabs.all().into_iter().find(|c| lock(&c.state).session_id.as_deref() == Some(session)).and_then(|c| lock(&c.state).session_cwd.clone());
            open.or_else(|| summary.and_then(|x| x.worktree.clone())).or_else(|| s.workspace.clone())
        };
        let Some(folder) = folder else { return };
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let dir = Path::new(&folder);
            let root = project_actions::root_of(dir);
            let scripts = project_actions::load(&root);
            let stopped = project_actions::stop_for(dir, &scripts);
            let ran = project_actions::run_settle(&scripts, &root, dir);
            if stopped.is_empty() && ran.is_empty() {
                return;
            }
            let mut text = String::from("Settled:");
            for name in &stopped {
                text.push_str(&format!("\n■ stopped {name}"));
            }
            for (name, result) in &ran {
                match result {
                    Ok(_) => text.push_str(&format!("\n✓ {name}")),
                    Err(e) => text.push_str(&format!("\n✗ {name}: {e}")),
                }
            }
            let failed = ran.iter().any(|(_, r)| r.is_err());
            lock(&state).push(ItemKind::Notice { text, is_error: failed });
            renderer.mark(Change::Full);
        });
    }

    /// The usage-limit bar's buttons.
    fn limit_action(&mut self, action: &str) {
        use crate::state::LimitPlan;
        let now = scheduler::now_secs();
        let resume_now = {
            let mut s = lock(&self.state);
            let Some(mut hold) = s.limit else { return };
            match action {
                "limit_resume" => hold.plan = LimitPlan::Resume,
                "limit_snooze" => hold.plan = LimitPlan::Snooze,
                "limit_offer" => hold.plan = LimitPlan::Offered,
                "limit_now" => hold.resets_at = now,
                _ => {
                    s.limit = None;
                    return;
                }
            }
            s.limit = Some(hold);
            action == "limit_now"
        };
        // Planned: kept across a restart; the bar's other buttons drop it.
        let planned = lock(&self.state).limit.filter(|h| h.plan != LimitPlan::Offered);
        remember_limit(&self.tabs, &self.state, planned);
        if resume_now {
            resume_after_limit(&self.shared());
        }
    }

    /// A note for Claude alone, steered into the turn like a queued message
    /// but not shown as yours.
    fn tell_claude(&mut self, text: &str) {
        let uuid = events::new_uuid();
        lock(&self.state).silent.insert(uuid.clone());
        let msg = Op::Prompt { text: text.to_string(), images: Vec::new(), uuid: Some(uuid) };
        if let Some(engine) = lock(&self.session).as_ref() {
            let _ = engine.send(&msg);
        }
    }

    /// Sends what the state has queued for the session (starting it when
    /// `start` and there's none).
    fn flush(&mut self, start: bool) {
        if start && lock(&self.install).is_some() && !lock(&self.state).outbox.is_empty() {
            self.ensure_session();
        }
        flush_outbox(&self.state, &self.session);
    }

    /// Reads the MCP servers and permission rules from the session (started
    /// for it if needed: Claude Code knows them, the files don't say all).
    fn refresh_live_config(&mut self) {
        self.shared().refresh_live_config();
    }

    /// History ▸ Cloud: the account's cloud sessions, on a thread.
    fn load_remote_sessions(&self) {
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        lock(&state).remote_loading = true;
        std::thread::spawn(move || {
            let found = remote::list();
            let mut s = lock(&state);
            s.remote_loading = false;
            match found {
                Ok(list) => {
                    s.remote_sessions = Some(list);
                    s.remote_error = None;
                }
                Err(e) => s.remote_error = Some(e),
            }
            renderer.mark(Change::Full);
        });
    }

    /// Runs a settings-editing subcommand (`edit-sandbox-settings`,
    /// `edit-chrome-settings`), then asks the session for what it changed.
    fn run_settings_edit(&mut self, subcommand: &'static str, input: Result<Value, String>, reread: Control, subtype: &'static str) {
        let input = match input {
            Ok(input) => input,
            Err(e) => return lock(&self.state).settings_message = Some((e, true)),
        };
        let Some(install) = lock(&self.install).clone() else { return };
        self.ensure_session();
        let shared = self.shared();
        let ws = {
            let mut s = lock(&self.state);
            s.settings_message = None;
            s.workspace.clone()
        };
        std::thread::spawn(move || {
            let result = claude::run_json_subcommand(&install, subcommand, &input, ws.as_deref());
            {
                let mut s = lock(&shared.conv.state);
                match result {
                    Ok(_) => {
                        let msg = s.control(reread, serde_json::json!({ "subtype": subtype }));
                        s.outbox.push(msg);
                    }
                    Err(e) => s.settings_message = Some((e, true)),
                }
            }
            flush_outbox(&shared.conv.state, &shared.conv.session);
            shared.renderer.mark(Change::Full);
        });
    }

    /// Claude Design: signed in or not (`design-login --status`).
    fn design_status(&self) {
        let Some(install) = lock(&self.install).clone() else { return };
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        let ws = lock(&state).workspace.clone();
        std::thread::spawn(move || {
            let args = ["design-login", "--json", "--status"].map(String::from);
            let out = claude::run_args(&install, &args, ws.as_deref(), Duration::from_secs(20));
            let signed_in = out.ok().and_then(|o| serde_json::from_str::<Value>(o.trim().lines().last()?).ok()).and_then(|v| v["signed_in"].as_bool());
            lock(&state).design_signed_in = signed_in;
            renderer.mark(Change::Full);
        });
    }

    /// Claude Design: opens its sign-in page; a code pasted in Settings
    /// goes to the sign-in, which reports how it ended.
    fn design_sign_in(&mut self) {
        let Some(install) = lock(&self.install).clone() else { return };
        let ws = lock(&self.state).workspace.clone();
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        let (state2, renderer2, slot) = (self.state.clone(), self.renderer.clone(), self.design_login.clone());
        let started = claude::design_login(
            &install,
            ws.as_deref(),
            move |url, manual| {
                korupsi_plugin_sdk::sys::open_url(&url);
                lock(&state).design_url = Some(manual);
                renderer.mark(Change::Full);
            },
            move |ok, message| {
                lock(&slot).take();
                let mut s = lock(&state2);
                s.design_url = None;
                s.design_signed_in = Some(ok);
                s.settings_message = Some(if ok {
                    ("Signed in to Claude Design.".into(), false)
                } else {
                    (if message.is_empty() { "Claude Design sign-in didn't finish.".into() } else { message }, true)
                });
                renderer2.mark(Change::Full);
            },
        );
        match started {
            Ok(stdin) => *lock(&self.design_login) = Some(stdin),
            Err(e) => lock(&self.state).settings_message = Some((e, true)),
        }
    }

    /// Every file Claude changed in this conversation (or since user item
    /// `from`), before against now, in one review.
    /// Runs a git job (merge, push, worktree removal) off the message
    /// thread, one at a time and not during a turn; what it says becomes a
    /// notice.
    fn git_job(&self, job: impl FnOnce() -> Result<String, String> + Send + 'static) {
        {
            let mut s = lock(&self.state);
            if s.git_busy {
                return;
            }
            if s.running {
                let who = s.engine.agent_name();
                s.push(ItemKind::Notice { text: format!("Wait until {who} has finished this turn."), is_error: false });
                return;
            }
            s.git_busy = true;
        }
        let (state, renderer, tabs) = (self.state.clone(), self.renderer.clone(), self.tabs.clone());
        std::thread::spawn(move || {
            let result = job();
            refresh_branch(&state);
            let mut s = lock(&state);
            s.git_busy = false;
            match result {
                Ok(text) => s.push(ItemKind::Notice { text, is_error: false }),
                Err(text) => s.push(ItemKind::Notice { text, is_error: true }),
            };
            drop(s);
            renderer.mark(Change::Full);
            refresh_worktrees(&tabs, &renderer);
            refresh_changes(&state, &renderer);
        });
    }

    /// Asks, then removes the worktree at `dir` (the sidebar names one even
    /// when no chat works in it). Tabs working there stop and start over in
    /// the workspace.
    fn remove_worktree(&self, dir: String) {
        let Some(ws) = lock(&self.state).workspace.clone() else { return };
        let name = Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let message = match worktree::uncommitted(Path::new(&dir)) {
            0 => "Its folder is deleted. Its branch is deleted too if it's merged, else kept.".to_string(),
            n => format!("It has {n} uncommitted {} that will be lost. Bring them over or push first to keep them.", if n == 1 { "change" } else { "changes" }),
        };
        let (state, tabs, renderer) = (self.state.clone(), self.tabs.clone(), self.renderer.clone());
        korupsi_plugin_sdk::editor::confirm(&format!("Remove the worktree “{name}”?"), &message, &["Remove Worktree", "Cancel"], move |choice| {
            if choice.as_deref() != Some("Remove Worktree") {
                return;
            }
            // Claude Code works in that folder: stop it first.
            let inside: Vec<_> = tabs.all().into_iter().filter(|c| lock(&c.state).session_cwd.as_deref() == Some(dir.as_str())).collect();
            for conv in &inside {
                lock(&conv.session).take();
            }
            let result = worktree::remove(Path::new(&ws), Path::new(&dir));
            if result.is_ok() {
                for conv in &inside {
                    let mut s = lock(&conv.state);
                    // The next message starts a new conversation in the workspace.
                    s.session_cwd = None;
                    s.session_id = None;
                    s.worktree_branch = None;
                }
            }
            let notice = match result {
                Ok(text) if inside.is_empty() => ItemKind::Notice { text, is_error: false },
                Ok(text) => ItemKind::Notice { text: format!("{text} Your next message starts a new conversation in the workspace."), is_error: false },
                Err(text) => ItemKind::Notice { text, is_error: true },
            };
            lock(&state).push(notice);
            refresh_branch(&state);
            refresh_worktrees(&tabs, &renderer);
            renderer.mark(Change::Full);
        });
    }

    fn review_changes(&mut self, from: Option<&str>) {
        let files = lock(&self.state).changed_files(from);
        if files.is_empty() {
            lock(&self.state).push(ItemKind::Notice { text: "No file changes to review.".into(), is_error: false });
            return;
        }
        let title = if from.is_some() { "Changes since this message" } else { "Changes in this conversation" };
        let list: Vec<Value> = files.iter().map(|(path, before, now)| serde_json::json!({ "path": path, "original": before, "proposed": now })).collect();
        let state = self.state.clone();
        korupsi_plugin_sdk::editor::request_with("editor/showDiffs", serde_json::json!({ "title": title, "files": list }), move |reply| {
            if let Err(e) = reply {
                lock(&state).push(ItemKind::Notice { text: format!("Couldn't show the changes: {e}"), is_error: true });
            }
        });
    }

    /// The message with the attached files and folders as @-mentions
    /// (relative to the workspace when inside it); they're sent with it.
    fn with_attached_files(&mut self, text: String) -> String {
        let mut s = lock(&self.state);
        if s.pending_files.is_empty() {
            return text;
        }
        let ws = s.workspace.clone();
        let mut pdf_blocks: Vec<String> = Vec::new();
        let mentions: Vec<String> = std::mem::take(&mut s.pending_files)
            .into_iter()
            .filter_map(|path| {
                let shown = ws
                    .as_deref()
                    .and_then(|w| Path::new(&path).strip_prefix(w).ok())
                    .map(|r| r.to_string_lossy().to_string())
                    .filter(|r| !r.is_empty())
                    .unwrap_or(path.clone());
                if attachment::classify(&path) == attachment::AttachmentKind::Pdf {
                    pdf_blocks.push(attachment::format_pdf_block(Path::new(&path), &shown));
                    return None;
                }
                // Rich previews for CSV/TSV, ZIP, and audio attachments.
                let ext = Path::new(&path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
                if ext == "csv" || ext == "tsv" {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        let sep = if ext == "tsv" { '\t' } else { ',' };
                        let tbl = attachment::format_delimited_preview(&raw, sep, 25);
                        if !tbl.is_empty() {
                            pdf_blocks.push(format!("[{shown} preview]\n{tbl}"));
                        }
                    }
                } else if ext == "zip" {
                    if let Ok(entries) = attachment::preview_zip_entries(Path::new(&path), 40) {
                        if !entries.is_empty() {
                            pdf_blocks.push(format!("[{shown} archive entries]\n{}", entries.join("\n")));
                        }
                    }
                } else if attachment::is_audio_file(&path) {
                    let kb = std::fs::metadata(&path).map(|m| m.len() / 1024).unwrap_or(0);
                    pdf_blocks.push(format!("[Audio attachment: {shown} ({kb} KB)]"));
                }
                let folder = Path::new(&path).is_dir() && !shown.ends_with('/');
                let mention = format!("@{shown}{}", if folder { "/" } else { "" });
                (!text.contains(mention.as_str())).then_some(mention)
            })
            .collect();
        let mut out = text;
        if !mentions.is_empty() {
            out = if out.is_empty() { mentions.join(" ") } else { format!("{out}\n\n{}", mentions.join(" ")) };
        }
        if !pdf_blocks.is_empty() {
            let docs = pdf_blocks.join("\n\n");
            out = if out.is_empty() { docs } else { format!("{out}\n\n{docs}") };
        }
        out
    }

    /// Adds `paths` (files, folders, PDFs, or images) to the next message.
    fn attach_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        let mut s = lock(&self.state);
        for p in paths {
            if p.is_empty() {
                continue;
            }
            if s.caps.images && attachment::classify(p) == attachment::AttachmentKind::Image {
                if !s.pending_images.iter().any(|img| img == p) {
                    s.pending_images.push(p.to_string());
                }
                continue;
            }
            if !s.pending_files.iter().any(|f| f == p) {
                s.pending_files.push(p.to_string());
            }
        }
    }

    /// A control request to the session, which starts if needed.
    fn ask_session(&mut self, kind: Control, request: Value) {
        // Claude Code found, or another engine's session running.
        if lock(&self.install).is_none() && lock(&self.session).is_none() {
            return;
        }
        let msg = lock(&self.state).control(kind, request);
        lock(&self.state).outbox.push(msg);
        self.flush(true);
    }

    /// Another chat in this folder is in a turn: restoring files now could
    /// undo its edits.
    fn folder_busy_elsewhere(&self) -> bool {
        let ws = lock(&self.state).workspace.clone();
        ws.is_some()
            && self.tabs.all().iter().any(|c| {
                !Arc::ptr_eq(&c.state, &self.state) && {
                    let o = lock(&c.state);
                    o.workspace == ws && (o.running || o.background_running() > 0)
                }
            })
    }

    /// The shown tab is working: replacing its conversation would stop its
    /// `claude` (and the turn with it).
    fn busy(&self) -> bool {
        let s = lock(&self.state);
        s.running || s.background_running() > 0
    }

    /// Continue on Another Computer (`/handoff`): the chat and its
    /// unpushed work packed into a file on the Desktop.
    pub(crate) fn handoff_export(&mut self) {
        let (dir, title, engine, session_id, chat_md, running) = {
            let s = lock(&self.state);
            let title = s.conversation_title();
            let md = search_index::export_markdown(&s.items, &title, s.engine.label(), &s.chosen_model);
            (s.worktree_dir().or_else(|| s.workspace.clone()), title, s.engine, s.session_id.clone(), md, s.running)
        };
        let notice = |s: &Mutex<State>, text: String, is_error: bool| {
            lock(s).push(ItemKind::Notice { text, is_error });
        };
        if running {
            return notice(&self.state, "Hand off when this turn has finished.".into(), false);
        }
        let Some(dir) = dir else { return notice(&self.state, "Open a project folder first.".into(), true) };
        let transcript = if engine == EngineKind::Claude { session_id.as_deref().and_then(|id| history::session_file(Path::new(&dir), id)) } else { None };
        notice(&self.state, "Packing this chat and its work…".into(), false);
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let out = handoff::out_dir();
            let result = handoff::export(&handoff::ExportInput {
                dir: Path::new(&dir),
                title: &title,
                engine: &engine.id(),
                session_id: session_id.as_deref(),
                transcript: transcript.as_deref(),
                chat_md: &chat_md,
                out_dir: &out,
            });
            let (text, is_error) = match result {
                Ok(file) => (
                    format!(
                        "Saved [{}]({}). On the other computer, open this project in Korupsi and drop the file into the message box: the chat{} continues there in a new worktree, with the unpushed commits and uncommitted changes.",
                        file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        file.display(),
                        if transcript.is_some() { "" } else { "'s transcript" },
                    ),
                    false,
                ),
                Err(e) => (e, true),
            };
            notice(&state, text, is_error);
            renderer.mark(Change::Full);
        });
    }

    /// `/fanout <engine[:model],…> <prompt>`: the same prompt
    /// to each, in a tab and git worktree of its own, to compare the work.
    pub(crate) fn fan_out(&mut self, args: &str) {
        let say = |state: &Mutex<State>, text: String, is_error: bool| {
            lock(state).push(ItemKind::Notice { text, is_error });
        };
        let (targets, prompt) = match parse_fanout(args) {
            Ok(t) => t,
            Err(e) => return say(&self.state, e, true),
        };
        let git = lock(&self.state).git_branch.is_some();
        let stamp = scheduler::now_secs();
        let mut opened = Vec::new();
        for (n, (kind, model)) in targets.iter().enumerate() {
            let mut tab = lock(&self.state).for_new_tab();
            tab.set_engine(*kind);
            if let Some(m) = model {
                tab.chosen_model = m.clone();
            }
            let label = model.as_deref().map_or_else(|| kind.label().to_string(), |m| format!("{} · {m}", kind.label()));
            tab.custom_title = Some(format!("⇉ {label}"));
            // Each in its own worktree, so their edits don't collide.
            if git {
                tab.worktree_name = Some(format!("fanout-{stamp}-{}", n + 1));
            }
            let conv = Conv::new(tab);
            if !self.tabs.open_background(conv.clone()) {
                say(&self.state, format!("Only {} could start: all {} tabs are in use.", opened.len(), tabs::MAX_TABS), true);
                break;
            }
            let shared = Shared { conv, tabs: self.tabs.clone(), install: self.install.clone(), settings: self.settings.clone(), renderer: self.renderer.clone() };
            let p = prompt.clone();
            std::thread::spawn(move || shared.run_scheduled(p));
            opened.push(label);
        }
        if !opened.is_empty() {
            let place = if git { " each in its own worktree" } else { "" };
            say(&self.state, format!("Sent to {}{place}: compare them in their tabs (⇉).", opened.join(", ")), false);
        }
        self.renderer.mark(Change::Full);
    }

    /// Opens (or reads again) the Diagnostics page.
    /// Marks chat `id` (None: the one shown) unread, or read when it was.
    /// The shown one is read again when it's next opened.
    pub(crate) fn toggle_unread(&mut self, id: Option<&str>) {
        let Some(id) = id.map(String::from).or_else(|| lock(&self.state).session_id.clone()) else { return };
        let mut was_unread = false;
        for conv in self.tabs.all() {
            let mut s = lock(&conv.state);
            if s.session_id.as_deref() == Some(id.as_str()) && s.unread {
                s.unread = false;
                was_unread = true;
            }
        }
        update_meta(&self.tabs, |m| {
            if !m.unread.remove(&id) && !was_unread {
                m.unread.insert(id.clone());
            }
        });
        refresh_sessions(&self.state, &self.tabs);
    }

    /// `/fork`: a new tab with the chat through the last
    /// finished reply, even while a turn still runs.
    pub(crate) fn fork_last_reply(&mut self) {
        let forked = {
            let s = lock(&self.state);
            if !s.caps.fork {
                Err("This engine can't fork a chat.")
            } else {
                s.last_forkable_reply().and_then(|id| s.fork_at(&id)).ok_or("There's no finished reply to fork from yet.")
            }
        };
        match forked {
            Ok(forked) => {
                self.open_tab(forked);
                lock(&self.state).push(ItemKind::Notice {
                    text: "Forked at the last reply: your next message continues from there. The original stays in its own tab.".into(),
                    is_error: false,
                });
            }
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice { text: e.into(), is_error: true });
            }
        }
    }

    pub(crate) fn open_diagnostics(&mut self) {
        let log = lock(&self.state).data_dir.as_deref().map(|d| extras::log_path(Path::new(d)));
        let errors = log.as_deref().map(|l| diagnostics::recent_errors(l, 12)).unwrap_or_default();
        let mut s = lock(&self.state);
        s.diagnostics = Some((diagnostics::processes(), errors));
        s.settings_open = false;
        s.history_open = false;
        s.usage_open = false;
    }

    /// Opens the Welcome page, every engine checked again.
    pub(crate) fn open_welcome(&mut self) {
        {
            let mut s = lock(&self.state);
            s.welcome_open = true;
            s.settings_open = false;
            s.history_open = false;
            s.usage_open = false;
        }
        self.refresh_engine_info();
        // Where agents worked outside the app, on a worker.
        let known: Vec<String> = lock(&self.state).projects.projects.iter().flat_map(|p| p.folders.clone()).collect();
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let found = outside::scan_home(&known);
            lock(&state).outside = Some(found);
            renderer.mark(Change::Full);
        });
    }

    /// Merge Back: what this fork did since it
    /// split off (or since its last merge) goes to the chat it came from,
    /// carried by that chat's next message; that chat is then shown.
    pub(crate) fn merge_back(&mut self) {
        let say = |state: &Mutex<State>, text: &str, is_error: bool| {
            lock(state).push(ItemKind::Notice { text: text.into(), is_error });
        };
        let (point, delta, title, running) = {
            let s = lock(&self.state);
            (s.fork_point.clone(), s.fork_delta(), s.conversation_title(), s.running)
        };
        let Some(point) = point else { return say(&self.state, "This chat isn't a fork: there's nothing to merge back.", true) };
        if running {
            return say(&self.state, "Merge back when this turn has finished.", false);
        }
        let Some(delta) = delta else { return say(&self.state, "Nothing new to merge back since the fork (or the last merge).", false) };
        let Some(parent) = point.parent else { return say(&self.state, "The original chat was never saved, so there's nothing to merge into.", true) };
        let fork = self.state.clone();
        // Not open: in a new tab, so the fork's own stays.
        let open = self.tabs.all().iter().any(|c| lock(&c.state).session_id.as_deref() == Some(parent.as_str()));
        if !open {
            let tab = lock(&self.state).for_new_tab();
            if !self.open_tab(tab) {
                return;
            }
        }
        self.open_session(&parent);
        let mut s = lock(&self.state);
        if Arc::ptr_eq(&fork, &self.state) || s.session_id.as_deref() != Some(parent.as_str()) {
            drop(s);
            return say(&fork, &format!("Couldn't find “{}” to merge into: it may have moved to another engine or been deleted.", point.parent_title), true);
        }
        s.queue_handoff(format!("Merged back from the forked chat “{title}”. What was done there since it split off from this one:\n\n{delta}"));
        s.push(ItemKind::Notice { text: format!("Merged “{title}” back into this chat: your next message brings the agent what was done there."), is_error: false });
        drop(s);
        let mut f = lock(&fork);
        f.fork_merged();
        f.push(ItemKind::Notice { text: format!("Merged into “{}”. A later merge sends only what's new after this.", point.parent_title), is_error: false });
    }

    /// Moves the shown conversation to engine `kind`, the
    /// whole of it written out for the new one to read.
    pub(crate) fn continue_with(&mut self, kind: EngineKind) {
        let full = {
            let s = lock(&self.state);
            let title = s.conversation_title();
            let md = search_index::export_markdown(&s.items, &title, s.engine.label(), &s.chosen_model);
            s.data_dir.as_deref().and_then(|dir| {
                let dir = Path::new(dir).join("handoffs");
                std::fs::create_dir_all(&dir).ok()?;
                let path = dir.join(format!("{}.md", events::new_uuid()));
                std::fs::write(&path, md).ok().map(|_| path.to_string_lossy().into_owned())
            })
        };
        let switched = lock(&self.state).switch_engine(kind, full.as_deref());
        if switched {
            lock(&self.session).take();
            self.save_choice(|c| c.engine = Some(kind));
        } else {
            let mut s = lock(&self.state);
            let why = if s.running { "Switch when this turn has finished." } else { "There's nothing to carry over yet." };
            s.push(ItemKind::Notice { text: why.into(), is_error: false });
        }
    }

    /// `/link`: lists the linked computers; `/link <address>
    /// <code>` links one (the code its Connect Phone shows); `/unlink
    /// <name>` forgets one.
    pub(crate) fn link_command(&mut self, unlink: bool, args: Vec<&str>) {
        use agent_runtime::linked;
        let say = |state: &Mutex<State>, text: String, is_error: bool| {
            lock(state).push(ItemKind::Notice { text, is_error });
        };
        if unlink {
            let name = args.join(" ");
            return match linked::unlink(&name) {
                Ok(c) => say(&self.state, format!("Unlinked {}. To cut it off there too, revoke this computer in its Connect Phone.", c.name), false),
                Err(e) => say(&self.state, e, true),
            };
        }
        match args.as_slice() {
            [] => {
                let list = linked::list();
                let text = if list.is_empty() {
                    "No computers are linked. On the other computer open Connect Phone, then type /link <its address> <its six-digit code> here. Agents on the API engine can then hand it tasks (linked_run).".to_owned()
                } else {
                    let rows: Vec<String> = list.iter().map(|c| format!("- {} ({})", c.name, c.address)).collect();
                    format!("Linked computers:\n{}\n\n/unlink <name> forgets one.", rows.join("\n"))
                };
                say(&self.state, text, false);
            }
            // The code may be typed as shown, "123 456".
            [address, code @ ..] => {
                let (address, code) = (address.to_string(), code.concat());
                say(&self.state, format!("Linking {address}…"), false);
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    let me = std::env::var("COMPUTERNAME").ok().or_else(|| std::process::Command::new("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())).unwrap_or_else(|| "Korupsi".into());
                    match linked::link(&address, &code, &me) {
                        Ok(c) => say(&state, format!("Linked {} ({}). It lists this computer as “{me}” in its Connect Phone, where you can limit or revoke it.", c.name, c.address), false),
                        Err(e) => say(&state, format!("Couldn't link {address}: {e}"), true),
                    }
                    renderer.mark(Change::Full);
                });
            }
        }
    }

    /// A handoff file dropped in: its work in a new worktree, and its chat
    /// resumed there (Claude Code) or started with the old one attached.
    fn handoff_import(&mut self, file: &str, ui: &mut Ui) {
        let Some(ws) = lock(&self.state).workspace.clone() else { return };
        let config = settings::worktree_config(Some(&ws));
        let got = match handoff::import(Path::new(file), Path::new(&ws), &config, &history::project_dir_for) {
            Ok(got) => got,
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                return;
            }
        };
        refresh_worktrees(&self.tabs, &self.renderer);
        let m = &got.manifest;
        let mut said = format!("Continued “{}” from {}: worktree {} on branch {}.", m.title, m.from_host, got.dir.display(), worktree::branch(&got.dir).unwrap_or_default());
        for note in &got.notes {
            said.push(' ');
            said.push_str(note);
        }
        match (&got.transcript, &m.session_id) {
            (Some(_), Some(id)) => {
                lock(&self.state).sessions = history::list_sessions(Path::new(&ws));
                self.open_session(id);
                let mut s = lock(&self.state);
                s.session_cwd = Some(got.dir.to_string_lossy().into_owned());
                s.push(ItemKind::Notice { text: said, is_error: false });
            }
            _ => {
                let mut tab = lock(&self.state).for_new_tab();
                tab.session_cwd = Some(got.dir.to_string_lossy().into_owned());
                tab.custom_title = Some(m.title.clone());
                if self.open_tab(tab) {
                    let mut s = lock(&self.state);
                    s.pending_files.push(got.chat_md.to_string_lossy().into_owned());
                    s.push(ItemKind::Notice { text: said, is_error: false });
                    drop(s);
                    ui.set_value("input", format!("I'm continuing this work from {}. The earlier chat is attached; pick up where it left off.", m.from_host));
                }
            }
        }
    }

    /// Shows saved conversation `id`: its tab when one has it open, else in
    /// the shown tab, or in a new one while the shown tab is working.
    fn open_session(&mut self, id: &str) {
        let open = self.tabs.all().iter().position(|c| lock(&c.state).session_id.as_deref() == Some(id));
        if let Some(conv) = open.and_then(|n| self.tabs.select(n)) {
            return self.show(conv);
        }
        if self.busy() {
            let tab = lock(&self.state).for_new_tab();
            if !self.open_tab(tab) {
                return;
            }
        }
        self.open_saved(id);
    }

    /// Loads saved conversation `id` into the shown tab.
    fn open_saved(&mut self, id: &str) {
        let loaded = load_saved_into(&mut lock(&self.state), id);
        match loaded {
            Ok(()) => {
                lock(&self.session).take();
            }
            // Not in the list: nothing to open.
            Err(e) if e.is_empty() => return,
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
            }
        }
        refresh_branch(&self.state);
        refresh_changes(&self.state, &self.renderer);
        let id = id.to_string();
        update_meta(&self.tabs, |m| {
            m.unread.remove(&id);
        });
        save_tabs(&self.tabs);
    }

    /// Renames the shown conversation: in its transcript when it has one,
    /// and in the running session; otherwise once Claude Code knows it.
    fn rename_current(&mut self, title: &str) {
        rename_conv(&self.state, &self.session, &self.tabs, title);
    }

    /// Renames saved conversation `id` (a `custom-title` entry in its
    /// transcript), and the tab showing it.
    fn rename_saved(&mut self, id: &str, title: &str) {
        rename_saved_in(&self.state, &self.tabs, id, title);
    }

    /// Opens a file: in the editor when it's in the workspace, else in the
    /// Mac's default text editor (a folder in Finder).
    fn open_path(&self, path: &str) {
        let in_workspace = lock(&self.state).workspace.as_deref().is_some_and(|ws| Path::new(path).starts_with(ws));
        if in_workspace && Path::new(path).is_file() {
            korupsi_plugin_sdk::editor::open_file(path, None);
        } else if Path::new(path).is_dir() {
            korupsi_plugin_sdk::sys::open_path(Path::new(path));
        } else {
            korupsi_plugin_sdk::sys::open_text(Path::new(path));
        }
    }

    /// Reads the Customize screen's lists: cross-engine skills/rules/hooks/sandbox
    /// for all engines, plus Claude Code's session lists and plugins when on Claude.
    fn refresh_customize(&mut self) {
        let (is_claude, ws, dir) = {
            let mut s = lock(&self.state);
            s.customize_message = None;
            (s.engine == EngineKind::Claude, s.workspace.clone(), s.data_dir.clone())
        };
        let (dis_s, dis_r) = dir
            .as_deref()
            .map(|d| memory::load_disabled_customizations(Path::new(d)))
            .unwrap_or_default();
        let ws_path = ws.as_deref().map(Path::new);
        let idx = agent_runtime::skills::CustomizationIndex::discover(ws_path, &dis_s, &dis_r);
        let hooks = agent_runtime::hooks::HookRegistry::load(ws_path, !is_claude);
        let sb = agent_runtime::sandbox::SandboxPolicy::load(ws_path);
        for conv in self.tabs.all() {
            let mut s = lock(&conv.state);
            s.disabled_skills = dis_s.clone();
            s.disabled_rules = dis_r.clone();
            s.custom_index = idx.clone();
            s.cross_hooks = hooks.clone();
            s.sandbox_policy = sb.clone();
        }
        if lock(&self.install).is_none() {
            lock(&self.state).customize_message = Some(("Claude Code isn't available yet.".into(), true));
            return;
        }
        // Plugins come from `claude plugin list` (no live chat session needed),
        // so Settings ▸ Plugins works even when the active tab uses another engine.
        self.load_plugins_in_background();
        if !is_claude {
            return;
        }
        if self.ensure_session() {
            lock(&self.state).request_customize();
            self.flush(false);
        }
    }

    /// Handles `/daemon [status|sessions|attach <id>|install|uninstall|phone]`.
    fn handle_daemon_command(&self, arg: &str) {
        let mut parts = arg.split_whitespace();
        let sub = parts.next().unwrap_or("status");
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let data_dir = makelar_daemon::protocol::default_daemon_dir();
        let msg: Result<String, String> = match sub {
            "install" => {
                let exe = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("makelar-daemon")))
                    .filter(|p| p.exists())
                    .unwrap_or_else(|| std::path::PathBuf::from("makelar-daemon"));
                makelar_daemon::service::install_service(&home, &exe, &data_dir, false)
                    .map(|spec| format!("Installed {} background service unit at {}. Start with `makelar-daemon start` or `makelar-daemon service install`.", spec.platform, spec.unit_path.display()))
            }
            "uninstall" => makelar_daemon::service::uninstall_service(&home, false)
                .map(|p| format!("Removed background service unit {}.", p.display())),
            "sessions" => makelar_daemon::client::DaemonClient::default_local()
                .and_then(|c| c.list_sessions())
                .map(|list| {
                    if list.is_empty() {
                        "makelar-daemon has no active background sessions.".into()
                    } else {
                        let lines: Vec<String> = list
                            .iter()
                            .map(|s| format!("• `{}` [{}] {} ({} events, {} pending approvals)", s.id, s.status, s.title, s.event_count, s.pending_approvals.len()))
                            .collect();
                        format!("Background daemon sessions:\n{}", lines.join("\n"))
                    }
                }),
            "attach" => {
                let sid = parts.next().unwrap_or("");
                if sid.is_empty() {
                    Err("Usage: `/daemon attach <session_id>`".into())
                } else {
                    makelar_daemon::client::DaemonClient::default_local()
                        .and_then(|c| c.attach_events(sid, 0))
                        .map(|evs| {
                            let lines: Vec<String> = evs
                                .iter()
                                .rev()
                                .take(20)
                                .rev()
                                .map(|e| format!("[#{} {}] {}", e.seq, e.kind, e.payload))
                                .collect();
                            format!("Attached to daemon session `{sid}` ({} events):\n{}", evs.len(), lines.join("\n"))
                        })
                }
            }
            "phone" => makelar_daemon::client::DaemonClient::default_local()
                .and_then(|c| c.phone_status())
                .map(|v| format!("Phone Remote Bridge: {v}")),
            _ => makelar_daemon::client::DaemonClient::default_local()
                .and_then(|c| c.ping())
                .map(|st| {
                    format!(
                        "makelar-daemon v{} (pid {}, uptime {}s) · {} sessions ({} running, {} pending approvals) · phone: {}",
                        st.version, st.pid, st.uptime_secs, st.session_count, st.running_sessions, st.pending_approvals, st.phone_status
                    )
                })
                .or_else(|e| {
                    Ok(format!(
                        "makelar-daemon is not running ({e}). Start it with `makelar-daemon start --with-phone --web 127.0.0.1:3080` or `makelar-daemon serve --acp`."
                    ))
                }),
        };
        let (text, is_error) = match msg {
            Ok(t) => (t, false),
            Err(e) => (e, true),
        };
        let mut s = lock(&self.state);
        s.push(ItemKind::Notice { text: text.clone(), is_error });
        s.customize_message = Some((text, is_error));
    }

    /// Exports the current conversation via `/share [html|md|gist]` with automatic
    /// `korupsi-vault` + secret pattern redaction.
    fn handle_share_command(&self, arg: &str) {
        let mode = arg.trim().to_ascii_lowercase();
        let want_gist = mode == "gist";
        let fmt = if mode == "md" || mode == "markdown" || want_gist {
            makelar_daemon::share::ShareFormat::Markdown
        } else {
            makelar_daemon::share::ShareFormat::Html
        };
        let (title, data_dir, messages) = {
            let s = lock(&self.state);
            let title = s.conversation_title();
            let dir = s.data_dir.clone().unwrap_or_else(|| ".".into());
            let mut msgs = Vec::new();
            for item in &s.items {
                match &item.kind {
                    ItemKind::User { text, .. } if !text.trim().is_empty() => {
                        msgs.push(makelar_daemon::share::ShareMessage { role: "user".into(), text: text.clone() });
                    }
                    ItemKind::Assistant { text, .. } if !text.trim().is_empty() => {
                        msgs.push(makelar_daemon::share::ShareMessage { role: "assistant".into(), text: text.clone() });
                    }
                    _ => {}
                }
            }
            (title, dir, msgs)
        };
        if messages.is_empty() {
            lock(&self.state).push(ItemKind::Notice {
                text: "Nothing to share yet — send a message first.".into(),
                is_error: false,
            });
            return;
        }
        let vault_root = Path::new(&data_dir).join("vault");
        let vault = korupsi_vault::Vault::open(&vault_root, "makelar-code");
        let out_dir = Path::new(&data_dir).join("shares");
        match makelar_daemon::share::write_share_file(&out_dir, &title, &messages, fmt, Some(&vault)) {
            Ok(path) => {
                if want_gist {
                    match makelar_daemon::share::upload_secret_gist(&path, &format!("Makelar Share: {title}")) {
                        Ok(url) => {
                            lock(&self.state).push(ItemKind::Notice {
                                text: format!("Shared redacted transcript to secret GitHub Gist: {url} (local copy: {})", path.display()),
                                is_error: false,
                            });
                        }
                        Err(e) => {
                            lock(&self.state).push(ItemKind::Notice {
                                text: format!("Saved redacted transcript to {}, but Gist upload failed: {e}", path.display()),
                                is_error: true,
                            });
                        }
                    }
                } else {
                    lock(&self.state).push(ItemKind::Notice {
                        text: format!("Exported secret-redacted transcript to {}", path.display()),
                        is_error: false,
                    });
                }
            }
            Err(e) => {
                lock(&self.state).push(ItemKind::Notice {
                    text: format!("Share export failed: {e}"),
                    is_error: true,
                });
            }
        }
    }

    /// `claude plugin list` and `marketplace list` (a few seconds: they
    /// read the marketplaces).
    fn load_plugins_in_background(&self) {
        let Some(install) = lock(&self.install).clone() else { return };
        let (state, renderer) = (self.state.clone(), self.renderer.clone());
        let ws = {
            let mut s = lock(&state);
            s.plugins_loading = true;
            s.workspace.clone()
        };
        std::thread::spawn(move || {
            let timeout = Duration::from_secs(60);
            let list = claude::run_args(&install, &["plugin", "list", "--json", "--available"].map(String::from), ws.as_deref(), timeout);
            let markets = claude::run_args(&install, &["plugin", "marketplace", "list", "--json"].map(String::from), ws.as_deref(), timeout);
            let mut s = lock(&state);
            s.plugins_loading = false;
            match list.and_then(|out| serde_json::from_str::<Value>(&out).map_err(|e| format!("Unexpected answer from claude plugin list: {e}"))) {
                Ok(list) => {
                    let (installed, available) = customize::parse_plugins(&list);
                    let marketplaces = markets.ok().and_then(|m| serde_json::from_str::<Value>(&m).ok()).map(|m| customize::parse_marketplaces(&m)).unwrap_or_default();
                    s.plugins = Some(customize::Plugins { installed, available, marketplaces });
                }
                Err(e) => s.customize_message = Some((format!("Couldn't list plugins: {e}"), true)),
            }
            renderer.mark(Change::Full);
        });
    }

    /// Runs `claude <args>` (a plugin or marketplace change), then lists the
    /// plugins again and has the session reload them.
    fn run_plugin_cli(&mut self, args: Result<Vec<String>, String>, done: String) {
        let args = match args {
            Ok(args) => args,
            Err(e) => return lock(&self.state).customize_message = Some((e, true)),
        };
        let Some(install) = lock(&self.install).clone() else { return };
        let shared = self.shared();
        let ws = {
            let mut s = lock(&self.state);
            s.plugins_loading = true;
            s.customize_message = None;
            s.workspace.clone()
        };
        std::thread::spawn(move || {
            let result = claude::run_args(&install, &args, ws.as_deref(), Duration::from_secs(180));
            {
                let mut s = lock(&shared.conv.state);
                s.customize_message = Some(match result {
                    Ok(_) => (done, false),
                    Err(e) => (e, true),
                });
                let reload = s.control(Control::Ignore, serde_json::json!({ "subtype": "reload_plugins" }));
                s.outbox.push(reload);
                // Plugins bring commands and skills: read them again.
                s.request_customize();
                s.commands_requested = false;
            }
            flush_outbox(&shared.conv.state, &shared.conv.session);
            ClaudePanel::reload_plugins_list(&install, &shared, ws.as_deref());
            load_commands(&shared.install, &shared.tabs, &shared.renderer);
            shared.renderer.mark(Change::Full);
        });
    }

    fn reload_plugins_list(install: &Install, shared: &Shared, ws: Option<&str>) {
        let timeout = Duration::from_secs(60);
        let list = claude::run_args(install, &["plugin", "list", "--json", "--available"].map(String::from), ws, timeout);
        let markets = claude::run_args(install, &["plugin", "marketplace", "list", "--json"].map(String::from), ws, timeout);
        let mut s = lock(&shared.conv.state);
        s.plugins_loading = false;
        if let Ok(list) = list.and_then(|out| serde_json::from_str::<Value>(&out).map_err(|e| e.to_string())) {
            let (installed, available) = customize::parse_plugins(&list);
            let marketplaces = markets.ok().and_then(|m| serde_json::from_str::<Value>(&m).ok()).map(|m| customize::parse_marketplaces(&m)).unwrap_or_default();
            s.plugins = Some(customize::Plugins { installed, available, marketplaces });
        }
    }

    /// Runs one of the settings-editing subcommands the extension uses
    /// (`edit-hook`, `edit-skill-overrides`, `edit-memory-settings`), then
    /// asks the session for the list it changed.
    fn run_customize_edit(&mut self, subcommand: &'static str, input: Result<Value, String>, reread: Control, subtype: &'static str) {
        let input = match input {
            Ok(input) => input,
            Err(e) => return lock(&self.state).customize_message = Some((e, true)),
        };
        let Some(install) = lock(&self.install).clone() else { return };
        self.ensure_session();
        let shared = self.shared();
        let ws = {
            let mut s = lock(&self.state);
            s.customize_message = None;
            s.customize_pending += 1;
            s.workspace.clone()
        };
        std::thread::spawn(move || {
            let result = claude::run_json_subcommand(&install, subcommand, &input, ws.as_deref());
            {
                let mut s = lock(&shared.conv.state);
                match result {
                    Ok(_) => {
                        let msg = s.control(reread, serde_json::json!({ "subtype": subtype }));
                        s.outbox.push(msg);
                    }
                    Err(e) => {
                        s.customize_pending = s.customize_pending.saturating_sub(1);
                        s.customize_message = Some((e, true));
                    }
                }
            }
            flush_outbox(&shared.conv.state, &shared.conv.session);
            shared.renderer.mark(Change::Full);
        });
    }

    /// After adding or removing a server: the session restarts (with
    /// `--resume`) to load it, then reports the new list.
    fn mcp_config_changed(&mut self, message: String) {
        let ws = lock(&self.state).workspace.clone();
        {
            let mut s = lock(&self.state);
            s.mcp_message = Some((message, false));
            s.mcp_servers = mcp::list_servers(ws.as_deref().map(Path::new));
            s.mcp_live = false;
            s.restart_needed = true;
        }
        self.refresh_live_config();
    }

    /// A control request about MCP server `server`.
    fn mcp_request(&mut self, kind: Control, request: Value) {
        if lock(&self.install).is_none() {
            lock(&self.state).mcp_message = Some(("Claude Code isn't available.".into(), true));
            return;
        }
        let msg = lock(&self.state).control(kind, request);
        lock(&self.state).outbox.push(msg);
        self.flush(true);
    }

    /// Adds or removes permission rules with `claude edit-permission-rules`
    /// (a second or two), then lists them again.
    fn edit_rules(&mut self, input: Result<Value, String>, restore: Option<String>) {
        let input = match input {
            Ok(input) => input,
            Err(e) => return lock(&self.state).rules_message = Some((e, true)),
        };
        let Some(install) = lock(&self.install).clone() else {
            return lock(&self.state).rules_message = Some(("Claude Code isn't available.".into(), true));
        };
        let workspace = lock(&self.state).workspace.clone();
        lock(&self.state).rules_loading = true;
        let (state, session, renderer) = (self.state.clone(), self.session.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let result = claude::run_json_subcommand(&install, "edit-permission-rules", &input, workspace.as_deref());
            {
                let mut s = lock(&state);
                s.rules_loading = false;
                match result {
                    Ok(last_line) => {
                        let warnings = permissions::edit_warnings(&last_line);
                        s.rules_message = (!warnings.is_empty()).then(|| (warnings.join(" "), false));
                        let list = s.control(Control::PermissionRules, serde_json::json!({ "subtype": "list_permission_rules" }));
                        s.outbox.push(list);
                    }
                    Err(e) => {
                        s.rules_message = Some((e, true));
                        if let Some(text) = restore {
                            let mut values = korupsi_plugin_sdk::app::Values::new();
                            values.insert("rule_text".into(), Value::String(text));
                            korupsi_plugin_sdk::app::set_values(values);
                        }
                    }
                }
            }
            flush_outbox(&state, &session);
            renderer.mark(Change::Full);
        });
    }

    /// Answers a permission request. `from_review`: the answer came from the
    /// diff review, which closes by itself (closing it would also turn down
    /// the other reviews waiting). `input`: what to run instead of Claude's
    /// own input (a partly accepted edit).
    fn answer(&mut self, request_id: &str, decision: Decision, deny_message: &str) {
        self.respond(request_id, decision, deny_message, false, None);
    }

    fn respond(&mut self, request_id: &str, decision: Decision, deny_message: &str, from_review: bool, input: Option<Value>) {
        let perm_meta = lock(&self.state).permission_request(request_id);
        let Some((original, suggestions, _)) = lock(&self.state).decide(request_id, decision.clone()) else { return };
        lock(&self.state).reviewed_originals.remove(request_id);
        let input = input.unwrap_or(original);
        {
            let s = lock(&self.state);
            let tool = perm_meta.as_ref().map(|(t, _)| t.as_str()).unwrap_or("Tool");
            let dec = match decision {
                Decision::Denied => "denied",
                _ => "manual",
            };
            record_audit(
                &s,
                tool,
                audit::target_from_input(&input),
                dec,
                false,
                if matches!(decision, Decision::Denied) { deny_message.to_string() } else { String::new() },
            );
        }
        let reply = match decision {
            Decision::AllowedAlways if suggestions.is_array() => Reply::AllowAlways { input, rules: suggestions },
            Decision::Denied => Reply::Deny { message: deny_message.to_string() },
            _ => Reply::Allow { input },
        };
        if !from_review {
            korupsi_plugin_sdk::editor::request_with("editor/closeDiff", serde_json::json!({}), |_| {});
        }
        if let Some(engine) = lock(&self.session).as_ref() {
            let _ = engine.send(&Op::Answer { request_id: request_id.to_string(), reply });
        }
    }

    /// The review kept only some of the change's hunks: Claude Code writes
    /// that text instead, and Claude hears what happened.
    fn answer_partially(&mut self, request_id: &str, merged: &str, kept: u64, total: u64) {
        let (request, original) = {
            let s = lock(&self.state);
            (s.permission_request(request_id), s.reviewed_originals.get(request_id).cloned())
        };
        let (Some((tool, input)), Some(original)) = (request, original) else {
            return self.respond(request_id, Decision::Allowed, DENIED_MESSAGE, true, None);
        };
        let Some(partial) = diff::partial_input(&tool, &input, &original, merged) else {
            return self.respond(request_id, Decision::Allowed, DENIED_MESSAGE, true, None);
        };
        // An engine that can only run the change as proposed would apply
        // what the user rejected: it's declined, and the agent hears why.
        if !lock(&self.state).caps.edited_input {
            self.respond(request_id, Decision::Denied, PARTLY_REJECTED_MESSAGE, true, None);
            let engine = lock(&self.state).engine.label();
            lock(&self.state).push(ItemKind::Notice {
                text: format!("{engine} can't apply part of a change, so it was declined. Accept or decline it whole, or say which parts to keep."),
                is_error: false,
            });
            return;
        }
        let path = input["file_path"].as_str().unwrap_or("the file").to_string();
        self.respond(request_id, Decision::Allowed, DENIED_MESSAGE, true, Some(partial));
        let file = Path::new(&path).file_name().and_then(|n| n.to_str()).unwrap_or(&path).to_string();
        lock(&self.state).push(ItemKind::Notice { text: format!("Kept {kept} of {total} changes to {file}."), is_error: false });
        self.tell_claude(&format!(
            "[Korupsi] I reviewed your change to {path} and kept {kept} of its {total} changes; I rejected the others, \
             so the file differs from what you proposed. Read it again before editing it further."
        ));
    }

    /// Answers an AskUserQuestion request: the questions go back with an
    /// `answers` map, which is how Claude Code reads them.
    fn answer_question(&mut self, request_id: &str, answers: Vec<(String, String)>) {
        let input = {
            let mut s = lock(&self.state);
            let Some((input, _, _)) = s.decide(request_id, Decision::Allowed) else { return };
            s.ask_picks.remove(request_id);
            s.ask_answers.insert(request_id.to_string(), answers.clone());
            input
        };
        let input = events::ask_answered_input(&input, &answers);
        if let Some(engine) = lock(&self.session).as_ref() {
            let _ = engine.send(&Op::Answer { request_id: request_id.to_string(), reply: Reply::Allow { input } });
        }
    }

    /// Applies a new permission mode: right away in a running turn, else on
    /// the next message (restart with `--resume`).
    fn set_mode(&mut self, mode: &str) {
        let running = {
            let mut s = lock(&self.state);
            if s.permission_mode == mode {
                return;
            }
            if let Some(p) = policy::active().filter(|p| !p.allows_mode(mode)) {
                let text = format!("{} doesn't allow this permission mode here.", p.organization);
                s.push(ItemKind::Notice { text, is_error: true });
                return;
            }
            s.permission_mode = mode.to_string();
            remember_mode(&s);
            s.running
        };
        if running {
            if let Some(engine) = lock(&self.session).as_ref() {
                if engine.send(&Op::SetMode { mode: mode.to_string() }).is_err() {
                    lock(&self.state).restart_needed = true;
                }
            }
        } else {
            lock(&self.session).take();
        }
    }

    /// Refreshes the plan limits (a Keychain read and a request to
    /// claude.ai, up to 8 s) and, with `with_usage`, the workspace's
    /// per-model totals (parsing up to 50 transcripts) on a thread: the
    /// Usage and Settings views open at once with what's known and redraw
    /// when this lands. `fresh_auth` re-checks the login first.
    fn refresh_usage_in_background(&self, with_usage: bool, fresh_auth: bool) {
        lock(&self.state).refreshing_usage = true;
        let (install, state, renderer) = (self.install.clone(), self.state.clone(), self.renderer.clone());
        std::thread::spawn(move || {
            let auth = if fresh_auth {
                let inst = lock(&install).clone();
                claude::check_auth_status(inst.as_ref())
            } else {
                lock(&state).auth_status.clone()
            };
            let quota = claude::fetch_quota_status(&auth);
            let ws_opt = lock(&state).workspace.clone();
            let ws_usage = ws_opt
                .as_deref()
                .filter(|_| with_usage)
                .map(|ws| history::aggregate_workspace_model_usage(std::path::Path::new(ws)));
            let mut s = lock(&state);
            s.auth_status = auth;
            s.quota = quota;
            if let Some(usage) = ws_usage {
                s.workspace_model_usage = usage;
            }
            s.refreshing_usage = false;
            renderer.mark(Change::Full);
        });
    }

    fn new_conversation(&mut self) {
        let ws = lock(&self.state).workspace.clone();
        let loaded = ClaudeSettings::load(ws.as_deref());
        let initial = loaded.initial_permission_mode.clone();
        let engine = lock(&self.state).default_engine;
        lock(&self.state).apply_settings(&loaded);
        *lock(&self.settings) = loaded;
        lock(&self.session).take();
        let mut s = lock(&self.state);
        s.clear();
        // A conversation stays on the engine it started on; a new one takes the setting's.
        s.set_engine(engine);
        // Antigravity starts in its own Agent Mode (set_engine).
        if let Some(mode) = initial.as_deref().filter(|_| engine != EngineKind::Antigravity).and_then(|m| s.starting_mode(m)) {
            s.permission_mode = mode.to_string();
        }
        if let Some(w) = ws.as_deref() {
            let p = std::path::Path::new(w);
            s.sessions = history::list_sessions(p);
            s.mcp_servers = mcp::list_servers(Some(p));
        } else {
            s.mcp_servers = mcp::list_servers(None);
        }
    }

    /// Model and effort only apply at start: restart before the next message.
    fn restart_before_next_message(&mut self) {
        if lock(&self.state).running {
            lock(&self.state).restart_needed = true;
        } else {
            lock(&self.session).take();
        }
    }

    /// Generic session restart: drops the live engine process
    /// (or schedules restart after the current turn) so the next message
    /// resumes the conversation with updated MCP servers & skills.
    fn restart_session_now(&mut self) {
        let was_running = lock(&self.state).running;
        self.restart_before_next_message();
        {
            let mut s = lock(&self.state);
            s.commands_requested = false;
            let msg = if was_running {
                "Session will restart after this turn to pick up updated MCP & skills."
            } else {
                "Session restarted — next message resumes with updated MCP & skills."
            };
            s.push(ItemKind::Notice { text: msg.into(), is_error: false });
        }
        if !was_running {
            self.refresh_live_config();
        }
    }

    /// Settings ▸ Codex, API Model, Pi Agent, Custom CLI, CLI Agents: saves
    /// `makelarCode.<engine>.*` (`engine::config`) and the default model,
    /// then checks the engines again. `eng_id` names the engine.
    fn engine_config_action(&mut self, action: &str, values: &Values) {
        use engine::config::{parse_env_line, split_args, write};
        // `eng_run:<engine>:<what>` names its engine; the others send `eng_id`.
        let id = action.strip_prefix("eng_run:").and_then(|rest| rest.rsplit_once(':')).map_or_else(|| value(values, "eng_id"), |(id, _)| id);
        let Some(kind) = EngineKind::from_id(id) else { return };
        let ws = lock(&self.state).workspace.clone();
        let ws = ws.as_deref();
        // Empty clears the setting (null), so a lower file's comes back.
        let text_or_null = |key: &str| {
            let t = value(values, key).trim();
            if t.is_empty() { Value::Null } else { Value::String(t.to_string()) }
        };
        // Sign in, sign out, update: the CLI's own command, in Terminal.
        if let Some(what) = action.strip_prefix("eng_run:").and_then(|rest| rest.rsplit_once(':')).map(|(_, what)| what) {
            let cwd = ws.map(str::to_owned).or_else(|| korupsi_plugin_sdk::home_dir().map(|h| h.to_string_lossy().into_owned())).unwrap_or_else(|| "/".into());
            let config = engine::config::EngineConfig::load(kind, ws);
            let bin = |name: &str| extras::shell_quote(config.path.as_deref().unwrap_or(name));
            // ChatGPT sign-in in the browser through Codex's app server;
            // a Codex without one signs in in Terminal.
            if (kind, what) == (EngineKind::Codex, "login") {
                if let Ok(install) = agent_runtime::codex::locate(config.binary().as_deref()) {
                    let options = agent_runtime::codex::CodexOptions { binary: install.binary, path_env: install.path_env, env: config.launch_env(kind), ..Default::default() };
                    lock(&self.state).settings_message = Some(("Opening the ChatGPT sign-in in your browser…".into(), false));
                    let (state, tabs, renderer, data_dir, workspace) = (self.state.clone(), self.tabs.clone(), self.renderer.clone(), lock(&self.state).data_dir.clone(), ws.map(str::to_owned));
                    let terminal = format!("{} login", bin("codex"));
                    std::thread::spawn(move || {
                        let result = agent_runtime::codex_app_server::chatgpt_login(&options, korupsi_plugin_sdk::sys::open_url, Duration::from_secs(600));
                        let message = match result {
                            Ok(()) => ("Signed in to Codex with ChatGPT.".to_owned(), false),
                            Err(e) if e == agent_runtime::codex_app_server::NO_APP_SERVER => match extras::open_in_terminal(&cwd, &terminal) {
                                Ok(()) => (format!("This Codex can't sign in here: opened Terminal ({terminal}). Press Check Again when it's done."), false),
                                Err(e) => (e, true),
                            },
                            Err(e) => (format!("Codex sign-in: {e}"), true),
                        };
                        lock(&state).settings_message = Some(message);
                        run_engine_checks(data_dir.as_deref(), workspace.as_deref(), &tabs, &renderer);
                        renderer.mark(Change::Full);
                    });
                    return;
                }
            }
            let command = match (kind, kind.acp_preset().map(|p| p.id), what) {
                (EngineKind::Codex, _, "login") => format!("{} login", bin("codex")),
                (EngineKind::Codex, _, "logout") => format!("{} logout", bin("codex")),
                (EngineKind::Codex, _, "update") => "npm i -g @openai/codex@latest".to_string(),
                (_, Some("copilot"), "login") => format!("{} login", bin("copilot")),
                (_, Some("gemini"), "login") => bin("gemini"),
                (_, Some(_), "update") => kind.acp_preset().map(|p| p.update_hint.to_string()).unwrap_or_default(),
                _ => return,
            };
            let env: String = config.launch_env(kind).iter().map(|(k, v)| format!("{k}={} ", extras::shell_quote(v))).collect();
            let outcome = extras::open_in_terminal(&cwd, &format!("{env}{command}"));
            lock(&self.state).settings_message = Some(match outcome {
                Ok(()) => (format!("Opened Terminal: {command}. Press Check Again when it's done."), false),
                Err(e) => (e, true),
            });
            return;
        }
        let outcome: Result<String, String> = match action {
            "eng_opt" => (|| {
                let key = value(values, "eng_key").trim().to_string();
                let picked = value(values, "eng_value").trim().to_string();
                match key.as_str() {
                    // The model new chats start with: engines.json, as the chat's menu.
                    "model" if matches!(kind, EngineKind::Codex | EngineKind::Acp(_)) => {
                        match kind {
                            EngineKind::Codex => self.save_choice(|c| c.codex_model = Some(if picked.is_empty() { "default".into() } else { picked.clone() })),
                            _ => {
                                let id = kind.acp_preset().map_or("", |p| p.id).to_string();
                                self.save_choice(|c| {
                                    if picked.is_empty() || picked == "default" {
                                        c.acp_models.remove(&id);
                                    } else {
                                        c.acp_models.insert(id, picked.clone());
                                    }
                                });
                            }
                        }
                        return Ok(format!("{}'s model applies from its next message.", kind.label()));
                    }
                    "model" | "connection" => {}
                    k if engine::config::OPTION_KEYS.contains(&k) => {}
                    _ => return Err(format!("Unknown setting {key}.")),
                }
                let value = match values.get("eng_on").and_then(Value::as_bool) {
                    Some(true) => Value::Bool(true),
                    Some(false) => Value::Null,
                    None if picked.is_empty() => Value::Null,
                    None => Value::String(picked),
                };
                write(kind, ws, &key, value)?;
                Ok(format!("Saved. {} uses it from its next conversation or message.", kind.label()))
            })(),
            "eng_cfg_save" => (|| {
                if values.contains_key("eng_path") {
                    let path = value(values, "eng_path").trim();
                    if !path.is_empty() && !Path::new(path).is_file() {
                        return Err(format!("There's no file at {path}."));
                    }
                    write(kind, ws, "path", text_or_null("eng_path"))?;
                }
                if values.contains_key("eng_args") {
                    let args = split_args(value(values, "eng_args"));
                    write(kind, ws, "customFlags", if args.is_empty() { Value::Null } else { serde_json::json!(args) })?;
                }
                if values.contains_key("eng_env") {
                    let env = parse_env_line(value(values, "eng_env"))?;
                    let map: serde_json::Map<String, Value> = env.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
                    write(kind, ws, "environmentVariables", if map.is_empty() { Value::Null } else { Value::Object(map) })?;
                }
                if values.contains_key("eng_home") {
                    write(kind, ws, "homePath", text_or_null("eng_home"))?;
                }
                if values.contains_key("eng_api_model") {
                    write(kind, ws, "model", text_or_null("eng_api_model"))?;
                }
                Ok(format!("Saved {}'s settings. They apply from its next conversation or message.", kind.label()))
            })(),
            "eng_cfg_enabled" => {
                let on = values.get("eng_cfg_enabled").and_then(Value::as_bool).unwrap_or(true);
                write(kind, ws, "enabled", if on { Value::Null } else { Value::Bool(false) })
                    .map(|_| if on { format!("{} is in the engine menu again.", kind.label()) } else { format!("{} is left out of the engine menu.", kind.label()) })
            }
            "eng_cfg_protocol" => write(kind, ws, "protocol", text_or_null("eng_cfg_protocol")).map(|_| "Saved. Applies from the next message.".into()),
            "eng_cfg_connection" => write(kind, ws, "connection", text_or_null("eng_cfg_connection")).map(|_| "Saved. API Model uses it from the next message.".into()),
            "eng_cfg_model" => {
                let picked = value(values, "eng_cfg_model").trim().to_string();
                match kind {
                    EngineKind::Codex => self.save_choice(|c| c.codex_model = Some(if picked.is_empty() { "default".into() } else { picked })),
                    EngineKind::Acp(_) => {
                        let id = kind.acp_preset().map_or("", |p| p.id).to_string();
                        self.save_choice(|c| {
                            if picked.is_empty() || picked == "default" {
                                c.acp_models.remove(&id);
                            } else {
                                c.acp_models.insert(id, picked);
                            }
                        });
                    }
                    _ => return,
                }
                Ok(format!("{}'s model applies from its next message.", kind.label()))
            }
            _ => return,
        };
        let ok = outcome.is_ok();
        lock(&self.state).settings_message = Some(match outcome {
            Ok(done) => (done, false),
            Err(e) => (e, true),
        });
        if ok {
            if lock(&self.state).engine == kind {
                self.restart_before_next_message();
            }
            self.check_engines();
        }
    }

    /// Reads the settings files again, for every tab.
    fn reload_settings(&self) {
        let ws = lock(&self.state).workspace.clone();
        let loaded = ClaudeSettings::load(ws.as_deref());
        *lock(&self.settings) = loaded.clone();
        for conv in self.tabs.all() {
            lock(&conv.state).apply_settings(&loaded);
        }
    }

    /// What Settings shows that isn't kept up to date otherwise: the MCP
    /// servers in the files, the code graph, and (on Claude Code's tab)
    /// the plan, the live config and Claude Design; each engine's status.
    fn load_settings_data(&mut self) {
        let ws = {
            let mut s = lock(&self.state);
            let ws = s.workspace.clone();
            s.mcp_servers = mcp::list_servers(ws.as_deref().map(Path::new));
            s.graph_available = graph::is_available();
            ws
        };
        // `code-review-graph status` takes seconds (a Python CLI).
        if let Some(ws) = ws {
            let (state, renderer) = (self.state.clone(), self.renderer.clone());
            std::thread::spawn(move || {
                let status = graph::check_status(Path::new(&ws));
                lock(&state).graph_status = status;
                renderer.mark(Change::Full);
            });
        }
        // Account quota and Design status read Claude's CLI/OAuth directly
        // without starting a chat session, so they work on any engine's tab.
        // Live session config only runs on a Claude Code tab so another engine
        // never spawns a Claude process just to open Settings.
        self.refresh_usage_in_background(false, false);
        self.design_status();
        if lock(&self.state).engine == EngineKind::Claude {
            self.refresh_live_config();
        }
        self.refresh_engine_info();
        self.check_engines();
    }

    /// Saves Claude Code setting `key` in the settings file it applies
    /// from (Settings ▸ Permissions' "New chats start in" and "Offer
    /// Bypass Permissions"), then reads the files again.
    fn save_claude_setting(&self, key: &str, value: Value) {
        let ws = lock(&self.state).workspace.clone();
        let outcome = crate::settings::write_claude_key(ws.as_deref(), key, &value);
        if outcome.is_ok() {
            self.reload_settings();
        }
        lock(&self.state).settings_message = Some(match outcome {
            Ok(path) => (format!("Saved in {}.", path.display()), false),
            Err(e) => (e, true),
        });
    }

    fn open_user_settings_json(&self) {
        if let Some(file) = korupsi_plugin_sdk::dirs::user_settings_file() {
            if !file.exists() {
                if let Some(dir) = file.parent() {
                    let _ = fs::create_dir_all(dir);
                }
                let _ = fs::write(&file, "{\n}\n");
            }
            korupsi_plugin_sdk::editor::open_file(&file.to_string_lossy(), None);
        }
    }
}


/// The panel's shared parts, for work that starts the session off the
/// message thread (Claude Code found while Settings is open).
#[derive(Clone)]
struct Shared {
    /// The conversation this works on (not always the shown one).
    conv: Conv,
    tabs: Tabs,
    install: Arc<Mutex<Option<Install>>>,
    settings: Arc<Mutex<ClaudeSettings>>,
    renderer: Renderer,
}

/// Held while a session starts: the message thread and the thread that
/// found Claude Code may both try.
static STARTING: Mutex<()> = Mutex::new(());

impl Shared {
    /// What a tab's engine reports goes here, whichever engine it is: the
    /// state, the diff review, the saved tabs, the outbox.
    fn callbacks(&self) -> (impl Fn(events::Event) + Send + 'static, impl FnOnce(String, u64) + Send + 'static) {
        let (state, renderer, last_activity, live, tabs, found) =
            (self.conv.state.clone(), self.renderer.clone(), self.conv.last_activity.clone(), self.conv.session.clone(), self.tabs.clone(), self.install.clone());
        let failover = self.clone();
        let on_event = move |event| {
            *lock(&last_activity) = Instant::now();
            let started = matches!(event, events::Event::Init { .. });
            let moved_to = match &event {
                events::Event::Cwd(cwd) => Some(cwd.clone()),
                _ => None,
            };
            let finished = matches!(event, events::Event::Result { .. });
            let failed = match &event {
                events::Event::Result { is_error: true, text, .. } => Some(text.clone()),
                _ => None,
            };
            let errored = failed.is_some();
            let notify_attention: Option<(String, String)> = match &event {
                events::Event::PermissionRequest { tool_name, .. } if tool_name == agent_runtime::event::SECRET_TOOL || *tool_name == claude_secret_tool() => {
                    Some(("Secret Needed".into(), "Makelar Code is asking for a key or password.".into()))
                }
                events::Event::PermissionRequest { tool_name, .. } if tool_name == events::ASK_TOOL => {
                    Some(("Question from Agent".into(), "Makelar Code is waiting for your answer.".into()))
                }
                events::Event::PermissionRequest { tool_name, .. } if tool_name == "ExitPlanMode" => {
                    Some(("Plan Ready for Review".into(), "Makelar Code has a plan waiting for your approval.".into()))
                }
                events::Event::PermissionRequest { tool_name, .. } => {
                    Some(("Approval Needed".into(), format!("Makelar Code wants permission to run {tool_name}.")))
                }
                _ => None,
            };
            let turn_started_at = if finished {
                lock(&state).turn_since
            } else {
                None
            };
            if let events::Event::PermissionRequest { request_id, tool_name, input, .. } = &event {
                if matches!(tool_name.as_str(), "Edit" | "Write" | "MultiEdit") {
                    if let Some(fp) = input.get("file_path").and_then(Value::as_str) {
                        let full = if std::path::Path::new(fp).is_absolute() {
                            std::path::PathBuf::from(fp)
                        } else if let Some(ws) = lock(&state).workspace.as_deref() {
                            std::path::Path::new(ws).join(fp)
                        } else {
                            std::path::PathBuf::from(fp)
                        };
                        lock(&state).record_file_for_active_turn(&full);
                        persist_checkpoints(&state);
                    }
                    let ws = lock(&state).workspace.clone();
                    if let Some(d) = diff::prepare_diff(ws.as_deref(), tool_name, input) {
                        // A partly accepted change is applied to what was reviewed.
                        lock(&state).reviewed_originals.insert(request_id.clone(), d.original.clone());
                        let file_name = std::path::Path::new(&d.file_path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&d.file_path);
                        korupsi_plugin_sdk::editor::request_tagged(
                            &format!("diff-permission:{request_id}"),
                            "editor/showDiff",
                            serde_json::json!({
                                "path": d.file_path,
                                "original": d.original,
                                "proposed": d.proposed,
                                "title": format!("Review {tool_name}: {file_name}"),
                                "apply": false,
                                // The review's checkbox: accept, and edit automatically from now on.
                                "alwaysOption": "Accept edits automatically from now on"
                            }),
                        );
                    }
                }
            }
            // A review whose request Claude Code stopped waiting for can't be answered.
            let dropped = match &event {
                events::Event::PermissionCancelled { request_id } => lock(&state).reviewed_originals.remove(request_id).is_some(),
                events::Event::Result { .. } => !std::mem::take(&mut lock(&state).reviewed_originals).is_empty(),
                _ => false,
            };
            if dropped {
                korupsi_plugin_sdk::editor::request_with("editor/closeDiff", serde_json::json!({}), |_| {});
            }
            if let events::Event::ToolUse { name, input, .. } = &event {
                if matches!(name.as_str(), "Edit" | "Write" | "MultiEdit") {
                    if let Some(fp) = input.get("file_path").and_then(Value::as_str) {
                        let full = if std::path::Path::new(fp).is_absolute() {
                            std::path::PathBuf::from(fp)
                        } else if let Some(ws) = lock(&state).workspace.as_deref() {
                            std::path::Path::new(ws).join(fp)
                        } else {
                            std::path::PathBuf::from(fp)
                        };
                        lock(&state).record_file_for_active_turn(&full);
                        persist_checkpoints(&state);
                    }
                }
            }
            // An edit or a command ended: what changed may have too.
            let edited = match &event {
                events::Event::ToolResult { tool_use_id, output, is_error } => {
                    let s = lock(&state);
                    let mut was_edit = false;
                    if let Some((name, input)) = s.items.iter().rev().find_map(|i| match &i.kind {
                        ItemKind::Tool { tool_use_id: id, name, input, .. } if id == tool_use_id => Some((name.as_str(), input)),
                        _ => None,
                    }) {
                        was_edit = matches!(name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "Bash");
                        record_audit(
                            &s,
                            name,
                            audit::target_from_input(input),
                            "executed",
                            *is_error,
                            output.lines().next().unwrap_or_default().to_string(),
                        );
                    }
                    was_edit
                }
                _ => false,
            };
            let asked = match &event {
                events::Event::PermissionRequest { request_id, tool_name, input, .. } => Some((request_id.clone(), tool_name.clone(), input.clone())),
                _ => None,
            };
            let mut change = lock(&state).apply(event);
            // Streamed inline-edit (⌘K) response forwarding back to the editor.
            {
                let mut s = lock(&state);
                if s.inline_edit_active {
                    if finished {
                        s.inline_edit_active = false;
                        let raw = if !s.inline_edit_buf.is_empty() {
                            std::mem::take(&mut s.inline_edit_buf)
                        } else {
                            s.items
                                .iter()
                                .rev()
                                .find_map(|i| match &i.kind {
                                    ItemKind::Assistant { text, .. } => Some(text.clone()),
                                    _ => None,
                                })
                                .unwrap_or_default()
                        };
                        let code = extract_fenced_code(&raw);
                        korupsi_plugin_sdk::editor::request_with(
                            "editor/inlineEditUpdate",
                            serde_json::json!({
                                "text": code,
                                "done": true,
                                "error": failed.as_deref(),
                            }),
                            |_| {},
                        );
                    } else if let Some(chunk) = s.items.iter().rev().find_map(|i| match &i.kind {
                        ItemKind::Assistant { text, .. } => Some(text.clone()),
                        _ => None,
                    }) {
                        if chunk != s.inline_edit_buf {
                            s.inline_edit_buf = chunk;
                            let code = extract_fenced_code(&s.inline_edit_buf);
                            if !code.is_empty() {
                                korupsi_plugin_sdk::editor::request_with(
                                    "editor/inlineEditUpdate",
                                    serde_json::json!({ "text": code, "done": false }),
                                    |_| {},
                                );
                            }
                        }
                    }
                }
            }
            // Hard budget cutoff for autonomous scheduled tasks.
            let budget_cutoff: Option<(String, Option<String>, f64, f64)> = {
                let mut s = lock(&state);
                if let (Some(sid), Some(limit), true) = (s.scheduled_task_id.clone(), s.scheduled_budget_usd, s.scheduled_runs > 0) {
                    let est = s.session_estimated_cost() - s.scheduled_cost_base;
                    if limit > 0.0 && est >= limit && !s.scheduled_budget_stopped {
                        s.scheduled_budget_stopped = true;
                        s.push(ItemKind::Notice {
                            text: format!("Scheduled task stopped: budget cap reached (~${est:.2} / ${limit:.2})."),
                            is_error: true,
                        });
                        Some((sid, s.data_dir.clone(), est, limit))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some((sid, dir, est, limit)) = budget_cutoff {
                if let Some(engine) = lock(&live).as_ref() {
                    let _ = engine.send(&Op::Interrupt { cancel_queued: true });
                }
                if let Some(dir) = dir {
                    scheduler::record_completion(
                        Path::new(&dir),
                        &sid,
                        "budget_exceeded",
                        &format!("Stopped at ~${est:.2} (limit ${limit:.2})"),
                    );
                }
                change = Change::Full;
            }
            // Claude Code applies the permission rules itself; for the other
            // engines the same rules answer here (`local_rules`).
            if let Some((request_id, tool, input)) = asked {
                if answer_by_rule(&state, &live, &request_id, &tool, &input) {
                    change = Change::Full;
                }
            }
            if edited {
                refresh_changes(&state, &renderer);
            }
            // Another tab's events only change the tab strip.
            if tabs.is_active(&state) {
                renderer.mark(change);
            } else if change == Change::Full {
                renderer.mark(Change::Full);
            }
            if started {
                remember_mode(&lock(&state));
            }
            // Signed in from the panel: read the account again, in every tab.
            if std::mem::take(&mut lock(&state).login_finished) {
                let (tabs, renderer, found) = (tabs.clone(), renderer.clone(), found.clone());
                std::thread::spawn(move || {
                    let install = lock(&found).clone();
                    let auth = claude::check_auth_status(install.as_ref());
                    let quota = claude::fetch_quota_status(&auth);
                    for conv in tabs.all() {
                        let mut s = lock(&conv.state);
                        s.auth_status = auth.clone();
                        s.quota = quota.clone();
                    }
                    renderer.mark(Change::Full);
                });
            }
            if started || finished {
                // Running turns and unread tabs, kept for a restart.
                let shown = tabs.is_active(&state);
                let (id, running) = {
                    let mut s = lock(&state);
                    if finished && !shown {
                        s.unread = true;
                    }
                    (s.session_id.clone(), s.running)
                };
                if let Some(id) = id {
                    update_meta(&tabs, |m| {
                        if running {
                            m.running.insert(id.clone());
                        } else {
                            m.running.remove(&id);
                            // It got to the end: the next stop may be taken up again.
                            m.resumes.remove(&id);
                        }
                        if finished && !shown {
                            m.unread.insert(id.clone());
                        }
                    });
                }
                if started {
                    save_tabs(&tabs);
                }
                save_agy_transcript(&state);
                // A new conversation joins the list; a finished turn may
                // have renamed it.
                refresh_sessions(&state, &tabs);
                if finished {
                    persist_checkpoints(&state);
                    let mut quiet_run: Option<String> = None;
                    {
                        let mut s = lock(&state);
                        if let (Some(dir), Some(rec)) = (s.data_dir.clone(), s.take_turn_usage_record()) {
                            meter::append_turn(Path::new(&dir), &rec);
                        }
                        if let Some(reply) = s.items.iter().rev().find_map(|i| match &i.kind {
                            ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                            _ => None,
                        }) {
                            s.session_tree.append("assistant", &reply, None);
                            if let (Some(dir), Some(sid)) = (s.data_dir.as_deref(), s.session_id.as_deref()) {
                                let path = session_tree::SessionTree::store_path(Path::new(dir), sid);
                                let _ = s.session_tree.save(&path);
                            }
                        }
                        if let (Some(sid), Some(dir), true) = (s.scheduled_task_id.clone(), s.data_dir.clone(), s.scheduled_runs > 0) {
                            // A prompt steered into this turn was answered in it.
                            s.scheduled_runs = if s.queued.is_empty() { 0 } else { s.scheduled_runs - 1 };
                            if let Some(session) = s.session_id.clone() {
                                scheduler::bind_thread(Path::new(&dir), &sid, &session);
                                // Done with no reply (a check that found
                                // nothing): settled, no alert.
                                if failed.is_none() && !s.scheduled_budget_stopped && !state::replied_this_turn(&s.items) && s.pending_permissions() == 0 {
                                    let mut p = projects::Projects::load(Path::new(&dir));
                                    if p.settle_quietly(&session) {
                                        p.save(Path::new(&dir));
                                        quiet_run = Some(session);
                                    }
                                }
                            }
                            if !s.scheduled_budget_stopped {
                                let status = if failed.is_some() { "failed" } else { "ok" };
                                let summary = failed.clone().unwrap_or_else(|| {
                                    s.items
                                        .iter()
                                        .rev()
                                        .find_map(|i| match &i.kind {
                                            ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                                            _ => None,
                                        })
                                        .unwrap_or_else(|| "Completed".into())
                                });
                                scheduler::record_completion(Path::new(&dir), &sid, status, &summary);
                            }
                        }
                    }
                    refresh_branch(&state);
                    renderer.mark(Change::Full);
                    refresh_worktrees(&tabs, &renderer);
                    refresh_changes(&state, &renderer);
                    let long_turn = turn_started_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(10));
                    let (notify_on, sound_on, sid, title) = {
                        let s = lock(&state);
                        (s.ui.notifications, s.ui.notification_sound, s.session_id.clone(), s.conversation_title())
                    };
                    if let Some(session) = &quiet_run {
                        update_meta(&tabs, |m| {
                            m.unread.remove(session);
                        });
                        lock(&state).unread = false;
                        refresh_sessions(&state, &tabs);
                    }
                    if notify_on && quiet_run.is_none() && (long_turn || !shown) {
                        korupsi_plugin_sdk::send_notify(
                            "Makelar Code Finished",
                            &format!("Completed: {title}"),
                            "normal",
                            sid.as_deref(),
                            sound_on,
                        );
                    }
                    if !errored && lock(&state).ui.suggest_next_prompt {
                        let shared = failover.clone();
                        std::thread::spawn(move || shared.suggest_next_prompt());
                    }
                    if !errored {
                        let shared = failover.clone();
                        std::thread::spawn(move || shared.generate_title(true));
                    }
                }
            }
            if let Some((ntitle, nbody)) = notify_attention {
                let (notify_on, sound_on, sid) = {
                    let s = lock(&state);
                    (s.ui.notifications, s.ui.notification_sound, s.session_id.clone())
                };
                if notify_on {
                    korupsi_plugin_sdk::send_notify(&ntitle, &nbody, "attention", sid.as_deref(), sound_on);
                }
            }
            flush_outbox(&state, &live);
            // Claude Code made the tab's worktree itself (`--worktree`):
            // the project's setup scripts run there once.
            if let Some(cwd) = moved_to {
                let workspace = {
                    let mut s = lock(&state);
                    let due = s.worktree_name.is_some() && !s.worktree_setup_started && s.workspace.as_deref().is_some_and(|w| w != cwd);
                    if due {
                        s.worktree_setup_started = true;
                    }
                    s.workspace.clone().filter(|_| due)
                };
                if let Some(ws) = workspace {
                    start_worktree_setup(&state, &renderer, Path::new(&ws), Path::new(&cwd), false);
                }
            }
            // A usage limit with nowhere to fail over: offer to go on when
            // it resets.
            if let Some(e) = failed.as_deref().filter(|e| agent_runtime::failover::is_quota_or_rate_limit_error(e)) {
                let mut s = lock(&state);
                if s.failover_for(e).is_none() && s.limit.is_none() {
                    let (resets_at, known) = s.limit_reset(scheduler::now_secs());
                    s.limit = Some(crate::state::LimitHold { resets_at, known, plan: crate::state::LimitPlan::Offered });
                    drop(s);
                    renderer.mark(Change::Full);
                }
            }
            // A usage or rate limit: the failover engine goes on (off this
            // thread: starting an engine waits for its first answer).
            if let Some(to) = failed.and_then(|e| lock(&state).failover_for(&e)) {
                let shared = failover.clone();
                std::thread::spawn(move || shared.fail_over(to));
            } else if finished && errored && goal_due(&lock(&state)) {
                // The turn failed (not a limit a failover takes): the goal
                // waits rather than retrying the error over and over.
                let mut s = lock(&state);
                if let Some(g) = s.goal.as_mut() {
                    g.paused = true;
                    g.last = "paused: the turn failed".into();
                }
                drop(s);
                renderer.mark(Change::Full);
            } else if finished && goal_due(&lock(&state)) {
                // An active goal: judge the turn, then go on or stop (off
                // this thread: a check command can take minutes).
                let shared = failover.clone();
                std::thread::spawn(move || shared.after_goal_turn());
            } else if finished && lock(&state).has_local_queue() {
                // The next message waiting for an engine that can't queue.
                let shared = failover.clone();
                std::thread::spawn(move || shared.send_next_queued());
            }
        };
        let (state, renderer, slot) = (self.conv.state.clone(), self.renderer.clone(), self.conv.session.clone());
        let on_exit = move |stderr: String, generation: u64| {
            // A restart already put a newer session in the slot: leave it.
            let current = {
                let mut live = lock(&slot);
                let current = live.as_ref().is_some_and(|engine| engine.generation() == generation);
                if current {
                    live.take();
                }
                current
            };
            if !current {
                return;
            }
            let mut s = lock(&state);
            // Nobody is left to answer, or to say its background work ended.
            s.expire_pending(None);
            s.end_background_tasks();
            if s.teleport_id.take().is_some() && s.session_id.is_none() {
                s.push(ItemKind::Notice {
                    text: "Couldn't bring the cloud session here: it may have ended, or belong to another account or repository.".into(),
                    is_error: true,
                });
            }
            if s.running {
                s.running = false;
                let reason = if stderr.trim().is_empty() { format!("{} stopped unexpectedly.", s.engine.label()) } else { stderr };
                s.push(ItemKind::Notice { text: reason, is_error: true });
            }
            renderer.mark(Change::Full);
        };
        (on_event, on_exit)
    }

    /// Grok Build or Pi: Makelar Code's own backends, on the user's
    /// connection (set up in Makelar Code's settings).
    /// Antigravity: `agy`, with the model picked in Settings, continuing
    /// this conversation.
    fn start_antigravity(&self) -> bool {
        let (workspace, resume, model, effort, mode) = {
            let s = lock(&self.conv.state);
            let model = antigravity::agy::normalize_model_id(&s.antigravity_model);
            let effort = s.agy_effort_for(&model);
            (s.session_cwd.clone().or_else(|| s.workspace.clone()), s.session_id.clone(), model, effort, s.permission_mode.clone())
        };
        let (on_event, on_exit) = self.callbacks();
        match engine::antigravity::start(&model, &effort, &mode, workspace.as_deref(), resume.as_deref(), on_event, on_exit) {
            Ok(engine) => {
                {
                    let mut s = lock(&self.conv.state);
                    s.caps = engine.caps();
                    // The old process's background work can't report any more.
                    s.end_background_tasks();
                }
                *lock(&self.conv.session) = Some(engine);
                *lock(&self.conv.last_activity) = Instant::now();
                flush_outbox(&self.conv.state, &self.conv.session);
                true
            }
            Err(e) => {
                lock(&self.conv.state).push(ItemKind::Notice { text: format!("Couldn't start Antigravity: {e}"), is_error: true });
                false
            }
        }
    }

    /// Codex, an ACP CLI, API model, Pi, or Custom CLI, through the shared runtime.
    fn start_runtime(&self, kind: EngineKind) -> bool {
        let (workspace, resume, mode, model, data_dir, swarm) = {
            let s = lock(&self.conv.state);
            let model = if matches!(kind, EngineKind::Codex | EngineKind::Acp(_)) {
                s.runtime_model()
            } else {
                String::new()
            };
            (
                s.session_cwd.clone().or_else(|| s.workspace.clone()),
                s.session_id.clone(),
                s.permission_mode.clone(),
                model,
                s.data_dir.clone(),
                s.swarm_board.clone(),
            )
        };
        let tools_off = lock(&self.conv.state).chat_tools_off();
        // A rewind for Codex's app server to do itself; when it
        // was turned off since, a new conversation told what was said.
        let mut resume = resume;
        let codex_revert = lock(&self.conv.state).codex_revert.take();
        let codex_revert = match codex_revert {
            Some(r) if !engine::config::EngineConfig::load(kind, workspace.as_deref()).flag("appServer") => {
                let mut s = lock(&self.conv.state);
                s.seed_context = Some(r.fallback).filter(|t| !t.trim().is_empty());
                s.session_id = None;
                resume = None;
                None
            }
            other => other,
        };
        let makelar_data = data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d)));
        let (on_event, on_exit) = self.callbacks();
        let launch = engine::runtime::Launch {
            workspace: workspace.as_deref(),
            resume: resume.as_deref(),
            mode: &mode,
            model: &model,
            makelar_data: makelar_data.as_deref(),
            swarm,
            tools_off,
            codex_revert: codex_revert.clone(),
        };
        let started = engine::runtime::start(kind, launch, on_event, on_exit);
        if started.is_err() {
            // Not done: the next start tries again.
            lock(&self.conv.state).codex_revert = codex_revert;
        }
        match started {
            Ok(engine) => {
                {
                    let mut s = lock(&self.conv.state);
                    s.caps = engine.caps();
                    // The old process's background work can't report any more.
                    s.end_background_tasks();
                }
                *lock(&self.conv.session) = Some(engine);
                *lock(&self.conv.last_activity) = Instant::now();
                flush_outbox(&self.conv.state, &self.conv.session);
                true
            }
            Err(e) => {
                lock(&self.conv.state).push(ItemKind::Notice { text: format!("Couldn't start {}: {e}", kind.label()), is_error: true });
                false
            }
        }
    }

    /// A worktree tab made without a name: before it is
    /// made, the text generator names it (its folder and branch) from the
    /// message starting the session. Keeps the stand-in name when it can't.
    fn name_auto_worktree(&self) {
        let (stand_in, workspace, task) = {
            let mut s = lock(&self.conv.state);
            if !s.worktree_auto || s.session_cwd.is_some() {
                return;
            }
            s.worktree_auto = false;
            let task = s.worktree_hint.take().or_else(|| s.first_prompt());
            (s.worktree_name.clone(), s.workspace.clone(), task)
        };
        let (Some(stand_in), Some(workspace), Some(task)) = (stand_in, workspace, task) else { return };
        let (config, env) = textgen_env(&self.conv.state, &self.install);
        let asked = textgen::branch_request(&task, &config.branch_style);
        let Some(slug) = textgen::generate(&config, &env, None, &asked, 30, Duration::from_secs(20)).ok().and_then(|a| textgen::branch_answer(&a)) else { return };
        // An existing worktree of that name would be reused: count up.
        let taken: Vec<String> = worktree::list(Path::new(&workspace), &settings::worktree_config(Some(&workspace)))
            .iter()
            .filter_map(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        let name = std::iter::once(slug.clone()).chain((2..100).map(|n| format!("{slug}-{n}"))).find(|n| !taken.contains(n)).unwrap_or(stand_in.clone());
        {
            let mut s = lock(&self.conv.state);
            s.worktree_name = Some(name.clone());
            if s.custom_title.as_deref() == Some(format!("⎇ {stand_in}").as_str()) {
                s.custom_title = Some(format!("⎇ {name}"));
            }
        }
        let (from, to) = (stand_in, name);
        update_meta(&self.tabs, |m| {
            if let Some(base) = m.bases.remove(&from) {
                m.bases.insert(to, base);
            }
        });
        self.renderer.mark(Change::Full);
    }

    /// Makes the tab's worktree when it asked for one and hasn't got it,
    /// and works in it from now on. False when it can't be made.
    fn enter_worktree(&self) -> bool {
        let (name, workspace) = {
            let s = lock(&self.conv.state);
            (s.worktree_name.clone().filter(|_| s.session_cwd.is_none()), s.workspace.clone())
        };
        let (Some(name), Some(workspace)) = (name, workspace) else { return true };
        let config = settings::worktree_config(Some(&workspace));
        match worktree::create(Path::new(&workspace), &name, &config) {
            Ok(made) => {
                let mut s = lock(&self.conv.state);
                s.session_cwd = Some(made.dir.to_string_lossy().into_owned());
                if !made.copied.is_empty() {
                    let files = made.copied.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ");
                    s.push(ItemKind::Notice { text: format!("Copied into the worktree (.worktreeinclude): {files}"), is_error: false });
                }
                if made.fresh {
                    s.worktree_setup_started = true;
                }
                drop(s);
                if made.fresh {
                    let ready = run_worktree_setup_first(&self.conv.state, &self.renderer, Path::new(&workspace), &made.dir);
                    start_worktree_setup(&self.conv.state, &self.renderer, Path::new(&workspace), &made.dir, true);
                    if !ready {
                        refresh_worktrees(&self.tabs, &self.renderer);
                        return false;
                    }
                }
                refresh_worktrees(&self.tabs, &self.renderer);
                true
            }
            Err(e) => {
                lock(&self.conv.state).push(ItemKind::Notice { text: e, is_error: true });
                false
            }
        }
    }

    fn start_makelar(&self, kind: EngineKind) -> bool {
        let (workspace, resume, data_dir) = {
            let s = lock(&self.conv.state);
            (s.session_cwd.clone().or_else(|| s.workspace.clone()), s.session_id.clone(), s.data_dir.clone())
        };
        let Some(data_dir) = data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d))) else {
            lock(&self.conv.state).push(ItemKind::Notice { text: format!("{} needs the plugin's data folder.", kind.label()), is_error: true });
            return false;
        };
        let (on_event, on_exit) = self.callbacks();
        match engine::makelar::start(kind, &data_dir, workspace.as_deref(), resume.as_deref(), on_event, on_exit) {
            Ok(engine) => {
                {
                    let mut s = lock(&self.conv.state);
                    s.caps = engine.caps();
                    // The old process's background work can't report any more.
                    s.end_background_tasks();
                }
                *lock(&self.conv.session) = Some(engine);
                *lock(&self.conv.last_activity) = Instant::now();
                flush_outbox(&self.conv.state, &self.conv.session);
                true
            }
            Err(e) => {
                lock(&self.conv.state).push(ItemKind::Notice { text: format!("Couldn't start {}: {e}", kind.label()), is_error: true });
                false
            }
        }
    }

    /// The running session, started when needed. Model, mode and effort
    /// changes restart it with `--resume`, so the conversation continues.
    /// Starts the next turn with the first message waiting above the
    /// composer (for engines that can't take one mid-turn).
    /// A title for the conversation from its first message, by the text
    /// generator, saved as a rename would. `auto`: after a
    /// first turn, only on engines that don't title their chats themselves,
    /// when `makelarCode.textGen.autoTitles` is on, and never over a title.
    fn generate_title(&self, auto: bool) {
        let first = {
            let s = lock(&self.conv.state);
            if auto && (s.caps.titles || s.custom_title.is_some() || s.title_requested) {
                return;
            }
            s.first_prompt()
        };
        let Some(first) = first else {
            if !auto {
                lock(&self.conv.state).push(ItemKind::Notice { text: "Nothing to title yet: send a message first.".into(), is_error: false });
                self.renderer.mark(Change::Full);
            }
            return;
        };
        let (config, env) = textgen_env(&self.conv.state, &self.install);
        if auto && !config.auto_titles {
            return;
        }
        lock(&self.conv.state).title_requested = true;
        let asked = textgen::title_request(&first, &config.title_style);
        let answer = textgen::generate(&config, &env, None, &asked, 40, Duration::from_secs(45));
        match answer.as_deref().map(textgen::title_answer) {
            Ok(Some(title))
                if !(auto && lock(&self.conv.state).custom_title.is_some()) => {
                    rename_conv(&self.conv.state, &self.conv.session, &self.tabs, &title);
                }
            Ok(None) if !auto => {
                lock(&self.conv.state).push(ItemKind::Notice { text: "The text generator didn't write a title.".into(), is_error: true });
            }
            Err(e) if !auto => {
                lock(&self.conv.state).push(ItemKind::Notice { text: format!("Couldn't write a title: {e}"), is_error: true });
            }
            _ => {}
        }
        self.renderer.mark(Change::Full);
    }

    /// After a turn: a small model guesses the next message (Roadmap
    /// 14.5). Kept only if nothing was sent or typed meanwhile.
    fn suggest_next_prompt(&self) {
        let (asked, items) = {
            let s = lock(&self.conv.state);
            if s.goal.is_some() || s.running {
                return;
            }
            let reply = s.items.iter().rev().find_map(|i| match &i.kind {
                ItemKind::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
                _ => None,
            });
            let user = s.items.iter().rev().find_map(|i| match &i.kind {
                ItemKind::User { text, .. } => Some(text.clone()),
                _ => None,
            });
            let Some(reply) = reply else { return };
            (textgen::next_prompt_request(&user.unwrap_or_default(), &reply), s.items.len())
        };
        let (config, env) = textgen_env(&self.conv.state, &self.install);
        let Ok(answer) = textgen::generate(&config, &env, None, &asked, 60, Duration::from_secs(30)) else { return };
        let Some(suggestion) = textgen::next_prompt_answer(&answer) else { return };
        let mut s = lock(&self.conv.state);
        if s.running || s.items.len() != items {
            return;
        }
        s.suggestion = Some(suggestion);
        drop(s);
        self.renderer.mark(Change::Full);
    }

    /// A turn of an active goal ended: its check (or the reply's
    /// `GOAL_MET`) says whether it's met; if not, the next turn goes out.
    fn after_goal_turn(&self) {
        let (goal, cwd, reply) = {
            let s = lock(&self.conv.state);
            let Some(goal) = s.goal.clone() else { return };
            let cwd = s.session_cwd.clone().or_else(|| s.workspace.clone());
            let reply = s.items.iter().rev().find_map(|i| match &i.kind {
                ItemKind::Assistant { text, .. } => Some(text.clone()),
                ItemKind::User { .. } => Some(String::new()),
                _ => None,
            });
            (goal, cwd, reply.unwrap_or_default())
        };
        let check = goal.check.as_deref().map(|cmd| goal::run_check(cmd, Path::new(cwd.as_deref().unwrap_or(".")), Duration::from_secs(600)));
        let verdict = goal::judge(&goal, check, &reply);
        let next = {
            let mut s = lock(&self.conv.state);
            // Cleared, paused or replaced while the check ran: nothing to do.
            if s.goal.as_ref().is_none_or(|g| g.paused || g.objective != goal.objective) || s.running {
                return;
            }
            match verdict {
                goal::Verdict::Met(proof) => {
                    s.goal = None;
                    s.push(ItemKind::Notice { text: format!("🎯 Goal met: {proof}"), is_error: false });
                    None
                }
                goal::Verdict::OutOfTurns => {
                    if let Some(g) = s.goal.as_mut() {
                        g.paused = true;
                        g.last = format!("stopped after {} turns", g.max);
                    }
                    s.push(ItemKind::Notice { text: format!("Goal not met after {} turns: paused. /goal resume goes on, /goal clear drops it.", goal.max), is_error: true });
                    None
                }
                goal::Verdict::Continue(why) => {
                    let Some(g) = s.goal.as_mut() else { return };
                    g.last = why.lines().next().unwrap_or_default().to_owned();
                    let text = g.follow_up(&why);
                    g.turns += 1;
                    s.queued.insert(0, Queued { uuid: events::new_uuid(), text, images: Vec::new() });
                    Some(())
                }
            }
        };
        self.renderer.mark(Change::Full);
        if next.is_some() {
            self.send_next_queued();
        }
    }

    fn send_next_queued(&self) {
        let next = {
            let mut s = lock(&self.conv.state);
            if s.running || s.queued.is_empty() {
                s.drain_queue = false;
                return;
            }
            let next = s.queued.remove(0);
            if s.queued.is_empty() {
                s.drain_queue = false;
            }
            next
        };
        if !self.ensure_session() {
            lock(&self.conv.state).queued.insert(0, next);
            return;
        }
        let prepared = image::prepare_images(&next.images);
        let cp = checkpoint::create_checkpoint(lock(&self.conv.state).workspace.as_deref().map(Path::new));
        let msg = {
            let mut s = lock(&self.conv.state);
            s.begin_turn(next.text.clone(), next.images.clone(), Some(cp));
            let prompt = s.engine_prompt(&next.text);
            Op::prompt(&s.take_seeded(prompt), &prepared)
        };
        *lock(&self.conv.last_activity) = Instant::now();
        if let Some(Err(e)) = lock(&self.conv.session).as_ref().map(|engine| engine.send(&msg)) {
            let mut s = lock(&self.conv.state);
            s.running = false;
            let who = s.engine.label();
            s.push(ItemKind::Notice { text: format!("Couldn't reach {who}: {e}"), is_error: true });
        }
        self.renderer.mark(Change::Full);
    }

    /// Moves the conversation to `to` and sends its last message there
    /// (`makelarCode.failoverEngine`).
    fn fail_over(&self, to: EngineKind) {
        let Some(text) = lock(&self.conv.state).fail_over(to) else { return };
        lock(&self.conv.session).take();
        self.renderer.mark(Change::Full);
        if !self.ensure_session() {
            let mut s = lock(&self.conv.state);
            let who = to.label();
            s.push(ItemKind::Notice { text: format!("{who} couldn't start, so the failover stopped here."), is_error: true });
            self.renderer.mark(Change::Full);
            return;
        }
        let msg = {
            let mut s = lock(&self.conv.state);
            s.running = true;
            let prompt = s.engine_prompt(&text);
            Op::prompt(&s.take_seeded(prompt), &[])
        };
        if let Some(Err(e)) = lock(&self.conv.session).as_ref().map(|engine| engine.send(&msg)) {
            let mut s = lock(&self.conv.state);
            s.running = false;
            s.push(ItemKind::Notice { text: format!("Couldn't reach {}: {e}", to.label()), is_error: true });
        }
        *lock(&self.conv.last_activity) = Instant::now();
        self.renderer.mark(Change::Full);
    }

    /// Starts the tab's engine and sends `prompt` for a scheduled task run,
    /// recording a failed completion if the engine can't start.
    fn run_scheduled(&self, prompt: String) {
        if !self.ensure_session() {
            let (sid, dir) = {
                let s = lock(&self.conv.state);
                (s.scheduled_task_id.clone(), s.data_dir.clone())
            };
            if let (Some(sid), Some(dir)) = (sid, dir) {
                scheduler::record_completion(Path::new(&dir), &sid, "failed", "Engine failed to start");
            }
            self.renderer.mark(Change::Full);
            return;
        }
        let cp = checkpoint::create_checkpoint(lock(&self.conv.state).workspace.as_deref().map(Path::new));
        let msg = {
            let mut s = lock(&self.conv.state);
            s.begin_turn(prompt.clone(), Vec::new(), Some(cp));
            let mut body = s.engine_prompt(&prompt);
            if !s.memory_injected && !cfg!(test) {
                s.memory_injected = true;
                let mem = memory::build_memory_preamble(s.workspace.as_deref().map(Path::new), s.engine != EngineKind::Claude);
                if !mem.is_empty() {
                    body = format!("{mem}\n\n{body}");
                }
            }
            Op::prompt(&s.take_seeded(body), &[])
        };
        *lock(&self.conv.last_activity) = Instant::now();
        if let Some(Err(e)) = lock(&self.conv.session).as_ref().map(|engine| engine.send(&msg)) {
            let (sid, dir, who) = {
                let mut s = lock(&self.conv.state);
                s.running = false;
                let who = s.engine.label();
                s.push(ItemKind::Notice { text: format!("Couldn't reach {who}: {e}"), is_error: true });
                (s.scheduled_task_id.clone(), s.data_dir.clone(), who)
            };
            if let (Some(sid), Some(dir)) = (sid, dir) {
                scheduler::record_completion(Path::new(&dir), &sid, "failed", &format!("Couldn't reach {who}: {e}"));
            }
        }
        self.renderer.mark(Change::Full);
    }

    fn ensure_session(&self) -> bool {
        // Before the lock: asking for a name can take seconds.
        self.name_auto_worktree();
        let _starting = lock(&STARTING);
        if std::mem::take(&mut lock(&self.conv.state).restart_needed) {
            lock(&self.conv.session).take();
        }
        if lock(&self.conv.session).is_some() {
            return true;
        }
        // Read first: a guard in the `match` would be held through the arms,
        // and starting the engine locks the state again (a deadlock).
        let engine = lock(&self.conv.state).engine;
        // Isolation Mode: no engine whose tools run on this Mac. And when the
        // session's container is gone, nothing runs at all: never this Mac
        // instead.
        if let Some(why) = engine::runtime::isolation_refusal(engine) {
            lock(&self.conv.state).push(ItemKind::Notice { text: why, is_error: true });
            return false;
        }
        if engine::runtime::is_isolated(lock(&self.conv.state).workspace.as_deref()) {
            let target = engine::runtime::isolation_target(lock(&self.conv.state).workspace.as_deref());
            if !target.as_ref().is_some_and(korupsi_isolation::ContainerTarget::running) {
                lock(&self.conv.state).push(ItemKind::Notice {
                    text: "This chat belongs to an isolated session, but its container isn't running. Start it again (or launch a new one) from Isolation Mode — nothing runs on this Mac instead.".into(),
                    is_error: true,
                });
                return false;
            }
        }
        // A worktree tab: its worktree is made here, for every engine (Claude
        // Code too, rather than its `--worktree`, so `.worktreeinclude` and
        // the location and branch prefix settings apply), and the engine
        // starts inside it. Teleporting Claude Code makes its own checkout.
        let teleporting = engine == EngineKind::Claude && lock(&self.conv.state).teleport_id.is_some();
        // Isolation Mode: no worktree made on this Mac (Claude Code makes
        // its own inside the container, with `--worktree`).
        let isolated = engine::runtime::isolation_target(None).is_some();
        if !teleporting && !isolated && !self.enter_worktree() {
            return false;
        }
        match engine {
            EngineKind::Claude => {}
            EngineKind::Makelar => return self.start_makelar(EngineKind::Makelar),
            EngineKind::Antigravity => return self.start_antigravity(),
            kind @ (EngineKind::Codex | EngineKind::Api | EngineKind::Pi | EngineKind::Custom | EngineKind::Acp(_)) => return self.start_runtime(kind),
        }
        let Some(install) = lock(&self.install).clone() else { return false };
        let teleport = lock(&self.conv.state).teleport_id.clone();
        let (workspace, model, mode, effort, resume, fork, resume_at, worktree, continue_interrupted) = {
            let mut s = lock(&self.conv.state);
            let continuing = std::mem::take(&mut s.continue_pending) && s.session_id.is_some();
            s.awaiting_resume = continuing;
            // A worktree's session lives in the worktree's folder.
            let cwd = s.session_cwd.clone().or_else(|| s.workspace.clone());
            (cwd, s.chosen_model.clone(), s.permission_mode.clone(), s.chosen_effort.clone(), s.session_id.clone(), s.fork_next, s.resume_at.clone(), s.worktree_name.clone().filter(|_| s.session_cwd.is_none()), continuing)
        };
        let settings = lock(&self.settings).clone();
        let allow_bypass = lock(&self.conv.state).allow_bypass;
        let (on_event, on_exit) = self.callbacks();
        // Another account's folder: `makelarCode.claude.homePath`.
        // `op://` values come from 1Password.
        let mut env: Vec<(String, String)> = settings.env.iter().map(|(k, v)| (k.clone(), korupsi_vault::resolve_op(v))).collect();
        let account = crate::engine::config::EngineConfig::load(EngineKind::Claude, workspace.as_deref());
        for (k, v) in account.launch_env(EngineKind::Claude) {
            if !env.iter().any(|(ek, _)| *ek == k) {
                env.push((k, v));
            }
        }
        // The project's other folders: Claude
        // may read and edit them too; not in a worktree, which is one repo.
        let mut custom_flags = settings.custom_flags.clone();
        let (data, own_ws, in_worktree) = {
            let s = lock(&self.conv.state);
            (s.data_dir.clone(), s.workspace.clone(), s.session_cwd.is_some() || s.worktree_name.is_some())
        };
        if let (Some(data), Some(ws), false) = (data, own_ws, in_worktree) {
            for dir in projects::Projects::load(Path::new(&data)).extra_folders(&ws) {
                custom_flags.extend(["--add-dir".to_string(), dir]);
            }
        }
        // MCP servers and skills off in this chat.
        custom_flags.extend(tool_overrides::claude_flags(&lock(&self.conv.state).chat_tools_off()));
        let launch = claude::ClaudeLaunchConfig {
            env,
            custom_flags,
            process_wrapper: settings.ui.process_wrapper.clone(),
            use_python_env: settings.ui.use_python_env,
        };
        let tools_mcp = lock(&self.conv.state).data_dir.as_deref().and_then(|d| tools_mcp_config(Path::new(d)));
        // Isolation Mode: Claude Code runs inside the container, from the
        // engines volume the app fills after Launch.
        let container = engine::runtime::isolation_target(workspace.as_deref());
        if let Some(target) = &container {
            if !target.has(korupsi_isolation::CLAUDE_IN_CONTAINER) {
                lock(&self.conv.state).push(ItemKind::Notice {
                    text: "Claude Code isn't reachable in the isolated container yet: it's still being put there (the first time it downloads about 340 MB), or the container is restarting. Send again in a moment.".into(),
                    is_error: true,
                });
                return false;
            }
        }
        let rehost = |cmd: &std::process::Command| match &container {
            Some(target) => korupsi_isolation::rehost_claude(cmd, target),
            None => Err(std::io::Error::other("no container")),
        };
        let options = StartOptions {
            install: &install,
            workspace: workspace.as_deref(),
            model: &model,
            permission_mode: &mode,
            effort: &effort,
            resume: resume.as_deref(),
            fork: fork && resume.is_some(),
            resume_at: resume_at.as_deref().filter(|_| resume.is_some()),
            continue_interrupted,
            worktree: worktree.as_deref(),
            log: lock(&self.conv.state).data_dir.as_deref().map(|d| extras::log_path(Path::new(d))),
            teleport: teleport.as_deref(),
            launch: Some(&launch),
            allow_bypass,
            append_system_prompt: None,
            append_system_prompt_file: None,
            mcp_config: tools_mcp.as_deref(),
            rehost: container.is_some().then_some(&rehost as &(dyn Fn(&std::process::Command) -> std::io::Result<std::process::Command> + Sync)),
        };
        match Session::start(options, on_event, on_exit) {
            Ok(session) => {
                if container.is_some() {
                    lock(&self.conv.state).push(ItemKind::Notice {
                        text: "Claude Code runs inside the isolated container: its shell, files and temp folder are the container's. To sign in (no Terminal needed), open Settings → Account & Plan or type /login — this account applies only inside isolated containers.".into(),
                        is_error: false,
                    });
                }
                let engine = Engine::Claude(session);
                {
                    let mut s = lock(&self.conv.state);
                    s.caps = engine.caps();
                    // The old process's background work can't report any more.
                    s.end_background_tasks();
                }
                *lock(&self.conv.session) = Some(engine);
                *lock(&self.conv.last_activity) = Instant::now();
                // Anything asked before the process was there.
                flush_outbox(&self.conv.state, &self.conv.session);
                true
            }
            Err(e) => {
                lock(&self.conv.state).push(ItemKind::Notice { text: format!("Couldn't start Claude Code: {e}"), is_error: true });
                false
            }
        }
    }

    /// Reads the MCP servers and permission rules from the session (started
    /// for it if needed: Claude Code knows them, the files don't say all).
    fn refresh_live_config(&self) {
        // Claude Code's: no other engine has it, nor starts for it.
        if lock(&self.conv.state).engine != EngineKind::Claude || lock(&self.install).is_none() || !self.ensure_session() {
            return;
        }
        lock(&self.conv.state).request_live_config();
        flush_outbox(&self.conv.state, &self.conv.session);
    }
}

/// Spawns a dedicated tab (background when triggered by cron, foreground when
/// triggered manually) configured with the schedule's target engine, workspace,
/// optional isolated git worktree, and hard USD budget cap.
/// Loads saved conversation `id` into tab state `s`: transcript, engine,
/// checkpoints, worktree, mode. The caller drops the tab's old session.
/// `Err("")` when the list doesn't have it.
fn load_saved_into(s: &mut State, id: &str) -> Result<(), String> {
    let find = |s: &State| s.sessions.iter().find(|sess| sess.id == id).cloned();
    // The list may predate it (started in another tab): read it again.
    let summary = match (find(s), s.workspace.clone()) {
        (None, Some(ws)) => {
            s.sessions = history::list_sessions(Path::new(&ws));
            find(s)
        }
        (found, _) => found,
    };
    let Some(summary) = summary else { return Err(String::new()) };
    let history::Loaded { items, session_id, cost, reply_uuids } = history::load_session(&summary.path)?;
    let session_usage = history::load_session_model_usage(&summary.path);
    s.clear();
    // It resumes on the engine that had it.
    s.set_engine(summary.engine);
    let mut items = items;
    if let (Some(dir), Some(ws)) = (s.data_dir.as_deref(), s.workspace.as_deref()) {
        let saved_cps = checkpoint::load_session(Path::new(dir), ws, &session_id);
        if !saved_cps.is_empty() {
            let cp_map: std::collections::HashMap<usize, checkpoint::Checkpoint> = saved_cps.into_iter().collect();
            let mut turn_ord = 0usize;
            for item in &mut items {
                if let ItemKind::User { checkpoint: ref mut slot, .. } = item.kind {
                    if let Some(cp) = cp_map.get(&turn_ord) {
                        *slot = Some(cp.clone());
                    }
                    turn_ord += 1;
                }
            }
        }
    }
    s.load_items(items);
    // Rating and forking a reply work as they did live.
    s.reply_uuids = reply_uuids;
    // The API model's memory is gone after a restart: the
    // next message carries the conversation so far.
    if summary.engine == EngineKind::Api {
        let earlier = state::transcript_text(&s.items);
        s.seed_context = Some(earlier).filter(|t| !t.trim().is_empty());
    }
    s.chat_end = None;
    s.session_id = Some(session_id);
    // A worktree's conversation resumes in the worktree's folder.
    s.session_cwd = summary.worktree.clone();
    s.custom_title = summary.renamed.then(|| summary.title.clone());
    // A limit reset it was waiting for before a restart (A16):
    // the tick carries it out, now if it's past.
    s.limit = s.meta.limits.get(id).map(|&(resets_at, resume)| crate::state::LimitHold {
        resets_at,
        known: true,
        plan: if resume { crate::state::LimitPlan::Resume } else { crate::state::LimitPlan::Snooze },
    });
    s.bookmarks = s.data_dir.as_deref().map(|dir| bookmarks::load(Path::new(dir), id)).unwrap_or_default();
    s.title_requested = true;
    s.total_cost_usd = cost;
    s.session_model_usage = session_usage;
    s.sync_logged_usage();
    s.history_open = false;
    s.settings_open = false;
    s.usage_open = false;
    let remembered = s.data_dir.as_deref().and_then(|dir| modes::mode_for(Path::new(dir), id));
    if let Some(mode) = remembered.and_then(|m| s.offered_modes().into_iter().find(|(o, _)| *o == m)) {
        s.permission_mode = mode.0.to_string();
    }
    // Not the workspace's usage: the same for every
    // conversation, and Usage reads it again when opened.
    if let Some(ws) = s.workspace.clone() {
        let p = Path::new(&ws);
        s.sessions = history::list_sessions(p);
        s.mcp_servers = mcp::list_servers(Some(p));
    }
    Ok(())
}

/// Starts scheduled task `sc` (or a webhook's) in a new background tab;
/// a one-thread schedule's run goes to its chat instead, and
/// reopens it when it was closed.
fn dispatch_scheduled_task(
    sc: &scheduler::Schedule,
    mut tab: State,
    tabs: &Tabs,
    install: &Arc<Mutex<Option<Install>>>,
    settings: &Arc<Mutex<ClaudeSettings>>,
    renderer: &Renderer,
    focus: bool,
) -> Result<(), String> {
    let shared_for = |conv: Conv| Shared { conv, tabs: tabs.clone(), install: install.clone(), settings: settings.clone(), renderer: renderer.clone() };
    if sc.one_thread() {
        if let Some(conv) = scheduled_thread(sc, tabs) {
            return deliver_scheduled(sc, shared_for(conv), focus);
        }
    }
    if !sc.workspace.trim().is_empty() {
        tab.workspace = Some(sc.workspace.clone());
    }
    // Its chat was closed: open it again (a fresh-session one starts anew).
    let reopened = sc.destination == scheduler::DEST_THREAD && !sc.thread_id.is_empty() && load_saved_into(&mut tab, &sc.thread_id).is_ok();
    if !reopened {
        let target_engine = EngineKind::from_id(&sc.engine).unwrap_or(tab.default_engine);
        tab.set_engine(target_engine);
        tab.custom_title = Some(format!("⏰ {}", sc.name));
    }
    // Its session starts after this: on the task's model.
    let kind = tab.engine;
    tab.set_model_for(kind, &sc.model);
    mark_scheduled(&mut tab, sc);
    if sc.auto_worktree && !reopened {
        let slug = scheduler::worktree_slug(&sc.name, scheduler::now_secs());
        tab.worktree_name = Some(slug.clone());
        tab.push(ItemKind::Notice {
            text: format!("Scheduled task “{}” running in isolated worktree `{slug}`.", sc.name),
            is_error: false,
        });
    }
    let conv = Conv::new(tab);
    let opened = if focus { tabs.open(conv.clone()) } else { tabs.open_background(conv.clone()) };
    if !opened {
        return Err(format!("All {} tabs are still working — wait for one to finish to run scheduled tasks.", tabs::MAX_TABS));
    }
    let shared = shared_for(conv);
    let prompt = sc.prompt.clone();
    std::thread::spawn(move || shared.run_scheduled(prompt));
    renderer.mark(Change::Full);
    Ok(())
}

/// Watched pull requests: each read now and then; fixes go to
/// its chat the way a one-thread schedule's runs do (reopening it if it
/// was closed), and a merged or closed PR archives its chat.
fn watch_prs(dir: String, tabs: Tabs, renderer: Renderer, install: Arc<Mutex<Option<Install>>>, settings: Arc<Mutex<ClaudeSettings>>) {
    std::thread::spawn(move || loop {
        show_watched(&tabs, &pr_watch::load(Path::new(&dir)));
        std::thread::sleep(Duration::from_secs(diagnostics::ActivityProfile::current().poll_secs(90)));
        let data = Path::new(&dir);
        let mut list = pr_watch::load(data);
        let mut finished = Vec::new();
        for w in &mut list {
            let st = match pr_watch::fetch(Path::new(&w.dir), w.number) {
                Ok(st) => st,
                Err(e) => {
                    w.last = format!("couldn't read it: {e}");
                    continue;
                }
            };
            for step in pr_watch::decide(w, &st) {
                match step {
                    pr_watch::Step::Fix(prompt) => {
                        let sc = scheduler::Schedule {
                            id: format!("prwatch-{}", w.session),
                            name: format!("PR #{}", w.number),
                            cron: String::new(),
                            timezone: String::new(),
                            workspace: w.workspace.clone(),
                            engine: String::new(),
                            prompt,
                            auto_worktree: false,
                            max_budget_usd: 0.0,
                            enabled: true,
                            last_run_at: 0,
                            last_status: String::new(),
                            history: Vec::new(),
                            destination: scheduler::DEST_THREAD.into(),
                            delivery: scheduler::DELIVERY_QUEUE.into(),
                            gate_script: String::new(),
                            thread_id: w.session.clone(),
                            model: String::new(),
                        };
                        let tab = lock(&tabs.active().state).for_new_tab();
                        if let Err(e) = dispatch_scheduled_task(&sc, tab, &tabs, &install, &settings, &renderer, false) {
                            w.last = e;
                        }
                    }
                    pr_watch::Step::EnableAutoMerge => {
                        if let Err(e) = pr_watch::enable_auto_merge(Path::new(&w.dir), w.number) {
                            notice_session(&tabs, &w.session, format!("Couldn't turn on auto-merge for #{}: {e}", w.number), true);
                        }
                    }
                    pr_watch::Step::Finished { archive, merged } => {
                        finished.push(w.session.clone());
                        let what = if merged { "merged" } else { "closed" };
                        let left = worktree::uncommitted(Path::new(&w.dir));
                        if archive && left == 0 {
                            let active_ws = lock(&tabs.active().state).workspace.clone();
                            if active_ws.as_deref() == Some(w.workspace.as_str()) {
                                update_meta(&tabs, |m| m.archive(&w.session));
                            } else {
                                let mut m = session_meta::SessionMeta::load(data, &w.workspace);
                                m.archive(&w.session);
                                m.save(data, &w.workspace);
                            }
                            notice_session(&tabs, &w.session, format!("#{} was {what}: this chat is archived.", w.number), false);
                        } else if archive {
                            notice_session(&tabs, &w.session, format!("#{} was {what}, but {left} file(s) here are uncommitted, so this chat isn't archived.", w.number), false);
                        } else {
                            notice_session(&tabs, &w.session, format!("#{} was {what}; stopped watching it.", w.number), false);
                        }
                    }
                    pr_watch::Step::GiveUp(text) => {
                        finished.push(w.session.clone());
                        notice_session(&tabs, &w.session, text, true);
                    }
                }
            }
        }
        pr_watch::merge_back(data, &list, &finished);
        renderer.mark(Change::Full);
    });
}

/// Guest messages waiting for the host: each told once to its
/// chat, with how to let it in.
fn watch_guests(tabs: Tabs, renderer: Renderer) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(3));
        let dir = makelar_daemon::protocol::default_daemon_dir();
        let now = makelar_daemon::protocol::now_secs();
        let mut news: Vec<(String, String)> = Vec::new();
        let any = makelar_daemon::share::update_guests(&dir, now, |list| {
            for g in list.iter_mut() {
                for m in g.pending.iter().filter(|m| !g.announced.contains(&m.id)) {
                    news.push((g.session_id.clone(), format!("Guest {} asks to add: “{}” — /guest allow {} or /guest deny {}", m.author, m.text, m.id, m.id)));
                }
                g.announced = g.pending.iter().map(|m| m.id.clone()).collect();
            }
        });
        if any.is_ok() && !news.is_empty() {
            for (session, text) in news {
                notice_session(&tabs, &session, text, false);
            }
            renderer.mark(Change::Full);
        }
    });
}

/// The watched chats, for the sidebar's eye and the chat's card.
fn show_watched(tabs: &Tabs, list: &[pr_watch::Watch]) {
    let watched: Vec<(String, u64, String)> = list.iter().map(|w| (w.session.clone(), w.number, w.last.clone())).collect();
    for conv in tabs.all() {
        lock(&conv.state).pr_watched = watched.clone();
    }
}

/// A notice in the open tab of conversation `session` (none: dropped).
fn notice_session(tabs: &Tabs, session: &str, text: String, is_error: bool) {
    if let Some(conv) = tabs.all().into_iter().find(|c| lock(&c.state).session_id.as_deref() == Some(session)) {
        lock(&conv.state).push(ItemKind::Notice { text, is_error });
    }
}

/// The open tab a one-thread schedule's runs go to.
fn scheduled_thread(sc: &scheduler::Schedule, tabs: &Tabs) -> Option<Conv> {
    tabs.all().into_iter().find(|c| {
        let s = lock(&c.state);
        s.scheduled_task_id.as_deref() == Some(sc.id.as_str()) || (!sc.thread_id.is_empty() && s.session_id.as_deref() == Some(sc.thread_id.as_str()))
    })
}

/// Tab `s` owes schedule `sc` one more run record; its budget counts from now.
fn mark_scheduled(s: &mut State, sc: &scheduler::Schedule) {
    s.scheduled_task_id = Some(sc.id.clone());
    s.scheduled_budget_usd = (sc.max_budget_usd > 0.0).then_some(sc.max_budget_usd);
    s.scheduled_budget_stopped = false;
    s.scheduled_runs += 1;
    s.scheduled_cost_base = s.session_estimated_cost();
}

/// A one-thread schedule's run, into its open chat. While the chat works
/// the prompt waits for the turn to end (`queue`), or goes in mid-turn
/// to an engine that takes it when nothing waits on the user (`steer`).
/// A fresh-session schedule drops the old session first.
fn deliver_scheduled(sc: &scheduler::Schedule, shared: Shared, focus: bool) -> Result<(), String> {
    let conv = shared.conv.clone();
    let mut s = lock(&conv.state);
    if s.running {
        if sc.destination == scheduler::DEST_FRESH {
            return Err("Its last run is still working.".into());
        }
        mark_scheduled(&mut s, sc);
        let uuid = events::new_uuid();
        s.queued.push(Queued { uuid: uuid.clone(), text: sc.prompt.clone(), images: Vec::new() });
        if sc.delivery == scheduler::DELIVERY_STEER && s.caps.queue && s.pending_permissions() == 0 {
            let msg = Op::Prompt { text: s.engine_prompt(&sc.prompt), images: Vec::new(), uuid: Some(uuid) };
            drop(s);
            let sent = lock(&conv.session).as_ref().map(|engine| engine.send(&msg));
            if matches!(sent, Some(Ok(()))) {
                *lock(&conv.last_activity) = Instant::now();
                shared.renderer.mark(Change::Full);
                return Ok(());
            }
            s = lock(&conv.state);
        }
        // Goes out from the panel when the turn ends.
        s.drain_queue = true;
        drop(s);
        shared.renderer.mark(Change::Full);
        return Ok(());
    }
    if sc.destination == scheduler::DEST_FRESH {
        let (cwd, worktree) = (s.session_cwd.clone(), s.worktree_name.clone());
        let engine = EngineKind::from_id(&sc.engine).unwrap_or(s.engine);
        drop(s);
        lock(&conv.session).take();
        s = lock(&conv.state);
        s.clear();
        s.set_engine(engine);
        s.set_model_for(engine, &sc.model);
        s.session_cwd = cwd;
        s.worktree_name = worktree;
        s.custom_title = Some(format!("⏰ {}", sc.name));
    }
    mark_scheduled(&mut s, sc);
    drop(s);
    if focus {
        if let Some(n) = shared.tabs.all().iter().position(|c| Arc::ptr_eq(&c.state, &conv.state)) {
            shared.tabs.select(n);
        }
    }
    let prompt = sc.prompt.clone();
    let renderer = shared.renderer.clone();
    std::thread::spawn(move || shared.run_scheduled(prompt));
    renderer.mark(Change::Full);
    Ok(())
}

impl ClaudePanel {
    fn find_tab_by_phone_id(&self, id: &str) -> Option<Conv> {
        self.tabs.all().into_iter().find(|conv| {
            let s = lock(&conv.state);
            s.session_id.as_deref() == Some(id)
                || phone_sync::draft_session_id(s.draft_id) == id
        })
    }

    fn handle_phone_event(&mut self, kind: &str, params: &Value, ui: &mut Ui) {
        match kind {
            "sync" => {
                let enabled = params["enabled"].as_bool().unwrap_or(false);
                phone_sync::set_enabled(enabled);
                if enabled {
                    phone_sync::publish(&self.tabs, true, false);
                }
            }
            "permission" => {
                let Some(req_id) = params["requestId"].as_str() else { return };
                let allow = params["allow"].as_bool().unwrap_or(false);
                let decision = if allow { Decision::Allowed } else { Decision::Denied };
                let owner = self
                    .tabs
                    .all()
                    .into_iter()
                    .find(|c| lock(&c.state).permission_request(req_id).is_some());
                if let Some(owner) = owner {
                    self.on_conv(owner, |panel| panel.answer(req_id, decision, DENIED_MESSAGE));
                    self.renderer.mark(Change::Full);
                    phone_sync::publish(&self.tabs, false, false);
                }
            }
            "interrupt" => {
                let target_id = params["sessionId"].as_str();
                let owner = target_id
                    .and_then(|id| self.find_tab_by_phone_id(id))
                    .unwrap_or_else(|| self.tabs.active());
                if let Some(engine) = lock(&owner.session).as_ref() {
                    let _ = engine.send(&Op::Interrupt { cancel_queued: true });
                }
                lock(&owner.state).queued.clear();
                self.renderer.mark(Change::Full);
                phone_sync::publish(&self.tabs, false, false);
            }
            // The phone's title menu: the same pins as the sidebar's.
            "pin" => {
                let Some(id) = params["sessionId"].as_str().filter(|s| !s.is_empty()) else { return };
                let want = params["pinned"].as_bool().unwrap_or(true);
                let Some(dir) = lock(&self.state).data_dir.clone() else { return };
                let dir = Path::new(&dir);
                let mut p = projects::Projects::load(dir);
                if p.pinned.contains(id) != want {
                    p.toggle_pin(id);
                    p.save(dir);
                }
                refresh_sessions(&self.state, &self.tabs);
                self.renderer.mark(Change::Full);
                phone_sync::publish(&self.tabs, true, false);
            }
            "send" => {
                let text = params["text"].as_str().unwrap_or("").trim().to_string();
                let files: Vec<String> = params["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                if text.is_empty() && files.is_empty() {
                    return;
                }
                let target_id = params["sessionId"].as_str().filter(|s| !s.is_empty());
                if let Some(id) = target_id {
                    if let Some(owner) = self.find_tab_by_phone_id(id) {
                        self.on_conv(owner, |panel| {
                            if !files.is_empty() {
                                panel.attach_paths(files.iter().map(String::as_str));
                            }
                            let composed = panel.with_attached_files(text);
                            panel.send(composed, ui);
                        });
                    } else {
                        self.open_session(id);
                        if !files.is_empty() {
                            self.attach_paths(files.iter().map(String::as_str));
                        }
                        let composed = self.with_attached_files(text);
                        self.send(composed, ui);
                    }
                } else {
                    let reuse_active = {
                        let s = lock(&self.state);
                        !s.running && s.items.is_empty() && s.session_id.is_none()
                    };
                    if !reuse_active {
                        let tab = lock(&self.state).for_new_tab();
                        self.open_tab(tab);
                    }
                    if !files.is_empty() {
                        self.attach_paths(files.iter().map(String::as_str));
                    }
                    let composed = self.with_attached_files(text);
                    self.send(composed, ui);
                }
                self.renderer.mark(Change::Full);
                phone_sync::publish(&self.tabs, false, false);
            }
            _ => {}
        }
    }
}

impl App for ClaudePanel {
    fn view(&self) -> Node {
        let (tabs, active) = self.tabs.infos();
        let s = lock(&self.state);
        render::publish_values(view::host_values(&s, &tabs), false);
        let node = view::root(&s, &tabs, active);
        drop(s);
        phone_sync::publish(&self.tabs, false, false);
        node
    }

    /// A host that draws the header itself says so (`hostChrome`); every
    /// tab, open now or later (`for_new_tab`), leaves it to the host. The
    /// host's panel may be new: it gets every value again.
    fn on_panel_opened(&mut self, params: &Value, _ui: &mut Ui) {
        let host_chrome = params["hostChrome"].as_i64().is_some_and(|v| v > 0);
        for conv in self.tabs.all() {
            lock(&conv.state).host_chrome = host_chrome;
        }
        let (tabs, _) = self.tabs.infos();
        render::publish_values(view::host_values(&lock(&self.state), &tabs), true);
        if host_chrome {
            refresh_worktrees(&self.tabs, &self.renderer);
            for conv in self.tabs.all() {
                refresh_changes(&conv.state, &self.renderer);
            }
        }
    }

    fn on_initialize(&mut self, params: &InitializeParams) {
        let loaded_settings = ClaudeSettings::load(params.workspace.as_deref());
        {
            let mut s = lock(&self.state);
            s.workspace = params.workspace.clone();
            s.data_dir = params.data_directory.clone();
            if let Some(dir) = &params.data_directory {
                chat_log::init(Path::new(dir));
            }
            s.apply_settings(&loaded_settings);
            // The picker's choice, else `makelarCode.engine`, else Claude Code.
            let choice = params.data_directory.as_deref().map(|d| engine::choice::Choice::load(Path::new(d))).unwrap_or_default();
            s.default_engine = choice.engine.unwrap_or(loaded_settings.engine);
            s.antigravity_model = choice.antigravity_model.unwrap_or_else(|| engine::antigravity::DEFAULT_MODEL.into());
            s.antigravity_effort = choice.antigravity_effort.unwrap_or_default();
            s.codex_model = choice.codex_model.unwrap_or_else(|| "default".into());
            s.acp_models = choice.acp_models;
            if let Some(dir) = params.data_directory.as_deref() {
                let (dis_s, dis_r) = memory::load_disabled_customizations(Path::new(dir));
                s.disabled_skills = dis_s;
                s.disabled_rules = dis_r;
            }
            let ws_path = params.workspace.as_deref().map(Path::new);
            s.custom_index = agent_runtime::skills::CustomizationIndex::discover(ws_path, &s.disabled_skills, &s.disabled_rules);
            s.cross_hooks = agent_runtime::hooks::HookRegistry::load(ws_path, true);
            s.sandbox_policy = agent_runtime::sandbox::SandboxPolicy::load(ws_path);
            // The models offered last time, until they're asked again.
            if let Some(dir) = params.data_directory.as_deref() {
                let cache = engine::model_cache::ModelCache::load(Path::new(dir));
                s.models = cache.claude;
                s.agy_models = cache.antigravity;
                // And which engines could run, until they're checked again.
                s.engine_checks = engine::status::load_cache(Path::new(dir));
            }
            s.context_tip_at = choice.context_tip;
            s.antigravity_window = choice.antigravity_window;
            if let Some(to) = choice.failover.as_deref().map(EngineKind::from_id) {
                s.failover_engine = to;
            }
            // The last picked model and effort win over the settings' model.
            if let Some(model) = choice.claude_model {
                s.chosen_model = model;
            }
            if let Some(effort) = choice.claude_effort {
                s.chosen_effort = effort;
            }
            let first = s.default_engine;
            s.set_engine(first);
            s.focus_view = loaded_settings.ui.focus_view;
            s.onboarding_hidden = loaded_settings.ui.hide_onboarding
                || params.data_directory.as_deref().is_some_and(|d| Path::new(d).join("onboarding-hidden").exists());
            // The first start: Welcome, once.
            s.welcome_open = params.data_directory.as_deref().is_some_and(|d| !Path::new(d).join("welcomed").exists());
            if let Some(mode) = loaded_settings.initial_permission_mode.as_deref().and_then(|m| s.starting_mode(m)) {
                s.permission_mode = mode.to_string();
            }
            s.initialized = true;
            if let Some(ws) = params.workspace.as_deref() {
                let p = std::path::Path::new(ws);
                s.sessions = history::list_sessions(p);
                s.workspace_model_usage = history::aggregate_workspace_model_usage(p);
                s.mcp_servers = mcp::list_servers(Some(p));
                s.graph_available = graph::is_available();
                s.graph_status = graph::check_status(p);
            } else {
                s.mcp_servers = mcp::list_servers(None);
                s.graph_available = graph::is_available();
                s.graph_status = None;
            }
            s.quota = claude::fetch_quota_status(&s.auth_status);
        }
        *lock(&self.settings) = loaded_settings;
        self.restore_tabs();
        // Not before a project is open: the checks run every engine's CLI
        // and the login shell, which may read Documents, Desktop or a
        // network drive, and a first start would open with macOS asking
        // about each. Until then the picker shows the last checks; Settings
        // and Refresh check too.
        if params.workspace.is_some() {
            self.check_engines();
        }
        let (install, tabs, renderer) = (self.install.clone(), self.tabs.clone(), self.renderer.clone());
        std::thread::spawn(move || load_commands(&install, &tabs, &renderer));
        if !cfg!(test) {
            // Webhook triggers, durable workflows, worktree cleanup.
            if let Some(dir) = params.data_directory.as_deref() {
                hub::start(dir, &self.tabs, &self.install, &self.settings, &self.renderer);
            }
            watch_memory(self.tabs.clone(), self.renderer.clone());
            // A managed policy that can't be read isn't applied: say so.
            if let Err(e) = policy::current() {
                lock(&self.state).push(ItemKind::Notice { text: format!("The managed policy isn't applied, it can't be read: {e}"), is_error: true });
            }
            // MCP sign-ins refreshed before they run out.
            if let Some(root) = params.data_directory.as_deref().and_then(|d| Path::new(d).parent()) {
                let ws = params.workspace.clone();
                mcp_oauth::refresh_in_background(root.to_path_buf(), move || {
                    mcp::list_servers(ws.as_deref().map(Path::new)).into_iter().filter(|s| s.remote()).map(|s| s.name).collect()
                });
            }
            if let Some(dir) = params.data_directory.clone() {
                watch_prs(dir.clone(), self.tabs.clone(), self.renderer.clone(), self.install.clone(), self.settings.clone());
                watch_guests(self.tabs.clone(), self.renderer.clone());
                let (tabs, renderer, install, settings) =
                    (self.tabs.clone(), self.renderer.clone(), self.install.clone(), self.settings.clone());
                std::thread::spawn(move || {
                    // Timed runs held while on battery.
                    let mut waiting: Vec<scheduler::Schedule> = Vec::new();
                    loop {
                        // Every 30 s, whatever the profile: a cron matches one minute.
                        std::thread::sleep(Duration::from_secs(30));
                        let now = scheduler::now_secs();
                        let mut list = scheduler::load(Path::new(&dir));
                        let mut due: Vec<scheduler::Schedule> = Vec::new();
                        let hold = diagnostics::ActivityProfile::current().defers_background(diagnostics::on_battery());
                        for sc in &mut list {
                            if sc.enabled && scheduler::is_due_with_tz(&sc.cron, now, sc.last_run_at, &sc.timezone) {
                                sc.last_run_at = now;
                                if hold {
                                    sc.last_status = "Waiting for power (Battery Saver)".into();
                                    if !waiting.iter().any(|w| w.id == sc.id) {
                                        waiting.push(sc.clone());
                                    }
                                } else {
                                    sc.last_status = "Running".into();
                                    due.push(sc.clone());
                                }
                            }
                        }
                        if hold {
                            let _ = scheduler::save(Path::new(&dir), &list);
                            continue;
                        }
                        for sc in waiting.drain(..) {
                            if !due.iter().any(|d| d.id == sc.id) {
                                if let Some(saved) = list.iter_mut().find(|l| l.id == sc.id && l.enabled) {
                                    saved.last_status = "Running".into();
                                    due.push(saved.clone());
                                }
                            }
                        }
                        if !due.is_empty() {
                            let _ = scheduler::save(Path::new(&dir), &list);
                            for sc in due {
                                let (dir, tabs, renderer, install, settings) =
                                    (dir.clone(), tabs.clone(), renderer.clone(), install.clone(), settings.clone());
                                std::thread::spawn(move || {
                                // Timed runs only: Run Now and webhooks are asked for.
                                if !sc.gate_script.trim().is_empty() {
                                    let cwd = if sc.workspace.is_empty() { lock(&tabs.active().state).workspace.clone().unwrap_or_default() } else { sc.workspace.clone() };
                                    match scheduler::run_gate(&sc.gate_script, Path::new(&cwd), scheduler::GATE_TIMEOUT) {
                                        scheduler::Gate::Passed => {}
                                        scheduler::Gate::Skipped(code) => {
                                            let code = code.map_or("a signal".to_string(), |c| c.to_string());
                                            scheduler::set_status(Path::new(&dir), &sc.id, &format!("Skipped: gate script exited {code}"));
                                            return;
                                        }
                                        scheduler::Gate::Failed(e) => {
                                            scheduler::record_completion(Path::new(&dir), &sc.id, "failed", &e);
                                            return;
                                        }
                                    }
                                }
                                let base = lock(&tabs.active().state).for_new_tab();
                                match dispatch_scheduled_task(&sc, base, &tabs, &install, &settings, &renderer, false) {
                                    Ok(()) => {
                                        korupsi_plugin_sdk::send_notify(
                                            &format!("Scheduled Task Started: {}", sc.name),
                                            &sc.prompt,
                                            "normal",
                                            None,
                                            true,
                                        );
                                    }
                                    Err(err) => {
                                        scheduler::record_completion(Path::new(&dir), &sc.id, "failed", &err);
                                        let conv = tabs.active();
                                        lock(&conv.state).push(ItemKind::Notice {
                                            text: format!("Scheduled task “{}” couldn't start: {err}", sc.name),
                                            is_error: true,
                                        });
                                        renderer.mark(Change::Full);
                                    }
                                }
                                });
                            }
                        }
                    }
                });
            }
        }
    }

    fn on_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        if action.starts_with("acp_") && self.acp_registry_action(action, values, ui) {
            return;
        }
        // Hidden from the view already; a stale one (an older render) does nothing.
        // Engine-independent Claude settings/customize actions remain allowed while
        // the host Settings page is open, even when the active chat runs another engine.
        let allowed = lock(&self.state).caps.allows(action)
            || (host_settings::is_shown() && host_settings::allows_from_other_engine(action));
        if !allowed {
            eprintln!("makelar-code: this engine doesn't offer {action}");
            return ui.skip_render();
        }
        // The source-control hub and Automations.
        if action.starts_with("scm_") {
            return self.scm_action(action, values, ui);
        }
        if action.starts_with("auto_") {
            return self.auto_action(action, values, ui);
        }
        if action.starts_with("devices_") {
            return self.devices_action(action, values);
        }
        if action.starts_with("eng_cfg_") || action == "eng_opt" || action.starts_with("eng_run:") {
            return self.engine_config_action(action, values);
        }
        // In this order: an action belongs to the first area that takes it.
        type Handler = fn(&mut ClaudePanel, &str, &Values, &mut Ui) -> bool;
        const AREAS: &[Handler] = &[
            ClaudePanel::turn_action,
            ClaudePanel::settings_action,
            ClaudePanel::workspace_action,
            ClaudePanel::history_action,
            ClaudePanel::input_action,
            ClaudePanel::preferences_action,
            ClaudePanel::engine_action,
        ];
        for area in AREAS {
            if area(self, action, values, ui) {
                return;
            }
        }
        self.verb_action(action, values, ui);
    }

    /// A Claude settings file opened or saved in the editor: Claude Code
    /// checks it, and its problems show above it. Also handles live phone bridge
    /// control events (`phone:*`) forwarded by the desktop host.
    fn on_editor_event(&mut self, params: &Value, ui: &mut Ui) {
        ui.skip_render();
        let Some(kind) = params["type"].as_str() else { return };
        if let Some(phone_kind) = kind.strip_prefix("phone:") {
            self.handle_phone_event(phone_kind, params, ui);
            return;
        }
        let Some(path) = params["path"].as_str() else { return };
        if !matches!(kind, "activeFile" | "saved") || !extras::is_claude_settings(path) || lock(&self.install).is_none() {
            return;
        }
        let path = path.to_string();
        let saved = kind == "saved";
        let shared = self.shared();
        std::thread::spawn(move || {
            if saved {
                // Claude Code reads a changed settings file on its own; give it a moment.
                std::thread::sleep(Duration::from_millis(800));
            }
            if !shared.ensure_session() {
                return;
            }
            let ask = lock(&shared.conv.state).control(Control::SettingsErrors { path: Some(path) }, serde_json::json!({ "subtype": "get_settings" }));
            lock(&shared.conv.state).outbox.push(ask);
            flush_outbox(&shared.conv.state, &shared.conv.session);
        });
    }

    fn on_editor_reply(&mut self, tag: &str, reply: korupsi_plugin_sdk::editor::Reply, ui: &mut Ui) {
        if let Some(request_id) = tag.strip_prefix("diff-permission:") {
            // The tab that asked, which may not be the one shown now.
            let owner = self.tabs.all().into_iter().find(|c| lock(&c.state).permission_request(request_id).is_some());
            if let Some(owner) = owner {
                if !Arc::ptr_eq(&owner.state, &self.state) {
                    let tag = tag.to_string();
                    return self.on_conv(owner, |panel| panel.on_editor_reply(&tag, reply, ui));
                }
            }
            if let Ok(val) = reply {
                let accepted = val["accepted"].as_bool().unwrap_or(false);
                // Some of the change's hunks kept: the host sends the text.
                match (accepted, val["text"].as_str()) {
                    (true, Some(merged)) => {
                        let (kept, total) = (val["keptHunks"].as_u64().unwrap_or(0), val["hunks"].as_u64().unwrap_or(0));
                        self.answer_partially(request_id, merged, kept, total);
                    }
                    (true, None) => self.respond(request_id, Decision::Allowed, DENIED_MESSAGE, true, None),
                    (false, _) => self.respond(request_id, Decision::Denied, DENIED_MESSAGE, true, None),
                }
                // "Accept edits automatically from now on": the conversation's
                // mode becomes Edit automatically (the mode menu turns it back).
                if accepted && val["always"].as_bool().unwrap_or(false) && lock(&self.state).permission_mode != "acceptEdits" {
                    self.set_mode("acceptEdits");
                    lock(&self.state).push(ItemKind::Notice {
                        text: "Edits now apply without a review (Edit automatically). Choose Ask before edits in the mode menu to review them again.".into(),
                        is_error: false,
                    });
                }
            }
        } else {
            ui.skip_render();
        }
    }
}

/// Sends the state's outbox to the session (kept for later without one) and
/// opens the pages it asked for. Never holds both locks at once: the
/// activity thread takes them in the other order.
fn flush_outbox(state: &Mutex<State>, session: &Mutex<Option<Engine>>) {
    let (messages, urls, editor_requests) = {
        let mut s = lock(state);
        (std::mem::take(&mut s.outbox), std::mem::take(&mut s.open_urls), std::mem::take(&mut s.editor_requests))
    };
    for (method, params) in editor_requests {
        korupsi_plugin_sdk::editor::request_with(&method, params, |_| {});
    }
    for url in urls {
        korupsi_plugin_sdk::sys::open_url(&url);
    }
    if messages.is_empty() {
        return;
    }
    let unsent = match lock(session).as_ref() {
        Some(live) => {
            for m in &messages {
                let _ = live.send(m);
            }
            None
        }
        None => Some(messages),
    };
    if let Some(unsent) = unsent {
        lock(state).outbox.splice(0..0, unsent);
    }
}

/// Changes the conversations' remembered facts (archive, groups, unread,
/// tabs) on disk and in every tab. Read fresh first: tabs share the file.
/// Renames the shown conversation: in its transcript when it has one,
/// and in the running session; otherwise once Claude Code knows it.
/// The text generator's settings (`makelarCode.textGen.*`) and what it
/// runs with, for the conversation in `state`.
pub(crate) fn textgen_env(state: &Mutex<State>, install: &Mutex<Option<Install>>) -> (textgen::Config, textgen::Env) {
    let (workspace, data_dir) = {
        let s = lock(state);
        (s.workspace.clone(), s.data_dir.clone())
    };
    let env = textgen::Env {
        install: lock(install).clone(),
        makelar_data: data_dir.as_deref().map(|d| engine::makelar::data_dir(Path::new(d))),
        workspace: workspace.clone(),
    };
    (settings::textgen_config(workspace.as_deref()), env)
}

fn rename_conv(state: &Mutex<State>, session: &Mutex<Option<Engine>>, tabs: &Tabs, title: &str) {
    if title.is_empty() {
        return;
    }
    let (session_id, live) = {
        let mut s = lock(state);
        s.custom_title = Some(title.to_string());
        s.renaming = false;
        (s.session_id.clone(), lock(session).is_some())
    };
    match session_id {
        // The running session writes the title to the transcript itself.
        Some(id) if live => {
            let msg = lock(state).control(
                Control::Ignore,
                serde_json::json!({ "subtype": "rename_session", "title": title, "source": "host", "session_id": id }),
            );
            lock(state).outbox.push(msg);
            flush_outbox(state, session);
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                if s.session_id.as_deref() == Some(id.as_str()) {
                    s.custom_title = Some(title.to_string());
                }
            }
        }
        Some(id) => rename_saved_in(state, tabs, &id, title),
        None => lock(state).rename_pending = true,
    }
}

/// Renames saved conversation `id` (a `custom-title` entry in its
/// transcript), and the tab showing it.
fn rename_saved_in(state: &Mutex<State>, tabs: &Tabs, id: &str, title: &str) {
    if title.is_empty() {
        return;
    }
    let ws = lock(state).workspace.clone();
    let Some(ws) = ws else { return };
    // A worktree's transcript isn't in the workspace's project.
    let known = lock(state).sessions.iter().find(|x| x.id == id).map(|x| x.path.clone());
    let path = known.or_else(|| history::session_file(Path::new(&ws), id));
    let result = path.ok_or_else(|| "The conversation isn't saved yet.".to_string()).and_then(|p| history::rename_session(&p, id, title));
    for conv in tabs.all() {
        let mut s = lock(&conv.state);
        if s.session_id.as_deref() == Some(id) {
            s.custom_title = Some(title.to_string());
        }
    }
    let mut s = lock(state);
    s.history_renaming = None;
    s.sessions = history::list_sessions(Path::new(&ws));
    if let Err(e) = result {
        s.push(ItemKind::Notice { text: format!("Couldn't rename: {e}"), is_error: true });
    }
}

fn update_meta(tabs: &Tabs, f: impl FnOnce(&mut session_meta::SessionMeta)) {
    let shown = tabs.active();
    let (dir, ws) = {
        let s = lock(&shown.state);
        (s.data_dir.clone(), s.workspace.clone())
    };
    let (Some(dir), Some(ws)) = (dir, ws) else { return };
    let mut meta = session_meta::SessionMeta::load(Path::new(&dir), &ws);
    f(&mut meta);
    meta.save(Path::new(&dir), &ws);
    for conv in tabs.all() {
        lock(&conv.state).meta = meta.clone();
    }
}

/// Remembers the open tabs (their conversations) and the shown one.
fn save_tabs(tabs: &Tabs) {
    let ids: Vec<Option<String>> = tabs.all().iter().map(|c| lock(&c.state).session_id.clone()).collect();
    let active = tabs.active_index();
    // Tabs without a conversation yet aren't restored.
    let shown = ids[..active.min(ids.len())].iter().filter(|i| i.is_some()).count();
    let open: Vec<String> = ids.into_iter().flatten().collect();
    update_meta(tabs, |m| {
        m.active_tab = shown.min(open.len().saturating_sub(1));
        m.open_tabs = open;
    });
}

/// Antigravity keeps its conversations where the history can't read them:
/// saves the shown one's transcript (`history::save_agy_session`).
fn save_agy_transcript(state: &Arc<Mutex<State>>) {
    let s = lock(state);
    // Claude Code and Makelar (Grok) keep their own transcripts.
    if matches!(s.engine, EngineKind::Claude | EngineKind::Makelar) {
        return;
    }
    let (Some(dir), Some(id)) = (s.data_dir.as_deref(), s.session_id.as_deref()) else { return };
    let Some(ws) = s.workspace.as_deref() else { return };
    let worktree = s.session_cwd.as_deref().filter(|c| *c != ws);
    if let Err(e) = history::save_engine_session(Path::new(dir), s.engine, id, Path::new(ws), worktree, &s.items) {
        eprintln!("[makelar-code] Couldn't save the {} conversation: {e}", s.engine.label());
    }
}

/// Extracts the code inside the first Markdown fenced code block (supporting
/// partial/streaming blocks before the closing fence), or returns trimmed text.
fn extract_fenced_code(raw: &str) -> String {
    let Some(open) = raw.find("```") else {
        return raw.trim().to_string();
    };
    let after_open = &raw[open + 3..];
    let body_start = match after_open.find('\n') {
        Some(nl) => nl + 1,
        None => return String::new(),
    };
    let body = &after_open[body_start..];
    match body.find("\n```") {
        Some(close) => body[..close].to_string(),
        None => body.trim_end_matches('`').to_string(),
    }
}

/// Records one structured audit entry (best-effort; scrubbed via `korupsi-vault`).
fn record_audit(s: &State, tool: &str, target: String, decision: &str, is_error: bool, summary: String) {
    let Some(dir) = s.data_dir.as_deref() else { return };
    let model = if !s.model.is_empty() { s.model.clone() } else { s.chosen_model.clone() };
    audit::append(
        Path::new(dir),
        s.workspace.as_deref(),
        &audit::AuditEntry {
            at: 0,
            engine: s.engine.id(),
            model,
            session_id: s.session_id.clone().unwrap_or_default(),
            tool: tool.to_string(),
            target,
            decision: decision.to_string(),
            is_error,
            summary,
        },
    );
}

/// Answers an engine's permission request from the user's rules when one
/// covers it (never for Claude Code, which applies them itself, nor for
/// the questions it asks the user). True when it answered.
fn answer_by_rule(state: &Arc<Mutex<State>>, live: &Arc<Mutex<Option<engine::Engine>>>, request_id: &str, tool: &str, input: &Value) -> bool {
    let (engine, workspace) = {
        let s = lock(state);
        (s.engine, s.session_cwd.clone().or_else(|| s.workspace.clone()))
    };
    if engine == EngineKind::Claude || tool == events::ASK_TOOL || tool == agent_runtime::event::SECRET_TOOL || tool == "ExitPlanMode" {
        return false;
    }
    let rules = local_rules::Rules::load(workspace.as_deref().map(Path::new));
    let (decision, reply, note) = match rules.verdict(tool, input, workspace.as_deref().map(Path::new)) {
        local_rules::Verdict::Ask => return false,
        local_rules::Verdict::Allow(_) => (Decision::Allowed, Reply::Allow { input: input.clone() }, None),
        local_rules::Verdict::Deny(rule) => {
            let message = format!("Denied by the permission rule {rule}.");
            (Decision::Denied, Reply::Deny { message: message.clone() }, Some(message))
        }
    };
    {
        let mut s = lock(state);
        if s.decide(request_id, decision.clone()).is_none() {
            return false;
        }
        record_audit(
            &s,
            tool,
            audit::target_from_input(input),
            if matches!(decision, Decision::Denied) { "denied" } else { "auto" },
            false,
            note.clone().unwrap_or_default(),
        );
        if let Some(text) = note {
            s.push(ItemKind::Notice { text, is_error: false });
        }
    }
    if let Some(engine) = lock(live).as_ref() {
        let _ = engine.send(&Op::Answer { request_id: request_id.to_string(), reply });
    }
    true
}

/// Persists all turn checkpoints of the active session to disk so code rewind
/// remains available after closing and reopening the app.
fn persist_checkpoints(state: &Arc<Mutex<State>>) {
    let (dir, ws, sid, cps) = {
        let s = lock(state);
        let (Some(dir), Some(ws), Some(sid)) = (
            s.data_dir.clone(),
            s.workspace.clone(),
            s.session_id.clone(),
        ) else {
            return;
        };
        let mut cps = Vec::new();
        let mut turn_ord = 0usize;
        for item in &s.items {
            if let ItemKind::User { checkpoint, .. } = &item.kind {
                if let Some(cp) = checkpoint {
                    cps.push((turn_ord, cp.clone()));
                }
                turn_ord += 1;
            }
        }
        (dir, ws, sid, cps)
    };
    if !cps.is_empty() {
        checkpoint::save_session(Path::new(&dir), &ws, &sid, &cps);
    }
}

/// The workspace's branch and its local branches (`git`).
/// Re-reads the workspace's conversations off the event thread; the shown
/// tab's go to the host (Vibe mode's sidebar).
fn refresh_sessions(state: &Arc<Mutex<State>>, tabs: &Tabs) {
    let (state, tabs) = (state.clone(), tabs.clone());
    std::thread::spawn(move || {
        let (ws, dir) = {
            let s = lock(&state);
            (s.workspace.clone(), s.data_dir.clone())
        };
        let Some(ws) = ws else { return };
        let sessions = history::list_sessions(Path::new(&ws));
        // The sidebar's projects: this folder is one, and the other
        // projects' newest conversations are listed too.
        let (projects, others) = match dir.as_deref() {
            Some(dir) => {
                let dir = Path::new(dir);
                let mut projects = projects::Projects::load(dir);
                if projects.add_folder(&ws) {
                    projects.save(dir);
                }
                let others = projects
                    .other_folders(&ws)
                    .into_iter()
                    .filter(|f| Path::new(f).is_dir())
                    .flat_map(|folder| {
                        let meta = session_meta::SessionMeta::load(dir, &folder);
                        let mut list = history::list_sessions(Path::new(&folder));
                        list.retain(|s| !meta.archived.contains_key(&s.id));
                        list.sort_by_key(|s| std::cmp::Reverse(s.timestamp));
                        list.truncate(projects::PER_PROJECT);
                        list.into_iter()
                            .map(|s| {
                                let (running, unread) = (meta.running.contains(&s.id), meta.unread.contains(&s.id));
                                // Its chat group: groups span projects.
                                let group = meta.group_of(&s.id).map(String::from);
                                (folder.clone(), s, running, unread, group)
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                (projects, others)
            }
            None => (projects::Projects::default(), Vec::new()),
        };
        // The tabs first: `infos` locks each tab's state in turn.
        let (infos, _) = tabs.infos();
        let value = {
            let mut s = lock(&state);
            s.sessions = sessions;
            s.projects = projects;
            s.other_sessions = others;
            view::sessions_value(&s, &infos)
        };
        if tabs.is_active(&state) {
            render::publish_values(vec![(view::SESSIONS_VALUE, value)], false);
        }
        phone_sync::publish(&tabs, false, false);
    });
}

/// Measures the workspace's worktrees with git on a worker (after a turn,
/// a git action, or when the host asks), for every tab; one run at a time,
/// and a request during one runs again after it.
fn refresh_worktrees(tabs: &Tabs, renderer: &Renderer) {
    use std::sync::atomic::{AtomicU8, Ordering};
    // 0 idle, 1 running, 2 running and asked again.
    static RUN: AtomicU8 = AtomicU8::new(0);
    if RUN.fetch_add(1, Ordering::SeqCst) > 0 {
        RUN.store(2, Ordering::SeqCst);
        return;
    }
    let (tabs, renderer) = (tabs.clone(), renderer.clone());
    std::thread::spawn(move || loop {
        let (ws, bases, fallback) = {
            let shown = tabs.active();
            let s = lock(&shown.state);
            (s.workspace.clone(), s.meta.bases.clone(), s.git_branch.clone())
        };
        if let Some(ws) = ws {
            let ws = Path::new(&ws);
            let found: Vec<worktree::Status> = history::worktree_dirs(ws)
                .iter()
                .map(|dir| {
                    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut st = worktree::status(ws, dir, bases.get(&name).map(String::as_str), fallback.as_deref());
                    // A squash-merged PR leaves the branch "ahead": ask GitHub (A4).
                    st.pr_merged = !st.merged && st.ahead > 0 && worktree_cleanup::pr_merged_cached(dir);
                    st
                })
                .collect();
            let mut changed = false;
            for conv in tabs.all() {
                let mut s = lock(&conv.state);
                if s.worktrees != found {
                    s.worktrees = found.clone();
                    changed = true;
                }
            }
            if changed {
                renderer.mark(Change::Full);
            }
        }
        if RUN.compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            return;
        }
        RUN.store(1, Ordering::SeqCst);
    });
}

/// Measures what the conversation in `state` changed (reads the files and
/// diffs them) and what git has uncommitted in its folder, on a worker,
/// for the host's Changes lists; the previewed file again too. Only for a
/// host that shows them.
fn refresh_changes(state: &Arc<Mutex<State>>, renderer: &Renderer) {
    let (baselines, folder, preview, generation) = {
        let mut s = lock(state);
        if !s.host_chrome {
            return;
        }
        s.changes_generation += 1;
        (s.change_baselines(None), s.worktree_dir().or_else(|| s.workspace.clone()), preview_target(&s), s.changes_generation)
    };
    let (state, renderer) = (state.clone(), renderer.clone());
    std::thread::spawn(move || {
        let files = State::compare_with_disk(baselines);
        let summary = changes::summarize(&files);
        let git = folder.map(|dir| changes::git_repositories(Path::new(&dir))).unwrap_or_default();
        let preview = preview.and_then(|(source, path)| match source.as_str() {
            "git" => git.iter().find(|g| g.files.iter().any(|f| f.path == path)).map(|g| git_preview(&g.root, &path)),
            _ => files.iter().find(|(p, ..)| *p == path).map(|(p, before, now)| chat_preview(p, before, now)),
        });
        let mut s = lock(&state);
        if s.changes_generation != generation {
            return; // a newer measuring is under way
        }
        if s.changes != summary || s.git_changes != git || s.changes_preview != preview {
            s.changes = summary;
            s.git_changes = git;
            s.changes_preview = preview;
            drop(s);
            renderer.mark(Change::Full);
        }
    });
}

/// What git has uncommitted (stat + patch) in `root`, for drafting a
/// commit message.
fn commit_diff(root: &str) -> String {
    let git = |args: &[&str]| {
        std::process::Command::new("git").args(args).current_dir(root).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default()
    };
    let mut diff = git(&["diff", "HEAD", "--no-color", "--stat", "--patch"]);
    let untracked = git(&["ls-files", "--others", "--exclude-standard"]);
    if !untracked.trim().is_empty() {
        diff.push_str("\nNew files:\n");
        diff.push_str(&untracked);
    }
    const LIMIT: usize = 60_000;
    if diff.len() > LIMIT {
        let cut = (0..=LIMIT).rev().find(|&i| diff.is_char_boundary(i)).unwrap_or(0);
        diff.truncate(cut);
        diff.push_str("\n[diff cut short]");
    }
    diff
}

/// The previewed file: its list ("chat" or "git") and path.
fn preview_target(s: &State) -> Option<(String, String)> {
    let preview = s.changes_preview.as_ref()?;
    Some((preview["source"].as_str().unwrap_or("chat").to_string(), preview["path"].as_str()?.to_string()))
}

fn chat_preview(path: &str, before: &str, now: &str) -> Value {
    let mut preview = changes::preview(path, before, now);
    preview["source"] = "chat".into();
    preview
}

fn git_preview(root: &str, path: &str) -> Value {
    let (before, now) = changes::git_versions(root, path);
    let mut preview = changes::preview(path, &before, &now);
    preview["source"] = "git".into();
    preview
}

/// The hunks of `path` in what the conversation changed, or against git's
/// HEAD (`git`), for the host's preview (`_changes_diff`), on a worker.
fn preview_change(state: &Arc<Mutex<State>>, renderer: &Renderer, path: String, git: bool) {
    let (baselines, root) = {
        let s = lock(state);
        let baselines: Vec<(String, String)> = s.change_baselines(None).into_iter().filter(|(p, _)| *p == path).collect();
        (baselines, s.git_changes.iter().find(|g| g.files.iter().any(|f| f.path == path)).map(|g| g.root.clone()))
    };
    let (state, renderer) = (state.clone(), renderer.clone());
    std::thread::spawn(move || {
        let preview = match root {
            Some(root) if git => Some(git_preview(&root, &path)),
            _ if git => None,
            _ => State::compare_with_disk(baselines).first().map(|(p, before, now)| chat_preview(p, before, now)),
        };
        lock(&state).changes_preview = preview;
        renderer.mark(Change::Full);
    });
}

/// What git has uncommitted in the repository at `root` (all, or the
/// file `only`, from whichever repository has it) in the diff review.
fn show_git_changes(state: &Arc<Mutex<State>>, root: String, only: Option<String>) {
    let git = {
        let s = lock(state);
        let found = match &only {
            Some(path) => s.git_changes.iter().find(|g| g.files.iter().any(|f| f.path == *path)),
            None => s.git_repo(&root),
        };
        let Some(git) = found.cloned() else { return };
        git
    };
    std::thread::spawn(move || {
        let files: Vec<Value> = git
            .files
            .iter()
            .filter(|f| only.as_ref().is_none_or(|p| *p == f.path))
            .map(|f| {
                let (before, now) = changes::git_versions(&git.root, &f.path);
                serde_json::json!({ "path": f.path, "original": before, "proposed": now })
            })
            .collect();
        if files.is_empty() {
            return;
        }
        let title = match &git.branch {
            Some(branch) => format!("Uncommitted on {branch}"),
            None => "Uncommitted changes".to_string(),
        };
        korupsi_plugin_sdk::editor::request_with("editor/showDiffs", serde_json::json!({ "title": title, "files": files }), |_| {});
    });
}

fn refresh_branch(state: &Mutex<State>) {
    let Some(ws) = lock(state).workspace.clone() else { return };
    let git = |args: &[&str]| {
        std::process::Command::new("git").args(args).current_dir(&ws).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    };
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]).map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    let branches = git(&["branch", "--format=%(refname:short)"]).map(|out| out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()).unwrap_or_default();
    let worktree = lock(state).worktree_dir();
    let worktree_branch = worktree.as_deref().and_then(|dir| worktree::branch(Path::new(dir)));
    let scripts = project_actions::load(&project_actions::root_of(Path::new(&ws)));
    let mut s = lock(state);
    s.git_branch = branch;
    s.git_branches = branches;
    s.worktree_branch = worktree_branch;
    s.scripts = scripts;
}

/// Runs the project's setup scripts in a worktree just made,
/// on a thread of its own, with a notice when they start and when done.
/// `waited`: the `"async": false` ones already ran (else, with the agent
/// already going, they run here too).
fn start_worktree_setup(state: &Arc<Mutex<State>>, renderer: &Renderer, workspace: &Path, dir: &Path, waited: bool) {
    let root = project_actions::root_of(workspace);
    let scripts: Vec<project_actions::Script> = project_actions::load(&root).into_iter().filter(|s| s.on_worktree_create && !(waited && s.wait)).collect();
    if scripts.is_empty() {
        return;
    }
    let names = scripts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
    lock(state).push(ItemKind::Notice { text: format!("Setting up the worktree: {names}…"), is_error: false });
    renderer.mark(Change::Full);
    let (state, renderer, dir) = (state.clone(), renderer.clone(), dir.to_path_buf());
    std::thread::spawn(move || {
        let outcomes = project_actions::run_setup(&scripts, &root, &dir);
        let (text, is_error) = project_actions::summary(&outcomes);
        lock(&state).push(ItemKind::Notice { text, is_error });
        renderer.mark(Change::Full);
    });
}

/// The worktree setup scripts the agent waits for (`"async": false`),
/// run to the end before it starts. False when one failed.
fn run_worktree_setup_first(state: &Arc<Mutex<State>>, renderer: &Renderer, workspace: &Path, dir: &Path) -> bool {
    let root = project_actions::root_of(workspace);
    let scripts: Vec<project_actions::Script> = project_actions::load(&root).into_iter().filter(|s| s.on_worktree_create && s.wait).collect();
    if scripts.is_empty() {
        return true;
    }
    let names = scripts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
    lock(state).push(ItemKind::Notice { text: format!("Setting up the worktree before the agent starts: {names}…"), is_error: false });
    renderer.mark(Change::Full);
    let outcomes = project_actions::run_setup(&scripts, &root, dir);
    let (text, is_error) = project_actions::summary(&outcomes);
    lock(state).push(ItemKind::Notice { text, is_error });
    renderer.mark(Change::Full);
    !is_error
}

/// What goes out when a usage limit has reset.
const RESUME_PROMPT: &str = "The usage limit has reset. Continue where you left off.";

/// Engines to fan a prompt out to, each with its model if given.
type FanoutTargets = Vec<(EngineKind, Option<String>)>;

/// The conversation a usage limit stopped goes on: "continue" first in
/// its queue, sent now (off the calling thread).
/// `/fanout`'s arguments: "claude:opus,api,codex Fix the bug" → the
/// engines (with models) and the prompt.
fn parse_fanout(args: &str) -> Result<(FanoutTargets, String), String> {
    let usage = "Use /fanout <engines> <prompt>, e.g. /fanout claude:opus,codex,api Fix the login bug";
    let (list, prompt) = args.trim().split_once(char::is_whitespace).ok_or(usage)?;
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(usage.into());
    }
    let mut targets = Vec::new();
    for t in list.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let (engine, model) = t.split_once(':').map_or((t, None), |(e, m)| (e, Some(m.to_owned()).filter(|m| !m.is_empty())));
        let kind = EngineKind::from_id(engine).ok_or_else(|| format!("No engine “{engine}”. {usage}"))?;
        targets.push((kind, model));
    }
    if targets.len() < 2 {
        return Err(format!("Give two or more engines or models. {usage}"));
    }
    Ok((targets, prompt.to_owned()))
}

/// Saves (or with `None`, forgets) the usage-limit plan of the tab's
/// conversation, so it still happens after a restart.
/// Tells the user when macOS memory gets low, with what the agents here
/// use: a notice in the shown chat and a notification.
fn watch_memory(tabs: Tabs, renderer: Renderer) {
    std::thread::spawn(move || {
        let mut before = diagnostics::MemoryPressure::Normal;
        // Checks in a row over diagnostics::OVERLOAD.
        let mut busy = 0u32;
        loop {
            std::thread::sleep(Duration::from_secs(diagnostics::ActivityProfile::current().poll_secs(30)));
            let load = diagnostics::load_per_core().unwrap_or(0.0);
            busy = if load > diagnostics::OVERLOAD { busy + 1 } else { 0 };
            let linked: Vec<String> = agent_runtime::linked::list().into_iter().map(|c| c.name).collect();
            if let Some(text) = diagnostics::overload_offer(busy, load, &linked) {
                lock(&tabs.active().state).push(ItemKind::Notice { text, is_error: false });
                renderer.mark(Change::Full);
            }
            let now = diagnostics::current_memory_pressure();
            if let Some(text) = diagnostics::memory_warning(before, now, diagnostics::agents_mb(&diagnostics::processes())) {
                let conv = tabs.active();
                let sound = {
                    let mut s = lock(&conv.state);
                    s.push(ItemKind::Notice { text: text.clone(), is_error: true });
                    s.ui.notification_sound
                };
                korupsi_plugin_sdk::send_notify("Memory Is Low", &text, "attention", None, sound);
                renderer.mark(Change::Full);
            }
            before = now;
        }
    });
}

fn remember_limit(tabs: &Tabs, state: &Arc<Mutex<State>>, hold: Option<crate::state::LimitHold>) {
    let Some(id) = lock(state).session_id.clone() else { return };
    update_meta(tabs, |m| match hold {
        Some(h) => {
            m.limits.insert(id, (h.resets_at, h.plan == crate::state::LimitPlan::Resume));
        }
        None => {
            m.limits.remove(&id);
        }
    });
}

/// Whether the chat's idle compaction is due now (idle_compact.rs).
fn idle_compact_due(state: &Mutex<State>) -> bool {
    let s = lock(state);
    s.ui.idle_compaction
        && idle_compact::due(
            &idle_compact::Chat {
                claude: s.engine == EngineKind::Claude,
                running: s.running,
                waiting_on_user: s.pending_permissions() > 0 || s.limit.is_some(),
                queued: !s.queued.is_empty(),
                context_tokens: s.context_tokens,
                last_call_at: s.last_call_at,
                cache_ttl: s.cache_ttl,
                compacted_for: s.idle_compacted_for,
            },
            scheduler::now_secs(),
        )
}

fn resume_after_limit(shared: &Shared) {
    {
        let mut s = lock(&shared.conv.state);
        s.limit = None;
        s.queued.insert(0, Queued { uuid: events::new_uuid(), text: RESUME_PROMPT.into(), images: Vec::new() });
    }
    shared.renderer.mark(Change::Full);
    let shared = shared.clone();
    std::thread::spawn(move || shared.send_next_queued());
}

/// Restored tabs whose turn was running when the app stopped: their
/// session starts and Claude Code goes on with it.
fn continue_interrupted_turns(shared: &Shared) {
    for conv in shared.tabs.all() {
        if lock(&conv.state).continue_pending {
            Shared { conv, ..shared.clone() }.ensure_session();
        }
    }
}

/// Remembers the conversation's mode, for when it's resumed.
fn remember_mode(s: &State) {
    if let (Some(dir), Some(session)) = (s.data_dir.as_deref(), s.session_id.as_deref()) {
        modes::remember(Path::new(dir), session, &s.permission_mode);
    }
}

/// pbcopy on macOS; elsewhere the editor's clipboard (Windows and Linux
/// have no clipboard command every system ships).
#[cfg(not(target_os = "macos"))]
fn copy_to_clipboard(text: &str) {
    korupsi_plugin_sdk::editor::set_clipboard(text);
}

#[cfg(target_os = "macos")]
fn copy_to_clipboard(text: &str) {
    use std::io::Write as _;
    let child = std::process::Command::new("/usr/bin/pbcopy").stdin(std::process::Stdio::piped()).spawn();
    if let Ok(mut child) = child {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

/// `folder_busy`: another chat in this folder is in a turn; files aren't
/// restored then.
fn apply_rewind(
    turn_id: &str,
    mode: state::RewindMode,
    folder_busy: bool,
    state: &Arc<Mutex<State>>,
    session: &Arc<Mutex<Option<Engine>>>,
    renderer: &Renderer,
) {
    if folder_busy && matches!(mode, state::RewindMode::Both | state::RewindMode::CodeOnly) {
        lock(state).push(ItemKind::Notice {
            text: "Files weren't restored: another chat in this folder is working, and restoring would undo its edits too. Wait for it to finish, or rewind only the conversation.".into(),
            is_error: true,
        });
        return renderer.mark(Change::Full);
    }
    let (ws, cp) = {
        let mut s = lock(state);
        let ws = s.workspace.clone();
        let cp = s.rewind_turn(turn_id, mode);
        (ws, cp)
    };

    let mut restored = false;
    // The files as they are now, kept first: the restore can be undone.
    let mut before: Option<String> = None;
    if matches!(mode, state::RewindMode::Both | state::RewindMode::CodeOnly) {
        if let Some(cp) = cp {
            if let Some(ws_path) = ws.as_deref().map(std::path::Path::new) {
                before = checkpoint::keep_current(ws_path);
                if let Err(e) = checkpoint::restore_code(Some(ws_path), &cp) {
                    lock(state).push(ItemKind::Notice {
                        text: format!("Rewind code warning: {e}"),
                        is_error: true,
                    });
                } else {
                    restored = true;
                }
            }
        }
    }

    if matches!(mode, state::RewindMode::Both | state::RewindMode::ConversationOnly) {
        lock(session).take();
    }

    let msg = match mode {
        state::RewindMode::Both => {
            if restored {
                "Rewound code and conversation back to this checkpoint."
            } else {
                "Rewound conversation back to this message (no code checkpoint was active)."
            }
        }
        state::RewindMode::CodeOnly => {
            if restored {
                "Rewound code back to this checkpoint."
            } else {
                "No code checkpoint found for this turn."
            }
        }
        state::RewindMode::ConversationOnly => "Rewound conversation back to this message.",
    };
    let text = match before.filter(|_| restored) {
        Some(h) => format!("{msg} The files as they were before are kept: `git restore --source {} --worktree -- :/` brings them back.", &h[..h.len().min(10)]),
        None => msg.to_string(),
    };
    lock(state).push(ItemKind::Notice { text, is_error: false });
    renderer.mark(Change::Full);
}

/// Fills the "/" menu, once Claude Code and the workspace are both known
/// (whichever comes last calls this with effect). Runs on its own thread:
/// asking takes a second or two.
/// Every tab gets them (they're the workspace's, not a conversation's).
fn load_commands(install: &Mutex<Option<Install>>, tabs: &Tabs, renderer: &Renderer) {
    let Some(install) = lock(install).clone() else { return };
    let workspace = {
        let shown = tabs.active();
        let mut s = lock(&shown.state);
        if !s.initialized || std::mem::replace(&mut s.commands_requested, true) {
            return;
        }
        s.workspace.clone()
    };
    let (commands, models) = claude::offered(&install, workspace.as_deref());
    let data_dir = lock(&tabs.active().state).data_dir.clone();
    if let Some(dir) = &data_dir {
        engine::model_cache::ModelCache::store_claude(Path::new(dir), &models);
    }
    for conv in tabs.all() {
        let mut s = lock(&conv.state);
        s.commands = commands.clone();
        // An empty answer (claude didn't say) keeps the ones shown.
        if !models.is_empty() {
            s.models = models.clone();
        }
        s.commands_requested = true;
    }
    renderer.mark(Change::Full);
}

fn main() {
    // Claude Code's MCP server for Makelar's own tools.
    if std::env::args().any(|a| a == TOOLS_MCP_FLAG) {
        let stdin = std::io::stdin();
        let _ = serve_tools_mcp(stdin.lock(), std::io::stdout());
        return;
    }
    run_app(ClaudePanel::new());
}

/// Runs this binary as an MCP server offering Makelar's tools to Claude Code.
const TOOLS_MCP_FLAG: &str = "--tools-mcp";
/// Its name in Claude Code's config: tools show as `mcp__makelar__<tool>`.
const TOOLS_MCP_NAME: &str = "makelar";

/// An MCP server to start: (name, program, args, environment).
pub(crate) type McpServerSpec = (String, String, Vec<String>, Vec<(String, String)>);

/// The same server for Codex and ACP agents: its name, this
/// binary, its flag, and where the plugin keeps its data (chat search).
pub(crate) fn tools_mcp_server() -> Option<McpServerSpec> {
    let exe = std::env::current_exe().ok()?.to_string_lossy().into_owned();
    let env = std::env::var("KORUPSI_PLUGIN_DATA").map(|d| vec![("KORUPSI_PLUGIN_DATA".to_owned(), d)]).unwrap_or_default();
    Some((TOOLS_MCP_NAME.to_owned(), exe, vec![TOOLS_MCP_FLAG.to_owned()], env))
}

/// What Claude Code calls `request_secret`.
pub(crate) fn claude_secret_tool() -> String {
    format!("mcp__{TOOLS_MCP_NAME}__{}", agent_runtime::event::SECRET_TOOL)
}

/// The secret tool over MCP: the user gives the secret in Makelar's card
/// while Claude Code asks permission for this call, and Makelar puts the
/// file it wrote in the call's input (`file`); the value never passes here.
fn secret_tool_answer(args: &Value) -> Result<String, String> {
    let name = args["name"].as_str().unwrap_or("the secret");
    match args["file"].as_str().filter(|f| Path::new(f).is_file()) {
        Some(file) => Ok(format!("The user gave {name}. It is in {file} (only this user can read it). Use it as \"$(cat '{file}')\"; never print or echo it, and don't copy it into files.")),
        None => Err(format!("{name} wasn't given: the user wasn't asked (permissions may be skipped in this mode). Ask them to give it in a mode that asks, or to set it up themselves.")),
    }
}

/// Makelar's tools over MCP, for Claude Code, which takes tools from MCP
/// servers only: the linked-computer tools (when one is linked),
/// `request_secret`, `set_chat_group` and `phone_widget`, then Korupsi's
/// own (`korupsi_mcp`) through `tool_search` / `tool_call`.
fn serve_tools_mcp(input: impl std::io::BufRead, mut output: impl std::io::Write) -> std::io::Result<()> {
    use agent_runtime::host_tools;
    let cwd = std::env::current_dir().unwrap_or_default();
    let mut exposure = korupsi_mcp::Exposure::default();
    for line in input.lines() {
        let line = line?;
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = msg.get("id").cloned() else { continue };
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => serde_json::json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": TOOLS_MCP_NAME, "version": env!("CARGO_PKG_VERSION") },
            }),
            "tools/list" => {
                let secret = host_tools::agent_ux_specs().into_iter().filter(|t| t["name"] == agent_runtime::event::SECRET_TOOL);
                let group = std::iter::once(host_tools::group_tool_spec());
                let widget = std::iter::once(agent_runtime::phone_widget::spec());
                let direct = host_tools::linked_specs().into_iter().chain(secret).chain(group).chain(widget).map(|t| serde_json::json!({
                    "name": t["name"], "description": t["description"], "inputSchema": t["parameters"],
                }));
                serde_json::json!({ "tools": direct.chain(korupsi_mcp::search_specs()).chain(exposure.listed()).collect::<Vec<_>>() })
            }
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or_default();
                let args = &msg["params"]["arguments"];
                let mut list_changed = false;
                let res = match name {
                    korupsi_mcp::TOOL_SEARCH => {
                        let (text, changed) = exposure.search(args);
                        list_changed = changed;
                        Ok(text)
                    }
                    n if korupsi_mcp::find(n).is_some() || n == korupsi_mcp::TOOL_CALL => korupsi_mcp::call(n, args, &cwd).unwrap_or_else(|| Err(format!("No Korupsi tool `{}`: tool_search finds them.", args["name"].as_str().unwrap_or_default()))),
                    "linked_computers" | "linked_run" => host_tools::call(name, args, &cwd, &std::sync::atomic::AtomicBool::new(false)),
                    n if n == agent_runtime::event::SECRET_TOOL => secret_tool_answer(args),
                    // Makelar moves it when it sees the call.
                    n if n == agent_runtime::event::GROUP_TOOL => Ok(host_tools::group_tool_answer(args)),
                    n if n == agent_runtime::phone_widget::TOOL => agent_runtime::phone_widget::call(args, &cwd),
                    _ => Err(format!("No tool `{name}`.")),
                };
                let result = match res {
                    Ok(text) => serde_json::json!({ "content": [{ "type": "text", "text": text }] }),
                    Err(e) => serde_json::json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
                };
                writeln!(output, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }))?;
                // The tools it found are listed from now on.
                if list_changed {
                    writeln!(output, "{}", serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }))?;
                }
                output.flush()?;
                continue;
            }
            _ => serde_json::json!({}),
        };
        writeln!(output, "{}", serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result }))?;
        output.flush()?;
    }
    Ok(())
}

/// An SSH environment's MCP server name: `me@box.local` → `box-local`.
fn ssh_server_name(host: &str) -> String {
    host.rsplit('@').next().unwrap_or(host).chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// The MCP config that gives Claude Code Makelar's tools (written in the
/// data folder).
fn tools_mcp_config(data_dir: &Path) -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = data_dir.join("tools-mcp.json");
    let mut servers = serde_json::json!({ TOOLS_MCP_NAME: { "command": exe, "args": [TOOLS_MCP_FLAG] } });
    // Each SSH environment's threads, through its tunnel.
    for env in makelar_daemon::ssh::list(&makelar_daemon::protocol::default_daemon_dir()) {
        servers[format!("makelar-{}", ssh_server_name(&env.host))] = serde_json::json!({ "type": "http", "url": env.mcp_url() });
    }
    let config = serde_json::json!({ "mcpServers": servers });
    std::fs::write(&path, config.to_string()).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_added_as_a_mention_once() {
        assert_eq!(with_context("Explain".into(), "src/a.rs#L3-9"), "Explain\n\n@src/a.rs#L3-9");
        assert_eq!(with_context("Explain @src/a.rs#L3-9".into(), "src/a.rs#L3-9"), "Explain @src/a.rs#L3-9");
        assert_eq!(with_context("Hi".into(), ""), "Hi");
    }
}



#[cfg(test)]
mod worktree_create_tests {
    use super::*;

    /// On a branch, creating a worktree records its base in the session
    /// meta: that once ran under the state's lock and hung the plugin.
    #[test]
    fn creating_a_worktree_on_a_branch_opens_its_tab() {
        let dir = std::env::temp_dir().join(format!("wt-create-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut p = ClaudePanel::new();
        {
            let mut s = lock(&p.state);
            s.workspace = Some(dir.to_string_lossy().into_owned());
            s.data_dir = Some(dir.to_string_lossy().into_owned());
            s.git_branch = Some("main".into());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut values = Values::new();
            values.insert("worktree_name".into(), "Fix Parser".into());
            p.on_action("worktree_create", &values, &mut Ui::default());
            let name = lock(&p.state).worktree_name.clone();
            tx.send(name).unwrap();
        });
        let name = rx.recv_timeout(Duration::from_secs(5)).expect("worktree_create hung");
        assert_eq!(name.as_deref(), Some("fix-parser"));
    }
}

#[cfg(test)]
mod tools_mcp_tests {
    use super::*;

    #[test]
    fn a_secret_reaches_claude_only_as_a_file() {
        let file = agent_runtime::openai_compat::store_secret("token", "s3cret").unwrap();
        let ok = secret_tool_answer(&serde_json::json!({ "name": "GitHub token", "file": file })).unwrap();
        assert!(ok.contains(&*file.to_string_lossy()) && !ok.contains("s3cret"));
        assert!(secret_tool_answer(&serde_json::json!({ "name": "GitHub token" })).unwrap_err().contains("wasn't asked"));
        std::fs::remove_file(file).ok();
    }

    #[test]
    fn the_tools_answer_over_mcp() {
        let input = [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "rm", "arguments": {} } }),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let mut out = Vec::new();
        serve_tools_mcp(input.as_bytes(), &mut out).unwrap();
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "makelar");
        assert_eq!(replies[1]["result"]["isError"], true, "only the linked tools run");
    }

    #[test]
    fn korupsi_tools_load_after_a_search() {
        let input = [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "tool_search", "arguments": { "query": "issues" } } }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let mut out = Vec::new();
        serve_tools_mcp(input.as_bytes(), &mut out).unwrap();
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let names = |r: &Value| r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert!(names(&replies[0]).contains(&"tool_search".to_owned()) && !names(&replies[0]).iter().any(|n| n.starts_with("korupsi_")), "only the search at first");
        assert!(replies[1]["result"]["content"][0]["text"].as_str().unwrap().contains("korupsi_issue_list"));
        assert_eq!(replies[2]["method"], "notifications/tools/list_changed");
        assert!(names(&replies[3]).contains(&"korupsi_issue_list".to_owned()), "listed after the search");
    }

    #[test]
    fn claude_code_gets_the_group_tool() {
        let input = [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "set_chat_group", "arguments": { "group": "Auth" } } }),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let mut out = Vec::new();
        serve_tools_mcp(input.as_bytes(), &mut out).unwrap();
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert!(replies[0]["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "set_chat_group"));
        assert!(replies[1]["result"]["content"][0]["text"].as_str().unwrap().contains("Auth"));
    }
}

#[cfg(test)]
mod fanout_tests {
    use super::*;

    #[test]
    fn fanout_reads_engines_models_and_the_prompt() {
        let (t, p) = parse_fanout(" claude:opus,codex,api Fix the login bug").unwrap();
        assert_eq!(t, vec![(EngineKind::Claude, Some("opus".into())), (EngineKind::Codex, None), (EngineKind::Api, None)]);
        assert_eq!(p, "Fix the login bug");
        assert!(parse_fanout("claude Fix it").unwrap_err().contains("two or more"));
        assert!(parse_fanout("claude,nope Fix it").unwrap_err().contains("No engine"));
        assert!(parse_fanout("claude,codex").is_err());
    }
}
