//! `KORUPSI_BENCH=scroll` scrolls the editor one line per frame (down to the
//! end, then back); `KORUPSI_BENCH=type` types and deletes a character per
//! frame at the caret; `KORUPSI_BENCH=windows` opens two more windows (as
//! File ▸ New Window) and closes the second a second later, printing the
//! open windows to stderr; `KORUPSI_BENCH=chat` shows a 3,000-row chat in the
//! plugin panel and scrolls it 40 points a frame (down, then back). Every
//! second it prints the frame interval (median,
//! p99, worst) and the time spent updating the model, to stderr.
//! `KORUPSI_BENCH=vibe` shows Vibe, saved every second.
//! `KORUPSI_BENCH=agent` opens Agent mode (Korupsi Bot), sends Korupsi Bot the
//! action in `KORUPSI_BENCH_ACTION` ("open_bot:<id>", several split by ";;")
//! after 3 seconds, and
//! with `KORUPSI_BENCH_SHOT` saves the window every second, to look at it.
//! `KORUPSI_BENCH_TYPE=<text>` fills the composer (`chat_input`) with
//! `<text>` after the actions ("\n" for a new line), to see a long draft;
//! `KORUPSI_BENCH_QUOTE=<n>` then quotes 3 lines and n lines into it.
//! `KORUPSI_BENCH_SIZE=1200x3000` sizes the window (up to the screen's) and
//! `KORUPSI_BENCH_SCROLL=900` scrolls the panel's body, to see a long page.
//! `KORUPSI_BENCH=welcome` shows the welcome screen (`KORUPSI_BENCH_QUERY`
//! searches its Recent list) and saves `KORUPSI_BENCH_SHOT` every second.
//! `KORUPSI_BENCH=isolation` opens the Isolation Mode dialog
//! (`KORUPSI_BENCH_ISO=<source>,<network>,<image>` picks its choices,
//! `KORUPSI_BENCH_ISO_SRC=<path>` fills the source and launches,
//! `KORUPSI_BENCH_ISO_AGAIN=1` presses Copy Again after a wipe,
//! `KORUPSI_BENCH_ISO_REVIEW=/workspace/<file>` opens it as a chat link,
//! `KORUPSI_BENCH_ISO_ANSWER=host:allow,host:block` answers the Network
//! panel after 8 s, `KORUPSI_BENCH_ISO_ENGINES=claude,antigravity` picks the
//! engines, `KORUPSI_BENCH_ISO_SETTINGS=engines|accounts|usage` opens that
//! Settings page 4 s after launch, and `KORUPSI_BENCH_ISO_SIGNIN=<engine>`
//! then starts its sign-in, the browser left closed) and
//! saves `KORUPSI_BENCH_SHOT` every second.
//! `KORUPSI_BENCH=still` changes nothing (with find and replace open and
//! the first line selected), only saves `KORUPSI_BENCH_SHOT` every second;
//! `KORUPSI_BENCH_DIFF=<repo-relative path>` shows that file's changes in
//! Source Control's diff view, split. `KORUPSI_BENCH_SPLIT=1` splits the
//! editor and puts a caret on every occurrence of the file's first word.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use crate::{refresh_editor, AppWindow, State};

pub fn start(app: &AppWindow, state: Rc<RefCell<State>>) -> Option<Timer> {
    let mode = std::env::var("KORUPSI_BENCH").ok()?;
    // The first window only: the ones it opens don't open more.
    if mode == "windows" && !crate::open_windows().is_empty() {
        return None;
    }
    if mode == "windows" {
        return Some(windows(state.borrow().root.clone()));
    }
    if mode == "agent" {
        crate::launch_agent_workspace(app, &state);
        // KORUPSI_BENCH_SIZE=1200x3000: a taller window, to see a whole page.
        if let Some((w, h)) = std::env::var("KORUPSI_BENCH_SIZE").ok().and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        }) {
            app.window().set_size(slint::LogicalSize::new(w, h));
        }
        let weak = app.as_weak();
        let timer = Timer::default();
        let mut ticks = 0;
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(app) = weak.upgrade() else { return };
            ticks += 1;
            if ticks == 3 {
                // Several actions, ";;" between them ("open_profile:x;;profile_expand_all").
                if let Ok(actions) = std::env::var("KORUPSI_BENCH_ACTION") {
                    for action in actions.split(";;") {
                        crate::plugins::with(|p| p.action(action));
                    }
                    crate::refresh_plugin_panel(&app);
                }
            }
            if ticks == 4 {
                if let Ok(draft) = std::env::var("KORUPSI_BENCH_TYPE") {
                    crate::plugins::with(|p| p.set_value("chat_input", serde_json::Value::String(draft.replace("\\n", "\n"))));
                    crate::refresh_plugin_panel(&app);
                }
            }
            // KORUPSI_BENCH_QUOTE=<n>: a 3-line quote, then one of n lines,
            // as the chat's Quote button puts them in the composer.
            if ticks == 5 {
                if let Some(n) = std::env::var("KORUPSI_BENCH_QUOTE").ok().and_then(|v| v.parse::<usize>().ok()) {
                    let short = crate::quote_test(&app, "First quoted line\nsecond\nthird");
                    let long: String = (0..n).map(|i| format!("Quoted line {i} of a long answer\n")).collect();
                    let long = crate::quote_test(&app, &long);
                    eprintln!("quote: short {short}, long {long}");
                }
            }
            // KORUPSI_BENCH_SCROLL=900: the panel's body scrolled down that
            // far, a step a second (its rows are built as they come in view).
            if ticks >= 6 {
                if let Some(y) = std::env::var("KORUPSI_BENCH_SCROLL").ok().and_then(|v| v.parse::<f32>().ok()) {
                    let at = crate::test_chat_y();
                    if at < y {
                        crate::scroll_test_chat(&app, (y - at).min(600.0));
                    }
                }
            }
            save_shot(&app);
        });
        return Some(timer);
    }
    if mode == "chatlog" {
        return chatlog(app);
    }
    // `KORUPSI_BENCH=vibe`: Vibe as it is, saved every second (its bars).
    if mode == "vibe" {
        app.set_workspace_mode(1);
        let weak = app.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(app) = weak.upgrade() {
                save_shot(&app);
            }
        });
        return Some(timer);
    }
    if mode == "chat" {
        crate::show_test_chat(app, test_chat(3000));
    }
    if mode == "still" {
        return still(app, state);
    }
    if mode == "isolation" {
        return isolation(app);
    }
    if mode == "welcome" {
        return welcome(app);
    }
    if mode == "browser" {
        return browser(app);
    }
    let weak = app.as_weak();
    let timer = Timer::default();
    let mut last = Instant::now();
    let mut window_start = Instant::now();
    let mut frames: Vec<f64> = Vec::new();
    let mut work: Vec<f64> = Vec::new();
    let mut down = true;
    let mut step = 0u64;
    timer.start(TimerMode::Repeated, Duration::from_millis(1), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        let now = Instant::now();
        frames.push((now - last).as_secs_f64() * 1000.0);
        last = now;
        let started = Instant::now();
        {
            let mut s = state.borrow_mut();
            match mode.as_str() {
                "chat" => {
                    if !crate::scroll_test_chat(&app, if down { 40.0 } else { -40.0 }) {
                        down = !down;
                    }
                }
                "type" => {
                    if step.is_multiple_of(2) { s.editor_mut().insert("x") } else { s.editor_mut().backspace() }
                }
                _ => {
                    let before = s.editor().first_line;
                    s.editor_mut().scroll(if down { 1 } else { -1 });
                    if s.editor().first_line == before {
                        down = !down;
                    }
                }
            }
            step += 1;
            if mode != "chat" {
                refresh_editor(&app, &s);
            }
        }
        work.push(started.elapsed().as_secs_f64() * 1000.0);
        app.window().request_redraw();
        if window_start.elapsed() >= Duration::from_secs(1) {
            let (f, w) = (stats(&mut frames), stats(&mut work));
            if mode == "chat" {
                eprintln!("bench chat: {}", crate::test_chat_state());
                save_shot(&app);
            }
            eprintln!(
                "bench {mode}: {} ticks/s · interval median {:.1} ms p99 {:.1} worst {:.1} · model update median {:.2} ms worst {:.2}",
                f.0, f.1, f.2, f.3, w.1, w.3
            );
            frames.clear();
            work.clear();
            window_start = Instant::now();
        }
    }));
    Some(timer)
}

/// `KORUPSI_BENCH=still`: the open file with its first line selected and
/// the find bar's replace row open, saved every second.
fn still(app: &AppWindow, state: Rc<RefCell<State>>) -> Option<Timer> {
    app.set_find_open(true);
    app.set_replace_shown(true);
    if let Ok(path) = std::env::var("KORUPSI_BENCH_DIFF") {
        let root = state.borrow().root.clone();
        if crate::git_diff::open(&root, &path, false).is_ok() {
            crate::git_diff::set_split(true);
            crate::show_git_diff(app);
        }
    }
    // KORUPSI_BENCH_SPLIT=1: the editor split right, a caret on every
    // occurrence of the first word in the focused pane.
    if std::env::var_os("KORUPSI_BENCH_SPLIT").is_some() && state.borrow().editor().id.is_some() {
        crate::pane_command(app, &state, "split-right");
        let mut s = state.borrow_mut();
        s.editor_mut().go_to_line(0);
        s.editor_mut().select_all_occurrences();
    }
    // KORUPSI_BENCH_EDIT=<line>:<col>:<text>: types text there (1-based
    // line and column) two seconds in, as typed (completion follows);
    // KORUPSI_BENCH_HOVER=<row>:<col> rests the mouse there.
    let edit = std::env::var("KORUPSI_BENCH_EDIT").ok();
    let hover = std::env::var("KORUPSI_BENCH_HOVER").ok();
    let mut ticks = 0;
    let weak = app.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        ticks += 1;
        if ticks == 2 {
            if let Some((line, rest)) = edit.as_deref().and_then(|e| e.split_once(':')) {
                let (col, text) = rest.split_once(':').unwrap_or(("1", rest));
                {
                    let mut s = state.borrow_mut();
                    s.editor_mut().go_to(line.parse().unwrap_or(1), Some(col.parse().unwrap_or(1)));
                    if !text.is_empty() {
                        s.editor_mut().each(true, |e, _| e.type_text(text));
                    }
                    refresh_editor(&app, &s);
                }
                if !text.is_empty() {
                    crate::assist::typed(&app, &state, text);
                }
            }
            // KORUPSI_BENCH_COMMAND=<editor command id> (after the edit), and
            // KORUPSI_BENCH_RENAME=<name> renames the symbol at the caret.
            if let Ok(id) = std::env::var("KORUPSI_BENCH_COMMAND") {
                if let Some(&(id, ..)) = crate::palette::EDITOR_COMMANDS.iter().find(|c| c.0 == id) {
                    crate::editor_command(&app, &state, id);
                }
            }
            if let Ok(name) = std::env::var("KORUPSI_BENCH_RENAME") {
                crate::navigate::rename(&app, &state);
                crate::navigate::rename_to(&app, &state, &name);
            }
            if let Some((row, col)) = hover.as_deref().and_then(|h| h.split_once(':')) {
                crate::assist::mouse_at(&app, &state, row.parse().unwrap_or(0), col.parse().unwrap_or(0));
            }
        }
        let commanded = std::env::var_os("KORUPSI_BENCH_COMMAND").is_some() || std::env::var_os("KORUPSI_BENCH_RENAME").is_some();
    if edit.is_some() || hover.is_some() || commanded {
            save_shot(&app);
            return;
        }
        {
            let mut s = state.borrow_mut();
            if s.editor().id.is_some() && s.editor().selection().is_none() {
                s.editor_mut().select_line(0);
            }
            refresh_editor(&app, &s);
        }
        save_shot(&app);
    }));
    Some(timer)
}

/// `KORUPSI_BENCH=welcome`: the welcome screen, its Recent list narrowed
/// by `KORUPSI_BENCH_QUERY` when set, saved every second.
fn welcome(app: &AppWindow) -> Option<Timer> {
    app.set_welcome(true);
    let weak = app.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(app) = weak.upgrade() else { return };
        // Here, not at start: the callback is hooked up after the bench starts.
        if let Ok(query) = std::env::var("KORUPSI_BENCH_QUERY") {
            if app.get_recent_query() != query.as_str() {
                app.invoke_recent_query_edited(query.into());
            }
        }
        save_shot(&app);
    });
    Some(timer)
}

/// `KORUPSI_BENCH=browser`: the browser panel live on `KORUPSI_BENCH_URL`.
/// Prints where its page area and the web view are; at 5 s
/// picks the page's first `KORUPSI_BENCH_PICK` element (a CSS selector) as
/// Pick Element would; at 7 s writes the web view's own snapshot to
/// `KORUPSI_BENCH_SHOT`.png (the window's snapshot can't see it).
fn browser(app: &AppWindow) -> Option<Timer> {
    let url = std::env::var("KORUPSI_BENCH_URL").unwrap_or_else(|_| "http://127.0.0.1:8765/".into());
    let weak = app.as_weak();
    let timer = Timer::default();
    let mut ticks = 0;
    timer.start(TimerMode::Repeated, Duration::from_secs(1), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        ticks += 1;
        // Once the window is on screen: the view goes into it.
        if ticks == 1 {
            crate::browser_preview::open(&app, Some(&url));
        }
        eprintln!("browser {ticks}s: window status {:?} picking {} live {} busy {} url {} status {:?} errors {} view {:?}", app.get_status().as_str(), app.get_bp_picking(), app.get_bp_live(), app.get_bp_busy(), app.get_bp_url(), app.get_bp_status().as_str(), slint::Model::row_count(&app.get_bp_errors()), crate::web_panel::frame());
        if ticks == 4 {
            if let Ok(selector) = std::env::var("KORUPSI_BENCH_PICK") {
                crate::web_panel::nav(&app, "pick");
                crate::web_panel::eval(&format!("setTimeout(() => document.querySelector({selector:?}).click(), 300)"));
            }
        }
        if ticks == 7 {
            if let Some(path) = std::env::var_os("KORUPSI_BENCH_SHOT") {
                let png = std::path::PathBuf::from(path).with_extension("png");
                crate::web_panel::snapshot(png.clone(), move |ok| eprintln!("browser: web view snapshot {ok} → {}", png.display()));
            }
        }
        save_shot(&app);
    }));
    Some(timer)
}

/// `KORUPSI_BENCH=isolation`: the Isolation Mode dialog, saved every second.
/// `KORUPSI_BENCH_ISO=<source>,<network>,<image>` picks its choices
/// ("2,2,7": local folder, open network, custom image).
fn isolation(app: &AppWindow) -> Option<Timer> {
    crate::workspace_fs::open_dialog(app);
    if let Ok(picks) = std::env::var("KORUPSI_BENCH_ISO") {
        let picks: Vec<i32> = picks.split(',').filter_map(|p| p.trim().parse().ok()).collect();
        if let [source, network, image] = picks[..] {
            app.set_iso_source_kind(source);
            app.set_iso_network_mode(network);
            app.set_iso_image_preset(image);
        }
    }
    // KORUPSI_BENCH_ISO_SRC=<path or URL>: fills the source and launches.
    if let Ok(src) = std::env::var("KORUPSI_BENCH_ISO_SRC") {
        app.set_iso_source_input(src.into());
    }
    if let Ok(engines) = std::env::var("KORUPSI_BENCH_ISO_ENGINES") {
        let on = |id: &str| engines.split(',').any(|e| e.trim() == id);
        app.set_iso_eng_claude(on("claude"));
        app.set_iso_eng_agy(on("antigravity"));
        app.set_iso_eng_codex(on("codex"));
        app.set_iso_eng_gemini(on("gemini"));
    }
    let mut launched = std::env::var_os("KORUPSI_BENCH_ISO_SRC").is_none();
    let mut reviewed = 0;
    let mut active_for = 0;
    let weak = app.as_weak();
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(app) = weak.upgrade() else { return };
        // After the runtime probe, once, as the Launch button would.
        // KORUPSI_BENCH_ISO_ANSWER=host:allow,host:block answers the Network
        // panel's questions once they have waited 8 s (to see them first).
        if let Ok(answers) = std::env::var("KORUPSI_BENCH_ISO_ANSWER") {
            use slint::Model;
            for w in app.get_iso_net_waiting().iter().filter(|w| w.seconds_left <= 52) {
                let verdict = answers.split(',').find_map(|a| a.split_once(':').filter(|(h, _)| *h == w.host.as_str()).map(|(_, v)| v == "allow"));
                if let Some(allow) = verdict {
                    app.invoke_iso_net_answer(w.host.clone(), allow, true);
                }
            }
        }
        // KORUPSI_BENCH_ISO_REVIEW=/workspace/<file> opens it as a chat
        // link would in Vibe, once (6 s after the container is up, for an
        // edit made meanwhile).
        if let Ok(path) = std::env::var("KORUPSI_BENCH_ISO_REVIEW").map_err(|_| ()).and_then(|p| if app.get_iso_active() { Ok(p) } else { Err(()) }) {
            reviewed += 1;
            if reviewed == 6 {
                if let Some(rel) = crate::workspace_fs::container_rel(&path) {
                    crate::review_container_file(&app, std::path::Path::new("/"), &rel);
                }
            }
        }
        // KORUPSI_BENCH_ISO_AGAIN=1: presses Copy Again once the container
        // was wiped from outside (`docker restart <container>`).
        if app.get_iso_problem() != "" && app.get_iso_problem_can_copy() && !app.get_iso_busy() && std::env::var_os("KORUPSI_BENCH_ISO_AGAIN").is_some() {
            app.invoke_iso_copy_again();
        }
        // KORUPSI_BENCH_ISO_SETTINGS=accounts: the window's own Settings page.
        if app.get_iso_active() {
            active_for += 1;
            if let (4, Ok(page)) = (active_for, std::env::var("KORUPSI_BENCH_ISO_SETTINGS")) {
                crate::bench_open_iso_settings(&app, &page);
            }
            if let (7, Ok(engine)) = (active_for, std::env::var("KORUPSI_BENCH_ISO_SIGNIN")) {
                crate::iso_accounts::act(&app, "signin", &engine, &|_| String::new());
            }
        }
        if !launched && app.get_iso_runtime() != "Detecting…" {
            launched = true;
            app.invoke_iso_launch(
                app.get_iso_source_kind(),
                app.get_iso_source_input(),
                app.get_iso_network_mode(),
                app.get_iso_image_preset(),
                app.get_iso_custom_image(),
            );
        }
        save_shot(&app);
    });
    Some(timer)
}

/// KORUPSI_BENCH_SHOT: the window as a PPM image.
fn save_shot(app: &AppWindow) {
    if let (Some(path), Ok(shot)) = (std::env::var_os("KORUPSI_BENCH_SHOT"), app.window().take_snapshot()) {
        let mut out = format!("P6 {} {} 255\n", shot.width(), shot.height()).into_bytes();
        out.extend(shot.as_slice().iter().flat_map(|p| [p.r, p.g, p.b]));
        let _ = std::fs::write(path, out);
    }
}

/// A chat of `n` rows as a plugin's: replies, code, lists.
fn test_chat(n: usize) -> Vec<crate::plugin_view::Row> {
    use crate::plugin_view::{Row, RowKind};
    (0..n)
        .map(|i| match i % 5 {
            0 => Row { text: format!("**Message {i}.** A reply with `inline code`; then `ScrollView` and a [link](x) that wraps over a few lines of the chat column, as replies do."), markdown: true, ..Row::default() },
            1 => Row { kind: RowKind::Code, text: (0..8).map(|l| format!("fn line_{l}() {{ let x = {i} * {l}; }}")).collect::<Vec<_>>().join("\n"), ..Row::default() },
            2 => Row { label: "OUT".into(), text: "cargo build\n   Compiling korupsi\n    Finished".into(), font: "code".into(), ..Row::default() },
            3 => Row { label: "•".into(), style: "list".into(), text: format!("A list item {i}"), markdown: true, ..Row::default() },
            _ => Row { text: format!("Short line {i}"), ..Row::default() },
        })
        .collect()
}

fn stats(v: &mut [f64]) -> (usize, f64, f64, f64) {
    if v.is_empty() {
        return (0, 0.0, 0.0, 0.0);
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| v[((v.len() - 1) as f64 * q) as usize];
    (v.len(), at(0.5), at(0.99), v[v.len() - 1])
}

/// `KORUPSI_BENCH=windows`: more windows in this process, one closed.
fn windows(root: std::path::PathBuf) -> Timer {
    let timer = Timer::default();
    let mut step = 0;
    let mut opened = Vec::new();
    timer.start(TimerMode::Repeated, Duration::from_secs(1), crate::window::in_window!(move || {
        step += 1;
        match step {
            1 => {
                for _ in 0..2 {
                    if let Err(e) = crate::open_window(Some(root.clone()), None) {
                        eprintln!("windows: couldn't open one: {e}");
                    }
                }
                opened = crate::open_windows();
            }
            2 => {
                if let Some(&second) = opened.get(1) {
                    crate::close_window(second);
                }
            }
            3 => {}
            _ => return,
        }
        eprintln!("windows: {:?} open (current {})", crate::open_windows(), crate::window::current());
    }));
    timer
}

/// `KORUPSI_BENCH=chatlog KORUPSI_BENCH_LOG=<file.kcl>`: a plugin's chat log
/// in the panel, scrolled to its end, then wheeled up `KORUPSI_BENCH_UP`
/// points (default 6000) the way a mouse wheel does, then left alone. While
/// it rests, the top visible row's place on screen is printed whenever it
/// moves: on a still view it never should.
/// `KORUPSI_BENCH_VIBE=1` shows it in Vibe under a header like Makelar
/// Code's (chips, then a divider).
/// `KORUPSI_BENCH_MODES=1` switches to the other mode and back once
/// settled, and prints where the chat came back (its end, not the top).
pub static HOLDS_CHAT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn chatlog(app: &AppWindow) -> Option<Timer> {
    let path = std::env::var_os("KORUPSI_BENCH_LOG")?;
    let mut rows = crate::chat_log::rows_of(std::path::Path::new(&path))?;
    eprintln!("chatlog: {} rows", rows.len());
    let up: f32 = std::env::var("KORUPSI_BENCH_UP").ok().and_then(|v| v.parse().ok()).unwrap_or(6000.0);
    let weak = app.as_weak();
    let timer = Timer::default();
    let started = Instant::now();
    let mut wheeled = 0.0f32;
    let mut script: Vec<(i_slint_core::input::TouchPhase, f32)> = Vec::new();
    let mut last_y = 0.0f32;
    let mut stopped: Option<Instant> = None;
    let mut watch: Option<(usize, f32)> = None;
    let all = if std::env::var_os("KORUPSI_BENCH_GROW").is_some() { std::mem::take(&mut rows) } else { Vec::new() };
    let mut grow = (0usize, 0usize);
    let mut resized: Option<slint::LogicalSize> = None;
    let mut modes: (Option<i32>, u8) = (None, 0);
    timer.start(TimerMode::Repeated, Duration::from_millis(16), crate::window::in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        let t = started.elapsed();
        if std::env::var_os("KORUPSI_BENCH_REFRESH").is_some() && HOLDS_CHAT.load(std::sync::atomic::Ordering::Relaxed) {
            crate::refresh_test_chat(&app);
        }
        // The plugin's permission ask would cover the chat.
        app.set_plugin_asking(false);
        app.set_plugin_loading(false);
        let settle: u64 = std::env::var("KORUPSI_BENCH_SETTLE").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
        // KORUPSI_BENCH_GROW=1: the chat comes in as it did live, a row at
        // a time, a text row streaming in over a few updates.
        if std::env::var_os("KORUPSI_BENCH_GROW").is_some() && t > Duration::from_secs(1) && grow.0 < all.len() {
            let (n, part) = grow;
            let mut shown: Vec<_> = all[..n].to_vec();
            let next = all[n].clone();
            let chars = next.text.chars().count();
            if part < 3 && chars > 40 && next.kind == crate::plugin_view::RowKind::Text {
                let mut half = next.clone();
                half.text = next.text.chars().take(chars * (part + 1) / 4).collect();
                shown.push(half);
                grow = (n, part + 1);
            } else {
                shown.push(next);
                grow = (n + 1, 0);
            }
            crate::update_test_chat(&app, shown);
            HOLDS_CHAT.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::scroll_test_chat(&app, 1.0e7);
            if grow.0 == all.len() {
                eprintln!("chatlog: grown to {} rows", all.len());
                // KORUPSI_BENCH_RESIZE=900: narrower once grown (a sidebar
                // shown), back once the gesture is over.
                if let Some(w) = std::env::var("KORUPSI_BENCH_RESIZE").ok().and_then(|v| v.parse::<f32>().ok()) {
                    let size = app.window().size().to_logical(app.window().scale_factor());
                    app.window().set_size(slint::LogicalSize::new(w, size.height));
                    resized = Some(size);
                }
            }
            return;
        }
        if t < Duration::from_millis(settle) || !HOLDS_CHAT.load(std::sync::atomic::Ordering::Relaxed) {
            // Shown after the panel's own first refreshes, then left to
            // settle at the end.
            if crate::test_chat_y() == 0.0 && t > Duration::from_secs(1) && !rows.is_empty() {
                crate::show_test_chat(&app, std::mem::take(&mut rows));
                if std::env::var_os("KORUPSI_BENCH_VIBE").is_some() {
                    crate::show_test_header(&app);
                }
                HOLDS_CHAT.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::scroll_test_chat(&app, 1.0e7);
            return;
        }
        // KORUPSI_BENCH_MODES=1: to the other mode (Lock In or Vibe) and
        // back instead of the gesture. Its chat view is built again and
        // should come back where it was, the end, not the top.
        if std::env::var_os("KORUPSI_BENCH_MODES").is_some() {
            let away = t.as_millis().saturating_sub(settle as u128);
            let home = modes.0.unwrap_or_else(|| app.get_workspace_mode());
            match modes.1 {
                0 => {
                    eprintln!("chatlog: mode {home}: {}", crate::test_chat_state());
                    modes = (Some(home), 1);
                    app.set_workspace_mode(if home == 1 { 0 } else { 1 });
                }
                1 if away > 400 => {
                    eprintln!("chatlog: away in mode {}, y {:.0}", app.get_workspace_mode(), crate::test_chat_y());
                    modes.1 = 2;
                    app.set_workspace_mode(home);
                }
                2 if away > 1200 => {
                    eprintln!("chatlog: back in mode {home}: {}", crate::test_chat_state());
                    save_shot(&app);
                    std::process::exit(0);
                }
                _ => {}
            }
            return;
        }
        // KORUPSI_BENCH_DRAG=<ms>: rows selected by a press near the
        // chat's bottom and a fast drag past its top, held there that long
        // (the view scrolls up by itself), then let go. Prints the view
        // and the selection every tick: the view should only go up.
        if let Some(hold) = std::env::var("KORUPSI_BENCH_DRAG").ok().and_then(|v| v.parse::<u128>().ok()) {
            let ms = t.as_millis().saturating_sub(settle as u128);
            let (x, y, w, h) = crate::chat_body_rect();
            let x = x + w / 2.0;
            match ms {
                0..=15 => crate::drag_test_chat(&app, (x, y + h - 60.0), Some(true)),
                16..=80 => crate::drag_test_chat(&app, (x, y + h - 60.0 - (ms as f32 - 16.0) * 8.0), None),
                _ if ms < 80 + hold => crate::drag_test_chat(&app, (x, y - 120.0), None),
                _ => {
                    crate::drag_test_chat(&app, (x, y - 120.0), Some(false));
                    eprintln!("drag: let go {} selected {:?}", crate::test_chat_state(), crate::test_chat_selection());
                    save_shot(&app);
                    std::process::exit(0);
                }
            }
            let (vy, k, _) = crate::test_chat_probe(None);
            eprintln!("drag: +{ms:>5} ms  y {vy:>9.1}  top row {k:>5}  selected, following {:?}", crate::test_chat_selection());
            if let Some(dir) = std::env::var_os("KORUPSI_BENCH_FRAMES") {
                if let Ok(shot) = app.window().take_snapshot() {
                    let mut data = format!("P6\n{} {}\n255\n", shot.width(), shot.height()).into_bytes();
                    for p in shot.as_slice() {
                        data.extend_from_slice(&[p.r, p.g, p.b]);
                    }
                    let _ = std::fs::write(std::path::Path::new(&dir).join(format!("d{ms:05}.ppm")), data);
                }
            }
            return;
        }
        if script.is_empty() && stopped.is_none() && wheeled == 0.0 {
            // A trackpad swipe up as macOS sends it (winit): the fingers
            // (Started, Moved…, Ended), then the system's momentum as a
            // second gesture (Started, Moved… slowing down, Ended).
            use i_slint_core::input::TouchPhase::*;
            let n = (up / 40.0).max(1.0) as usize;
            script.push((Started, 0.0));
            script.extend(std::iter::repeat_n((Moved, 40.0), n));
            script.push((Ended, 0.0));
            script.push((Started, 0.0));
            let mut v = 40.0f32;
            while v > 0.5 {
                script.push((Moved, v));
                v *= 0.94;
            }
            script.push((Ended, 0.0));
            script.reverse();
        }
        if let Some((phase, dy)) = script.pop() {
            use i_slint_core::input::TouchPhase::*;
            let (x, y, w, h) = crate::chat_body_rect();
            let position = i_slint_core::lengths::LogicalPoint::new(x + w / 2.0, y + h / 2.0);
            app.window().dispatch_event(slint::platform::WindowEvent::internal(i_slint_core::input::BackendMouseEvent::Wheel {
                position,
                delta_x: 0.0,
                delta_y: dy,
                phase,
            }));
            wheeled += dy;
            if phase != Moved {
                eprintln!("chatlog: {phase:?} at y {:.0}", crate::test_chat_y());
            }
            if script.is_empty() {
                eprintln!("chatlog: gesture over at y {:.0}", crate::test_chat_y());
            }
            return;
        }
        // Every move of the view after the gesture ended.
        let now_y = crate::test_chat_y();
        if (now_y - last_y).abs() > 0.5 {
            eprintln!("chatlog: +{:>5} ms after the gesture  y {last_y:.1} -> {now_y:.1}", stopped.map_or(0, |s| s.elapsed().as_millis()));
            last_y = now_y;
        }
        let stopped = *stopped.get_or_insert_with(Instant::now);
        if let Some(size) = resized.take() {
            app.window().set_size(size);
        }
        // Frames while it rests, to compare: a still view draws the same.
        if let Some(dir) = std::env::var_os("KORUPSI_BENCH_FRAMES") {
            let ms = stopped.elapsed().as_millis();
            if ms < 1500 {
                if let Ok(shot) = app.window().take_snapshot() {
                    let mut data = format!("P6\n{} {}\n255\n", shot.width(), shot.height()).into_bytes();
                    for p in shot.as_slice() {
                        data.extend_from_slice(&[p.r, p.g, p.b]);
                    }
                    let _ = std::fs::write(std::path::Path::new(&dir).join(format!("f{ms:05}.ppm")), data);
                }
            }
        }
        let (y, k, screen) = crate::test_chat_probe(watch.map(|w| w.0));
        match watch {
            None => {
                eprintln!("chatlog: resting at y {y:.0}, watching row {k} at {screen:.1}");
                watch = Some((k, screen));
            }
            Some((k, was)) if (screen - was).abs() > 0.5 => {
                eprintln!("chatlog: +{:>5} ms  row {k} moved on screen {was:.1} -> {screen:.1} (y {y:.0}) {}", stopped.elapsed().as_millis(), crate::test_chat_state());
                watch = Some((k, screen));
            }
            _ => {}
        }
        if stopped.elapsed() > Duration::from_secs(4) {
            eprintln!("chatlog: done {}", crate::test_chat_state());
            save_shot(&app);
            std::process::exit(0);
        }
    }));
    Some(timer)
}
