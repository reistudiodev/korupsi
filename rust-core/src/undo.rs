//! Per-buffer undo history, kept next to the rope it edits.
//!
//! Hybrid storage: a small edit is kept as a diff (char offset, removed and
//! inserted text, UTF-8); a large one keeps the whole rope from before it.
//! `Rope::clone` shares nodes, so that costs a few KB however big the file.
//!
//! Typing coalesces: consecutive, adjacent inserts (or backspaces, or forward
//! deletes) less than `COALESCE_WINDOW` apart are one step, broken after a
//! word (a space following text), by `seal` (the caret moved) or by a
//! different kind of edit. Commands made of many edits wrap them in
//! `begin_group`/`end_group`.
//!
//! The history is bounded by step count and by bytes; the oldest steps go
//! first. Selections are opaque to Rust: Swift hands its UTF-16 selection in
//! and gets it back on undo/redo.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ropey::Rope;
use unicode_segmentation::UnicodeSegmentation;

/// Edits whose removed + inserted text reaches this keep a rope snapshot
/// instead of a copy of the text.
pub(crate) const LARGE_EDIT_BYTES: usize = 64 * 1024;
/// Rough bookkeeping cost of a snapshot, besides the text it removed: the
/// rope nodes it alone keeps alive (a leaf and its path).
const SNAPSHOT_COST: usize = 4 * 1024;
/// Rough fixed cost of a step and of a change, besides their text.
const STEP_OVERHEAD: usize = 64;
const COALESCE_WINDOW: Duration = Duration::from_secs(1);

pub(crate) const DEFAULT_MAX_STEPS: usize = 2_000;
pub(crate) const DEFAULT_MAX_BYTES: usize = 32 << 20;

/// A selection as Swift sees it (UTF-16 offsets). Opaque to Rust.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Debug)]
pub(crate) enum Change {
    /// `removed` was replaced by `inserted` at char offset `at`.
    Text { at: usize, removed: String, inserted: String },
    /// The whole text on the other side of this step. Applying swaps it with
    /// the current rope, so the same change serves undo and redo. The
    /// `usize` is what it alone keeps alive: the text the edit removed
    /// (shared nodes cost nothing, but a deletion's text has to stay).
    Snapshot(Rope, usize),
}

impl Change {
    fn cost(&self) -> usize {
        STEP_OVERHEAD
            + match self {
                Change::Text { removed, inserted, .. } => removed.len() + inserted.len(),
                Change::Snapshot(_, removed) => SNAPSHOT_COST + removed,
            }
    }

    /// Undoes this change on `rope`.
    fn revert(&mut self, rope: &mut Rope) {
        match self {
            Change::Text { at, removed, inserted } => {
                let n = inserted.chars().count();
                rope.remove(*at..*at + n);
                rope.insert(*at, removed);
            }
            Change::Snapshot(other, _) => std::mem::swap(rope, other),
        }
    }

    /// Redoes this change on `rope`.
    fn reapply(&mut self, rope: &mut Rope) {
        match self {
            Change::Text { at, removed, inserted } => {
                let n = removed.chars().count();
                rope.remove(*at..*at + n);
                rope.insert(*at, inserted);
            }
            Change::Snapshot(other, _) => std::mem::swap(rope, other),
        }
    }
}

/// What a step was, for coalescing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Insert,
    Backspace,
    Delete,
    Other,
}

#[derive(Debug)]
pub(crate) struct Step {
    changes: Vec<Change>,
    /// Selection to restore on undo / on redo.
    before: Selection,
    after: Selection,
    kind: Kind,
    cost: usize,
    /// Names the text this step leaves behind, for the saved marker.
    id: u64,
}

/// What an undo or redo did, for the editor to follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restored {
    pub selection: Selection,
    /// For a step that was one text change: where it is now (char offset),
    /// and the lengths (UTF-16) of the text replaced and of the text put
    /// there. `None` when the editor has to reload the whole text.
    pub span: Option<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub at: usize,
    pub old_utf16: usize,
    pub new_utf16: usize,
}

#[derive(Debug)]
pub(crate) struct UndoHistory {
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    bytes: usize,
    max_steps: usize,
    max_bytes: usize,
    /// Nesting depth of `begin_group`; while > 0 every edit joins one step.
    group_depth: u32,
    /// The step a group is filling has been started.
    group_started: bool,
    /// The last step may still take more typing.
    open: bool,
    last_at: Option<Instant>,
    next_id: u64,
    /// Id of the text with no undo step left: the start, or what the
    /// oldest dropped step left behind.
    base_id: u64,
    /// Id of the text last saved; `None` once no undo/redo can reach it.
    saved: Option<u64>,
}

impl Default for UndoHistory {
    fn default() -> Self {
        Self::with_limits(DEFAULT_MAX_STEPS, DEFAULT_MAX_BYTES)
    }
}

impl UndoHistory {
    pub fn with_limits(max_steps: usize, max_bytes: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            bytes: 0,
            max_steps: max_steps.max(1),
            max_bytes,
            group_depth: 0,
            group_started: false,
            open: false,
            last_at: None,
            next_id: 1,
            base_id: 0,
            saved: Some(0),
        }
    }

    fn top_id(&self) -> u64 {
        self.undo.back().map_or(self.base_id, |s| s.id)
    }

    /// The text is the one last saved.
    pub fn is_at_saved(&self) -> bool {
        self.saved == Some(self.top_id())
    }

    /// The current text was just saved. Ends the typing run, so typing on
    /// does not change what the saved step means.
    pub fn mark_saved(&mut self) {
        self.open = false;
        self.saved = Some(self.top_id());
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[cfg(test)]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    /// Bytes the history accounts for (undo and redo stacks).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Ends the typing run: the next edit starts a new step.
    pub fn seal(&mut self) {
        self.open = false;
    }

    pub fn begin_group(&mut self) {
        if self.group_depth == 0 {
            self.group_started = false;
            self.open = false;
        }
        self.group_depth += 1;
    }

    pub fn end_group(&mut self) {
        if self.group_depth == 0 {
            return;
        }
        self.group_depth -= 1;
        if self.group_depth == 0 {
            self.open = false;
        }
    }

    /// Forgets every step after an edit made outside the history: its
    /// offsets no longer match the text. The saved text is out of reach.
    pub fn forget(&mut self) {
        self.clear();
        self.saved = None;
    }

    /// Forgets every step; the current text is taken as saved (a reload
    /// from disk).
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.bytes = 0;
        self.open = false;
        self.group_started = false;
        self.base_id = self.next_id;
        self.next_id += 1;
        self.saved = Some(self.base_id);
    }

    /// Applies `chars -> replacement` (char offsets, already clamped) to
    /// `rope` and records it.
    pub fn edit(
        &mut self,
        rope: &mut Rope,
        chars: std::ops::Range<usize>,
        replacement: &str,
        before: Selection,
        after: Selection,
        now: Instant,
    ) {
        let (cs, ce) = (chars.start, chars.end);
        let removed_bytes = rope.char_to_byte(ce) - rope.char_to_byte(cs);
        let large = removed_bytes + replacement.len() >= LARGE_EDIT_BYTES;
        let change = if large {
            Change::Snapshot(rope.clone(), removed_bytes)
        } else {
            Change::Text { at: cs, removed: rope.slice(cs..ce).to_string(), inserted: replacement.to_string() }
        };
        rope.remove(cs..ce);
        rope.insert(cs, replacement);
        self.record(change, before, after, now);
    }

    fn record(&mut self, change: Change, before: Selection, after: Selection, now: Instant) {
        self.drop_redo();
        let kind = kind_of(&change);
        // Only keystrokes run on: a paste or an agent's edit is its own step.
        let keystroke = match &change {
            Change::Text { removed, inserted, .. } => match kind {
                Kind::Insert => is_one_grapheme(inserted),
                Kind::Backspace => is_one_grapheme(removed),
                _ => false,
            },
            Change::Snapshot(..) => false,
        };
        let recent = self.last_at.is_some_and(|t| now.saturating_duration_since(t) < COALESCE_WINDOW);
        self.last_at = Some(now);

        let top_saved = self.saved == Some(self.top_id()) && !self.undo.is_empty();
        if self.group_depth > 0 && self.group_started {
            if top_saved {
                // Saved halfway through a group: that text has no step of its own.
                self.saved = None;
            }
            let step = self.undo.back_mut().expect("a started group has a step");
            self.bytes += push_change(step, change);
            step.after = after;
        } else if self.open && keystroke && recent && !top_saved && self.coalesces(kind, &change) {
            let step = self.undo.back_mut().expect("an open run has a step");
            let delta = merge(step, change);
            step.cost += delta;
            self.bytes += delta;
            step.after = after;
        } else {
            let cost = STEP_OVERHEAD + change.cost();
            let id = self.next_id;
            self.next_id += 1;
            self.undo.push_back(Step { changes: vec![change], before, after, kind, cost, id });
            self.bytes += cost;
            self.group_started = self.group_depth > 0;
        }
        self.open = self.group_depth == 0 && keystroke;
        self.trim();
    }

    /// Whether `change` continues the last step's typing run.
    fn coalesces(&self, kind: Kind, change: &Change) -> bool {
        let Some(step) = self.undo.back() else { return false };
        // A delete run starts as Backspace and turns into Delete in `merge`.
        let same = step.kind == kind || (kind == Kind::Backspace && step.kind == Kind::Delete);
        if !same || kind == Kind::Other || step.changes.len() != 1 {
            return false;
        }
        let (Change::Text { at: a0, removed: r0, inserted: i0 }, Change::Text { at, removed, inserted }) =
            (&step.changes[0], change)
        else {
            return false;
        };
        match kind {
            Kind::Insert => {
                // Adjacent, and not a word starting after a space.
                let ends_space = i0.chars().last().is_some_and(char::is_whitespace);
                let starts_word = inserted.chars().next().is_some_and(|c| !c.is_whitespace());
                *at == a0 + i0.chars().count() && !(ends_space && starts_word) && !inserted.contains('\n')
            }
            Kind::Backspace if step.kind == Kind::Delete => *at == *a0,
            // Further left (backspace), or at the same spot (forward delete).
            Kind::Backspace => *at + removed.chars().count() == *a0 || (*at == *a0 && r0.chars().count() == 1),
            Kind::Delete => false,
            Kind::Other => false,
        }
    }

    pub fn undo(&mut self, rope: &mut Rope) -> Option<Restored> {
        let mut step = self.undo.pop_back()?;
        for change in step.changes.iter_mut().rev() {
            change.revert(rope);
        }
        let restored = Restored { selection: step.before, span: span(&step, false) };
        self.redo.push(step);
        self.open = false;
        Some(restored)
    }

    pub fn redo(&mut self, rope: &mut Rope) -> Option<Restored> {
        let mut step = self.redo.pop()?;
        for change in step.changes.iter_mut() {
            change.reapply(rope);
        }
        let restored = Restored { selection: step.after, span: span(&step, true) };
        self.undo.push_back(step);
        self.open = false;
        self.trim();
        Some(restored)
    }

    fn drop_redo(&mut self) {
        for step in self.redo.drain(..) {
            self.bytes -= step.cost;
            if self.saved == Some(step.id) {
                self.saved = None;
            }
        }
    }

    /// Drops the oldest steps until within limits. The newest step stays,
    /// so the last edit can always be undone.
    fn trim(&mut self) {
        while self.undo.len() > 1 && (self.undo.len() > self.max_steps || self.bytes > self.max_bytes) {
            let oldest = self.undo.pop_front().expect("len > 1");
            self.bytes -= oldest.cost;
            if self.saved == Some(self.base_id) {
                self.saved = None;
            }
            self.base_id = oldest.id;
        }
    }
}

fn is_one_grapheme(s: &str) -> bool {
    s.graphemes(true).nth(1).is_none() && !s.is_empty()
}

/// Where a one-change step's text is after undoing (`redone == false`) or
/// redoing it.
fn span(step: &Step, redone: bool) -> Option<Span> {
    let [Change::Text { at, removed, inserted }] = step.changes.as_slice() else { return None };
    let (old, new) = if redone { (removed, inserted) } else { (inserted, removed) };
    Some(Span { at: *at, old_utf16: old.encode_utf16().count(), new_utf16: new.encode_utf16().count() })
}

fn kind_of(change: &Change) -> Kind {
    match change {
        Change::Text { removed, inserted, .. } if removed.is_empty() && !inserted.is_empty() => Kind::Insert,
        // Which way a single-char delete went is told apart in `merge`;
        // both start as Backspace or Delete depending on the next one.
        Change::Text { removed, inserted, .. } if inserted.is_empty() && !removed.is_empty() => Kind::Backspace,
        _ => Kind::Other,
    }
}

fn push_change(step: &mut Step, change: Change) -> usize {
    let cost = change.cost();
    step.changes.push(change);
    step.kind = Kind::Other;
    step.cost += cost;
    cost
}

/// Folds a typing change into the step's single change; returns the added cost.
fn merge(step: &mut Step, change: Change) -> usize {
    let (Change::Text { at: a0, removed: r0, inserted: i0 }, Change::Text { at, removed, inserted }) =
        (&mut step.changes[0], change)
    else {
        unreachable!("coalesces() only accepts text changes");
    };
    let added = removed.len() + inserted.len();
    match step.kind {
        Kind::Insert => i0.push_str(&inserted),
        Kind::Backspace if at == *a0 => {
            // Forward delete at the same spot: the run becomes a Delete.
            r0.push_str(&removed);
            step.kind = Kind::Delete;
        }
        Kind::Backspace => {
            r0.insert_str(0, &removed);
            *a0 = at;
        }
        Kind::Delete => r0.push_str(&removed),
        Kind::Other => unreachable!(),
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(n: u64) -> Selection {
        Selection { start: n, end: n }
    }

    struct Doc {
        rope: Rope,
        h: UndoHistory,
        t: Instant,
    }

    impl Doc {
        fn new(text: &str) -> Self {
            Self { rope: Rope::from_str(text), h: UndoHistory::default(), t: Instant::now() }
        }
        fn edit(&mut self, cs: usize, ce: usize, s: &str) {
            self.t += Duration::from_millis(100);
            let after = sel((cs + s.chars().count()) as u64);
            self.h.edit(&mut self.rope, cs..ce, s, sel(ce as u64), after, self.t);
        }
        fn typ(&mut self, at: usize, s: &str) {
            for (i, c) in s.chars().enumerate() {
                self.edit(at + i, at + i, &c.to_string());
            }
        }
        fn text(&self) -> String {
            self.rope.to_string()
        }
        fn undo(&mut self) -> Option<Restored> {
            self.h.undo(&mut self.rope)
        }
        fn redo(&mut self) -> Option<Restored> {
            self.h.redo(&mut self.rope)
        }
    }

    #[test]
    fn undo_back_to_the_saved_text_is_clean() {
        let mut d = Doc::new("");
        d.typ(0, "ab");
        d.h.mark_saved();
        assert!(d.h.is_at_saved());
        d.typ(2, "c");
        assert_eq!(d.h.undo_len(), 2, "typing after a save starts a step");
        assert!(!d.h.is_at_saved());
        d.undo();
        assert!(d.h.is_at_saved());
        d.undo();
        assert!(!d.h.is_at_saved());
        d.redo();
        assert!(d.h.is_at_saved());
        d.undo();
        d.typ(0, "z");
        assert!(!d.h.is_at_saved(), "the saved text went with the redo stack");
        while d.undo().is_some() {}
        assert!(!d.h.is_at_saved());
    }

    #[test]
    fn a_clean_start_stays_reachable_until_trimmed() {
        let mut d = Doc::new("x");
        d.h = UndoHistory::with_limits(1, usize::MAX);
        d.typ(1, "a");
        d.undo();
        assert!(d.h.is_at_saved());
        d.redo();
        d.h.seal();
        d.typ(2, "b");
        while d.undo().is_some() {}
        assert_eq!(d.text(), "xa");
        assert!(!d.h.is_at_saved(), "the start was dropped");
        d.h.clear();
        assert!(d.h.is_at_saved() && !d.h.can_undo());
    }

    #[test]
    fn spans_locate_one_change_steps() {
        let mut d = Doc::new("héllo");
        d.edit(1, 2, "😀😀");
        let r = d.undo().unwrap();
        assert_eq!(r.span, Some(Span { at: 1, old_utf16: 4, new_utf16: 1 }));
        let r = d.redo().unwrap();
        assert_eq!(r.span, Some(Span { at: 1, old_utf16: 1, new_utf16: 4 }));
        d.h.begin_group();
        d.edit(0, 1, "H");
        d.edit(3, 4, "L");
        d.h.end_group();
        assert_eq!(d.undo().unwrap().span, None);
    }

    #[test]
    fn typing_a_word_is_one_step() {
        let mut d = Doc::new("");
        d.typ(0, "hello");
        assert_eq!(d.h.undo_len(), 1);
        d.undo();
        assert_eq!(d.text(), "");
        d.redo();
        assert_eq!(d.text(), "hello");
    }

    #[test]
    fn a_new_word_after_a_space_is_a_new_step() {
        let mut d = Doc::new("");
        d.typ(0, "foo bar");
        assert_eq!(d.h.undo_len(), 2);
        d.undo();
        assert_eq!(d.text(), "foo ");
        d.undo();
        assert_eq!(d.text(), "");
    }

    #[test]
    fn a_pause_seal_or_newline_breaks_the_run() {
        let mut d = Doc::new("");
        d.typ(0, "ab");
        d.t += Duration::from_secs(2);
        d.typ(2, "cd");
        assert_eq!(d.h.undo_len(), 2);
        d.h.seal();
        d.typ(4, "e");
        assert_eq!(d.h.undo_len(), 3);
        d.edit(5, 5, "\n");
        assert_eq!(d.h.undo_len(), 4);
    }

    #[test]
    fn a_paste_after_typing_is_its_own_step() {
        let mut d = Doc::new("");
        d.typ(0, "ab");
        d.edit(2, 2, "cd");
        d.typ(4, "e");
        assert_eq!(d.h.undo_len(), 3);
        d.typ(5, "👍🏽");
        assert_eq!(d.h.undo_len(), 3, "an emoji with a skin tone is one keystroke");
    }

    #[test]
    fn typing_elsewhere_is_a_new_step() {
        let mut d = Doc::new("xxxx");
        d.typ(0, "a");
        d.typ(3, "b");
        assert_eq!(d.h.undo_len(), 2);
    }

    #[test]
    fn backspaces_coalesce_and_undo_together() {
        let mut d = Doc::new("hello");
        for at in (2..5).rev() {
            d.edit(at, at + 1, "");
        }
        assert_eq!(d.text(), "he");
        assert_eq!(d.h.undo_len(), 1);
        let r = d.undo().unwrap();
        assert_eq!(d.text(), "hello");
        assert_eq!(r.selection, sel(5));
    }

    #[test]
    fn forward_deletes_coalesce() {
        let mut d = Doc::new("hello");
        for _ in 0..3 {
            d.edit(1, 2, "");
        }
        assert_eq!(d.text(), "ho");
        assert_eq!(d.h.undo_len(), 1);
        d.undo();
        assert_eq!(d.text(), "hello");
    }

    #[test]
    fn insert_then_backspace_are_separate_steps() {
        let mut d = Doc::new("");
        d.typ(0, "ab");
        d.edit(1, 2, "");
        assert_eq!(d.h.undo_len(), 2);
        d.undo();
        assert_eq!(d.text(), "ab");
    }

    #[test]
    fn multibyte_text_round_trips() {
        let mut d = Doc::new("añb");
        d.typ(3, "日本😀");
        d.edit(0, 2, "é");
        assert_eq!(d.text(), "éb日本😀");
        d.undo();
        d.undo();
        assert_eq!(d.text(), "añb");
        d.redo();
        d.redo();
        assert_eq!(d.text(), "éb日本😀");
    }

    #[test]
    fn a_group_is_one_step() {
        let mut d = Doc::new("a a a");
        d.h.begin_group();
        d.edit(0, 1, "b");
        d.edit(2, 3, "b");
        d.h.begin_group();
        d.edit(4, 5, "b");
        d.h.end_group();
        d.h.end_group();
        assert_eq!(d.text(), "b b b");
        assert_eq!(d.h.undo_len(), 1);
        d.undo();
        assert_eq!(d.text(), "a a a");
        d.redo();
        assert_eq!(d.text(), "b b b");
        d.typ(5, "x");
        assert_eq!(d.h.undo_len(), 2, "typing after a group starts a step");
    }

    #[test]
    fn a_large_edit_keeps_a_snapshot_not_the_text() {
        let big = "x".repeat(LARGE_EDIT_BYTES * 4);
        let mut d = Doc::new("");
        d.edit(0, 0, &big);
        assert!(d.h.bytes() < 16 * 1024, "a paste costs a snapshot: {} bytes", d.h.bytes());
        d.h.seal();
        let n = d.rope.len_chars();
        d.edit(0, n, "");
        assert_eq!(d.text(), "");
        assert!(d.h.bytes() >= big.len(), "a deletion keeps its text: {} bytes", d.h.bytes());
        d.undo();
        assert_eq!(d.text(), big);
        d.redo();
        d.h = UndoHistory::default();
        d.rope = Rope::from_str(&big);
        let n = d.rope.len_chars();
        d.edit(0, n, "");
        d.typ(0, "y");
        d.undo();
        d.undo();
        assert_eq!(d.text(), big);
        d.redo();
        assert_eq!(d.text(), "");
        d.redo();
        assert_eq!(d.text(), "y");
    }

    #[test]
    fn a_new_edit_drops_redo() {
        let mut d = Doc::new("");
        d.typ(0, "ab");
        d.undo();
        assert!(d.h.can_redo());
        d.typ(0, "c");
        assert!(!d.h.can_redo());
        assert_eq!(d.text(), "c");
    }

    #[test]
    fn oldest_steps_go_past_the_step_limit() {
        let mut d = Doc::new("");
        d.h = UndoHistory::with_limits(3, usize::MAX);
        for i in 0..5 {
            d.h.seal();
            d.typ(i, "a");
        }
        assert_eq!(d.h.undo_len(), 3);
        while d.undo().is_some() {}
        assert_eq!(d.text(), "aa");
    }

    #[test]
    fn oldest_steps_go_past_the_byte_limit_but_the_last_stays() {
        let mut d = Doc::new("");
        d.h = UndoHistory::with_limits(usize::MAX, 1_000);
        for i in 0..10 {
            d.h.seal();
            d.edit(i * 100, i * 100, &"z".repeat(100));
        }
        assert!(d.h.bytes() <= 1_000, "{} bytes", d.h.bytes());
        assert!(d.h.undo_len() >= 1);
        d.h.seal();
        d.edit(0, 0, &"q".repeat(5_000));
        assert_eq!(d.h.undo_len(), 1, "the newest step is kept even over the limit");
    }

    #[test]
    fn bytes_return_to_zero_after_clear_and_drop_redo() {
        let mut d = Doc::new("");
        d.typ(0, "abc def");
        d.undo();
        d.undo();
        d.typ(0, "z");
        let one = d.h.bytes();
        assert!(one > 0 && one < 200, "{one}");
        d.h.clear();
        assert_eq!(d.h.bytes(), 0);
    }
}
