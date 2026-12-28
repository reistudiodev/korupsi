use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use ropey::Rope;

use crate::buffer::{BufferEntry, BufferStaleness, BufferStats};
use crate::ffi::UndoResult;
use crate::undo::{Selection, UndoHistory};
use crate::utf16;

/// Handle to an open document, issued by Rust. `0` is never a valid id.
pub type BufferId = u64;

/// Test-only sentinel for "no such buffer".
#[cfg(test)]
pub(crate) const INVALID_ID: BufferId = 0;

/// Process-global registry of all open document buffers. All FFI calls
/// funnel through this; only ids (never pointers) cross the FFI boundary, so
/// a stale handle can never be a use-after-free.
pub struct BufferManager {
    buffers: HashMap<BufferId, BufferEntry>,
    next_id: BufferId,
}

static MANAGER: OnceLock<Mutex<BufferManager>> = OnceLock::new();

/// The global manager. A plain `std::sync::Mutex` is uncontended today (all
/// FFI calls come from the main thread) and is ready for a background I/O worker.
pub fn global() -> &'static Mutex<BufferManager> {
    MANAGER.get_or_init(|| Mutex::new(BufferManager::default()))
}

/// Locks the global manager, recovering from poison instead of panicking —
/// the FFI must never unwind.
pub(crate) fn lock_global() -> MutexGuard<'static, BufferManager> {
    global().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Reads a buffer's file again into the same buffer (same id), dropping its
/// edits and undo history and recording the file's mtime. The file is read
/// and the rope built outside the lock. False when the buffer has no file
/// or it can't be read as UTF-8.
pub fn reload_from_disk(id: BufferId) -> bool {
    let Some(path) = lock_global().path(id) else { return false };
    let Ok(bytes) = std::fs::read(&path) else { return false };
    let Some((rope, max_line)) = crate::buffer::build_rope_from_bytes(&bytes) else { return false };
    let mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    lock_global().reload_with_rope(id, rope, max_line, mtime).is_ok()
}

impl Default for BufferManager {
    fn default() -> Self {
        Self {
            buffers: HashMap::new(),
            next_id: 1,
        }
    }
}

impl BufferManager {
    /// Opens a new buffer. Freshly opened buffers are clean: their content
    /// equals what is on disk, the same guarantee `savedContent == content`
    /// used to express.
    pub fn open(&mut self, initial_text: &str) -> BufferId {
        let rope = crate::buffer::build_rope_from_str(initial_text);
        let max_line = crate::buffer::max_line_utf16_len(&rope);
        self.insert_rope(rope, max_line)
    }

    /// Inserts an already-built rope under a fresh id. Callers build the
    /// rope (and its `max_line_utf16` scan) OUTSIDE the global mutex —
    /// `Rope::from_str` on a multi-MB document takes tens of ms, and holding
    /// the lock through it would stall every keystroke on the main thread.
    /// This call itself is just an id bump and a HashMap insert.
    pub fn insert_rope(&mut self, rope: Rope, max_line_utf16: u64) -> BufferId {
        let id = self.next_id;
        self.next_id += 1;
        self.buffers.insert(id, BufferEntry::from_rope(id, rope, max_line_utf16));
        id
    }

    /// Drops the buffer and its rope. `None` after this everywhere.
    pub fn close(&mut self, id: BufferId) {
        self.buffers.remove(&id);
        #[cfg(feature = "syntax-tree")]
        crate::syntax::tree::forget_buffer(id);
    }

    pub fn apply_edit(
        &mut self,
        id: BufferId,
        byte_start: usize,
        byte_end: usize,
        replacement: &str,
    ) -> Option<BufferStats> {
        let entry = self.buffers.get_mut(&id)?;
        entry.apply_edit(byte_start, byte_end, replacement);
        Some(entry.stats())
    }

    pub fn edit_recorded(
        &mut self,
        id: BufferId,
        byte_start: usize,
        byte_end: usize,
        replacement: &str,
        before: Selection,
        after: Selection,
    ) -> Option<BufferStats> {
        let entry = self.buffers.get_mut(&id)?;
        entry.edit_recorded(byte_start, byte_end, replacement, before, after);
        Some(entry.stats())
    }

    /// Undoes (or, with `redo`, redoes) one step, with what the editor
    /// needs to follow in UTF-16.
    pub fn undo(&mut self, id: BufferId, redo: bool) -> Option<UndoResult> {
        let entry = self.buffers.get_mut(&id)?;
        let restored = if redo { entry.redo() } else { entry.undo() }?;
        let mut result = UndoResult {
            ok: true,
            stats: entry.stats(),
            selection: restored.selection,
            clean: !entry.dirty,
            ..Default::default()
        };
        if let Some(span) = restored.span {
            result.has_span = true;
            result.span_start = entry.base_rope.char_to_utf16_cu(span.at) as u64;
            result.span_old_len = span.old_utf16 as u64;
            result.span_new_len = span.new_utf16 as u64;
        }
        Some(result)
    }

    pub(crate) fn with_history<T>(&mut self, id: BufferId, f: impl FnOnce(&mut UndoHistory) -> T) -> Option<T> {
        self.buffers.get_mut(&id).map(|e| f(&mut e.undo))
    }

    /// Edits until the matching `end_group` undo as one step. Nests.
    pub fn begin_group(&mut self, id: BufferId) {
        let _ = self.with_history(id, |h| h.begin_group());
    }

    pub fn end_group(&mut self, id: BufferId) {
        let _ = self.with_history(id, |h| h.end_group());
    }

    pub fn clear_history(&mut self, id: BufferId) {
        if let Some(entry) = self.buffers.get_mut(&id) {
            if entry.dirty {
                entry.undo.forget();
            } else {
                entry.undo.clear();
            }
        }
    }

    /// Goes up with every change to the text (edit, undo, reload).
    pub fn version(&self, id: BufferId) -> Option<u64> {
        self.buffers.get(&id).map(|e| e.version)
    }

    pub fn stats(&self, id: BufferId) -> Option<BufferStats> {
        self.buffers.get(&id).map(BufferEntry::stats)
    }

    pub fn text(&self, id: BufferId) -> Option<String> {
        self.buffers.get(&id).map(|e| e.base_rope.to_string())
    }

    pub fn is_dirty(&self, id: BufferId) -> bool {
        self.buffers.get(&id).map(|e| e.dirty).unwrap_or(false)
    }

    pub fn mark_saved(&mut self, id: BufferId) {
        if let Some(entry) = self.buffers.get_mut(&id) {
            entry.mark_saved();
        }
    }

    /// Snapshot for a save: the text version and an O(1) rope clone (ropes
    /// share their nodes), so the write happens without holding the lock.
    /// `background` saves are skipped (None) while one for the same version
    /// is already queued, so a repeating auto-save timer can't pile them up.
    pub fn begin_save(&mut self, id: BufferId, background: bool) -> Option<(u64, Rope)> {
        let entry = self.buffers.get_mut(&id)?;
        if background {
            if entry.save_in_flight == Some(entry.version) {
                return None;
            }
            entry.save_in_flight = Some(entry.version);
        }
        Some((entry.version, entry.base_rope.clone()))
    }

    /// Records a finished save of `version`. Returns whether the buffer is
    /// still dirty (it is if the write failed or edits arrived meanwhile).
    /// A closed buffer reports clean.
    pub fn finish_save(&mut self, id: BufferId, version: u64, ok: bool, background: bool) -> bool {
        let Some(entry) = self.buffers.get_mut(&id) else { return false };
        if background && entry.save_in_flight == Some(version) {
            entry.save_in_flight = None;
        }
        if ok {
            if let Some(ref p) = entry.path {
                entry.last_known_mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
            }
            !entry.mark_saved_at(version)
        } else {
            entry.dirty
        }
    }

    pub fn utf16_to_byte(&self, id: BufferId, offset: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| utf16::utf16_to_byte(&e.base_rope, offset) as u64)
            .unwrap_or(0)
    }

    pub fn byte_to_utf16(&self, id: BufferId, offset: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| utf16::byte_to_utf16(&e.base_rope, offset))
            .unwrap_or(0)
    }

    /// UTF-16 code-unit offset -> 0-based line index, clamped. Unknown id -> 0.
    pub fn utf16_to_line(&self, id: BufferId, offset: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| utf16::utf16_to_line(&e.base_rope, offset) as u64)
            .unwrap_or(0)
    }

    /// 0-based line index -> UTF-16 code-unit offset of that line's start,
    /// clamped to the last line. Unknown id -> 0. O(log N).
    pub fn line_to_utf16(&self, id: BufferId, line: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| utf16::line_to_utf16(&e.base_rope, line))
            .unwrap_or(0)
    }

    /// UTF-16 code-unit offset -> char index, clamped. Unknown id -> 0. Used
    /// for caret movement that never splits a surrogate pair (emoji etc.).
    pub fn utf16_to_char(&self, id: BufferId, offset: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| {
                let cu = (offset as usize).min(e.base_rope.len_utf16_cu());
                e.base_rope.utf16_cu_to_char(cu) as u64
            })
            .unwrap_or(0)
    }

    /// The grapheme cluster boundary after (`forward`) or before a UTF-16
    /// offset, as a UTF-16 offset. Clamped; unknown id -> 0.
    pub fn grapheme_boundary(&self, id: BufferId, utf16_offset: u64, forward: bool) -> u64 {
        let Some(entry) = self.buffers.get(&id) else { return 0 };
        let rope = &entry.base_rope;
        let byte = utf16::utf16_to_byte(rope, utf16_offset);
        let target = if forward {
            crate::grapheme::next_boundary(rope, byte)
        } else {
            crate::grapheme::prev_boundary(rope, byte)
        };
        utf16::byte_to_utf16(rope, target as u64)
    }

    /// Char index -> UTF-16 code-unit offset, clamped. Unknown id -> 0.
    pub fn char_to_utf16(&self, id: BufferId, offset: u64) -> u64 {
        self.buffers
            .get(&id)
            .map(|e| {
                let c = (offset as usize).min(e.base_rope.len_chars());
                e.base_rope.char_to_utf16_cu(c) as u64
            })
            .unwrap_or(0)
    }

    /// Returns the file path associated with the buffer, if any.
    pub fn path(&self, id: BufferId) -> Option<String> {
        self.buffers.get(&id).and_then(|e| e.path.clone())
    }

    /// Records the file a buffer edits (None for untitled). Records last_known_mtime
    /// from the file on disk if it exists. Unknown id: no-op.
    pub fn set_path(&mut self, id: BufferId, path: Option<String>) {
        if let Some(entry) = self.buffers.get_mut(&id) {
            entry.last_known_mtime = path.as_ref().and_then(|p| {
                std::fs::metadata(p).ok().and_then(|m| m.modified().ok())
            });
            entry.path = path;
        }
    }

    /// Checks if the file on disk has changed since it was opened, saved, or reloaded.
    pub fn check_staleness(&self, id: BufferId) -> BufferStaleness {
        let Some(entry) = self.buffers.get(&id) else { return BufferStaleness::Fresh };
        let Some(ref path) = entry.path else { return BufferStaleness::NoPath };
        let last_known = match entry.last_known_mtime {
            Some(t) => t,
            None => return BufferStaleness::Fresh,
        };

        match std::fs::metadata(path) {
            Ok(meta) => match meta.modified() {
                Ok(current_mtime) => {
                    if current_mtime > last_known {
                        BufferStaleness::ModifiedExternally
                    } else {
                        BufferStaleness::Fresh
                    }
                }
                Err(_) => BufferStaleness::Fresh,
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                BufferStaleness::DeletedExternally
            }
            Err(_) => BufferStaleness::Fresh,
        }
    }

    /// Updates last_known_mtime to current file mtime on disk (when keeping local buffer changes).
    pub fn update_last_known_mtime(&mut self, id: BufferId) {
        if let Some(entry) = self.buffers.get_mut(&id) {
            if let Some(ref p) = entry.path {
                entry.last_known_mtime = std::fs::metadata(p).ok().and_then(|m| m.modified().ok());
            }
        }
    }

    /// Starts an AI staging transaction on `id` over char range `[char_start, char_end)`.
    pub fn begin_ai_stage(&mut self, id: BufferId, char_start: usize, char_end: usize) -> Option<String> {
        Some(self.buffers.get_mut(&id)?.begin_ai_stage(char_start, char_end))
    }

    /// Streams/updates the proposed replacement inside `id`'s shadow staging rope.
    pub fn update_ai_stage(&mut self, id: BufferId, replacement: &str) -> bool {
        self.buffers.get_mut(&id).is_some_and(|e| e.update_ai_stage(replacement))
    }

    /// Returns the full staged document text while an AI staging transaction is active.
    pub fn ai_staged_text(&self, id: BufferId) -> Option<String> {
        self.buffers.get(&id)?.ai_staging_rope.as_ref().map(|r| r.to_string())
    }

    /// Whether `id` currently has an active AI staging transaction.
    pub fn is_ai_staged(&self, id: BufferId) -> bool {
        self.buffers.get(&id).is_some_and(|e| e.locked_by_ai && e.ai_staging_rope.is_some())
    }

    /// Commits the active AI stage on `id` as one undoable edit.
    pub fn accept_ai_stage(&mut self, id: BufferId) -> Option<(usize, usize)> {
        self.buffers.get_mut(&id)?.accept_ai_stage()
    }

    /// Discards the active AI stage on `id` without touching the base buffer.
    pub fn reject_ai_stage(&mut self, id: BufferId) -> bool {
        self.buffers.get_mut(&id).is_some_and(|e| e.reject_ai_stage())
    }

    /// Reloads the buffer in place with a new rope and disk modification time.
    /// Resets dirty flag and bumps the version.
    pub fn reload_with_rope(
        &mut self,
        id: BufferId,
        rope: Rope,
        max_line_utf16: u64,
        mtime: Option<std::time::SystemTime>,
    ) -> Result<BufferStats, String> {
        let entry = self.buffers.get_mut(&id).ok_or("unknown buffer")?;
        entry.base_rope = rope;
        entry.undo.clear();
        entry.max_line_utf16 = max_line_utf16;
        entry.dirty = false;
        entry.first_dirty_at = None;
        entry.last_edit_at = None;
        entry.version += 1;
        entry.last_known_mtime = mtime;
        Ok(entry.stats())
    }

    /// A cheap snapshot of a buffer's rope (ropey clones share structure),
    /// so callers can scan it after releasing the global lock.
    pub fn rope_snapshot(&self, id: BufferId) -> Option<Rope> {
        self.buffers.get(&id).map(|e| e.base_rope.clone())
    }

    /// `(path, rope snapshot)` for every buffer that edits a file.
    pub fn open_documents(&self) -> Vec<(String, Rope)> {
        self.buffers
            .values()
            .filter_map(|e| e.path.clone().map(|p| (p, e.base_rope.clone())))
            .collect()
    }

    /// `(path, BufferId)` for every buffer that edits a file.
    pub fn open_document_ids(&self) -> Vec<(String, BufferId)> {
        self.buffers
            .iter()
            .filter_map(|(&id, e)| e.path.clone().map(|p| (p, id)))
            .collect()
    }

    /// Longest line length (UTF-16 code units), stored at open. Unknown id -> 0.
    pub fn max_line_utf16(&self, id: BufferId) -> u64 {
        self.buffers.get(&id).map(|e| e.max_line_utf16).unwrap_or(0)
    }

    /// Text of the UTF-16 range `[start, end)` as an owned String, clamped
    /// and snapped to char boundaries. Unknown id -> empty. O(log N + range
    /// length) — used by the virtualized renderer to fetch only the visible
    /// sub-range of a line, never the whole (possibly multi-MB) line.
    pub fn utf16_slice(&self, id: BufferId, utf16_start: u64, utf16_end: u64) -> String {
        let Some(entry) = self.buffers.get(&id) else {
            return String::new();
        };
        let rope = &entry.base_rope;
        let start = utf16::utf16_to_byte(rope, utf16_start);
        let end = utf16::utf16_to_byte(rope, utf16_end).max(start);
        let (cs, ce) = (rope.byte_to_char(start), rope.byte_to_char(end));
        rope.slice(cs..ce).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_close_and_ids() {
        let mut m = BufferManager::default();
        let a = m.open("hello");
        let b = m.open("");
        assert_ne!(a, b);
        assert_ne!(a, INVALID_ID);
        assert_eq!(m.stats(a).unwrap().bytes, 5);
        m.close(a);
        assert!(m.stats(a).is_none());
        assert!(m.apply_edit(a, 0, 0, "x").is_none());
        assert!(!m.is_dirty(a));
    }

    #[test]
    fn insert_rope_opens_clean_and_independent() {
        let mut m = BufferManager::default();
        let id = m.insert_rope(Rope::from_str("hello 🎌"), 8);
        assert_ne!(id, INVALID_ID);
        assert_eq!(m.text(id).unwrap(), "hello 🎌");
        assert_eq!(m.stats(id).unwrap().bytes, "hello 🎌".len());
        assert!(!m.is_dirty(id));
        // The inserted rope is owned by the manager, not shared: editing the
        // buffer must not touch the caller's string, and a second insert
        // must get a fresh id. ("hello 🎌" is 7 chars — the emoji counts one.)
        let stats = m.apply_edit(id, 0, 5, "HELLO").unwrap();
        assert_eq!(stats.chars, 7);
        assert_ne!(m.insert_rope(Rope::from_str(""), 0), id);
    }

    #[test]
    fn grapheme_boundaries_in_utf16() {
        let mut m = BufferManager::default();
        // a (1) 🇮🇩 (4 UTF-16 units) e+◌́ (2) b
        let id = m.open("a🇮🇩e\u{301}b");
        assert_eq!(m.grapheme_boundary(id, 0, true), 1);
        assert_eq!(m.grapheme_boundary(id, 1, true), 5);
        assert_eq!(m.grapheme_boundary(id, 5, true), 7);
        assert_eq!(m.grapheme_boundary(id, 8, true), 8);
        assert_eq!(m.grapheme_boundary(id, 7, false), 5);
        assert_eq!(m.grapheme_boundary(id, 5, false), 1);
        // Mid-surrogate input snaps to the containing char first.
        assert_eq!(m.grapheme_boundary(id, 2, true), 5);
        assert_eq!(m.grapheme_boundary(INVALID_ID, 3, true), 0);
    }

    #[test]
    fn line_to_utf16_slice_and_max_line() {
        let mut m = BufferManager::default();
        // "ab\n🎌x\nlast": line 0 "ab\n" (3 u16), line 1 "🎌x\n" (4 u16:
        // emoji=2, x=1, \n=1), line 2 "last" (4 u16).
        let id = m.open("ab\n🎌x\nlast");
        assert_eq!(m.line_to_utf16(id, 0), 0);
        assert_eq!(m.line_to_utf16(id, 1), 3);
        assert_eq!(m.line_to_utf16(id, 2), 7);
        assert_eq!(m.line_to_utf16(id, 99), 7); // clamped to last line start
        assert_eq!(m.utf16_slice(id, 3, 5), "🎌"); // the emoji alone
        assert_eq!(m.utf16_slice(id, 0, 2), "ab");
        assert_eq!(m.utf16_slice(id, 99, 200), ""); // clamped to nothing
        assert_eq!(m.max_line_utf16(id), 4);
    }

    #[test]
    fn opens_clean_and_edits_mark_dirty() {
        let mut m = BufferManager::default();
        let id = m.open("ab");
        assert!(!m.is_dirty(id));
        let stats = m.apply_edit(id, 1, 1, "X").unwrap(); // insert
        assert_eq!(stats.bytes, 3);
        assert!(m.is_dirty(id));
        m.mark_saved(id);
        assert!(!m.is_dirty(id));
        let stats = m.apply_edit(id, 0, 3, "").unwrap(); // delete all
        assert_eq!(stats.bytes, 0);
        assert!(m.is_dirty(id));
    }

    #[test]
    fn noop_edit_keeps_dirty_state() {
        let mut m = BufferManager::default();
        let id = m.open("ab");
        m.apply_edit(id, 1, 1, ""); // empty replacement, empty range
        assert!(!m.is_dirty(id));
    }

    #[test]
    fn dirty_session_timestamps() {
        let mut m = BufferManager::default();
        let id = m.open("ab");
        assert!(m.entry(id).first_dirty_at.is_none());
        m.apply_edit(id, 0, 0, "x");
        let first = m.entry(id).first_dirty_at.unwrap();
        assert!(m.entry(id).last_edit_at.unwrap() >= first);
        m.mark_saved(id);
        assert!(m.entry(id).first_dirty_at.is_none());
        // last_edit_at survives a save (the debounce needs it).
        assert!(m.entry(id).last_edit_at.is_some());
    }

    #[test]
    fn emoji_edit_by_bytes() {
        let mut m = BufferManager::default();
        let id = m.open("a🎌b");
        // Delete the emoji: its UTF-8 bytes are [1, 5).
        let stats = m.apply_edit(id, 1, 5, "").unwrap();
        assert_eq!(m.text(id).unwrap(), "ab");
        assert_eq!(stats.chars, 2);
    }

    #[test]
    fn mid_char_byte_offset_snaps_to_char_start() {
        let mut m = BufferManager::default();
        let id = m.open("a🎌b");
        // 2 is inside the emoji's bytes: the edit must snap to its start (1).
        let stats = m.apply_edit(id, 2, 2, "Z").unwrap();
        assert_eq!(m.text(id).unwrap(), "aZ🎌b");
        assert_eq!(stats.chars, 4);
    }

    #[test]
    fn out_of_range_offsets_clamp() {
        let mut m = BufferManager::default();
        let id = m.open("ab");
        m.apply_edit(id, 100, 200, "Z"); // both clamped to end
        assert_eq!(m.text(id).unwrap(), "abZ");
    }

    #[test]
    fn utf16_round_trip_through_manager() {
        let mut m = BufferManager::default();
        let id = m.open("héllo 🎌 world\n日本語");
        let bytes = m.stats(id).unwrap().bytes;
        let u16 = m.byte_to_utf16(id, bytes as u64);
        assert_eq!(m.utf16_to_byte(id, u16), bytes as u64);
    }

    #[test]
    fn buffer_staleness_lifecycle() {
        let temp_dir = std::env::temp_dir().join(format!("korupsi_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let file_path = temp_dir.join("test_file.txt");
        std::fs::write(&file_path, "initial content").unwrap();

        let mut m = BufferManager::default();
        let id = m.open("initial content");
        let path_str = file_path.to_str().unwrap().to_string();
        m.set_path(id, Some(path_str));

        // Initially fresh
        assert_eq!(m.check_staleness(id), BufferStaleness::Fresh);

        // Sleep briefly to ensure filesystem mtime advances, then modify externally
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file_path, "external update").unwrap();

        // Detected as modified externally
        assert_eq!(m.check_staleness(id), BufferStaleness::ModifiedExternally);

        // Acknowledge modification (keep mine / overwrite)
        m.update_last_known_mtime(id);
        assert_eq!(m.check_staleness(id), BufferStaleness::Fresh);

        // Reload with new rope
        let new_rope = Rope::from_str("reloaded text");
        let mtime = std::fs::metadata(&file_path).ok().and_then(|meta| meta.modified().ok());
        m.reload_with_rope(id, new_rope, 13, mtime).unwrap();
        assert_eq!(m.text(id).unwrap(), "reloaded text");
        assert_eq!(m.check_staleness(id), BufferStaleness::Fresh);

        // Delete file externally
        std::fs::remove_file(&file_path).unwrap();
        assert_eq!(m.check_staleness(id), BufferStaleness::DeletedExternally);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    impl BufferManager {
        fn entry(&mut self, id: BufferId) -> &mut BufferEntry {
            self.buffers.get_mut(&id).expect("entry exists")
        }
    }
}
