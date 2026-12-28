//! What runs behind the Automations page, started once
//! with the panel: the webhook receiver (E3/E4) and its coalesce flush,
//! the durable workflow pump (E5) and the worktree cleanup sweep (D3).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime::durable::{self, RunRecord, RunStatus};
use agent_runtime::webhooks::{WebhookReply, WebhookRequest, WebhookServer};
use agent_runtime::workflow::WorkflowStepExecutor;

use crate::claude::Install;
use crate::render::Renderer;
use crate::settings::ClaudeSettings;
use crate::state::{Change, ItemKind};
use crate::tabs::Tabs;
use crate::webhook_triggers::{self as hooks, Coalescer, Delivery, Target, Verdict};
use crate::{lock, scheduler};

/// Serializes read-modify-write of `webhooks.json` (receiver thread, flush
/// thread and the page's actions).
pub static HOOKS_FILE: Mutex<()> = Mutex::new(());
static COALESCER: Mutex<Option<Coalescer>> = Mutex::new(None);
static SERVER: Mutex<Option<WebhookServer>> = Mutex::new(None);
static SERVER_STATE: Mutex<Option<Result<u16, String>>> = Mutex::new(None);
/// Durable runs at work in this process, with their stop flags.
static RUNNING: Mutex<Option<HashMap<String, Arc<AtomicBool>>>> = Mutex::new(None);

/// How often the cleanup sweep runs when automatic.
const SWEEP_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Finished durable runs kept on disk.
const KEEP_RUNS: usize = 100;

pub fn server_state() -> Option<Result<u16, String>> {
    lock(&SERVER_STATE).clone()
}

pub fn is_running(id: &str) -> bool {
    lock(&RUNNING).as_ref().is_some_and(|m| m.contains_key(id))
}

/// Stops durable run `id` if it is at work here; false if it isn't.
pub fn stop_run(id: &str) -> bool {
    match lock(&RUNNING).as_ref().and_then(|m| m.get(id)) {
        Some(flag) => {
            flag.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

fn settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("workflows").join("settings.json")
}

pub fn max_concurrent(data_dir: &Path) -> usize {
    std::fs::read_to_string(settings_path(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["maxConcurrent"].as_u64())
        .map_or(2, |n| n.clamp(1, 8) as usize)
}

pub fn set_max_concurrent(data_dir: &Path, n: usize) {
    let path = settings_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, serde_json::json!({ "maxConcurrent": n.clamp(1, 8) }).to_string());
}

/// Every tab showing the Automations page reads it again from disk.
pub fn refresh_pages(tabs: &Tabs, renderer: &Renderer) {
    let mut any = false;
    for conv in tabs.all() {
        let mut s = lock(&conv.state);
        if s.automation.open {
            if let Some(dir) = s.data_dir.clone() {
                let dir = PathBuf::from(dir);
                s.automation.runs = durable::Store::new(&dir).list();
                s.automation.hooks = hooks::Store::load(&dir);
                s.automation.server = server_state();
                any = true;
            }
        }
    }
    if any {
        renderer.mark(Change::Full);
    }
}

/// How a durable run's step is carried out: an API connection when Makelar
/// has one (any engine, as `/workflow`), else Claude Code in print mode.
pub fn step_executor(data_dir: &Path, cwd: &Path, sandbox: agent_runtime::sandbox::SandboxPolicy, install: Option<Install>) -> Result<WorkflowStepExecutor, String> {
    let makelar_data = crate::engine::makelar::data_dir(data_dir);
    let ws = cwd.to_string_lossy().into_owned();
    let settings = agent_backends::settings::Settings::load(Some(&makelar_data), Some(ws.as_str()));
    let cwd = cwd.to_path_buf();
    match crate::engine::runtime::api_endpoint(&settings) {
        Ok(endpoint) => {
            let cross = crate::engine::runtime::build_cross_engine_executor(endpoint, Some(sandbox));
            let exec: WorkflowStepExecutor = Arc::new(move |prompt, engine, model, read_only, cancel| {
                cross(
                    &agent_runtime::subagent::SubagentSpec {
                        role: "Workflow Step".into(),
                        prompt: prompt.to_string(),
                        engine: engine.map(str::to_string),
                        model: model.map(str::to_string),
                        workspace_mode: agent_runtime::subagent::WorkspaceMode::Inherit,
                        read_only,
                        wait: true,
                    },
                    &cwd,
                    cancel,
                    Arc::new(|_| {}),
                )
            });
            Ok(exec)
        }
        Err(api_error) => {
            let install = install.ok_or(format!("{api_error} (or install Claude Code)"))?;
            let exec: WorkflowStepExecutor = Arc::new(move |prompt, _engine, model, read_only, cancel| {
                let tools: &[&str] = if read_only { &["--tools", "Read,Grep,Glob"] } else { &["--permission-mode", "acceptEdits"] };
                crate::textgen::claude_run(&install, &cwd, model.unwrap_or("default"), prompt, Duration::from_secs(30 * 60), tools, Some(cancel))
            });
            Ok(exec)
        }
    }
}

#[derive(Clone)]
struct Ctx {
    data_dir: PathBuf,
    tabs: Tabs,
    install: Arc<Mutex<Option<Install>>>,
    settings: Arc<Mutex<ClaudeSettings>>,
    renderer: Renderer,
}

/// Starts the receiver and the background loops (once).
pub fn start(data_dir: &str, tabs: &Tabs, install: &Arc<Mutex<Option<Install>>>, settings: &Arc<Mutex<ClaudeSettings>>, renderer: &Renderer) {
    if lock(&SERVER_STATE).is_some() {
        return;
    }
    *lock(&COALESCER) = Some(Coalescer::default());
    *lock(&RUNNING) = Some(HashMap::new());
    let ctx = Ctx { data_dir: PathBuf::from(data_dir), tabs: tabs.clone(), install: install.clone(), settings: settings.clone(), renderer: renderer.clone() };
    // Runs cut off by a quit go on from their last step.
    durable::Store::new(&ctx.data_dir).recover();

    let receive_dir = ctx.data_dir.clone();
    let receive_ctx = ctx.clone();
    let started = WebhookServer::start_with_requests(
        hooks::port(),
        Arc::new(move |req: &WebhookRequest| {
            let reply = receive(&receive_dir, req);
            refresh_pages(&receive_ctx.tabs, &receive_ctx.renderer);
            reply
        }),
    );
    *lock(&SERVER_STATE) = Some(match started {
        Ok(server) => {
            let port = server.port;
            *lock(&SERVER) = Some(server);
            Ok(port)
        }
        Err(e) => Err(e),
    });

    let flush_ctx = ctx.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        flush(&flush_ctx);
    });
    std::thread::spawn(move || {
        let mut last_sweep = std::time::Instant::now();
        loop {
            // Battery saver: webhooks and workflows are looked at once a minute.
            std::thread::sleep(Duration::from_secs(crate::diagnostics::ActivityProfile::current().poll_secs(5)));
            pump(&ctx);
            if last_sweep.elapsed() >= SWEEP_EVERY {
                last_sweep = std::time::Instant::now();
                sweep(&ctx);
            }
        }
    });
}

fn delivery_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("dl_{nanos:x}")
}

/// One delivery: checked, logged and (if accepted) queued for its run.
fn receive(data_dir: &Path, req: &WebhookRequest) -> WebhookReply {
    let _file = lock(&HOOKS_FILE);
    let mut store = hooks::Store::load(data_dir);
    let Some(hook) = store.hook(&req.hook_id).cloned() else { return WebhookReply::not_found() };
    let secret = hook.github_hmac.then(|| korupsi_vault::Vault::open(data_dir, hooks::VAULT_SCOPE).get(&hooks::hmac_secret_name(&hook.id)).ok().flatten()).flatten();
    let verdict = hooks::evaluate(&store, req, secret.as_deref());
    let id = delivery_id();
    let now = durable::now_secs();
    let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
    let mut d = Delivery { id: id.clone(), hook_id: hook.id.clone(), at: now, event: hooks::event_of(req, &body), bytes: req.body.len(), ..Delivery::default() };
    match &verdict {
        Verdict::Reject(why) => {
            d.status = "unauthorized".into();
            d.detail = (*why).into();
        }
        Verdict::Ignore(why) => {
            d.status = "ignored".into();
            d.detail = why.clone();
        }
        Verdict::Duplicate(key) => {
            d.status = "duplicate".into();
            d.dedupe = key.clone();
        }
        Verdict::Accept { text, dedupe, .. } => {
            d.status = if hook.coalesce_secs > 0 { "coalesced".into() } else { "accepted".into() };
            d.dedupe = dedupe.clone();
            if let Some(c) = lock(&COALESCER).as_mut() {
                c.push(&hook.id, &id, text.clone(), now);
            }
        }
    }
    store.record(d);
    let _ = store.save(data_dir);
    hooks::reply(&verdict, &id)
}

/// Starts the runs whose coalesce window is over.
fn flush(ctx: &Ctx) {
    let waiting = lock(&COALESCER).as_ref().map_or(0, Coalescer::waiting);
    if waiting == 0 {
        return;
    }
    let _file = lock(&HOOKS_FILE);
    let mut store = hooks::Store::load(&ctx.data_dir);
    let now = durable::now_secs();
    let batches = lock(&COALESCER).as_mut().map(|c| c.due(now, |id| store.hook(id).map_or(0, |h| h.coalesce_secs))).unwrap_or_default();
    if batches.is_empty() {
        return;
    }
    for batch in batches {
        let Some(hook) = store.hook(&batch.hook_id).cloned() else { continue };
        let text = hooks::wrap_untrusted(&hook.name, &batch.text);
        let result = match &hook.target {
            Target::Prompt(_) => start_task(ctx, &hook, text),
            Target::Workflow { name, .. } => start_run(&ctx.data_dir, name, &text, &format!("webhook:{}", hook.id), &hook.workspace),
        };
        match result {
            Ok(detail) => store.mark(&batch.deliveries, "dispatched", &detail),
            Err(e) => store.mark(&batch.deliveries, "failed", &e),
        }
    }
    let _ = store.save(&ctx.data_dir);
    drop(_file);
    refresh_pages(&ctx.tabs, &ctx.renderer);
}

/// A webhook's task: a new background tab, as a scheduled task's.
fn start_task(ctx: &Ctx, hook: &hooks::Hook, prompt: String) -> Result<String, String> {
    let sc = scheduler::Schedule {
        id: format!("hook-{}", hook.id),
        name: hook.name.clone(),
        cron: String::new(),
        timezone: String::new(),
        workspace: hook.workspace.clone(),
        engine: hook.engine.clone(),
        prompt,
        auto_worktree: hook.auto_worktree,
        max_budget_usd: 0.0,
        enabled: true,
        last_run_at: 0,
        last_status: String::new(),
        history: Vec::new(),
        destination: scheduler::DEST_NEW.into(),
        delivery: scheduler::DELIVERY_QUEUE.into(),
        gate_script: String::new(),
        thread_id: String::new(),
        model: String::new(),
    };
    let base = lock(&ctx.tabs.active().state).for_new_tab();
    crate::dispatch_scheduled_task(&sc, base, &ctx.tabs, &ctx.install, &ctx.settings, &ctx.renderer, false)?;
    korupsi_plugin_sdk::send_notify(&format!("Webhook: {}", hook.name), "Started a task in a new tab.", "normal", None, false);
    Ok("started a task".into())
}

/// Queues a durable run of workflow `name` (found in `workspace`).
pub fn start_run(data_dir: &Path, name: &str, input: &str, trigger: &str, workspace: &str) -> Result<String, String> {
    let ws = (!workspace.is_empty()).then(|| Path::new(workspace));
    let spec = agent_runtime::workflow::discover_workflows(ws).into_iter().find(|w| w.name.eq_ignore_ascii_case(name)).ok_or_else(|| format!("No workflow “{name}”."))?;
    let run = RunRecord::new(spec, input, trigger, workspace);
    durable::Store::new(data_dir).save(&run)?;
    Ok(format!("queued run {}", run.id))
}

/// Starts the durable runs the pool has room for.
fn pump(ctx: &Ctx) {
    // While the app runs, its runs are its own (the daemon waits).
    if !durable::try_lease(&ctx.data_dir, "app") {
        return;
    }
    let store = durable::Store::new(&ctx.data_dir);
    let runs = store.list();
    let ready = durable::runnable(&runs, max_concurrent(&ctx.data_dir), durable::now_secs());
    for id in ready {
        if is_running(&id) {
            continue;
        }
        let Some(mut run) = store.load(&id) else { continue };
        let flag = Arc::new(AtomicBool::new(false));
        if let Some(m) = lock(&RUNNING).as_mut() {
            m.insert(id.clone(), flag.clone());
        }
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let store = durable::Store::new(&ctx.data_dir);
            let cwd = if run.cwd.is_empty() { lock(&ctx.tabs.active().state).workspace.clone().unwrap_or_default() } else { run.cwd.clone() };
            let sandbox = lock(&ctx.tabs.active().state).sandbox_policy.clone();
            let install = lock(&ctx.install).clone();
            match step_executor(&ctx.data_dir, Path::new(&cwd), sandbox, install) {
                Ok(exec) => {
                    let (tabs, renderer) = (ctx.tabs.clone(), ctx.renderer.clone());
                    durable::advance(&mut run, &exec, &flag, &mut |r| {
                        let _ = store.save(r);
                        refresh_pages(&tabs, &renderer);
                    });
                }
                Err(e) => {
                    run.status = RunStatus::Failed;
                    run.error = Some(e);
                    let _ = store.save(&run);
                }
            }
            if let Some(m) = lock(&RUNNING).as_mut() {
                m.remove(&run.id);
            }
            let note = match run.status {
                RunStatus::NeedsYou => Some(format!("{} needs you: {}", run.spec.name, run.ask.as_ref().map(|a| a.title.as_str()).unwrap_or("a question"))),
                RunStatus::Done => Some(format!("{} finished.", run.spec.name)),
                RunStatus::Failed => Some(format!("{} failed: {}", run.spec.name, run.error.as_deref().unwrap_or("unknown error"))),
                _ => None,
            };
            if let Some(note) = note {
                korupsi_plugin_sdk::send_notify("Workflow", &note, if run.status == RunStatus::NeedsYou { "high" } else { "normal" }, None, run.status == RunStatus::NeedsYou);
            }
            store.prune(KEEP_RUNS);
            refresh_pages(&ctx.tabs, &ctx.renderer);
        });
    }
}

/// With automatic cleanup on, removes the active workspace's done
/// worktrees that hold no work.
fn sweep(ctx: &Ctx) {
    let rules = crate::worktree_cleanup::load(&ctx.data_dir);
    if !rules.auto {
        return;
    }
    let (ws, bases, fallback) = {
        let conv = ctx.tabs.active();
        let s = lock(&conv.state);
        (s.workspace.clone(), s.meta.bases.clone(), s.git_branch.clone())
    };
    let Some(ws) = ws else { return };
    let open: Vec<String> = ctx.tabs.all().iter().filter_map(|c| lock(&c.state).worktree_dir()).collect();
    let config = crate::settings::worktree_config(Some(ws.as_str()));
    let report = crate::worktree_cleanup::assess(Path::new(&ws), &config, &rules, &bases, fallback.as_deref(), &open, durable::now_secs());
    let removed: Vec<String> = crate::worktree_cleanup::delete(Path::new(&ws), &report).into_iter().filter_map(Result::ok).collect();
    if !removed.is_empty() {
        let conv = ctx.tabs.active();
        lock(&conv.state).push(ItemKind::Notice { text: format!("Worktree cleanup: {}", removed.join(" ")), is_error: false });
        ctx.renderer.mark(Change::Full);
    }
}

/// The ids of running durable runs (for the page).
pub fn running_ids() -> HashSet<String> {
    lock(&RUNNING).as_ref().map(|m| m.keys().cloned().collect()).unwrap_or_default()
}
