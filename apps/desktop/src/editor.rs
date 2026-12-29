//! One open document on top of `editor_core`: the text lives in the core's
//! buffer manager (rope, undo history, saving); this keeps the caret and the
//! scroll position, and turns the visible lines into colored runs.
//!
//! Positions here are char indices into the rope. Columns on screen are
//! terminal-style cells: CJK and emoji take two, combining marks none, and a
//! tab runs to the next multiple of `TAB`. The caret moves and deletes by
//! grapheme cluster (🇮🇩, é as e + accent), using `editor_core`'s boundaries.

use korupsi_sync::LockExt;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use editor_core::manager::{self, BufferId};
use editor_core::undo::Selection;
use ropey::Rope;

use crate::find::{self, FindOptions};
use crate::highlight::{Grammar, Kind};

mod git_changes;
mod lsp_edit;
mod multi;
mod typing;

pub use multi::Caret;

const TAB: usize = 4;

/// Syntax-tree highlight spans (start, end, kind) by line.
type LineSpans = std::collections::HashMap<usize, Vec<(usize, usize, TreeHighlight)>>;

pub struct Editor {
    pub id: Option<BufferId>,
    pub path: Option<PathBuf>,
    pub grammar: Option<std::rc::Rc<Grammar>>,
    /// Caret, as a char index.
    pub cursor: usize,
    /// The other end of the selection (shift+arrows, drag); `None` = none.
    anchor: Option<usize>,
    /// Find: the query and its matches (char ranges), and the current one.
    find_query: String,
    find_hits: Vec<(usize, usize)>,
    find_current: Option<usize>,
    pub find_opts: FindOptions,
    /// The query is not a valid regular expression.
    find_invalid: bool,
    /// Column the caret keeps when moving up and down through short lines.
    goal_col: Option<usize>,
    /// The word (or line, with `true`) a double- or triple-click selected:
    /// dragging after it grows the selection by whole words or lines.
    drag_unit: Option<(usize, usize, bool)>,
    pub first_line: usize,
    /// Wheel/trackpad travel past `first_line` not yet a whole line (logical
    /// px), and the top line it is for: any other scroll drops it.
    scroll_px: (usize, f32),
    pub visible: usize,
    /// Horizontal scroll: the first text column (in cells) on screen.
    pub first_col: usize,
    /// How many text columns fit beside the gutter, from the last draw.
    pub visible_cols: std::cell::Cell<usize>,
    /// Soft word wrap: break long lines visually at `visible_cols` (⌥Z).
    pub word_wrap: bool,
    /// Explicit per-buffer indentation override `(insert_spaces, tab_size)`.
    /// When `None`, auto-detected from the buffer (falling back to EditorPrefs).
    pub indent_override: Option<(bool, usize)>,
    /// Markdown files: 0 code, 1 preview, 2 code and preview side by side.
    pub md_mode: i32,
    /// The user was told the file changed on disk under unsaved edits
    /// (told once, until it's saved or reloaded).
    pub disk_noted: bool,
    /// Folded regions: first line → last hidden line (lines `first + 1
    /// ..= last` are hidden; the first stays, with "⋯" after it).
    pub folds: BTreeMap<usize, usize>,
    /// The foldable regions (first line, last line), from the language's
    /// rules (`editor_core::syntax`), and the text version they're for.
    regions: std::cell::RefCell<Vec<(usize, usize)>>,
    regions_at: std::cell::Cell<Option<u64>>,
    /// Lines added or removed by edits, not yet applied to the
    /// breakpoints: (0-based line, lines added (< 0 removed), at the line's start).
    pub line_edits: std::cell::RefCell<Vec<(usize, isize, bool)>>,
    /// Brackets and quotes close themselves as they're typed (`typing.rs`).
    pub auto_close: bool,
    /// Replace keeps each match's casing (the find bar's "AB" toggle).
    pub preserve_case: bool,
    /// The gutter's change bars against the last commit, and the text
    /// version they're for (`git_gutter`, `git_changes.rs`).
    pub git_marks: crate::git_gutter::Marks,
    git_marks_at: Option<(u64, usize)>,
    /// The caret line's blame (line, "author, when • summary"), shown
    /// faintly after it; and the (line, text version) it was asked for.
    pub blame: Option<(usize, String)>,
    blame_for: Option<(usize, Option<u64>)>,
    /// Carets besides the primary one (`multi.rs`).
    pub extra: Vec<Caret>,
    /// A completion's snippet placeholders still to visit with ⇥ (chars;
    /// they move with edits).
    pub snippet_stops: Vec<(usize, usize)>,
}

#[derive(Clone, Copy)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    DocStart,
    DocEnd,
    /// To the start of this or the previous word (Option/Ctrl+Left).
    WordLeft,
    /// To the end of this or the next word (Option/Ctrl+Right).
    WordRight,
}

impl Editor {
    pub fn new() -> Self {
        Self {
            id: None,
            path: None,
            grammar: None,
            cursor: 0,
            anchor: None,
            find_query: String::new(),
            find_hits: Vec::new(),
            find_current: None,
            find_opts: FindOptions::default(),
            find_invalid: false,
            goal_col: None,
            drag_unit: None,
            first_line: 0,
            scroll_px: (0, 0.0),
            visible: 30,
            first_col: 0,
            visible_cols: std::cell::Cell::new(80),
            word_wrap: if cfg!(test) { false } else { crate::format::prefs().word_wrap },
            indent_override: None,
            md_mode: 0,
            disk_noted: false,
            folds: BTreeMap::new(),
            regions: Default::default(),
            regions_at: Default::default(),
            line_edits: Default::default(),
            auto_close: true,
            preserve_case: false,
            git_marks: Vec::new(),
            git_marks_at: None,
            blame: None,
            blame_for: None,
            extra: Vec::new(),
            snippet_stops: Vec::new(),
        }
    }

    pub fn open(&mut self, path: &Path, grammar: Option<std::rc::Rc<Grammar>>) -> std::io::Result<()> {
        let id = if let Some(rel) = crate::workspace_fs::parse_iso_virtual_path(path) {
            let text = crate::workspace_fs::read_active_file(&rel)?;
            manager::global().locked().open(&text)
        } else {
            open_buffer(path)?
        };
        if let Some(old) = self.id.take() {
            release(old);
        }
        manager::global().locked().set_path(id, Some(path.to_string_lossy().into_owned()));
        editor_core::syntax::set_buffer_language(id, grammar.as_ref().map(|g| g.id.as_str()).filter(|l| !l.is_empty()));
        set_tree_language(id, path);
        self.id = Some(id);
        self.path = Some(path.to_path_buf());
        self.grammar = grammar;
        self.folds.clear();
        self.regions_at.set(None);
        self.cursor = 0;
        self.anchor = None;
        self.extra.clear();
        self.goal_col = None;
        self.first_line = 0;
        self.first_col = 0;
        self.refind();
        Ok(())
    }

    /// An empty, unsaved buffer with no file yet (File ▸ New Text File).
    pub fn untitled(&mut self) {
        let id = manager::global().locked().open("");
        self.id = Some(id);
        self.path = None;
    }

    /// Saves to `path` and keeps editing it there (Save As).
    pub fn save_as(&mut self, path: &Path, grammar: Option<std::rc::Rc<Grammar>>) -> Result<(), String> {
        let Some(id) = self.id else { return Ok(()) };
        editor_core::save::save_now(id, path)?;
        manager::global().locked().set_path(id, Some(path.to_string_lossy().into_owned()));
        self.path = Some(path.to_path_buf());
        editor_core::syntax::set_buffer_language(id, grammar.as_ref().map(|g| g.id.as_str()).filter(|l| !l.is_empty()));
        set_tree_language(id, path);
        self.grammar = grammar;
        self.regions_at.set(None);
        Ok(())
    }

    /// Reads the file again, dropping unsaved changes (File ▸ Revert File).
    pub fn revert(&mut self) -> std::io::Result<()> {
        let Some(path) = self.path.clone() else { return Ok(()) };
        let (cursor, first) = (self.cursor, self.first_line);
        self.open(&path, self.grammar.clone())?;
        self.cursor = cursor.min(self.rope().len_chars());
        self.first_line = first.min(self.total_lines().saturating_sub(1));
        Ok(())
    }

    /// Whether the file changed (or went) on disk since it was opened,
    /// reloaded or saved here.
    pub fn disk_state(&self) -> editor_core::buffer::BufferStaleness {
        use editor_core::buffer::BufferStaleness;
        match self.id {
            Some(id) => manager::global().locked().check_staleness(id),
            None => BufferStaleness::NoPath,
        }
    }

    /// Reads the file again into the same buffer, dropping unsaved edits
    /// and undo history; the caret and scroll stay where they were (as far
    /// as the new text allows). False when it can't be read.
    pub fn reload(&mut self) -> bool {
        let Some(id) = self.id else { return false };
        if !manager::reload_from_disk(id) {
            return false;
        }
        let len = self.rope().len_chars();
        self.cursor = self.cursor.min(len);
        self.anchor = self.anchor.map(|a| a.min(len));
        self.goal_col = None;
        self.first_line = self.first_line.min(self.total_lines().saturating_sub(1));
        self.disk_noted = false;
        self.refind();
        true
    }

    /// Keeps this buffer's text over the changed file: the next save
    /// overwrites it without asking again.
    pub fn keep_mine(&mut self) {
        if let Some(id) = self.id {
            manager::global().locked().update_last_known_mtime(id);
        }
        self.disk_noted = false;
    }

    /// Comments the selected lines (or the caret's) with the language's line
    /// comment, or uncomments them when every non-blank one already is.
    /// One undo step. Returns false when the language has no line comment.
    pub fn toggle_comment(&mut self) -> bool {
        let Some(marker) = self.grammar.as_ref().and_then(|g| g.line_comment()).map(str::to_owned) else { return false };
        let rope = self.rope();
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        let first = rope.char_to_line(a.min(rope.len_chars()));
        let mut last = rope.char_to_line(b.min(rope.len_chars()));
        // A selection ending at the start of a line doesn't take that line.
        if last > first && rope.line_to_char(last) == b {
            last -= 1;
        }
        let lines: Vec<String> = (first..=last).map(|n| rope.line(n).to_string()).collect();
        let blank = |l: &str| l.trim().is_empty();
        let indent = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
        let uncomment = lines.iter().filter(|l| !blank(l)).all(|l| l.trim_start().starts_with(&marker));
        let min_indent = lines.iter().filter(|l| !blank(l)).map(|l| indent(l)).min().unwrap_or(0);
        let text: String = lines
            .iter()
            .map(|l| {
                if blank(l) {
                    l.clone()
                } else if uncomment {
                    let at = indent(l);
                    let rest = &l[at + marker.len()..];
                    format!("{}{}", &l[..at], rest.strip_prefix(' ').unwrap_or(rest))
                } else {
                    format!("{}{marker} {}", &l[..min_indent], &l[min_indent..])
                }
            })
            .collect();
        let start = rope.line_to_char(first);
        let end = if last + 1 < rope.len_lines() { rope.line_to_char(last + 1) } else { rope.len_chars() };
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        // Keep the lines selected, as editors do.
        self.anchor = Some(start);
        self.cursor = start + text.chars().count() - usize::from(text.ends_with('\n') && last + 1 < rope.len_lines());
        true
    }

    /// Replaces the whole text as one edit (one undo step): a plugin's
    /// accepted change. The caret stays near where it was.
    pub fn set_text(&mut self, text: &str) {
        let len = self.rope().len_chars();
        let (cursor, first) = (self.cursor, self.first_line);
        self.anchor = None;
        self.replace(0, len, text);
        self.cursor = cursor.min(self.rope().len_chars());
        self.first_line = first.min(self.total_lines().saturating_sub(1));
    }

    /// Char index → LSP position (0-based line, UTF-16 column).
    pub fn lsp_position(&self, at: usize) -> (usize, usize) {
        let rope = self.rope();
        let at = at.min(rope.len_chars());
        let line = rope.char_to_line(at);
        let col = rope.char_to_utf16_cu(at) - rope.char_to_utf16_cu(rope.line_to_char(line));
        (line, col)
    }

    /// Frees the buffer (the tab closed).
    /// The file moved (renamed in the explorer): saves go to the new place.
    pub fn moved(&mut self, from: &Path, to: &Path) {
        let Some(rest) = self.path.as_deref().and_then(|p| p.strip_prefix(from).ok()) else { return };
        let path = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
        if let Some(id) = self.id {
            manager::global().locked().set_path(id, Some(path.to_string_lossy().into_owned()));
        }
        self.path = Some(path);
    }

    pub fn close(&mut self) {
        if let Some(id) = self.id.take() {
            release(id);
        }
    }

    /// The same document in another pane (Split Editor): one buffer, so an
    /// edit in either shows in both; its own caret, scroll and folds.
    pub fn share(&self) -> Editor {
        let mut e = Editor::new();
        if let Some(id) = self.id {
            *SHARED.locked().entry(id).or_insert(0) += 1;
        }
        e.id = self.id;
        e.path = self.path.clone();
        e.grammar = self.grammar.clone();
        e.cursor = self.cursor;
        e.anchor = self.anchor;
        e.first_line = self.first_line;
        e.first_col = self.first_col;
        e.visible = self.visible;
        e.md_mode = self.md_mode;
        e.auto_close = self.auto_close;
        e.folds = self.folds.clone();
        e
    }

    /// Caret and selection kept inside the text: the other pane on the
    /// same buffer may have made it shorter.
    pub fn clamp(&mut self) {
        let len = self.rope().len_chars();
        self.cursor = self.cursor.min(len);
        self.anchor = self.anchor.map(|a| a.min(len));
        for c in &mut self.extra {
            c.cursor = c.cursor.min(len);
            c.anchor = c.anchor.map(|a| a.min(len));
        }
        self.first_line = self.first_line.min(self.total_lines().saturating_sub(1));
    }

    /// A cheap (O(1)) copy of the text.
    pub fn rope(&self) -> Rope {
        self.id.and_then(|id| manager::global().locked().rope_snapshot(id)).unwrap_or_default()
    }

    /// A Markdown file (by extension), which can show a preview.
    pub fn is_markdown(&self) -> bool {
        self.path.as_deref().is_some_and(is_markdown_path)
    }

    pub fn is_dirty(&self) -> bool {
        self.id.is_some_and(|id| manager::global().locked().is_dirty(id))
    }

    pub fn total_lines(&self) -> usize {
        self.rope().len_lines().max(1)
    }

    /// Caret line and on-screen column.
    pub fn caret(&self) -> (usize, usize) {
        let rope = self.rope();
        let cursor = self.cursor.min(rope.len_chars());
        let line = rope.char_to_line(cursor);
        let start = rope.line_to_char(line);
        (line, col_of(&rope, start, cursor))
    }

    // ── Editing ──────────────────────────────────────────────────────────

    fn replace(&mut self, start: usize, end: usize, text: &str) {
        let Some(id) = self.id else { return };
        let rope = self.rope();
        let (s0, s1) = self.selection().unwrap_or((self.cursor, self.cursor));
        let before = utf16_selection(&rope, s0, s1);
        let (b0, b1) = (rope.char_to_byte(start), rope.char_to_byte(end));
        let caret = start + text.chars().count();
        // The caret after, in the text after: UTF-16 of start plus the
        // inserted text's own length.
        let after_at = rope.char_to_utf16_cu(start) as u64 + text.encode_utf16().count() as u64;
        let after = Selection { start: after_at, end: after_at };
        let (l0, l1) = (rope.char_to_line(start), rope.char_to_line(end));
        let delta = text.matches('\n').count() as isize - (l1 - l0) as isize;
        if delta != 0 && self.path.is_some() {
            self.line_edits.borrow_mut().push((l0, delta, start == rope.line_to_char(l0)));
        }
        // Folds below the edit move with the lines; one the edit touches opens.
        if !self.folds.is_empty() {
            self.folds = std::mem::take(&mut self.folds)
                .into_iter()
                // Typing on a folded region's first line (no line added or
                // taken away) keeps it folded.
                .filter(|&(a, b)| b < l0 || a > l1 || (l0 == a && l1 == a && delta == 0))
                .map(|(a, b)| if a > l1 { ((a as isize + delta) as usize, (b as isize + delta) as usize) } else { (a, b) })
                .collect();
        }
        // Snippet placeholders after the edit move with it; one it
        // touches grows or shrinks.
        if !self.snippet_stops.is_empty() {
            let delta = text.chars().count() as isize - (end - start) as isize;
            let shift = |p: usize| (p as isize + delta).max(0) as usize;
            for s in &mut self.snippet_stops {
                if s.0 >= end {
                    *s = (shift(s.0), shift(s.1));
                } else if s.1 >= start {
                    s.1 = shift(s.1).max(s.0);
                }
            }
        }
        manager::global().locked().edit_recorded(id, b0, b1, text, before, after);
        self.cursor = caret;
        self.anchor = None;
        self.goal_col = None;
        self.refind();
        self.reveal();
    }

    /// Types `text` over the selection, or at the caret.
    pub fn insert(&mut self, text: &str) {
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        self.replace(a, b, text);
    }

    /// The selection as an ordered char range; `None` when empty.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        let len = self.rope().len_chars();
        let (a, b) = (anchor.min(self.cursor).min(len), anchor.max(self.cursor).min(len));
        (a != b).then_some((a, b))
    }

    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(self.rope().slice(a..b).to_string())
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.cursor = self.rope().len_chars();
        self.goal_col = None;
    }

    /// Mouse down: the caret goes there; with shift the selection grows to it.
    pub fn press(&mut self, line: usize, col: usize, extend: bool) {
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let at = self.snap(char_at_col(&rope, line, col));
        self.anchor = if extend { Some(self.anchor.unwrap_or(self.cursor)) } else { None };
        self.cursor = at;
        self.goal_col = None;
        self.drag_unit = None;
    }

    /// Mouse dragged with the button down: select from where it went down.
    /// After a double- or triple-click it selects whole words or lines, and
    /// never less than the one clicked (a jitter mid-click must not shrink it).
    pub fn drag(&mut self, line: usize, col: usize) {
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let at = self.snap(char_at_col(&rope, line, col));
        if let Some((a, b, lines)) = self.drag_unit {
            let (from, to) = if lines { line_range(&rope, line) } else { word_range(&rope, at).unwrap_or((at, at)) };
            (self.anchor, self.cursor) = if from < a { (Some(b), from) } else { (Some(a), to.max(b)) };
            return self.reveal();
        }
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        self.cursor = at;
        self.reveal();
    }

    /// Puts the caret at the start of `line` and shows it mid-screen (search results).
    /// Selects `len` UTF-16 units from column `col16` of `line` (a
    /// definition's name), shown mid-screen.
    pub fn select_at(&mut self, line: usize, col16: usize, len16: usize) {
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let base = rope.char_to_utf16_cu(rope.line_to_char(line));
        let total = rope.len_utf16_cu();
        let at = |u: usize| rope.utf16_cu_to_char((base + u).min(total));
        let (a, b) = (at(col16), at(col16 + len16));
        self.anchor = (b > a).then_some(a);
        self.cursor = b;
        self.goal_col = None;
        self.reveal_centered();
    }

    /// The caret as a UTF-16 offset into the text (what the core's lookups take).
    pub fn caret_utf16(&self) -> usize {
        let rope = self.rope();
        rope.char_to_utf16_cu(self.cursor.min(rope.len_chars()))
    }

    pub fn go_to_line(&mut self, line: usize) {
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let start = rope.line_to_char(line);
        let indent = rope.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').count();
        self.anchor = None;
        self.cursor = start + indent;
        self.goal_col = None;
        self.reveal_centered();
    }

    /// Double-click: selects the word (or run of spaces or punctuation) there.
    pub fn select_word_at(&mut self, line: usize, col: usize) {
        self.press(line, col, false);
        let Some((a, b)) = word_range(&self.rope(), self.cursor) else { return };
        self.anchor = Some(a);
        self.cursor = b;
        self.drag_unit = Some((a, b, false));
    }

    /// Triple-click: selects the whole line, its line break included.
    pub fn select_line(&mut self, line: usize) {
        let (a, b) = line_range(&self.rope(), line);
        self.anchor = Some(a);
        self.cursor = b;
        self.goal_col = None;
        self.drag_unit = Some((a, b, true));
    }

    /// Option/Ctrl+Backspace (or Delete with `forward`): deletes to the word
    /// boundary, or the selection.
    pub fn delete_word(&mut self, forward: bool) {
        if let Some((a, b)) = self.selection() {
            return self.replace(a, b, "");
        }
        let rope = self.rope();
        let (a, b) = if forward { (self.cursor, word_right(&rope, self.cursor)) } else { (word_left(&rope, self.cursor), self.cursor) };
        if a != b {
            self.replace(a, b, "");
        }
    }

    // ── Find ─────────────────────────────────────────────────────────────

    /// Replaces the current match (when it is what's selected) and moves on
    /// to the next one.
    pub fn replace_current(&mut self, with: &str) {
        let Some(hit) = self.find_current.and_then(|i| self.find_hits.get(i)).copied() else { return };
        if self.selection() != Some(hit) {
            return self.show_current_hit();
        }
        let with = self.replacement(hit, with);
        self.replace(hit.0, hit.1, &with);
        let after = self.cursor;
        self.find_current = self.find_hits.iter().position(|(a, _)| *a >= after).or((!self.find_hits.is_empty()).then_some(0));
        self.show_current_hit();
    }

    /// Replaces every match as one edit (one undo step). Returns how many.
    pub fn replace_all(&mut self, with: &str) -> usize {
        let hits = std::mem::take(&mut self.find_hits);
        let (Some(first), Some(last)) = (hits.first(), hits.last()) else { return 0 };
        let rope = self.rope();
        let mut text = String::new();
        let mut at = first.0;
        for &(a, b) in &hits {
            text.extend(rope.slice(at..a).chars());
            text.push_str(&self.replacement((a, b), with));
            at = b;
        }
        let (start, end) = (first.0, last.1);
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        self.find_current = None;
        hits.len()
    }

    /// What replaces `hit`: in regex mode `$1`, `${name}` expand to its
    /// groups (as the macOS find bar); otherwise `with` as typed. With
    /// Preserve Case, "foo" → "bar" turns "Foo" into "Bar", "FOO" into "BAR".
    fn replacement(&self, hit: (usize, usize), with: &str) -> String {
        let rope = self.rope();
        let expanded = if self.find_opts.regex {
            let text = rope.to_string();
            let start = rope.char_to_byte(hit.0);
            let Ok(re) = find::matcher(&self.find_query, self.find_opts) else { return with.to_owned() };
            let mut out = String::new();
            match re.captures_at(&text, start) {
                Some(caps) if caps.get(0).is_some_and(|m| m.start() == start) => caps.expand(with, &mut out),
                _ => out.push_str(with),
            }
            out
        } else {
            with.to_owned()
        };
        if self.preserve_case {
            let matched: String = rope.slice(hit.0..hit.1).chars().collect();
            editor_core::search::preserve_case_replacement(&matched, &expanded)
        } else {
            expanded
        }
    }

    // ── Find (search) ────────────────────────────────────────────────────

    /// Finds `query` (plain or regex, per `opts`) and selects the first
    /// match at or after the caret.
    pub fn set_find(&mut self, query: &str, opts: FindOptions) {
        self.find_query = query.to_owned();
        self.find_opts = opts;
        self.refind();
        let after = self.selection().map_or(self.cursor, |(a, _)| a);
        self.find_current = self.find_hits.iter().position(|(a, _)| *a >= after).or((!self.find_hits.is_empty()).then_some(0));
        self.show_current_hit();
    }

    /// The next (or previous) match, wrapping around.
    pub fn find_next(&mut self, back: bool) {
        let n = self.find_hits.len();
        if n == 0 {
            return;
        }
        self.find_current = Some(match self.find_current {
            None => 0,
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
        });
        self.show_current_hit();
    }

    pub fn clear_find(&mut self) {
        self.find_query.clear();
        self.find_hits.clear();
        self.find_current = None;
    }

    /// "3 of 12", or "No results".
    pub fn find_status(&self) -> String {
        match (self.find_hits.len(), self.find_current) {
            (0, _) if self.find_query.is_empty() => String::new(),
            _ if self.find_invalid => "Invalid pattern".into(),
            (0, _) => "No results".into(),
            (n, Some(i)) => format!("{} of {n}", i + 1),
            (n, None) => format!("{n} results"),
        }
    }

    pub(crate) fn refind(&mut self) {
        self.find_hits.clear();
        if self.find_query.is_empty() {
            self.find_current = None;
            return;
        }
        self.find_invalid = false;
        let re = match find::matcher(&self.find_query, self.find_opts) {
            Ok(re) => re,
            Err(_) => {
                self.find_invalid = true;
                self.find_current = None;
                return;
            }
        };
        let text = self.rope().to_string();
        // Byte offsets → char offsets, counted as we go.
        let (mut chars, mut last) = (0, 0);
        for m in re.find_iter(&text) {
            // An empty match (`^`, `x*`) has nothing to select.
            if m.is_empty() {
                continue;
            }
            chars += text[last..m.start()].chars().count();
            let len = m.as_str().chars().count();
            self.find_hits.push((chars, chars + len));
            chars += len;
            last = m.end();
        }
        if self.find_current.is_some_and(|i| i >= self.find_hits.len()) {
            self.find_current = None;
        }
    }

    fn show_current_hit(&mut self) {
        if let Some(&(a, b)) = self.find_current.and_then(|i| self.find_hits.get(i)) {
            self.anchor = Some(a);
            self.cursor = b;
            self.goal_col = None;
            self.reveal_centered();
        }
    }

    fn reveal_centered(&mut self) {
        self.reveal_col();
        let (line, _) = self.caret();
        while let Some((a, _)) = self.covering(line) {
            self.folds.remove(&a);
        }
        if self.folds.is_empty() {
            if line < self.first_line || line >= self.first_line + self.visible {
                self.first_line = line.saturating_sub(self.visible / 2);
            }
        } else if self.row_of(line).is_none_or(|r| r >= self.visible) {
            let mut top = line;
            for _ in 0..self.visible / 2 {
                top = self.prev_visible(top).unwrap_or(top);
            }
            self.first_line = top;
        }
    }

    pub fn delete_forward(&mut self) {
        if let Some((a, b)) = self.selection() {
            return self.replace(a, b, "");
        }
        if self.cursor < self.rope().len_chars() {
            let to = self.grapheme(self.cursor, true);
            self.replace(self.cursor, to, "");
        }
    }

    /// The grapheme boundary after (or before) char `at`, from `editor_core`
    /// (the same rule the macOS app moves by).
    fn grapheme(&self, at: usize, forward: bool) -> usize {
        let rope = self.rope();
        let Some(id) = self.id else { return at };
        let at = at.min(rope.len_chars());
        let utf16 = rope.char_to_utf16_cu(at) as u64;
        let to = manager::global().locked().grapheme_boundary(id, utf16, forward);
        rope.utf16_cu_to_char((to as usize).min(rope.len_utf16_cu()))
    }

    /// `at`, or the start of the grapheme it falls inside.
    fn snap(&self, at: usize) -> usize {
        if at == 0 {
            return 0;
        }
        let before = self.grapheme(at, false);
        let after = self.grapheme(before, true);
        if after == at { at } else { before }
    }

    pub fn undo(&mut self, redo: bool) {
        let Some(id) = self.id else { return };
        let result = manager::global().locked().undo(id, redo);
        if let Some(result) = result {
            let rope = self.rope();
            let at = (result.selection.end as usize).min(rope.len_utf16_cu());
            self.cursor = rope.utf16_cu_to_char(at);
            self.anchor = None;
            self.extra.clear();
            self.goal_col = None;
            self.refind();
            self.reveal();
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        let (Some(id), Some(path)) = (self.id, self.path.clone()) else { return Ok(()) };
        let prefs = crate::format::prefs();
        self.prepare_for_save(prefs.trim_trailing_whitespace, prefs.insert_final_newline);
        if let Some(rel) = crate::workspace_fs::parse_iso_virtual_path(&path) {
            let text = self.rope().to_string();
            crate::workspace_fs::write_active_file(&rel, text.as_bytes())?;
            manager::global().locked().mark_saved(id);
            self.disk_noted = false;
            return Ok(());
        }
        editor_core::save::save_now(id, &path)?;
        self.disk_noted = false;
        crate::lsp::saved(&path);
        Ok(())
    }

    /// The screen cell of UTF-16 column `col16` on `line` (a language
    /// server's position), clamped to the line's end.
    pub fn cell_at_utf16(&self, rope: &Rope, line: usize, col16: usize) -> usize {
        if line >= rope.len_lines() {
            return 0;
        }
        let start = rope.line_to_char(line);
        let base = rope.char_to_utf16_cu(start);
        let end = line_end(rope, line);
        let at = rope.utf16_cu_to_char((base + col16).min(rope.len_utf16_cu())).min(end);
        col_of(rope, start, at)
    }

    // ── Moving ───────────────────────────────────────────────────────────

    /// Moves the caret; with `extend` the selection follows it (shift).
    pub fn move_caret_extending(&mut self, to: Move, extend: bool) {
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.cursor);
            }
        } else if let Some((a, b)) = self.selection() {
            // Left/Right with a selection go to its edge, as every editor.
            self.anchor = None;
            match to {
                Move::Left => return self.cursor = a,
                Move::Right => return self.cursor = b,
                _ => {}
            }
        } else {
            self.anchor = None;
        }
        self.move_caret(to);
    }

    pub fn move_caret(&mut self, to: Move) {
        let rope = self.rope();
        let len = rope.len_chars();
        let (line, col) = self.caret();
        let last_line = rope.len_lines().saturating_sub(1);
        let vertical = |lines: isize, this: &mut Self| {
            if this.word_wrap && lines.abs() == 1 {
                let chunks = this.line_wrap_ranges(&rope, line);
                let cur_idx = chunk_index_for_col(&chunks, col);
                let cur_start = chunks[cur_idx].0;
                let vgoal = *this.goal_col.get_or_insert(col.saturating_sub(cur_start));
                if lines > 0 {
                    if cur_idx + 1 < chunks.len() {
                        let (s, e) = chunks[cur_idx + 1];
                        let target_col = (s + vgoal).min(if cur_idx + 2 == chunks.len() { e } else { e.saturating_sub(1).max(s) });
                        this.cursor = this.snap(char_at_col(&rope, line, target_col));
                        return;
                    }
                    if let Some(next_line) = this.next_visible(line).filter(|&n| n <= last_line) {
                        let next_chunks = this.line_wrap_ranges(&rope, next_line);
                        let (s, e) = next_chunks[0];
                        let target_col = (s + vgoal).min(if next_chunks.len() == 1 { e } else { e.saturating_sub(1).max(s) });
                        this.cursor = this.snap(char_at_col(&rope, next_line, target_col));
                    }
                } else {
                    if cur_idx > 0 {
                        let (s, e) = chunks[cur_idx - 1];
                        let target_col = (s + vgoal).min(e.saturating_sub(1).max(s));
                        this.cursor = this.snap(char_at_col(&rope, line, target_col));
                        return;
                    }
                    if let Some(prev_line) = this.prev_visible(line) {
                        let prev_chunks = this.line_wrap_ranges(&rope, prev_line);
                        let &(s, e) = prev_chunks.last().unwrap_or(&(0, 0));
                        let target_col = (s + vgoal).min(e);
                        this.cursor = this.snap(char_at_col(&rope, prev_line, target_col));
                    }
                }
                return;
            }
            let goal = *this.goal_col.get_or_insert(col);
            // Over the lines on screen: a folded region is one step.
            let mut target = line;
            for _ in 0..lines.unsigned_abs() {
                target = if lines < 0 { this.prev_visible(target).unwrap_or(target) } else { this.next_visible(target).filter(|&n| n <= last_line).unwrap_or(target) };
            }
            this.cursor = this.snap(char_at_col(&rope, target, goal));
        };
        match to {
            Move::Left => self.cursor = self.grapheme(self.cursor, false),
            Move::Right => self.cursor = self.grapheme(self.cursor, true).min(len),
            Move::Up => vertical(-1, self),
            Move::Down => vertical(1, self),
            Move::PageUp => vertical(-(self.visible as isize - 1).max(1), self),
            Move::PageDown => vertical((self.visible as isize - 1).max(1), self),
            Move::Home => {
                // First non-blank, then the true start (as most editors).
                let start = rope.line_to_char(line);
                let indent = rope.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').count();
                self.cursor = if self.cursor == start + indent { start } else { start + indent };
            }
            Move::End => self.cursor = line_end(&rope, line),
            Move::DocStart => self.cursor = 0,
            Move::DocEnd => self.cursor = len,
            Move::WordLeft => self.cursor = word_left(&rope, self.cursor),
            Move::WordRight => self.cursor = word_right(&rope, self.cursor),
        }
        if !matches!(to, Move::Up | Move::Down | Move::PageUp | Move::PageDown) {
            self.goal_col = None;
        }
        self.reveal();
    }

    /// How far the top line is scrolled up out of view (logical px, less
    /// than a line), for pixel-smooth wheel and trackpad scrolling.
    pub fn scroll_offset(&self) -> f32 {
        if self.scroll_px.0 == self.first_line { self.scroll_px.1 } else { 0.0 }
    }

    /// Scrolls by `px` logical pixels of lines `line_h` tall: whole lines
    /// move `first_line`, the rest stays as the top line's offset.
    pub fn scroll_by_px(&mut self, px: f32, line_h: f32) {
        let total = self.scroll_offset() + px;
        let lines = (total / line_h).floor();
        let before = self.first_line;
        self.scroll(lines as isize);
        let rest = total - lines * line_h;
        // Stopped by the top or the end: no part-line further.
        let moved = self.first_line != before || lines == 0.0;
        let at_end = if self.folds.is_empty() {
            self.first_line >= self.total_lines().saturating_sub(self.visible.min(self.total_lines()))
        } else {
            self.first_line >= self.last_top()
        };
        let rest = if !moved || (at_end && rest > 0.0) { 0.0 } else { rest };
        self.scroll_px = (self.first_line, rest);
    }

    pub fn scroll(&mut self, lines: isize) {
        if self.folds.is_empty() {
            let max = self.total_lines().saturating_sub(self.visible.min(self.total_lines()));
            self.first_line = (self.first_line as isize + lines).clamp(0, max as isize) as usize;
            return;
        }
        let max = self.last_top();
        for _ in 0..lines.unsigned_abs() {
            let next = if lines < 0 { self.prev_visible(self.first_line) } else { self.next_visible(self.first_line).filter(|&n| n <= max) };
            match next {
                Some(n) => self.first_line = n,
                None => break,
            }
        }
    }

    /// Enables or disables soft word wrap for this buffer.
    pub fn set_word_wrap(&mut self, on: bool) {
        self.word_wrap = on;
        if on {
            self.first_col = 0;
        }
        self.reveal();
    }

    fn wrap_width(&self) -> usize {
        self.visible_cols.get().max(20)
    }

    fn line_wrap_ranges(&self, rope: &Rope, line: usize) -> Vec<(usize, usize)> {
        if !self.word_wrap || line >= rope.len_lines() {
            return vec![(0, line_display_width(rope, line))];
        }
        let (text, cells) = display_line(rope, line);
        wrap_ranges(&text, &cells, self.wrap_width())
    }

    /// Scrolls sideways by `cols` cells, as far as the widest line on
    /// screen (and two cells after it) allows.
    pub fn scroll_cols(&mut self, cols: isize) {
        if self.word_wrap {
            self.first_col = 0;
            return;
        }
        if cols < 0 {
            self.first_col = self.first_col.saturating_sub(cols.unsigned_abs());
            return;
        }
        let widest = self.visible_lines().iter().map(|l| l.width).max().unwrap_or(0);
        let max = (widest + 2).saturating_sub(self.visible_cols.get());
        // Not pulled back left when a long line scrolled away vertically.
        self.first_col = (self.first_col + cols as usize).min(max.max(self.first_col));
    }

    /// Scrolls sideways just enough to show the caret's column.
    fn reveal_col(&mut self) {
        if self.word_wrap {
            self.first_col = 0;
            return;
        }
        let (_, col) = self.caret();
        let shown = self.visible_cols.get().max(1);
        if col < self.first_col {
            self.first_col = col;
        } else if col >= self.first_col + shown {
            self.first_col = col + 1 - shown;
        }
    }

    /// Puts `line` at the top (the scrollbar), as far as the end allows.
    pub fn scroll_to(&mut self, line: usize) {
        if self.folds.is_empty() {
            let max = self.total_lines().saturating_sub(self.visible.min(self.total_lines()));
            self.first_line = line.min(max);
            return;
        }
        let line = line.min(self.last_top());
        self.first_line = self.covering(line).map_or(line, |(a, _)| a);
    }

    /// Scrolls just enough to show the caret (opening a fold that hides it).
    fn reveal(&mut self) {
        self.reveal_col();
        let (line, col) = self.caret();
        while let Some((a, _)) = self.covering(line) {
            self.folds.remove(&a);
        }
        if line < self.first_line {
            self.first_line = line;
        } else if self.word_wrap {
            while self.first_line < line && self.screen_pos_of(line, col).is_none_or(|(r, _)| r >= self.visible) {
                match self.next_visible(self.first_line) {
                    Some(next) if next <= line => self.first_line = next,
                    _ => break,
                }
            }
        } else if self.folds.is_empty() {
            if line >= self.first_line + self.visible {
                self.first_line = line + 1 - self.visible;
            }
        } else if self.row_of(line).is_none() {
            // Below the screen: the caret's line becomes the last row.
            let mut top = line;
            for _ in 1..self.visible.max(1) {
                top = self.prev_visible(top).unwrap_or(top);
            }
            self.first_line = top;
        }
    }

    // ── Folding ──────────────────────────────────────────────────────────

    /// Reads the foldable regions again when the text changed since. Big
    /// files (over the core's limit) have none.
    pub fn sync_regions(&mut self) {
        self.read_regions(true);
        // A fold stays while its region is still there (its end may move).
        let regions: BTreeMap<usize, usize> = self.regions.borrow().iter().copied().collect();
        self.folds = std::mem::take(&mut self.folds).into_keys().filter_map(|a| regions.get(&a).map(|&b| (a, b))).collect();
    }

    /// Recomputes the regions when the text changed. While drawing
    /// (`always` false) a big file keeps its last list until a fold
    /// command asks: scanning it on every key would cost the typing.
    fn read_regions(&self, always: bool) {
        let Some(id) = self.id else { return };
        let (version, bytes) = {
            let m = manager::global().locked();
            (m.version(id), m.stats(id).map_or(0, |st| st.bytes))
        };
        if version == self.regions_at.get() || (!always && bytes > 1024 * 1024 && self.regions_at.get().is_some()) {
            return;
        }
        self.regions_at.set(version);
        *self.regions.borrow_mut() = editor_core::syntax::buffer_fold_ranges(id).into_iter().map(|r| (r.start_line, r.end_line)).filter(|(a, b)| b > a).collect();
    }

    /// The fold hiding `line`, the outermost one (first line, last line).
    fn covering(&self, line: usize) -> Option<(usize, usize)> {
        self.folds.range(..line).filter(|(_, &b)| line <= b).map(|(&a, &b)| (a, b)).min_by_key(|&(a, _)| a)
    }

    /// The next line on screen after `line` (skipping folded ones).
    fn next_visible(&self, line: usize) -> Option<usize> {
        let mut n = line + 1;
        while let Some((_, b)) = self.covering(n) {
            n = b + 1;
        }
        (n < self.total_lines()).then_some(n)
    }

    fn prev_visible(&self, line: usize) -> Option<usize> {
        let mut n = line.checked_sub(1)?;
        while let Some((a, _)) = self.covering(n) {
            n = a;
        }
        Some(n)
    }

    /// The highest top line that still fills the screen.
    fn last_top(&self) -> usize {
        let mut top = self.total_lines().saturating_sub(1);
        for _ in 1..self.visible.max(1) {
            match self.prev_visible(top) {
                Some(n) => top = n,
                None => break,
            }
        }
        top
    }

    /// The line on screen row `row` (0 = the top one); past the end, the last.
    pub fn line_at_row(&self, row: usize) -> usize {
        if self.word_wrap {
            return self.pos_at_screen(row, 0).0;
        }
        if self.folds.is_empty() {
            return (self.first_line + row).min(self.total_lines().saturating_sub(1));
        }
        let mut n = self.first_line;
        for _ in 0..row {
            match self.next_visible(n) {
                Some(next) => n = next,
                None => break,
            }
        }
        n
    }

    /// Maps a visual screen `(row, col)` (0-based inside the text area) to
    /// logical `(line, col)` in display cells, accounting for folds and soft
    /// word wrap.
    pub fn pos_at_screen(&self, row: usize, col: usize) -> (usize, usize) {
        if !self.word_wrap {
            return (self.line_at_row(row), self.first_col + col);
        }
        let rope = self.rope();
        let last = rope.len_lines().saturating_sub(1);
        let mut n = self.first_line.min(last);
        let mut vrow = 0usize;
        loop {
            let chunks = self.line_wrap_ranges(&rope, n);
            if row < vrow + chunks.len() {
                let idx = row - vrow;
                let (s, e) = chunks[idx];
                let limit = if idx + 1 == chunks.len() { e } else { e.saturating_sub(1).max(s) };
                return (n, (s + col).min(limit));
            }
            vrow += chunks.len();
            match self.next_visible(n).filter(|&next| next <= last) {
                Some(next) => n = next,
                None => {
                    let &(s, _) = chunks.last().unwrap_or(&(0, 0));
                    return (n, s + col);
                }
            }
        }
    }

    /// Visual `(row, col)` on screen for logical `(line, col)`, if visible.
    pub fn screen_pos_of(&self, line: usize, col: usize) -> Option<(usize, usize)> {
        if !self.word_wrap {
            return self.row_of(line).map(|r| (r, col));
        }
        if line < self.first_line || self.covering(line).is_some() {
            return None;
        }
        let rope = self.rope();
        let last = rope.len_lines().saturating_sub(1);
        let mut n = self.first_line;
        let mut vrow = 0usize;
        while vrow <= self.visible && n <= last {
            let chunks = self.line_wrap_ranges(&rope, n);
            if n == line {
                let idx = chunk_index_for_col(&chunks, col);
                let row = vrow + idx;
                return (row <= self.visible).then(|| (row, col.saturating_sub(chunks[idx].0)));
            }
            vrow += chunks.len();
            n = self.next_visible(n)?;
        }
        None
    }

    /// The screen row of `line`, if it's on screen.
    pub fn row_of(&self, line: usize) -> Option<usize> {
        if line < self.first_line || self.covering(line).is_some() {
            return None;
        }
        if self.folds.is_empty() {
            return (line - self.first_line <= self.visible).then(|| line - self.first_line);
        }
        let mut n = self.first_line;
        for row in 0..=self.visible {
            if n == line {
                return Some(row);
            }
            n = self.next_visible(n)?;
        }
        None
    }

    /// The innermost region around `line` (first line, last line).
    fn region_around(&self, line: usize, folded: Option<bool>) -> Option<(usize, usize)> {
        self.regions
            .borrow()
            .iter()
            .copied()
            .filter(|&(a, b)| a <= line && line <= b && folded.is_none_or(|f| self.folds.contains_key(&a) == f))
            .max_by_key(|&(a, _)| a)
    }

    /// Fold (⌥⌘←): the innermost unfolded region around the caret. The
    /// caret moves to its first line.
    pub fn fold(&mut self) -> bool {
        self.sync_regions();
        let (line, _) = self.caret();
        let Some((a, b)) = self.region_around(line, Some(false)) else { return false };
        self.folds.insert(a, b);
        if line != a {
            let rope = self.rope();
            self.cursor = line_end(&rope, a);
            self.anchor = None;
        }
        self.reveal();
        true
    }

    /// Unfold (⌥⌘→): the region folded on the caret's line, else the
    /// innermost folded one around it.
    pub fn unfold(&mut self) -> bool {
        self.sync_regions();
        let (line, _) = self.caret();
        let at = if self.folds.contains_key(&line) { Some(line) } else { self.region_around(line, Some(true)).map(|(a, _)| a) };
        at.is_some_and(|a| self.folds.remove(&a).is_some())
    }

    pub fn fold_all(&mut self) {
        self.sync_regions();
        self.folds = self.regions.borrow().iter().copied().collect();
        self.reveal_line_start();
    }

    pub fn unfold_all(&mut self) {
        self.folds.clear();
    }

    /// The gutter's marker on `line` was clicked: folds or unfolds there.
    pub fn toggle_fold_at(&mut self, line: usize) {
        self.sync_regions();
        let region = self.regions.borrow().iter().find(|&&(a, _)| a == line).copied();
        if let (None, Some((_, end))) = (self.folds.remove(&line), region) {
            self.folds.insert(line, end);
            // A caret inside goes to the fold's first line.
            let (caret, _) = self.caret();
            if caret > line && caret <= end {
                let rope = self.rope();
                self.cursor = line_end(&rope, line);
                self.anchor = None;
            }
        }
    }

    /// After Fold All: the caret's line may now be hidden, so it goes to
    /// the first line of the fold that hides it.
    fn reveal_line_start(&mut self) {
        let (line, _) = self.caret();
        if let Some((a, _)) = self.covering(line) {
            let rope = self.rope();
            self.cursor = line_end(&rope, a);
            self.anchor = None;
        }
        if self.covering(self.first_line).is_some() {
            self.first_line = self.covering(self.first_line).map_or(self.first_line, |(a, _)| a);
        }
    }

    /// 0 none, 1 a region starts here, 2 it's folded.
    fn fold_mark(&self, line: usize) -> u8 {
        if self.folds.contains_key(&line) {
            2
        } else if self.regions.borrow().binary_search_by_key(&line, |&(a, _)| a).is_ok() {
            1
        } else {
            0
        }
    }

    // ── Drawing ──────────────────────────────────────────────────────────

    /// The visible lines, ready to draw.
    pub fn visible_lines(&self) -> Vec<LineView> {
        let rope = self.rope();
        // Two past the rows that fit: the top one may be scrolled partly out.
        let end = (self.first_line + self.visible + 2).min(rope.len_lines());
        let selection = self.selection();
        let current = self.find_current.and_then(|i| self.find_hits.get(i)).copied();
        self.read_regions(false);
        // The lines on screen: with folds, the hidden ones skipped.
        let numbers: Vec<usize> = if self.folds.is_empty() {
            (self.first_line..end).collect()
        } else {
            std::iter::successors(Some(self.first_line).filter(|&n| n < rope.len_lines()), |&n| self.next_visible(n)).take(self.visible + 2).collect()
        };
        let mut tree = self.tree_spans(&rope, &numbers);
        let brackets = self.bracket_pair();
        let max_rows = self.visible + 2;
        let mut out = Vec::with_capacity(max_rows);
        for n in numbers {
            let (text, cells) = display_line(&rope, n);
            let runs = match tree.as_mut().and_then(|t| t.remove(&n)) {
                Some(spans) => tree_runs(&rope, n, &spans),
                None => {
                    let runs = match &self.grammar {
                        Some(g) => g.runs(&text),
                        None if text.is_empty() => Vec::new(),
                        None => vec![(0, text.clone(), Kind::Plain)],
                    };
                    // Runs start at a char of the drawn text; place them by cell.
                    runs.into_iter().map(|(at, t, k)| (cells[at], t, k)).collect()
                }
            };
            let (start, stop) = (rope.line_to_char(n), line_end(&rope, n));
            let cols = |a: usize, b: usize| (col_of(&rope, start, a.max(start)), col_of(&rope, start, b.min(stop)));
            // A selection running past the line's end shows one cell
            // more: the line break is selected too.
            let selected = selection.filter(|(a, b)| *a <= stop && *b > start).map(|(a, b)| {
                let (from, to) = cols(a, b);
                (from, if b > stop { to + 1 } else { to })
            });
            let first_hit = self.find_hits.partition_point(|(_, b)| *b <= start);
            let hits = self.find_hits[first_hit..]
                .iter()
                .take_while(|(a, _)| *a < stop.max(start + 1))
                .map(|&(a, b)| {
                    let (from, to) = cols(a, b);
                    (from, to.max(from + 1), Some((a, b)) == current)
                })
                .collect();
            let width = cells.last().copied().unwrap_or(0);
            let (extra_carets, extra_selected) = self.extras_on_line(start, stop);
            let brackets = brackets.iter().flat_map(|&(a, b)| [a, b]).filter(|&c| (start..stop).contains(&c)).map(|c| col_of(&rope, start, c)).collect();
            let base = LineView {
                number: n,
                runs,
                selected,
                hits,
                fold: self.fold_mark(n),
                width,
                extra_carets,
                extra_selected,
                squiggles: Vec::new(),
                brackets,
                problem: 0,
                wrap_start: 0,
                wrap_last: true,
            };
            if self.word_wrap {
                let chunks = wrap_ranges(&text, &cells, self.wrap_width());
                for lv in slice_line_view(base, &chunks) {
                    out.push(lv);
                    if out.len() >= max_rows {
                        return out;
                    }
                }
            } else {
                out.push(base);
            }
        }
        out
    }
}

impl Editor {
    /// Tree-sitter's spans for `lines` (on screen, in order; folds may skip
    /// some), by line. `None` when the file's language has no tree here.
    fn tree_spans(&self, rope: &Rope, lines: &[usize]) -> Option<LineSpans> {
        let id = self.id?;
        let first = *lines.first()?;
        if !editor_core::syntax::tree::has_language(id) {
            return None;
        }
        let version = manager::global().locked().version(id);
        let mut out = std::collections::HashMap::new();
        // One query per run of consecutive lines: a folded region between
        // them isn't highlighted for nothing.
        let mut start = first;
        for (i, &n) in lines.iter().enumerate() {
            let next = lines.get(i + 1).copied();
            if next == Some(n + 1) {
                continue;
            }
            let spans = editor_core::syntax::tree::highlight_lines(id, version, rope, start, n)?;
            out.extend((start..=n).zip(spans));
            if let Some(next) = next {
                start = next;
            }
        }
        Some(out)
    }
}

type TreeHighlight = editor_core::syntax::tree::Highlight;

impl Editor {
    /// The bracket at the caret (or just before it) and its partner, as
    /// chars: from the syntax tree, else counted (no selection only).
    pub fn bracket_pair(&self) -> Option<(usize, usize)> {
        let id = self.id?;
        if self.anchor.is_some() {
            return None;
        }
        let rope = self.rope();
        let at = self.cursor.min(rope.len_chars());
        if editor_core::syntax::tree::has_language(id) {
            let version = manager::global().locked().version(id);
            let (a, b) = editor_core::syntax::tree::matching_bracket(id, version, &rope, rope.char_to_byte(at))?;
            return Some((rope.byte_to_char(a), rope.byte_to_char(b)));
        }
        const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
        for c in [Some(at), at.checked_sub(1)].into_iter().flatten().filter(|&c| c < rope.len_chars()) {
            let ch = rope.char(c);
            let Some(&(open, close)) = PAIRS.iter().find(|(o, cl)| *o == ch || *cl == ch) else { continue };
            // Counted, at most this far (a huge file isn't scanned per key).
            let limit = 20_000;
            let mut depth = 0i32;
            if ch == open {
                for (i, x) in rope.chars_at(c).enumerate().take(limit) {
                    depth += (x == open) as i32 - (x == close) as i32;
                    if depth == 0 {
                        return Some((c, c + i));
                    }
                }
            } else {
                let mut chars = rope.chars_at(c + 1);
                let mut i = c + 1;
                while let Some(x) = chars.prev() {
                    i -= 1;
                    depth += (x == close) as i32 - (x == open) as i32;
                    if depth == 0 {
                        return Some((c, i));
                    }
                    if c + 1 - i > limit {
                        break;
                    }
                }
            }
        }
        None
    }
}

/// Tells the core which tree-sitter grammar the file at `path` uses.
fn set_tree_language(id: BufferId, path: &Path) {
    let language = path.to_str().and_then(editor_core::syntax::tree::language_for_path);
    editor_core::syntax::tree::set_buffer_language(id, language);
}

/// A line's drawn runs (cell, text, kind) from tree-sitter's spans (bytes
/// from the line's start); tabs drawn as spaces to their stop.
fn tree_runs(rope: &Rope, line: usize, spans: &[(usize, usize, TreeHighlight)]) -> Vec<(usize, String, Kind)> {
    let kind_of = |h: TreeHighlight| match h {
        TreeHighlight::Plain => Kind::Plain,
        TreeHighlight::Keyword => Kind::Keyword,
        TreeHighlight::Type => Kind::Type,
        TreeHighlight::String => Kind::String,
        TreeHighlight::Comment => Kind::Comment,
        TreeHighlight::Number => Kind::Number,
        TreeHighlight::Function => Kind::Call,
        TreeHighlight::Attribute => Kind::Attribute,
    };
    let mut runs: Vec<(usize, String, Kind)> = Vec::new();
    let (mut byte, mut x, mut span) = (0, 0, 0);
    for c in rope.line(line).chars() {
        if c == '\n' || c == '\r' {
            break;
        }
        while span < spans.len() && spans[span].1 <= byte {
            span += 1;
        }
        let kind = spans.get(span).filter(|s| s.0 <= byte).map_or(Kind::Plain, |s| kind_of(s.2));
        let w = width(c, x);
        match runs.last_mut() {
            Some(run) if run.2 == kind => {}
            _ => runs.push((x, String::new(), kind)),
        }
        let run = runs.last_mut().expect("pushed");
        if c == '\t' {
            run.1.extend(std::iter::repeat_n(' ', w));
        } else {
            run.1.push(c);
        }
        x += w;
        byte += c.len_utf8();
    }
    runs
}

/// One line as drawn: colored runs, the selected columns and find matches
/// (`from`, `to`, is the current one).
pub struct LineView {
    pub number: usize,
    pub runs: Vec<(usize, String, Kind)>,
    pub selected: Option<(usize, usize)>,
    pub hits: Vec<(usize, usize, bool)>,
    /// The gutter's fold marker: 0 none, 1 foldable, 2 folded ("⋯" after the text).
    pub fold: u8,
    /// The line's width in cells.
    pub width: usize,
    /// The other carets' columns on this line, and their selections.
    pub extra_carets: Vec<usize>,
    pub extra_selected: Vec<(usize, usize)>,
    /// Problems a language server found here: (from cell, to cell,
    /// severity 1 error … 4 hint), drawn as wavy underlines.
    pub squiggles: Vec<(usize, usize, u8)>,
    /// Cells of the bracket at the caret and its partner (boxed).
    pub brackets: Vec<usize>,
    /// The worst problem on the line (1 error, 2 warning…; 0 none): its
    /// number takes the color.
    pub problem: u8,
    /// Soft word wrap: starting cell column of this visual segment within the
    /// logical line (0 on the first visual row or when wrap is off).
    pub wrap_start: usize,
    /// True on the last visual segment of a logical line (or when wrap is off).
    pub wrap_last: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Space,
    Break,
    Word,
    Punct,
}

fn class(c: char) -> Class {
    match c {
        '\n' | '\r' => Class::Break,
        c if c.is_whitespace() => Class::Space,
        c if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Punct,
    }
}

/// The word (or run of spaces or punctuation) at `at`: the char right of
/// it, else the one left of it. `None` on an empty line.
fn word_range(rope: &Rope, at: usize) -> Option<(usize, usize)> {
    let class_here = |i: usize| (i < rope.len_chars()).then(|| class(rope.char(i))).filter(|k| *k != Class::Break);
    let k = class_here(at).or_else(|| at.checked_sub(1).and_then(class_here))?;
    let (mut a, mut b) = (at, at);
    while a > 0 && class(rope.char(a - 1)) == k {
        a -= 1;
    }
    while b < rope.len_chars() && class(rope.char(b)) == k {
        b += 1;
    }
    Some((a, b))
}

/// Line `line` as a char range, its line break included.
fn line_range(rope: &Rope, line: usize) -> (usize, usize) {
    let line = line.min(rope.len_lines().saturating_sub(1));
    let end = if line + 1 < rope.len_lines() { rope.line_to_char(line + 1) } else { rope.len_chars() };
    (rope.line_to_char(line), end)
}

/// Start of the word before `at`: skips spaces, then one run of word or
/// punctuation chars. A line break is its own stop.
fn word_left(rope: &Rope, at: usize) -> usize {
    let mut i = at.min(rope.len_chars());
    while i > 0 && class(rope.char(i - 1)) == Class::Space {
        i -= 1;
    }
    if i == 0 {
        return 0;
    }
    let k = class(rope.char(i - 1));
    if k == Class::Break {
        return if i == at { i - 1 } else { i };
    }
    while i > 0 && class(rope.char(i - 1)) == k {
        i -= 1;
    }
    i
}

/// End of the word after `at` (the mirror of `word_left`).
fn word_right(rope: &Rope, at: usize) -> usize {
    let len = rope.len_chars();
    let mut i = at.min(len);
    while i < len && class(rope.char(i)) == Class::Space {
        i += 1;
    }
    if i == len {
        return len;
    }
    let k = class(rope.char(i));
    if k == Class::Break {
        return if i == at { i + 1 } else { i };
    }
    while i < len && class(rope.char(i)) == k {
        i += 1;
    }
    i
}

/// On-screen column of char `at`, on the line starting at char `start`.
fn col_of(rope: &Rope, start: usize, at: usize) -> usize {
    if at <= start {
        return 0;
    }
    rope.slice(start..at).chars().fold(0, |x, c| x + width(c, x))
}

/// Cells char `c` takes when it starts at column `x`.
fn width(c: char, x: usize) -> usize {
    match c {
        '\t' => TAB - x % TAB,
        c => unicode_width::UnicodeWidthChar::width(c).unwrap_or(1),
    }
}

fn utf16_selection(rope: &Rope, start: usize, end: usize) -> Selection {
    Selection { start: rope.char_to_utf16_cu(start) as u64, end: rope.char_to_utf16_cu(end) as u64 }
}

/// End of a line, before its line break.
fn line_end(rope: &Rope, line: usize) -> usize {
    let start = rope.line_to_char(line);
    let chars: Vec<char> = rope.line(line).chars().collect();
    let mut len = chars.len();
    while len > 0 && (chars[len - 1] == '\n' || chars[len - 1] == '\r') {
        len -= 1;
    }
    start + len
}

/// The char boundary on `line` nearest on-screen column `col` (a click in
/// a char's right half lands after it). Zero-width marks stay with their base.
fn char_at_col(rope: &Rope, line: usize, col: usize) -> usize {
    let start = rope.line_to_char(line);
    let end = line_end(rope, line);
    let mut at = start;
    let mut x = 0;
    for c in rope.slice(start..end).chars() {
        let w = width(c, x);
        if w > 0 && col < x + w.div_ceil(2) {
            break;
        }
        x += w;
        at += 1;
    }
    at
}

/// A line as drawn (no line break, tabs expanded to their stop) and the
/// cell each of its chars starts at (one more entry: the end).
fn display_line(rope: &Rope, line: usize) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut cells = Vec::new();
    let mut x = 0;
    for c in rope.line(line).chars() {
        match c {
            '\n' | '\r' => {}
            '\t' => {
                for _ in 0..width(c, x) {
                    cells.push(x);
                    out.push(' ');
                    x += 1;
                }
            }
            c => {
                cells.push(x);
                out.push(c);
                x += width(c, x);
            }
        }
    }
    cells.push(x);
    (out, cells)
}

fn line_display_width(rope: &Rope, line: usize) -> usize {
    if line >= rope.len_lines() {
        return 0;
    }
    let mut x = 0;
    for c in rope.line(line).chars() {
        if c != '\n' && c != '\r' {
            x += width(c, x);
        }
    }
    x
}

/// Splits a logical line into contiguous visual column segments `(start, end)`
/// each at most `max_cols` wide, preferring whitespace boundaries and falling
/// back to hard-wrapping tokens wider than `max_cols`.
pub fn wrap_ranges(text: &str, cells: &[usize], max_cols: usize) -> Vec<(usize, usize)> {
    let total = cells.last().copied().unwrap_or(0);
    if max_cols == 0 || total <= max_cols {
        return vec![(0, total)];
    }
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut last_break: Option<usize> = None;
    for (idx, c) in text.chars().enumerate() {
        let col = cells[idx];
        let next_col = cells[idx + 1];
        if next_col.saturating_sub(seg_start) > max_cols {
            if let Some(brk) = last_break.filter(|&b| b > seg_start) {
                out.push((seg_start, brk));
                seg_start = brk;
                last_break = None;
            }
            if next_col.saturating_sub(seg_start) > max_cols {
                if col > seg_start {
                    out.push((seg_start, col));
                    seg_start = col;
                } else {
                    out.push((seg_start, next_col));
                    seg_start = next_col;
                }
                last_break = None;
            }
        }
        if c.is_whitespace() {
            last_break = Some(next_col);
        }
    }
    if seg_start < total || out.is_empty() {
        out.push((seg_start, total));
    }
    out
}

fn chunk_index_for_col(chunks: &[(usize, usize)], col: usize) -> usize {
    for (i, &(_, end)) in chunks.iter().enumerate() {
        if col < end || i + 1 == chunks.len() {
            return i;
        }
    }
    chunks.len().saturating_sub(1)
}

fn clip_span(span: (usize, usize), from: usize, to: usize, is_last: bool) -> Option<(usize, usize)> {
    let hi_bound = if is_last { span.1.max(to) } else { to };
    let a = span.0.max(from);
    let b = span.1.min(hi_bound);
    (b > a).then(|| (a - from, b - from))
}

fn slice_line_view(base: LineView, chunks: &[(usize, usize)]) -> Vec<LineView> {
    if chunks.len() <= 1 {
        return vec![base];
    }
    let count = chunks.len();
    chunks
        .iter()
        .enumerate()
        .map(|(idx, &(from, to))| {
            let is_first = idx == 0;
            let is_last = idx + 1 == count;
            let mut runs = Vec::new();
            for (run_col, text, kind) in &base.runs {
                let mut x = *run_col;
                let mut seg_start: Option<usize> = None;
                let mut seg_text = String::new();
                for c in text.chars() {
                    let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    let in_chunk = if w == 0 {
                        seg_start.is_some()
                    } else {
                        x >= from && x < to
                    };
                    if in_chunk {
                        if seg_start.is_none() {
                            seg_start = Some(x - from);
                        }
                        seg_text.push(c);
                    }
                    x += w;
                    if x >= to && w > 0 {
                        break;
                    }
                }
                if let Some(start) = seg_start {
                    runs.push((start, seg_text, *kind));
                }
            }
            let selected = base.selected.and_then(|s| clip_span(s, from, to, is_last));
            let extra_selected = base
                .extra_selected
                .iter()
                .filter_map(|&s| clip_span(s, from, to, is_last))
                .collect();
            let hits = base
                .hits
                .iter()
                .filter_map(|&(a, b, cur)| clip_span((a, b), from, to, is_last).map(|(x, y)| (x, y, cur)))
                .collect();
            let contains = |c: usize| c >= from && (c < to || (is_last && c <= to));
            let extra_carets = base.extra_carets.iter().copied().filter(|&c| contains(c)).map(|c| c - from).collect();
            let brackets = base.brackets.iter().copied().filter(|&c| contains(c)).map(|c| c - from).collect();
            LineView {
                number: base.number,
                runs,
                selected,
                hits,
                fold: if is_first { base.fold } else { 0 },
                width: to.saturating_sub(from),
                extra_carets,
                extra_selected,
                squiggles: Vec::new(),
                brackets,
                problem: if is_first { base.problem } else { 0 },
                wrap_start: from,
                wrap_last: is_last,
            }
        })
        .collect()
}

/// Buffers shown in more than one pane: how many more (`Editor::share`).
static SHARED: std::sync::Mutex<std::collections::BTreeMap<BufferId, usize>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// An editor lets go of its buffer: freed when no other pane shows it.
fn release(id: BufferId) {
    {
        let mut shared = SHARED.locked();
        if let Some(n) = shared.get_mut(&id) {
            *n -= 1;
            if *n == 0 {
                shared.remove(&id);
            }
            return;
        }
    }
    manager::global().locked().close(id);
}

/// Reads `path` into a new core buffer. The file is memory-mapped while
/// the rope is built, so a big file isn't also held as a `String` (whose
/// pages the allocator kept: a 160 MB file cost 160 MB more for good).
fn open_buffer(path: &Path) -> std::io::Result<BufferId> {
    let file = std::fs::File::open(path)?;
    // SAFETY: the mapping lives only for this call. Another program
    // truncating the file during these milliseconds could fault the read;
    // editors accept that window. An empty file can't be mapped: it's "".
    let map = match file.metadata()?.len() {
        0 => None,
        // SAFETY: the file is opened read-only; a change made by another program while it's mapped only garbles this read, which is UTF-8 checked.
        _ => Some(unsafe { memmap2::Mmap::map(&file)? }),
    };
    let text = match &map {
        Some(map) => std::str::from_utf8(map).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?,
        None => "",
    };
    Ok(manager::global().locked().open(text))
}

/// A Markdown file, by its extension: the ones with a preview.
pub fn is_markdown_path(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdown"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_changed_on_disk_reloads_or_is_kept() {
        use editor_core::buffer::BufferStaleness as Disk;
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-disk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();
        e.go_to_line(2);
        assert_eq!(e.disk_state(), Disk::Fresh);

        // Changed by someone else: the clean buffer reloads, caret clamped.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "ONE\n").unwrap();
        assert_eq!(e.disk_state(), Disk::ModifiedExternally);
        assert!(e.reload());
        assert_eq!(e.rope().to_string(), "ONE\n");
        assert!(e.cursor <= 4 && !e.is_dirty());
        assert_eq!(e.disk_state(), Disk::Fresh);

        // Edited here and changed there: keeping mine makes the save plain.
        e.insert("x");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&path, "theirs\n").unwrap();
        assert_eq!(e.disk_state(), Disk::ModifiedExternally);
        e.keep_mine();
        assert_eq!(e.disk_state(), Disk::Fresh);
        e.save().unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains('x'));
        // Our own save isn't a change on disk.
        assert_eq!(e.disk_state(), Disk::Fresh);

        std::fs::remove_file(&path).unwrap();
        assert_eq!(e.disk_state(), Disk::DeletedExternally);
        e.close();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn scrolls_sideways_and_follows_the_caret() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-hscroll-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wide.txt");
        std::fs::write(&path, format!("{}\nshort", "x".repeat(100))).unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();
        e.visible_cols.set(40);

        e.scroll_cols(30);
        assert_eq!(e.first_col, 30);
        e.scroll_cols(1000);
        assert_eq!(e.first_col, 62, "stops two cells after the widest line");
        e.scroll_cols(-100);
        assert_eq!(e.first_col, 0);

        // The caret past the right edge brings its column into view, and back.
        e.move_caret(Move::End);
        assert_eq!(e.first_col, 100 + 1 - 40);
        e.move_caret(Move::Home);
        assert_eq!(e.first_col, 0);
        e.close();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn typing_moving_and_undo() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.txt");
        std::fs::write(&path, "one\n\ttwo\nthree").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();

        e.move_caret(Move::Down);
        assert_eq!(e.caret(), (1, 0));
        e.move_caret(Move::Home);
        assert_eq!(e.caret(), (1, TAB), "Home goes to the first non-blank");
        e.insert("x");
        assert_eq!(e.rope().to_string(), "one\n\txtwo\nthree");
        e.newline();
        assert_eq!(e.rope().to_string(), "one\n\tx\n\ttwo\nthree");
        assert!(e.is_dirty());
        e.undo(false);
        e.undo(false);
        assert_eq!(e.rope().to_string(), "one\n\ttwo\nthree");
        e.move_caret(Move::DocEnd);
        assert_eq!(e.caret(), (2, 5));
        e.backspace();
        e.save().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n\ttwo\nthre");
        assert!(!e.is_dirty());
    }

    #[test]
    fn selection_and_find() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-sel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.txt");
        std::fs::write(&path, "alpha beta\nBeta gamma\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();

        for _ in 0..5 {
            e.move_caret_extending(Move::Right, true);
        }
        assert_eq!(e.selected_text().as_deref(), Some("alpha"));
        e.insert("omega");
        assert_eq!(e.rope().to_string(), "omega beta\nBeta gamma\n");
        assert_eq!(e.selection(), None);

        e.set_find("beta", FindOptions::default());
        assert_eq!(e.find_status(), "1 of 2");
        assert_eq!(e.selected_text().as_deref(), Some("beta"));
        e.find_next(false);
        assert_eq!(e.selected_text().as_deref(), Some("Beta"), "case-insensitive");
        let lines = e.visible_lines();
        assert_eq!(lines[1].selected, Some((0, 4)));
        assert_eq!(lines[0].hits, vec![(6, 10, false)]);
        assert_eq!(lines[1].hits, vec![(0, 4, true)]);
        e.backspace();
        assert_eq!(e.find_hits.len(), 1, "matches follow edits");

        e.select_all();
        e.move_caret_extending(Move::Left, false);
        assert_eq!(e.cursor, 0, "Left collapses to the selection's start");
        e.press(1, 2, false);
        e.drag(0, 3);
        // Text is now "omega beta\n gamma\n": from line 1 col 2 back to line 0 col 3.
        assert_eq!(e.selected_text().as_deref(), Some("ga beta\n g"));
    }

    #[test]
    fn words_lines_and_replace() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-word-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.txt");
        std::fs::write(&path, "let foo_bar = a.b;\nfoo again foo\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();

        e.move_caret(Move::WordRight);
        assert_eq!(e.cursor, 3);
        e.move_caret(Move::WordRight);
        assert_eq!(e.cursor, 11, "foo_bar is one word");
        e.move_caret(Move::WordRight);
        assert_eq!(e.cursor, 13, "= is a punctuation run");
        e.move_caret(Move::End);
        e.move_caret(Move::WordRight);
        assert_eq!(e.caret(), (1, 0), "a line break is its own stop");
        e.move_caret(Move::WordLeft);
        assert_eq!(e.caret(), (0, 18));
        e.move_caret(Move::WordLeft);
        assert_eq!(e.cursor, 17, "; then b");

        e.select_word_at(0, 6);
        assert_eq!(e.selected_text().as_deref(), Some("foo_bar"));
        e.drag(0, 6);
        assert_eq!(e.selected_text().as_deref(), Some("foo_bar"), "a jitter mid-double-click keeps the word");
        e.drag(0, 4);
        assert_eq!(e.selected_text().as_deref(), Some("foo_bar"));
        e.drag(0, 14);
        assert_eq!(e.selected_text().as_deref(), Some("foo_bar = a"), "drag grows by words");
        e.drag(0, 1);
        assert_eq!(e.selected_text().as_deref(), Some("let foo_bar"), "and backwards");
        e.select_line(1);
        assert_eq!(e.selected_text().as_deref(), Some("foo again foo\n"));

        e.press(0, 11, false);
        e.delete_word(false);
        assert_eq!(e.rope().to_string(), "let  = a.b;\nfoo again foo\n");
        e.undo(false);

        e.move_caret_extending(Move::DocStart, false);
        e.set_find("FOO", FindOptions::default());
        assert_eq!(e.find_status(), "1 of 3");
        e.replace_current("x");
        assert_eq!(e.rope().to_string(), "let x_bar = a.b;\nfoo again foo\n");
        assert_eq!(e.find_status(), "1 of 2");
        assert_eq!(e.replace_all("y"), 2);
        assert_eq!(e.rope().to_string(), "let x_bar = a.b;\ny again y\n");
        e.undo(false);
        assert_eq!(e.rope().to_string(), "let x_bar = a.b;\nfoo again foo\n", "replace all is one undo step");

        let re = FindOptions { regex: true, match_case: true };
        e.set_find(r"(\w+) again", re);
        assert_eq!(e.find_status(), "1 of 1");
        assert_eq!(e.replace_all("again $1"), 1);
        assert_eq!(e.rope().to_string(), "let x_bar = a.b;\nagain foo foo\n", "groups expand");
        e.set_find("FOO", FindOptions { regex: false, match_case: true });
        assert_eq!(e.find_status(), "No results");
        e.set_find("(", re);
        assert_eq!(e.find_status(), "Invalid pattern");

        e.set_text("Foo foo FOO\n");
        e.preserve_case = true;
        e.set_find("foo", FindOptions::default());
        assert_eq!(e.replace_all("bar"), 3);
        assert_eq!(e.rope().to_string(), "Bar bar BAR\n", "preserve case");
    }

    #[test]
    fn tree_sitter_colors_a_comment_over_several_lines() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-tree-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.rs");
        std::fs::write(&path, "/* a\n\tfn b */\nfn c() {}\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();
        let lines = e.visible_lines();
        assert_eq!(lines[1].runs, vec![(0, "    fn b */".to_string(), Kind::Comment)], "inside the comment, the tab drawn to its stop");
        assert_eq!(lines[2].runs[0], (0, "fn".to_string(), Kind::Keyword));
        // Typed: the tree follows the text.
        e.press(0, 0, false);
        e.insert("// x\n");
        assert_eq!(e.visible_lines()[0].runs, vec![(0, "// x".to_string(), Kind::Comment)]);
        // The bracket at the caret pairs by the tree; one in a comment doesn't.
        e.set_text("fn c() { let s = \"}\"; }\n// {\n");
        e.cursor = 7;
        let pair = e.bracket_pair().unwrap();
        assert_eq!((pair.0, pair.1), (7, 22));
        e.cursor = 27;
        assert_eq!(e.bracket_pair(), None, "a comment's brace");
        e.close();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wide_chars_graphemes_and_tab_stops() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-wide-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.txt");
        std::fs::write(&path, "漢字x\n🇮🇩e\u{301}!\nab\tc\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();

        e.move_caret(Move::Right);
        assert_eq!(e.caret(), (0, 2), "a CJK char is two cells");
        e.move_caret(Move::Right);
        e.move_caret(Move::Right);
        assert_eq!(e.caret(), (0, 5));
        e.press(0, 2, false);
        assert_eq!(e.cursor, 1, "a click at 字's left edge lands before it");

        e.press(1, 0, false);
        e.move_caret(Move::Right);
        assert_eq!(e.cursor - e.rope().line_to_char(1), 2, "the flag is one step");
        e.move_caret(Move::Right);
        assert_eq!(e.cursor - e.rope().line_to_char(1), 4, "e + accent is one step");
        e.backspace();
        assert_eq!(e.rope().line(1).to_string(), "🇮🇩!\n", "Backspace removes the whole cluster");

        e.press(2, 99, false);
        assert_eq!(e.caret(), (2, 5), "ab⇥ reaches column 4, c ends at 5");
        let line = &e.visible_lines()[2];
        assert_eq!(line.runs[0].1, "ab  c", "the tab fills to its stop");
        assert_eq!(e.visible_lines()[0].runs, vec![(0, "漢字x".to_string(), Kind::Plain)]);
    }

    #[test]
    fn soft_word_wrap_slices_runs_moves_vertically_and_maps_clicks() {
        let mut e = Editor::new();
        e.id = Some(manager::global().locked().open("alpha beta gamma delta epsilon zeta\nshort\n"));
        e.visible = 10;
        e.visible_cols.set(20);
        e.set_word_wrap(true);

        let lines = e.visible_lines();
        assert!(lines.len() >= 3, "long line should wrap into multiple visual rows: got {}", lines.len());
        assert_eq!(lines[0].number, 0);
        assert_eq!(lines[0].wrap_start, 0);
        assert!(!lines[0].wrap_last);
        assert_eq!(lines[1].number, 0);
        assert!(lines[1].wrap_start > 0);
        assert!(lines[1].wrap_last);
        assert_eq!(lines[2].number, 1);
        assert_eq!(lines[2].wrap_start, 0);

        // Moving down steps from visual chunk 0 to visual chunk 1 of the same logical line
        e.press(0, 2, false);
        assert_eq!(e.screen_pos_of(0, 2), Some((0, 2)));
        e.move_caret(Move::Down);
        let (line, col) = e.caret();
        assert_eq!(line, 0, "Down from chunk 0 stays on logical line 0");
        assert_eq!(col, lines[1].wrap_start + 2);
        assert_eq!(e.screen_pos_of(line, col), Some((1, 2)));

        // Moving down again enters logical line 1
        e.move_caret(Move::Down);
        assert_eq!(e.caret(), (1, 2));

        // Clicking visual row 1 maps back into chunk 1 of logical line 0
        assert_eq!(e.pos_at_screen(1, 3), (0, lines[1].wrap_start + 3));
        assert_eq!(e.pos_at_screen(2, 1), (1, 1));
    }
}
