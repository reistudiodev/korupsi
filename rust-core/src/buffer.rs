use std::time::Instant;

use ropey::Rope;

use crate::manager::BufferId;
use crate::undo::{Restored, Selection, UndoHistory};

/// Text statistics, returned by value across the FFI.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferStats {
    pub lines: usize,
    pub chars: usize,
    pub bytes: usize,
}

/// Staleness status of a buffer relative to the file on disk.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferStaleness {
    /// In sync with disk (or file does not exist yet).
    Fresh = 0,
    /// Disk modification time is strictly newer than last known mtime.
    ModifiedExternally = 1,
    /// File previously existed on disk but has since been deleted.
    DeletedExternally = 2,
    /// Buffer has no associated path (untitled).
    NoPath = 3,
}

/// One open document. The rope is the single source of truth for the text;
/// Swift only keeps a cache for the active tab. Fields for later phases are
/// present from the start so they don't need a struct migration.
pub(crate) struct BufferEntry {
    #[expect(dead_code, reason = "kept for debugging; the manager keys buffers by id")]
    pub id: BufferId,
    pub base_rope: Rope,
    /// Shadow buffer for AI streaming transactions.
    pub ai_staging_rope: Option<Rope>,
    /// Char range in `base_rope` being replaced by the active AI staging transaction.
    pub ai_stage_range: Option<(usize, usize)>,
    /// Set while an AI transaction owns the buffer.
    pub locked_by_ai: bool,
    /// Single source of truth for the tab's "modified" marker. Swift must
    /// query this instead of comparing strings itself.
    pub dirty: bool,
    /// When the current dirty session began (auto-save debounce).
    pub first_dirty_at: Option<Instant>,
    /// Last edit time, kept even after a save (debounce policy).
    pub last_edit_at: Option<Instant>,
    /// Length (UTF-16 code units) of the longest line, computed once at open.
    /// Drives the horizontal scroll extent without laying out any line.
    /// TODO(Milestone 2): recompute on edits that can lengthen a line.
    pub max_line_utf16: u64,
    /// The file this buffer edits, if any (untitled buffers have none).
    /// Workspace search reads open buffers instead of the disk copy, so
    /// unsaved edits are searchable.
    pub path: Option<String>,
    /// Last known disk modification time when opened, saved, or reloaded.
    /// Used to tell when the file changed on disk.
    pub last_known_mtime: Option<std::time::SystemTime>,
    /// Bumped by every edit that changes the text. A save records the
    /// version it wrote, so edits typed while a background save runs are
    /// not marked saved when it finishes.
    pub version: u64,
    /// Version a queued/running background save is writing, if any.
    pub save_in_flight: Option<u64>,
    /// Undo/redo for edits made through `edit_recorded`.
    pub undo: UndoHistory,
}

impl BufferEntry {
    /// Builds an entry around a rope that was constructed by the caller, so
    /// the expensive `Rope::from_str` can happen outside the global mutex.
    pub fn from_rope(id: BufferId, rope: Rope, max_line_utf16: u64) -> Self {
        Self {
            id,
            base_rope: rope,
            ai_staging_rope: None,
            ai_stage_range: None,
            locked_by_ai: false,
            dirty: false,
            first_dirty_at: None,
            last_edit_at: None,
            max_line_utf16,
            path: None,
            last_known_mtime: None,
            version: 0,
            save_in_flight: None,
            undo: UndoHistory::default(),
        }
    }

    pub fn stats(&self) -> BufferStats {
        BufferStats {
            lines: self.base_rope.len_lines(),
            chars: self.base_rope.len_chars(),
            bytes: self.base_rope.len_bytes(),
        }
    }

    /// Replaces byte range `[byte_start, byte_end)` with `replacement`.
    /// Both offsets are clamped to the text and snapped to char boundaries
    /// (`byte_to_char` maps mid-char bytes to the containing char, then
    /// `char_to_byte` snaps down to its start), so this never panics and can
    /// never split a multi-byte char.
    pub fn apply_edit(&mut self, byte_start: usize, byte_end: usize, replacement: &str) {
        let rope = &mut self.base_rope;
        let len = rope.len_bytes();
        let start = rope.char_to_byte(rope.byte_to_char(byte_start.min(len)));
        let end = rope.char_to_byte(rope.byte_to_char(byte_end.min(len).max(start)));
        let (cs, ce) = (rope.byte_to_char(start), rope.byte_to_char(end));
        if cs == ce && replacement.is_empty() {
            return; // no-op edit: content unchanged, keep the dirty state
        }
        rope.remove(cs..ce);
        rope.insert(cs, replacement);
        self.undo.forget();
        self.dirty = true;
        self.version += 1;
        let now = Instant::now();
        self.last_edit_at = Some(now);
        if self.first_dirty_at.is_none() {
            self.first_dirty_at = Some(now);
        }
    }

    /// `apply_edit`, recorded in the undo history. `before`/`after` are the
    /// editor's selections around the edit, handed back on undo/redo.
    pub fn edit_recorded(
        &mut self,
        byte_start: usize,
        byte_end: usize,
        replacement: &str,
        before: Selection,
        after: Selection,
    ) {
        let rope = &mut self.base_rope;
        let len = rope.len_bytes();
        let start = rope.char_to_byte(rope.byte_to_char(byte_start.min(len)));
        let end = rope.char_to_byte(rope.byte_to_char(byte_end.min(len).max(start)));
        let (cs, ce) = (rope.byte_to_char(start), rope.byte_to_char(end));
        if cs == ce && replacement.is_empty() {
            return;
        }
        let now = Instant::now();
        self.undo.edit(rope, cs..ce, replacement, before, after, now);
        self.touch(now);
    }

    pub fn undo(&mut self) -> Option<Restored> {
        let restored = self.undo.undo(&mut self.base_rope)?;
        self.after_history_change();
        Some(restored)
    }

    pub fn redo(&mut self) -> Option<Restored> {
        let restored = self.undo.redo(&mut self.base_rope)?;
        self.after_history_change();
        Some(restored)
    }

    /// An undo/redo may swap in a whole other rope: its longest line too.
    /// Back at the saved text, the buffer is clean again.
    fn after_history_change(&mut self) {
        self.max_line_utf16 = max_line_utf16_len(&self.base_rope);
        self.touch(Instant::now());
        if self.undo.is_at_saved() {
            self.mark_saved();
        }
    }

    fn touch(&mut self, now: Instant) {
        self.dirty = true;
        self.version += 1;
        self.last_edit_at = Some(now);
        if self.first_dirty_at.is_none() {
            self.first_dirty_at = Some(now);
        }
    }

    pub fn mark_saved(&mut self) {
        self.undo.mark_saved();
        self.dirty = false;
        self.first_dirty_at = None;
    }

    /// Marks the buffer saved only if the text is still the `version` that
    /// was written; returns whether it is now clean.
    pub fn mark_saved_at(&mut self, version: u64) -> bool {
        if self.version == version {
            self.mark_saved();
        }
        !self.dirty
    }

    /// Starts an AI staging transaction over char range `[char_start, char_end)`
    /// without mutating `base_rope`. Returns the original slice text.
    pub fn begin_ai_stage(&mut self, char_start: usize, char_end: usize) -> String {
        let len = self.base_rope.len_chars();
        let cs = char_start.min(len);
        let ce = char_end.min(len).max(cs);
        self.ai_staging_rope = Some(self.base_rope.clone());
        self.ai_stage_range = Some((cs, ce));
        self.locked_by_ai = true;
        self.base_rope.slice(cs..ce).to_string()
    }

    /// Updates the shadow `ai_staging_rope` with the latest streamed replacement
    /// text for the staged range. `base_rope` remains completely untouched.
    pub fn update_ai_stage(&mut self, replacement: &str) -> bool {
        if !self.locked_by_ai {
            return false;
        }
        let Some((cs, ce)) = self.ai_stage_range else { return false };
        let mut staged = self.base_rope.clone();
        let len = staged.len_chars();
        let cs = cs.min(len);
        let ce = ce.min(len).max(cs);
        staged.remove(cs..ce);
        staged.insert(cs, replacement);
        self.ai_staging_rope = Some(staged);
        true
    }

    /// Commits the staged replacement into `base_rope` as a single undoable
    /// edit, returning the new char range `(start, end)` of the inserted text.
    pub fn accept_ai_stage(&mut self) -> Option<(usize, usize)> {
        let staged = self.ai_staging_rope.take()?;
        let (cs, ce) = self.ai_stage_range.take()?;
        self.locked_by_ai = false;
        let base_len = self.base_rope.len_chars();
        let cs = cs.min(base_len);
        let ce = ce.min(base_len).max(cs);
        let tail_len = base_len - ce;
        let staged_end = staged.len_chars().saturating_sub(tail_len).max(cs);
        let replacement = staged.slice(cs..staged_end).to_string();
        let byte_start = self.base_rope.char_to_byte(cs);
        let byte_end = self.base_rope.char_to_byte(ce);
        let new_end = cs + replacement.chars().count();
        self.edit_recorded(
            byte_start,
            byte_end,
            &replacement,
            Selection { start: cs as u64, end: ce as u64 },
            Selection { start: cs as u64, end: new_end as u64 },
        );
        self.max_line_utf16 = max_line_utf16_len(&self.base_rope);
        Some((cs, new_end))
    }

    /// Aborts the active AI staging transaction, leaving `base_rope` untouched.
    pub fn reject_ai_stage(&mut self) -> bool {
        let had = self.locked_by_ai || self.ai_staging_rope.is_some();
        self.ai_staging_rope = None;
        self.ai_stage_range = None;
        self.locked_by_ai = false;
        had
    }

}

/// Longest line length (UTF-16 code units) in one pass. Run once at
/// open (on the background open thread) so the horizontal scroll extent is
/// available without ever laying out a line.
pub(crate) fn max_line_utf16_len(rope: &Rope) -> u64 {
    if rope.len_lines() > 20_000 {
        let mut max_len = 0u64;
        for line in rope.lines().take(5_000) {
            let len = line.len_utf16_cu() as u64;
            if len > max_len {
                max_len = len;
            }
        }
        return max_len.max(120);
    }
    rope.lines().map(|l| l.len_utf16_cu() as u64).max().unwrap_or(0)
}

/// Uses OS-optimized SIMD (`libc::memchr` — NEON on Apple Silicon, AVX2 on x86_64)
/// to locate the next `\n` byte starting at `start`.
#[inline]
fn find_newline_simd(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() {
        return None;
    }
    let slice = &bytes[start..];
    // SAFETY: `memchr` reads `slice.len()` bytes of a live slice.
    let ptr = unsafe {
        libc::memchr(
            slice.as_ptr() as *const libc::c_void,
            b'\n' as libc::c_int,
            slice.len(),
        )
    };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: `memchr` returned a pointer into `slice`, so both are in one allocation.
        let offset = unsafe { (ptr as *const u8).offset_from(slice.as_ptr()) as usize };
        Some(start + offset)
    }
}

/// Validates UTF-8 and builds a `Rope` + `max_line_utf16` from raw bytes.
/// For large documents (> 2 MB), uses SIMD `memchr` to split on `\n` boundaries
/// and runs UTF-8 validation, Rope B-Tree construction, and max-line scanning
/// simultaneously across all CPU cores via `std::thread::scope`.
pub(crate) fn build_rope_from_bytes(bytes: &[u8]) -> Option<(Rope, u64)> {
    let total_len = bytes.len();
    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);

    if total_len < 2 * 1024 * 1024 || num_threads <= 1 {
        let text = std::str::from_utf8(bytes).ok()?;
        let rope = Rope::from_str(text);
        let max_line = max_line_utf16_len(&rope);
        return Some((rope, max_line));
    }

    let chunk_size = total_len / num_threads;
    let mut split_points = Vec::with_capacity(num_threads + 1);
    split_points.push(0);

    let mut current = 0;
    for _ in 1..num_threads {
        let target = current + chunk_size;
        if target >= total_len {
            break;
        }
        // SIMD-accelerated scan to the next '\n' (0x0A is ASCII, so never splits a multi-byte UTF-8 char)
        if let Some(nl_pos) = find_newline_simd(bytes, target) {
            let next_start = nl_pos + 1;
            if next_start > current && next_start < total_len {
                split_points.push(next_start);
                current = next_start;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    split_points.push(total_len);

    let byte_chunks: Vec<&[u8]> = split_points
        .windows(2)
        .map(|w| &bytes[w[0]..w[1]])
        .collect();

    let actual_threads = byte_chunks.len();
    if actual_threads <= 1 {
        let text = std::str::from_utf8(bytes).ok()?;
        let rope = Rope::from_str(text);
        let max_line = max_line_utf16_len(&rope);
        return Some((rope, max_line));
    }

    let results: Vec<Option<(Rope, u64)>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(actual_threads);
        for chunk in byte_chunks {
            handles.push(s.spawn(move || {
                let chunk_str = std::str::from_utf8(chunk).ok()?;
                let sub_rope = Rope::from_str(chunk_str);
                let sub_max = max_line_utf16_len(&sub_rope);
                Some((sub_rope, sub_max))
            }));
        }
        // A chunk whose thread panicked counts as one that failed to decode.
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    });

    let mut iter = results.into_iter();
    let (mut root, mut max_line) = iter.next()??;
    for res in iter {
        let (sub_rope, sub_max) = res?;
        root.append(sub_rope);
        if sub_max > max_line {
            max_line = sub_max;
        }
    }
    Some((root, max_line))
}

/// Builds a `Rope` from an already-validated `&str` slice in parallel.
pub(crate) fn build_rope_from_str(text: &str) -> Rope {
    build_rope_from_bytes(text.as_bytes())
        .map(|(r, _)| r)
        .unwrap_or_else(|| Rope::from_str(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parallel_rope_matches_sequential() {
        let mut s = String::with_capacity(180_000_000);
        for _ in 0..7_000_000 {
            s.push_str("const item_id = 99999;\n");
        }
        let bytes = s.as_bytes();

        let t0 = Instant::now();
        let seq_str = std::str::from_utf8(bytes).unwrap();
        let seq = Rope::from_str(seq_str);
        let seq_max = max_line_utf16_len(&seq);
        let d_seq = t0.elapsed();

        let t1 = Instant::now();
        let (par, par_max) = build_rope_from_bytes(bytes).unwrap();
        let d_par = t1.elapsed();

        println!(
            "7M lines JS ({} MB): sequential={:?}, parallel+SIMD={:?} ({:.2}x speedup)",
            bytes.len() / (1024 * 1024),
            d_seq,
            d_par,
            d_seq.as_secs_f64() / d_par.as_secs_f64()
        );

        assert_eq!(seq.len_lines(), par.len_lines());
        assert_eq!(seq.len_bytes(), par.len_bytes());
        assert_eq!(seq.len_chars(), par.len_chars());
        assert_eq!(seq_max, par_max);
    }

    #[test]
    fn recorded_edits_undo_and_redo_by_byte_offsets() {
        let sel = |n| Selection { start: n, end: n };
        let mut e = BufferEntry::from_rope(1, Rope::from_str("héllo"), 5);
        // é is bytes 1..3.
        e.edit_recorded(1, 3, "e", sel(1), sel(2));
        assert_eq!(e.base_rope.to_string(), "hello");
        let v = e.version;
        assert_eq!(e.undo().unwrap().selection, sel(1));
        assert_eq!(e.base_rope.to_string(), "héllo");
        assert!(!e.dirty && e.version > v, "back at the opened text: clean");
        e.redo();
        assert_eq!(e.base_rope.to_string(), "hello");
        assert!(e.undo.can_undo() && !e.undo.can_redo());
    }

    #[test]
    fn ai_staging_transaction_accept_and_reject_preserve_base_and_undo() {
        let mut e = BufferEntry::from_rope(1, Rope::from_str("fn foo() {\n    old();\n}\n"), 12);
        let orig_ver = e.version;
        let slice = e.begin_ai_stage(15, 21);
        assert_eq!(slice, "old();");
        assert!(e.locked_by_ai);
        assert!(e.update_ai_stage("new_call();"));
        // Base rope is still untouched while staged!
        assert_eq!(e.base_rope.to_string(), "fn foo() {\n    old();\n}\n");
        assert_eq!(e.ai_staging_rope.as_ref().unwrap().to_string(), "fn foo() {\n    new_call();\n}\n");
        assert!(!e.dirty && e.version == orig_ver);

        // Rejecting leaves base completely clean
        assert!(e.reject_ai_stage());
        assert!(!e.locked_by_ai && e.ai_staging_rope.is_none());
        assert_eq!(e.base_rope.to_string(), "fn foo() {\n    old();\n}\n");

        // Re-stage and accept -> single undoable step
        e.begin_ai_stage(15, 21);
        e.update_ai_stage("stream_1");
        e.update_ai_stage("final_call();");
        let range = e.accept_ai_stage().unwrap();
        assert_eq!(range, (15, 28));
        assert!(!e.locked_by_ai && e.dirty);
        assert_eq!(e.base_rope.to_string(), "fn foo() {\n    final_call();\n}\n");
        e.undo().unwrap();
        assert_eq!(e.base_rope.to_string(), "fn foo() {\n    old();\n}\n");
    }
}
