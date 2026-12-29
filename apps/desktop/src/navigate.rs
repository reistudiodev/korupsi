//! Moving around and changing code with a language server, as VS Code's
//! Go menu and refactorings: Go to Definition (⌘-click, F12; the language
//! rules' search when no server serves the file), Type Definition,
//! Implementations, Find All References (⇧F12), Rename Symbol (F2, across
//! files at once), Quick Fix (⌘.: the server's code actions), Go to Symbol
//! in File (⇧⌘O) and in Workspace (⌘T). Several places to go are offered
//! in the palette; one opens.

use korupsi_sync::LockExt;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use korupsi_lsp::{Position, Range};
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};

use crate::window::window_local;
use crate::{lsp, palette, refresh_editor, AppWindow, PaletteItem, State};

/// What the palette's text is for, instead of finding files and commands.
#[derive(Clone, Debug, PartialEq)]
pub enum Prompt {
    /// The new name for the symbol at (line, UTF-16 column) of `path`.
    Rename { path: PathBuf, at: (usize, usize) },
    /// Symbols in the workspace whose name matches (asked for as it's typed).
    WorkspaceSymbols { path: PathBuf },
}

window_local! {
    /// The code actions on offer (Quick Fix), by their palette row.
    static ACTIONS: RefCell<Vec<(PathBuf, Value)>> = const { RefCell::new(Vec::new()) };
}

/// The open file and the caret as an LSP position.
fn here(state: &Rc<RefCell<State>>) -> Option<(PathBuf, (usize, usize))> {
    let s = state.borrow();
    let e = s.editor();
    Some((e.path.clone()?, e.lsp_position(e.cursor)))
}

fn text_document(path: &Path, at: (usize, usize)) -> Value {
    json!({ "textDocument": { "uri": korupsi_lsp::path_to_uri(path) }, "position": { "line": at.0, "character": at.1 } })
}

/// A place: file, line, UTF-16 column, length on that line.
type Place = (PathBuf, usize, usize, usize);

/// `Location`, `Location[]` or `LocationLink[]` as places.
fn places(v: &Value) -> Vec<Place> {
    let one = |l: &Value| -> Option<Place> {
        let uri = l["uri"].as_str().or(l["targetUri"].as_str())?;
        let range = Range::from_json(if l["targetSelectionRange"].is_object() { &l["targetSelectionRange"] } else { &l["range"] })?;
        let len = if range.end.line == range.start.line { (range.end.character - range.start.character) as usize } else { 0 };
        Some((korupsi_lsp::uri_to_path(uri)?, range.start.line as usize, range.start.character as usize, len))
    };
    match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        Value::Object(_) => one(v).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// One place opens; several are offered in the palette with their line.
fn show_places(app: &AppWindow, state: &Rc<RefCell<State>>, what: &str, found: Vec<Place>) {
    match found.as_slice() {
        [] => app.set_status(format!("No {what} found").into()),
        [(path, line, col, len)] => crate::open_location(app, state, path, *line, *col, *len),
        many => {
            let root = state.borrow().root.clone();
            let picks = many
                .iter()
                .map(|(path, line, col, len)| {
                    let preview = line_text(state, path, *line);
                    palette::Command {
                        category: "",
                        title: format!("{}  —  {}:{}", preview.trim(), crate::sidebar::relative(&root, path), line + 1),
                        shortcut: None,
                        action: palette::Action::OpenLocation(path.clone(), *line, *col, *len),
                    }
                })
                .collect();
            open_picker(app, state, picks, &format!("{} {what}: pick one", many.len()));
        }
    }
}

fn open_picker(app: &AppWindow, state: &Rc<RefCell<State>>, picks: Vec<palette::Command>, placeholder: &str) {
    {
        let mut s = state.borrow_mut();
        s.palette_picker = Some(picks);
        s.palette_prompt = None;
    }
    app.set_palette_placeholder(placeholder.into());
    app.invoke_open_palette(SharedString::new());
}

/// A line of a file (open in a tab, else read from disk), for a list.
fn line_text(state: &Rc<RefCell<State>>, path: &Path, line: usize) -> String {
    let s = state.borrow();
    if let Some(e) = s.all_editors().find(|e| e.path.as_deref() == Some(path)) {
        let rope = e.rope();
        return if line < rope.len_lines() { rope.line(line).to_string() } else { String::new() };
    }
    std::fs::read_to_string(path).ok().and_then(|t| t.lines().nth(line).map(str::to_owned)).unwrap_or_default()
}

/// Go to Definition (and Type Definition, Implementation): the server's
/// answer; with no server (or no answer), the language rules' search.
pub fn definition(app: &AppWindow, state: &Rc<RefCell<State>>, method: &'static str) {
    let Some((path, at)) = here(state) else { return };
    let what = match method {
        "textDocument/typeDefinition" => "type definition",
        "textDocument/implementation" => "implementation",
        _ => "definition",
    };
    let Some(rx) = lsp::request(&path, method, text_document(&path, at)) else {
        if method == "textDocument/definition" {
            return crate::regex_definition(app, state);
        }
        return app.set_status("No language server for this file".into());
    };
    app.set_status(format!("Looking for the {what}…").into());
    let (weak, state) = (app.as_weak(), state.clone());
    crate::assist::when_answered_any(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        let found = answer.as_ref().map(places).unwrap_or_default();
        if found.is_empty() && method == "textDocument/definition" {
            // The server knows nothing here (still indexing?): the rules' search.
            return crate::regex_definition(&app, &state);
        }
        app.set_status(SharedString::new());
        show_places(&app, &state, what, found);
    });
}

/// Find All References (⇧F12).
pub fn references(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let Some((path, at)) = here(state) else { return };
    let mut params = text_document(&path, at);
    params["context"] = json!({ "includeDeclaration": true });
    let Some(rx) = lsp::request(&path, "textDocument/references", params) else {
        return app.set_status("No language server for this file".into());
    };
    app.set_status("Finding references…".into());
    let (weak, state) = (app.as_weak(), state.clone());
    crate::assist::when_answered_any(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        app.set_status(SharedString::new());
        let mut found = answer.as_ref().map(places).unwrap_or_default();
        found.sort();
        found.dedup();
        show_places(&app, &state, "references", found);
    });
}

// ── Rename ───────────────────────────────────────────────────────────────

/// Rename Symbol (F2): the palette asks for the new name, filled with the
/// current one.
pub fn rename(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let Some((path, at)) = here(state) else { return };
    let current = {
        let s = state.borrow();
        let e = s.editor();
        let start = e.word_start();
        let rope = e.rope();
        let mut end = e.cursor.min(rope.len_chars());
        while end < rope.len_chars() && (rope.char(end).is_alphanumeric() || rope.char(end) == '_') {
            end += 1;
        }
        rope.slice(start..end).to_string()
    };
    if lsp::request(&path, "textDocument/prepareRename", text_document(&path, at)).is_none() {
        return app.set_status("No language server for this file".into());
    }
    {
        let mut s = state.borrow_mut();
        s.palette_picker = None;
        s.palette_prompt = Some(Prompt::Rename { path, at });
    }
    app.set_palette_placeholder("New name, then Return".into());
    app.invoke_open_palette(current.into());
}

/// The palette's rows while it asks for something (`Prompt`); `None`
/// when it isn't.
pub fn prompt_rows(app: &AppWindow, state: &Rc<RefCell<State>>, query: &str) -> Option<Vec<palette::Row>> {
    let prompt = state.borrow().palette_prompt.clone()?;
    match prompt {
        Prompt::Rename { .. } => {
            let name = query.trim();
            Some(if name.is_empty() {
                Vec::new()
            } else {
                vec![palette::Row {
                    title: format!("Rename to “{name}”"),
                    detail: "in every file that uses it".into(),
                    shortcut: String::new(),
                    kind: palette::KIND_COMMAND,
                    action: palette::Action::Rename(name.to_owned()),
                }]
            })
        }
        Prompt::WorkspaceSymbols { path } => {
            workspace_symbols(app, state, &path, query.trim());
            // Until the server answers, the rows it gave last.
            Some(last_symbol_rows())
        }
    }
}

/// Renames the symbol the prompt was opened on.
pub fn rename_to(app: &AppWindow, state: &Rc<RefCell<State>>, name: &str) {
    let Some(Prompt::Rename { path, at }) = state.borrow_mut().palette_prompt.take() else { return };
    let mut params = text_document(&path, at);
    params["newName"] = json!(name);
    let Some(rx) = lsp::request(&path, "textDocument/rename", params) else { return };
    app.set_status("Renaming…".into());
    let (weak, state, name) = (app.as_weak(), state.clone(), name.to_owned());
    crate::assist::when_answered_result(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        let status = match answer {
            Ok(edit) if !edit.is_null() => {
                let files = edit_summary(&edit);
                // Other files change too: say which before touching them.
                if files.len() > 1 {
                    let root = state.borrow().root.clone();
                    let total: usize = files.iter().map(|f| f.1).sum();
                    let list: Vec<String> = files.iter().take(12).map(|(p, n)| format!("• {} ({n})", crate::sidebar::relative(&root, p))).collect();
                    let more = if files.len() > 12 { format!("\n…and {} more", files.len() - 12) } else { String::new() };
                    let text = format!("{total} changes in {} files:\n{}{more}\n\nFiles open in a tab can be undone there; the others are changed on disk.", files.len(), list.join("\n"));
                    let (weak, state, name) = (app.as_weak(), state.clone(), name.clone());
                    crate::dialog::ask(&app, crate::dialog::Level::Info, &format!("Rename to “{name}”?"), &text, &["Rename", "Cancel"], move |choice| {
                        let Some(app) = weak.upgrade() else { return };
                        if choice == Some(0) {
                            finish_rename(&app, &state, &name, &edit);
                        }
                    });
                    return;
                }
                return finish_rename(&app, &state, &name, &edit);
            }
            Ok(_) => "Nothing to rename here".into(),
            Err(e) => format!("Can't rename: {e}"),
        };
        let mut s = state.borrow_mut();
        s.status = status;
        refresh_editor(&app, &s);
    });
}

fn finish_rename(app: &AppWindow, state: &Rc<RefCell<State>>, name: &str, edit: &Value) {
    let status = match apply_workspace_edit(state, edit) {
        Ok(files) => format!("Renamed to “{name}” in {files} file{}", if files == 1 { "" } else { "s" }),
        Err(e) => format!("Rename failed: {e}"),
    };
    let mut s = state.borrow_mut();
    s.status = status;
    refresh_editor(app, &s);
}

/// The files a `WorkspaceEdit` changes and how many edits each gets
/// (a created or renamed file counts one), in the order it lists them.
fn edit_summary(edit: &Value) -> Vec<(PathBuf, usize)> {
    let mut out: Vec<(PathBuf, usize)> = Vec::new();
    let mut add = |uri: &str, n: usize| {
        let Some(path) = korupsi_lsp::uri_to_path(uri) else { return };
        match out.iter_mut().find(|(p, _)| *p == path) {
            Some((_, m)) => *m += n,
            None => out.push((path, n)),
        }
    };
    if let Some(changes) = edit["documentChanges"].as_array() {
        for c in changes {
            match c["kind"].as_str() {
                Some(_) => add(c["uri"].as_str().or(c["newUri"].as_str()).unwrap_or_default(), 1),
                None => add(c["textDocument"]["uri"].as_str().unwrap_or_default(), c["edits"].as_array().map_or(0, Vec::len)),
            }
        }
    } else if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            add(uri, edits.as_array().map_or(0, Vec::len));
        }
    }
    out
}

// ── Code actions ─────────────────────────────────────────────────────────

/// Quick Fix (⌘.): the server's fixes and refactorings for the selection
/// (or the caret) and the problems there, in the palette.
pub fn code_actions(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (path, range) = {
        let s = state.borrow();
        let e = s.editor();
        let Some(path) = e.path.clone() else { return };
        let (a, b) = e.selection().unwrap_or((e.cursor, e.cursor));
        let (sa, sb) = (e.lsp_position(a), e.lsp_position(b));
        (path, Range { start: Position::new(sa.0, sa.1), end: Position::new(sb.0, sb.1) })
    };
    // The problems the range touches go along: their fixes come first.
    let diagnostics: Vec<Value> = lsp::diagnostics(&path)
        .into_iter()
        .filter(|d| d.range.start <= range.end && range.start <= d.range.end)
        .map(|d| d.raw)
        .collect();
    let params = json!({
        "textDocument": { "uri": korupsi_lsp::path_to_uri(&path) },
        "range": range.to_json(),
        "context": { "diagnostics": diagnostics, "triggerKind": 1 },
    });
    let Some(rx) = lsp::request(&path, "textDocument/codeAction", params) else {
        return app.set_status("No language server for this file".into());
    };
    let (weak, state) = (app.as_weak(), state.clone());
    crate::assist::when_answered_any(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        let mut actions: Vec<Value> = answer.and_then(|a| a.as_array().cloned()).unwrap_or_default();
        // Preferred fixes, then other quick fixes, then the rest.
        actions.sort_by_key(|a| (!a["isPreferred"].as_bool().unwrap_or(false), !a["kind"].as_str().unwrap_or_default().starts_with("quickfix")));
        actions.retain(|a| a["disabled"].is_null());
        if actions.is_empty() {
            return app.set_status("No code actions here".into());
        }
        let picks = actions
            .iter()
            .enumerate()
            .map(|(i, a)| palette::Command {
                category: "",
                title: a["title"].as_str().unwrap_or("(untitled)").to_owned(),
                shortcut: a["kind"].as_str().filter(|k| !k.is_empty()).map(|k| k.split('.').next().unwrap_or(k).to_owned()),
                action: palette::Action::QuickFix(i),
            })
            .collect();
        ACTIONS.with(|c| *c.borrow_mut() = actions.into_iter().map(|a| (path.clone(), a)).collect());
        open_picker(&app, &state, picks, "Quick Fix: pick one");
    });
}

/// Runs the code action picked: its edit, then its command (the server
/// may send more edits for it, `workspace/applyEdit`).
pub fn run_code_action(app: &AppWindow, state: &Rc<RefCell<State>>, index: usize) {
    let Some((path, mut action)) = ACTIONS.with(|c| c.borrow().get(index).cloned()) else { return };
    // Its edit may only come when asked for (`codeAction/resolve`).
    if action["edit"].is_null() && action["command"].is_null() || action["edit"].is_null() && !action["data"].is_null() {
        if let Some(rx) = lsp::request(&path, "codeAction/resolve", action.clone()) {
            if let Ok(Ok(resolved)) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
                action = resolved;
            }
        }
    }
    let mut status = String::new();
    if action["edit"].is_object() {
        if let Err(e) = apply_workspace_edit(state, &action["edit"]) {
            status = format!("The fix failed: {e}");
        }
    }
    // A Command, or a CodeAction with one.
    let command = if action["command"].is_object() { action["command"].clone() } else if action["command"].is_string() { action.clone() } else { Value::Null };
    if command.is_object() {
        let params = json!({ "command": command["command"], "arguments": command.get("arguments").cloned().unwrap_or(json!([])) });
        let _ = lsp::request(&path, "workspace/executeCommand", params);
    }
    let mut s = state.borrow_mut();
    if !status.is_empty() {
        s.status = status;
    }
    refresh_editor(app, &s);
}

// ── Symbols ──────────────────────────────────────────────────────────────

/// Go to Symbol in File (⇧⌘O): the file's outline in the palette.
pub fn document_symbols(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let Some((path, _)) = here(state) else { return };
    let params = json!({ "textDocument": { "uri": korupsi_lsp::path_to_uri(&path) } });
    let Some(rx) = lsp::request(&path, "textDocument/documentSymbol", params) else {
        return app.set_status("No language server for this file".into());
    };
    let (weak, state) = (app.as_weak(), state.clone());
    crate::assist::when_answered_any(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        let mut rows = Vec::new();
        if let Some(list) = answer.as_ref().and_then(Value::as_array) {
            outline(list, &path, 0, &mut rows);
        }
        if rows.is_empty() {
            return app.set_status("No symbols in this file".into());
        }
        let n = rows.len();
        open_picker(&app, &state, rows, &format!("{n} symbols: type to filter"));
    });
}

/// `DocumentSymbol[]` (nested) or `SymbolInformation[]` as palette rows,
/// children indented under their parent.
fn outline(list: &[Value], path: &Path, depth: usize, out: &mut Vec<palette::Command>) {
    for sym in list {
        let name = sym["name"].as_str().unwrap_or_default();
        let range = Range::from_json(&sym["selectionRange"]).or_else(|| Range::from_json(&sym["location"]["range"]));
        let Some(r) = range else { continue };
        let len = if r.end.line == r.start.line { (r.end.character - r.start.character) as usize } else { 0 };
        let detail = sym["detail"].as_str().unwrap_or_default();
        out.push(palette::Command {
            category: "",
            title: format!("{}{} {name}{}", "    ".repeat(depth), symbol_mark(sym["kind"].as_u64().unwrap_or(0)), if detail.is_empty() { String::new() } else { format!("  {detail}") }),
            shortcut: Some(format!(":{}", r.start.line + 1)),
            action: palette::Action::OpenLocation(path.to_owned(), r.start.line as usize, r.start.character as usize, len),
        });
        if let Some(children) = sym["children"].as_array() {
            outline(children, path, depth + 1, out);
        }
    }
}

/// A mark for a symbol kind (LSP `SymbolKind`).
fn symbol_mark(kind: u64) -> &'static str {
    match kind {
        2..=4 => "◫",
        5 | 23 => "C",
        6 | 9 | 12 => "ƒ",
        7 | 8 => "▪",
        10 => "E",
        11 => "I",
        13 | 14 => "v",
        22 => "e",
        26 => "T",
        _ => "·",
    }
}

window_local! {
    /// The workspace symbols last answered, and for which query.
    static SYMBOLS: RefCell<(String, Vec<palette::Row>, u64)> = RefCell::new((String::new(), Vec::new(), 0));
}

fn last_symbol_rows() -> Vec<palette::Row> {
    SYMBOLS.with(|s| s.borrow().1.clone())
}

/// Go to Symbol in Workspace (⌘T): the palette asks the server as the
/// name is typed.
pub fn open_workspace_symbols(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let path = {
        let s = state.borrow();
        s.editor().path.clone().or_else(|| s.all_editors().find_map(|e| e.path.clone()))
    };
    let Some(path) = path.filter(|p| lsp::request(p, "workspace/symbol", json!({ "query": "" })).is_some()) else {
        return app.set_status("Open a file a language server serves first".into());
    };
    SYMBOLS.with(|s| *s.borrow_mut() = (String::new(), Vec::new(), 0));
    {
        let mut s = state.borrow_mut();
        s.palette_picker = None;
        s.palette_prompt = Some(Prompt::WorkspaceSymbols { path });
    }
    app.set_palette_placeholder("Symbol name".into());
    app.invoke_open_palette(SharedString::new());
}

fn workspace_symbols(app: &AppWindow, state: &Rc<RefCell<State>>, path: &Path, query: &str) {
    let seq = SYMBOLS.with(|s| {
        let mut s = s.borrow_mut();
        if s.0 == query && s.2 > 0 {
            return None;
        }
        s.0 = query.to_owned();
        s.2 += 1;
        Some(s.2)
    });
    let Some(seq) = seq else { return };
    let Some(rx) = lsp::request(path, "workspace/symbol", json!({ "query": query })) else { return };
    let (weak, state) = (app.as_weak(), state.clone());
    let root = state.borrow().root.clone();
    crate::assist::when_answered_any(rx, move |answer| {
        let Some(app) = weak.upgrade() else { return };
        if SYMBOLS.with(|s| s.borrow().2) != seq {
            return;
        }
        let rows: Vec<palette::Row> = answer
            .and_then(|a| a.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .take(200)
            .filter_map(|sym| {
                let place = places(&sym["location"]).into_iter().next()?;
                let container = sym["containerName"].as_str().unwrap_or_default();
                Some(palette::Row {
                    title: format!("{} {}", symbol_mark(sym["kind"].as_u64().unwrap_or(0)), sym["name"].as_str().unwrap_or_default()),
                    detail: format!("{}{}:{}", if container.is_empty() { String::new() } else { format!("{container}  ·  ") }, crate::sidebar::relative(&root, &place.0), place.1 + 1),
                    shortcut: String::new(),
                    kind: palette::KIND_COMMAND,
                    action: palette::Action::OpenLocation(place.0, place.1, place.2, place.3),
                })
            })
            .collect();
        SYMBOLS.with(|s| s.borrow_mut().1 = rows.clone());
        show_rows(&app, &state, rows);
    });
}

/// Puts rows in the open palette.
fn show_rows(app: &AppWindow, state: &Rc<RefCell<State>>, rows: Vec<palette::Row>) {
    let items: Vec<PaletteItem> = rows
        .iter()
        .map(|r| PaletteItem { title: r.title.as_str().into(), detail: r.detail.as_str().into(), shortcut: r.shortcut.as_str().into(), kind: r.kind })
        .collect();
    state.borrow_mut().palette_actions = rows.into_iter().map(|r| r.action).collect();
    app.set_palette_items(ModelRc::new(VecModel::from(items)));
}

// ── Breadcrumbs ──────────────────────────────────────────────────────────

/// A symbol of the open file: its range (lines) and name, with its
/// children inside it.
struct Crumb {
    first: usize,
    last: usize,
    name: String,
    children: Vec<Crumb>,
}

#[derive(Default)]
struct Crumbs {
    /// The file and text version the outline is for.
    for_doc: Option<(PathBuf, Option<u64>)>,
    outline: Vec<Crumb>,
    /// When it was last asked for (once in a while while typing).
    asked: Option<(PathBuf, Option<u64>, std::time::Instant)>,
}

window_local! {
    static CRUMBS: RefCell<Crumbs> = RefCell::new(Crumbs::default());
}

fn crumbs_of(list: &[Value]) -> Vec<Crumb> {
    list.iter()
        .filter_map(|sym| {
            let r = Range::from_json(&sym["range"]).or_else(|| Range::from_json(&sym["location"]["range"]))?;
            Some(Crumb {
                first: r.start.line as usize,
                last: r.end.line as usize,
                name: sym["name"].as_str().unwrap_or_default().to_owned(),
                children: sym["children"].as_array().map(|c| crumbs_of(c)).unwrap_or_default(),
            })
        })
        .collect()
}

/// The symbols around `line`, outermost first ("impl Foo › fn bar").
fn path_at(outline: &[Crumb], line: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut level = outline;
    while let Some(c) = level.iter().find(|c| c.first <= line && line <= c.last) {
        out.push(c.name.clone());
        level = &c.children;
    }
    out
}

/// The breadcrumb for the caret ("Foo › bar"), from the file's outline;
/// asks the server for a new outline when the text changed (at most every
/// half second). Empty when there's none.
pub fn breadcrumb(s: &State) -> String {
    let e = s.editor();
    let (Some(path), Some(id)) = (e.path.clone(), e.id) else { return String::new() };
    let version = editor_core::manager::global().locked().version(id);
    let line = e.caret().0;
    let (current, ask) = CRUMBS.with(|c| {
        let c = c.borrow();
        let current = c.for_doc.as_ref().is_some_and(|(p, _)| *p == path);
        let fresh = c.for_doc.as_ref() == Some(&(path.clone(), version));
        let recently = c.asked.as_ref().is_some_and(|(p, v, at)| *p == path && (*v == version || at.elapsed() < std::time::Duration::from_millis(500)));
        (if current { path_at(&c.outline, line).join(" › ") } else { Default::default() }, !fresh && !recently)
    });
    if ask {
        let params = json!({ "textDocument": { "uri": korupsi_lsp::path_to_uri(&path) } });
        if let Some(rx) = lsp::request(&path, "textDocument/documentSymbol", params) {
            CRUMBS.with(|c| c.borrow_mut().asked = Some((path.clone(), version, std::time::Instant::now())));
            crate::assist::when_answered_any(rx, move |answer| {
                let outline = answer.as_ref().and_then(Value::as_array).map(|l| crumbs_of(l)).unwrap_or_default();
                CRUMBS.with(|c| {
                    let mut c = c.borrow_mut();
                    c.for_doc = Some((path, version));
                    c.outline = outline;
                });
                // Shown with the next redraw: ask for one now.
                let refresh = lsp::REFRESH.with(|r| r.borrow().clone());
                if let Some(refresh) = refresh {
                    refresh(None);
                }
            });
        }
    }
    current
}

// ── Workspace edits ──────────────────────────────────────────────────────

/// Applies a `WorkspaceEdit`: a file open in a tab is edited there (one
/// Undo step), any other is rewritten on disk (atomically); created and
/// renamed files too. Returns how many files changed.
pub fn apply_workspace_edit(state: &Rc<RefCell<State>>, edit: &Value) -> Result<usize, String> {
    let mut by_file: Vec<(PathBuf, Vec<(Range, String)>)> = Vec::new();
    let mut add = |uri: &str, edits: &Value| {
        let Some(path) = korupsi_lsp::uri_to_path(uri) else { return };
        let list: Vec<(Range, String)> = edits
            .as_array()
            .map(|a| a.iter().filter_map(|e| Some((Range::from_json(&e["range"])?, e["newText"].as_str()?.to_owned()))).collect())
            .unwrap_or_default();
        match by_file.iter_mut().find(|(p, _)| *p == path) {
            Some((_, l)) => l.extend(list),
            None => by_file.push((path, list)),
        }
    };
    let mut files_ops = Vec::new();
    if let Some(changes) = edit["documentChanges"].as_array() {
        for c in changes {
            match c["kind"].as_str() {
                Some(_) => files_ops.push(c.clone()),
                None => add(c["textDocument"]["uri"].as_str().unwrap_or_default(), &c["edits"]),
            }
        }
    } else if let Some(changes) = edit["changes"].as_object() {
        for (uri, edits) in changes {
            add(uri, edits);
        }
    }
    // Files made or moved first: edits may be for the new ones.
    for op in &files_ops {
        let path = |k: &str| op[k].as_str().and_then(korupsi_lsp::uri_to_path);
        match op["kind"].as_str() {
            Some("create") => {
                if let Some(p) = path("uri").filter(|p| !p.exists()) {
                    if let Some(dir) = p.parent() {
                        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                    }
                    std::fs::write(&p, "").map_err(|e| e.to_string())?;
                }
            }
            Some("rename") => {
                if let (Some(from), Some(to)) = (path("oldUri"), path("newUri")) {
                    std::fs::rename(&from, &to).map_err(|e| e.to_string())?;
                    for e in state.borrow_mut().all_editors_mut() {
                        e.moved(&from, &to);
                    }
                }
            }
            // Deleting files from a refactoring: left to the user.
            _ => {}
        }
    }
    let mut changed = 0;
    for (path, edits) in by_file {
        if edits.is_empty() {
            continue;
        }
        // Every tab showing it (both panes share one buffer: edit one).
        let open = {
            let mut s = state.borrow_mut();
            let found = s.all_editors_mut().find(|e| e.path.as_deref() == Some(path.as_path()));
            let open = found.is_some();
            if let Some(e) = found {
                e.apply_lsp_edits(&edits);
            }
            open
        };
        if !open {
            write_edits(&path, &edits)?;
        }
        changed += 1;
    }
    Ok(changed)
}

/// Edits applied to a file that isn't open: read, changed, written to a
/// temporary file beside it and moved over it.
fn write_edits(path: &Path, edits: &[(Range, String)]) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rope = ropey::Rope::from_str(&text);
    let char_at = |rope: &ropey::Rope, p: Position| {
        let line = (p.line as usize).min(rope.len_lines().saturating_sub(1));
        let base = rope.char_to_utf16_cu(rope.line_to_char(line));
        rope.utf16_cu_to_char((base + p.character as usize).min(rope.len_utf16_cu()))
    };
    let mut chars: Vec<(usize, usize, &str)> = edits.iter().map(|(r, t)| (char_at(&rope, r.start), char_at(&rope, r.end), t.as_str())).collect();
    chars.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    for (a, b, t) in chars {
        rope.remove(a..b);
        rope.insert(a, t);
    }
    let tmp = path.with_extension(format!("{}.korupsi-tmp", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    std::fs::write(&tmp, rope.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_and_links_read_as_places() {
        let loc = json!({ "uri": "file:///a/b.rs", "range": { "start": { "line": 3, "character": 4 }, "end": { "line": 3, "character": 9 } } });
        assert_eq!(places(&loc), vec![(PathBuf::from("/a/b.rs"), 3, 4, 5)]);
        let link = json!([{ "targetUri": "file:///c.ts", "targetRange": { "start": { "line": 0, "character": 0 }, "end": { "line": 9, "character": 1 } },
                            "targetSelectionRange": { "start": { "line": 2, "character": 6 }, "end": { "line": 2, "character": 9 } } }]);
        assert_eq!(places(&link), vec![(PathBuf::from("/c.ts"), 2, 6, 3)]);
        assert!(places(&Value::Null).is_empty());
    }

    #[test]
    fn breadcrumbs_follow_nesting() {
        let list = json!([{ "name": "Foo", "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 9, "character": 1 } },
            "children": [{ "name": "bar", "range": { "start": { "line": 2, "character": 4 }, "end": { "line": 4, "character": 5 } }, "children": [] }] }]);
        let outline = crumbs_of(list.as_array().unwrap());
        assert_eq!(path_at(&outline, 3), vec!["Foo", "bar"]);
        assert_eq!(path_at(&outline, 7), vec!["Foo"]);
        assert!(path_at(&outline, 12).is_empty());
    }

    #[test]
    fn rename_summary_counts_edits_per_file() {
        let edit = json!({ "changes": {
            "file:///w/a.rs": [{ "range": {}, "newText": "x" }, { "range": {}, "newText": "x" }],
            "file:///w/b.rs": [{ "range": {}, "newText": "x" }],
        }});
        let mut got = edit_summary(&edit);
        got.sort();
        assert_eq!(got, vec![(PathBuf::from("/w/a.rs"), 2), (PathBuf::from("/w/b.rs"), 1)]);
        let doc = json!({ "documentChanges": [
            { "textDocument": { "uri": "file:///w/a.rs" }, "edits": [{}, {}, {}] },
            { "kind": "rename", "oldUri": "file:///w/a.rs", "newUri": "file:///w/c.rs" },
        ]});
        assert_eq!(edit_summary(&doc), vec![(PathBuf::from("/w/a.rs"), 3), (PathBuf::from("/w/c.rs"), 1)]);
    }

    #[test]
    fn a_closed_file_is_edited_on_disk() {
        let dir = std::env::temp_dir().join(format!("korupsi-nav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("x.rs");
        std::fs::write(&file, "fn old() {}\nfn main() { old(); }\n").unwrap();
        let r = |l: u32, a: u32, b: u32| Range { start: Position { line: l, character: a }, end: Position { line: l, character: b } };
        write_edits(&file, &[(r(0, 3, 6), "new".into()), (r(1, 12, 15), "new".into())]).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn new() {}\nfn main() { new(); }\n");
        std::fs::remove_dir_all(&dir).ok();
    }
}
