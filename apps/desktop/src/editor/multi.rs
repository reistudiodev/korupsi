//! More than one caret, as VS Code and Zed have them: ⌘D adds the next
//! occurrence of the selection, ⇧⌘L selects them all, ⌥-click adds (or
//! removes) a caret, ⌥⌘↑/↓ adds one on the line above or below. Every edit
//! and move then runs at each caret; an edit is one Undo step however many
//! carets it touched.
//!
//! The primary caret stays in `cursor`/`anchor` (the find bar, the status
//! bar and the input method follow it); the others are in `extra`.

use korupsi_sync::LockExt;
use editor_core::manager;

use super::{char_at_col, col_of, Editor};

/// A caret other than the primary one, and its selection's other end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    pub anchor: Option<usize>,
    pub cursor: usize,
    pub goal: Option<usize>,
}

impl Caret {
    fn range(&self) -> (usize, usize) {
        let a = self.anchor.unwrap_or(self.cursor);
        (a.min(self.cursor), a.max(self.cursor))
    }
}

impl Editor {
    fn primary(&self) -> Caret {
        Caret { anchor: self.anchor, cursor: self.cursor, goal: self.goal_col }
    }

    fn set_primary(&mut self, c: Caret) {
        self.anchor = c.anchor.filter(|&a| a != c.cursor);
        self.cursor = c.cursor;
        self.goal_col = c.goal;
    }

    /// How many carets there are.
    pub fn caret_count(&self) -> usize {
        1 + self.extra.len()
    }

    /// Back to the primary caret alone (Escape, a plain click).
    pub fn single_caret(&mut self) -> bool {
        !std::mem::take(&mut self.extra).is_empty()
    }

    /// Runs `f` once at each caret: from the last in the text to the first,
    /// so an edit never moves the carets still to come. `f` gets the
    /// caret's place in text order (0 = first). Edits join one Undo step.
    pub fn each(&mut self, edit: bool, mut f: impl FnMut(&mut Editor, usize)) {
        if self.extra.is_empty() {
            return f(self, 0);
        }
        let mut all: Vec<(Caret, bool)> = std::mem::take(&mut self.extra).into_iter().map(|c| (c, false)).collect();
        all.push((self.primary(), true));
        all.sort_by_key(|(c, _)| c.range());
        let n = all.len();
        let group = self.id.filter(|_| edit);
        if let Some(id) = group {
            manager::global().locked().begin_group(id);
        }
        let mut done: Vec<(Caret, bool)> = Vec::with_capacity(n);
        for (i, (c, primary)) in all.into_iter().enumerate().rev() {
            let before = self.rope().len_chars() as isize;
            self.set_primary(c);
            f(self, i);
            let delta = self.rope().len_chars() as isize - before;
            // The carets already done are after this one: they move with
            // the text this edit added or took away.
            if delta != 0 {
                let shift = |p: usize| (p as isize + delta).max(0) as usize;
                for (d, _) in &mut done {
                    d.cursor = shift(d.cursor);
                    d.anchor = d.anchor.map(shift);
                }
            }
            done.push((self.primary(), primary));
        }
        if let Some(id) = group {
            manager::global().locked().end_group(id);
        }
        let primary = done.iter().find(|(_, p)| *p).map(|(c, _)| *c).unwrap_or(done[0].0);
        self.extra = done.into_iter().filter(|(_, p)| !p).map(|(c, _)| c).collect();
        self.set_primary(primary);
        self.merge_carets();
    }

    /// Carets on the same spot, or whose selections overlap, become one.
    fn merge_carets(&mut self) {
        if self.extra.is_empty() {
            return;
        }
        let len = self.rope().len_chars();
        let primary = self.primary();
        let mut all: Vec<(Caret, bool)> = std::mem::take(&mut self.extra).into_iter().map(|c| (c, false)).collect();
        all.push((primary, true));
        for (c, _) in &mut all {
            c.cursor = c.cursor.min(len);
            c.anchor = c.anchor.map(|a| a.min(len)).filter(|&a| a != c.cursor);
        }
        all.sort_by_key(|(c, _)| c.range());
        let mut kept: Vec<(Caret, bool)> = Vec::with_capacity(all.len());
        for (c, p) in all {
            if let Some((last, lp)) = kept.last_mut() {
                let (a0, a1) = last.range();
                let (b0, b1) = c.range();
                // Overlapping selections, or two bare carets on one spot.
                if b0 < a1 || (b0 == a0 && b1 == a1) || (b0 == a1 && (a0 == a1 || b0 == b1)) {
                    let (lo, hi) = (a0.min(b0), a1.max(b1));
                    let forward = last.anchor.is_none_or(|a| a <= last.cursor);
                    *last = Caret { anchor: (lo != hi).then_some(if forward { lo } else { hi }), cursor: if forward { hi } else { lo }, goal: None };
                    *lp |= p;
                    continue;
                }
            }
            kept.push((c, p));
        }
        let primary = kept.iter().find(|(_, p)| *p).map(|(c, _)| *c).unwrap_or(kept[0].0);
        self.extra = kept.into_iter().filter(|(_, p)| !p).map(|(c, _)| c).collect();
        self.set_primary(primary);
    }

    /// Every caret's selection in text order (empty ones too, as `a == b`).
    pub fn selections(&self) -> Vec<(usize, usize)> {
        let mut all: Vec<(usize, usize)> = self.extra.iter().map(Caret::range).collect();
        all.push(self.primary().range());
        all.sort();
        all
    }

    /// The selected texts, one per caret that has a selection (Copy with
    /// several carets: one line each).
    pub fn selected_texts(&self) -> Vec<String> {
        let rope = self.rope();
        self.selections().into_iter().filter(|(a, b)| a != b).map(|(a, b)| rope.slice(a..b).to_string()).collect()
    }

    /// ⌥-click: a caret there too, or (one already there) that one goes.
    pub fn toggle_caret_at(&mut self, line: usize, col: usize) {
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        let at = self.snap(char_at_col(&rope, line, col));
        if let Some(i) = self.extra.iter().position(|c| c.cursor == at) {
            self.extra.remove(i);
            return;
        }
        if self.cursor == at && self.anchor.is_none() {
            if let Some(next) = self.extra.pop() {
                self.set_primary(next);
            }
            return;
        }
        self.extra.push(self.primary());
        self.set_primary(Caret { anchor: None, cursor: at, goal: None });
        self.merge_carets();
    }

    /// ⌥⌘↑ / ⌥⌘↓: a caret on the line above the topmost caret (below the
    /// bottommost), at the same column.
    pub fn add_caret_vertical(&mut self, up: bool) {
        let rope = self.rope();
        let carets = self.selections();
        let at = if up { carets[0].0 } else { carets[carets.len() - 1].1 };
        let line = rope.char_to_line(at.min(rope.len_chars()));
        let target = if up { line.checked_sub(1) } else { (line + 1 < rope.len_lines()).then_some(line + 1) };
        let Some(target) = target else { return };
        let col = self.goal_col.unwrap_or_else(|| col_of(&rope, rope.line_to_char(line), self.cursor.min(rope.len_chars())));
        let new = Caret { anchor: None, cursor: char_at_col(&rope, target, col), goal: Some(col) };
        self.extra.push(self.primary());
        self.set_primary(new);
        self.merge_carets();
        self.reveal();
    }

    /// The word around the caret (selected for ⌘D with nothing selected).
    fn word_range(&self, at: usize) -> Option<(usize, usize)> {
        let rope = self.rope();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let len = rope.len_chars();
        let (mut a, mut b) = (at.min(len), at.min(len));
        while a > 0 && is_word(rope.char(a - 1)) {
            a -= 1;
        }
        while b < len && is_word(rope.char(b)) {
            b += 1;
        }
        (a < b).then_some((a, b))
    }

    /// What ⌘D and ⇧⌘L look for: the primary selection's text. With
    /// nothing selected the word at the caret is selected first (and
    /// `None` comes back: that was the step).
    fn occurrence_needle(&mut self) -> Option<String> {
        if let Some((a, b)) = self.selection() {
            return Some(self.rope().slice(a..b).to_string());
        }
        let (a, b) = self.word_range(self.cursor)?;
        self.anchor = Some(a);
        self.cursor = b;
        self.goal_col = None;
        None
    }

    /// Where `needle` occurs (char ranges), not overlapping, in text order.
    fn occurrences(&self, needle: &str) -> Vec<(usize, usize)> {
        let text = self.rope().to_string();
        let n = needle.chars().count();
        let mut out = Vec::new();
        let (mut chars, mut last) = (0, 0);
        for (byte, _) in text.match_indices(needle) {
            if byte < last {
                continue;
            }
            chars += text[last..byte].chars().count();
            out.push((chars, chars + n));
            chars += n;
            last = byte + needle.len();
        }
        out
    }

    /// ⌘D: selects the next occurrence of the selection as another caret
    /// (wrapping around). With `skip` (⌘K ⌘D) the current one is dropped.
    /// False when there's no other occurrence.
    pub fn add_next_occurrence(&mut self, skip: bool) -> bool {
        let Some(needle) = self.occurrence_needle() else { return self.selection().is_some() };
        let taken = self.selections();
        let hits = self.occurrences(&needle);
        let after = self.selection().map_or(self.cursor, |(_, b)| b);
        let free = |h: &&(usize, usize)| !taken.contains(h);
        let Some(&(a, b)) = hits.iter().filter(|h| h.0 >= after).find(free).or_else(|| hits.iter().find(free)) else { return false };
        if !skip {
            self.extra.push(self.primary());
        }
        self.set_primary(Caret { anchor: Some(a), cursor: b, goal: None });
        self.reveal();
        true
    }

    /// ⇧⌘L: a caret on every occurrence of the selection.
    pub fn select_all_occurrences(&mut self) -> usize {
        let needle = match self.occurrence_needle() {
            Some(n) => n,
            None => match self.selected_text() {
                Some(n) => n,
                None => return 0,
            },
        };
        let hits = self.occurrences(&needle);
        let primary = self.selection();
        self.extra = hits.iter().filter(|&&h| Some(h) != primary).map(|&(a, b)| Caret { anchor: Some(a), cursor: b, goal: None }).collect();
        hits.len()
    }

    /// Paste with several carets: when the text has one line per caret,
    /// each caret gets its own line; otherwise every caret gets it all.
    pub fn paste_text(&mut self, text: &str) {
        let lines: Vec<&str> = text.strip_suffix('\n').unwrap_or(text).split('\n').collect();
        if self.extra.is_empty() || lines.len() != self.caret_count() {
            return self.each(true, |e, _| e.insert(text));
        }
        self.each(true, |e, i| e.insert(lines[i]));
    }

    /// The extra carets' columns and selections on `line` (from char `start`
    /// to `stop`, before its break), for drawing.
    pub(super) fn extras_on_line(&self, start: usize, stop: usize) -> (Vec<usize>, Vec<(usize, usize)>) {
        if self.extra.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let rope = self.rope();
        let mut carets = Vec::new();
        let mut selected = Vec::new();
        for c in &self.extra {
            if (start..=stop).contains(&c.cursor) {
                carets.push(col_of(&rope, start, c.cursor));
            }
            let (a, b) = c.range();
            if a != b && a <= stop && b > start {
                let to = col_of(&rope, start, b.min(stop));
                selected.push((col_of(&rope, start, a.max(start)), if b > stop { to + 1 } else { to }));
            }
        }
        (carets, selected)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Move;
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut e = Editor::new();
        e.id = Some(manager::global().locked().open(text));
        e
    }

    fn text(e: &Editor) -> String {
        e.rope().to_string()
    }

    #[test]
    fn command_d_types_at_every_occurrence_and_undoes_once() {
        let mut e = editor("let foo = foo + bar(foo);\n");
        e.cursor = 5;
        assert!(e.add_next_occurrence(false), "selects the word first");
        assert_eq!(e.selected_text().as_deref(), Some("foo"));
        assert_eq!(e.caret_count(), 1);
        assert!(e.add_next_occurrence(false));
        assert!(e.add_next_occurrence(false));
        assert_eq!(e.caret_count(), 3);
        assert!(!e.add_next_occurrence(false), "no fourth one");

        e.each(true, |e, _| e.type_text("x"));
        assert_eq!(text(&e), "let x = x + bar(x);\n");
        e.each(true, |e, _| e.type_text("yz"));
        assert_eq!(text(&e), "let xyz = xyz + bar(xyz);\n");
        e.each(true, |e, _| e.backspace());
        assert_eq!(text(&e), "let xy = xy + bar(xy);\n");
        e.single_caret();
        e.undo(false);
        assert_eq!(text(&e), "let xyz = xyz + bar(xyz);\n", "one undo step per edit");
    }

    #[test]
    fn select_all_occurrences_and_paste_one_line_each() {
        let mut e = editor("a1 a2 a3\n");
        e.select_word_at(0, 0);
        e.anchor = Some(0);
        e.cursor = 1;
        assert_eq!(e.select_all_occurrences(), 3);
        assert_eq!(e.caret_count(), 3);
        assert_eq!(e.selected_texts(), vec!["a", "a", "a"]);
        e.paste_text("x\ny\nz\n");
        assert_eq!(text(&e), "x1 y2 z3\n");
        e.paste_text("Q");
        assert_eq!(text(&e), "xQ1 yQ2 zQ3\n");
    }

    #[test]
    fn vertical_carets_move_and_merge() {
        let mut e = editor("abcd\nab\nabcd\n");
        e.cursor = 3;
        e.add_caret_vertical(false);
        e.add_caret_vertical(false);
        assert_eq!(e.caret_count(), 3);
        assert_eq!(e.selections().iter().map(|s| s.0).collect::<Vec<_>>(), vec![3, 7, 11], "short line: its end");
        e.each(true, |e, _| e.insert("|"));
        assert_eq!(text(&e), "abc|d\nab|\nabc|d\n");
        e.each(false, |e, _| e.move_caret_extending(Move::DocStart, false));
        assert_eq!(e.caret_count(), 1, "carets on one spot merge");
    }

    #[test]
    fn option_click_adds_and_removes() {
        let mut e = editor("one\ntwo\n");
        e.toggle_caret_at(1, 1);
        assert_eq!(e.caret_count(), 2);
        e.toggle_caret_at(1, 1);
        assert_eq!(e.caret_count(), 1);
        e.toggle_caret_at(1, 2);
        e.each(true, |e, _| e.newline());
        assert_eq!(text(&e), "\none\ntw\no\n");
    }
}
