//! Language servers in the editor (`korupsi-lsp`): every open file a
//! server serves is opened there and kept in sync (one incremental change
//! per text version, whatever changed it), and what the servers report is
//! shown: squiggles under problems, the caret line's problem after it,
//! counts and server activity in the status bar, F8 / ⇧F8 to step through
//! problems, and the Problems list in the palette.
//!
//! Servers and their commands: `korupsi_lsp::Config`'s defaults, changed by
//! `lsp.json` in the settings folder (`{"enabled": false}` turns them off).

use korupsi_sync::LockExt;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use editor_core::manager::{self, BufferId};
use korupsi_lsp::{Config, Diagnostic, Event, Lsp, Position, Range, Severity, TextChange};
use ropey::Rope;

use crate::editor::{Editor, LineView};

struct Shared {
    lsp: Lsp,
    config: Config,
}

/// The servers, started with the app's first file a server serves; `None`
/// when they're turned off.
fn shared() -> Option<&'static Shared> {
    static SHARED: OnceLock<Option<Shared>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let text = crate::recent::settings_dir().and_then(|d| std::fs::read_to_string(d.join("lsp.json")).ok()).unwrap_or_default();
            let on = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v["enabled"].as_bool()).unwrap_or(true);
            if !on || !enabled_here() {
                return None;
            }
            let config = Config::with_overrides(&text);
            Some(Shared { lsp: Lsp::new(config.clone(), queue), config })
        })
        .as_ref()
}

/// Tests open files without starting servers (one test turns them on).
fn enabled_here() -> bool {
    !cfg!(test) || std::env::var_os("KORUPSI_TEST_LSP").is_some()
}

/// Events from the servers' threads, handled together on the UI thread.
static QUEUE: Mutex<(Vec<Event>, bool)> = Mutex::new((Vec::new(), false));

fn queue(event: Event) {
    let mut q = QUEUE.locked();
    q.0.push(event);
    if !q.1 {
        q.1 = true;
        let _ = slint::invoke_from_event_loop(drain);
    }
}

thread_local! {
    /// Problems by file, as the servers last reported them.
    static DIAGNOSTICS: RefCell<HashMap<PathBuf, Vec<Diagnostic>>> = RefCell::new(HashMap::new());
    /// What each server is doing ("Indexing 40%"), by server.
    static STATUS: RefCell<BTreeMap<String, String>> = const { RefCell::new(BTreeMap::new()) };
    /// Each buffer's text as last sent, and its version then.
    static SENT: RefCell<HashMap<BufferId, Sent>> = RefCell::new(HashMap::new());
}

struct Sent {
    path: PathBuf,
    version: Option<u64>,
    text: Rope,
}

crate::window::window_local! {
    /// Redraws the window after the servers reported (and shows a message).
    pub static REFRESH: RefCell<Option<Rc<dyn Fn(Option<String>)>>> = const { RefCell::new(None) };
    /// Applies a server's `WorkspaceEdit` in the window; whether it could.
    pub static APPLY: RefCell<Option<Rc<dyn Fn(&serde_json::Value) -> bool>>> = const { RefCell::new(None) };
}

/// Applies the queued events, then redraws every window.
fn drain() {
    let events = {
        let mut q = QUEUE.locked();
        q.1 = false;
        std::mem::take(&mut q.0)
    };
    let mut message = None;
    let mut edits = Vec::new();
    for event in events {
        match event {
            Event::Diagnostics { path, items } => DIAGNOSTICS.with(|d| {
                let mut d = d.borrow_mut();
                if items.is_empty() {
                    d.remove(&path);
                } else {
                    d.insert(path, items);
                }
            }),
            Event::Status { server, text } => STATUS.with(|s| {
                let mut s = s.borrow_mut();
                if text.is_empty() {
                    s.remove(&server);
                } else {
                    s.insert(server, text);
                }
            }),
            Event::Message(m) => message = Some(m),
            Event::ApplyEdit { edit, respond } => edits.push((edit, respond)),
        }
    }
    // A server's edits: applied in the first window that takes them.
    for (edit, respond) in edits {
        let applied = crate::open_windows().into_iter().any(|id| {
            let _w = crate::window::enter(id);
            APPLY.with(|a| a.borrow().clone()).is_some_and(|apply| apply(&edit))
        });
        respond.answer(applied);
    }
    for id in crate::open_windows() {
        let _w = crate::window::enter(id);
        let refresh = REFRESH.with(|r| r.borrow().clone());
        if let Some(refresh) = refresh {
            refresh(message.clone());
        }
    }
}

/// Opens, changes and closes documents on the servers to match the
/// editors: called after every redraw (cheap when nothing changed).
/// Host LSP servers are never started for Untrusted/Isolated workspaces.
pub fn sync<'a>(editors: impl Iterator<Item = &'a Editor>, workspace: &Path) {
    if !korupsi_plugin_sdk::trust::for_workspace(workspace).allows_host_workspace_exec() {
        return;
    }
    let Some(sh) = shared() else { return };
    SENT.with(|sent| {
        let mut sent = sent.borrow_mut();
        for e in editors {
            let (Some(id), Some(path)) = (e.id, e.path.as_ref()) else { continue };
            if sh.config.language_of(path).is_none() {
                continue;
            }
            let (version, rope) = {
                let m = manager::global().locked();
                (m.version(id), m.rope_snapshot(id))
            };
            let Some(rope) = rope else { continue };
            match sent.get_mut(&id) {
                Some(s) if s.path != *path => {
                    // Saved under another name: a new document there.
                    sh.lsp.close(&s.path);
                    sh.lsp.open(path, workspace, rope.clone());
                    *s = Sent { path: path.clone(), version, text: rope };
                }
                Some(s) if s.version != version => {
                    if let Some(change) = change_between(&s.text, &rope) {
                        sh.lsp.change(path, change, rope.clone());
                    }
                    s.version = version;
                    s.text = rope;
                }
                Some(_) => {}
                None => {
                    sh.lsp.open(path, workspace, rope.clone());
                    sent.insert(id, Sent { path: path.clone(), version, text: rope });
                }
            }
        }
        // Buffers closed (in any window): closed on the servers too.
        let m = manager::global().locked();
        sent.retain(|id, s| {
            let alive = m.rope_snapshot(*id).is_some();
            if !alive {
                sh.lsp.close(&s.path);
            }
            alive
        });
    });
}

/// A file was saved (servers check some things only then).
pub fn saved(path: &Path) {
    if !korupsi_plugin_sdk::trust::for_workspace(path).allows_host_workspace_exec() {
        return;
    }
    if let Some(sh) = shared() {
        if sh.config.language_of(path).is_some() {
            sh.lsp.save(path);
        }
    }
}

/// A request about the open file `path`, if a server serves it.
pub fn request(path: &Path, method: &str, params: serde_json::Value) -> Option<std::sync::mpsc::Receiver<Result<serde_json::Value, korupsi_lsp::LspError>>> {
    if !korupsi_plugin_sdk::trust::for_workspace(path).allows_host_workspace_exec() {
        return None;
    }
    let sh = shared()?;
    sh.config.language_of(path)?;
    Some(sh.lsp.request(path, method, params))
}

/// Stops the servers (the app quits).
pub fn stop_all() {
    if let Some(sh) = shared() {
        sh.lsp.stop_all();
    }
}

/// The change from `old` to `new` as LSP takes it (UTF-16 positions in `old`).
pub fn change_between(old: &Rope, new: &Rope) -> Option<TextChange> {
    let e = editor_core::rope_edit::between(old, new)?;
    let range = Range { start: position(old, e.start), end: position(old, e.old_end) };
    Some(TextChange { range: Some(range), text: new.byte_slice(e.start..e.new_end).to_string() })
}

/// A byte offset as an LSP position.
fn position(rope: &Rope, byte: usize) -> Position {
    let line = rope.byte_to_line(byte);
    let ch = rope.byte_to_char(byte);
    Position::new(line, rope.char_to_utf16_cu(ch) - rope.char_to_utf16_cu(rope.line_to_char(line)))
}

// ── Showing them ─────────────────────────────────────────────────────────

/// `path`'s problems, most severe first within each line.
pub fn diagnostics(path: &Path) -> Vec<Diagnostic> {
    DIAGNOSTICS.with(|d| d.borrow().get(path).cloned().unwrap_or_default())
}

/// Squiggles on the lines about to be drawn: (from cell, to cell, severity).
pub fn mark_lines(e: &Editor, lines: &mut [LineView]) {
    let Some(path) = e.path.as_deref() else { return };
    let found = diagnostics(path);
    if found.is_empty() {
        return;
    }
    let rope = e.rope();
    for line in lines.iter_mut() {
        let n = line.number as u32;
        for d in found.iter().filter(|d| d.range.start.line <= n && n <= d.range.end.line) {
            let from = if d.range.start.line == n { e.cell_at_utf16(&rope, line.number, d.range.start.character as usize) } else { 0 };
            let logical_end = line.wrap_start + line.width;
            let to = if d.range.end.line == n { e.cell_at_utf16(&rope, line.number, d.range.end.character as usize) } else { logical_end };
            // An empty range still shows: one cell (or the line's end).
            let to = if to > from { to } else { from + 1 };
            let sev = d.severity as u8;
            if line.wrap_start == 0 && line.wrap_last {
                line.squiggles.push((from, to, sev));
            } else {
                let seg_a = from.max(line.wrap_start);
                let seg_b = to.min(if line.wrap_last { to.max(logical_end) } else { logical_end });
                if seg_b > seg_a {
                    line.squiggles.push((seg_a - line.wrap_start, seg_b - line.wrap_start, sev));
                }
            }
            if line.wrap_start == 0 && (line.problem == 0 || sev < line.problem) {
                line.problem = sev;
            }
        }
    }
}

/// The most severe problem on `line` of `path`, as a short line of text.
pub fn message_at(path: &Path, line: usize) -> Option<String> {
    let found = diagnostics(path);
    let d = found.iter().filter(|d| d.range.start.line as usize <= line && line <= d.range.end.line as usize).min_by_key(|d| d.severity)?;
    let first = d.message.lines().next().unwrap_or_default();
    Some(if d.source.is_empty() { first.to_owned() } else { format!("{first}  ({})", d.source) })
}

/// The status bar's part: problem counts and what servers are doing.
pub fn summary() -> String {
    let (errors, warnings) = DIAGNOSTICS.with(|d| {
        d.borrow().values().flatten().fold((0, 0), |(e, w), d| match d.severity {
            Severity::Error => (e + 1, w),
            Severity::Warning => (e, w + 1),
            _ => (e, w),
        })
    });
    let mut parts = Vec::new();
    if errors + warnings > 0 {
        parts.push(format!("⊗ {errors}  ⚠ {warnings}"));
    }
    STATUS.with(|s| {
        for (server, text) in s.borrow().iter() {
            parts.push(format!("{server}: {text}"));
        }
    });
    parts.join("   ")
}

/// F8 / ⇧F8: the next (previous) problem after (before) the caret in the
/// file, wrapping: its line, UTF-16 column and length on its first line.
pub fn next_problem(path: &Path, caret: (usize, usize), back: bool) -> Option<(usize, usize, usize)> {
    let mut found = diagnostics(path);
    if found.is_empty() {
        return None;
    }
    found.sort_by_key(|d| d.range.start);
    let at = Position::new(caret.0, caret.1);
    let pick = if back {
        found.iter().rev().find(|d| d.range.start < at).or(found.last())
    } else {
        found.iter().find(|d| d.range.start > at).or(found.first())
    }?;
    let r = pick.range;
    let len = if r.end.line == r.start.line { (r.end.character - r.start.character) as usize } else { 0 };
    Some((r.start.line as usize, r.start.character as usize, len))
}

/// Every problem, for the Problems list: (path, line, UTF-16 column,
/// length, severity, message), errors first, then by file and line.
pub fn all_problems() -> Vec<(PathBuf, usize, usize, usize, Severity, String)> {
    let mut out: Vec<_> = DIAGNOSTICS.with(|d| {
        d.borrow()
            .iter()
            .flat_map(|(path, items)| {
                items.iter().map(move |d| {
                    let r = d.range;
                    let len = if r.end.line == r.start.line { (r.end.character - r.start.character) as usize } else { 0 };
                    let message = d.message.lines().next().unwrap_or_default().to_owned();
                    (path.clone(), r.start.line as usize, r.start.character as usize, len, d.severity, message)
                })
            })
            .collect()
    });
    out.sort_by(|a, b| (a.4, &a.0, a.1).cmp(&(b.4, &b.0, b.1)));
    out
}

/// Every problem with who found it ("rustc(E0425)"), for the Problems
/// panel and plugins (`problems_view`).
pub fn problems() -> Vec<crate::problems_view::Problem> {
    DIAGNOSTICS.with(|d| {
        d.borrow()
            .iter()
            .flat_map(|(path, items)| {
                items.iter().map(move |d| {
                    let r = d.range;
                    let len = if r.end.line == r.start.line { (r.end.character - r.start.character) as usize } else { 0 };
                    let message = d.message.lines().next().unwrap_or_default().to_owned();
                    let source = match (d.source.is_empty(), d.code.is_empty()) {
                        (false, false) => format!("{}({})", d.source, d.code),
                        (false, true) => d.source.clone(),
                        (true, false) => d.code.clone(),
                        (true, true) => String::new(),
                    };
                    (path.clone(), r.start.line as usize, r.start.character as usize, len, d.severity, message, source)
                })
            })
            .collect()
    })
}

#[cfg(test)]
pub(crate) fn set_diagnostics_for_test(path: &Path, items: Vec<Diagnostic>) {
    DIAGNOSTICS.with(|d| d.borrow_mut().insert(path.to_owned(), items));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_are_in_utf16_of_the_old_text() {
        let old = Rope::from_str("a🦀b\nxyz\n");
        let new = Rope::from_str("a🦀bc\nxyz\n");
        let c = change_between(&old, &new).unwrap();
        assert_eq!(c.range.unwrap().start, Position::new(0, 4), "the crab is two UTF-16 units");
        assert_eq!(c.text, "c");
        let c = change_between(&new, &Rope::from_str("a🦀bc\nyz\n")).unwrap();
        assert_eq!((c.range.unwrap().start, c.range.unwrap().end, c.text.as_str()), (Position::new(1, 0), Position::new(1, 1), ""));
    }

    fn diagnostic(line: u32, from: u32, to: u32, severity: Severity, message: &str) -> Diagnostic {
        Diagnostic {
            range: Range { start: Position { line, character: from }, end: Position { line, character: to } },
            severity,
            message: message.into(),
            source: "rustc".into(),
            code: String::new(),
            raw: serde_json::Value::Null,
        }
    }

    #[test]
    fn problems_show_as_squiggles_messages_and_a_list() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.rs");
        std::fs::write(&path, "fn a() {}\n\tlet x = y;\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();
        set_diagnostics_for_test(
            &path,
            vec![diagnostic(1, 9, 10, Severity::Error, "cannot find value `y`\nmore"), diagnostic(1, 5, 6, Severity::Warning, "unused variable `x`")],
        );
        let mut lines = e.visible_lines();
        mark_lines(&e, &mut lines);
        // The tab is four cells: UTF-16 column 9 is cell 12.
        assert_eq!(lines[1].squiggles, vec![(12, 13, 1), (8, 9, 2)]);
        assert!(lines[0].squiggles.is_empty());
        assert_eq!(message_at(&path, 1).as_deref(), Some("cannot find value `y`  (rustc)"), "the worst one, first line");

        // F8 from the start: the first problem, then the next, wrapping.
        assert_eq!(next_problem(&path, (0, 0), false), Some((1, 5, 1)));
        assert_eq!(next_problem(&path, (1, 5), false), Some((1, 9, 1)));
        assert_eq!(next_problem(&path, (1, 9), false), Some((1, 5, 1)));
        assert_eq!(next_problem(&path, (1, 5), true), Some((1, 9, 1)));
        let all = all_problems();
        assert_eq!(all.iter().filter(|p| p.0 == path).map(|p| p.4).collect::<Vec<_>>(), vec![Severity::Error, Severity::Warning]);
        assert!(summary().contains("⊗ 1  ⚠ 1"));
        set_diagnostics_for_test(&path, Vec::new());
        e.close();
        std::fs::remove_dir_all(&dir).ok();
    }
}
