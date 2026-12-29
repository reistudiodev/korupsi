//! In-App Browser Preview & CDP Verification Loop.
//!
//! Captures live screenshots, DOM text, and JS console errors off the UI thread
//! via `korupsi-browser` and allows sending the screenshot + console errors
//! straight into Makelar Code in one click.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use korupsi_browser::{PageCapture, ViewportPreset};
use slint::{ModelRc, SharedString, VecModel};

use crate::{inline_edit, AppWindow, State};

#[derive(Default)]
struct PreviewState {
    last_url: String,
    last_screenshot: Option<PathBuf>,
    last_errors: Vec<String>,
    last_dom: String,
    mobile: bool,
}

crate::window::window_local! {
    static PREVIEW: RefCell<PreviewState> = RefCell::default();
    static TOKEN: Cell<u64> = const { Cell::new(0) };
}

pub fn open(app: &AppWindow, url: Option<&str>) {
    let target = url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            PREVIEW.with(|p| {
                let s = p.borrow();
                if s.last_url.is_empty() { "http://localhost:3000".into() } else { s.last_url.clone() }
            })
        });
    app.set_bp_url(target.as_str().into());
    app.set_bp_shown(true);
    reload(app, &target);
}

/// The panel closed: the live page's view goes out of sight.
pub fn closed() {
    crate::web_panel::hide();
}

pub fn set_mobile(app: &AppWindow, mobile: bool) {
    set_viewport(app, if mobile { crate::web_panel::VIEWPORT_MOBILE } else { crate::web_panel::VIEWPORT_DESKTOP });
}

pub fn set_viewport(app: &AppWindow, viewport: i32) {
    let mobile = viewport == crate::web_panel::VIEWPORT_MOBILE;
    let url = PREVIEW.with(|p| {
        let mut s = p.borrow_mut();
        s.mobile = mobile;
        s.last_url.clone()
    });
    app.set_bp_viewport(viewport);
    app.set_bp_mobile(mobile);
    if app.get_bp_live() {
        crate::web_panel::set_viewport(viewport);
    } else if !url.is_empty() {
        reload(app, &url);
    }
}

pub fn tab_action(app: &AppWindow, action: &str, index: i32) {
    match action {
        "new" => {
            let current = app.get_bp_url().to_string();
            let url = if crate::web_panel::is_web(&current) { current } else { "http://localhost:3000".into() };
            let _ = crate::web_panel::new_tab(app, &url);
        }
        "select" => crate::web_panel::select_tab(app, index),
        "close" => crate::web_panel::close_tab(app, index),
        _ => {}
    }
}

pub fn profile_action(app: &AppWindow, action: &str) {
    match action {
        "import-cookies" => {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Import Browser Cookies (cookies.txt or JSON)")
                .add_filter("Cookies", &["txt", "json"])
                .pick_file()
            {
                match std::fs::read_to_string(&path) {
                    Ok(content) => {
                        crate::web_panel::import_cookies(app, &content);
                    }
                    Err(e) => app.set_bp_status(format!("Couldn't read cookies file: {e}").into()),
                }
            }
        }
        "clear-data" => crate::web_panel::clear_browsing_data(app),
        profile => crate::web_panel::set_profile(app, profile),
    }
}

/// Opens an MCP App (`ui://`) HTML document live in the browser panel.
pub fn open_mcp_app(app: &AppWindow, title: &str, uri: &str, html: &str) {
    if !crate::web_panel::show_mcp_app(app, title, uri, html) {
        // Fallback: save HTML to a temp file and capture via CDP.
        let path = std::env::temp_dir().join(format!("korupsi-mcp-app-{}.html", std::process::id()));
        if std::fs::write(&path, html).is_ok() {
            open(app, Some(&format!("file://{}", path.display())));
        }
    }
}

pub fn reload(app: &AppWindow, raw_url: &str) {
    let url = raw_url.trim().to_string();
    let mobile = PREVIEW.with(|p| {
        let mut s = p.borrow_mut();
        s.last_url = url.clone();
        s.mobile
    });
    // MCP App HTML file (`korupsi-mcp-apps/*.html`): show live with
    // the MCP Apps `postMessage` bridge instead of a static CDP capture.
    if let Some(local) = url.strip_prefix("file://") {
        let p = std::path::Path::new(local);
        if p.parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()) == Some("korupsi-mcp-apps") {
            if let Ok(html) = std::fs::read_to_string(p) {
                let title = p.file_stem().and_then(|s| s.to_str()).unwrap_or("MCP App");
                if crate::web_panel::show_mcp_app(app, title, &url, &html) {
                    TOKEN.set(TOKEN.get() + 1);
                    app.set_bp_busy(false);
                    return;
                }
            }
        }
    }
    // A web page live; an artifact's file, or where there's no
    // live view, a capture.
    if crate::web_panel::show(app, &url) {
        TOKEN.set(TOKEN.get() + 1);
        app.set_bp_busy(true);
        app.set_bp_status(format!("Loading {url}…").into());
        return;
    }
    let tok = TOKEN.get() + 1;
    TOKEN.set(tok);
    app.set_bp_busy(true);
    app.set_bp_status(format!("Capturing {url}…").into());
    let viewport = if mobile { ViewportPreset::Mobile } else { ViewportPreset::Desktop };
    let (tx, rx) = std::sync::mpsc::channel::<Result<PageCapture, String>>();
    std::thread::spawn(move || {
        let _ = tx.send(korupsi_browser::capture_page(&url, viewport));
    });
    let weak = app.as_weak();
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(32),
        crate::window::in_window!(move || {
            let Ok(res) = rx.try_recv() else { return };
            keep.stop();
            let Some(app) = weak.upgrade() else { return };
            if TOKEN.get() != tok {
                return;
            }
            app.set_bp_busy(false);
            match res {
                Ok(cap) => {
                    let shot_path = std::env::temp_dir().join(format!("korupsi-bp-{}-{tok}.png", std::process::id()));
                    if std::fs::write(&shot_path, &cap.png_bytes).is_ok() {
                        if let Ok(img) = slint::Image::load_from_path(&shot_path) {
                            app.set_bp_image(img);
                        }
                        PREVIEW.with(|p| {
                            let mut s = p.borrow_mut();
                            s.last_screenshot = Some(shot_path);
                            s.last_errors = cap.console_errors.clone();
                            s.last_dom = cap.dom_summary.clone();
                            s.last_url = cap.url.clone();
                        });
                    }
                    let err_rows: Vec<SharedString> = cap.console_errors.iter().map(|e| SharedString::from(e.as_str())).collect();
                    let err_count = err_rows.len();
                    app.set_bp_errors(ModelRc::new(VecModel::from(err_rows)));
                    let title = if cap.title.is_empty() { cap.url } else { format!("{} — {}", cap.title, cap.url) };
                    app.set_bp_status(format!("{title} · {err_count} console error(s)").into());
                }
                Err(e) => {
                    app.set_bp_status(format!("Preview failed: {e}").into());
                }
            }
        }),
    );
}

/// Opens the current preview URL (a web page or strict-CSP sandboxed
/// artifact HTML) in the OS browser.
pub fn open_interactive(app: &AppWindow) {
    let url = app.get_bp_url().to_string();
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return;
    }
    if !crate::web_panel::is_web(trimmed) && !trimmed.starts_with("file://") {
        app.set_bp_status("Only web pages and local artifact previews open in the browser.".into());
        return;
    }
    // Not plain `open`: with Korupsi the default browser it would come back here.
    korupsi_plugin_sdk::sys::open_url(trimmed);
}

/// Sends the latest captured browser screenshot path, console errors, and DOM
/// excerpt directly into Makelar Code for verification & bug fixing.
pub fn send_to_makelar(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // The live page: a snapshot of what it shows, its errors, recorded steps, and its text.
    if app.get_bp_live() {
        if let Some((url, errors)) = crate::web_panel::page() {
            let events = crate::web_panel::recorded_events();
            let shot = crate::web_panel::snapshot_path();
            let (weak, state) = (app.as_weak(), state.clone());
            app.set_bp_status("Taking a snapshot of the page…".into());
            crate::web_panel::snapshot(
                shot.clone(),
                crate::window::in_window!(move |ok| {
                    let Some(app) = weak.upgrade() else { return };
                    let shot = ok.then_some(shot.clone());
                    let (url, errors, events, state) = (url.clone(), errors.clone(), events.clone(), state.clone());
                    // Its text comes back later, off this callback.
                    crate::web_panel::text(&app, move |app, dom| send_report(app, &state, &url, shot.as_deref(), &errors, &events, &dom));
                }),
            );
            return;
        }
    }
    let (url, shot, errors, dom) = PREVIEW.with(|p| {
        let s = p.borrow();
        (s.last_url.clone(), s.last_screenshot.clone(), s.last_errors.clone(), s.last_dom.clone())
    });
    if url.is_empty() && shot.is_none() {
        app.set_status("Capture a Browser Preview page first".into());
        return;
    }
    send_report(app, state, &url, shot.as_deref(), &errors, &[], &dom);
}

fn send_report(app: &AppWindow, state: &Rc<RefCell<State>>, url: &str, shot: Option<&std::path::Path>, errors: &[String], events: &[String], dom: &str) {
    let mut prompt = format!("Browser Preview verification report for `{url}`:\n");
    if let Some(path) = shot {
        prompt.push_str(&format!("\nScreenshot: @{}\n", path.display()));
    }
    if errors.is_empty() {
        prompt.push_str("\nConsole errors: none.\n");
    } else {
        prompt.push_str("\nConsole errors:\n");
        for e in errors {
            prompt.push_str(&format!("- {e}\n"));
        }
    }
    if !events.is_empty() {
        prompt.push_str("\nRecorded steps:\n");
        for (i, step) in events.iter().enumerate() {
            prompt.push_str(&format!("{}. {step}\n", i + 1));
        }
    }
    if !dom.is_empty() {
        let excerpt: String = dom.chars().take(1200).collect();
        prompt.push_str(&format!("\nVisible page text:\n```\n{excerpt}\n```\n"));
    }
    prompt.push_str("\nPlease inspect the visual layout and fix any errors.");
    app.set_bp_shown(false);
    inline_edit::send_prompt_to_makelar(app, state, &prompt, true);
}

/// The Dev servers menu: the project's `"type": "preview"`
/// configurations in `.korupsi/launch.json` and which run, shared with the
/// agents' `preview_server` tool (korupsi_plugin_sdk::preview).
pub fn refresh_servers(app: &AppWindow, root: &std::path::Path) {
    use korupsi_plugin_sdk::preview;
    let (rows, problem) = match preview::load(root) {
        Ok(p) => {
            let running = preview::running(root);
            let rows: Vec<crate::DevServer> = p
                .configs
                .iter()
                .map(|c| {
                    let run = running.iter().find(|r| r.name == c.name);
                    crate::DevServer {
                        name: c.name.as_str().into(),
                        detail: format!("{} {}", c.program, c.args.join(" ")).trim().into(),
                        running: run.is_some(),
                        url: run.and_then(|r| r.url.clone()).unwrap_or_default().into(),
                    }
                })
                .collect();
            (rows, String::new())
        }
        Err(e) => (Vec::new(), e.to_string()),
    };
    app.set_bp_servers(ModelRc::new(VecModel::from(rows)));
    app.set_bp_servers_problem(problem.into());
}

/// A Dev servers menu pick: `start` / `stop` / `open` / `logs` a
/// configuration, `stop-all`, or `refresh`. Starting waits for the port off
/// the UI thread, then shows the page here.
pub fn server_action(app: &AppWindow, root: &std::path::Path, action: &str, name: &str) {
    use korupsi_plugin_sdk::preview;
    match action {
        "refresh" => {}
        "stop" => {
            let _ = preview::stop(root, name);
            app.set_bp_status(format!("Stopped {name}").into());
        }
        "stop-all" => {
            let n = preview::stop_all(root);
            app.set_bp_status(format!("Stopped {n} dev server(s)").into());
        }
        "open" => {
            if let Some(url) = preview::running(root).into_iter().find(|r| r.name == name).and_then(|r| r.url) {
                open(app, Some(&url));
            }
        }
        "logs" => {
            // The log file in the OS's text viewer, as a task's output.
            if let Some(dir) = preview::state_dir(root) {
                let log = dir.join(format!("{}.log", name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>()));
                if log.is_file() {
                    korupsi_plugin_sdk::sys::open_path(&log);
                }
            }
        }
        "start" => {
            app.set_bp_busy(true);
            app.set_bp_status(format!("Starting {name}…").into());
            let (tx, rx) = std::sync::mpsc::channel::<Result<preview::Running, preview::PreviewError>>();
            let (root_owned, name_owned) = (root.to_path_buf(), name.to_owned());
            std::thread::spawn(move || {
                let _ = tx.send(preview::start(&root_owned, &name_owned, Duration::from_secs(45)));
            });
            let weak = app.as_weak();
            let root = root.to_path_buf();
            let timer = Rc::new(slint::Timer::default());
            let keep = timer.clone();
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(100),
                crate::window::in_window!(move || {
                    let Ok(res) = rx.try_recv() else { return };
                    keep.stop();
                    let Some(app) = weak.upgrade() else { return };
                    app.set_bp_busy(false);
                    match res {
                        Ok(server) => match server.url {
                            Some(url) => open(&app, Some(&url)),
                            None => app.set_bp_status(format!("Started {} (no URL to show)", server.name).into()),
                        },
                        Err(e) => app.set_bp_status(e.to_string().lines().next().unwrap_or_default().into()),
                    }
                    refresh_servers(&app, &root);
                }),
            );
            return;
        }
        _ => return,
    }
    refresh_servers(app, root);
}
