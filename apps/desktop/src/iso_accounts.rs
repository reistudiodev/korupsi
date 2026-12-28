//! An isolated window's own engines and accounts (Settings → This Isolated
//! Window): which engines its container has, and their isolation sign-ins,
//! apart from this Mac's. A sign-in runs inside the container, on a
//! terminal of its own that nobody sees: Korupsi opens the page it prints
//! in the browser, sends the code pasted back, and saves what it leaves
//! (a token, or its sign-in files) in the Keychain for every later
//! container.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use editor_core::terminal::{self, TerminalId};
use korupsi_isolation::accounts::{self, Account, SignIn};
use korupsi_isolation::{ContainerId, ContainerTarget};

use crate::settings::{IsoEngineInfo, IsoInfo, IsoSignIn};
use crate::AppWindow;

/// The engines the Launch dialog offers, in its order.
pub const CHOICES: [&str; 4] = ["claude", "antigravity", "codex", "gemini"];

/// How long a sign-in may wait for the browser.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(600);

crate::window::window_local! {
    static VIEW: RefCell<IsoInfo> = RefCell::new(IsoInfo::default());
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

/// A sign-in under way.
struct Run {
    engine: String,
    term: TerminalId,
    target: ContainerTarget,
    url: String,
    opened: bool,
    /// agy's "Select login method" answered.
    picked: bool,
    wants_code: bool,
    screen: String,
    started: Instant,
    /// The sign-in files before it ran (a sign-in is done when they change).
    before: Arc<Mutex<Option<Vec<String>>>>,
    /// What it left behind, once found (looked for off the UI thread).
    found: Arc<Mutex<Option<String>>>,
    looking: Arc<Mutex<bool>>,
    _timer: slint::Timer,
}

/// Engines prepared automatically on container launch: every engine that
/// already has an isolation account (plus Claude Code as the default if none
/// is signed in yet). Any other engine can be added or signed in anytime from
/// Settings → Engine / Account & Plan.
pub fn launch_engines() -> Vec<String> {
    let mut engines: Vec<String> = CHOICES
        .iter()
        .filter(|id| accounts::account(id) != Account::None)
        .map(|id| (*id).to_owned())
        .collect();
    if engines.is_empty() {
        engines.push("claude".into());
    }
    engines
}

/// This window's container, as the engines in it see it.
fn target() -> Option<ContainerTarget> {
    let (id, workdir) = crate::workspace_fs::active_container()?;
    let runtime = korupsi_isolation::detect_best_runtime().ok()?;
    Some(ContainerTarget { runtime, id: ContainerId(id), workdir, host_root: None })
}

/// What the isolated window's Settings pages show; `None` in a plain window.
pub fn info() -> Option<IsoInfo> {
    if !crate::workspace_fs::is_active() {
        return None;
    }
    let mut info = VIEW.with(|v| v.borrow().clone());
    info.signing_in = RUN.with(|r| {
        r.borrow().as_ref().map(|run| IsoSignIn { engine: run.engine.clone(), url: run.url.clone(), wants_code: run.wants_code, screen: run.screen.clone() })
    });
    Some(info)
}

fn update(app: &AppWindow, change: impl FnOnce(&mut IsoInfo)) {
    VIEW.with(|v| change(&mut v.borrow_mut()));
    crate::refresh_settings(app);
}

/// Looks again at the container's engines and the accounts, off the UI
/// thread.
pub fn reload(app: &AppWindow) {
    if !crate::workspace_fs::is_active() {
        return;
    }
    update(app, |v| v.reading = true);
    let (Some((id, workdir)), weak, window) = (crate::workspace_fs::active_container(), app.as_weak(), crate::window::current()) else { return };
    std::thread::spawn(move || {
        let target = korupsi_isolation::detect_best_runtime().ok().map(|runtime| ContainerTarget { runtime, id: ContainerId(id), workdir, host_root: None });
        let engines: Vec<IsoEngineInfo> = CHOICES
            .iter()
            .filter_map(|id| accounts::iso_engine(id))
            .map(|e| {
                let version = target.as_ref().filter(|t| t.has(e.program)).map(|_| "ready".to_owned());
                let account = match accounts::account(e.id) {
                    Account::None => "none",
                    Account::Subscription => "subscription",
                    Account::ApiKey => "api-key",
                };
                IsoEngineInfo {
                    id: e.id.into(),
                    label: e.label.into(),
                    version,
                    adding: false,
                    account: account.into(),
                    masked: accounts::masked_key(e.id).unwrap_or_default(),
                    subscription: e.sign_in.is_some(),
                }
            })
            .collect();
        let _ = weak.upgrade_in_event_loop(move |app| {
            let _w = crate::window::enter(window);
            update(&app, |v| {
                let adding: Vec<String> = v.engines.iter().filter(|e| e.adding).map(|e| e.id.clone()).collect();
                v.engines = engines;
                for e in v.engines.iter_mut() {
                    e.adding = e.version.is_none() && adding.contains(&e.id);
                }
                v.reading = false;
            });
        });
    });
}

/// A button on the isolated window's pages: `what` for engine `id`,
/// `draft` reading what's typed in the page's fields.
pub fn act(app: &AppWindow, what: &str, id: &str, draft: &dyn Fn(&str) -> String) -> Vec<String> {
    match what {
        "add" => add(app, id),
        "signin" => sign_in(app, id),
        "open" => {
            if let Some(url) = RUN.with(|r| r.borrow().as_ref().map(|run| run.url.clone())).filter(|u| !u.is_empty()) {
                korupsi_plugin_sdk::sys::open_url(&url);
            }
        }
        "code" => {
            let code = draft("iso.code").trim().to_owned();
            if !code.is_empty() {
                let term = RUN.with(|r| r.borrow().as_ref().map(|run| run.term));
                if let Some(term) = term {
                    // Ink TUIs (Claude Code `setup-token`) treat a single long
                    // chunk ending in `\r` as a paste and swallow the Enter key.
                    // Send the code first, then Enter in a separate write.
                    terminal::write(term, code.as_bytes());
                    slint::Timer::single_shot(Duration::from_millis(200), move || {
                        terminal::write(term, b"\r");
                    });
                }
                return vec!["iso.code".into()];
            }
        }
        "cancel" => {
            forget();
            crate::refresh_settings(app);
        }
        "key" => {
            let key = draft(&format!("iso.key.{id}"));
            match accounts::save_api_key(id, &key) {
                Ok(()) => {
                    update(app, |v| v.problem = None);
                    reload(app);
                    return vec![format!("iso.key.{id}")];
                }
                Err(e) => update(app, |v| v.problem = Some((id.to_owned(), e))),
            }
        }
        "signout" => {
            accounts::sign_out(id);
            reload(app);
        }
        "usage" => usage(app),
        _ => {}
    }
    Vec::new()
}

/// Puts engine `id` into this container, off the UI thread.
fn add(app: &AppWindow, id: &str) {
    let id = id.to_owned();
    update(app, |v| {
        if let Some(e) = v.engines.iter_mut().find(|e| e.id == id) {
            e.adding = true;
        }
    });
    if let Some(e) = accounts::iso_engine(&id) {
        crate::workspace_fs::allow_engine_hosts(e.hosts);
    }
    let (weak, window) = (app.as_weak(), crate::window::current());
    std::thread::spawn(move || {
        let result = korupsi_isolation::detect_best_runtime().map_err(|e| e.to_string()).and_then(|rt| {
            let arch = rt.probe().map(|i| i.os_arch).unwrap_or_default();
            crate::workspace_fs::install_engine(rt.as_ref(), &arch, &id)
        });
        let _ = weak.upgrade_in_event_loop(move |app| {
            let _w = crate::window::enter(window);
            if let Err(e) = result {
                update(&app, |v| {
                    v.problem = Some((id.clone(), format!("Couldn't put it into the container: {e}")));
                    if let Some(e) = v.engines.iter_mut().find(|e| e.id == id) {
                        e.adding = false;
                    }
                });
            }
            reload(&app);
        });
    });
}

/// Stops a sign-in under way.
pub fn forget() {
    if let Some(run) = RUN.with(|r| r.borrow_mut().take()) {
        terminal::close(run.term);
    }
}

/// Starts engine `id`'s sign-in in the container.
fn sign_in(app: &AppWindow, id: &str) {
    forget();
    let Some(engine) = accounts::iso_engine(id) else { return };
    let Some(target) = target() else {
        update(app, |v| v.problem = Some((id.to_owned(), "This window's container isn't running.".into())));
        return;
    };
    if !target.has(engine.program) {
        update(app, |v| v.problem = Some((id.to_owned(), format!("{} isn't in this container yet: add it under Engines first.", engine.label))));
        return;
    }
    let Some((program, args, env)) = accounts::sign_in_command(&target, id) else { return };
    crate::workspace_fs::allow_engine_hosts(engine.hosts);
    let options = terminal::Options {
        shell: Some((program, args)),
        cwd: None,
        env: env.into_iter().collect::<HashMap<_, _>>(),
        // Wide: URLs and tokens on one line.
        size: terminal::Size { cols: 240, rows: 60, cell_width: 8, cell_height: 16 },
        block_clipboard: true,
    };
    let term = match terminal::open(options, Box::new(|| {})) {
        Ok(term) => term,
        Err(e) => {
            update(app, |v| v.problem = Some((id.to_owned(), format!("Couldn't start the sign-in: {e}"))));
            return;
        }
    };
    let before = Arc::new(Mutex::new(None));
    if matches!(engine.sign_in, Some(SignIn::Files { .. })) {
        let (target, before, id) = (target.clone(), before.clone(), id.to_owned());
        std::thread::spawn(move || *before.lock().unwrap() = Some(accounts::sign_in_files(&target, &id)));
    }
    let timer = slint::Timer::default();
    let weak = app.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(600), crate::window::in_window!(move || {
        if let Some(app) = weak.upgrade() {
            poll(&app);
        }
    }));
    RUN.with(|r| {
        *r.borrow_mut() = Some(Run {
            engine: id.to_owned(),
            term,
            target,
            url: String::new(),
            opened: false,
            picked: false,
            wants_code: false,
            screen: String::new(),
            started: Instant::now(),
            before,
            found: Arc::default(),
            looking: Arc::default(),
            _timer: timer,
        });
    });
    update(app, |v| v.problem = None);
}

/// Reads the sign-in's screen: opens its page, answers agy's menu, and
/// saves the account once it's done.
fn poll(app: &AppWindow) {
    enum Next {
        Wait(bool),
        Done(String, String),
        Failed(String, String),
    }
    let next = RUN.with(|r| {
        let mut slot = r.borrow_mut();
        let Some(run) = slot.as_mut() else { return Next::Wait(false) };
        terminal::select_all(run.term);
        let text = terminal::selection_text(run.term).unwrap_or_default();
        terminal::select_clear(run.term);
        let engine = accounts::iso_engine(&run.engine);
        let mut changed = false;
        // agy 1.5 asks how to sign in: Google.
        if run.engine == "antigravity" && !run.picked && text.contains("Select login method") {
            run.picked = true;
            terminal::write(run.term, b"\r");
        }
        if let Some(url) = accounts::find_url(&text).filter(|u| *u != run.url) {
            // (Not from the bench: it isn't the user asking.)
            if !run.opened && std::env::var_os("KORUPSI_BENCH").is_none() {
                korupsi_plugin_sdk::sys::open_url(&url);
            }
            run.opened = true;
            run.url = url;
            changed = true;
        }
        let wants_code = accounts::wants_code(&text);
        let screen = tail(&text, &run.url);
        if wants_code != run.wants_code || screen != run.screen {
            run.wants_code = wants_code;
            run.screen = screen;
            changed = true;
        }
        // Done: the token is on the screen, or the sign-in files changed.
        let found = match engine.and_then(|e| e.sign_in) {
            Some(SignIn::Token { prefix, .. }) => accounts::find_token(&text, prefix),
            _ => {
                if !*run.looking.lock().unwrap() && run.before.lock().unwrap().is_some() {
                    *run.looking.lock().unwrap() = true;
                    let (target, id, before, found, looking) = (run.target.clone(), run.engine.clone(), run.before.clone(), run.found.clone(), run.looking.clone());
                    std::thread::spawn(move || {
                        let now = accounts::sign_in_files(&target, &id);
                        if before.lock().unwrap().as_ref().is_some_and(|b| *b != now) {
                            // Give it a moment to finish writing.
                            std::thread::sleep(Duration::from_millis(800));
                            *found.lock().unwrap() = accounts::harvest(&target, &id, "");
                        }
                        *looking.lock().unwrap() = false;
                    });
                }
                run.found.lock().unwrap().take()
            }
        };
        let exited = terminal::info(run.term).is_some_and(|i| i.exited);
        if let Some(credential) = found {
            Next::Done(run.engine.clone(), credential)
        } else if exited && !*run.looking.lock().unwrap() {
            Next::Failed(run.engine.clone(), format!("The sign-in ended before it finished.{}", if run.screen.is_empty() { String::new() } else { format!("\n{}", run.screen) }))
        } else if run.started.elapsed() > SIGN_IN_TIMEOUT {
            Next::Failed(run.engine.clone(), "The sign-in took too long. Try again.".into())
        } else {
            Next::Wait(changed)
        }
    });
    match next {
        Next::Wait(changed) => {
            if changed {
                crate::refresh_settings(app);
            }
        }
        Next::Done(id, credential) => {
            forget();
            let label = accounts::iso_engine(&id).map_or("The engine", |e| e.label);
            match accounts::save_sign_in(&id, &credential) {
                Ok(()) => {
                    app.set_status(format!("🔒 {label} is signed in for isolated windows.").into());
                    update(app, |v| v.problem = None);
                }
                Err(e) => update(app, |v| v.problem = Some((id.clone(), format!("Signed in, but the Keychain refused it: {e}")))),
            }
            reload(app);
        }
        Next::Failed(id, why) => {
            forget();
            update(app, |v| v.problem = Some((id, why)));
        }
    }
}

/// The last lines of a sign-in's screen, without its (long) page address.
fn tail(text: &str, url: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && (url.is_empty() || !l.contains(url)) && !l.contains("https://"))
        // Not its logo, nor the terminal's own hints.
        .filter(|l| l.chars().filter(|c| c.is_alphanumeric()).count() * 2 > l.chars().count() && !l.starts_with("Hold Shift"))
        .map(|l| l.chars().take(140).collect())
        .collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

/// Plan & Usage: what each isolation account has used, off the UI thread.
fn usage(app: &AppWindow) {
    update(app, |v| v.usage_reading = true);
    let (weak, window) = (app.as_weak(), crate::window::current());
    std::thread::spawn(move || {
        let mut out = Vec::new();
        for engine in accounts::ISO_ENGINES {
            let lines = match (engine.id, accounts::account(engine.id)) {
                (_, Account::None) => continue,
                ("claude", Account::Subscription) => claude_usage(),
                (_, Account::ApiKey) => vec![("Billing".into(), "By the key's own account".into())],
                _ => vec![("Usage".into(), "Shown on the account's own page".into())],
            };
            out.push((engine.id.to_owned(), engine.label.to_owned(), lines));
        }
        let _ = weak.upgrade_in_event_loop(move |app| {
            let _w = crate::window::enter(window);
            update(&app, |v| {
                v.usage = out;
                v.usage_reading = false;
            });
        });
    });
}

/// Claude's plan limits for the isolation token (Claude Code's own
/// `/usage` endpoint); a line saying so when the token can't read them.
fn claude_usage() -> Vec<(String, String)> {
    let Some((_, token)) = accounts::engine_env("claude").into_iter().next() else { return Vec::new() };
    let out = std::process::Command::new("curl")
        .args(["-fsS", "--max-time", "15", "https://api.anthropic.com/api/oauth/usage", "-H", "anthropic-beta: oauth-2025-04-20", "-H"])
        .arg(format!("Authorization: Bearer {token}"))
        .output();
    let Some(v) = out.ok().filter(|o| o.status.success()).and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok()) else {
        return vec![("Limits".into(), "This token can't read them; see claude.ai › Settings › Usage".into())];
    };
    [("five_hour", "Current session"), ("seven_day", "This week"), ("seven_day_opus", "This week (Opus)")]
        .iter()
        .filter_map(|(key, label)| {
            let used = v[key]["utilization"].as_f64()?;
            let resets = v[key]["resets_at"].as_str().map(|r| format!(" · resets {}", r.get(..16).unwrap_or(r).replace('T', " "))).unwrap_or_default();
            Some(((*label).to_owned(), format!("{used:.0}% used{resets}")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sign_in_screens_tail_leaves_out_its_long_address() {
        let text = "Welcome\n\nBrowser didn't open? Use the url below\nhttps://claude.ai/oauth/authorize?x=1\n\nPaste code here if prompted >";
        assert_eq!(tail(text, "https://claude.ai/oauth/authorize?x=1"), "Welcome\nBrowser didn't open? Use the url below\nPaste code here if prompted >");
    }
}
