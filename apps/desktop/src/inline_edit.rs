//! Inline Edit (`⌘K`) & Streaming AI Buffer Staging, plus
//! per-line Review Comments sent in batches to Makelar Code.

use korupsi_sync::LockExt;
use std::cell::RefCell;
use std::rc::Rc;

use editor_core::diff::{Layout, LineDiff, RowKind};
use editor_core::manager::{self, BufferId};
use serde_json::{json, Value};
use slint::{ModelRc, SharedString, VecModel};

use crate::{plugins, refresh_editor, AppWindow, DiffLine, State};

/// Active `⌘K` inline edit transaction anchored to one open buffer.
#[derive(Clone, Debug, Default)]
pub struct InlineEditSession {
    pub active: bool,
    pub buffer_id: Option<BufferId>,
    pub relative_path: String,
    pub language: String,
    pub start_line: usize,
    pub end_line: usize,
    pub original: String,
    pub before_ctx: String,
    pub after_ctx: String,
    pub proposed: Option<String>,
    pub busy: bool,
    pub error: Option<String>,
}

/// One per-line or per-range review comment queued for Makelar Code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewComment {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub snippet: String,
    pub body: String,
}

crate::window::window_local! {
    static SESSION: RefCell<InlineEditSession> = RefCell::default();
    static COMMENTS: RefCell<Vec<ReviewComment>> = const { RefCell::new(Vec::new()) };
}

/// Opens the floating `⌘K` bar over the active editor's selection (or current
/// line when nothing is selected) and begins an `editor_core` AI staging
/// transaction.
pub fn open(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let s = state.borrow();
    let e = s.editor();
    let Some(id) = e.id else {
        app.set_status("Open a file first to use Inline Edit (⌘K)".into());
        return;
    };
    let rope = e.rope();
    let len = rope.len_chars();
    let (start_char, end_char) = match e.selection() {
        Some((a, b)) if b > a => (a.min(len), b.min(len)),
        _ => {
            let line = rope.char_to_line(e.cursor.min(len));
            let a = rope.line_to_char(line);
            let b = if line + 1 < rope.len_lines() { rope.line_to_char(line + 1) } else { len };
            (a, b)
        }
    };
    let start_line = rope.char_to_line(start_char);
    let end_line = rope.char_to_line(end_char.saturating_sub(1).max(start_char));
    let ctx_before_start = rope.line_to_char(start_line.saturating_sub(20));
    let ctx_after_end_line = (end_line + 21).min(rope.len_lines());
    let ctx_after_end = if ctx_after_end_line < rope.len_lines() {
        rope.line_to_char(ctx_after_end_line)
    } else {
        len
    };
    let before_ctx = rope.slice(ctx_before_start..start_char).to_string();
    let after_ctx = rope.slice(end_char..ctx_after_end).to_string();
    let original = manager::global().locked()
        .begin_ai_stage(id, start_char, end_char)
        .unwrap_or_else(|| rope.slice(start_char..end_char).to_string());
    let rel = e
        .path
        .as_deref()
        .map(|p| crate::sidebar::relative(&s.root, p))
        .unwrap_or_else(|| "untitled".into());
    let lang = e
        .grammar
        .as_ref()
        .map(|g| g.id.clone())
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "text".into());
    let range_label = if start_line == end_line {
        format!("{rel}:{}", start_line + 1)
    } else {
        format!("{rel}:{}-{}", start_line + 1, end_line + 1)
    };
    SESSION.with(|sess| {
        *sess.borrow_mut() = InlineEditSession {
            active: true,
            buffer_id: Some(id),
            relative_path: rel,
            language: lang,
            start_line,
            end_line,
            original,
            before_ctx,
            after_ctx,
            proposed: None,
            busy: false,
            error: None,
        };
    });
    app.set_ie_range(range_label.into());
    app.set_ie_status("Describe the change and press Enter…".into());
    app.set_ie_busy(false);
    app.set_ie_ready(false);
    app.set_ie_lines(ModelRc::default());
    app.set_ie_shown(true);
    app.invoke_focus_inline_edit();
}

/// Sends the user's `⌘K` instruction to the active Makelar Code plugin.
pub fn submit(app: &AppWindow, state: &Rc<RefCell<State>>, instruction: &str) {
    let instruction = instruction.trim();
    if instruction.is_empty() {
        return;
    }
    let payload = SESSION.with(|sess| {
        let mut s = sess.borrow_mut();
        if !s.active {
            return None;
        }
        s.busy = true;
        s.error = None;
        Some(vec![
            ("ie_file".into(), Value::String(s.relative_path.clone())),
            ("ie_language".into(), Value::String(s.language.clone())),
            ("ie_start_line".into(), Value::String((s.start_line + 1).to_string())),
            ("ie_end_line".into(), Value::String((s.end_line + 1).to_string())),
            ("ie_selected".into(), Value::String(s.original.clone())),
            ("ie_before".into(), Value::String(s.before_ctx.clone())),
            ("ie_after".into(), Value::String(s.after_ctx.clone())),
            ("ie_instruction".into(), Value::String(instruction.to_string())),
        ])
    });
    let Some(values) = payload else { return };
    app.set_ie_busy(true);
    app.set_ie_ready(false);
    app.set_ie_status("Generating inline edit…".into());
    crate::ensure_makelar_running(app, state);
    if !dispatch_makelar_action("inline_edit", values) {
        app.set_ie_busy(false);
        app.set_ie_status("Makelar Code plugin is not running.".into());
    }
}

/// Handles a streaming or final `editor/inlineEditUpdate` notification from
/// `makelar-code`, updating the `editor_core` shadow rope and live diff lines.
pub fn handle_update(app: &AppWindow, text: &str, done: bool, error: Option<&str>) {
    if let Some(err) = error.filter(|e| !e.is_empty()) {
        SESSION.with(|sess| {
            let mut s = sess.borrow_mut();
            s.busy = false;
            s.error = Some(err.to_string());
        });
        app.set_ie_busy(false);
        app.set_ie_status(format!("Error: {err}").into());
        return;
    }
    let diff_rows = SESSION.with(|sess| {
        let mut s = sess.borrow_mut();
        if !s.active {
            return None;
        }
        if let Some(id) = s.buffer_id {
            manager::global().locked().update_ai_stage(id, text);
        }
        s.proposed = Some(text.to_string());
        s.busy = !done;
        let d = LineDiff::new(s.original.as_bytes().to_vec(), text.as_bytes().to_vec());
        let rows = diff_preview_lines(&d);
        Some((rows, d.added, d.removed))
    });
    if let Some((rows, added, removed)) = diff_rows {
        app.set_ie_lines(ModelRc::new(VecModel::from(rows)));
        app.set_ie_busy(!done);
        app.set_ie_ready(done);
        app.set_ie_status(
            if done {
                format!("Ready (+{added} −{removed}) · ⌘↩ Accept · ⎋ Reject · ⌘R Retry")
            } else {
                format!("Streaming (+{added} −{removed})…")
            }
            .into(),
        );
    }
}

/// Accepts the active `⌘K` staged edit into the open buffer as a single
/// undoable edit (`⌘↩`).
pub fn accept(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let accepted = SESSION.with(|sess| {
        let mut s = sess.borrow_mut();
        if !s.active || s.proposed.is_none() {
            return None;
        }
        let id = s.buffer_id?;
        let range = manager::global().locked().accept_ai_stage(id)?;
        *s = InlineEditSession::default();
        Some((id, range))
    });
    app.set_ie_shown(false);
    app.set_ie_busy(false);
    app.set_ie_ready(false);
    app.set_ie_lines(ModelRc::default());
    if let Some((id, (start, end))) = accepted {
        let mut s = state.borrow_mut();
        for ed in s.all_editors_mut() {
            if ed.id == Some(id) {
                ed.cursor = end;
                ed.refind();
            }
        }
        s.status = format!("Applied inline edit ({} chars)", end.saturating_sub(start));
        refresh_editor(app, &s);
    }
    app.invoke_focus_editor();
}

/// Rejects the active `⌘K` staged edit and leaves the buffer untouched (`⎋`).
pub fn reject(app: &AppWindow, state: &Rc<RefCell<State>>) {
    SESSION.with(|sess| {
        let mut s = sess.borrow_mut();
        if let Some(id) = s.buffer_id {
            manager::global().locked().reject_ai_stage(id);
        }
        *s = InlineEditSession::default();
    });
    app.set_ie_shown(false);
    app.set_ie_busy(false);
    app.set_ie_ready(false);
    app.set_ie_lines(ModelRc::default());
    refresh_editor(app, &state.borrow());
    app.invoke_focus_editor();
}

/// Retries `⌘K` by clearing the proposed preview and refocusing the prompt (`⌘R`).
pub fn retry(app: &AppWindow) {
    SESSION.with(|sess| {
        let mut s = sess.borrow_mut();
        s.proposed = None;
        s.busy = false;
        s.error = None;
    });
    app.set_ie_ready(false);
    app.set_ie_busy(false);
    app.set_ie_lines(ModelRc::default());
    app.set_ie_status("Refine instruction and press Enter…".into());
    app.invoke_focus_inline_edit();
}

fn diff_preview_lines(d: &LineDiff) -> Vec<DiffLine> {
    let text = |t: &editor_core::diff::Text, i: u32| String::from_utf8_lossy(t.line_content(i)).replace('\t', "    ");
    d.rows(Layout::Unified, 0, d.row_count(Layout::Unified))
        .into_iter()
        .map(|row| {
            let c = row.left;
            let (kind, line_text, number) = match c.kind {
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
                text: SharedString::from(line_text),
                number: number.into(),
                hunk: row.hunk as i32,
                rejected: false,
            }
        })
        .collect()
}

// ── Per-line Review Comments ─────────────────────────────────────────────

pub fn add_comment(app: &AppWindow, path: String, start_line: usize, end_line: usize, snippet: String, body: String) {
    let body = body.trim().to_string();
    if body.is_empty() {
        return;
    }
    let count = COMMENTS.with(|c| {
        let mut list = c.borrow_mut();
        list.push(ReviewComment { path, start_line, end_line, snippet, body });
        list.len()
    });
    app.set_review_comment_count(count as i32);
}

#[expect(dead_code, reason = "no caller clears every comment yet")]
pub fn clear_comments(app: &AppWindow) {
    COMMENTS.with(|c| c.borrow_mut().clear());
    app.set_review_comment_count(0);
}

/// Formats all queued per-line review comments into a single structured prompt
/// and sends it to Makelar Code, clearing the queue.
pub fn format_comments_prompt(comments: &[ReviewComment]) -> String {
    let mut out = String::from("Please address these inline code review comments:\n\n");
    for (i, c) in comments.iter().enumerate() {
        let loc = if c.start_line == c.end_line {
            format!("{}:{}", c.path, c.start_line)
        } else {
            format!("{}:{}-{}", c.path, c.start_line, c.end_line)
        };
        out.push_str(&format!("{}. `{loc}` — {}\n", i + 1, c.body));
        let snip = c.snippet.trim();
        if !snip.is_empty() {
            out.push_str(&format!("   ```\n   {snip}\n   ```\n"));
        }
    }
    out
}

pub fn send_comments_to_makelar(app: &AppWindow, state: &Rc<RefCell<State>>) -> bool {
    let comments = COMMENTS.with(|c| std::mem::take(&mut *c.borrow_mut()));
    app.set_review_comment_count(0);
    if comments.is_empty() {
        return false;
    }
    let prompt = format_comments_prompt(&comments);
    send_prompt_to_makelar(app, state, &prompt, true)
}

/// Sends a prompt directly to the active Makelar Code panel (opening the panel
/// if needed). Used by Fix with AI (LSP/Terminal) and Review Comments.
pub fn send_prompt_to_makelar(app: &AppWindow, state: &Rc<RefCell<State>>, prompt: &str, auto_send: bool) -> bool {
    crate::ensure_makelar_running(app, state);
    app.set_plugin_shown(true);
    dispatch_makelar_action(
        "send_prompt",
        vec![
            ("prompt_text".into(), json!(prompt)),
            ("prompt_auto_send".into(), json!(auto_send)),
        ],
    )
}

fn dispatch_makelar_action(action: &str, values: Vec<(String, Value)>) -> bool {
    plugins::with(|p| {
        if p.panel.is_none() {
            return false;
        }
        for (k, v) in values {
            p.set_value(&k, v);
        }
        p.action(action);
        true
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_batched_review_comments_clearly() {
        let prompt = format_comments_prompt(&[
            ReviewComment {
                path: "src/main.rs".into(),
                start_line: 42,
                end_line: 42,
                snippet: "unwrap()".into(),
                body: "Return a Result instead of panicking".into(),
            },
            ReviewComment {
                path: "src/lib.rs".into(),
                start_line: 10,
                end_line: 15,
                snippet: String::new(),
                body: "Extract helper function".into(),
            },
        ]);
        assert!(prompt.contains("1. `src/main.rs:42` — Return a Result instead of panicking"));
        assert!(prompt.contains("unwrap()"));
        assert!(prompt.contains("2. `src/lib.rs:10-15` — Extract helper function"));
    }
}
