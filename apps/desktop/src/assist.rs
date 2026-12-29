//! What language servers add while typing and pointing, as VS Code shows
//! it: the completion list under the caret (typing a word or a trigger
//! character opens it, ⌃Space too; ↑↓ pick, ↩/⇥ accept, Esc closes), hover
//! (the mouse resting on a name: its problem and the server's docs), and
//! signature help (after `(` and `,`: the function's parameters).
//!
//! Answers arrive on channels from the LSP worker and are polled on a
//! timer; one that comes after the caret moved on is dropped.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use korupsi_lsp::{Position, Range};
use serde_json::{json, Value};
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::window::{in_window, window_local};
use crate::{lsp, refresh_editor, AppWindow, CompletionRow, PopBlock, State};

/// Rows the completion list shows at once.
const ROWS: usize = 10;

type Answer = Receiver<Result<Value, korupsi_lsp::LspError>>;

struct Item {
    label: String,
    kind: u64,
    detail: String,
    filter: String,
    sort: String,
    insert: String,
    snippet: bool,
    /// `textEdit`'s range (the server says what to replace).
    range: Option<Range>,
    additional: Vec<(Range, String)>,
    raw: Value,
}

#[derive(Default)]
struct Completion {
    path: PathBuf,
    /// Where the word being completed starts (char), and its line.
    anchor: usize,
    line: usize,
    items: Vec<Item>,
    /// Indices into `items` that match what's typed, best first.
    shown: Vec<usize>,
    selected: usize,
    /// The server said the list isn't complete: ask again as typing goes on.
    incomplete: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Pop {
    Hover,
    Signature,
    /// A change against the last commit (its gutter bar was clicked), on
    /// this line: Revert, Stage.
    Change(usize),
}

#[derive(Default)]
struct Assist {
    completion: Option<Completion>,
    /// Answers being waited for: completion, hover, signature help (each
    /// with a number; a newer request makes an older answer stale).
    seq: u64,
    pop: Option<Pop>,
    /// Where the mouse rests (line, cell) and the hover shown (line, word).
    hover_at: Option<(usize, usize)>,
    hover_timer: Option<slint::Timer>,
    /// The timers polling for answers (each stops itself when answered).
    poll: Vec<Rc<slint::Timer>>,
}

window_local! {
    static ASSIST: RefCell<Assist> = RefCell::new(Assist::default());
}

fn next_seq() -> u64 {
    ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        a.seq += 1;
        a.seq
    })
}

fn current_seq() -> u64 {
    ASSIST.with(|a| a.borrow().seq)
}

/// Waits (without blocking) for `rx`, then runs `done` with the answer if
/// it's still the latest request.
fn when_answered(rx: Answer, seq: u64, done: impl Fn(Value) + 'static) {
    let timer = Rc::new(slint::Timer::default());
    let keep = Rc::downgrade(&timer);
    let started = std::time::Instant::now();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), in_window!(move || {
        let answer = match rx.try_recv() {
            Ok(a) => Some(a),
            Err(std::sync::mpsc::TryRecvError::Empty) if started.elapsed() < Duration::from_secs(10) => return,
            Err(_) => None,
        };
        if let Some(t) = keep.upgrade() {
            t.stop();
        }
        if std::env::var_os("KORUPSI_DEBUG_LSP").is_some() {
            let text = format!("{answer:?}");
            eprintln!("lsp answer #{seq} (latest #{}): {}", current_seq(), &text[..text.len().min(400)]);
        }
        if let Some(Ok(value)) = answer {
            if current_seq() == seq && !value.is_null() {
                done(value);
            }
        }
    }));
    ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        a.poll.retain(|t| t.running());
        a.poll.push(timer);
    });
}

/// Waits (without blocking) for an answer, whatever came before: `done`
/// gets it (`Err` when the server failed or took over 30 seconds).
pub fn when_answered_result(rx: Answer, done: impl FnOnce(Result<Value, String>) + 'static) {
    let timer = Rc::new(slint::Timer::default());
    let keep = Rc::downgrade(&timer);
    let started = std::time::Instant::now();
    let mut done = Some(done);
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), in_window!(move || {
        let answer = match rx.try_recv() {
            Ok(a) => a.map_err(String::from),
            Err(std::sync::mpsc::TryRecvError::Empty) if started.elapsed() < Duration::from_secs(30) => return,
            Err(_) => Err("The language server didn't answer.".into()),
        };
        if let Some(t) = keep.upgrade() {
            t.stop();
        }
        if let Some(done) = done.take() {
            done(answer);
        }
    }));
    ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        a.poll.retain(|t| t.running());
        a.poll.push(timer);
    });
}

/// As `when_answered_result`, with `None` for an error or a null answer.
pub fn when_answered_any(rx: Answer, done: impl FnOnce(Option<Value>) + 'static) {
    when_answered_result(rx, move |a| done(a.ok().filter(|v| !v.is_null())));
}

fn text_document(path: &std::path::Path, position: (usize, usize)) -> Value {
    json!({ "textDocument": { "uri": korupsi_lsp::path_to_uri(path) }, "position": { "line": position.0, "character": position.1 } })
}

// ── Completion ───────────────────────────────────────────────────────────

/// Asks for completions at the caret (`manual`: ⌃Space, shown even with
/// nothing typed).
pub fn trigger(app: &AppWindow, state: &Rc<RefCell<State>>, manual: bool) {
    let (path, pos, anchor, line) = {
        let s = state.borrow();
        let e = s.editor();
        let Some(path) = e.path.clone() else { return };
        let anchor = e.word_start();
        (path, e.lsp_position(e.cursor), anchor, e.caret().0)
    };
    let params = {
        let mut p = text_document(&path, pos);
        p["context"] = json!({ "triggerKind": 1 });
        p
    };
    if std::env::var_os("KORUPSI_DEBUG_LSP").is_some() {
        eprintln!("lsp completion asked at {pos:?} in {}", path.display());
    }
    let Some(rx) = lsp::request(&path, "textDocument/completion", params) else {
        if manual {
            app.set_status("No language server for this file".into());
        }
        return;
    };
    let seq = next_seq();
    let (weak, state) = (app.as_weak(), state.clone());
    when_answered(rx, seq, move |value| {
        let Some(app) = weak.upgrade() else { return };
        let items: Vec<Item> = match &value {
            Value::Array(a) => a.iter().filter_map(item).collect(),
            v => v["items"].as_array().map(|a| a.iter().filter_map(item).collect()).unwrap_or_default(),
        };
        {
            let s = state.borrow();
            let e = s.editor();
            // The caret left the word (or the file) meanwhile.
            if e.path.as_deref() != Some(path.as_path()) || e.caret().0 != line || e.cursor < anchor {
                return;
            }
        }
        let incomplete = value["isIncomplete"].as_bool().unwrap_or(false);
        ASSIST.with(|a| a.borrow_mut().completion = Some(Completion { path: path.clone(), anchor, line, items, incomplete, ..Default::default() }));
        refilter(&app, &state);
    });
}

fn item(v: &Value) -> Option<Item> {
    // clangd starts labels with a space (or "•": it adds an #include).
    let label = v["label"].as_str()?.trim().to_owned();
    let edit = &v["textEdit"];
    let (insert, range) = match edit["newText"].as_str() {
        Some(t) => (t.to_owned(), Range::from_json(&edit["range"]).or_else(|| Range::from_json(&edit["insert"]))),
        None => (v["insertText"].as_str().unwrap_or(&label).to_owned(), None),
    };
    let additional = v["additionalTextEdits"]
        .as_array()
        .map(|a| a.iter().filter_map(|e| Some((Range::from_json(&e["range"])?, e["newText"].as_str()?.to_owned()))).collect())
        .unwrap_or_default();
    let detail = v["labelDetails"]["description"].as_str().or(v["detail"].as_str()).unwrap_or_default();
    Some(Item {
        filter: v["filterText"].as_str().unwrap_or(&label).to_owned(),
        sort: v["sortText"].as_str().unwrap_or(&label).to_owned(),
        kind: v["kind"].as_u64().unwrap_or(0),
        detail: detail.lines().next().unwrap_or_default().to_owned(),
        snippet: v["insertTextFormat"].as_u64() == Some(2),
        label,
        insert,
        range,
        additional,
        raw: v.clone(),
    })
}

/// How well `typed` matches `candidate`: `None` when its letters aren't
/// all there in order; lower is better (a prefix, then fewer gaps).
fn score(typed: &str, candidate: &str) -> Option<usize> {
    if typed.is_empty() {
        return Some(0);
    }
    let (t, c) = (typed.to_lowercase(), candidate.to_lowercase());
    if c.starts_with(&t) {
        return Some(if candidate.starts_with(typed) { 0 } else { 1 });
    }
    let mut gaps = 0;
    let mut chars = c.chars().peekable();
    for want in t.chars() {
        loop {
            match chars.next() {
                Some(got) if got == want => break,
                Some(_) => gaps += 1,
                None => return None,
            }
        }
    }
    Some(10 + gaps)
}

/// Filters the list by what's typed since the word's start, and shows it
/// (or closes it when nothing matches).
fn refilter(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let typed = {
        let s = state.borrow();
        let anchor = ASSIST.with(|a| a.borrow().completion.as_ref().map(|c| c.anchor));
        let Some(anchor) = anchor else { return };
        s.editor().typed_since(anchor)
    };
    let empty = ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        let Some(c) = a.completion.as_mut() else { return true };
        let mut ranked: Vec<(usize, &str, usize)> = c.items.iter().enumerate().filter_map(|(i, it)| Some((score(&typed, &it.filter)?, it.sort.as_str(), i))).collect();
        ranked.sort();
        c.shown = ranked.into_iter().map(|(_, _, i)| i).take(500).collect();
        c.selected = 0;
        c.shown.is_empty()
    });
    if empty {
        close(app);
        return;
    }
    show_list(app, state);
}

fn show_list(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let s = state.borrow();
    let e = s.editor();
    ASSIST.with(|a| {
        let a = a.borrow();
        let Some(c) = a.completion.as_ref() else { return };
        // A window of rows around the selection.
        let first = c.selected.saturating_sub(ROWS - 1).min(c.shown.len().saturating_sub(ROWS));
        let rows: Vec<CompletionRow> = c.shown[first..(first + ROWS).min(c.shown.len())]
            .iter()
            .enumerate()
            .map(|(i, &at)| {
                let it = &c.items[at];
                CompletionRow { label: it.label.as_str().into(), detail: it.detail.as_str().into(), kind: kind_mark(it.kind).into(), selected: first + i == c.selected }
            })
            .collect();
        let rope = e.rope();
        let col = e.cell_at_utf16(&rope, c.line, e.lsp_position(c.anchor).1);
        app.set_completion_row(e.row_of(c.line).map_or(-1, |r| r as i32));
        app.set_completion_col(col as i32);
        app.set_completion_first(first as i32);
        app.set_completions(ModelRc::new(VecModel::from(rows)));
    });
}

/// A letter for an item's kind, as VS Code's icons.
fn kind_mark(kind: u64) -> &'static str {
    match kind {
        2 => "m",
        3 => "ƒ",
        4 => "c",
        5 => "f",
        6 => "v",
        7 => "C",
        8 => "I",
        9 => "M",
        10 => "p",
        13 => "E",
        14 => "k",
        15 => "s",
        20 => "e",
        21 => "K",
        22 => "S",
        25 => "T",
        _ => "·",
    }
}

pub fn is_open() -> bool {
    ASSIST.with(|a| a.borrow().completion.is_some())
}

/// Closes the completion list.
pub fn close(app: &AppWindow) {
    ASSIST.with(|a| a.borrow_mut().completion = None);
    if app.get_completions().row_count() > 0 {
        app.set_completions(ModelRc::default());
    }
}

/// Keys while the list is open: ↑↓ (and page keys) pick, ↩/⇥ accept, Esc
/// closes. True when the key was the list's.
pub fn key(app: &AppWindow, state: &Rc<RefCell<State>>, text: &str, modifiers: bool) -> bool {
    use slint::platform::Key;
    if !is_open() || modifiers {
        return false;
    }
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return false };
    let k = |key: Key| -> char { key.into() };
    let step = |by: isize| {
        ASSIST.with(|a| {
            if let Some(c) = a.borrow_mut().completion.as_mut() {
                let n = c.shown.len() as isize;
                c.selected = (c.selected as isize + by).rem_euclid(n.max(1)) as usize;
            }
        });
        show_list(app, state);
    };
    match c {
        _ if c == k(Key::UpArrow) => step(-1),
        _ if c == k(Key::DownArrow) => step(1),
        _ if c == k(Key::PageUp) => step(-(ROWS as isize)),
        _ if c == k(Key::PageDown) => step(ROWS as isize),
        _ if c == k(Key::Return) || c == '\n' || c == '\r' || c == k(Key::Tab) => accept(app, state, None),
        _ if c == k(Key::Escape) => close(app),
        _ => return false,
    }
    true
}

/// A row clicked: that item goes in.
pub fn pick(app: &AppWindow, state: &Rc<RefCell<State>>, row: usize) {
    let first = app.get_completion_first().max(0) as usize;
    accept(app, state, Some(first + row));
}

/// Puts the selected (or `index`th shown) item in.
fn accept(app: &AppWindow, state: &Rc<RefCell<State>>, index: Option<usize>) {
    let Some(c) = ASSIST.with(|a| a.borrow_mut().completion.take()) else { return };
    close(app);
    let Some(&at) = c.shown.get(index.unwrap_or(c.selected)) else { return };
    let mut it = c.items.into_iter().nth(at).expect("shown items exist");
    // Imports some servers only tell when asked (rust-analyzer).
    if it.additional.is_empty() && !it.raw["data"].is_null() {
        if let Some(rx) = lsp::request(&c.path, "completionItem/resolve", it.raw.clone()) {
            if let Ok(Ok(resolved)) = rx.recv_timeout(Duration::from_millis(400)) {
                if let Some(r) = item(&resolved) {
                    it.additional = r.additional;
                }
            }
        }
    }
    let mut s = state.borrow_mut();
    let e = s.editor_mut();
    let caret = e.cursor;
    let main = match it.range {
        // The server's range, to the caret (it was asked before the last keys).
        Some(r) => (e.char_at_lsp(r.start), caret.max(e.char_at_lsp(r.end))),
        None => (c.anchor, caret),
    };
    let extra = it.additional.iter().map(|(r, t)| (e.char_at_lsp(r.start), e.char_at_lsp(r.end), t.clone())).collect();
    e.apply_completion(main, &it.insert, it.snippet, extra);
    refresh_editor(app, &s);
}

/// After text was typed: the open list follows (or closes), a new one
/// opens on a word or trigger character, signature help on `(` and `,`.
pub fn typed(app: &AppWindow, state: &Rc<RefCell<State>>, text: &str) {
    hide_pop(app, Some(Pop::Hover));
    let last = text.chars().last().unwrap_or(' ');
    let word = last.is_alphanumeric() || last == '_';
    if is_open() {
        let (moved_off, incomplete) = {
            let s = state.borrow();
            let e = s.editor();
            ASSIST.with(|a| {
                let a = a.borrow();
                let c = a.completion.as_ref().expect("open");
                (e.caret().0 != c.line || e.cursor < c.anchor || e.path.as_deref() != Some(c.path.as_path()), c.incomplete)
            })
        };
        if moved_off || !word {
            close(app);
        } else if incomplete {
            return trigger(app, state, false);
        } else {
            return refilter(app, state);
        }
    }
    if word || matches!(last, '.' | ':' | '>' | '/' | '@' | '#' | '"' | '\'' | '<') {
        // `::` and `->` but not a lone `:` or `>`.
        let prev_ok = match last {
            ':' | '>' => {
                let s = state.borrow();
                let e = s.editor();
                let at = e.cursor;
                at >= 2 && matches!(e.rope().char(at - 2), ':' | '-')
            }
            _ => true,
        };
        if prev_ok {
            trigger(app, state, false);
        }
    }
    match last {
        '(' | ',' => signature(app, state),
        ')' => hide_pop(app, Some(Pop::Signature)),
        _ => {}
    }
}

/// After Backspace: the list follows what's left of the word.
pub fn deleted(app: &AppWindow, state: &Rc<RefCell<State>>) {
    if !is_open() {
        return;
    }
    let gone = {
        let s = state.borrow();
        let e = s.editor();
        ASSIST.with(|a| a.borrow().completion.as_ref().is_some_and(|c| e.cursor < c.anchor || e.caret().0 != c.line))
    };
    if gone { close(app) } else { refilter(app, state) }
}

// ── Hover and signature help ─────────────────────────────────────────────

fn hide_pop(app: &AppWindow, which: Option<Pop>) {
    let hide = ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        let hide = a.pop.is_some() && (which.is_none() || a.pop == which);
        if hide {
            a.pop = None;
        }
        hide
    });
    if hide {
        app.set_popover(ModelRc::default());
    }
}

/// Closes the list and the popovers (Escape, a click, scrolling, another tab).
pub fn hide_all(app: &AppWindow) {
    close(app);
    hide_pop(app, None);
    ASSIST.with(|a| a.borrow_mut().hover_timer = None);
}

fn show_pop(app: &AppWindow, kind: Pop, row: usize, col: usize, above: bool, blocks: Vec<PopBlock>) {
    if blocks.is_empty() {
        return;
    }
    ASSIST.with(|a| a.borrow_mut().pop = Some(kind));
    let actions: Vec<SharedString> = match kind {
        Pop::Change(_) => ["Revert", "Stage", "Close"].map(SharedString::from).to_vec(),
        _ => Vec::new(),
    };
    app.set_popover_actions(ModelRc::new(VecModel::from(actions)));
    app.set_popover_row(row as i32);
    app.set_popover_col(col as i32);
    app.set_popover_above(above);
    app.set_popover(ModelRc::new(VecModel::from(blocks)));
}

/// A change bar clicked (screen row): the change there, what it replaced
/// and what's there now, with Revert and Stage.
pub fn change_bar(app: &AppWindow, state: &Rc<RefCell<State>>, row: usize) {
    let (line, change) = {
        let s = state.borrow();
        let e = s.editor();
        let line = e.line_at_row(row);
        (line, e.change_on(line))
    };
    let Some((start, removed, added)) = change else {
        // No change there: a click beside the text puts the caret on the line.
        let mut s = state.borrow_mut();
        let col = s.editor().first_col;
        s.editor_mut().press(line, col, false);
        return refresh_editor(app, &s);
    };
    let mut diff: Vec<String> = removed.iter().map(|l| format!("- {l}")).chain(added.iter().map(|l| format!("+ {l}"))).collect();
    if diff.len() > 30 {
        let more = diff.len() - 30;
        diff.truncate(30);
        diff.push(format!("… {more} more lines"));
    }
    let what = match (removed.is_empty(), added.is_empty()) {
        (true, _) => format!("{} line{} added", added.len(), if added.len() == 1 { "" } else { "s" }),
        (_, true) => format!("{} line{} deleted", removed.len(), if removed.len() == 1 { "" } else { "s" }),
        _ => "Changed since the last commit".to_string(),
    };
    let blocks = vec![
        PopBlock { code: false, text: crate::markdown::styled(&format!("**{what}**")), plain: SharedString::new() },
        PopBlock { code: true, text: Default::default(), plain: diff.join("\n").into() },
    ];
    let row = state.borrow().editor().row_of(start).unwrap_or(row);
    hide_pop(app, None);
    show_pop(app, Pop::Change(line), row, 0, false, blocks);
}

/// A popover button: for a change, 0 Revert, 1 Stage, 2 Close.
pub fn pop_action(app: &AppWindow, state: &Rc<RefCell<State>>, index: usize) {
    let pop = ASSIST.with(|a| a.borrow().pop);
    hide_pop(app, None);
    let Some(Pop::Change(line)) = pop else { return };
    let mut s = state.borrow_mut();
    match index {
        0 => {
            s.editor_mut().go_to_line(line);
            if !s.editor_mut().revert_change() {
                s.status = "The change is gone".into();
            }
        }
        1 => {
            let Some(path) = s.editor().path.clone() else { return };
            if s.editor().is_dirty() {
                s.status = "Save the file first: staging takes the saved file".into();
            } else {
                s.status = match crate::git_gutter::stage_change_at(&path, line) {
                    Ok(()) => "Staged the change".into(),
                    Err(e) => e,
                };
            }
        }
        _ => {}
    }
    refresh_editor(app, &s);
}

/// Markdown (or plain) docs as popover blocks: code fences in the code
/// font, the rest as styled text.
fn blocks(markdown: &str) -> Vec<PopBlock> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut code: Option<String> = None;
    let flush = |text: &mut String, out: &mut Vec<PopBlock>| {
        let t = text.trim();
        if !t.is_empty() {
            out.push(PopBlock { code: false, text: crate::markdown::styled(t), plain: SharedString::new() });
        }
        text.clear();
    };
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            match code.take() {
                Some(c) => out.push(PopBlock { code: true, text: Default::default(), plain: c.trim_end().into() }),
                None => {
                    flush(&mut text, &mut out);
                    code = Some(String::new());
                }
            }
            continue;
        }
        match code.as_mut() {
            Some(c) => {
                c.push_str(line);
                c.push('\n');
            }
            None => {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    if let Some(c) = code {
        out.push(PopBlock { code: true, text: Default::default(), plain: c.trim_end().into() });
    }
    flush(&mut text, &mut out);
    // Long docs: the first blocks only.
    out.truncate(8);
    out
}

/// `contents` of a hover answer as markdown.
fn hover_markdown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(hover_markdown).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n---\n\n"),
        Value::Object(o) => match (o.get("language").and_then(Value::as_str), o.get("value").and_then(Value::as_str)) {
            (Some(lang), Some(code)) => format!("```{lang}\n{code}\n```"),
            (None, Some(text)) => text.to_owned(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// The mouse moved over the editor (screen row, cell; -1 left it): after
/// it rests a moment, the hover for the name there.
pub fn mouse_at(app: &AppWindow, state: &Rc<RefCell<State>>, row: i32, col: i32) {
    if row < 0 || col < 0 {
        ASSIST.with(|a| {
            let mut a = a.borrow_mut();
            a.hover_at = None;
            a.hover_timer = None;
        });
        hide_pop(app, Some(Pop::Hover));
        return;
    }
    let (line, cell) = {
        let s = state.borrow();
        let e = s.editor();
        (e.line_at_row(row as usize), e.first_col + col as usize)
    };
    let same = ASSIST.with(|a| a.borrow().hover_at == Some((line, cell)));
    if same {
        return;
    }
    hide_pop(app, Some(Pop::Hover));
    let timer = slint::Timer::default();
    let (weak, state) = (app.as_weak(), state.clone());
    timer.start(slint::TimerMode::SingleShot, Duration::from_millis(450), in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        hover(&app, &state, line, cell, row as usize);
    }));
    ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        a.hover_at = Some((line, cell));
        a.hover_timer = Some(timer);
    });
}

fn hover(app: &AppWindow, state: &Rc<RefCell<State>>, line: usize, cell: usize, row: usize) {
    if is_open() {
        return;
    }
    let (path, col16, problems) = {
        let s = state.borrow();
        let e = s.editor();
        let Some(path) = e.path.clone() else { return };
        let Some(col16) = e.utf16_at_cell(line, cell) else { return };
        let at = Position::new(line, col16);
        let problems: Vec<String> = lsp::diagnostics(&path)
            .into_iter()
            .filter(|d| d.range.start <= at && at <= d.range.end)
            .map(|d| {
                let mark = match d.severity {
                    korupsi_lsp::Severity::Error => "⊗",
                    korupsi_lsp::Severity::Warning => "⚠",
                    _ => "ⓘ",
                };
                let source = if d.source.is_empty() { String::new() } else { format!(" ({})", d.source) };
                format!("{mark} {}{source}", d.message)
            })
            .collect();
        (path, col16, problems)
    };
    let mut first: Vec<PopBlock> = problems.iter().map(|p| PopBlock { code: false, text: crate::markdown::styled(&escape(p)), plain: SharedString::new() }).collect();
    let Some(rx) = lsp::request(&path, "textDocument/hover", text_document(&path, (line, col16))) else {
        show_pop(app, Pop::Hover, row, cell, true, first);
        return;
    };
    let seq = next_seq();
    let (weak, problems_only) = (app.as_weak(), first.clone());
    when_answered(rx, seq, move |value| {
        let Some(app) = weak.upgrade() else { return };
        let mut all = problems_only.clone();
        all.extend(blocks(&hover_markdown(&value["contents"])));
        show_pop(&app, Pop::Hover, row, cell, true, all);
    });
    // Problems show at once; the docs join them when they come.
    if !first.is_empty() {
        show_pop(app, Pop::Hover, row, cell, true, std::mem::take(&mut first));
    }
}

/// Text shown as markdown, literally.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\`*_[]<>#|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Signature help at the caret: the call's signature, its current
/// parameter, and its docs, above the line.
pub fn signature(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (path, pos, row, cell) = {
        let s = state.borrow();
        let e = s.editor();
        let Some(path) = e.path.clone() else { return };
        let (line, cell) = e.caret();
        let Some(row) = e.row_of(line) else { return };
        (path, e.lsp_position(e.cursor), row, cell)
    };
    let Some(rx) = lsp::request(&path, "textDocument/signatureHelp", text_document(&path, pos)) else { return };
    let seq = next_seq();
    let weak = app.as_weak();
    when_answered(rx, seq, move |value| {
        let Some(app) = weak.upgrade() else { return };
        let sigs = value["signatures"].as_array().cloned().unwrap_or_default();
        let active = value["activeSignature"].as_u64().unwrap_or(0) as usize;
        let Some(sig) = sigs.get(active).or(sigs.first()) else { return hide_pop(&app, Some(Pop::Signature)) };
        let label = sig["label"].as_str().unwrap_or_default();
        let mut out = vec![PopBlock { code: true, text: Default::default(), plain: label.into() }];
        let param_index = sig["activeParameter"].as_u64().or(value["activeParameter"].as_u64()).unwrap_or(0) as usize;
        if let Some(p) = sig["parameters"].as_array().and_then(|ps| ps.get(param_index)) {
            let name = match &p["label"] {
                Value::String(s) => s.clone(),
                Value::Array(r) => {
                    let (a, b) = (r[0].as_u64().unwrap_or(0) as usize, r[1].as_u64().unwrap_or(0) as usize);
                    // UTF-16 offsets into the label.
                    let units: Vec<u16> = label.encode_utf16().collect();
                    String::from_utf16_lossy(units.get(a..b.min(units.len())).unwrap_or_default())
                }
                _ => String::new(),
            };
            if !name.is_empty() {
                let doc = hover_markdown(&p["documentation"]);
                let line = if doc.is_empty() { format!("**{}**", escape(&name)) } else { format!("**{}**: {doc}", escape(&name)) };
                out.push(PopBlock { code: false, text: crate::markdown::styled(&line), plain: SharedString::new() });
            }
        }
        out.extend(blocks(&hover_markdown(&sig["documentation"])).into_iter().take(2));
        show_pop(&app, Pop::Signature, row, cell, true, out);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_prefers_prefixes_then_fewer_gaps() {
        assert_eq!(score("has", "HashMap"), Some(1));
        assert_eq!(score("Has", "HashMap"), Some(0));
        assert_eq!(score("hm", "HashMap").map(|s| s >= 10), Some(true));
        assert!(score("hm", "HashMap") < score("hm", "HashSetMap"));
        assert_eq!(score("xyz", "HashMap"), None);
        assert_eq!(score("", "x"), Some(0));
    }

    #[test]
    fn items_read_text_edits_snippets_and_imports() {
        let v = json!({
            "label": "HashMap", "kind": 22, "detail": "std::collections", "insertTextFormat": 2,
            "textEdit": { "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 7 } }, "newText": "HashMap::new($1)" },
            "additionalTextEdits": [{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "use x;\n" }],
        });
        let it = item(&v).unwrap();
        assert!(it.snippet && it.range.is_some() && it.additional.len() == 1);
        assert_eq!(kind_mark(it.kind), "S");
        assert_eq!(hover_markdown(&json!([{ "language": "rust", "value": "fn a()" }, "docs"])), "```rust\nfn a()\n```\n\n---\n\ndocs");
        let b = blocks("```rust\nfn a()\n```\nSome *docs*.");
        assert_eq!((b.len(), b[0].code, b[0].plain.as_str()), (2, true, "fn a()"));
    }
}
