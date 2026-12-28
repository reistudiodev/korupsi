//! Plugins' `editor:request`s, as `Plugins/PluginEditorAPI.swift`: open a
//! file, read the active file and selection, choose files, confirm, and
//! review a proposed change (accept all, some hunks, or none). Positions
//! are LSP-style: 0-based line, UTF-16 column. Each request is checked
//! against the editor access the user allowed in this folder.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor_core::diff::{Layout, LineDiff, RowKind};
use korupsi_plugin_client::EditorAccess;
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};

use crate::{plugins, refresh_editor, AppWindow, DiffLine, State};

/// A proposed change waiting for the user.
pub struct Review {
    instance: String,
    id: Value,
    path: PathBuf,
    title: String,
    proposed: String,
    apply: bool,
    read_only: bool,
    always_option: Option<String>,
    diff: LineDiff,
    /// Hunks the user unticked.
    rejected: BTreeSet<usize>,
}

crate::window::window_local! {
    /// The review shown, then the ones waiting their turn.
    static REVIEWS: RefCell<Vec<Review>> = const { RefCell::new(Vec::new()) };
}

pub fn handle(app: &AppWindow, state: &Rc<RefCell<State>>, instance: String, params: Value) {
    let id = params["id"].clone();
    let method = params["method"].as_str().or(params["action"].as_str()).unwrap_or_default().to_owned();
    let args = params["params"].clone();
    let reply = |result: Result<Value, String>| plugins::with(|p| p.reply(&instance, &id, result));

    // Only the plugin shown in the panel, with the access it was allowed.
    let (shown, title, grants) = plugins::with(|p| match p.panel.as_ref() {
        Some(panel) => (panel.instance == instance, panel.title.clone(), panel.grants),
        None => (false, String::new(), Default::default()),
    });
    if !shown {
        return reply(Err("Only the plugin shown in the panel can use the editor.".into()));
    }
    let needs_edit = matches!(method.as_str(), "editor/showDiff" | "editor/save");
    let allowed = match grants.editor {
        EditorAccess::Edit => true,
        EditorAccess::Read => !needs_edit,
        EditorAccess::None => false,
    };
    if !allowed {
        let level = if needs_edit { "edit" } else { "read" };
        return reply(Err(format!("{title} wasn’t allowed editor access “{level}” in this folder.")));
    }
    let root = state.borrow().root.clone();

    match method.as_str() {
        "editor/openFile" => {
            let Some(path) = workspace_file(&root, &args["path"]) else { return reply(Err(path_error(&args["path"]))) };
            // A file in the isolated container: Vibe's review sheet shows
            // it against its last commit; Lock In's editor opens it there.
            if let Some(rel) = crate::workspace_fs::parse_iso_virtual_path(&path) {
                if crate::current_mode(app) == crate::WorkspaceMode::Vibe {
                    crate::review_container_file(app, &root, &rel);
                    return reply(Ok(Value::Null));
                }
            }
            // Vibe has no editor on screen: the file shows in the review sheet.
            if crate::current_mode(app) == crate::WorkspaceMode::Vibe && path.is_file() {
                crate::review_linked_file(app, &root, &path);
                return reply(Ok(Value::Null));
            }
            let mut s = state.borrow_mut();
            s.open_file(&path);
            if let Some(line) = args["line"].as_u64() {
                s.editor_mut().go_to_line(line as usize);
            }
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            refresh_editor(app, &s);
            reply(Ok(Value::Null));
        }
        "editor/activeFile" => {
            let s = state.borrow();
            let e = s.editor();
            let Some(path) = e.path.clone() else { return reply(Ok(Value::Null)) };
            let mut file = json!({
                "path": path.to_string_lossy(),
                "relativePath": crate::sidebar::relative(&root, &path),
                "dirty": e.is_dirty(),
            });
            if let Some((a, b)) = e.selection() {
                let pos = |at| {
                    let (line, character) = e.lsp_position(at);
                    json!({ "line": line, "character": character })
                };
                file["selection"] = json!({ "start": pos(a), "end": pos(b), "text": e.selected_text().unwrap_or_default() });
            }
            if args["includeText"].as_bool() == Some(true) {
                file["text"] = Value::String(e.rope().to_string());
            }
            reply(Ok(file));
        }
        "editor/chooseFiles" => {
            let mut dialog = rfd::FileDialog::new().set_directory(&root).set_title(format!("{title} asks you to choose files"));
            if args["images"].as_bool() == Some(true) {
                dialog = dialog.add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp", "heic", "bmp", "tiff"]);
            }
            let picked: Vec<PathBuf> = if args["folders"].as_bool() == Some(true) {
                dialog.pick_folders().unwrap_or_default()
            } else if args["multiple"].as_bool() == Some(true) {
                dialog.pick_files().unwrap_or_default()
            } else {
                dialog.pick_file().into_iter().collect()
            };
            let paths: Vec<String> = picked.iter().map(|p| p.to_string_lossy().into_owned()).collect();
            reply(Ok(json!({ "paths": paths })));
        }
        // Copy actions of plugins on Windows and Linux (macOS ones run
        // pbcopy): onto this app's clipboard.
        "editor/setClipboard" => {
            let text = args["text"].as_str().unwrap_or_default().to_owned();
            let done = state.borrow_mut().clipboard.as_mut().map(|cb| cb.set_text(text).map_err(|e| e.to_string()));
            reply(match done {
                Some(Ok(())) => Ok(Value::Null),
                Some(Err(e)) => Err(e),
                None => Err("There's no clipboard here.".into()),
            });
        }
        "editor/confirm" => {
            let buttons: Vec<String> = args["buttons"]
                .as_array()
                .map(|b| b.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                .filter(|b: &Vec<String>| !b.is_empty())
                .unwrap_or_else(|| vec!["OK".into(), "Cancel".into()]);
            let level = match args["style"].as_str() {
                Some("warning") => crate::dialog::Level::Warning,
                Some("critical") => crate::dialog::Level::Error,
                _ => crate::dialog::Level::Info,
            };
            // A native alert has room for up to three buttons.
            let shown: Vec<String> = buttons.iter().take(3).cloned().collect();
            let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
            let (title, message) = (args["title"].as_str().unwrap_or("Confirm"), args["message"].as_str().unwrap_or_default());
            let (instance, id) = (instance.to_owned(), id.clone());
            crate::dialog::ask(app, level, title, message, &shown, move |picked| {
                let choice = picked.and_then(|i| buttons.get(i).cloned()).unwrap_or_else(|| "Cancel".into());
                let index = buttons.iter().position(|b| *b == choice).map_or(-1, |i| i as i64);
                plugins::with(|p| p.reply(&instance, &id, Ok(json!({ "choice": choice, "index": index }))));
            });
        }
        "editor/showDiff" => {
            let Some(path) = workspace_file(&root, &args["path"]) else { return reply(Err(path_error(&args["path"]))) };
            let Some(proposed) = args["proposed"].as_str().map(str::to_owned) else {
                return reply(Err("editor/showDiff needs \"proposed\" text.".into()));
            };
            // The text as the editor has it (unsaved edits too), else the file.
            let original = args["original"].as_str().map(str::to_owned).unwrap_or_else(|| {
                let s = state.borrow();
                s.editors
                    .iter()
                    .find(|e| e.path.as_deref() == Some(path.as_path()))
                    .map(|e| e.rope().to_string())
                    .or_else(|| std::fs::read_to_string(&path).ok())
                    .unwrap_or_default()
            });
            let diff = LineDiff::new(original.into_bytes(), proposed.clone().into_bytes());
            let review = Review {
                instance,
                id,
                path,
                title: args["title"].as_str().unwrap_or("Review Changes").to_owned(),
                proposed,
                apply: args["apply"].as_bool().unwrap_or(false),
                read_only: args["readOnly"].as_bool().unwrap_or(false),
                always_option: args["alwaysOption"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                diff,
                rejected: BTreeSet::new(),
            };
            let first = REVIEWS.with(|r| {
                let mut r = r.borrow_mut();
                r.push(review);
                r.len() == 1
            });
            if first {
                show_review(app, &root);
            }
        }
        "editor/showDiffs" => {
            // Several files to look at (no answer to give but "shown"): the
            // review sheet, its file tree on the left.
            let files = args["files"].as_array().cloned().unwrap_or_default();
            if files.is_empty() {
                return reply(Err("editor/showDiffs needs \"files\".".into()));
            }
            let mut texts = Vec::new();
            for f in &files {
                let Some(path) = workspace_file(&root, &f["path"]) else { return reply(Err(path_error(&f["path"]))) };
                let rel = crate::workspace_fs::parse_iso_virtual_path(&path)
                    .unwrap_or_else(|| path.strip_prefix(&root).map_or_else(|_| path.to_string_lossy().into_owned(), |p| p.to_string_lossy().into_owned()));
                let (before, after) = (f["original"].as_str().unwrap_or_default(), f["proposed"].as_str().unwrap_or_default());
                texts.push((rel, before.to_owned(), after.to_owned()));
            }
            let shown = texts.len();
            crate::open_review_texts(app, &root, args["title"].as_str().unwrap_or("Changes"), texts);
            reply(Ok(json!({ "shown": shown })));
        }
        "editor/terminalText" => {
            let text = crate::active_terminal().and_then(editor_core::terminal::snapshot).map(|snap| {
                let line = |runs: &Vec<crate::terminal::Run>| {
                    let mut out = String::new();
                    for r in runs {
                        let at = out.chars().count();
                        out.extend(std::iter::repeat_n(' ', r.col.saturating_sub(at)));
                        out.push_str(&r.text);
                    }
                    out.trim_end().to_owned()
                };
                crate::terminal::rows(&snap).iter().map(line).collect::<Vec<_>>().join("\n")
            });
            reply(Ok(text.map_or(Value::Null, |t| json!({ "text": t }))));
        }
        // Problems aren't drawn in the Slint editor yet: taken, not shown.
        "editor/setProblems" => reply(Ok(Value::Null)),
        // The language servers' problems (all, or `path`'s): what "Fix with
        // AI" sends along.
        "editor/getDiagnostics" => {
            let only = match &args["path"] {
                Value::Null => None,
                p => match workspace_file(&root, p) {
                    Some(path) => Some(path),
                    None => return reply(Err(path_error(p))),
                },
            };
            reply(Ok(crate::problems_view::to_json(&root, &crate::lsp::problems(), only.as_deref())));
        }
        "editor/save" => {
            let mut s = state.borrow_mut();
            let mut saved = 0;
            // A file that changed on disk too is left for the user to decide.
            let stale = |e: &crate::editor::Editor| e.disk_state() == editor_core::buffer::BufferStaleness::ModifiedExternally;
            for e in s.editors.iter_mut().filter(|e| e.is_dirty() && e.path.is_some() && !stale(e)) {
                if e.save().is_ok() {
                    saved += 1;
                }
            }
            refresh_editor(app, &s);
            reply(Ok(json!({ "saved": saved })));
        }
        "editor/closeDiff" => {
            let waiting = REVIEWS.with(|r| std::mem::take(&mut *r.borrow_mut()));
            for review in waiting {
                plugins::with(|p| p.reply(&review.instance, &review.id, Ok(json!({ "accepted": false }))));
            }
            app.set_diff_shown(false);
            reply(Ok(json!({ "closed": true })));
        }
        "editor/inlineEditUpdate" => {
            let text = args["text"].as_str().unwrap_or_default();
            let done = args["done"].as_bool().unwrap_or(false);
            let error = args["error"].as_str();
            crate::inline_edit::handle_update(app, text, done, error);
            reply(Ok(Value::Null));
        }
        "editor/openBrowserPreview" => {
            let url = args["url"].as_str();
            crate::browser_preview::open(app, url);
            reply(Ok(Value::Null));
        }
        "editor/openMcpApp" => {
            let title = args["title"].as_str().unwrap_or("MCP App");
            let uri = args["uri"].as_str().unwrap_or("ui://app");
            let html = args["html"].as_str().unwrap_or_default();
            if html.is_empty() {
                reply(Err("Missing MCP App HTML content.".into()));
            } else {
                crate::browser_preview::open_mcp_app(app, title, uri, html);
                reply(Ok(Value::Null));
            }
        }
        "editor/openSettings" => {
            let category = args["category"].as_str().unwrap_or("account");
            let engine = args["engine"].as_str();
            crate::open_plugin_settings(app, category, engine);
            reply(Ok(Value::Null));
        }
        _ => reply(Err(format!("Unknown editor method “{method}”."))),
    }
}

/// A path inside the open folder (relative ones are taken from it).
fn workspace_file(root: &Path, value: &Value) -> Option<PathBuf> {
    let raw = value.as_str().filter(|s| !s.is_empty())?;
    // Isolation Mode: the engine's files are the container's (`/workspace/…`).
    if let Some(rel) = crate::workspace_fs::container_rel(raw) {
        return crate::workspace_fs::iso_path(&rel).map(PathBuf::from);
    }
    let path = if Path::new(raw).is_absolute() { PathBuf::from(raw) } else { root.join(raw) };
    // Normalize ".." away without touching the disk (the file may be new).
    let mut clean = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                clean.pop();
            }
            std::path::Component::CurDir => {}
            other => clean.push(other),
        }
    }
    clean.starts_with(root).then_some(clean)
}

fn path_error(value: &Value) -> String {
    match value.as_str() {
        Some(p) if !p.is_empty() => format!("“{p}” is outside the open folder."),
        _ => "A \"path\" is needed.".into(),
    }
}

/// Opens a local (host-originated) inline diff review for applying a chat code
/// block or proposed edit directly into an open buffer with per-hunk selection.
pub fn open_local_diff(app: &AppWindow, root: &Path, path: PathBuf, title: String, original: String, proposed: String) {
    let diff = LineDiff::new(original.into_bytes(), proposed.clone().into_bytes());
    let review = Review {
        instance: String::new(),
        id: Value::Null,
        path,
        title,
        proposed,
        apply: true,
        read_only: false,
        always_option: None,
        diff,
        rejected: BTreeSet::new(),
    };
    let first = REVIEWS.with(|r| {
        let mut r = r.borrow_mut();
        r.push(review);
        r.len() == 1
    });
    if first {
        show_review(app, root);
    }
}

/// Puts the first waiting review on screen (or hides the sheet).
fn show_review(app: &AppWindow, root: &Path) {
    REVIEWS.with(|r| {
        let r = r.borrow();
        let Some(review) = r.first() else {
            app.set_diff_shown(false);
            return;
        };
        app.set_diff_title(review.title.as_str().into());
        app.set_diff_path(crate::sidebar::relative(root, &review.path).into());
        app.set_diff_stats(format!("+{}  −{}", review.diff.added, review.diff.removed).into());
        app.set_diff_read_only(review.read_only);
        app.set_diff_always(review.always_option.clone().unwrap_or_default().into());
        app.set_diff_hunks(review.diff.hunks.len() as i32);
        app.set_diff_waiting(r.len() as i32 - 1);
        app.set_diff_lines(ModelRc::new(VecModel::from(lines(review))));
        app.set_diff_shown(true);
    });
}

/// The unified diff as lines: hunk headers (with their tick), then
/// context, removed and added lines.
fn lines(review: &Review) -> Vec<DiffLine> {
    let d = &review.diff;
    let text = |t: &editor_core::diff::Text, i: u32| String::from_utf8_lossy(t.line_content(i)).replace('\t', "    ");
    d.rows(Layout::Unified, 0, d.row_count(Layout::Unified))
        .into_iter()
        .map(|row| {
            let c = row.left;
            let (kind, text, number) = match c.kind {
                RowKind::Header => {
                    let h = &d.hunks[c.line as usize];
                    (0, format!("@@ −{},{} +{},{} @@", h.before.start + 1, h.before.len(), h.after.start + 1, h.after.len()), String::new())
                }
                RowKind::Context => (1, text(&d.before, c.line), (c.line + 1).to_string()),
                RowKind::Removed => (2, text(&d.before, c.line), (c.line + 1).to_string()),
                RowKind::Added => (3, text(&d.after, c.line), (c.line + 1).to_string()),
                RowKind::Empty => (1, String::new(), String::new()),
            };
            DiffLine {
                kind,
                text: SharedString::from(text),
                number: number.into(),
                hunk: row.hunk as i32,
                rejected: review.rejected.contains(&(row.hunk as usize)),
            }
        })
        .collect()
}

/// Ticks or unticks hunk `hunk` of the shown review.
pub fn toggle_hunk(app: &AppWindow, hunk: i32) {
    REVIEWS.with(|r| {
        let mut r = r.borrow_mut();
        let Some(review) = r.first_mut() else { return };
        let h = hunk as usize;
        if !review.rejected.remove(&h) {
            review.rejected.insert(h);
        }
        app.set_diff_lines(ModelRc::new(VecModel::from(lines(review))));
    });
}

/// The user's answer to the shown review: 0 reject, 1 accept, 2 accept and
/// always (the plugin's checkbox). Accepting with some hunks unticked
/// answers the text with only the others.
pub fn decide(app: &AppWindow, state: &Rc<RefCell<State>>, choice: i32) {
    let Some(review) = REVIEWS.with(|r| {
        let mut r = r.borrow_mut();
        (!r.is_empty()).then(|| r.remove(0))
    }) else {
        return;
    };
    let result = if choice == 0 || review.read_only {
        Ok(json!({ "accepted": false }))
    } else {
        let mut result = json!({ "accepted": true });
        if choice == 2 {
            result["always"] = json!(true);
        }
        let mut text = review.proposed.clone();
        if !review.rejected.is_empty() {
            let keep: Vec<_> =
                (0..review.diff.hunks.len()).filter(|h| !review.rejected.contains(h)).flat_map(|h| review.diff.hunk_ids(h)).collect();
            text = String::from_utf8_lossy(&review.diff.apply(&keep, false)).into_owned();
            result["text"] = json!(text);
            result["keptHunks"] = json!(review.diff.hunks.len() - review.rejected.len());
            result["hunks"] = json!(review.diff.hunks.len());
        }
        if review.apply {
            match apply_text(app, state, &review.path, &text) {
                Ok(()) => Ok(result),
                Err(e) => Err(format!("Accepted, but the change couldn’t be applied: {e}")),
            }
        } else {
            Ok(result)
        }
    };
    if !review.instance.is_empty() {
        plugins::with(|p| p.reply(&review.instance, &review.id, result));
    }
    let root = state.borrow().root.clone();
    show_review(app, &root);
}

/// Puts `text` into `path`: into its open tab (an undoable edit, saved),
/// else straight to the file.
fn apply_text(app: &AppWindow, state: &Rc<RefCell<State>>, path: &Path, text: &str) -> Result<(), String> {
    let mut s = state.borrow_mut();
    if let Some(e) = s.editors.iter_mut().find(|e| e.path.as_deref() == Some(path)) {
        e.set_text(text);
        e.save()?;
    } else {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        editor_core::diff::write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())?;
    }
    refresh_editor(app, &s);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_folder() {
        let root = Path::new("/w/project");
        assert_eq!(workspace_file(root, &json!("src/a.rs")), Some(PathBuf::from("/w/project/src/a.rs")));
        assert_eq!(workspace_file(root, &json!("/w/project/b.rs")), Some(PathBuf::from("/w/project/b.rs")));
        assert_eq!(workspace_file(root, &json!("../other/c.rs")), None);
        assert_eq!(workspace_file(root, &json!("/etc/passwd")), None);
        assert_eq!(workspace_file(root, &json!("")), None);
    }

    #[test]
    fn rejecting_a_hunk_keeps_the_others() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n";
        let after = "A\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n";
        let diff = LineDiff::new(before.into(), after.into());
        assert_eq!(diff.hunks.len(), 2);
        let keep: Vec<_> = diff.hunk_ids(1);
        assert_eq!(String::from_utf8_lossy(&diff.apply(&keep, false)), "a\nb\nc\nd\ne\nf\ng\nh\ni\nJ\n");
    }
}
