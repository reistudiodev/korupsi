//! Where a plugin chat's rows sit, as the macOS app's `ChatListController`:
//! each row's height is measured once it's built and kept until the row
//! changes (a row not built yet has one guessed from its text), and their
//! tops are kept, recomputed only when something changed. Only the rows
//! around the viewport are built: 700 points past it while scrolling, and
//! once scrolling stops, a few more each frame up to 4 viewports around it
//! (every row of a chat of up to 400), put away past 6.
//!
//! A row above the viewport that changes height moves the view by as much,
//! so what's on screen stays put; at the bottom, the view keeps to it.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::plugin_view::{Row, RowKind};

const TOP_PAD: f32 = 10.0;
const BOTTOM_PAD: f32 = 14.0;
/// Rows this far past the viewport exist already while scrolling.
const OVERSCAN: f32 = 360.0;
/// Only tiny chats keep every row built; longer chats stay bounded to a
/// small recycled pool so Slint item-tree cost stays O(viewport).
const KEEP_ALL: usize = 64;
/// Rows are made ahead this many viewports around the viewport…
const PREWARM_VIEWPORTS: f32 = 1.0;
/// …and recycled past this many.
const KEEP_VIEWPORTS: f32 = 1.6;
/// Rows made ahead per idle frame so prewarming never drops a frame.
const PREWARM_STEP: usize = 3;
/// Cap on parked recycled slots before trimming from the tail on reset.
pub const MAX_PARKED_SLOTS: usize = 96;
/// Rows are made ahead only this long after the last scroll step.
pub const SCROLL_QUIET: Duration = Duration::from_millis(250);
/// How close to the bottom still counts as at the bottom.
const SLACK: f32 = 24.0;

#[derive(Default)]
pub struct ChatList {
    heights: Vec<f32>,
    measured: Vec<bool>,
    /// Each row's top, then the end: `tops[n]`.
    tops: Vec<f32>,
    /// The viewport: scrolled `y` from the top, its height and width.
    pub y: f32,
    pub h: f32,
    w: f32,
    /// At the bottom (the view keeps to it as rows come in).
    pub following: bool,
    /// The rows that exist.
    pub window: Range<usize>,
    last_user_scroll: Option<Instant>,
    /// Where the view is to be scrolled absolutely (taken when applied).
    pub scroll_request: Option<f32>,
    /// Cumulative relative scroll compensation for rows measured above the
    /// viewport: Slint applies the difference since its last applied value,
    /// so multiple measurements in one frame never lose or double-apply deltas.
    pub scroll_delta_total: f32,
    /// Whether `scroll_delta_total` changed since the last `place_body`.
    pub scroll_delta_dirty: bool,
    /// The body keeps to its end as rows come in (`anchor: bottom`).
    pub stick: bool,
    /// The plugin was asked for older / newer rows (JSON windows only).
    pub asked_older: bool,
    pub asked_newer: bool,
}

impl ChatList {
    pub fn new() -> Self {
        ChatList { following: true, tops: vec![TOP_PAD], ..Default::default() }
    }

    pub fn len(&self) -> usize {
        self.heights.len()
    }

    pub fn tops(&self) -> &[f32] {
        &self.tops
    }

    /// The content's height.
    pub fn total(&self) -> f32 {
        self.tops.last().copied().unwrap_or(TOP_PAD) + BOTTOM_PAD
    }

    fn bottom_y(&self) -> f32 {
        (self.total() - self.h).max(0.0)
    }

    pub fn scrolling(&self) -> bool {
        self.last_user_scroll.is_some_and(|t| t.elapsed() < SCROLL_QUIET)
    }

    fn relayout(&mut self) {
        self.tops.clear();
        let mut y = TOP_PAD;
        for h in &self.heights {
            self.tops.push(y);
            y += h;
        }
        self.tops.push(y);
    }

    /// The rows are now `new`. Row `j` of `new` was row `j - shift` of
    /// `old` (`anchor`: older rows came in above, old row `a` is now `k`);
    /// a row that's as it was keeps its height. Returns which rows of
    /// `new` changed (to be built again).
    pub fn set_rows(&mut self, old: &[Rc<Row>], new: &[Rc<Row>], anchor: Option<(usize, usize)>, stick: bool) -> Vec<bool> {
        let same_row = |a: &Rc<Row>, b: &Rc<Row>| Rc::ptr_eq(a, b) || a == b;
        let shift = anchor.map_or(0, |(a, k)| k as isize - a as isize);
        let same_chat = !old.is_empty()
            && !new.is_empty()
            && (anchor.is_some()
                || same_row(&old[0], &new[0])
                || (old.len() == new.len() && old.iter().zip(new.iter()).any(|(a, b)| same_row(a, b))));
        let old_tops = std::mem::take(&mut self.tops);
        let (mut heights, mut measured, mut changed) = (Vec::with_capacity(new.len()), Vec::with_capacity(new.len()), Vec::with_capacity(new.len()));
        for (j, row) in new.iter().enumerate() {
            let was = j as isize - shift;
            let in_old = was >= 0 && (was as usize) < old.len();
            let same = in_old && same_row(&old[was as usize], row);
            if same {
                heights.push(self.heights[was as usize]);
                measured.push(self.measured[was as usize]);
            } else if same_chat && in_old && old[was as usize].kind == row.kind {
                // In-place update (e.g. a streaming reply or status row):
                // keep the previous height until Slint reports the new one,
                // instead of snapping to `estimate` and back.
                heights.push(self.heights[was as usize]);
                measured.push(false);
            } else {
                heights.push(estimate(row, self.w));
                measured.push(false);
            }
            changed.push(!same);
        }
        self.heights = heights;
        self.measured = measured;
        self.relayout();
        let mut need_scroll = false;
        if let Some((a, k)) = anchor {
            // Hold what was on screen: the anchor row stays where it was.
            if let Some(&was) = old_tops.get(a) {
                self.y = (self.y + self.tops[k] - was).max(0.0);
                need_scroll = true;
            }
            self.following = false;
            self.asked_older = false;
        }
        if self.following && stick {
            let target = self.bottom_y();
            if (target - self.y).abs() > 0.5 || !same_chat {
                self.y = target;
                need_scroll = true;
            }
        }
        let clamped = self.y.min(self.bottom_y());
        if (clamped - self.y).abs() > 0.5 {
            self.y = clamped;
            need_scroll = true;
        }
        if need_scroll {
            self.scroll_request = Some(self.y);
            self.scroll_delta_dirty = false;
        }
        if changed.iter().any(|&c| c) {
            self.asked_older = false;
        }
        changed
    }

    /// Row `i` was built (or laid out again) at height `h`. True when it
    /// differs from what was kept.
    pub fn measured(&mut self, i: usize, h: f32, stick: bool) -> bool {
        let Some(&known) = self.heights.get(i) else { return false };
        self.measured[i] = true;
        if (known - h).abs() <= 0.5 {
            return false;
        }
        let delta = h - known;
        self.heights[i] = h;
        // Any row starting above the viewport top (including one straddling
        // the top edge) shifts everything below it; move the viewport by the
        // same delta so what's on screen stays put.
        let above = self.tops[i] < self.y + 0.5;
        for t in &mut self.tops[i + 1..] {
            *t += delta;
        }
        if self.following && stick {
            self.y = self.bottom_y();
            self.scroll_request = Some(self.y);
            self.scroll_delta_dirty = false;
        } else if above {
            let old_y = self.y;
            self.y = (self.y + delta).max(0.0);
            let applied = self.y - old_y;
            if self.scroll_request.is_some() {
                self.scroll_request = Some(self.y);
            } else if applied.abs() > 0.01 {
                self.scroll_delta_total += applied;
                self.scroll_delta_dirty = true;
            }
        }
        true
    }

    /// The viewport moved or changed size. `user` is true only when the user
    /// scrolled (not a programmatic scroll or window resize).
    pub fn viewport(&mut self, y: f32, h: f32, w: f32, user: bool) -> bool {
        if (w - self.w).abs() > 1.0 {
            // Another width: kept heights are guesses again (the rows on
            // screen report their new ones).
            self.w = w;
            self.measured.iter_mut().for_each(|m| *m = false);
        }
        self.h = h;
        self.y = y.max(0.0);
        if user {
            self.last_user_scroll = Some(Instant::now());
            self.following = self.y + self.h >= self.total() - SLACK;
            if !self.following {
                self.asked_newer = false;
            }
        }
        user
    }

    /// A drag selecting rows is past the body's top or bottom: the view
    /// moves by `by` as a scroll of the user's would. Off the end it no
    /// longer keeps to it, else every row measured on the way up sent it
    /// back down to the end, over and over.
    pub fn drag_scroll(&mut self, by: f32) {
        self.y = (self.y + by).clamp(0.0, self.bottom_y());
        self.following = self.y + self.h >= self.total() - SLACK;
        self.scroll_request = Some(self.y);
        self.scroll_delta_dirty = false;
    }

    /// Where the view is, to come back to: the row at its top and how far
    /// into it (a row, as heights change while it's away). None at the end.
    pub fn place(&self) -> Option<(usize, f32)> {
        if self.following || self.len() == 0 {
            return None;
        }
        let k = self.rows_in(self.y, self.y).start;
        Some((k, self.y - self.tops[k]))
    }

    /// Shows `place` (None: the end, kept to as rows come in; the top of a
    /// body that doesn't keep to its end).
    pub fn go_to(&mut self, place: Option<(usize, f32)>) {
        match place.filter(|&(k, _)| k < self.len()) {
            Some((k, into)) => {
                self.following = false;
                self.y = (self.tops[k] + into).clamp(0.0, self.bottom_y());
            }
            None if !self.stick => {
                self.following = false;
                self.y = 0.0;
            }
            None => {
                self.following = true;
                self.y = self.bottom_y();
            }
        }
        self.scroll_request = Some(self.y);
        self.scroll_delta_dirty = false;
    }

    /// The first row of the last sent user message bubble,
    /// identified by `card_align == "trailing"`.
    pub fn last_user_row(rows: &[Rc<Row>]) -> Option<usize> {
        let mut idx = rows.iter().rposition(|r| r.card_align == "trailing")?;
        while idx > 0 && rows[idx - 1].card_align == "trailing" && rows[idx].card != 1 && rows[idx].card != 2 {
            idx -= 1;
        }
        Some(idx)
    }

    /// How far above a prompt Previous/Next Prompt leaves the view.
    pub const PROMPT_MARGIN: f32 = 12.0;

    /// The first rows of your message bubbles (`card_align == "trailing"`).
    pub fn prompt_starts(rows: &[Rc<Row>]) -> Vec<usize> {
        (0..rows.len())
            .filter(|&i| rows[i].card_align == "trailing" && (i == 0 || rows[i - 1].card_align != "trailing" || matches!(rows[i].card, 1 | 2)))
            .collect()
    }

    /// The prompt Previous/Next Prompt goes to from scroll `y`.
    pub fn prompt_target(rows: &[Rc<Row>], tops: &[f32], y: f32, forward: bool) -> Option<usize> {
        let at = |k: &usize| tops.get(*k).map(|t| t - Self::PROMPT_MARGIN);
        let starts = Self::prompt_starts(rows);
        if forward {
            starts.into_iter().find(|k| at(k).is_some_and(|t| t > y + 1.0))
        } else {
            starts.into_iter().rev().find(|k| at(k).is_some_and(|t| t < y - 1.0))
        }
    }

    /// The rows overlapping `[y0, y1]`.
    fn rows_in(&self, y0: f32, y1: f32) -> Range<usize> {
        let n = self.len();
        let lo = self.tops[..n].partition_point(|&t| t <= y0).saturating_sub(1);
        let hi = self.tops[..n].partition_point(|&t| t < y1);
        lo.min(n)..hi.max(lo).min(n)
    }

    /// The rows to have built now: those near the viewport, the ones kept
    /// around them, and (when the user isn't scrolling) a few more toward
    /// what's made ahead.
    pub fn next_window(&self) -> Range<usize> {
        let n = self.len();
        let near = self.rows_in(self.y - OVERSCAN, self.y + self.h + OVERSCAN);
        let keep_all = n <= KEEP_ALL;
        let keep = if keep_all { 0..n } else { self.rows_in(self.y - KEEP_VIEWPORTS * self.h, self.y + (KEEP_VIEWPORTS + 1.0) * self.h) };
        let w = self.window.start.min(n)..self.window.end.min(n);
        // What exists stays while it's within keep; jumps start over.
        let mut out = if w.start < near.end && near.start < w.end {
            w.start.max(keep.start).min(near.start)..w.end.min(keep.end).max(near.end)
        } else {
            near
        };
        if !self.scrolling() {
            let target = if keep_all { 0..n } else { self.rows_in(self.y - PREWARM_VIEWPORTS * self.h, self.y + (PREWARM_VIEWPORTS + 1.0) * self.h) };
            // Nearer side first: after the end (the reading direction),
            // then before the start.
            let after = (target.end.saturating_sub(out.end)).min(PREWARM_STEP);
            out.end += after;
            let before = (out.start.saturating_sub(target.start)).min(PREWARM_STEP - after);
            out.start -= before;
        }
        out
    }

    /// True when the prewarm target is already covered (the idle prewarm timer
    /// can stop instead of waking at 60 Hz).
    pub fn prewarm_done(&self) -> bool {
        let n = self.len();
        if n == 0 || self.h <= 0.0 {
            return true;
        }
        let target = if n <= KEEP_ALL { 0..n } else { self.rows_in(self.y - PREWARM_VIEWPORTS * self.h, self.y + (PREWARM_VIEWPORTS + 1.0) * self.h) };
        self.window.start <= target.start && self.window.end >= target.end
    }
}

/// Slot updates produced by [`SlotPool::sync`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SlotDiff {
    /// `(slot, logical_row_index)` pairs to populate via `set_row_data` (or `push`
    /// when `slot >= previous_len`).
    pub writes: Vec<(usize, usize)>,
    /// Slots that left the visible window and should be parked (`at = -1`,
    /// releasing their text/items memory).
    pub parks: Vec<usize>,
    /// Tail truncation when switching chats left far too many parked slots.
    pub truncate_to: Option<usize>,
}

/// Maps logical row indices in `ChatList::window` to stable Slint `VecModel`
/// slots. Offscreen slots are recycled via `set_row_data` instead of
/// `insert(0)` / `remove(0)`, so Slint's repeater never marks onscreen rows
/// dirty when scrolling up or down.
#[derive(Default)]
pub struct SlotPool {
    slot_row: Vec<Option<usize>>,
    row_to_slot: HashMap<usize, usize>,
    slot_top: Vec<f32>,
}

impl SlotPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn slot_count(&self) -> usize {
        self.slot_row.len()
    }

    pub fn active_slots(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.slot_row.iter().enumerate().filter_map(|(s, r)| r.map(|j| (s, j)))
    }

    /// Updates cached `top` for `slot`; returns `true` only when it changed
    /// enough to push to Slint's `BODY_TOPS`.
    pub fn update_top(&mut self, slot: usize, top: f32) -> bool {
        if slot >= self.slot_top.len() {
            self.slot_top.resize(slot + 1, f32::NAN);
        }
        if (self.slot_top[slot] - top).abs() <= 0.25 {
            return false;
        }
        self.slot_top[slot] = top;
        true
    }

    /// Reconciles slots against `new_window`. When `reset` is true (chat
    /// switched or rows shifted above), slots are reassigned in place without
    /// calling `set_vec` or `insert(0)`.
    pub fn sync(&mut self, new_window: Range<usize>, changed: &[bool], reset: bool) -> SlotDiff {
        let mut diff = SlotDiff::default();
        if reset {
            self.row_to_slot.clear();
            let need = new_window.len();
            let keep = self.slot_row.len().min(MAX_PARKED_SLOTS.max(need));
            if keep < self.slot_row.len() {
                self.slot_row.truncate(keep);
                self.slot_top.truncate(keep);
                diff.truncate_to = Some(keep);
            }
            for (slot, j) in new_window.enumerate() {
                if slot == self.slot_row.len() {
                    self.slot_row.push(Some(j));
                    self.slot_top.push(f32::NAN);
                } else {
                    self.slot_row[slot] = Some(j);
                    self.slot_top[slot] = f32::NAN;
                }
                self.row_to_slot.insert(j, slot);
                diff.writes.push((slot, j));
            }
            for slot in need..self.slot_row.len() {
                if self.slot_row[slot].take().is_some() {
                    self.slot_top[slot] = f32::NAN;
                    diff.parks.push(slot);
                }
            }
            return diff;
        }

        // Release slots whose logical row left `new_window`.
        let mut newly_freed = Vec::new();
        let mut already_parked = Vec::new();
        for (slot, entry) in self.slot_row.iter_mut().enumerate() {
            match *entry {
                Some(j) if j < new_window.start || j >= new_window.end => {
                    self.row_to_slot.remove(&j);
                    *entry = None;
                    self.slot_top[slot] = f32::NAN;
                    newly_freed.push(slot);
                }
                None => already_parked.push(slot),
                _ => {}
            }
        }

        // Prefer reusing newly-vacated slots first so we avoid extra park writes.
        let mut free_slots = already_parked;
        free_slots.extend(newly_freed.iter().copied());
        let mut reused_freed = Vec::new();

        for j in new_window {
            if let Some(&slot) = self.row_to_slot.get(&j) {
                if changed.get(j).copied().unwrap_or(false) {
                    diff.writes.push((slot, j));
                }
            } else {
                let slot = match free_slots.pop() {
                    Some(s) => {
                        if newly_freed.contains(&s) {
                            reused_freed.push(s);
                        }
                        s
                    }
                    None => {
                        let s = self.slot_row.len();
                        self.slot_row.push(None);
                        self.slot_top.push(f32::NAN);
                        s
                    }
                };
                self.slot_row[slot] = Some(j);
                self.slot_top[slot] = f32::NAN;
                self.row_to_slot.insert(j, slot);
                diff.writes.push((slot, j));
            }
        }

        for slot in newly_freed {
            if !reused_freed.contains(&slot) {
                diff.parks.push(slot);
            }
        }
        diff
    }
}

/// A row's height before it's measured: its lines at the lane width.
pub fn estimate(row: &Row, width: f32) -> f32 {
    let carded = row.card != 0;
    let first = row.card == 1 || row.card == 2;
    let last = row.card == 1 || row.card == 4;
    let card_pad = if carded { row.card_pad.max(0.0) } else { 0.0 };
    let in_box = row.boxed != 0;
    let box_first = row.boxed == 1 || row.boxed == 2;
    let box_last = row.boxed == 1 || row.boxed == 4;
    let continued = row.style == "chunk-first" || row.style == "chunk-middle";
    let gap = if (carded && !last) || continued { 0.0 } else { 6.0 };
    let pad_top = if carded && first { card_pad.max(2.0) } else { 2.0 }
        + if in_box && box_first { 14.0 } else if in_box && row.sep { 18.0 } else { 0.0 };
    let pad_bottom = if carded && last { card_pad.max(2.0) } else { 2.0 }
        + gap
        + if in_box && box_last { 26.0 } else { 0.0 };
    let avail = if carded && row.card_align == "trailing" { width * 0.78 } else { width };
    let room = (avail - row.depth as f32 * 14.0 - card_pad * 2.0 - if in_box { 28.0 } else { 0.0 }).max(120.0);
    let lines = |text: &str, char_w: f32| -> f32 {
        let per = (room / char_w).max(10.0);
        text.split('\n').map(|l| (l.chars().count() as f32 / per).ceil().max(1.0)).sum()
    };
    pad_top
        + pad_bottom
        + match row.kind {
            RowKind::Text if row.style == "banner" => 34.0,
            RowKind::Text => lines(&row.text, 7.0) * 18.0,
            RowKind::Code => lines(&row.text, 7.2) * 15.5 + 16.0,
            RowKind::Image => row.image_h,
            RowKind::Divider => 1.0,
            RowKind::Composer => 80.0,
            RowKind::Empty => 60.0,
            RowKind::Table => 32.0,
            _ => 26.0,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Rc<Row> {
        Rc::new(Row { text: t.into(), ..Row::default() })
    }

    fn list(n: usize) -> (ChatList, Vec<Rc<Row>>) {
        let rows: Vec<Rc<Row>> = (0..n).map(|i| text(&format!("row {i}"))).collect();
        let mut l = ChatList::new();
        l.viewport(0.0, 500.0, 400.0, false);
        l.set_rows(&[], &rows, None, true);
        (l, rows)
    }

    #[test]
    fn measured_heights_are_kept_until_the_row_changes() {
        let (mut l, rows) = list(3);
        assert!(l.measured(1, 100.0, true));
        assert!(!l.measured(1, 100.0, true), "same height: nothing to do");
        let mut new = rows.clone();
        new[2] = text("changed");
        let changed = l.set_rows(&rows, &new, None, true);
        assert_eq!(changed, [false, false, true]);
        assert_eq!(l.heights[1], 100.0);
        assert_eq!(l.tops[2], l.tops[1] + 100.0);
    }

    #[test]
    fn a_row_above_the_view_growing_keeps_the_view_still() {
        let (mut l, _) = list(1000);
        l.scroll_request = None;
        l.viewport(5000.0, 500.0, 400.0, true);
        assert!(!l.following);
        let y = l.y;
        assert!(l.measured(0, l.heights[0] + 40.0, true));
        assert_eq!(l.y, y + 40.0);
        assert_eq!(l.scroll_delta_total, 40.0);
        assert!(l.scroll_delta_dirty);
        assert!(l.scroll_request.is_none(), "relative delta should not emit an absolute scroll");
        // Below the view: it stays.
        let below = l.rows_in(6000.0, 6001.0).start;
        l.measured(below, 300.0, true);
        assert_eq!(l.y, y + 40.0);
        assert_eq!(l.scroll_delta_total, 40.0);
    }

    #[test]
    fn a_drag_past_the_top_leaves_the_end() {
        let (mut l, _) = list(1000);
        assert!(l.following);
        let end = l.y;
        l.drag_scroll(-40.0);
        assert_eq!(l.y, end - 40.0);
        assert!(!l.following, "off the end, it no longer keeps to it");
        assert_eq!(l.scroll_request, Some(end - 40.0));
        // A row coming in while it scrolls up doesn't send it back down.
        l.scroll_request = None;
        assert!(l.measured(990, l.heights[990] + 30.0, true));
        assert!(l.y < end);
        // Back down to the end: it keeps to it again.
        l.drag_scroll(1000.0);
        assert!(l.following);
    }

    #[test]
    fn a_place_is_a_row_and_comes_back_to_it() {
        let (mut l, _) = list(1000);
        assert_eq!(l.place(), None, "at the end: nothing to keep");
        l.viewport(5000.0, 500.0, 400.0, true);
        let (k, into) = l.place().unwrap();
        assert!(l.tops[k] <= 5000.0 && 5000.0 < l.tops[k + 1]);
        assert_eq!(l.tops[k] + into, 5000.0);
        // Another chat, then this one again (its rows guessed afresh).
        let (mut m, _) = list(1000);
        m.stick = true;
        m.go_to(Some((k, into)));
        assert!(!m.following);
        assert_eq!(m.y, m.tops[k] + into);
        assert_eq!(m.scroll_request, Some(m.y));
        m.go_to(None);
        assert!(m.following);
        assert_eq!(m.y, m.total() - m.h);
        // A page (no `anchor: bottom`) starts at its top.
        m.stick = false;
        m.go_to(None);
        assert_eq!(m.y, 0.0);
    }

    #[test]
    fn a_row_straddling_the_top_edge_keeps_rows_below_still() {
        let (mut l, _) = list(1000);
        l.scroll_request = None;
        l.viewport(5000.0, 500.0, 400.0, true);
        // Find the row that straddles y = 5000.0.
        let straddle = l.rows_in(5000.0, 5001.0).start;
        assert!(l.tops[straddle] <= 5000.0 && l.tops[straddle + 1] > 5000.0);
        let next_screen_y = l.tops[straddle + 1] - l.y;
        l.measured(straddle, l.heights[straddle] + 60.0, true);
        assert_eq!(l.tops[straddle + 1] - l.y, next_screen_y, "rows below stay put on screen");
        assert_eq!(l.scroll_delta_total, 60.0);
    }

    #[test]
    fn unchanged_set_rows_does_not_force_scroll_when_scrolled_up() {
        let (mut l, rows) = list(1000);
        l.scroll_request = None;
        l.viewport(5000.0, 500.0, 400.0, true);
        l.set_rows(&rows, &rows, None, true);
        assert!(l.scroll_request.is_none());
        assert!(!l.scroll_delta_dirty);
    }

    #[test]
    fn in_place_row_update_keeps_measured_height_until_remeasured() {
        let (mut l, rows) = list(10);
        l.measured(9, 250.0, true);
        let mut updated = rows.clone();
        updated[9] = text("streaming token");
        l.set_rows(&rows, &updated, None, true);
        assert_eq!(l.heights[9], 250.0, "should not snap back to estimate before Slint measures");
        assert!(!l.measured[9]);
    }

    #[test]
    fn at_the_bottom_it_keeps_to_the_bottom() {
        let (mut l, rows) = list(1000);
        assert!(l.following);
        assert_eq!(l.y, l.total() - 500.0);
        let mut more = rows.clone();
        more.push(text("new"));
        l.set_rows(&rows, &more, None, true);
        assert_eq!(l.y, l.total() - 500.0);
        l.measured(1000, 400.0, true);
        assert_eq!(l.y, l.total() - 500.0);
    }

    #[test]
    fn older_rows_above_hold_the_view() {
        let (mut l, rows) = list(100);
        l.viewport(300.0, 500.0, 400.0, true);
        let anchor_top = l.tops[10];
        let mut new: Vec<Rc<Row>> = (0..5).map(|i| text(&format!("older {i}"))).collect();
        new.extend(rows.iter().cloned());
        l.set_rows(&rows, &new, Some((10, 15)), true);
        assert_eq!(l.y - l.tops[15], 300.0 - anchor_top);
    }

    #[test]
    fn rows_are_made_near_the_view_then_ahead() {
        let (mut l, _) = list(5000);
        l.viewport(50_000.0, 500.0, 400.0, true);
        // Scrolling: only what's near.
        let near = l.next_window();
        assert!(l.tops[near.start] <= 50_000.0 - OVERSCAN + 30.0 && l.tops[near.end - 1] >= 50_500.0 + OVERSCAN - 30.0);
        l.window = near.clone();
        l.last_user_scroll = Some(Instant::now() - SCROLL_QUIET);
        let mut w = l.next_window();
        assert_eq!(w.len(), near.len() + PREWARM_STEP);
        for _ in 0..1000 {
            l.window = w.clone();
            w = l.next_window();
        }
        assert!(l.tops[w.start] <= 50_000.0 - PREWARM_VIEWPORTS * 500.0 + 30.0 && l.tops[w.end - 1] >= 50_500.0 + PREWARM_VIEWPORTS * 500.0 - 30.0);
        assert!(l.prewarm_done());
        // A jump far away starts over there.
        l.viewport(1000.0, 500.0, 400.0, true);
        let jumped = l.next_window();
        assert!(jumped.end < w.start);
    }

    #[test]
    fn a_short_chat_makes_every_row() {
        let (mut l, _) = list(50);
        l.last_user_scroll = None;
        let mut w = l.next_window();
        for _ in 0..30 {
            l.window = w.clone();
            w = l.next_window();
        }
        assert_eq!(w, 0..50);
        assert!(l.prewarm_done());
    }

    #[test]
    fn slot_pool_recycles_offscreen_slots_without_touching_visible_rows() {
        let mut pool = SlotPool::new();
        let d1 = pool.sync(50..60, &[], true);
        assert_eq!(d1.writes.len(), 10);
        assert_eq!(pool.slot_count(), 10);
        // Scroll up by 2 rows: rows 58, 59 leave and their slots are reused for 48, 49.
        let d2 = pool.sync(48..58, &[], false);
        assert_eq!(d2.writes.len(), 2, "only the 2 entering rows are written");
        assert!(d2.parks.is_empty(), "vacated slots are immediately reused");
        assert_eq!(pool.slot_count(), 10, "pool size stays constant");
        // Visible rows 50..58 keep their exact slots untouched.
        let active: HashMap<usize, usize> = pool.active_slots().map(|(s, r)| (r, s)).collect();
        for r in 50..58 {
            assert_eq!(active[&r], r - 50);
        }
        // In-place change on row 52 touches only row 52's slot.
        let mut changed = vec![false; 60];
        changed[52] = true;
        let d3 = pool.sync(48..58, &changed, false);
        assert_eq!(d3.writes, vec![(2, 52)]);
        assert!(d3.parks.is_empty());
    }

    #[test]
    fn scrolling_five_thousand_rows_stays_bounded_in_slots_and_work() {
        let (mut l, _) = list(5000);
        let mut pool = SlotPool::new();
        l.viewport(50_000.0, 600.0, 720.0, true);
        let w = l.next_window();
        pool.sync(w.clone(), &[], true);
        l.window = w;
        let mut max_writes_per_step = 0usize;
        for step in 1..=200 {
            let y = (50_000.0 - step as f32 * 40.0).max(0.0);
            l.viewport(y, 600.0, 720.0, true);
            let next = l.next_window();
            if next != l.window {
                let diff = pool.sync(next.clone(), &[], false);
                max_writes_per_step = max_writes_per_step.max(diff.writes.len());
                l.window = next;
            }
        }
        assert!(pool.slot_count() <= 96, "slot pool stayed bounded: {}", pool.slot_count());
        assert!(max_writes_per_step <= 4, "scroll step only touched newly entering rows: {max_writes_per_step}");
    }

    #[test]
    fn prompt_target_steps_through_your_messages() {
        let user_row = |card: u8| Rc::new(Row { card_align: "trailing".into(), card, ..Row::default() });
        let bot_row = || Rc::new(Row::default());
        let rows = vec![user_row(1), bot_row(), user_row(2), user_row(4), bot_row(), user_row(0)];
        assert_eq!(ChatList::prompt_starts(&rows), [0, 2, 5]);
        let tops = [0.0, 100.0, 200.0, 250.0, 300.0, 500.0, 600.0];
        // From the top: on to 2, then 5, then nothing.
        assert_eq!(ChatList::prompt_target(&rows, &tops, 0.0, true), Some(2));
        assert_eq!(ChatList::prompt_target(&rows, &tops, 200.0 - ChatList::PROMPT_MARGIN, true), Some(5));
        assert_eq!(ChatList::prompt_target(&rows, &tops, 500.0 - ChatList::PROMPT_MARGIN, true), None);
        // Back from 5 goes to 2, then 0.
        assert_eq!(ChatList::prompt_target(&rows, &tops, 500.0 - ChatList::PROMPT_MARGIN, false), Some(2));
        assert_eq!(ChatList::prompt_target(&rows, &tops, 200.0 - ChatList::PROMPT_MARGIN, false), Some(0));
    }

    #[test]
    fn last_user_row_finds_top_of_last_trailing_bubble() {
        let user_row = |card: u8| Rc::new(Row { card_align: "trailing".into(), card, ..Row::default() });
        let bot_row = || Rc::new(Row::default());
        let rows = vec![user_row(1), bot_row(), user_row(2), user_row(4), bot_row(), bot_row()];
        assert_eq!(ChatList::last_user_row(&rows), Some(2));
        assert_eq!(ChatList::last_user_row(&[bot_row()]), None);
    }
}
