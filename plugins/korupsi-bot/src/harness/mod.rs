//! Multi-bot runtime orchestrator: starts/stops BYOA engines across all 5
//! runtimes (`Claude`, `Grok`, `Antigravity`, `Codex`, `Custom`), manages the
//! local Harness MCP Bridge, runs inter-bot delegations, and throttles UI updates.

pub mod broker;
pub mod cli_updates;
pub mod context;
pub mod context_rebuild;
pub mod delegation;
pub mod mcp_bridge;
pub mod mcp_external;
pub mod publish_template;
pub mod memory_upkeep;
pub mod rooms;
pub mod safety_floor;
pub mod scheduler;
pub mod setup_suggestions;
pub mod tool_results;
pub mod app_settings;
pub mod auto_learn;
pub mod team_tools;
pub mod helper_tools;
#[cfg(test)]
pub mod test_support;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_runtime::antigravity as rt_agy;
use agent_runtime::claude::{self as rt_claude, StartOptions};
use agent_runtime::codex::{self as rt_codex, CodexOptions};
use agent_runtime::custom::{CustomEngine, CustomOptions, CustomProtocol};
use agent_runtime::grok as rt_grok;
use agent_runtime::{Op, Reply, RuntimeEngine, RuntimeKind};
use agent_backends::grok::Home as GrokHome;
use agent_backends::keychain;
use agent_backends::settings::Settings as MakelarSettings;
use korupsi_plugin_sdk::app;
use serde_json::{json, Value};

use crate::harness::broker::{ApprovalSource, PendingApproval, PolicyDecision};
use crate::harness::context::BridgeEnv;
use crate::harness::mcp_bridge::BridgeServer;
use crate::harness::scheduler::RunEnd;
use crate::state::{is_run_key, next_id, AppState, RunLane};
use crate::store::roster::{self, BotConfig, RoutineSpec};
use crate::store::routines;
use crate::store::skills;
use crate::store::threads;
use crate::store::transcript::{BotChatLog, DelegationStatus};
use crate::store::now_secs;
use crate::view;

/// Guard helper that recovers from poisoned mutexes instead of panicking.
pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type DelegationReplyTx = mpsc::Sender<Result<String, String>>;
type DelegationWaiters = Arc<Mutex<HashMap<String, DelegationReplyTx>>>;

/// Shared handle to the live Korupsi Bot runtime.
pub struct Harness {
    pub state: Arc<Mutex<AppState>>,
    pub engines: Arc<Mutex<HashMap<String, RuntimeEngine>>>,
    /// Waiting callers for in-flight delegated turns (`target_bot_id -> reply tx`).
    pub delegation_waiters: DelegationWaiters,
    pub bridge: Mutex<Option<BridgeEnv>>,
    pub bridge_server: Mutex<Option<BridgeServer>>,
    pub webhook_server: Mutex<Option<crate::ingress::webhooks::WebhookServer>>,
    /// Optional local Bot API listener (off unless Settings turns it on).
    pub bot_api_server: Mutex<Option<crate::ingress::bot_api::BotApiServer>>,
    /// Mobile Companion pairing state and its LAN WebSocket listener.
    pub phone: Arc<crate::ingress::phone_bridge::PhoneCompanion>,
    pub phone_server: Mutex<Option<crate::ingress::phone_bridge::PhoneServer>>,
    pub chat_log: Arc<Mutex<Option<BotChatLog>>>,
    last_render: Arc<Mutex<Instant>>,
    render_pending: Arc<Mutex<bool>>,
    /// The automations scheduler's thread is running ([`Harness::start_scheduler`]).
    pub scheduler_started: AtomicBool,
    /// This process holds the scheduler's lease: it starts the runs.
    pub scheduler_leader: AtomicBool,
    /// Each bot's tab in the person's own Chrome ("My Chrome").
    pub browser: crate::browser::session::Sessions,
    /// When each thread last had its automatic skill review (`auto_learn.rs`).
    pub learn_reviews: Mutex<HashMap<String, u64>>,
    /// Active OS TTS subprocess (`say` / `spd-say`) for Read Aloud, killed on overlap or stop.
    speech_child: Mutex<Option<std::process::Child>>,
}

impl Harness {
    pub fn new(state: AppState) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(state)),
            engines: Arc::new(Mutex::new(HashMap::new())),
            delegation_waiters: Arc::new(Mutex::new(HashMap::new())),
            bridge: Mutex::new(None),
            bridge_server: Mutex::new(None),
            webhook_server: Mutex::new(None),
            bot_api_server: Mutex::new(None),
            phone: Arc::new(crate::ingress::phone_bridge::PhoneCompanion::default()),
            phone_server: Mutex::new(None),
            chat_log: Arc::new(Mutex::new(None)),
            last_render: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1))),
            render_pending: Arc::new(Mutex::new(false)),
            scheduler_started: AtomicBool::new(false),
            scheduler_leader: AtomicBool::new(false),
            browser: Default::default(),
            learn_reviews: Mutex::new(HashMap::new()),
            speech_child: Mutex::new(None),
        })
    }

    /// Starts the authenticated loopback MCP bridge so every launched bot CLI
    /// gets the 7 built-in `korupsi_bot` tools.
    pub fn ensure_bridge(self: &Arc<Self>) -> Option<BridgeEnv> {
        if let Some(existing) = lock(&self.bridge).clone() {
            return Some(existing);
        }
        let exe = std::env::current_exe().ok()?;
        let weak = Arc::downgrade(self);
        let server = BridgeServer::start(Arc::new(move |bot_id, lane, tool, args| {
            let Some(harness) = weak.upgrade() else {
                return Err("Korupsi Bot harness is shutting down.".into());
            };
            // A long result reaches the model cut; the rest is read with
            // `tool_result_read` (tool_results.rs).
            let bot_dir = lock(&harness.state).store.bot_dir(bot_id);
            harness
                .handle_mcp_tool(bot_id, lane, tool, args)
                .map(|text| if tool == "tool_result_read" { text } else { tool_results::cap(&bot_dir, lane, tool, text) })
        }))
        .ok()?;
        let env = BridgeEnv { exe, addr: server.addr.clone(), token: server.token.clone() };
        *lock(&self.bridge_server) = Some(server);
        *lock(&self.bridge) = Some(env.clone());
        Some(env)
    }

    /// Starts the dedicated loopback webhook HTTP listener (`127.0.0.1:8800` by default)
    /// when `config.webhooks_enabled` is true.
    pub fn ensure_webhook_server(self: &Arc<Self>) -> Option<u16> {
        if let Some(existing) = lock(&self.webhook_server).as_ref() {
            return Some(existing.port);
        }
        let (enabled, configured_port) = {
            let s = lock(&self.state);
            (s.config.webhooks_enabled, s.config.webhook_port)
        };
        if !enabled {
            return None;
        }
        let port = crate::ingress::webhooks::effective_port(configured_port);
        let weak = Arc::downgrade(self);
        let server = crate::ingress::webhooks::WebhookServer::start(
            port,
            Arc::new(move |hook_id, secret, content_type, body| {
                let Some(harness) = weak.upgrade() else {
                    return crate::ingress::webhooks::WebhookReply::not_found();
                };
                harness.handle_webhook_delivery(hook_id, secret, content_type, body)
            }),
        )
        .ok()?;
        let bound = server.port;
        *lock(&self.webhook_server) = Some(server);
        Some(bound)
    }

    /// Starts the local Bot API (`127.0.0.1:8801`) when Settings enables it;
    /// returns the bound port.
    pub fn ensure_bot_api_server(self: &Arc<Self>) -> Option<u16> {
        if let Some(existing) = lock(&self.bot_api_server).as_ref() {
            return Some(existing.port);
        }
        if !lock(&self.state).config.bot_api_enabled {
            return None;
        }
        let weak = Arc::downgrade(self);
        let server = crate::ingress::bot_api::BotApiServer::start(
            crate::ingress::bot_api::DEFAULT_BOT_API_PORT,
            Arc::new(move |bot_id, prompt| {
                let Some(harness) = weak.upgrade() else {
                    return Err("Korupsi Bot is shutting down.".into());
                };
                if lock(&harness.state).bot(bot_id).is_none_or(|b| b.archived) {
                    return Err(format!("No active bot `{bot_id}`."));
                }
                if prompt.trim().is_empty() {
                    return Err("`prompt` is empty.".into());
                }
                crate::view::insights::append_activity(
                    &lock(&harness.state).store,
                    bot_id,
                    "bot-api",
                    &format!("Bot API message: {}", crate::state::preview_line(prompt)),
                );
                harness.run_parallel_thread(bot_id, "Bot API", prompt, None, None).map(|(_, reply)| reply)
            }),
        )
        .ok()?;
        let port = server.port;
        *lock(&self.bot_api_server) = Some(server);
        Some(port)
    }

    /// Starts the Mobile Companion WebSocket listener and returns the current
    /// 6-digit pairing code plus its QR URI.
    pub fn start_phone_pairing(self: &Arc<Self>) -> Result<(String, String), String> {
        if lock(&self.phone_server).is_none() {
            let server = crate::ingress::phone_bridge::PhoneServer::start(Arc::downgrade(self))?;
            *lock(&self.phone_server) = Some(server);
        }
        let port = lock(&self.phone_server).as_ref().map_or(0, |s| s.port);
        Ok(self.phone.current_pairing_code(port))
    }

    pub fn webhook_port(&self) -> u16 {
        lock(&self.webhook_server)
            .as_ref()
            .map(|s| s.port)
            .unwrap_or_else(|| crate::ingress::webhooks::effective_port(lock(&self.state).config.webhook_port))
    }

    /// Applies `trust` live to a running engine process (for Claude Code, sends
    /// `set_permission_mode` mid-turn without restarting the session).
    pub fn set_live_permission_mode(&self, bot_id: &str, trust: crate::store::roster::TrustPolicy) -> bool {
        let engines = lock(&self.engines);
        if let Some(RuntimeEngine::Claude(session)) = engines.get(bot_id) {
            return session.set_permission_mode(trust.claude_permission_mode()).is_ok();
        }
        false
    }

    /// Stops any active Read Aloud subprocess.
    pub fn stop_speaking(&self) -> bool {
        let mut slot = lock(&self.speech_child);
        if let Some(mut child) = slot.take() {
            let _ = child.kill();
            let _ = child.wait();
            return true;
        }
        false
    }

    /// Speaks `raw_text` aloud via the OS speech synthesizer (`say` on macOS,
    /// `spd-say` / `espeak` on Linux) after stripping Markdown syntax.
    pub fn read_aloud(&self, raw_text: &str, voice: Option<&str>) -> Result<(), String> {
        let _ = self.stop_speaking();
        let spoken = markdown_to_speech(raw_text);
        if spoken.is_empty() {
            return Err("Nothing to read aloud.".into());
        }
        if cfg!(test) {
            return Ok(());
        }
        let voice = voice.map(str::trim).filter(|v| !v.is_empty());
        #[cfg(target_os = "macos")]
        let child = {
            let mut say = std::process::Command::new("say");
            if let Some(v) = voice {
                say.args(["-v", v]);
            }
            say.arg(&spoken).spawn().map_err(|e| format!("Failed to start macOS `say`: {e}"))?
        };
        #[cfg(not(target_os = "macos"))]
        let child = {
            let mut spd = std::process::Command::new("spd-say");
            let mut espeak = std::process::Command::new("espeak");
            if let Some(v) = voice {
                spd.args(["-y", v]);
                espeak.args(["-v", v]);
            }
            spd.arg(&spoken)
                .spawn()
                .or_else(|_| espeak.arg(&spoken).spawn())
                .map_err(|e| format!("No system speech synthesizer found (`spd-say` / `espeak`): {e}"))?
        };
        *lock(&self.speech_child) = Some(child);
        Ok(())
    }

    /// Initializes the shared-memory `.kcl` chat log inside `plugin_data_dir`.
    pub fn init_chat_log(&self, plugin_data_dir: &Path) {
        if let Some(cl) = BotChatLog::create(plugin_data_dir) {
            lock(&self.state).chat_log_path = Some(cl.path.clone());
            *lock(&self.chat_log) = Some(cl);
        }
    }

    /// Renders the declarative panel immediately (syncing `ChatLog` and
    /// `_bot_host` snapshot when `hostChrome` is active).
    pub fn render_now(&self) {
        let (root, host_snapshot, log_ping) = {
            let s = lock(&self.state);
            let mut ping = None;
            if let Some(bot_id) = s.active_chat_bot_id() {
                let blocks = view::chat::chat_blocks(&s, bot_id);
                if let Some(cl) = lock(&self.chat_log).as_mut() {
                    if let Some(seq) = cl.sync_blocks(blocks) {
                        if s.host_chat_log_ready {
                            ping = Some((cl.path.clone(), seq));
                        }
                    }
                }
            }
            let snap = s.host_chrome.then(|| s.host_snapshot());
            (view::render_root(&s), snap, ping)
        };
        // Tests draw it (a view that panics shows) but have no host to send it to.
        if cfg!(test) {
            return;
        }
        // Send the declarative view FIRST so a new thread transitioning from
        // empty_state -> chatLog binds the log path before `chat_log_changed`.
        app::render(&root);
        if let Some((path, seq)) = log_ping {
            app::chat_log_changed(&path, seq);
        }
        if let Some(snap) = host_snapshot {
            let mut vals = serde_json::Map::new();
            vals.insert("_bot_host".into(), snap);
            app::set_values(vals);
        }
        *lock(&self.last_render) = Instant::now();
    }

    /// Throttled render (at most once every 33 ms during token streaming).
    pub fn request_render(self: &Arc<Self>) {
        let elapsed = lock(&self.last_render).elapsed();
        if elapsed >= Duration::from_millis(33) {
            self.render_now();
            return;
        }
        let mut pending = lock(&self.render_pending);
        if *pending {
            return;
        }
        *pending = true;
        drop(pending);
        let wait = Duration::from_millis(33).saturating_sub(elapsed);
        let harness = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            *lock(&harness.render_pending) = false;
            harness.render_now();
        });
    }

    /// Sends a user (or routine) prompt to `bot_id`, expanding `/skill-name`
    /// triggers and lazily starting the bot's configured BYOA engine.
    /// When `author == "You"` and the bot is already busy:
    /// - `/steer <msg>` steers the active turn immediately (`Op::prompt`).
    /// - Any other message queues cleanly behind the current turn (`queued_prompts`).
    pub fn send_prompt(self: &Arc<Self>, bot_id: &str, author: &str, raw_text: &str) -> Result<(), String> {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        {
            let mut s = lock(&self.state);
            let is_busy_chat = author == "You" && s.live.get(bot_id).is_some_and(|l| l.busy);
            if is_busy_chat {
                if let Some(steer_raw) = trimmed.strip_prefix("/steer ") {
                    let steer = steer_raw.trim().to_string();
                    if !steer.is_empty() {
                        let entry = crate::store::transcript::TranscriptEntry::user(
                            next_id("u"),
                            "You",
                            format!("[Steer] {steer}"),
                        );
                        let _ = crate::store::transcript::append_entry(&s.store, bot_id, &entry);
                        s.live.entry(bot_id.to_string()).or_default().transcript.push(entry);
                        drop(s);
                        if let Some(eng) = lock(&self.engines).get(bot_id) {
                            let _ = eng.send(&Op::prompt(&steer, &[]));
                        }
                        self.render_now();
                        return Ok(());
                    }
                }
                if let Some(live) = s.live.get_mut(bot_id) {
                    live.queued_prompts.push(trimmed.to_string());
                }
                drop(s);
                self.render_now();
                return Ok(());
            }
        }
        // No engine yet: the turn starts one, which may have no session to resume.
        let fresh_engine = !lock(&self.engines).contains_key(bot_id);
        let (effective_prompt, images, busy_count, max_concurrent) = {
            let mut s = lock(&self.state);
            if let Some(why) = s.paused_reason(bot_id) {
                s.push_notice(bot_id, why.clone(), true);
                drop(s);
                self.render_now();
                return Err(why);
            }
            // Usage Caps: global & per-bot daily/monthly limits.
            if let Some(bot) = s.bot(bot_id).cloned() {
                let global_caps = s.config.usage_caps.clone();
                if let Err(why) = crate::view::insights::check_usage_cap(&s.store, bot_id, &bot.name, &global_caps, &bot.usage_caps) {
                    s.push_notice(bot_id, why.clone(), true);
                    drop(s);
                    self.render_now();
                    return Err(why);
                }
            }
            let assigned = s.slash_skills(bot_id);
            let builtin_slash = skills::expand_learn_command(trimmed)
                .or_else(|| crate::store::presets::expand_setup_command(trimmed));
            let expanded = if builtin_slash.is_some() { None } else { skills::expand_slash_skill(trimmed, &assigned) };
            let attached_docs = s
                .live
                .get_mut(bot_id)
                .map(|l| std::mem::take(&mut l.attached_files))
                .unwrap_or_default();
            let total_doc_bytes: u64 = attached_docs
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                .sum();
            if total_doc_bytes > crate::state::MAX_ATTACHMENTS_BYTES {
                return Err("Attachments exceed the 512 MiB workspace limit.".into());
            }
            let mut display_text = if builtin_slash.is_some() {
                trimmed.to_string()
            } else {
                match &expanded {
                    Some((name, _)) => format!("[Skill: {name}] {trimmed}"),
                    None => trimmed.to_string(),
                }
            };
            if !attached_docs.is_empty() {
                let names: Vec<&str> = attached_docs
                    .iter()
                    .map(|p| Path::new(p).file_name().and_then(|n| n.to_str()).unwrap_or(p.as_str()))
                    .collect();
                display_text = format!("[Attached: {}]\n{display_text}", names.join(", "));
            }
            let images = s
                .live
                .get_mut(bot_id)
                .map(|l| std::mem::take(&mut l.attached_images))
                .unwrap_or_default();
            let busy_count = s.delegations.busy_count();
            let max_concurrent = s.config.max_concurrent_bots;
            let already_busy = s.delegations.is_busy(bot_id);
            if !already_busy && busy_count >= max_concurrent {
                return Err(format!("Concurrency limit ({max_concurrent} active bots) reached. Stop a bot or raise the limit in Settings."));
            }
            s.push_user_message(bot_id, author, &display_text);
            // A new session that can't resume (switched AI or model, failover, a branch, a
            // background thread): it gets the conversation so far, rebuilt from the chat.
            let rebuilt = if fresh_engine && !is_run_key(bot_id) {
                // Its engine must keep a session across a restart, too: a custom CLI can't, and an
                // API engine only reuses the id (its messages start empty in a new process).
                let resumes = !bot_id.starts_with("thr:")
                    && s.bot(bot_id).is_some_and(|b| b.session_id.is_some() && b.engine.caps().resume && b.engine != RuntimeKind::Api);
                let owner = s.lane_owner(bot_id);
                let name = s.bot(&owner).map_or(owner.clone(), |b| b.name.clone());
                s.live
                    .get(bot_id)
                    .filter(|_| !resumes)
                    .and_then(|l| l.transcript.split_last().and_then(|(_, history)| context_rebuild::rebuild(history, &name)))
            } else {
                None
            };
            let mut prompt = builtin_slash
                .or_else(|| expanded.map(|(_, body)| body))
                .unwrap_or_else(|| trimmed.to_string());
            if !attached_docs.is_empty() {
                let refs: Vec<String> = attached_docs.iter().map(|p| format!("@{p}")).collect();
                prompt = format!("{}\n\n{prompt}", refs.join("\n"));
            }
            // What attached videos, audio and maps were read as.
            let notes = s.live.get_mut(bot_id).map(|l| std::mem::take(&mut l.attached_notes)).unwrap_or_default();
            if !notes.is_empty() {
                prompt = format!("{}\n\n{prompt}", notes.join("\n"));
            }
            // Pre-turn Recall from archived memory & topic files.
            let recalled = memory_upkeep::recall_relevant_memories(&s.store, bot_id, trimmed, 5);
            if !recalled.is_empty() {
                prompt = format!(
                    "[Relevant recalled memory notes:\n{}\n]\n\n{prompt}",
                    recalled.join("\n")
                );
            }
            // What its automations posted here since its session last read the chat.
            let mut reports = Vec::new();
            s.update_bot(bot_id, |b| reports = threads::take_pending_context(b));
            let prompt = if reports.is_empty() { prompt } else { format!("{}\n\n{prompt}", reports.join("\n\n")) };
            // The page the person has open: "this" most likely means it.
            let open_page = s.live.get(bot_id).and_then(|l| l.open_page.clone()).filter(|(id, _)| {
                s.live.get(bot_id).is_some_and(|l| l.transcript.iter().any(|e| &e.id == id))
            });
            let prompt = match open_page.filter(|_| author == "You") {
                Some((id, title)) => format!("{}\n\n{prompt}", open_page_note(&id, &title)),
                None => prompt,
            };
            let prompt = match rebuilt {
                Some(history) => {
                    s.push_inspector_event(bot_id, format!("Context rebuilt for a new session ({} bytes)", history.len()));
                    format!("{history}\n\n{prompt}")
                }
                None => prompt,
            };
            (prompt, images, busy_count, max_concurrent)
        };
        let _ = (busy_count, max_concurrent);
        // Show the user's message + Working… immediately before spawning the CLI engine.
        self.render_now();

        let prepared = agent_runtime::image::prepare_images(&images);
        let has_engine = lock(&self.engines).contains_key(bot_id);
        if !has_engine {
            if let Err(err) = self.start_bot_engine(bot_id) {
                lock(&self.state).push_notice(bot_id, err.clone(), true);
                if let Some(live) = lock(&self.state).live.get_mut(bot_id) {
                    live.busy = false;
                    live.activity_label.clear();
                }
                lock(&self.state).delegations.mark_idle(bot_id);
                self.render_now();
                return Err(err);
            }
        }

        let op = Op::prompt(&effective_prompt, &prepared);
        let send_result = {
            let engines = lock(&self.engines);
            match engines.get(bot_id) {
                Some(engine) => engine.send(&op).map_err(|e| e.to_string()),
                None => Err("Bot engine did not start.".into()),
            }
        };
        if let Err(err) = send_result {
            lock(&self.state).push_notice(bot_id, format!("Send failed: {err}"), true);
            lock(&self.state).delegations.mark_idle(bot_id);
            if let Some(live) = lock(&self.state).live.get_mut(bot_id) {
                live.busy = false;
                live.activity_label.clear();
            }
            self.render_now();
            return Err(err);
        }
        self.render_now();
        if author == "You" && !is_run_key(bot_id) {
            self.watch_first_reply(bot_id);
        }
        Ok(())
    }

    /// The first-reply rescue's watch: after [`first_reply_wait`], one notice
    /// in the chat if this turn's AI still hasn't sent anything.
    fn watch_first_reply(self: &Arc<Self>, key: &str) {
        let Some(wait) = first_reply_wait() else { return };
        let Some(seq) = lock(&self.state).live.get(key).map(|l| l.turn_seq) else { return };
        let (h, key) = (Arc::clone(self), key.to_string());
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            if lock(&h.state).post_first_reply_rescue(&key, seq) {
                h.render_now();
            }
        });
    }

    /// Stops an active bot's turn (and resolves any pending delegation waiter).
    pub fn stop_bot(&self, bot_id: &str) {
        let engine_op = {
            let engines = lock(&self.engines);
            engines.get(bot_id).map(|e| e.send(&Op::Interrupt { cancel_queued: true }))
        };
        let _ = engine_op;
        if let Some(waiter) = lock(&self.delegation_waiters).remove(bot_id) {
            let _ = waiter.send(Err("Stopped by user.".into()));
        }
        let mut s = lock(&self.state);
        if let Some(live) = s.live.get_mut(bot_id) {
            live.busy = false;
            live.activity_label.clear();
        }
        s.delegations.mark_idle(bot_id);
        // Deny any pending delegation approvals owned by this bot.
        let remaining: Vec<PendingApproval> = std::mem::take(&mut s.pending_approvals)
            .into_iter()
            .filter(|a| {
                // A run's cards wait on the run's own engine, not this one.
                if a.engine_key == bot_id {
                    if let ApprovalSource::Delegation { reply, .. } = &a.source {
                        let _ = reply.send(false);
                    }
                    false
                } else {
                    true
                }
            })
            .collect();
        s.pending_approvals = remaining;
    }

    /// Stops and drops a bot's subprocess (e.g. after switching engine/model).
    pub fn restart_bot_session(&self, bot_id: &str) {
        self.stop_bot(bot_id);
        lock(&self.engines).remove(bot_id);
    }

    /// Replaces the whole store with the backup in `dir` (Insights → Restore).
    /// Refused while any conversation is working; every engine is dropped so
    /// no session of the old data carries on.
    pub fn restore_backup(&self, dir: &std::path::Path) -> Result<crate::store::backup::RestoreReport, String> {
        let store = {
            let s = lock(&self.state);
            if let Some((key, _)) = s.live.iter().find(|(_, l)| l.busy) {
                let who = s.bot(&s.lane_owner(key)).map(|b| b.name.clone()).unwrap_or_else(|| key.clone());
                return Err(format!("{who} is working. Stop every bot, then restore."));
            }
            if !s.pending_approvals.is_empty() {
                return Err("Answer or deny the waiting approvals first.".into());
            }
            s.store.clone()
        };
        let keys: Vec<String> = lock(&self.engines).keys().cloned().collect();
        for key in keys {
            if let Some(eng) = lock(&self.engines).remove(&key) {
                let _ = eng.send(&Op::Interrupt { cancel_queued: true });
            }
        }
        let report = crate::store::backup::restore_backup(&store, dir)?;
        let mut s = lock(&self.state);
        s.live.clear();
        s.thread_lanes.clear();
        s.reload_from_disk();
        Ok(report)
    }

    /// Stops a single thread (`thread_id`) of `bot_id` without disturbing any
    /// other concurrently running threads on the same bot.
    pub fn stop_thread(&self, bot_id: &str, thread_id: &str) {
        let is_open = lock(&self.state).bot(bot_id).is_some_and(|b| b.thread_id == thread_id);
        if is_open {
            self.stop_bot(bot_id);
            return;
        }
        let key = crate::state::thread_lane_key(bot_id, thread_id);
        if let Some(eng) = lock(&self.engines).remove(&key) {
            let _ = eng.send(&Op::Interrupt { cancel_queued: true });
        }
        if let Some(waiter) = lock(&self.delegation_waiters).remove(&key) {
            let _ = waiter.send(Err("Stopped by user.".into()));
        }
        let mut s = lock(&self.state);
        if let Some(live) = s.live.get_mut(&key) {
            live.busy = false;
            live.activity_label.clear();
        }
        s.thread_lanes.remove(&key);
    }

    /// Changes `bot_id`'s open thread with `f` (see `store::threads`):
    /// - If the open thread is busy, it continues running in the background
    ///   under `thr:<bot_id>:<old_tid>` (up to `MAX_LIVE_THREADS_PER_BOT = 3`).
    /// - If the newly opened thread was running in the background, its live
    ///   session promotes back to the foreground `bot_id` lane seamlessly.
    pub fn change_thread(
        &self,
        bot_id: &str,
        f: impl FnOnce(&crate::store::Store, &mut BotConfig) -> Result<(), String>,
    ) -> Result<(), String> {
        let (old_tid, old_cwd, was_busy) = {
            let s = lock(&self.state);
            let bot = s.bot(bot_id).ok_or("No such bot.")?;
            let busy = s.live.get(bot_id).is_some_and(|l| l.busy);
            if busy && s.live_thread_count(bot_id) >= crate::state::MAX_LIVE_THREADS_PER_BOT {
                return Err(format!(
                    "{} already has {} threads running at once — stop one or wait before opening another.",
                    bot.name,
                    crate::state::MAX_LIVE_THREADS_PER_BOT
                ));
            }
            (bot.thread_id.clone(), bot.cwd.clone(), busy)
        };

        if !was_busy {
            self.restart_bot_session(bot_id);
        }

        let mut s = lock(&self.state);
        let store = s.store.clone();
        let bot = s.bot_mut(bot_id).ok_or("No such bot.")?;
        f(&store, bot)?;
        bot.unread = 0;
        let new_tid = bot.thread_id.clone();
        let old_still_exists = bot.threads.iter().any(|t| t.id == old_tid);
        let clone = bot.clone();
        roster::save_bot(&store, &clone)?;

        if was_busy && new_tid != old_tid {
            if old_still_exists {
                let bg_key = crate::state::thread_lane_key(bot_id, &old_tid);
                s.thread_lanes.insert(
                    bg_key.clone(),
                    crate::state::ThreadLane {
                        bot_id: bot_id.to_string(),
                        thread_id: old_tid,
                        engine_override: None,
                        model_override: None,
                        cwd: old_cwd,
                    },
                );
                if let Some(old_live) = s.live.remove(bot_id) {
                    s.live.insert(bg_key.clone(), old_live);
                }
                drop(s);
                let mut engs = lock(&self.engines);
                if let Some(eng) = engs.remove(bot_id) {
                    engs.insert(bg_key.clone(), eng);
                }
                drop(engs);
                let mut waiters = lock(&self.delegation_waiters);
                if let Some(w) = waiters.remove(bot_id) {
                    waiters.insert(bg_key, w);
                }
                drop(waiters);
                s = lock(&self.state);
            } else {
                drop(s);
                self.restart_bot_session(bot_id);
                s = lock(&self.state);
            }
        }

        // Promote background lane if switching back into a still-running thread.
        let target_bg_key = crate::state::thread_lane_key(bot_id, &new_tid);
        if s.thread_lanes.remove(&target_bg_key).is_some() {
            if let Some(bg_live) = s.live.remove(&target_bg_key) {
                s.live.insert(bot_id.to_string(), bg_live);
            }
            drop(s);
            let mut engs = lock(&self.engines);
            if let Some(eng) = engs.remove(&target_bg_key) {
                engs.insert(bot_id.to_string(), eng);
            }
            drop(engs);
            let mut waiters = lock(&self.delegation_waiters);
            if let Some(w) = waiters.remove(&target_bg_key) {
                waiters.insert(bot_id.to_string(), w);
            }
            return Ok(());
        }

        let transcript = crate::store::transcript::load_transcript(&store, bot_id);
        let live = s.live.entry(bot_id.to_string()).or_default();
        live.transcript = transcript;
        live.busy = false;
        live.activity_label.clear();
        live.todos.clear();
        live.context_tokens = 0;
        live.status_banner = None;
        live.streaming_assistant_id = None;
        live.streaming_thinking_id = None;
        Ok(())
    }

    /// Opens a new empty thread for `bot_id`, in `cwd` if given; the open
    /// one is kept in the bot's thread list.
    pub fn new_thread(&self, bot_id: &str, cwd: Option<String>) -> Result<(), String> {
        self.change_thread(bot_id, |store, bot| threads::new_thread(store, bot, cwd).map(|_| ()))
    }

    /// Answers a pending `AskUserQuestion` card with `(question, answer)` pairs.
    pub fn answer_ask_question(self: &Arc<Self>, approval_id: &str, answers: &[(String, String)]) {
        let taken = {
            let mut s = lock(&self.state);
            let Some(i) = s.pending_approvals.iter().position(|a| a.id == approval_id) else {
                return;
            };
            s.pending_approvals.remove(i)
        };
        if let ApprovalSource::Engine { request_id } = taken.source {
            let updated = agent_runtime::event::ask_answered_input(&taken.input, answers);
            let op = Op::Answer { request_id, reply: Reply::Allow { input: updated } };
            let _ = lock(&self.engines).get(&taken.engine_key).map(|e| e.send(&op));
        }
        self.sync_run_waiting(&taken.engine_key);
        self.render_now();
    }

    /// Answers a pending inline Permission Broker card (`allow`, `always`, or `deny`).
    pub fn resolve_approval(self: &Arc<Self>, approval_id: &str, allow: bool, always: bool) {
        let taken = {
            let mut s = lock(&self.state);
            let idx = s.pending_approvals.iter().position(|a| a.id == approval_id);
            let Some(i) = idx else { return };
            let approval = s.pending_approvals.remove(i);
            if allow && always {
                if let Some(bot) = s.bot_mut(&approval.bot_id) {
                    if !bot.always_allow_tools.iter().any(|t| t == &approval.tool_name) {
                        bot.always_allow_tools.push(approval.tool_name.clone());
                        let clone = bot.clone();
                        let _ = roster::save_bot(&s.store, &clone);
                    }
                }
            }
            let verdict = match (allow, always) {
                (true, true) => "always-allowed",
                (true, false) => "allowed",
                (false, _) => "denied",
            };
            crate::view::insights::append_activity(
                &s.store,
                &approval.bot_id,
                verdict,
                &format!("{} — {}", approval.tool_name, crate::state::preview_line(&approval.summary)),
            );
            approval
        };

        match taken.source {
            ApprovalSource::Engine { request_id } => {
                let reply = if allow {
                    if always && !taken.suggestions.is_null() {
                        Reply::AllowAlways { input: taken.input, rules: taken.suggestions }
                    } else {
                        Reply::Allow { input: taken.input }
                    }
                } else {
                    Reply::Deny { message: "Denied by user in Korupsi Bot.".into() }
                };
                let op = Op::Answer { request_id, reply };
                let _ = lock(&self.engines).get(&taken.engine_key).map(|e| e.send(&op));
            }
            ApprovalSource::Delegation { reply, .. } => {
                let _ = reply.send(allow);
            }
        }
        self.sync_run_waiting(&taken.engine_key);
        self.render_now();
    }

    /// Starts the configured BYOA [`RuntimeEngine`] for `bot_id`'s own chat.
    fn start_bot_engine(self: &Arc<Self>, bot_id: &str) -> Result<(), String> {
        self.start_engine(bot_id, bot_id, None)
    }

    /// Starts `bot_id`'s engine for conversation `key`: its own chat, which
    /// resumes the open thread's session, or `run`, a run of one of its
    /// automations, in a fresh session told how a run reports.
    pub(crate) fn start_engine(self: &Arc<Self>, key: &str, bot_id: &str, run: Option<&RunLane>) -> Result<(), String> {
        let bridge = self.ensure_bridge();
        let (store, bot, all_bots, workspace, skill_authoring, cli_paths, custom_acp, claude_ep, is_bg_thread) = {
            let s = lock(&self.state);
            let mut bot = s.bot(bot_id).cloned().ok_or_else(|| format!("Bot '{bot_id}' not found."))?;
            let bg = s.thread_lanes.get(key).cloned();
            if let Some(lane) = run {
                let routine = routines::load_routines(&s.store, &bot.id).into_iter().find(|r| r.id == lane.routine_id);
                if let Some(m) = routine.as_ref().and_then(|r| r.model_override.clone()).filter(|m| !m.trim().is_empty()) {
                    bot.model = m;
                }
                // A run works in its results thread's folder, not whichever
                // thread happens to be open in the chat when it fires.
                let results = routine.and_then(|r| r.results_thread_id);
                let tid = threads::existing_or_open(&bot, results.as_deref());
                bot.cwd = bot.threads.iter().find(|t| t.id == tid).and_then(|t| t.cwd.clone());
            } else if let Some(tl) = &bg {
                if let Some(eng) = tl.engine_override {
                    bot.engine = eng;
                }
                if let Some(m) = tl.model_override.as_ref().filter(|m| !m.trim().is_empty()) {
                    bot.model = m.clone();
                }
                if tl.cwd.is_some() {
                    bot.cwd = tl.cwd.clone();
                }
            } else {
                let eff_model = threads::effective_open_thread_model(&bot).to_string();
                bot.model = eff_model;
            }
            // The bot (or this thread) works in its own folder when one is set,
            // otherwise in its private directory — never the host window's project.
            let ws = bot
                .cwd
                .clone()
                .filter(|c| !c.trim().is_empty())
                .or_else(|| Some(s.store.bot_dir(&bot.id).to_string_lossy().into_owned()));
            let claude_ep = bot
                .claude_endpoint_id
                .as_deref()
                .and_then(|eid| s.config.claude_endpoints.iter().find(|e| e.id == eid).cloned());
            (
                s.store.clone(),
                bot,
                s.bots.iter().filter(|b| !b.archived).cloned().collect::<Vec<_>>(),
                ws,
                s.config.skill_authoring,
                s.config.cli_paths.clone(),
                s.config.custom_acp.clone(),
                claude_ep,
                bg.is_some(),
            )
        };

        let prompt_fname = if run.is_some() {
            "runtime-prompt-run.md".to_string()
        } else if is_bg_thread {
            format!("runtime-prompt-{}.md", crate::store::sanitize_slug(key))
        } else {
            "runtime-prompt.md".to_string()
        };
        let (prompt_text, prompt_file) = match run {
            Some(_) => context::prepare_prompt_file_with(&store, &bot, &all_bots, skill_authoring, routines::AUTOMATION_RUN_PROMPT, &prompt_fname)?,
            None => context::prepare_prompt_file_with(&store, &bot, &all_bots, skill_authoring, "", &prompt_fname)?,
        };
        // A run or fresh parallel thread starts fresh; the bot's own open chat resumes its session.
        let resume = if run.is_some() || is_bg_thread { None } else { bot.session_id.clone() };
        let log = match run {
            Some(lane) => routines::run_transcript_path(&store, &bot.id, &lane.run_id).with_extension("log"),
            None => store.bot_dir(&bot.id).join("engine.log"),
        };
        let mcp_file = bridge
            .as_ref()
            .and_then(|b| context::write_claude_mcp_config(&store, &bot, b, key).ok());

        let harness_ev = Arc::clone(self);
        let key_ev = key.to_string();
        let on_event = move |ev: agent_runtime::Event| {
            harness_ev.on_engine_event(&key_ev, ev);
        };

        let harness_ex = Arc::clone(self);
        let key_ex = key.to_string();
        let on_exit = move |stderr: String, generation: u64| {
            // A run's engine is the run's to drop (`end_run`).
            if !is_run_key(&key_ex) {
                lock(&harness_ex.engines).remove(&key_ex);
            }
            lock(&harness_ex.state).on_engine_exit(&key_ex, generation, stderr.clone());
            if let Some(waiter) = lock(&harness_ex.delegation_waiters).remove(&key_ex) {
                let _ = waiter.send(Err("Target bot process exited unexpectedly.".into()));
            }
            if is_run_key(&key_ex) {
                // It stopped before it finished; a run that already ended is left alone.
                let why = if stderr.trim().is_empty() { "Its engine stopped before it finished.".to_string() } else { format!("Its engine stopped: {}", stderr.trim()) };
                harness_ex.end_run(&key_ex, RunEnd::Failed(why));
            }
            harness_ex.request_render();
        };

        let engine = match bot.engine {
            RuntimeKind::Claude => {
                let install = rt_claude::locate_with_custom(cli_paths.get("claude").map(Path::new))?;
                let mode = threads::effective_open_thread_trust(&bot).claude_permission_mode();
                let launch_cfg = claude_ep.as_ref().map(|ep| {
                    let mut env = vec![("ANTHROPIC_BASE_URL".to_string(), ep.base_url.clone())];
                    if let Some(tok) = agent_backends::keychain::get(&crate::store::claude_endpoint_keychain_name(&ep.id))
                        .filter(|k| !k.trim().is_empty())
                    {
                        env.push(("ANTHROPIC_AUTH_TOKEN".to_string(), tok.clone()));
                        env.push(("ANTHROPIC_API_KEY".to_string(), tok));
                    }
                    rt_claude::ClaudeLaunchConfig {
                        env,
                        custom_flags: Vec::new(),
                        process_wrapper: None,
                        use_python_env: false,
                    }
                });
                let options = StartOptions {
                    install: &install,
                    workspace: workspace.as_deref(),
                    model: &bot.model,
                    permission_mode: mode,
                    effort: &bot.effort,
                    resume: resume.as_deref(),
                    fork: false,
                    resume_at: None,
                    continue_interrupted: false,
                    worktree: None,
                    log: Some(log.clone()),
                    teleport: None,
                    launch: launch_cfg.as_ref(),
                    allow_bypass: false,
                    append_system_prompt: None,
                    append_system_prompt_file: Some(&prompt_file),
                    mcp_config: mcp_file.as_deref(),
                    rehost: None,
                };
                let session = rt_claude::Session::start(options, on_event, on_exit).map_err(|e| format!("Failed to start Claude Code: {e}"))?;
                RuntimeEngine::Claude(session)
            }
            RuntimeKind::Grok => {
                // Share Makelar Code's saved API connections & Keychain entries.
                let makelar_dir = store.root().parent().map(|p| p.join("makelar-code")).unwrap_or_else(|| store.bot_dir(&bot.id));
                let mut settings = MakelarSettings::load(Some(&makelar_dir), workspace.as_deref());
                if let Some(gp) = cli_paths.get("grok").filter(|p| !p.trim().is_empty()) {
                    settings.grok_path = Some(gp.clone());
                }
                if !bot.model.is_empty() && bot.model != "default" {
                    settings.model = bot.model.clone();
                }
                let api_key = keychain::resolve_key(&settings);
                let servers = bridge.as_ref().map(|b| context::grok_mcp_servers(&store, &bot, b, key)).unwrap_or_default();
                let extra_home = GrokHome { hook: None, servers, system_prompt: Some(prompt_text) };
                // A run gets a Grok home of its own beside the bot's.
                let bot_grok_dir = match run {
                    Some(lane) => {
                        let dir = store.bot_dir(&bot.id).join("routine-runs").join(format!("{}-grok", lane.run_id));
                        let _ = std::fs::create_dir_all(&dir);
                        dir
                    }
                    None => store.bot_dir(&bot.id),
                };
                let grok = rt_grok::start_with_home(
                    &settings,
                    api_key.as_deref(),
                    &bot_grok_dir,
                    workspace.as_deref(),
                    resume.as_deref(),
                    &extra_home,
                    on_event,
                    on_exit,
                )?;
                RuntimeEngine::Grok(grok)
            }
            RuntimeKind::Antigravity => {
                let install = antigravity::agy::locate(cli_paths.get("antigravity").map(String::as_str))?;
                let api_key = std::env::var("GEMINI_API_KEY").ok().filter(|s| !s.trim().is_empty());
                let model = if bot.model.is_empty() || bot.model == "default" {
                    rt_agy::DEFAULT_MODEL.to_string()
                } else {
                    bot.model.clone()
                };
                if let Some(b) = bridge.as_ref() {
                    let _ = context::sync_agy_mcp_config(&store, &bot, b, key);
                }
                let mode = threads::effective_open_thread_trust(&bot).claude_permission_mode();
                let hold = antigravity::settings::AntigravitySettings::load(workspace.as_deref()).queued_messages == "queue";
                let agy = rt_agy::start_with_install_and_persona(
                    &install,
                    api_key.as_deref(),
                    &model,
                    &bot.effort,
                    mode,
                    workspace.as_deref(),
                    resume.as_deref(),
                    Some(prompt_text),
                    hold,
                    None,
                    on_event,
                    on_exit,
                )?;
                RuntimeEngine::Antigravity(agy)
            }
            RuntimeKind::Codex => {
                let install = rt_codex::locate(cli_paths.get("codex").map(Path::new))?;
                let mcp_servers = bridge.as_ref().map(|b| context::codex_mcp_servers(&store, &bot, b, key)).unwrap_or_default();
                let sandbox = match threads::effective_open_thread_trust(&bot) {
                    roster::TrustPolicy::Ask => "read-only",
                    roster::TrustPolicy::AutoEdit => "workspace-write",
                    roster::TrustPolicy::Autonomous => "danger-full-access",
                };
                let opts = CodexOptions {
                    binary: install.binary,
                    path_env: install.path_env,
                    model: bot.model.clone(),
                    workspace,
                    resume: resume.clone(),
                    sandbox: sandbox.into(),
                    system_prompt: Some(prompt_text),
                    mcp_servers,
                    env: Vec::new(),
                    extra_args: Vec::new(),
                    rehost: None,
                    app_server: None,
                };
                let codex = rt_codex::CodexEngine::start(opts, on_event, on_exit)?;
                RuntimeEngine::Codex(codex)
            }
            RuntimeKind::Acp => {
                let preset_id = bot.acp_preset.as_deref().unwrap_or("opencode");
                let (binary, args, env) = if let Some(spec) = custom_acp.iter().find(|c| c.id == preset_id) {
                    let bin = spec.cli.first().ok_or_else(|| format!("customAcp '{}' has an empty cli list.", spec.id))?;
                    (PathBuf::from(bin), spec.cli[1..].to_vec(), spec.environment.clone())
                } else {
                    let preset = agent_runtime::acp::find_preset(preset_id)
                        .ok_or_else(|| format!("Unknown ACP preset '{preset_id}'."))?;
                    let override_path = cli_paths.get(preset.id).or_else(|| cli_paths.get("acp")).map(String::as_str);
                    let bin = agent_runtime::acp::locate_preset_binary(preset.id, override_path)
                        .ok_or_else(|| format!("{} (`{}`) not found. Install via: {}", preset.label, preset.binary, preset.install_hint))?;
                    let args: Vec<String> = preset.default_args.iter().map(|s| (*s).to_string()).collect();
                    (bin, args, Vec::new())
                };
                let mcp_servers = bridge.as_ref().map(|b| context::acp_mcp_servers(&store, &bot, b, key)).unwrap_or_default();
                let acp = agent_runtime::acp::AcpGenericEngine::start(
                    agent_runtime::acp::AcpGenericOptions {
                        binary,
                        args,
                        env,
                        workspace,
                        model: bot.model.clone(),
                        resume,
                        system_prompt: Some(prompt_text),
                        mcp_servers,
                        rehost: None,
                    },
                    on_event,
                    on_exit,
                )?;
                RuntimeEngine::Acp(acp)
            }
            RuntimeKind::Api => {
                let prov_id = bot.api_provider.as_deref().unwrap_or("ollama");
                let preset = agent_runtime::openai_compat::find_api_provider(prov_id);
                let base_url = bot
                    .api_base_url
                    .clone()
                    .filter(|u| !u.trim().is_empty())
                    .or_else(|| preset.map(|p| p.base_url.to_string()))
                    .unwrap_or_else(|| "http://127.0.0.1:11434/v1".into());
                let protocol = preset.map_or(agent_runtime::openai_compat::ApiProtocol::OpenAi, |p| p.protocol);
                let key_acct = preset.map_or(prov_id, |p| p.keychain_account);
                let api_key = keychain::get(key_acct).or_else(|| keychain::get(&format!("kbot-api:{prov_id}")));
                if preset.is_some_and(|p| p.needs_key) && api_key.is_none() {
                    return Err(format!(
                        "{} needs an API key — save one in Bot Profile → API Provider Key.",
                        preset.map_or(prov_id, |p| p.label)
                    ));
                }
                let model = if bot.model.is_empty() || bot.model == "default" {
                    preset.map_or_else(|| "gpt-4o-mini".into(), |p| p.default_model.to_string())
                } else {
                    bot.model.trim_start_matches("pi:").to_string()
                };
                // When the model explicitly opts into Pi RPC (`pi:<model>`) and `makelar` is available, run Pi RPC with tools!
                if bot.model.starts_with("pi:") && agent_runtime::pi::is_available(cli_paths.get("pi").map(String::as_str)) {
                    let makelar_dir = store.root().parent().map(|p| p.join("makelar-code")).unwrap_or_else(|| store.bot_dir(&bot.id));
                    let mut settings = MakelarSettings::load(Some(&makelar_dir), workspace.as_deref());
                    settings.provider = prov_id.to_string();
                    settings.model = model;
                    settings.base_url = Some(base_url);
                    let pi_eng = agent_runtime::pi::start(
                        &settings,
                        api_key.as_deref(),
                        &store.bot_dir(&bot.id),
                        workspace.as_deref(),
                        resume.as_deref(),
                        cli_paths.get("pi").map(String::as_str),
                        on_event,
                        on_exit,
                    )?;
                    RuntimeEngine::Pi(pi_eng)
                } else {
                    // A bare model gets file and shell tools in its folder, and Korupsi Bot's own.
                    let cwd = workspace.as_deref().map(PathBuf::from).unwrap_or_else(|| store.bot_dir(&bot.id));
                    let tools = self.api_tools(&bot, key, cwd.clone());
                    let prompt_text = format!(
                        "{prompt_text}\n\n## Your tools\nYou work through tools. list_files, read_file, write_file, edit_file, append_file, delete_file and run_command act in your working folder ({}); paths outside it are refused. Read a file before you edit it. Korupsi Bot's own tools (find_tool, use_tool and the rest) work as described.",
                        cwd.display()
                    );
                    let api_eng = agent_runtime::openai_compat::OpenAiCompatEngine::start(
                        agent_runtime::openai_compat::OpenAiCompatOptions {
                            provider_id: prov_id.to_string(),
                            base_url,
                            protocol,
                            api_key,
                            model,
                            system_prompt: Some(prompt_text),
                            resume_session_id: resume,
                            tools: Some(tools),
                            cwd: Some(cwd),
                            ..agent_runtime::openai_compat::OpenAiCompatOptions::default()
                        },
                        on_event,
                    )?;
                    RuntimeEngine::Api(Box::new(api_eng))
                }
            }
            RuntimeKind::Custom => {
                let cfg = bot.custom_cli.clone().unwrap_or_default();
                let opts = CustomOptions {
                    binary: PathBuf::from(&cfg.binary),
                    args: cfg.args,
                    env: bridge
                        .as_ref()
                        .map(|b| vec![("KORUPSI_BOT_HARNESS_ADDR".into(), b.addr.clone()), ("KORUPSI_BOT_HARNESS_TOKEN".into(), b.token.clone()), ("KORUPSI_BOT_BOT_ID".into(), bot.id.clone())])
                        .unwrap_or_default(),
                    workspace,
                    protocol: cfg.protocol,
                    system_prompt: Some(prompt_text),
                };
                let custom = CustomEngine::start(opts, on_event, on_exit)?;
                RuntimeEngine::Custom(custom)
            }
        };

        let gen = engine.generation();
        let caps = engine.caps();
        {
            let mut s = lock(&self.state);
            // A run stopped while its engine started: nothing waits for it.
            if is_run_key(key) && !s.run_lanes.contains_key(key) {
                drop(s);
                std::thread::spawn(move || drop(engine));
                return Err("The run was stopped.".into());
            }
            let live = s.live.entry(key.to_string()).or_default();
            live.active_generation = gen;
            live.caps = caps;
        }
        lock(&self.engines).insert(key.to_string(), engine);
        Ok(())
    }

    fn on_engine_event(self: &Arc<Self>, key: &str, event: agent_runtime::Event) {
        let outcome = lock(&self.state).apply_event(key, event);
        // A turn of a bot's own chat ended well: maybe worth a skill.
        let learn = matches!(outcome.finished_reply, Some(Ok(_))) && !key.contains(':');
        if let Some(cost) = outcome.cost_usd {
            let (store, owner) = {
                let s = lock(&self.state);
                (s.store.clone(), s.lane_owner(key))
            };
            crate::view::insights::record_usage_spend(&store, &owner, cost);
        }
        if outcome.approvals_changed {
            let s = lock(&self.state);
            let owner = s.lane_owner(key);
            if let Some(apr) = s.pending_approvals.iter().rev().find(|a| a.bot_id == owner) {
                let name = s.bot(&owner).map_or(owner.clone(), |b| b.name.clone());
                crate::view::insights::notify(&s.store, &owner, "approval", &format!("{name} needs you"), &apr.summary, true);
            }
        }
        if let Some((request_id, input)) = outcome.auto_allow_request {
            let op = Op::Answer { request_id, reply: Reply::Allow { input } };
            let _ = lock(&self.engines).get(key).map(|e| e.send(&op));
        }
        if is_run_key(key) {
            if outcome.approvals_changed {
                self.sync_run_waiting(key);
            }
            if let Some(reply) = outcome.finished_reply {
                let end = match reply {
                    Ok(text) => RunEnd::Reply { text, cost_usd: outcome.cost_usd },
                    Err(why) => {
                        self.reschedule_run_on_quota_limit(key, &why);
                        RunEnd::Failed(why)
                    }
                };
                self.end_run(key, end);
            }
        } else if let Some(reply) = outcome.finished_reply {
            let reply_ok = reply.is_ok();
            if let Err(why) = &reply {
                self.maybe_switch_to_fallback_ai(key, why);
                self.drop_stale_session(key, why);
            }
            let reply_for_speech = reply.clone();
            let waiter = lock(&self.delegation_waiters).remove(key);
            let was_delegation = waiter.is_some();
            if let Some(waiter) = waiter {
                let _ = waiter.send(reply);
            }
            if reply_ok && !key.starts_with("run:") && !key.starts_with("thr:") {
                self.maybe_generate_thread_title(key);
            }
            // Done notice: the end of the job the person asked for, not of a turn that handed work on.
            if let (Ok(text), false) = (&reply_for_speech, was_delegation) {
                let mut s = lock(&self.state);
                if outcome.next_queued_prompt.is_none() && !key.contains(':') {
                    let (h, k, t) = (Arc::clone(self), key.to_string(), text.clone());
                    // Off the state lock: it reads the config and transcript itself.
                    std::thread::spawn(move || h.maybe_suggest_reply(&k, &t));
                }
                if s.take_done_notice(key, outcome.next_queued_prompt.is_some()) {
                    let owner = s.lane_owner(key);
                    let name = s.bot(&owner).map_or(owner.clone(), |b| b.name.clone());
                    let viewing = s.active_chat_bot_id() == Some(owner.as_str());
                    crate::view::insights::notify(&s.store, &owner, "done", &format!("{name} is done"), &crate::state::preview_line(text), !viewing);
                }
            }
            // Spoken replies: the bot's own chat (not a delegation it answered), at the turn's real end.
            if let (Ok(text), false, true) = (&reply_for_speech, was_delegation, outcome.next_queued_prompt.is_none()) {
                let voice = {
                    let s = lock(&self.state);
                    s.bot(key).filter(|b| b.auto_speak && !key.contains(':')).map(|b| b.voice.clone())
                };
                if let Some(voice) = voice {
                    let _ = self.read_aloud(text, voice.as_deref());
                }
            }
            // Automation reports that waited for this turn to end land now.
            self.flush_reports(key);
            if let Some(next_q) = outcome.next_queued_prompt {
                let h = Arc::clone(self);
                let lane = key.to_string();
                std::thread::spawn(move || {
                    let _ = h.send_prompt(&lane, "You", &next_q);
                });
            }
        }
        if learn {
            self.maybe_auto_learn(key);
        }
        if outcome.needs_full_render {
            self.render_now();
        } else {
            self.request_render();
        }
    }

    /// Dispatches one authenticated MCP tool call arriving from a bot's
    /// `--harness-mcp` subprocess.
    fn handle_mcp_tool(self: &Arc<Self>, caller_bot_id: &str, lane: &str, tool: &str, args: Value) -> Result<String, String> {
        let disabled_groups = lock(&self.state).bot(caller_bot_id).map(mcp_bridge::bot_disabled_groups).unwrap_or_default();
        if !mcp_bridge::is_tool_allowed(tool, &disabled_groups) {
            return Err(format!("Tool '{tool}' belongs to a tool group switched off for this bot."));
        }
        match tool {
            "find_tool" => {
                let query = args["query"].as_str().unwrap_or_default();
                let hits = mcp_bridge::search_catalog_tools(query, &disabled_groups);
                serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())
            }
            "tool_result_read" => {
                let id = args["id"].as_str().unwrap_or_default().trim();
                let offset = args["offset"].as_u64().unwrap_or(0) as usize;
                let bot_dir = lock(&self.state).store.bot_dir(caller_bot_id);
                tool_results::read(&bot_dir, lane, id, offset)
            }
            "use_tool" => {
                let inner_name = args["tool_name"].as_str().unwrap_or_default().trim();
                if inner_name.is_empty() || inner_name == "use_tool" {
                    return Err("use_tool requires a valid `tool_name`.".into());
                }
                let inner_args = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                self.handle_mcp_tool(caller_bot_id, lane, inner_name, inner_args)
            }
            "roster_list_bots" => {
                let s = lock(&self.state);
                let caller = s.bot(caller_bot_id);
                let list: Vec<Value> = s
                    .bots
                    .iter()
                    .filter(|b| !b.archived && (b.id == caller_bot_id || caller.is_none_or(|c| roster::may_reach(c, b))))
                    .map(|b| {
                        json!({
                            "id": b.id,
                            "name": b.name,
                            "department": b.department,
                            "role": b.role.label(),
                            "title": b.title,
                            "engine": b.engine.id(),
                            "busy": s.delegations.is_busy(&b.id),
                        })
                    })
                    .collect();
                serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
            }
            "roster_read_notes" => {
                let target = args["bot_id"].as_str().unwrap_or(caller_bot_id);
                let store = lock(&self.state).store.clone();
                let mem = roster::read_memory(&store, target);
                let notes = roster::read_notes(&store, target);
                let mut out = format!("# {target} — MEMORY.md\n\n{mem}\n");
                for (name, body) in notes {
                    out.push_str(&format!("\n## Note: {name}\n\n{body}\n"));
                }
                Ok(out)
            }
            "memory_read" => {
                let store = lock(&self.state).store.clone();
                Ok(roster::read_memory(&store, caller_bot_id))
            }
            "memory_append" => {
                let note = args["note"].as_str().unwrap_or_default();
                let scope = args["scope"].as_str().unwrap_or("everywhere");
                let until = args["until"].as_str();
                if let Some(topic) = args["topic"].as_str().filter(|t| !t.trim().is_empty()) {
                    let store = lock(&self.state).store.clone();
                    let p = memory_upkeep::write_topic(&store, caller_bot_id, topic, note)?;
                    return Ok(format!("Saved topic memory `{}`.", p.display()));
                }
                let (store, bot) = {
                    let s = lock(&self.state);
                    let b = s.bot(caller_bot_id).cloned().ok_or("Caller bot not found.")?;
                    (s.store.clone(), b)
                };
                let today = memory_upkeep::today_ymd(now_secs());
                memory_upkeep::append_memory_scoped(&store, &bot, scope, note, until, &today)
            }
            "memory_update" => {
                let find = args["find"].as_str().unwrap_or_default();
                let replace = args["replace"].as_str().unwrap_or_default();
                let store = lock(&self.state).store.clone();
                let before = roster::read_memory(&store, caller_bot_id);
                let after = memory_upkeep::edit_memory_text(&before, find, replace)?;
                roster::write_memory(&store, caller_bot_id, &after)?;
                let removed = replace.trim().is_empty();
                let summary = if removed { "Removed a line from MEMORY.md" } else { "Changed a line in MEMORY.md" };
                let chg_id = crate::store::changes::record_change(
                    &store,
                    caller_bot_id,
                    summary,
                    crate::store::changes::ChangeKind::Memory { target_bot_id: caller_bot_id.to_string(), before, after: after.clone() },
                )?;
                let details = if removed { format!("Removed: {}", find.trim()) } else { format!("{} → {}", find.trim(), replace.trim()) };
                self.post_change_line(caller_bot_id, summary, &details, &chg_id);
                Ok(format!("{summary} (with Undo in chat)."))
            }
            "memory_log" => {
                let entry = args["entry"].as_str().unwrap_or_default().trim();
                if entry.is_empty() {
                    return Err("memory_log requires a non-empty `entry`.".into());
                }
                let store = lock(&self.state).store.clone();
                let ymd = memory_upkeep::today_ymd(now_secs());
                memory_upkeep::append_daily_log(&store, caller_bot_id, &ymd, entry)?;
                Ok(format!("Logged to your journal for {ymd} (found again by recall; not loaded into every turn)."))
            }
            "propose_team_memory" => {
                let store = lock(&self.state).store.clone();
                let before = memory_upkeep::read_team_memory(&store);
                let after = if let Some(full) = args["full_markdown"].as_str().filter(|s| !s.trim().is_empty()) {
                    full.to_string()
                } else {
                    let note = args["note"].as_str().unwrap_or_default().trim();
                    if note.is_empty() {
                        return Err("propose_team_memory requires `note` or `full_markdown`.".into());
                    }
                    let ymd = memory_upkeep::today_ymd(now_secs());
                    if before.trim().is_empty() {
                        format!("# Shared Team Memory\n\n- [{ymd}] {note}\n")
                    } else {
                        format!("{}\n- [{ymd}] {note}\n", before.trim_end())
                    }
                };
                let _ = memory_upkeep::write_team_memory(&store, &after)?;
                let after_saved = memory_upkeep::read_team_memory(&store);
                let after_text = after_saved.clone();
                let chg_id = crate::store::changes::record_change(
                    &store,
                    caller_bot_id,
                    "Updated shared team-memory.md",
                    crate::store::changes::ChangeKind::TeamMemory {
                        before,
                        after: after_saved,
                    },
                )?;
                self.post_change_line(caller_bot_id, "Updated shared team memory (`team-memory.md`)", &after_text, &chg_id);
                self.render_now();
                Ok("Updated shared team-memory.md (with Undo in chat).".into())
            }
            name if name.starts_with("browser_") => self.browser_tool(caller_bot_id, lane, name, &args),
            "attach_file" => self.attach_file_tool(caller_bot_id, lane, &args),
            "decide" => self.decide_tool(caller_bot_id, &args),
            "what_changed" => self.what_changed_tool(caller_bot_id, &args),
            "app_settings" => self.app_settings_tool(caller_bot_id, &args),
            "about_me" => {
                let (store, name) = {
                    let s = lock(&self.state);
                    (s.store.clone(), s.bot(caller_bot_id).map_or_else(|| caller_bot_id.to_string(), |b| b.name.clone()))
                };
                let fact = args["fact"].as_str().unwrap_or_default();
                match args["action"].as_str().unwrap_or_default() {
                    "learn" => crate::store::about_me::learn(&store, &name, fact),
                    "forget" => crate::store::about_me::forget(&store, fact).map(|n| format!("Forgot {n} learned fact(s) mentioning \"{}\"; no bot learns it again.", fact.trim())),
                    "remember_again" => crate::store::about_me::unforget(&store, fact).map(|()| format!("\"{}\" may be learned again.", fact.trim())),
                    other => Err(format!("Unknown about_me action '{other}'.")),
                }
            }
            "extract" => self.extract_tool(caller_bot_id, &args),
            "assignment_status" => self.assignment_status_tool(caller_bot_id, &args),
            "list_room_targets" => self.list_room_targets_tool(caller_bot_id),
            "post_to_thread" => self.post_to_thread_tool(caller_bot_id, &args),
            "retry_thread" => self.retry_thread_tool(caller_bot_id, &args),
            "list_team_setup" => self.list_team_setup_tool(caller_bot_id),
            "list_team_library" => self.list_team_library_tool(caller_bot_id),
            "propose_bot_deletion" => self.propose_bot_deletion_tool(caller_bot_id, &args),
            "list_unread_notifications" => {
                let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
                let store = lock(&self.state).store.clone();
                let list = crate::store::notifications::unread(&store, limit);
                serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
            }
            "mark_notifications_read" => {
                let ids: Vec<String> = args["ids"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
                if ids.is_empty() && args["all"].as_bool() != Some(true) {
                    return Err("Give `ids`, or `all: true` to mark every notification read.".into());
                }
                let store = lock(&self.state).store.clone();
                let n = crate::store::notifications::mark_read(&store, &ids)?;
                Ok(format!("Marked {n} notification(s) read."))
            }
            "list_rooms" => self.list_rooms_tool(),
            "post_to_room" => self.post_to_room_tool(caller_bot_id, &args),
            "manage_room" => self.manage_room_tool(caller_bot_id, &args),
            "propose_profile" => self.propose_profile_tool(caller_bot_id, &args),
            "propose_model" => self.propose_model_tool(caller_bot_id, &args),
            "skills_list" => self.skills_list_tool(caller_bot_id),
            "skill_manage" => self.skill_manage_tool(caller_bot_id, &args),
            "list_threads" => self.list_threads_tool(caller_bot_id),
            "rename_thread" => self.rename_thread_tool(caller_bot_id, &args),
            "set_main_thread" => self.set_main_thread_tool(caller_bot_id, &args),
            "close_thread" => self.close_thread_tool(caller_bot_id, &args),
            "chat_folders" => self.chat_folders_tool(caller_bot_id, &args),
            "session_search" => self.session_search_tool(caller_bot_id, &args),
            "mcp_server" => self.mcp_server_tool(caller_bot_id, &args),
            "create_bot" => self.create_bot_tool(caller_bot_id, &args),
            "share" => self.share_tool(caller_bot_id, &args),
            "coordinate_bots" => self.coordinate_bots_tool(caller_bot_id, &args),
            "burst" => self.burst_tool(caller_bot_id, &args),
            "list_models" => self.list_models_tool(),
            "start_thread" => self.start_thread_tool(caller_bot_id, &args),
            "propose_team_setup" => self.propose_team_setup_tool(caller_bot_id, &args),
            "request_handoff" => self.request_handoff_tool(caller_bot_id, &args),
            "wait_until" => self.wait_until_tool(caller_bot_id, &args),
            "check_back" => self.check_back_tool(caller_bot_id, &args),
            "list_waits" => self.list_waits_tool(caller_bot_id),
            "cancel_wait" => self.cancel_wait_tool(caller_bot_id, &args),
            "create_options_card" => self.create_options_card_tool(caller_bot_id, &args),
            "show_widget" => self.show_widget_tool(caller_bot_id, &args),
            "show_html" => self.show_html_tool(caller_bot_id, &args),
            "view_data_table" => self.view_data_table_tool(caller_bot_id, &args),
            "request_credential" => {
                let name = args["secret_name"].as_str().unwrap_or_default().trim();
                let desc = args["description"].as_str().unwrap_or_default().trim();
                if name.is_empty() {
                    return Err("request_credential requires `secret_name`.".into());
                }
                let mut s = lock(&self.state);
                let req = crate::store::vault::CredentialRequest {
                    id: next_id("cred"),
                    bot_id: caller_bot_id.to_string(),
                    secret_name: name.to_string(),
                    description: desc.to_string(),
                    fulfilled: false,
                };
                s.credential_requests.push(req);
                s.push_notice(
                    caller_bot_id,
                    format!("🔑 Credential `{name}` requested — enter it in Inbox (Insights & Vault); it is stored encrypted, never in chat."),
                    false,
                );
                let bname = s.bot(caller_bot_id).map_or(caller_bot_id.to_string(), |b| b.name.clone());
                let store = s.store.clone();
                drop(s);
                crate::view::insights::notify(&store, caller_bot_id, "credential", &format!("{bname} needs a credential"), name, true);
                self.render_now();
                Ok(format!("Asked the person to enter `{name}` securely. Call `vault_handle` after they save it."))
            }
            "vault_handle" => {
                let name = args["secret_name"].as_str().unwrap_or_default().trim();
                let store = lock(&self.state).store.clone();
                let path = crate::store::vault::issue_temp_secret_file(&store, caller_bot_id, name)?;
                Ok(format!(
                    "Secret `{name}` is readable at `{}` (0600, expires within 24h). Read it from disk; never echo its value.",
                    path.display()
                ))
            }
            "skill_draft" => {
                let (store, enabled) = {
                    let s = lock(&self.state);
                    (s.store.clone(), s.config.skill_authoring)
                };
                if !enabled {
                    return Err("Skill authoring is disabled in Korupsi Bot settings.".into());
                }
                let name = args["name"].as_str().unwrap_or_default().trim();
                let desc = args["description"].as_str().unwrap_or_default().trim();
                let body = args["body"].as_str().unwrap_or_default().trim();
                if name.is_empty() || body.is_empty() {
                    return Err("skill_draft requires non-empty `name` and `body`.".into());
                }
                let draft = skills::save_draft(&store, name, desc, body)?;
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(format!("Draft skill `{}` queued for user review in Skills -> Review Queue.", draft.name))
            }
            "trigger_info" => self.trigger_info(caller_bot_id, &args),
            "trigger" => self.trigger_tool(caller_bot_id, &args),
            "delete_trigger" => self.delete_trigger(caller_bot_id, &args),
            // Older bots' tool: a paused automation the person turns on.
            "routine_propose" => {
                let name = args["name"].as_str().unwrap_or("Proposed Routine").trim();
                let schedule = args["schedule"].as_str().unwrap_or("Manual").trim();
                let prompt = args["prompt"].as_str().unwrap_or_default().trim();
                if prompt.is_empty() {
                    return Err("routine_propose requires a non-empty `prompt`.".into());
                }
                let store = lock(&self.state).store.clone();
                let now = now_secs();
                let mut list = roster::load_routines(&store, caller_bot_id);
                let mut routine = RoutineSpec {
                    id: routines::new_routine_id(&list, name),
                    name: name.to_string(),
                    prompt: prompt.to_string(),
                    enabled: false,
                    when: routines::parse_schedule_text(schedule, now),
                    last_status: Some("Proposed (paused)".into()),
                    revision: 1,
                    created_secs: now,
                    updated_secs: now,
                    ..RoutineSpec::default()
                };
                routine.reschedule(now);
                list.push(routine);
                roster::save_routines(&store, caller_bot_id, &list)?;
                self.render_now();
                Ok(format!("Proposed routine '{name}' ({schedule}). Saved paused for user review."))
            }
            "roster_delegate_task" => {
                let target_raw = args["target_bot_id"].as_str().unwrap_or_default().trim();
                let prompt = args["prompt"].as_str().unwrap_or_default().trim();
                if target_raw.is_empty() || prompt.is_empty() {
                    return Err("roster_delegate_task requires `target_bot_id` and `prompt`.".into());
                }
                self.execute_delegation(caller_bot_id, target_raw, prompt)
            }
            other => Err(format!("Unknown Korupsi Bot tool: {other}")),
        }
    }

    /// Executes an inter-bot delegation with cycle/depth/concurrency guards,
    /// Permission Broker gating, visible handoff cards in both threads, and
    /// synchronous reply collection back to the calling bot.
    pub fn execute_delegation(self: &Arc<Self>, from_bot_id: &str, target_query: &str, prompt: &str) -> Result<String, String> {
        let (target_bot, caller_bot, chain, need_approval) = {
            let s = lock(&self.state);
            let caller = s.bot(from_bot_id).cloned().ok_or_else(|| format!("Caller bot '{from_bot_id}' not found"))?;
            let target = s
                .bots
                .iter()
                .find(|b| !b.archived && (b.id == target_query || b.name.eq_ignore_ascii_case(target_query)))
                .cloned()
                .ok_or_else(|| format!("Target bot '{target_query}' not found on roster."))?;
            if !caller.can_talk_to(&target.id) {
                return Err(format!(
                    "{} is restricted by peer rules and cannot delegate to {} (choose 'Let It Talk to Every Bot' in Profile to lift).",
                    caller.name, target.name
                ));
            }
            if !target.accepts_from(&caller) {
                return Err(format!("{} doesn't take work from {} (its Profile → Visibility says who may reach it).", target.name, caller.name));
            }
            let chain = s.delegations.validate_delegation(&caller.id, &target.id, s.config.max_delegation_depth, s.config.max_concurrent_bots)?;
            let need_approval = broker::evaluate_policy(&caller, "Delegation") == PolicyDecision::AskUser;
            (target, caller, chain, need_approval)
        };

        let card_id = lock(&self.state).push_delegation_card(
            &caller_bot.id,
            &target_bot.id,
            &target_bot.name,
            prompt,
            if need_approval { DelegationStatus::PendingApproval } else { DelegationStatus::Running },
        );
        self.render_now();

        if need_approval {
            let (tx, rx) = mpsc::channel::<bool>();
            let input = json!({ "target_id": target_bot.id, "target_name": target_bot.name, "prompt": prompt });
            lock(&self.state).pending_approvals.push(PendingApproval {
                id: next_id("apr"),
                bot_id: caller_bot.id.clone(),
                tool_name: "Delegation".into(),
                summary: broker::summarize_tool("Delegation", &input),
                input,
                suggestions: Value::Null,
                diff_hint: None,
                questions: Vec::new(),
                source: ApprovalSource::Delegation {
                    target_bot_name: target_bot.name.clone(),
                    reply: tx,
                },
                engine_key: caller_bot.id.clone(),
                origin: None,
            });
            self.render_now();

            let approved = rx.recv_timeout(Duration::from_secs(300)).unwrap_or(false);
            if !approved {
                lock(&self.state).update_delegation_card(&caller_bot.id, &card_id, DelegationStatus::Denied, Some("Delegation denied by user.".into()));
                self.render_now();
                return Err("Delegation was denied by the user.".into());
            }
            lock(&self.state).update_delegation_card(&caller_bot.id, &card_id, DelegationStatus::Running, None);
            self.render_now();
        }

        lock(&self.state).delegations.begin_delegation(&target_bot.id, chain);
        let (reply_tx, reply_rx) = mpsc::channel::<Result<String, String>>();
        lock(&self.delegation_waiters).insert(target_bot.id.clone(), reply_tx);

        let author = format!("Assigned by {}", caller_bot.name);
        let is_chief = caller_bot.manages_department(&target_bot.department);
        let eff_auth = crate::runtime::effective_authority(
            target_bot.trust,
            Some(caller_bot.trust),
            crate::runtime::Origin::Person,
            is_chief,
            true,
        );
        let framed_prompt = crate::runtime::format_provenance_envelope(
            &caller_bot.name,
            crate::runtime::AssignmentMode::Work,
            eff_auth,
            prompt,
        );

        let store_ledger = lock(&self.state).store.clone();
        let asg_id = {
            let mut ledger = crate::runtime::load_ledger(&store_ledger);
            let res = ledger.spawn_assignment(
                None,
                Some(&caller_bot.id),
                &target_bot.id,
                &target_bot.thread_id,
                crate::runtime::Origin::Person,
                crate::runtime::AssignmentMode::Work,
                crate::runtime::ReplyMode::Resume,
                eff_auth,
                prompt,
                lock(&self.state).config.max_delegation_depth,
            );
            let id = res.ok().map(|(id, _)| id);
            if let Some(ref aid) = id {
                let _ = ledger.mark_running(aid);
                let _ = crate::runtime::save_ledger(&store_ledger, &ledger);
            }
            id
        };

        if let Err(err) = self.send_prompt(&target_bot.id, &author, &framed_prompt) {
            lock(&self.delegation_waiters).remove(&target_bot.id);
            lock(&self.state).delegations.end_delegation(&target_bot.id);
            lock(&self.state).update_delegation_card(&caller_bot.id, &card_id, DelegationStatus::Failed, Some(err.clone()));
            self.record_team_incident(&target_bot.id, &err);
            self.render_now();
            return Err(err);
        }

        let result = reply_rx
            .recv_timeout(Duration::from_secs(600))
            .unwrap_or_else(|_| Err(format!("Delegation to {} timed out.", target_bot.name)));

        lock(&self.state).delegations.end_delegation(&target_bot.id);
        if let Some(aid) = asg_id {
            let mut ledger = crate::runtime::load_ledger(&store_ledger);
            match &result {
                Ok(txt) => {
                    let _ = ledger.settle_assignment(&aid, crate::runtime::AssignmentStatus::Completed, Some(txt.clone()), None);
                }
                Err(err) => {
                    let _ = ledger.settle_assignment(&aid, crate::runtime::AssignmentStatus::Failed, None, Some(err.clone()));
                }
            }
            let _ = crate::runtime::save_ledger(&store_ledger, &ledger);
        }
        match &result {
            Ok(summary) => {
                let store = lock(&self.state).store.clone();
                let _ = roster::write_note(&store, &target_bot.id, &format!("handoff-{}", now_secs()), summary);
                lock(&self.state).update_delegation_card(&caller_bot.id, &card_id, DelegationStatus::Completed, Some(summary.clone()));
            }
            Err(err) => {
                lock(&self.state).update_delegation_card(&caller_bot.id, &card_id, DelegationStatus::Failed, Some(err.clone()));
                self.record_team_incident(&target_bot.id, err);
            }
        }
        self.render_now();
        result
    }

    fn resolve_editable_target(&self, caller_bot_id: &str, requested: Option<&str>) -> Result<(crate::store::Store, BotConfig), String> {
        let s = lock(&self.state);
        let caller = s.bot(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        let target_id = requested.map(str::trim).filter(|id| !id.is_empty()).unwrap_or(caller_bot_id);
        let target = s
            .bots
            .iter()
            .find(|b| !b.archived && (b.id == target_id || b.name.eq_ignore_ascii_case(target_id)))
            .cloned()
            .ok_or_else(|| format!("Bot '{target_id}' not found."))?;
        if target.id != caller.id {
            if caller.role != roster::BotRole::ChiefOfStaff {
                return Err("Only a Chief of Staff may change a teammate's profile or model.".into());
            }
            if !caller.manages_department(&target.department) {
                return Err(format!(
                    "You do not manage department '{}' (update 'Also in charge of' on your Profile first).",
                    target.department
                ));
            }
        }
        Ok((s.store.clone(), target))
    }

    fn create_bot_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let (store, caller, default_engine, defaults) = {
            let s = lock(&self.state);
            let caller = s.bot(caller_bot_id).cloned().ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
            (s.store.clone(), caller, s.config.default_engine, s.config.new_bot_defaults.clone())
        };
        if caller.role != roster::BotRole::ChiefOfStaff {
            return Err("Only a Chief of Staff may create new bots.".into());
        }
        let name = args["name"].as_str().unwrap_or_default().trim();
        if name.is_empty() {
            return Err("create_bot requires a non-empty `name`.".into());
        }
        let dept = args["department"]
            .as_str()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(caller.department.as_str());
        if !caller.manages_department(dept) {
            return Err(format!("You cannot create bots in '{dept}' because you do not manage that department."));
        }
        let engine = args["engine"].as_str().and_then(RuntimeKind::from_id).unwrap_or(default_engine);
        let mut skill_ids = defaults.skill_ids.clone();
        if let Some(arr) = args["skills"].as_array() {
            for item in arr.iter().filter_map(Value::as_str) {
                let s_id = crate::store::sanitize_slug(item);
                if !skill_ids.contains(&s_id) {
                    skill_ids.push(s_id);
                }
            }
        }
        let raw_inst = args["instructions"].as_str().unwrap_or_default().trim();
        let soul = match (raw_inst.is_empty(), defaults.instructions_prefix.trim().is_empty()) {
            (true, true) => String::new(),
            (false, true) => raw_inst.to_string(),
            (true, false) => defaults.instructions_prefix.clone(),
            (false, false) => format!("{raw_inst}\n\n{}", defaults.instructions_prefix.trim()),
        };
        let mut bot = roster::create_bot(
            &store,
            roster::NewBotInput {
                name: name.to_string(),
                title: args["title"].as_str().unwrap_or("Specialist").trim().to_string(),
                department: dept.to_string(),
                icon: args["icon"].as_str().unwrap_or("person.circle").trim().to_string(),
                role: roster::BotRole::Member,
                engine,
                soul_md: soul.clone(),
                cwd: None,
                skill_ids,
            },
        )?;
        bot.trust = defaults.trust;
        bot.model = args["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| if defaults.model.trim().is_empty() { "default".into() } else { defaults.model.clone() });
        bot.effort = args["effort"]
            .as_str()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| if defaults.effort.trim().is_empty() { "default".into() } else { defaults.effort.clone() });
        roster::save_bot(&store, &bot)?;
        if !defaults.starter_memory.trim().is_empty() {
            let _ = roster::write_memory(&store, &bot.id, &format!("# {} — Memory\n\n{}\n", bot.name, defaults.starter_memory.trim()));
        }

        let line = format!("Created specialist @{} in {}", bot.name, bot.department);
        let cid = crate::store::changes::record_change(
            &store,
            caller_bot_id,
            &line,
            crate::store::changes::ChangeKind::BotCreated {
                created_bot_id: bot.id.clone(),
                created_bot_name: bot.name.clone(),
            },
        )?;
        lock(&self.state).reload_from_disk();
        self.post_change_line(caller_bot_id, &line, &roster::read_soul(&store, &bot.id), &cid);
        Ok(format!("{line} (`{}`). Applied at once with Undo in the chat.", bot.id))
    }

    fn share_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let action = args["action"].as_str().unwrap_or_default();
        let (store, default_engine, all_bots) = {
            let s = lock(&self.state);
            (s.store.clone(), s.config.default_engine, s.bots.clone())
        };
        match action {
            "export_bot" => {
                let target_id = args["bot_id"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(caller_bot_id);
                let bot = all_bots
                    .into_iter()
                    .find(|b| b.id == target_id || b.name.eq_ignore_ascii_case(target_id))
                    .ok_or_else(|| format!("Bot '{target_id}' not found."))?;
                let report = crate::store::playbook::export_template_folder(&store, &bot.name, std::slice::from_ref(&bot))?;
                Ok(format_export_summary(&bot.name, &report))
            }
            "export_department" => {
                let dept = args["department"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| all_bots.iter().find(|b| b.id == caller_bot_id).map(|b| b.department.as_str()))
                    .unwrap_or("General")
                    .to_string();
                let matching: Vec<BotConfig> = all_bots
                    .into_iter()
                    .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(&dept))
                    .collect();
                let report = crate::store::playbook::export_template_folder(&store, &dept, &matching)?;
                Ok(format_export_summary(&dept, &report))
            }
            "import" => {
                let src = args["source"].as_str().unwrap_or_default().trim();
                if src.is_empty() {
                    return Err("share action=import requires `source` (local path or https://github.com/... URL).".into());
                }
                let msg = if src.starts_with("https://") {
                    let raw = crate::store::playbook::fetch_github_playbook(src)?;
                    let pb = crate::store::playbook::parse_team_md(&raw)?;
                    let created = crate::store::playbook::apply_playbook(&store, &pb, default_engine, None)?;
                    if pb.kind == crate::store::playbook::PlaybookKind::Preset {
                        format!("Imported starting-role template '{}' (skills switched off until reviewed).", pb.name)
                    } else {
                        format!("Imported '{}' ({} bot(s); routines paused & external skills switched off).", pb.name, created.len())
                    }
                } else {
                    let p = Path::new(src);
                    if p.is_dir() {
                        let (pb, created, sk) = crate::store::playbook::import_template_folder(&store, p, default_engine)?;
                        format!(
                            "Imported folder '{}' ({} bot(s), {sk} bundled skill(s) switched off, routines paused).",
                            pb.name,
                            created.len()
                        )
                    } else {
                        let raw = std::fs::read_to_string(p).map_err(|e| format!("Cannot read {}: {e}", p.display()))?;
                        let pb = crate::store::playbook::parse_team_md(&raw)?;
                        let created = crate::store::playbook::apply_playbook(&store, &pb, default_engine, None)?;
                        format!("Imported '{}' ({} bot(s); routines paused).", pb.name, created.len())
                    }
                };
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(msg)
            }
            _ => Err("Choose `action`: export_bot, export_department, or import.".into()),
        }
    }

    fn propose_profile_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let (store, mut bot) = self.resolve_editable_target(caller_bot_id, args["for_bot_id"].as_str())?;
        crate::store::profile_versions::note(&store, &bot.id, "Earlier");
        let before_name = bot.name.clone();
        let before_title = bot.title.clone();
        let before_cwd = bot.cwd.clone();
        let before_soul = roster::read_soul(&store, &bot.id);

        let mut changed_parts = Vec::new();
        if let Some(name) = args["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            bot.name = name.to_string();
            changed_parts.push(format!("name → {}", bot.name));
        }
        if let Some(title) = args["title"].as_str().map(str::trim) {
            bot.title = title.to_string();
            changed_parts.push("title".into());
        }
        if let Some(cwd) = args["cwd"].as_str() {
            let trimmed = cwd.trim();
            bot.cwd = (!trimmed.is_empty()).then(|| trimmed.to_string());
            changed_parts.push("working folder".into());
        }
        let after_soul = if let Some(inst) = args["instructions"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            changed_parts.push("instructions".into());
            inst.to_string()
        } else {
            before_soul.clone()
        };
        if changed_parts.is_empty() {
            return Err("Give at least one field to update (`name`, `title`, `cwd`, or `instructions`).".into());
        }

        roster::write_soul(&store, &bot.id, &after_soul)?;
        roster::save_bot(&store, &bot)?;
        let line = if bot.id == caller_bot_id {
            format!("Updated profile ({})", changed_parts.join(", "))
        } else {
            format!("Updated @{}'s profile ({})", bot.name, changed_parts.join(", "))
        };
        let cid = crate::store::changes::record_change(
            &store,
            caller_bot_id,
            &line,
            crate::store::changes::ChangeKind::Profile {
                target_bot_id: bot.id.clone(),
                before_name,
                before_title,
                before_cwd,
                before_soul,
                after_name: bot.name.clone(),
                after_title: bot.title.clone(),
                after_cwd: bot.cwd.clone(),
                after_soul: after_soul.clone(),
            },
        )?;
        let by = lock(&self.state).bot(caller_bot_id).map_or_else(|| caller_bot_id.to_string(), |b| b.name.clone());
        crate::store::profile_versions::note(&store, &bot.id, &by);
        lock(&self.state).reload_from_disk();
        self.post_change_line(caller_bot_id, &line, &after_soul, &cid);
        Ok(format!("{line}. Applied at once with Undo in the chat."))
    }

    /// `app_settings`: find, read, or (when the person asks) change a safe setting, with Undo.
    fn app_settings_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        use crate::harness::app_settings;
        let (store, cfg) = {
            let s = lock(&self.state);
            (s.store.clone(), s.config.clone())
        };
        let key = args["key"].as_str().unwrap_or_default().trim();
        match args["action"].as_str().unwrap_or_default() {
            "find" => Ok(app_settings::find_settings(&cfg, args["query"].as_str().unwrap_or_default()).to_string()),
            "get" => Ok(app_settings::find_settings(&cfg, key).to_string()),
            "set" => {
                let (new_cfg, label, before, after) = app_settings::with_setting(&cfg, key, &args["value"])?;
                if before == after {
                    return Ok(format!("{label} is already {after}."));
                }
                store.save_config(&new_cfg)?;
                lock(&self.state).config = new_cfg;
                let line = format!("Set {label} to {after}");
                let field = app_settings::field_of(key).unwrap_or(key).to_string();
                let cid = crate::store::changes::record_change(
                    &store,
                    caller_bot_id,
                    &line,
                    crate::store::changes::ChangeKind::AppSetting { field, label: label.to_string(), before: before.clone(), after },
                )?;
                self.post_change_line(caller_bot_id, &line, &format!("Was {before}."), &cid);
                self.render_now();
                Ok(format!("{line}. Applied at once with Undo in the chat."))
            }
            other => Err(format!("Unknown app_settings action '{other}'.")),
        }
    }

    fn propose_model_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let (store, mut bot) = self.resolve_editable_target(caller_bot_id, args["for_bot_id"].as_str())?;
        crate::store::profile_versions::note(&store, &bot.id, "Earlier");
        let before_engine = bot.engine;
        let before_model = bot.model.clone();
        let before_effort = bot.effort.clone();

        if let Some(eng) = args["engine"].as_str().and_then(RuntimeKind::from_id) {
            bot.engine = eng;
        }
        if let Some(model) = args["model"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            bot.model = model.to_string();
        }
        if let Some(effort) = args["effort"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            bot.effort = effort.to_string();
        }
        if bot.engine == before_engine && bot.model == before_model && bot.effort == before_effort {
            return Err("Give at least one changed `engine`, `model`, or `effort`.".into());
        }
        bot.session_id = None;
        roster::save_bot(&store, &bot)?;
        let detail = format!("{} · model={} · effort={}", bot.engine.label(), bot.model, bot.effort);
        let line = if bot.id == caller_bot_id {
            format!("Switched default AI to {}", bot_engine_label(&bot))
        } else {
            format!("Switched @{}'s default AI to {}", bot.name, bot_engine_label(&bot))
        };
        let cid = crate::store::changes::record_change(
            &store,
            caller_bot_id,
            &line,
            crate::store::changes::ChangeKind::Model {
                target_bot_id: bot.id.clone(),
                before_engine,
                before_model,
                before_effort,
                after_engine: bot.engine,
                after_model: bot.model.clone(),
                after_effort: bot.effort.clone(),
            },
        )?;
        let by = lock(&self.state).bot(caller_bot_id).map_or_else(|| caller_bot_id.to_string(), |b| b.name.clone());
        crate::store::profile_versions::note(&store, &bot.id, &by);
        lock(&self.state).reload_from_disk();
        self.post_change_line(caller_bot_id, &line, &detail, &cid);
        Ok(format!("{line}. Applied at once with Undo in the chat (takes effect on the next session)."))
    }

    fn skills_list_tool(&self, caller_bot_id: &str) -> Result<String, String> {
        let s = lock(&self.state);
        let bot = s.bot(caller_bot_id);
        let list: Vec<Value> = s
            .skills
            .iter()
            .map(|sk| {
                let assigned = bot.is_some_and(|b| sk.applies_to_bot(&b.department, &b.skill_ids));
                json!({
                    "id": sk.id,
                    "name": sk.name,
                    "slash": format!("/{}", sk.slash_name()),
                    "description": sk.description,
                    "enabled": sk.enabled,
                    "assignedToYou": assigned,
                    "path": sk.path.to_string_lossy(),
                    "warnings": sk.warnings,
                })
            })
            .collect();
        serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
    }

    fn skill_manage_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let (store, enabled_cfg, dept_sharing, bot_dept, before_bot_had_skill) = {
            let s = lock(&self.state);
            let slug_probe = crate::store::sanitize_slug(args["name"].as_str().unwrap_or_default());
            let bot = s.bot(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
            (
                s.store.clone(),
                s.config.skill_authoring,
                s.config.department_skill_sharing,
                bot.department.clone(),
                bot.skill_ids.iter().any(|x| x == &slug_probe),
            )
        };
        if !enabled_cfg {
            return Err("Bots writing their own skills is turned off in Settings.".into());
        }
        let action = args["action"].as_str().unwrap_or_default();
        let raw_name = args["name"].as_str().unwrap_or_default().trim();
        if raw_name.is_empty() {
            return Err("skill_manage requires a non-empty `name`.".into());
        }
        let slug = crate::store::sanitize_slug(raw_name);
        let skill_file = store.skills_library_dir().join(&slug).join("SKILL.md");
        let before_raw = std::fs::read_to_string(&skill_file).ok();
        let before_meta = before_raw.as_ref().map(|_| skills::load_skill_meta(&store, &slug));

        let (line, details, after_raw, after_meta) = match action {
            "create" | "update" => {
                let body = args["body"].as_str().unwrap_or_default().trim();
                if body.is_empty() {
                    return Err("skill_manage create/update requires a non-empty `body`.".into());
                }
                let desc = args["description"].as_str().unwrap_or("Reusable procedure").trim();
                let saved = skills::save_skill(&store, raw_name, desc, body)?;
                let mut meta = before_meta.clone().unwrap_or_default();
                meta.enabled = true;
                if dept_sharing == crate::store::DepartmentSkillSharing::Automatic && !meta.departments.iter().any(|d| d.eq_ignore_ascii_case(&bot_dept)) {
                    meta.departments.push(bot_dept);
                }
                skills::save_skill_meta(&store, &slug, &meta)?;
                if let Some(mut bot) = roster::load_bot(&store, caller_bot_id) {
                    if !bot.skill_ids.iter().any(|x| x == &slug) {
                        bot.skill_ids.push(slug.clone());
                        roster::save_bot(&store, &bot)?;
                    }
                }
                let raw_now = std::fs::read_to_string(&skill_file).ok();
                let verb = if before_raw.is_some() { "Updated" } else { "Saved" };
                let warn_suffix = if saved.warnings.is_empty() { "" } else { " (review advisory warning in Skills)" };
                (
                    format!("{verb} skill `/{slug}`{warn_suffix}"),
                    format!("{}\n\n{}", saved.description, saved.body),
                    raw_now,
                    Some(meta),
                )
            }
            "enable" | "disable" => {
                if before_raw.is_none() {
                    return Err(format!("No skill `{slug}` in library."));
                }
                let mut meta = skills::load_skill_meta(&store, &slug);
                meta.enabled = action == "enable";
                skills::save_skill_meta(&store, &slug, &meta)?;
                let verb = if meta.enabled { "Switched on" } else { "Switched off" };
                (format!("{verb} skill `/{slug}`"), String::new(), before_raw.clone(), Some(meta))
            }
            "delete" => {
                if before_raw.is_none() {
                    return Err(format!("No skill `{slug}` in library."));
                }
                skills::delete_skill(&store, &slug)?;
                if let Some(mut bot) = roster::load_bot(&store, caller_bot_id) {
                    bot.skill_ids.retain(|x| x != &slug);
                    roster::save_bot(&store, &bot)?;
                }
                (format!("Deleted skill `/{slug}`"), String::new(), None, None)
            }
            _ => return Err("Choose `action`: create, update, enable, disable, or delete.".into()),
        };

        let cid = crate::store::changes::record_change(
            &store,
            caller_bot_id,
            &line,
            crate::store::changes::ChangeKind::Skill {
                target_bot_id: caller_bot_id.to_string(),
                skill_id: slug,
                skill_name: raw_name.to_string(),
                before_raw,
                before_meta,
                before_bot_had_skill,
                after_raw,
                after_meta,
            },
        )?;
        lock(&self.state).reload_from_disk();
        self.post_change_line(caller_bot_id, &line, &details, &cid);
        Ok(format!("{line}. Applied at once with Undo in the chat."))
    }

    fn mcp_server_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let action = args["action"].as_str().unwrap_or("list");
        let store = lock(&self.state).store.clone();
        match action {
            "list" => {
                let s = lock(&self.state);
                let bot = s.bot(caller_bot_id);
                let list: Vec<Value> = s
                    .mcp_servers
                    .iter()
                    .map(|m| {
                        let allowed = bot.is_some_and(|b| m.enabled && (b.use_all_mcp_servers || b.mcp_server_ids.contains(&m.id)));
                        json!({
                            "id": m.id,
                            "name": m.name,
                            "enabled": m.enabled,
                            "activeForYou": allowed,
                            "tools": m.last_tool_count,
                            "revision": m.revision,
                        })
                    })
                    .collect();
                serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
            }
            "restart" => {
                let target = args["name"].as_str().map(str::trim).filter(|n| !n.is_empty());
                let mut servers = crate::store::mcp_servers::load_servers(&store);
                let mut restarted = Vec::new();
                for srv in &mut servers {
                    if target.is_none_or(|q| srv.id == q || srv.name.eq_ignore_ascii_case(q)) {
                        if let Ok(cnt) = mcp_external::probe_server(srv) {
                            srv.last_test_ok = Some(true);
                            srv.last_tool_count = cnt;
                            srv.last_error = None;
                            srv.enabled = true;
                        }
                        srv.revision += 1;
                        restarted.push(srv.name.clone());
                    }
                }
                if restarted.is_empty() {
                    return Err("No matching MCP server found.".into());
                }
                crate::store::mcp_servers::save_servers(&store, &servers)?;
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(format!(
                    "Reloaded MCP server(s): {} (saved keys kept; new code takes effect on the next session).",
                    restarted.join(", ")
                ))
            }
            _ => Err("Choose `action`: list or restart.".into()),
        }
    }

    fn list_threads_tool(&self, caller_bot_id: &str) -> Result<String, String> {
        let s = lock(&self.state);
        let bot = s.bot(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        let main_id = threads::main_thread_id(bot);
        let payload = json!({
            "openThreadId": bot.thread_id,
            "mainThreadId": main_id,
            "folders": bot.thread_folders,
            "threads": threads::ordered(bot).into_iter().map(|t| json!({
                "id": t.id,
                "title": t.title,
                "open": t.id == bot.thread_id,
                "main": t.id == main_id,
                "pinned": t.pinned,
                "closed": t.closed,
                "folderId": t.folder_id,
                "modelOverride": t.model_override,
                "updatedAt": t.updated_secs,
            })).collect::<Vec<_>>(),
        });
        serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())
    }

    fn rename_thread_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let title = args["title"].as_str().unwrap_or_default().trim();
        let mut s = lock(&self.state);
        let bot = s.bot_mut(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        let tid = args["thread_id"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&bot.thread_id).to_string();
        threads::rename_thread(bot, &tid, title)?;
        let clone = bot.clone();
        roster::save_bot(&s.store, &clone)?;
        drop(s);
        self.render_now();
        Ok(format!("Renamed thread `{tid}` to “{title}”."))
    }

    fn set_main_thread_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let tid = args["thread_id"].as_str().unwrap_or_default().trim();
        let mut s = lock(&self.state);
        let bot = s.bot_mut(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        threads::set_main_thread(bot, tid)?;
        let clone = bot.clone();
        roster::save_bot(&s.store, &clone)?;
        drop(s);
        self.render_now();
        Ok(format!("Set thread `{tid}` as main thread."))
    }

    fn close_thread_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let closed = args["closed"].as_bool().unwrap_or(true);
        let mut s = lock(&self.state);
        let bot = s.bot_mut(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        let tid = args["thread_id"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&bot.thread_id).to_string();
        threads::set_closed(bot, &tid, closed)?;
        let clone = bot.clone();
        roster::save_bot(&s.store, &clone)?;
        drop(s);
        self.render_now();
        Ok(if closed { format!("Closed thread `{tid}`.") } else { format!("Reopened thread `{tid}`.") })
    }

    /// `browser_*`: drives the bot's own tab in either its isolated Built-in
    /// Browser or the person's Chrome (the state lock is not held while Chrome works).
    fn browser_tool(self: &Arc<Self>, caller_bot_id: &str, lane: &str, tool: &str, args: &Value) -> Result<String, String> {
        let (tab_key, profile, store_root, cwd, preview_open, preview_dir, bot_dir) = {
            let s = lock(&self.state);
            let bot = s.bot(caller_bot_id).ok_or("Bot not found.")?;
            let profile = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).ok_or("This bot has no browser enabled; choose Built-in Browser or a Chrome profile in Profile → Access.")?;
            let open = s.live.get(caller_bot_id).is_some_and(|l| l.browser_preview_open);
            let bdir = s.store.bot_dir(caller_bot_id);
            (browser_tab_key(caller_bot_id, lane, &bot.thread_id), profile, s.store.root().to_path_buf(), s.bot_cwd(caller_bot_id), open, bdir.join("browser-preview"), bdir)
        };
        let res = self.browser.call(caller_bot_id, &tab_key, &profile, &store_root, &cwd, tool, args);
        // Evidence: every step, with what the page looked like after it.
        if tool != "browser_close" {
            let frame = self.browser.capture_preview(&tab_key, &bot_dir.join("evidence").join(".frames")).ok();
            let (url, title) = frame.as_ref().map(|f| (f.url.as_str(), f.title.as_str())).unwrap_or(("", ""));
            crate::browser::evidence::record(&crate::browser::evidence::dir_for(&bot_dir, &tab_key), tool, args, &res, url, title, frame.as_ref().map(|f| f.path.as_path()));
        }
        if res.is_ok() && preview_open && tool != "browser_close" {
            if let Ok(frame) = self.browser.capture_preview(&tab_key, &preview_dir) {
                lock(&self.state).live.entry(caller_bot_id.to_string()).or_default().browser_preview_frame = Some(frame);
                self.request_render();
            }
        }
        res
    }

    /// Captures one fresh live-preview frame for `bot_id`'s open thread tab.
    pub fn refresh_browser_preview(self: &Arc<Self>, bot_id: &str) {
        let (tab_key, preview_dir) = {
            let s = lock(&self.state);
            let Some(bot) = s.bot(bot_id) else { return };
            (browser_tab_key(bot_id, bot_id, &bot.thread_id), s.store.bot_dir(bot_id).join("browser-preview"))
        };
        if let Ok(frame) = self.browser.capture_preview(&tab_key, &preview_dir) {
            lock(&self.state).live.entry(bot_id.to_string()).or_default().browser_preview_frame = Some(frame);
            self.request_render();
        }
    }

    /// The built-in browser setting `bot_id` uses for its window (its own
    /// unless it's on a shared one), the store root and its chat's tab key.
    fn builtin_browser_of(&self, bot_id: &str) -> Option<(String, PathBuf, String)> {
        let s = lock(&self.state);
        let bot = s.bot(bot_id)?;
        let profile = bot
            .chrome_profile
            .clone()
            .filter(|p| crate::browser::is_builtin_profile(p))
            .unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
        Some((profile, s.store.root().to_path_buf(), browser_tab_key(bot_id, bot_id, &bot.thread_id)))
    }

    /// Pops `bot_id`'s browser out into its own window on the same page,
    /// closing the panel, and watches the window to bring it back when it
    /// closes.
    pub fn pop_out_browser(self: &Arc<Self>, bot_id: &str) {
        let Some((profile, store_root, tab_key)) = self.builtin_browser_of(bot_id) else { return };
        let h = Arc::clone(self);
        let bid = bot_id.to_string();
        std::thread::spawn(move || {
            if lock(&h.state).live.get(&bid).is_some_and(|l| l.browser_popped_out) {
                // Already out: the window is there (Chrome raises it on open).
                let (pool_key, _) = crate::browser::builtin_profile_key_and_dir(&store_root, &bid, &profile);
                h.browser.raise_window(&pool_key);
                return;
            }
            match h.browser.pop_out(&store_root, &bid, &tab_key, &profile) {
                Ok(()) => {
                    let mut s = lock(&h.state);
                    let live = s.live.entry(bid.clone()).or_default();
                    live.browser_back_to_panel = live.browser_preview_open;
                    live.browser_preview_open = false;
                    live.browser_fullscreen = false;
                    live.browser_popped_out = true;
                    drop(s);
                    h.watch_browser_window(&bid, &store_root, &tab_key, &profile);
                }
                Err(e) => lock(&h.state).status_toast = Some((e, true)),
            }
            h.request_render();
        });
    }

    /// Brings `bot_id`'s popped-out browser back into the panel: closing the
    /// window is enough, the watcher does the rest.
    pub fn pop_in_browser(self: &Arc<Self>, bot_id: &str) {
        let Some((profile, store_root, _)) = self.builtin_browser_of(bot_id) else { return };
        {
            let mut s = lock(&self.state);
            let live = s.live.entry(bot_id.to_string()).or_default();
            if !live.browser_popped_out {
                return;
            }
            live.browser_back_to_panel = true;
        }
        let (pool_key, _) = crate::browser::builtin_profile_key_and_dir(&store_root, bot_id, &profile);
        let h = Arc::clone(self);
        std::thread::spawn(move || h.browser.stop_builtin(&pool_key));
    }

    /// Polls the popped-out window each second, remembering its page; once
    /// it's closed (or quit), reopens that page in the hidden browser and,
    /// if wanted, the panel.
    fn watch_browser_window(self: &Arc<Self>, bot_id: &str, store_root: &Path, tab_key: &str, profile: &str) {
        let (h, bid, root, key, prof) = (Arc::clone(self), bot_id.to_string(), store_root.to_path_buf(), tab_key.to_string(), profile.to_string());
        let (pool_key, _) = crate::browser::builtin_profile_key_and_dir(store_root, bot_id, profile);
        std::thread::spawn(move || {
            let mut last_url = String::new();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if !lock(&h.state).live.get(&bid).is_some_and(|l| l.browser_popped_out) {
                    return; // closed for good elsewhere ("Close" on the profile page)
                }
                match h.browser.window_page(&pool_key) {
                    Some(url) => {
                        if !url.is_empty() {
                            last_url = url;
                        }
                    }
                    None => break,
                }
            }
            let back_to_panel = {
                let mut s = lock(&h.state);
                let live = s.live.entry(bid.clone()).or_default();
                live.browser_popped_out = false;
                live.browser_back_to_panel
            };
            let restored = h.browser.pop_in(&root, &bid, &key, &prof, Some(&last_url));
            {
                let mut s = lock(&h.state);
                if back_to_panel {
                    s.live.entry(bid.clone()).or_default().browser_preview_open = true;
                }
                s.status_toast = Some(match restored {
                    Ok(()) if back_to_panel => ("Browser is back in the panel.".into(), false),
                    Ok(()) => ("Browser window closed — the bot keeps browsing in the background.".into(), false),
                    Err(e) => (e, true),
                });
            }
            if back_to_panel {
                h.start_browser_preview_ticker(&bid);
            }
            h.request_render();
        });
    }

    /// Starts a lightweight 2-second frame ticker while `browser_preview_open`
    /// is true for `bot_id`. Exits automatically as soon as the panel is closed.
    pub fn start_browser_preview_ticker(self: &Arc<Self>, bot_id: &str) {
        let h = Arc::clone(self);
        let bid = bot_id.to_string();
        std::thread::spawn(move || {
            h.refresh_browser_preview(&bid);
            loop {
                // Faster while the person drives the page by hand.
                let held = h.browser.is_control_held(&bid);
                std::thread::sleep(if held { Duration::from_millis(500) } else { Duration::from_secs(2) });
                let still_open = {
                    let s = lock(&h.state);
                    s.live.get(&bid).is_some_and(|l| l.browser_preview_open)
                };
                if !still_open {
                    break;
                }
                h.refresh_browser_preview(&bid);
            }
        });
    }

    /// Closes the Chrome tab a conversation used, off the caller's thread.
    pub(crate) fn close_browser_tab(self: &Arc<Self>, tab_key: &str) {
        let h = Arc::clone(self);
        let key = tab_key.to_string();
        std::thread::spawn(move || h.browser.close(&key));
    }

    fn chat_folders_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let action = args["action"].as_str().unwrap_or("list");
        let mut s = lock(&self.state);
        let bot = s.bot_mut(caller_bot_id).ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        let msg = match action {
            "list" => return serde_json::to_string_pretty(&bot.thread_folders).map_err(|e| e.to_string()),
            "create" => {
                let name = args["name"].as_str().unwrap_or_default();
                let id = threads::create_folder(bot, name)?;
                format!("Created thread folder `{id}` (“{}”).", name.trim())
            }
            "rename" => {
                let fid = args["folder_id"].as_str().unwrap_or_default();
                let name = args["name"].as_str().unwrap_or_default();
                threads::rename_folder(bot, fid, name)?;
                format!("Renamed folder `{fid}` to “{}”.", name.trim())
            }
            "delete" => {
                let fid = args["folder_id"].as_str().unwrap_or_default();
                threads::delete_folder(bot, fid);
                format!("Removed folder `{fid}` (threads kept ungrouped).")
            }
            "move_thread" => {
                let tid = args["thread_id"].as_str().filter(|t| !t.trim().is_empty()).unwrap_or(&bot.thread_id).to_string();
                let fid = args["folder_id"].as_str();
                threads::move_to_folder(bot, &tid, fid)?;
                format!("Moved thread `{tid}`.")
            }
            _ => return Err("Choose `action`: list, create, rename, delete, or move_thread.".into()),
        };
        let clone = bot.clone();
        roster::save_bot(&s.store, &clone)?;
        drop(s);
        self.render_now();
        Ok(msg)
    }

    fn session_search_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let query = args["query"].as_str().unwrap_or_default();
        let limit = args["limit"].as_u64().unwrap_or(15).clamp(1, 50) as usize;
        let scope_arg = args["scope"].as_str().unwrap_or("threads");
        let s = lock(&self.state);
        let scope = if scope_arg == "all" {
            crate::store::search::SearchScope::AllBots
        } else {
            crate::store::search::SearchScope::BotThreads(caller_bot_id)
        };
        let hits = crate::store::search::search_messages(&s.store, &s.bots, query, scope, limit);
        let out: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                json!({
                    "botId": h.bot_id,
                    "botName": h.bot_name,
                    "threadId": h.thread_id,
                    "threadTitle": h.thread_title,
                    "author": h.author,
                    "snippet": h.snippet,
                    "timestamp": h.timestamp_secs,
                })
            })
            .collect();
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    /// Switches `bot_id` onto its configured fallback AI when a chat turn fails
    /// due to quota or HTTP 429 rate limits.
    fn maybe_switch_to_fallback_ai(&self, bot_id: &str, err_msg: &str) {
        if !agent_runtime::failover::is_quota_or_rate_limit_error(err_msg) {
            return;
        }
        let mut s = lock(&self.state);
        let Some(fb_engine) = s.bot(bot_id).and_then(|b| b.failover.fallback_engine) else {
            return;
        };
        let fb_model = s.bot(bot_id).and_then(|b| b.failover.fallback_model.clone());
        let mut label = String::new();
        s.update_bot(bot_id, |b| {
            b.engine = fb_engine;
            if let Some(m) = fb_model.filter(|m| !m.trim().is_empty()) {
                b.model = m;
            }
            b.session_id = None;
            label = bot_engine_label(b);
        });
        s.push_notice(
            bot_id,
            format!("Quota / rate limit reached — switched default AI to fallback ({label}) for the next turn."),
            false,
        );
        drop(s);
        lock(&self.engines).remove(bot_id);
    }

    /// A session the engine can't find any more (its files were cleaned up, or
    /// it belongs to another account): let it go, so the next message starts a
    /// new one that gets the conversation so far (`context_rebuild`).
    fn drop_stale_session(&self, key: &str, why: &str) {
        if !is_stale_session_error(why) || key.contains(':') {
            return;
        }
        let mut s = lock(&self.state);
        s.update_bot(key, |b| {
            b.session_id = None;
            if let Some(t) = b.threads.iter_mut().find(|t| t.id == b.thread_id) {
                t.session_id = None;
            }
        });
        s.push_notice(key, "Its earlier session couldn't be found. The next message starts a new one with this conversation so far.", false);
        drop(s);
        lock(&self.engines).remove(key);
    }

    /// Reschedules a rate-limited automation run after the quota reset window.
    fn reschedule_run_on_quota_limit(&self, run_key: &str, err_msg: &str) {
        if !agent_runtime::failover::is_quota_or_rate_limit_error(err_msg) {
            return;
        }
        let (store, lane, default_mins) = {
            let s = lock(&self.state);
            let Some(lane) = s.run_lanes.get(run_key).cloned() else { return };
            let mins = s.bot(&lane.bot_id).map_or(30, |b| b.failover.retry_after_reset_mins);
            (s.store.clone(), lane, mins)
        };
        let delay = agent_runtime::failover::parse_reset_delay_secs(err_msg, u64::from(default_mins) * 60);
        let mut list = routines::load_routines(&store, &lane.bot_id);
        if let Some(r) = list.iter_mut().find(|r| r.id == lane.routine_id) {
            r.next_run_secs = Some(now_secs() + delay);
            r.last_status = Some(format!("Rate limited — retrying in {} min", (delay / 60).max(1)));
            let _ = routines::save_routines(&store, &lane.bot_id, &list);
        }
    }

    /// Runs a concurrent background thread turn (`thr:<bot_id>:<tid>`) on `bot_id`
    /// without disturbing its foreground thread, enforcing `MAX_LIVE_THREADS_PER_BOT = 3`
    /// and surfacing working-folder contention warnings.
    pub fn run_parallel_thread(
        self: &Arc<Self>,
        bot_id: &str,
        author: &str,
        prompt: &str,
        engine_override: Option<RuntimeKind>,
        model_override: Option<String>,
    ) -> Result<(String, String), String> {
        self.run_parallel_thread_with(bot_id, author, prompt, engine_override, model_override, false)
    }

    /// [`Self::run_parallel_thread`]; a `hidden` thread is in no list and is
    /// deleted, with its folder, once its reply is in.
    pub fn run_parallel_thread_with(
        self: &Arc<Self>,
        bot_id: &str,
        author: &str,
        prompt: &str,
        engine_override: Option<RuntimeKind>,
        model_override: Option<String>,
        hidden: bool,
    ) -> Result<(String, String), String> {
        let (key, tid) = {
            let mut s = lock(&self.state);
            if let Some(why) = s.paused_reason(bot_id) {
                return Err(why);
            }
            if s.live_thread_count(bot_id) >= crate::state::MAX_LIVE_THREADS_PER_BOT {
                return Err(format!(
                    "Concurrent thread limit ({} live threads per bot) reached on '{bot_id}'.",
                    crate::state::MAX_LIVE_THREADS_PER_BOT
                ));
            }
            let now = now_secs();
            let tid = next_id("pt");
            // Its own folder unless the bot works in a chosen one: parts of a
            // burst running at once don't write over each other's files.
            let bot_cwd = s.bot(bot_id).and_then(|b| threads::new_thread_cwd(&s.store, b, &tid, None));
            let eff_cwd = bot_cwd.clone().or_else(|| Some(s.bot_cwd(bot_id)));
            let key = crate::state::thread_lane_key(bot_id, &tid);
            let contention = s.detect_cwd_contention(eff_cwd.as_deref(), &key);

            let t_meta = threads::ThreadMeta {
                id: tid.clone(),
                title: crate::state::preview_line(prompt),
                created_secs: now,
                updated_secs: now,
                session_id: None,
                cwd: bot_cwd.clone(),
                preview: crate::state::preview_line(prompt),
                pinned: false,
                folder_id: None,
                closed: false,
                model_override: model_override.clone(),
                trust_override: None,
                pending_context: Vec::new(),
                hidden,
                title_custom: false,
                title_ai_generated: false,
                snoozed_until_secs: None,
            };
            s.update_bot(bot_id, |b| b.threads.push(t_meta));
            s.thread_lanes.insert(
                key.clone(),
                crate::state::ThreadLane {
                    bot_id: bot_id.to_string(),
                    thread_id: tid.clone(),
                    engine_override,
                    model_override,
                    cwd: bot_cwd,
                },
            );
            let entry = crate::store::transcript::TranscriptEntry::user(next_id("u"), author, prompt);
            let path = s.lane_path(&key);
            let _ = crate::store::transcript::append_to(&path, &entry);
            s.live.insert(
                key.clone(),
                crate::state::BotLive {
                    transcript: vec![entry],
                    busy: true,
                    activity_label: "Thinking…".into(),
                    ..crate::state::BotLive::default()
                },
            );
            if let Some(warn) = contention {
                s.push_notice(&key, warn, false);
            }
            (key, tid)
        };

        let (reply_tx, reply_rx) = mpsc::channel::<Result<String, String>>();
        lock(&self.delegation_waiters).insert(key.clone(), reply_tx);

        if let Err(err) = self.start_engine(&key, bot_id, None) {
            lock(&self.delegation_waiters).remove(&key);
            let mut s = lock(&self.state);
            s.thread_lanes.remove(&key);
            if let Some(l) = s.live.get_mut(&key) {
                l.busy = false;
            }
            return Err(err);
        }

        let op = Op::prompt(prompt, &[]);
        let send_res = lock(&self.engines).get(&key).map(|e| e.send(&op).map_err(|e| e.to_string())).unwrap_or_else(|| Err("Thread engine missing.".into()));
        if let Err(err) = send_res {
            lock(&self.delegation_waiters).remove(&key);
            lock(&self.engines).remove(&key);
            lock(&self.state).thread_lanes.remove(&key);
            return Err(err);
        }

        let res = reply_rx
            .recv_timeout(Duration::from_secs(600))
            .unwrap_or_else(|_| Err("Parallel thread timed out.".into()));
        lock(&self.engines).remove(&key);
        {
            let mut s = lock(&self.state);
            s.thread_lanes.remove(&key);
            if hidden {
                s.live.remove(&key);
                let store = s.store.clone();
                s.update_bot(bot_id, |b| {
                    let _ = threads::delete_thread(&store, b, &tid);
                });
            }
        }
        res.map(|txt| (tid, txt))
    }

    fn record_team_incident(&self, failed_bot_id: &str, reason: &str) {
        let mut s = lock(&self.state);
        let Some(bot) = s.bot(failed_bot_id).cloned() else { return };
        let chief_id = s
            .bots
            .iter()
            .find(|c| !c.archived && c.id != bot.id && c.manages_department(&bot.department))
            .map(|c| c.id.clone());
        let store = s.store.clone();
        let mut ledger = crate::runtime::load_ledger(&store);
        ledger.incidents.push(crate::runtime::TeamIncident {
            id: next_id("inc"),
            bot_id: bot.id.clone(),
            bot_name: bot.name.clone(),
            department: bot.department.clone(),
            reason: reason.to_string(),
            created_secs: now_secs(),
            reported_to_chief_id: chief_id.clone(),
        });
        let _ = crate::runtime::save_ledger(&store, &ledger);
        if let Some(cid) = chief_id {
            s.push_notice(&cid, format!("Team incident on @{}: {reason}", bot.name), true);
        }
    }

    fn coordinate_bots_tool(self: &Arc<Self>, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let tasks = args["tasks"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or("coordinate_bots requires a non-empty `tasks` array.")?;
        let pairs: Vec<(String, String)> = tasks
            .iter()
            .filter_map(|t| {
                let b = t["target_bot_id"].as_str()?.trim().to_string();
                let p = t["prompt"].as_str()?.trim().to_string();
                (!b.is_empty() && !p.is_empty()).then_some((b, p))
            })
            .collect();
        if pairs.is_empty() {
            return Err("Each task needs `target_bot_id` and `prompt`.".into());
        }

        let results: Vec<(String, Result<String, String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = pairs
                .iter()
                .map(|(target, prompt)| {
                    let h = Arc::clone(self);
                    scope.spawn(move || (target.clone(), h.execute_delegation(caller_bot_id, target, prompt)))
                })
                .collect();
            handles.into_iter().filter_map(|jh| jh.join().ok()).collect()
        });

        let out: Vec<Value> = results
            .into_iter()
            .map(|(target, res)| match res {
                Ok(summary) => json!({ "bot": target, "ok": true, "result": summary }),
                Err(err) => json!({ "bot": target, "ok": false, "error": err }),
            })
            .collect();
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    fn burst_tool(self: &Arc<Self>, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let target_id = args["target_bot_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(caller_bot_id)
            .to_string();
        let parts: Vec<String> = args["parts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .collect();
        if parts.is_empty() {
            return Err("burst requires a non-empty `parts` array.".into());
        }

        let mut merged = Vec::with_capacity(parts.len());
        for chunk in parts.chunks(crate::state::MAX_LIVE_THREADS_PER_BOT) {
            let batch: Vec<Result<(String, String), String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|part| {
                        let h = Arc::clone(self);
                        let tid = target_id.as_str();
                        scope.spawn(move || h.run_parallel_thread(tid, "Burst", part, None, None))
                    })
                    .collect();
                handles.into_iter().filter_map(|jh| jh.join().ok()).collect()
            });
            for item in batch {
                match item {
                    Ok((thread_id, text)) => merged.push(json!({ "threadId": thread_id, "ok": true, "result": text })),
                    Err(err) => merged.push(json!({ "ok": false, "error": err })),
                }
            }
        }
        serde_json::to_string_pretty(&merged).map_err(|e| e.to_string())
    }

    fn list_models_tool(&self) -> Result<String, String> {
        let s = lock(&self.state);
        let engines: Vec<Value> = s
            .engine_status
            .iter()
            .map(|(k, ready, detail)| json!({ "engine": k.id(), "label": k.label(), "ready": ready, "detail": detail }))
            .collect();
        let api_providers: Vec<Value> = agent_runtime::openai_compat::API_PROVIDERS
            .iter()
            .map(|p| json!({ "provider": p.id, "label": p.label, "defaultModel": p.default_model, "local": !p.needs_key }))
            .collect();
        serde_json::to_string_pretty(&json!({ "engines": engines, "apiProviders": api_providers })).map_err(|e| e.to_string())
    }

    fn start_thread_tool(self: &Arc<Self>, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let prompt = args["prompt"].as_str().unwrap_or_default().trim();
        if prompt.is_empty() {
            return Err("start_thread requires a non-empty `prompt`.".into());
        }
        let target_id = args["bot_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(caller_bot_id).to_string();
        let req_engine = args["engine"].as_str().and_then(RuntimeKind::from_id);
        let req_model = args["model"].as_str().map(str::trim).filter(|s| !s.is_empty());

        let (eng_override, mod_override) = if req_engine.is_some() || req_model.is_some() {
            let s = lock(&self.state);
            let bot = s.bot(&target_id).ok_or_else(|| format!("Bot '{target_id}' not found."))?;
            let candidate_eng = req_engine.unwrap_or(bot.engine);
            let engine_ready = s
                .engine_status
                .iter()
                .find(|(k, _, _)| *k == candidate_eng)
                .is_none_or(|(_, ready, _)| *ready);
            let (validated_eng, validated_mod) = crate::runtime::validate_second_opinion_model(
                bot.engine,
                &bot.model,
                req_engine,
                req_model.unwrap_or_default(),
                engine_ready,
            )?;
            (Some(validated_eng), Some(validated_mod))
        } else {
            (None, None)
        };

        let report_back = args["report_back"].as_bool().unwrap_or(true);
        if report_back {
            let (tid, reply) = self.run_parallel_thread(&target_id, "Second Opinion", prompt, eng_override, mod_override)?;
            Ok(format!("Thread `{tid}` finished:\n\n{reply}"))
        } else {
            let h = Arc::clone(self);
            let p = prompt.to_string();
            std::thread::spawn(move || {
                let _ = h.run_parallel_thread(&target_id, "Async Thread", &p, eng_override, mod_override);
            });
            Ok("Started background thread.".into())
        }
    }

    fn propose_team_setup_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let dept = args["department"].as_str().unwrap_or_default().trim();
        if dept.is_empty() {
            return Err("propose_team_setup requires `department`.".into());
        }
        let mut s = lock(&self.state);
        let caller = s.bot(caller_bot_id).cloned().ok_or_else(|| format!("Bot '{caller_bot_id}' not found."))?;
        if !caller.manages_department(dept) {
            return Err(format!("Only a Chief managing '{dept}' may update its team setup."));
        }
        let store = s.store.clone();
        if let Some(inst) = args["shared_instructions"].as_str() {
            let mut r = roster::load_roster(&store);
            if inst.trim().is_empty() {
                r.department_instructions.remove(dept);
            } else {
                r.department_instructions.insert(dept.to_string(), inst.trim().to_string());
            }
            roster::save_roster(&store, &r)?;
        }
        if let Some(move_id) = args["move_bot_id"].as_str().map(str::trim).filter(|x| !x.is_empty()) {
            roster::can_move_bot_to_department(&s.bots, move_id, dept)?;
            s.update_bot(move_id, |b| b.department = dept.to_string());
        }
        Ok(format!("Updated team setup for '{dept}'."))
    }

    fn request_handoff_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let kind = crate::runtime::HandOffKind::from_id(args["kind"].as_str().unwrap_or("human-check"));
        let summary = args["summary"].as_str().unwrap_or_default().trim();
        if summary.is_empty() {
            return Err("request_handoff requires `summary`.".into());
        }
        let mut s = lock(&self.state);
        let store = s.store.clone();
        let mut ledger = crate::runtime::load_ledger(&store);
        let card = crate::runtime::HandOffCard {
            id: next_id("ho"),
            bot_id: caller_bot_id.to_string(),
            kind,
            summary: summary.to_string(),
            resolved: false,
        };
        ledger.handoffs.push(card);
        crate::runtime::save_ledger(&store, &ledger)?;
        s.push_notice(caller_bot_id, format!("[{}] {summary}", kind.label()), false);
        drop(s);
        self.render_now();
        Ok(format!("Posted '{}' hand-off card to chat.", kind.label()))
    }

    fn wait_until_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let at_str = args["at"].as_str().unwrap_or_default().trim();
        let reason = args["reason"].as_str().unwrap_or("Scheduled wait").trim();
        let dt = chrono::DateTime::parse_from_rfc3339(at_str).map_err(|_| "Give `at` as RFC 3339 (e.g. 2026-12-01T21:00:00+07:00).")?;
        let wake_at = dt.timestamp().max(0) as u64;
        let s = lock(&self.state);
        let tid = s.bot(caller_bot_id).map_or_else(|| "main".into(), |b| b.thread_id.clone());
        let mut ledger = crate::runtime::load_ledger(&s.store);
        let w = ledger.add_wait(caller_bot_id, &tid, wake_at, reason);
        crate::runtime::save_ledger(&s.store, &ledger)?;
        Ok(format!("Scheduled wait `{}` until {at_str}.", w.id))
    }

    fn check_back_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let mins = args["minutes"].as_u64().unwrap_or(10).clamp(1, 1440);
        let reason = args["reason"].as_str().unwrap_or("Check back").trim();
        let wake_at = now_secs() + mins * 60;
        let s = lock(&self.state);
        let tid = s.bot(caller_bot_id).map_or_else(|| "main".into(), |b| b.thread_id.clone());
        let mut ledger = crate::runtime::load_ledger(&s.store);
        let w = ledger.add_wait(caller_bot_id, &tid, wake_at, reason);
        crate::runtime::save_ledger(&s.store, &ledger)?;
        Ok(format!("Scheduled check-back `{}` in {mins} minute(s).", w.id))
    }

    fn list_waits_tool(&self, caller_bot_id: &str) -> Result<String, String> {
        let store = lock(&self.state).store.clone();
        let ledger = crate::runtime::load_ledger(&store);
        let list: Vec<_> = ledger.waits.into_iter().filter(|w| w.bot_id == caller_bot_id && !w.fired).collect();
        serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
    }

    fn cancel_wait_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let wid = args["wait_id"].as_str().unwrap_or_default().trim();
        let store = lock(&self.state).store.clone();
        let mut ledger = crate::runtime::load_ledger(&store);
        if !ledger.cancel_wait(caller_bot_id, wid) {
            return Err(format!("No active wait `{wid}` found."));
        }
        crate::runtime::save_ledger(&store, &ledger)?;
        Ok(format!("Cancelled wait `{wid}`."))
    }

    fn create_options_card_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let prompt = args["prompt"].as_str().unwrap_or_default().trim();
        let options: Vec<String> = args["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .collect();
        if prompt.is_empty() || options.is_empty() {
            return Err("create_options_card requires non-empty `prompt` and `options`.".into());
        }
        lock(&self.state).push_interactive_card(
            caller_bot_id,
            prompt,
            crate::store::transcript::InteractiveCard::Options {
                prompt: prompt.to_string(),
                options,
                chosen: None,
            },
        );
        self.render_now();
        Ok("Posted interactive options card.".into())
    }

    fn show_widget_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let title = args["title"].as_str().unwrap_or("Summary").trim();
        let fields: Vec<(String, String)> = args["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let l = v["label"].as_str()?.trim().to_string();
                let val = v["value"].as_str()?.trim().to_string();
                (!l.is_empty()).then_some((l, val))
            })
            .collect();
        if fields.is_empty() {
            return Err("show_widget requires at least one `{ label, value }` field.".into());
        }
        lock(&self.state).push_interactive_card(
            caller_bot_id,
            title,
            crate::store::transcript::InteractiveCard::Widget {
                title: title.to_string(),
                fields,
            },
        );
        self.render_now();
        Ok("Rendered widget card.".into())
    }

    fn show_html_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let title = args["title"].as_str().unwrap_or("Preview").trim();
        let html = args["html"].as_str().unwrap_or_default().trim();
        if html.is_empty() {
            return Err("show_html requires non-empty `html`.".into());
        }
        // Strip `<script>` tags so sandboxed previews never execute scripts.
        let sanitized = sanitize_sandbox_html(html);
        lock(&self.state).push_interactive_card(
            caller_bot_id,
            title,
            crate::store::transcript::InteractiveCard::Html {
                title: title.to_string(),
                body: sanitized,
            },
        );
        self.render_now();
        Ok("Rendered sandboxed HTML preview card.".into())
    }

    fn view_data_table_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        use crate::store::data_sql;
        let title = args["title"].as_str().unwrap_or("Data Table").trim();
        let sql = args["sql"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let file = args["file_path"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(|fp| {
            let p = std::path::Path::new(fp);
            if p.is_absolute() { p.to_path_buf() } else { std::path::Path::new(&lock(&self.state).bot_cwd(caller_bot_id)).join(p) }
        });
        let (raw, query) = match (args["csv"].as_str().filter(|s| !s.trim().is_empty()), &file) {
            (_, Some(db)) if data_sql::is_database(&db.to_string_lossy()) => {
                let q = sql.unwrap_or(data_sql::LIST_TABLES);
                (data_sql::query_database(db, q)?, Some(q.to_string()))
            }
            (Some(csv), _) => (csv.to_string(), None),
            (None, Some(fp)) => (std::fs::read_to_string(fp).map_err(|e| format!("Cannot read `{}`: {e}", fp.display()))?, None),
            (None, None) => return Err("view_data_table requires `csv` or `file_path`.".into()),
        };
        let (raw, query) = match (query, sql) {
            (None, Some(q)) => (data_sql::query_text(&raw, q)?, Some(q.to_string())),
            (q, _) => (raw, q),
        };
        let filter = args["filter"].as_str();
        let (headers, rows) = crate::store::transcript::parse_delimited_table(&raw, filter);
        if headers.is_empty() {
            return Err("Could not parse any headers from CSV/TSV.".into());
        }
        let count = rows.len();
        lock(&self.state).push_interactive_card(
            caller_bot_id,
            title,
            crate::store::transcript::InteractiveCard::DataTable {
                title: title.to_string(),
                headers,
                rows,
                csv_raw: raw,
                query,
            },
        );
        self.render_now();
        Ok(format!("Rendered data table '{title}' ({count} row(s))."))
    }
}

fn sanitize_sandbox_html(raw: &str) -> String {
    let mut out = raw.to_string();
    while let Some(start) = out.to_ascii_lowercase().find("<script") {
        if let Some(end_rel) = out[start..].to_ascii_lowercase().find("</script>") {
            out.replace_range(start..start + end_rel + "</script>".len(), "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

/// An engine's models, as `(--model value, name)`.
pub type ModelList = Vec<(String, String)>;

/// The models Claude Code and Antigravity offer, from the CLIs themselves,
/// and what Claude Code's "default" resolves to. Slow (Claude Code answers
/// `initialize` in a second or two, 15 s at most): run it off the UI thread.
/// An engine that isn't installed or doesn't answer is left out.
pub fn probe_engine_models() -> (Vec<(RuntimeKind, ModelList)>, Option<String>) {
    let mut out = Vec::new();
    let mut claude_default = None;
    if let Ok(install) = rt_claude::locate_with_custom(None) {
        let (_, models) = rt_claude::offered(&install, None);
        claude_default = models.iter().find(|m| m.value == "default").map(|m| m.resolved.clone()).filter(|r| !r.is_empty());
        let list: ModelList = models.into_iter().filter(|m| m.value != "default").map(|m| (m.value, m.label)).collect();
        if !list.is_empty() {
            out.push((RuntimeKind::Claude, list));
        }
    }
    if let Ok(install) = antigravity::agy::locate(None) {
        let list: ModelList =
            antigravity::agy::list_model_choices(&install).into_iter().map(|m| (m.id, m.label)).collect();
        if !list.is_empty() {
            out.push((RuntimeKind::Antigravity, list));
        }
    }
    (out, claude_default)
}

/// Fast, non-blocking local availability check across all 7 BYOA runtime families.
pub fn probe_engine_availability() -> Vec<(RuntimeKind, bool, String)> {
    let claude_loc = rt_claude::locate_with_custom(None);
    let claude_ok = claude_loc.is_ok();
    let claude_ver = claude_loc
        .ok()
        .and_then(|i| agent_runtime::failover::probe_cli_version(&i.binary))
        .unwrap_or_else(|| "`claude` found".into());
    let codex_loc = rt_codex::locate(None);
    let codex_ok = codex_loc.is_ok();
    let grok_ok = agent_backends::grok::locate(None, None).is_ok();
    let agy_ok = antigravity::agy::locate(None).is_ok();
    let ready_acp: Vec<&str> = agent_runtime::acp::ACP_PRESETS
        .iter()
        .filter(|p| agent_runtime::acp::locate_preset_binary(p.id, None).is_some())
        .map(|p| p.label)
        .collect();
    let acp_detail = if ready_acp.is_empty() {
        "Install OpenCode, Gemini CLI, Cursor, Copilot, Kimi, Qwen, or configure customAcp".into()
    } else {
        format!("Ready: {}", ready_acp.join(", "))
    };
    let ready_api: Vec<&str> = agent_runtime::openai_compat::API_PROVIDERS
        .iter()
        .filter(|p| !p.needs_key || keychain::get(p.keychain_account).is_some() || keychain::get(&format!("kbot-api:{}", p.id)).is_some())
        .map(|p| p.label)
        .collect();

    vec![
        (
            RuntimeKind::Claude,
            claude_ok,
            if claude_ok { format!("Ready ({claude_ver})") } else { "Install Claude Code CLI or set path in Settings".into() },
        ),
        (
            RuntimeKind::Codex,
            codex_ok,
            if codex_ok { "Ready (`codex` found)".into() } else { "Install `@openai/codex` or set path in Settings".into() },
        ),
        (
            RuntimeKind::Grok,
            grok_ok,
            if grok_ok { "Ready (`grok` found)".into() } else { "Install Grok Build CLI or set path in Settings".into() },
        ),
        (
            RuntimeKind::Antigravity,
            agy_ok,
            if agy_ok { "Ready (`agy` found)".into() } else { "Install Antigravity (`agy`) CLI".into() },
        ),
        (RuntimeKind::Acp, !ready_acp.is_empty(), acp_detail),
        (RuntimeKind::Api, true, format!("Ready ({})", ready_api.join(", "))),
        (RuntimeKind::Custom, true, "Point to any local binary or wrapper script".into()),
    ]
}

/// Ensures every engine binary option is clean for UI display.
pub fn bot_custom_protocol_options() -> &'static [(&'static str, &'static str)] {
    &[("plain-text", "Plain Text (stdin -> stdout)"), ("stream-json", "Stream JSON (Claude format)")]
}

pub fn parse_custom_protocol(id: &str) -> CustomProtocol {
    if id == "stream-json" { CustomProtocol::StreamJson } else { CustomProtocol::PlainText }
}

pub fn bot_engine_label(bot: &BotConfig) -> String {
    let base = match bot.engine {
        RuntimeKind::Acp => bot
            .acp_preset
            .as_deref()
            .and_then(agent_runtime::acp::find_preset)
            .map_or("ACP CLI", |p| p.label),
        RuntimeKind::Api => bot
            .api_provider
            .as_deref()
            .and_then(agent_runtime::openai_compat::find_api_provider)
            .map_or("API / Local", |p| p.label),
        other => other.label(),
    };
    if bot.model.is_empty() || bot.model == "default" {
        base.to_string()
    } else {
        format!("{base} · {}", bot.model)
    }
}

/// What the bot is told about the page the person has open.
fn open_page_note(entry_id: &str, title: &str) -> String {
    let title: String = title.replace(['"', '\n'], " ").chars().take(80).collect();
    format!(
        "[Context: while typing this, the person was looking at your page \"{title}\" (card {entry_id}) next to the chat. \
         Words like \"this\" or \"the page\" probably refer to it; to edit it, send the updated page with show_html.]"
    )
}

/// An engine saying the session it was asked to resume doesn't exist.
fn is_stale_session_error(why: &str) -> bool {
    let w = why.to_ascii_lowercase();
    ["no conversation found", "session not found", "no such session", "unknown session", "conversation not found"].iter().any(|p| w.contains(p))
}

/// How long a turn's AI may stay silent before the first-reply rescue
/// speaks: `KORUPSI_BOT_FIRST_REPLY_SECS` (0 turns it off), else 20 s.
fn first_reply_wait() -> Option<Duration> {
    // Tests drive the rescue through AppState; a timer would race their transcripts.
    if cfg!(test) {
        return None;
    }
    let secs = std::env::var("KORUPSI_BOT_FIRST_REPLY_SECS").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(20);
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// The system's voices as `(name, "name · language")`, asked once
/// (`say -v ?` on macOS, `espeak --voices` elsewhere).
pub fn system_voices() -> &'static [(String, String)] {
    static VOICES: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    VOICES.get_or_init(|| if cfg!(test) { Vec::new() } else { parse_voices(&list_voices()) })
}

fn list_voices() -> String {
    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("say").args(["-v", "?"]).output();
    #[cfg(not(target_os = "macos"))]
    let out = std::process::Command::new("espeak").arg("--voices").output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// `say -v ?` lines ("Bad News            en_US    # Hello…") or `espeak --voices`
/// rows ("Pty Language Age/Gender VoiceName File Other").
fn parse_voices(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let line = line.split('#').next().unwrap_or("").trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with("Pty") {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        // espeak: priority, language, age/gender, name, file…
        if words.len() >= 4 && words[0].chars().all(|c| c.is_ascii_digit()) {
            out.push((words[3].to_string(), format!("{} · {}", words[3], words[1])));
            continue;
        }
        // say: the name may hold spaces; the language is the last word.
        if let Some((lang, name_words)) = words.split_last() {
            if lang.contains('_') || lang.contains('-') {
                let name = name_words.join(" ");
                if !name.is_empty() {
                    out.push((name.clone(), format!("{name} · {lang}")));
                }
            }
        }
    }
    out
}

pub fn format_export_summary(label: &str, report: &crate::store::playbook::ExportReport) -> String {
    let mut extras = Vec::new();
    if report.redacted_count > 0 {
        extras.push(format!("{} secret/path item(s) scrubbed", report.redacted_count));
    }
    if !report.omitted_items.is_empty() {
        extras.push(format!("omitted: {}", report.omitted_items.join(", ")));
    }
    let suffix = if extras.is_empty() { String::new() } else { format!(" ({})", extras.join("; ")) };
    format!("Exported '{label}' to {}{suffix}", report.folder_path.display())
}

impl Harness {
    /// The tools an API-provider bot calls itself (it has no CLI to bring
    /// its own): `agent_runtime::host_tools` in `cwd`, and the Korupsi Bot tools
    /// a CLI bot reaches through the MCP bridge, as compact and switched
    /// off the same way. Each is asked under the name a CLI engine would
    /// use (`Bash`, `Write`, `mcp__korupsi_bot__…`), so the broker treats both alike.
    fn api_tools(self: &Arc<Self>, bot: &BotConfig, lane: &str, cwd: PathBuf) -> agent_runtime::openai_compat::ApiTools {
        use agent_runtime::host_tools;
        let disabled = mcp_bridge::bot_disabled_groups(bot);
        let bot_tools = mcp_bridge::filtered_tool_definitions(true, &disabled);
        let mut specs = host_tools::specs();
        specs.extend(bot_tools.as_array().into_iter().flatten().map(|t| serde_json::json!({ "name": t["name"], "description": t["description"], "parameters": t["inputSchema"] })));
        let (weak, bot_id, lane, bot_dir) = (Arc::downgrade(self), bot.id.clone(), lane.to_string(), lock(&self.state).store.bot_dir(&bot.id));
        let call_cwd = cwd.clone();
        agent_runtime::openai_compat::ApiTools {
            specs,
            call: Arc::new(move |tool, args, cancelled| {
                let out = if host_tools::is_host_tool(tool) {
                    host_tools::call(tool, args, &call_cwd, cancelled)?
                } else {
                    let harness = weak.upgrade().ok_or("Korupsi Bot harness is shutting down.")?;
                    let out = harness.handle_mcp_tool(&bot_id, &lane, tool, args.clone())?;
                    if tool == "tool_result_read" {
                        return Ok(out);
                    }
                    out
                };
                // A long result reaches the model cut, as through the bridge.
                Ok(tool_results::cap(&bot_dir, &lane, tool, out))
            }),
            permission: Arc::new(move |tool, args| {
                if host_tools::is_host_tool(tool) {
                    host_tools::permission(tool, args, &cwd)
                } else {
                    Some((format!("mcp__korupsi_bot__{tool}"), args.clone()))
                }
            }),
        }
    }
}

/// Each conversation gets its own Chrome tab: a thread keeps one whether it
/// runs in the chat or in the background; an automation run has its own.
fn browser_tab_key(bot_id: &str, lane: &str, open_thread: &str) -> String {
    if lane.is_empty() || lane == bot_id {
        format!("chat:{bot_id}:{open_thread}")
    } else if let Some(tid) = lane.strip_prefix(&format!("thr:{bot_id}:")) {
        format!("chat:{bot_id}:{tid}")
    } else {
        lane.to_string()
    }
}

/// Converts Markdown chat text into clean prose suitable for speech synthesis.
pub fn markdown_to_speech(raw: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            if !in_fence {
                out.push_str(" Code block omitted. ");
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches(['#', '>', '-', '*', '+'])
            .trim()
            .replace(['`', '*', '_'], "");
        // Strip Markdown links `[label](url)` -> `label`.
        let mut s = cleaned.as_str();
        while let Some(open) = s.find('[') {
            out.push_str(&s[..open]);
            let rest = &s[open + 1..];
            if let Some(mid) = rest.find("](") {
                let label = &rest[..mid];
                let after = &rest[mid + 2..];
                if let Some(close) = after.find(')') {
                    out.push_str(label);
                    s = &after[close + 1..];
                    continue;
                }
            }
            out.push('[');
            s = rest;
        }
        out.push_str(s);
        out.push(' ');
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thread keeps one tab whether it runs open or in the background; an
    /// automation run gets its own; a call with no lane uses the open thread's.
    #[test]
    fn stale_sessions_are_recognised() {
        assert!(is_stale_session_error("No conversation found with session ID: 1b2c"));
        assert!(is_stale_session_error("Error: session not found"));
        assert!(!is_stale_session_error("Rate limit reached"));
    }

    #[test]
    fn system_voice_lists_are_read() {
        let say = "Albert              en_US    # Hello! My name is Albert.\nBad News            en_US    # Hello!\nDamayanti           id_ID    # Halo!\n";
        let v = parse_voices(say);
        assert_eq!(v[1], ("Bad News".to_string(), "Bad News · en_US".to_string()));
        assert_eq!(v[2].0, "Damayanti");
        let espeak = "Pty Language       Age/Gender VoiceName          File                 Other Languages\n 5  id              --/M      Indonesian         sit/id\n";
        assert_eq!(parse_voices(espeak), vec![("Indonesian".to_string(), "Indonesian · id".to_string())]);
    }

    #[test]
    fn each_conversation_gets_its_own_browser_tab() {
        assert_eq!(browser_tab_key("ab", "ab", "t1"), "chat:ab:t1");
        assert_eq!(browser_tab_key("ab", "", "t1"), "chat:ab:t1");
        assert_eq!(browser_tab_key("ab", "thr:ab:t2", "t1"), "chat:ab:t2");
        assert_eq!(browser_tab_key("ab", "run:r-1", "t1"), "run:r-1");
        assert_ne!(browser_tab_key("ab", "thr:ab:t2", "t1"), browser_tab_key("ab", "ab", "t1"));
    }

    #[test]
    fn markdown_to_speech_strips_code_blocks_and_links() {
        let md = "# Summary\n\nCheck [the docs](https://example.com) and **run** `cargo test`:\n```rust\nfn main() {}\n```\nDone!";
        let spoken = markdown_to_speech(md);
        assert_eq!(spoken, "Summary Check the docs and run cargo test: Code block omitted. Done!");
    }

    #[test]
    fn each_conversation_has_its_own_chrome_tab() {
        // The chat and a thread running in the background share that thread's tab.
        assert_eq!(browser_tab_key("ab", "ab", "t1"), "chat:ab:t1");
        assert_eq!(browser_tab_key("ab", "", "t1"), "chat:ab:t1");
        assert_eq!(browser_tab_key("ab", "thr:ab:t1", "t2"), "chat:ab:t1");
        // Another thread, and an automation run, get their own.
        assert_eq!(browser_tab_key("ab", "ab", "t2"), "chat:ab:t2");
        assert_eq!(browser_tab_key("ab", "run:r-9", "t1"), "run:r-9");
    }
    use crate::store::roster::{BotRole, CustomCliConfig, NewBotInput, TrustPolicy};
    use crate::store::Store;

    #[test]
    fn chief_of_staff_delegates_to_custom_cli_bot_end_to_end() {
        let dir = std::env::temp_dir().join(format!("kbot-harness-e2e-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let (bin, args) = if cfg!(windows) {
            ("cmd".to_string(), vec!["/C".into(), "more".into()])
        } else {
            ("/bin/cat".to_string(), Vec::new())
        };

        let mut worker = roster::create_bot(
            &store,
            NewBotInput {
                name: "Echo Specialist".into(),
                title: "Test worker".into(),
                department: "QA".into(),
                icon: "wrench".into(),
                role: BotRole::Member,
                engine: RuntimeKind::Custom,
                soul_md: "# Echo".into(),
                cwd: None,
                skill_ids: Vec::new(),
            },
        )
        .unwrap();
        worker.custom_cli = Some(CustomCliConfig { binary: bin, args, protocol: CustomProtocol::PlainText });
        roster::save_bot(&store, &worker).unwrap();

        let mut cos = roster::load_bot(&store, "chief-of-staff").unwrap();
        cos.trust = TrustPolicy::Autonomous;
        roster::save_bot(&store, &cos).unwrap();

        let state = AppState::new(store);
        let harness = Harness::new(state);
        lock(&harness.state).delegations.mark_busy("chief-of-staff");

        let reply = harness.execute_delegation("chief-of-staff", &worker.id, "Summarize release checklist").unwrap();
        assert!(reply.contains("Summarize release checklist"), "got: {reply}");

        // Verify visible handoff card landed in Chief of Staff's transcript and completed cleanly.
        let s = lock(&harness.state);
        let cos_cards: Vec<_> = s.live["chief-of-staff"]
            .transcript
            .iter()
            .filter(|e| e.kind == crate::store::transcript::EntryKind::Delegation)
            .collect();
        assert_eq!(cos_cards.len(), 1);
        assert_eq!(cos_cards[0].delegation_status, Some(DelegationStatus::Completed));

        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn burst_runs_three_parallel_threads_on_single_bot() {
        let dir = std::env::temp_dir().join(format!("kbot-burst-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let (bin, args) = if cfg!(windows) {
            ("cmd".to_string(), vec!["/C".into(), "more".into()])
        } else {
            ("/bin/cat".to_string(), Vec::new())
        };
        let mut worker = roster::create_bot(
            &store,
            NewBotInput {
                name: "Parallel Worker".into(),
                title: "Worker".into(),
                department: "QA".into(),
                icon: "cpu".into(),
                role: BotRole::Member,
                engine: RuntimeKind::Custom,
                soul_md: "# Worker".into(),
                cwd: None,
                skill_ids: Vec::new(),
            },
        )
        .unwrap();
        worker.custom_cli = Some(CustomCliConfig { binary: bin, args, protocol: CustomProtocol::PlainText });
        worker.trust = TrustPolicy::Autonomous;
        roster::save_bot(&store, &worker).unwrap();

        let harness = Harness::new(AppState::new(store));
        let out = harness
            .burst_tool(&worker.id, &json!({ "parts": ["Part Alpha", "Part Beta", "Part Gamma"] }))
            .unwrap();
        assert!(out.contains("Part Alpha") && out.contains("Part Beta") && out.contains("Part Gamma"), "out: {out}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
