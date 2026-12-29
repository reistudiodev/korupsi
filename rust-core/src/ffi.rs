//! All C ABI exports. Every function is panic-free (unknown id -> zeroed /
//! None result, never unwinds) and callable from any thread.
//!
//! # Safety
//!
//! The functions that take raw pointers are `unsafe`. The caller promises:
//! - each `(ptr, len)` pair is `len` readable bytes, or `ptr` is NULL and
//!   `len` is 0;
//! - each `out_len` is NULL or a writable `u64`;
//! - memory handed out here is freed once, with its `*_free` function;
//! - a callback's `ctx` stays valid, and usable from any thread, until the
//!   callback's last call.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};

use ropey::Rope;

use crate::buffer::{build_rope_from_bytes, BufferStaleness, BufferStats};
use crate::manager::{self, BufferId};
use crate::search::{self, FindOptions, Hit, WorkspaceQuery};
use crate::undo::Selection;

/// Reads `len` bytes from `ptr`, tolerating NULL when `len == 0`.
pub(crate) unsafe fn read_bytes<'a>(ptr: *const u8, len: u64) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        return &[];
    }
    // SAFETY: non-NULL and `len` readable bytes, the caller's promise (module docs: Safety).
    unsafe { std::slice::from_raw_parts(ptr, len as usize) }
}

/// Opens a buffer with the given initial UTF-8 bytes. Returns a fresh id
/// (never 0). NULL + len 0 means empty text. Opens clean.
///
/// The rope is built BEFORE the global lock is taken: `Rope::from_str` is
/// the expensive part (tens of ms for multi-MB documents) and this call
/// may arrive on a background thread (async open). Holding the lock through
/// the build would stall every keystroke on the main thread; the insert
/// itself is just an id bump and a HashMap insert.
#[no_mangle]
pub unsafe extern "C" fn buffer_open(initial_text: *const u8, initial_len: u64) -> BufferId {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let raw = unsafe { read_bytes(initial_text, initial_len) };
    let (rope, max_line) = build_rope_from_bytes(raw).unwrap_or_else(|| (Rope::new(), 0));
    manager::lock_global().insert_rope(rope, max_line)
}

/// No-op on unknown id. Save-before-close policy is the caller's job.
#[no_mangle]
pub extern "C" fn buffer_close(id: BufferId) {
    manager::lock_global().close(id);
    crate::syntax::set_buffer_language(id, None);
}

/// Replaces byte range `[byte_start, byte_end)` with `replacement` (UTF-8
/// bytes), clamps both ends to char boundaries, sets dirty + timestamps, and
/// returns fresh stats — the only stats path needed on the keystroke hot
/// path. Unknown id -> zeroed stats.
#[no_mangle]
pub unsafe extern "C" fn buffer_apply_edit(
    id: BufferId,
    byte_start: u64,
    byte_end: u64,
    replacement: *const u8,
    replacement_len: u64,
) -> BufferStats {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let text = std::str::from_utf8(unsafe { read_bytes(replacement, replacement_len) }).unwrap_or("");
    manager::lock_global()
        .apply_edit(id, byte_start as usize, byte_end as usize, text)
        .unwrap_or_default()
}

/// `buffer_apply_edit`, recorded in the buffer's undo history (typing
/// coalesces into one step). `before`/`after` are the editor's UTF-16
/// selections around the edit; undo and redo hand them back.
#[no_mangle]
pub unsafe extern "C" fn buffer_edit_recorded(
    id: BufferId,
    byte_start: u64,
    byte_end: u64,
    replacement: *const u8,
    replacement_len: u64,
    before: Selection,
    after: Selection,
) -> BufferStats {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let text = std::str::from_utf8(unsafe { read_bytes(replacement, replacement_len) }).unwrap_or("");
    catch_unwind(AssertUnwindSafe(|| {
        manager::lock_global().edit_recorded(id, byte_start as usize, byte_end as usize, text, before, after)
    }))
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Result of `buffer_undo` / `buffer_redo`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UndoResult {
    /// Nothing to undo/redo (or unknown id) when false.
    pub ok: bool,
    pub stats: BufferStats,
    /// Selection to restore (UTF-16).
    pub selection: Selection,
    /// When true, the step was one text change: `span_start` (UTF-16) now
    /// holds `span_new_len` code units where `span_old_len` were. When
    /// false the editor reloads the whole text.
    pub has_span: bool,
    pub span_start: u64,
    pub span_old_len: u64,
    pub span_new_len: u64,
    /// The buffer is back at its saved text.
    pub clean: bool,
}

#[no_mangle]
pub extern "C" fn buffer_undo(id: BufferId) -> UndoResult {
    catch_unwind(|| manager::lock_global().undo(id, false)).ok().flatten().unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn buffer_redo(id: BufferId) -> UndoResult {
    catch_unwind(|| manager::lock_global().undo(id, true)).ok().flatten().unwrap_or_default()
}

#[no_mangle]
pub extern "C" fn buffer_can_undo(id: BufferId) -> bool {
    manager::lock_global().with_history(id, |h| h.can_undo()).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn buffer_can_redo(id: BufferId) -> bool {
    manager::lock_global().with_history(id, |h| h.can_redo()).unwrap_or(false)
}

/// Ends the typing run (the caret moved): the next edit is a new step.
#[no_mangle]
pub extern "C" fn buffer_undo_seal(id: BufferId) {
    manager::lock_global().with_history(id, |h| h.seal());
}

/// Edits until the matching `buffer_undo_end_group` undo as one step. Nests.
#[no_mangle]
pub extern "C" fn buffer_undo_begin_group(id: BufferId) {
    manager::lock_global().with_history(id, |h| h.begin_group());
}

#[no_mangle]
pub extern "C" fn buffer_undo_end_group(id: BufferId) {
    manager::lock_global().with_history(id, |h| h.end_group());
}

/// Drops the undo history; the text counts as saved only if it was clean.
#[no_mangle]
pub extern "C" fn buffer_undo_clear(id: BufferId) {
    manager::lock_global().clear_history(id);
}

/// Bytes the buffer's undo history holds (approximate). Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_undo_bytes(id: BufferId) -> u64 {
    manager::lock_global().with_history(id, |h| h.bytes() as u64).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn buffer_stats(id: BufferId) -> BufferStats {
    manager::lock_global().stats(id).unwrap_or_default()
}

/// Full text as UTF-8 bytes (NOT NUL-terminated; interior NULs are fine),
/// allocated with malloc so the caller can free it via `rust_bytes_free`
/// without knowing the length. NULL + *out_len = 0 on unknown id.
#[no_mangle]
pub unsafe extern "C" fn buffer_get_text(id: BufferId, out_len: *mut u64) -> *mut u8 {
    let text = manager::lock_global().text(id);
    match text {
        Some(s) => {
            let bytes = s.into_bytes();
            let len = bytes.len();
            // SAFETY: a fresh allocation of at least `len` bytes; `out_len` is NULL-checked.
            unsafe {
                let ptr = libc::malloc(len.max(1)) as *mut u8;
                if !ptr.is_null() && len > 0 {
                    ptr.copy_from_nonoverlapping(bytes.as_ptr(), len);
                }
                if !out_len.is_null() {
                    *out_len = len as u64;
                }
                ptr
            }
        }
        None => {
            if !out_len.is_null() {
                // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
                unsafe { *out_len = 0 };
            }
            std::ptr::null_mut()
        }
    }
}

/// Frees a pointer returned by `buffer_get_text`.
#[no_mangle]
pub unsafe extern "C" fn rust_bytes_free(ptr: *mut u8) {
    if !ptr.is_null() {
        // SAFETY: the pointer came from this module's malloc and is freed once (module docs: Safety).
        unsafe { libc::free(ptr as *mut libc::c_void) };
    }
}

/// UTF-16 code-unit offset -> UTF-8 byte offset, clamped. Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_utf16_to_byte(id: BufferId, utf16_offset: u64) -> u64 {
    manager::lock_global().utf16_to_byte(id, utf16_offset)
}

/// UTF-8 byte offset -> UTF-16 code-unit offset, clamped. Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_byte_to_utf16(id: BufferId, byte_offset: u64) -> u64 {
    manager::lock_global().byte_to_utf16(id, byte_offset)
}

/// UTF-16 code-unit offset -> 0-based line index, clamped. One-past-the-end
/// maps to the last line (the trailing empty line when text ends in `\n`),
/// so `+1` gives the 1-based line number for any fragment start. Unknown id
/// -> 0. O(log N) — the line-number ruler's per-fragment lookup.
#[no_mangle]
pub extern "C" fn buffer_utf16_to_line(id: BufferId, utf16_offset: u64) -> u64 {
    manager::lock_global().utf16_to_line(id, utf16_offset)
}

/// 0-based line index -> UTF-16 code-unit offset of that line's start,
/// clamped to the last line. Unknown id -> 0. O(log N) — the virtualized
/// renderer's line-boundary query.
#[no_mangle]
pub extern "C" fn buffer_line_to_utf16(id: BufferId, line: u64) -> u64 {
    manager::lock_global().line_to_utf16(id, line)
}

/// UTF-16 code-unit offset -> char index, clamped. Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_utf16_to_char(id: BufferId, utf16_offset: u64) -> u64 {
    manager::lock_global().utf16_to_char(id, utf16_offset)
}

/// The next grapheme cluster boundary after a UTF-16 offset (end of text
/// if none). The caret moves and deletes by cluster, so it never splits 🇮🇩,
/// a ZWJ emoji, a combining accent or CRLF. Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_next_grapheme_boundary(id: BufferId, utf16_offset: u64) -> u64 {
    catch_unwind(|| manager::lock_global().grapheme_boundary(id, utf16_offset, true)).unwrap_or(utf16_offset)
}

/// The previous grapheme cluster boundary before a UTF-16 offset (0 if
/// none). Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_prev_grapheme_boundary(id: BufferId, utf16_offset: u64) -> u64 {
    catch_unwind(|| manager::lock_global().grapheme_boundary(id, utf16_offset, false)).unwrap_or(utf16_offset)
}

/// Char index -> UTF-16 code-unit offset, clamped. Unknown id -> 0.
#[no_mangle]
pub extern "C" fn buffer_char_to_utf16(id: BufferId, char_offset: u64) -> u64 {
    manager::lock_global().char_to_utf16(id, char_offset)
}

/// Longest line length (UTF-16 code units), stored at open. Unknown id -> 0.
/// Drives the horizontal scroll extent without laying out any line.
#[no_mangle]
pub extern "C" fn buffer_max_line_utf16(id: BufferId) -> u64 {
    manager::lock_global().max_line_utf16(id)
}

/// Text of the UTF-16 range `[start, end)` as UTF-8 bytes (malloc'd; free
/// via `rust_bytes_free`), clamped and snapped to char boundaries. Unknown
/// id -> NULL + *out_len = 0. Lets the renderer fetch only the visible
/// sub-range of a line, so a multi-MB line is never pulled whole.
#[no_mangle]
pub unsafe extern "C" fn buffer_utf16_slice(
    id: BufferId,
    utf16_start: u64,
    utf16_end: u64,
    out_len: *mut u64,
) -> *mut u8 {
    let text = manager::lock_global().utf16_slice(id, utf16_start, utf16_end);
    let bytes = text.into_bytes();
    let len = bytes.len();
    // SAFETY: a fresh allocation of at least `len` bytes; `out_len` is NULL-checked.
    unsafe {
        let ptr = libc::malloc(len.max(1)) as *mut u8;
        if !ptr.is_null() && len > 0 {
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), len);
        }
        if !out_len.is_null() {
            *out_len = len as u64;
        }
        ptr
    }
}

#[no_mangle]
pub extern "C" fn buffer_is_dirty(id: BufferId) -> bool {
    manager::lock_global().is_dirty(id)
}

#[no_mangle]
pub extern "C" fn buffer_mark_saved(id: BufferId) {
    manager::lock_global().mark_saved(id);
}

// ── Search ──────────────────────────────────────────────────────────────────

/// Copies `bytes` into a malloc'd block (free with `rust_bytes_free`).
/// Returns NULL for an empty slice.
pub(crate) fn malloc_copy(bytes: &[u8]) -> *mut u8 {
    if bytes.is_empty() {
        return std::ptr::null_mut();
    }
    // SAFETY: a fresh allocation of at least `len` bytes; `out_len` is NULL-checked.
    unsafe {
        let ptr = libc::malloc(bytes.len()) as *mut u8;
        if !ptr.is_null() {
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        }
        ptr
    }
}

pub(crate) unsafe fn read_str<'a>(ptr: *const u8, len: u64) -> &'a str {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    std::str::from_utf8(unsafe { read_bytes(ptr, len) }).unwrap_or("")
}

/// Records which file a buffer edits; NULL/0 clears it (untitled). Lets
/// workspace search read the buffer, with its unsaved edits, instead of the
/// file on disk.
#[no_mangle]
pub unsafe extern "C" fn buffer_set_path(id: BufferId, path: *const u8, path_len: u64) {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let path = unsafe { read_str(path, path_len) };
    let path = (!path.is_empty()).then(|| path.to_owned());
    manager::lock_global().set_path(id, path);
}

/// Staleness status of an open buffer against its underlying disk file.
#[no_mangle]
pub extern "C" fn buffer_check_staleness(id: BufferId) -> BufferStaleness {
    manager::lock_global().check_staleness(id)
}

/// Acknowledges an external modification, updating the buffer's last known mtime
/// so saving will overwrite disk without prompting again.
#[no_mangle]
pub extern "C" fn buffer_update_last_known_mtime(id: BufferId) {
    manager::lock_global().update_last_known_mtime(id);
}

/// Reloads the file content from disk into the buffer in-place, resetting dirty
/// status and updating last known mtime. File reading and rope construction
/// occur outside the lock.
#[no_mangle]
pub extern "C" fn buffer_reload_from_disk(id: BufferId) -> bool {
    manager::reload_from_disk(id)
}

/// Matches of a find-in-buffer. `ranges` holds `count` pairs of
/// `[utf16_start, utf16_len]`, sorted. On a bad pattern `count` is 0 and
/// `error` holds a one-line message. Free with `find_result_free`.
#[repr(C)]
pub struct FindResult {
    pub ranges: *mut u64,
    pub count: u64,
    /// More matches exist past `max_matches`.
    pub truncated: bool,
    pub error: *mut u8,
    pub error_len: u64,
}

/// Finds `pattern` in a buffer, at most `max_matches`. The rope is
/// snapshotted under the lock and scanned after releasing it, so a long
/// search never stalls edits. Callable from any thread.
#[no_mangle]
pub unsafe extern "C" fn buffer_find(
    id: BufferId,
    pattern: *const u8,
    pattern_len: u64,
    options: FindOptions,
    max_matches: u64,
) -> FindResult {
    let empty = FindResult {
        ranges: std::ptr::null_mut(),
        count: 0,
        truncated: false,
        error: std::ptr::null_mut(),
        error_len: 0,
    };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let pattern = unsafe { read_str(pattern, pattern_len) };
    if pattern.is_empty() {
        return empty;
    }
    let Some(rope) = manager::lock_global().rope_snapshot(id) else {
        return empty;
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let re = search::build_regex(pattern, options)?;
        Ok::<_, String>(search::find_ranges_in_rope(&rope, pattern, &re, max_matches as usize))
    }));
    match outcome {
        Ok(Ok((ranges, truncated))) => {
            let flat: Vec<u64> = ranges.into_iter().flatten().collect();
            // SAFETY: the `u64`s viewed as their bytes: same live allocation, 8 bytes each, and `u8` needs no alignment.
            let bytes = unsafe {
                std::slice::from_raw_parts(flat.as_ptr() as *const u8, flat.len() * 8)
            };
            FindResult {
                ranges: malloc_copy(bytes) as *mut u64,
                count: (flat.len() / 2) as u64,
                truncated,
                ..empty
            }
        }
        Ok(Err(message)) => FindResult {
            error: malloc_copy(message.as_bytes()),
            error_len: message.len() as u64,
            ..empty
        },
        Err(_) => empty,
    }
}

#[no_mangle]
pub unsafe extern "C" fn find_result_free(result: FindResult) {
    // SAFETY: both came from this module's malloc; the caller frees a result once.
    unsafe {
        rust_bytes_free(result.ranges as *mut u8);
        rust_bytes_free(result.error);
    }
}

/// Outcome of `buffer_replace_all` or `workspace_replace`.
/// Free with `replace_result_free`.
#[repr(C)]
pub struct ReplaceResult {
    pub files_modified: u64,
    pub total_replacements: u64,
    /// Open `BufferId`s edited in-place (so the UI can refresh their layout).
    pub modified_buffers: *mut u64,
    pub modified_buffer_count: u64,
    pub error: *mut u8,
    pub error_len: u64,
}

#[no_mangle]
pub unsafe extern "C" fn replace_result_free(result: ReplaceResult) {
    // SAFETY: both came from this module's malloc; the caller frees a result once.
    unsafe {
        rust_bytes_free(result.modified_buffers as *mut u8);
        rust_bytes_free(result.error);
    }
}

/// Computes the replacement string for a single matched range `[utf16_start,
/// utf16_start + utf16_len)` in buffer `id`, expanding regex captures (`$1`)
/// and Preserve Case. Free the returned pointer with `rust_bytes_free`.
#[no_mangle]
pub unsafe extern "C" fn buffer_compute_replacement(
    id: BufferId,
    utf16_start: u64,
    utf16_len: u64,
    pattern: *const u8,
    pattern_len: u64,
    replacement: *const u8,
    replacement_len: u64,
    options: FindOptions,
    preserve_case: bool,
    out_len: *mut u64,
) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (pattern, replacement) = unsafe {
        (read_str(pattern, pattern_len), read_str(replacement, replacement_len))
    };
    let text = catch_unwind(AssertUnwindSafe(|| {
        search::compute_replacement_for_range(
            id,
            utf16_start,
            utf16_len,
            pattern,
            replacement,
            options,
            preserve_case,
        )
    }))
    .ok()
    .and_then(Result::ok)
    .unwrap_or_else(|| replacement.to_owned());
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = text.len() as u64 };
    }
    malloc_copy(text.as_bytes())
}

/// Replaces every match of `pattern` in buffer `id` inside a single undo group.
#[no_mangle]
pub unsafe extern "C" fn buffer_replace_all(
    id: BufferId,
    pattern: *const u8,
    pattern_len: u64,
    replacement: *const u8,
    replacement_len: u64,
    options: FindOptions,
    preserve_case: bool,
) -> ReplaceResult {
    let empty = ReplaceResult {
        files_modified: 0,
        total_replacements: 0,
        modified_buffers: std::ptr::null_mut(),
        modified_buffer_count: 0,
        error: std::ptr::null_mut(),
        error_len: 0,
    };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (pattern, replacement) = unsafe {
        (read_str(pattern, pattern_len), read_str(replacement, replacement_len))
    };
    match catch_unwind(AssertUnwindSafe(|| {
        search::replace_all_in_buffer(id, pattern, replacement, options, preserve_case)
    })) {
        Ok(Ok(count)) => {
            let bufs = if count > 0 { vec![id] } else { vec![] };
            // SAFETY: the `u64`s viewed as their bytes: same live allocation, 8 bytes each, and `u8` needs no alignment.
            let bytes = unsafe {
                std::slice::from_raw_parts(bufs.as_ptr() as *const u8, bufs.len() * 8)
            };
            ReplaceResult {
                files_modified: if count > 0 { 1 } else { 0 },
                total_replacements: count,
                modified_buffers: malloc_copy(bytes) as *mut u64,
                modified_buffer_count: bufs.len() as u64,
                ..empty
            }
        }
        Ok(Err(msg)) => ReplaceResult {
            error: malloc_copy(msg.as_bytes()),
            error_len: msg.len() as u64,
            ..empty
        },
        Err(_) => empty,
    }
}

/// Replaces every match across the workspace (open buffers in-place with
/// grouped undo; closed files atomically on disk). `excluded_paths` is a
/// newline-separated list of absolute file paths to skip.
#[no_mangle]
pub unsafe extern "C" fn workspace_replace(
    root: *const u8,
    root_len: u64,
    pattern: *const u8,
    pattern_len: u64,
    replacement: *const u8,
    replacement_len: u64,
    options: FindOptions,
    preserve_case: bool,
    include: *const u8,
    include_len: u64,
    exclude: *const u8,
    exclude_len: u64,
    excluded_paths: *const u8,
    excluded_paths_len: u64,
) -> ReplaceResult {
    let empty = ReplaceResult {
        files_modified: 0,
        total_replacements: 0,
        modified_buffers: std::ptr::null_mut(),
        modified_buffer_count: 0,
        error: std::ptr::null_mut(),
        error_len: 0,
    };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (root, pattern, replacement, include, exclude, excluded_raw) = unsafe {
        (
            read_str(root, root_len),
            read_str(pattern, pattern_len),
            read_str(replacement, replacement_len),
            read_str(include, include_len),
            read_str(exclude, exclude_len),
            read_str(excluded_paths, excluded_paths_len),
        )
    };
    let excluded_set: HashSet<PathBuf> = excluded_raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    let query = WorkspaceQuery {
        root: Path::new(root),
        pattern,
        options,
        include,
        exclude,
        max_results: usize::MAX,
    };
    match catch_unwind(AssertUnwindSafe(|| {
        search::replace_in_workspace(&query, replacement, preserve_case, &excluded_set)
    })) {
        Ok(Ok(summary)) => {
            let bufs = summary.modified_open_buffers;
            // SAFETY: the `u64`s viewed as their bytes: same live allocation, 8 bytes each, and `u8` needs no alignment.
            let bytes = unsafe {
                std::slice::from_raw_parts(bufs.as_ptr() as *const u8, bufs.len() * 8)
            };
            ReplaceResult {
                files_modified: summary.files_modified,
                total_replacements: summary.total_replacements,
                modified_buffers: malloc_copy(bytes) as *mut u64,
                modified_buffer_count: bufs.len() as u64,
                ..empty
            }
        }
        Ok(Err(msg)) => ReplaceResult {
            error: malloc_copy(msg.as_bytes()),
            error_len: msg.len() as u64,
            ..empty
        },
        Err(_) => {
            let msg = "workspace replace failed";
            ReplaceResult {
                error: malloc_copy(msg.as_bytes()),
                error_len: msg.len() as u64,
                ..empty
            }
        }
    }
}

/// One match, as handed to the search callback. The preview pointer is
/// valid only during the callback.
#[repr(C)]
pub struct SearchHit {
    pub offset_utf16: u64,
    pub length_utf16: u64,
    /// 0-based.
    pub line: u64,
    pub preview: *const u8,
    pub preview_len: u64,
    /// The match's position inside the preview, in UTF-16 units.
    pub preview_match_start: u64,
    pub preview_match_len: u64,
}

/// All matches in one file. Pointers are valid only during the callback.
#[repr(C)]
pub struct SearchFileResult {
    pub path: *const u8,
    pub path_len: u64,
    pub hits: *const SearchHit,
    pub hit_count: u64,
}

/// Called once per file with matches, from a search worker thread (never
/// two at once). Copy what you need before returning.
pub type SearchFileCallback =
    Option<unsafe extern "C" fn(ctx: *mut c_void, file: *const SearchFileResult)>;

#[repr(C)]
pub struct SearchSummary {
    pub files_searched: u64,
    pub files_matched: u64,
    pub total_matches: u64,
    /// The result cap was hit; more matches exist.
    pub truncated: bool,
    pub cancelled: bool,
    /// A bad pattern or glob: a one-line message (free with
    /// `rust_bytes_free`); NULL otherwise.
    pub error: *mut u8,
    pub error_len: u64,
}

/// A cancellation token for `workspace_search`. Free it when the search
/// has returned.
#[no_mangle]
pub extern "C" fn search_token_new() -> u64 {
    search::token_new()
}

/// Asks the search using `token` to stop; it returns soon after.
#[no_mangle]
pub extern "C" fn search_token_cancel(token: u64) {
    search::token_cancel(token);
}

#[no_mangle]
pub unsafe extern "C" fn search_token_free(token: u64) {
    search::token_free(token);
}

/// Searches every file under `root` (gitignore-aware; see `search.rs`),
/// reporting each file with matches through `callback`. Blocks until done,
/// cancelled through `token`, or `max_results` matches were found, so call
/// it from a background thread. Open buffers are searched instead of their
/// files on disk.
#[no_mangle]
pub unsafe extern "C" fn workspace_search(
    root: *const u8,
    root_len: u64,
    pattern: *const u8,
    pattern_len: u64,
    options: FindOptions,
    include: *const u8,
    include_len: u64,
    exclude: *const u8,
    exclude_len: u64,
    max_results: u64,
    token: u64,
    callback: SearchFileCallback,
    ctx: *mut c_void,
) -> SearchSummary {
    let mut summary = SearchSummary {
        files_searched: 0,
        files_matched: 0,
        total_matches: 0,
        truncated: false,
        cancelled: false,
        error: std::ptr::null_mut(),
        error_len: 0,
    };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (root, pattern, include, exclude) = unsafe {
        (
            read_str(root, root_len),
            read_str(pattern, pattern_len),
            read_str(include, include_len),
            read_str(exclude, exclude_len),
        )
    };

    // Snapshot open documents, then canonicalize outside the lock (each is
    // a syscall). A buffer whose file is gone keeps its spelled path.
    let documents = manager::lock_global().open_documents();
    let open: HashMap<PathBuf, Rope> = documents
        .into_iter()
        .map(|(path, rope)| (std::fs::canonicalize(&path).unwrap_or_else(|_| path.into()), rope))
        .collect();

    // Raw pointers are not Send; the caller guarantees `ctx` is usable from
    // the search threads (calls are serialized by `search_workspace`).
    struct Ctx(*mut c_void);
    // SAFETY: `ctx` is an opaque pointer the caller allows on any thread (module docs: Safety).
    unsafe impl Send for Ctx {}
    // SAFETY: `ctx` is an opaque pointer the caller allows on any thread (module docs: Safety).
    unsafe impl Sync for Ctx {}
    impl Ctx {
        // A method, so closures capture the wrapper rather than the raw
        // pointer field (edition-2021 closures capture fields precisely).
        fn get(&self) -> *mut c_void {
            self.0
        }
    }
    let ctx = Ctx(ctx);

    let on_file = |path: &Path, hits: &[Hit]| {
        let Some(callback) = callback else { return };
        let path = path.to_string_lossy();
        let ffi_hits: Vec<SearchHit> = hits
            .iter()
            .map(|h| SearchHit {
                offset_utf16: h.offset_utf16,
                length_utf16: h.len_utf16,
                line: h.line,
                preview: h.preview.as_ptr(),
                preview_len: h.preview.len() as u64,
                preview_match_start: h.preview_match_start,
                preview_match_len: h.preview_match_len,
            })
            .collect();
        let file = SearchFileResult {
            path: path.as_ptr(),
            path_len: path.len() as u64,
            hits: ffi_hits.as_ptr(),
            hit_count: ffi_hits.len() as u64,
        };
        // SAFETY: the caller keeps `ctx` valid until the callback's last call (module docs: Safety).
        unsafe { callback(ctx.get(), &file) };
    };

    let cancel = search::token_flag(token);
    let query = WorkspaceQuery {
        root: Path::new(root),
        pattern,
        options,
        include,
        exclude,
        max_results: max_results as usize,
    };
    match catch_unwind(AssertUnwindSafe(|| search::search_workspace(&query, &open, &cancel, &on_file))) {
        Ok(Ok(s)) => {
            summary.files_searched = s.files_searched;
            summary.files_matched = s.files_matched;
            summary.total_matches = s.total_matches;
            summary.truncated = s.truncated;
            summary.cancelled = s.cancelled;
        }
        Ok(Err(message)) => {
            summary.error = malloc_copy(message.as_bytes());
            summary.error_len = message.len() as u64;
        }
        Err(_) => {
            let message = "search failed";
            summary.error = malloc_copy(message.as_bytes());
            summary.error_len = message.len() as u64;
        }
    }
    summary
}

// ── Saving ──────────────────────────────────────────────────────────────────

/// Outcome of a save. `still_dirty`: the write failed, or edits arrived
/// while it ran. `error` is a one-line message (free with `rust_bytes_free`),
/// NULL on success.
#[repr(C)]
pub struct SaveResult {
    pub ok: bool,
    pub still_dirty: bool,
    pub error: *mut u8,
    pub error_len: u64,
}

impl SaveResult {
    fn from(result: Result<bool, String>) -> Self {
        match result {
            Ok(still_dirty) => SaveResult { ok: true, still_dirty, error: std::ptr::null_mut(), error_len: 0 },
            Err(message) => SaveResult {
                ok: false,
                still_dirty: true,
                error: malloc_copy(message.as_bytes()),
                error_len: message.len() as u64,
            },
        }
    }
}

/// Called from the save worker thread when a background save finishes.
pub type SaveCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, id: BufferId, result: SaveResult)>;

/// Writes the buffer to `path` (UTF-8) atomically, streamed from the rope,
/// on the calling thread. Marks it saved unless edits arrived meanwhile.
#[no_mangle]
pub unsafe extern "C" fn buffer_save(id: BufferId, path: *const u8, path_len: u64) -> SaveResult {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let path = unsafe { read_str(path, path_len) };
    let result = catch_unwind(|| crate::save::save_now(id, Path::new(path)))
        .unwrap_or_else(|_| Err("save failed".into()));
    SaveResult::from(result)
}

/// Queues a save on the background save worker and returns at once; the
/// main thread never waits on the disk. `callback(ctx, id, result)` runs on
/// the worker when done. Returns false (and never calls back) when nothing
/// was queued: unknown id, or this exact text is already being saved.
#[no_mangle]
pub unsafe extern "C" fn buffer_save_async(
    id: BufferId,
    path: *const u8,
    path_len: u64,
    callback: SaveCallback,
    ctx: *mut c_void,
) -> bool {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let path = PathBuf::from(unsafe { read_str(path, path_len) });
    // Raw pointers are not Send; the caller guarantees `ctx` stays valid
    // until the callback runs.
    struct Ctx(*mut c_void);
    // SAFETY: `ctx` is an opaque pointer the caller allows on any thread (module docs: Safety).
    unsafe impl Send for Ctx {}
    impl Ctx {
        fn get(&self) -> *mut c_void {
            self.0
        }
    }
    let ctx = Ctx(ctx);
    let done: crate::save::SaveDone = Box::new(move |result, still_dirty| {
        if let Some(cb) = callback {
            // SAFETY: the caller keeps `ctx` valid until the callback's last call (module docs: Safety).
            unsafe { cb(ctx.get(), id, SaveResult::from(result.map(|_| still_dirty))) };
        }
    });
    catch_unwind(AssertUnwindSafe(|| crate::save::save_in_background(id, path, done))).unwrap_or(false)
}

/// The workspace's files for "@" mentions (see `search::list_files`):
/// relative paths joined by "\n" as malloc'd UTF-8 (free with
/// `rust_bytes_free`; NULL when there are none), the length in `*out_len`.
/// Walks the disk: call it off the main thread.
#[no_mangle]
pub unsafe extern "C" fn workspace_files(root: *const u8, root_len: u64, max: u64, out_len: *mut u64) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let root = unsafe { read_str(root, root_len) };
    let joined = catch_unwind(|| search::list_files(Path::new(root), max as usize).join("\n")).unwrap_or_default();
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = joined.len() as u64 };
    }
    malloc_copy(joined.as_bytes())
}

/// `workspace_files`, also listing files `.gitignore` leaves out (a
/// plugin's `respectGitIgnore` off).
#[no_mangle]
pub unsafe extern "C" fn workspace_files_unignored(root: *const u8, root_len: u64, max: u64, out_len: *mut u64) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let root = unsafe { read_str(root, root_len) };
    let joined = catch_unwind(|| search::list_files_with(Path::new(root), max as usize, false).join("\n")).unwrap_or_default();
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = joined.len() as u64 };
    }
    malloc_copy(joined.as_bytes())
}

// ── Plugins ─────────────────────────────────────────────────────────────────

/// Validates a `plugin.json` (UTF-8 bytes). Returns JSON
/// `{"ok":true}` or `{"ok":false,"errors":["…"]}` as malloc'd UTF-8 (free
/// with `rust_bytes_free`), its length in `*out_len`. Never NULL.
#[no_mangle]
pub unsafe extern "C" fn plugin_manifest_validate(json: *const u8, json_len: u64, out_len: *mut u64) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let input = unsafe { read_str(json, json_len) };
    let result = catch_unwind(|| crate::plugin_manifest::validate(input))
        .ok()
        .and_then(|v| serde_json::to_string(&v).ok())
        .unwrap_or_else(|| r#"{"ok":false,"errors":["manifest validation failed"]}"#.to_string());
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = result.len() as u64 };
    }
    malloc_copy(result.as_bytes())
}

// ── Language structure (folding, definitions) ───────────────────────────────

/// Registers a language's rules from its grammar JSON (the file its plugin
/// ships) and its file extensions, comma-separated ("ts,tsx,js"). Returns NULL on success, else a malloc'd message (free with
/// `rust_bytes_free`) whose length is in `*out_len`.
#[no_mangle]
pub unsafe extern "C" fn language_register(
    id: *const u8,
    id_len: u64,
    json: *const u8,
    json_len: u64,
    extensions: *const u8,
    extensions_len: u64,
    out_len: *mut u64,
) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let id = unsafe { read_str(id, id_len) };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let json = unsafe { read_str(json, json_len) };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let extensions: Vec<String> = unsafe { read_str(extensions, extensions_len) }
        .split(',')
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect();
    let result = catch_unwind(|| crate::syntax::register_language(id, json, &extensions))
        .unwrap_or_else(|_| Err("grammar rules failed to load".into()));
    let message = result.err().unwrap_or_default();
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = message.len() as u64 };
    }
    malloc_copy(message.as_bytes())
}

/// Forgets every registered language (before re-registering the set).
#[no_mangle]
pub extern "C" fn language_clear() {
    let _ = catch_unwind(crate::syntax::clear_languages);
}

/// Sets a buffer's language by registered id; NULL/0 = plain text.
#[no_mangle]
pub unsafe extern "C" fn buffer_set_language(id: BufferId, language: *const u8, language_len: u64) {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let language = unsafe { read_str(language, language_len) };
    let language = (!language.is_empty()).then_some(language);
    let _ = catch_unwind(|| crate::syntax::set_buffer_language(id, language));
}

/// Foldable regions: `count` triples `[first line, last hidden line, kind]`
/// (kind 0 block, 1 comment), sorted by first line. Free with
/// `fold_ranges_free`.
#[repr(C)]
pub struct FoldRanges {
    pub values: *mut u32,
    pub count: u64,
}

/// The buffer's foldable regions (empty without a language with folding
/// rules, or above 4 MB). Scans a snapshot: safe off the main thread.
#[no_mangle]
pub extern "C" fn buffer_fold_ranges(id: BufferId) -> FoldRanges {
    let ranges = catch_unwind(|| crate::syntax::buffer_fold_ranges(id)).unwrap_or_default();
    let values: Vec<u32> = ranges
        .iter()
        .flat_map(|r| [r.start_line as u32, r.end_line as u32, r.kind as u32])
        .collect();
    FoldRanges { values: malloc_copy_slice(&values), count: ranges.len() as u64 }
}

#[no_mangle]
pub unsafe extern "C" fn fold_ranges_free(ranges: FoldRanges) {
    // SAFETY: the pointer came from this module's malloc and is freed once (module docs: Safety).
    unsafe { libc::free(ranges.values.cast()) };
}

/// Definitions of the identifier at `offset_utf16` in `buffer`, as a JSON
/// array of `{"path","line","character","length","kind","preview"}`
/// (0-based line, UTF-16 column/length), malloc'd (free with
/// `rust_bytes_free`), length in `*out_len`. `root` (the workspace folder,
/// may be empty) enables the workspace-wide fallback; a search token
/// (`search_token_new`) cancels it. Reads files: call off the main thread.
#[no_mangle]
pub unsafe extern "C" fn definition_find(
    buffer: BufferId,
    offset_utf16: u64,
    root: *const u8,
    root_len: u64,
    token: u64,
    out_len: *mut u64,
) -> *mut u8 {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let root = unsafe { read_str(root, root_len) };
    let root = (!root.is_empty()).then(|| Path::new(root));
    let cancel = search::token_flag(token);
    let json = catch_unwind(AssertUnwindSafe(|| {
        let found = crate::syntax::find_definitions(buffer, offset_utf16 as usize, root, &cancel);
        serde_json::to_string(&found).unwrap_or_else(|_| "[]".into())
    }))
    .unwrap_or_else(|_| "[]".into());
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = json.len() as u64 };
    }
    malloc_copy(json.as_bytes())
}

// ── Terminal ────────────────────────────────────────────────────────────────

use crate::terminal::{self, TerminalCell, TerminalId};

/// Called from the session's PTY thread when there is something new to
/// draw. It fires once, then again only after `terminal_snapshot`.
pub type TerminalCallback = Option<unsafe extern "C" fn(ctx: *mut c_void, id: TerminalId)>;

/// `id` is 0 when the shell couldn't start; `error` (free with
/// `rust_bytes_free`) says why.
#[repr(C)]
pub struct TerminalOpenResult {
    pub id: TerminalId,
    pub error: *mut u8,
    pub error_len: u64,
}

/// Starts a shell on a new PTY. `config` is JSON:
/// `{"cwd": "/path", "env": {"K": "V"}, "shell": ["/bin/zsh", "-l"]}`, every
/// key optional (no `shell` = the user's login shell, as Terminal.app
/// starts it). `callback(ctx, id)` runs on the PTY thread; `ctx` must stay
/// valid until `terminal_close` returns.
#[no_mangle]
pub unsafe extern "C" fn terminal_open(
    config: *const u8,
    config_len: u64,
    cols: u32,
    rows: u32,
    cell_width: u32,
    cell_height: u32,
    callback: TerminalCallback,
    ctx: *mut c_void,
) -> TerminalOpenResult {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let config = unsafe { read_str(config, config_len) };
    struct Ctx(*mut c_void);
    // SAFETY: `ctx` is an opaque pointer the caller allows on any thread (module docs: Safety).
    unsafe impl Send for Ctx {}
    // SAFETY: `ctx` is an opaque pointer the caller allows on any thread (module docs: Safety).
    unsafe impl Sync for Ctx {}
    impl Ctx {
        fn get(&self) -> *mut c_void {
            self.0
        }
    }
    let ctx = Ctx(ctx);

    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut options = terminal_options(config);
        options.size = terminal_size(cols, rows, cell_width, cell_height);
        // The id is only known after `open` returns, but the PTY thread may
        // notify before that; it reads the id from here.
        let id_slot = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let slot = id_slot.clone();
        let notify: terminal::Notify = Box::new(move || {
            let id = slot.load(std::sync::atomic::Ordering::Acquire);
            if let (Some(cb), true) = (callback, id != 0) {
                // SAFETY: the caller keeps `ctx` valid until the callback's last call (module docs: Safety).
                unsafe { cb(ctx.get(), id) };
            }
        });
        let id = terminal::open(options, notify).map_err(|e| e.to_string())?;
        id_slot.store(id, std::sync::atomic::Ordering::Release);
        Ok::<_, String>(id)
    }))
    .unwrap_or_else(|_| Err("terminal failed to start".into()));

    match result {
        Ok(id) => TerminalOpenResult { id, error: std::ptr::null_mut(), error_len: 0 },
        Err(message) => TerminalOpenResult {
            id: 0,
            error: malloc_copy(message.as_bytes()),
            error_len: message.len() as u64,
        },
    }
}

fn terminal_options(config: &str) -> terminal::Options {
    let value: serde_json::Value = serde_json::from_str(config).unwrap_or_default();
    let mut options = terminal::Options::default();
    if let Some(cwd) = value.get("cwd").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        options.cwd = Some(PathBuf::from(cwd));
    }
    if let Some(env) = value.get("env").and_then(|v| v.as_object()) {
        for (key, value) in env {
            if let Some(value) = value.as_str() {
                options.env.insert(key.clone(), value.to_string());
            }
        }
    }
    if let Some(shell) = value.get("shell").and_then(|v| v.as_array()) {
        let mut parts = shell.iter().filter_map(|v| v.as_str().map(str::to_string));
        if let Some(program) = parts.next() {
            options.shell = Some((program, parts.collect()));
        }
    }
    options
}

fn terminal_size(cols: u32, rows: u32, cell_width: u32, cell_height: u32) -> terminal::Size {
    let clamp = |v: u32| v.min(u16::MAX as u32) as u16;
    terminal::Size { cols: clamp(cols), rows: clamp(rows), cell_width: clamp(cell_width), cell_height: clamp(cell_height) }
}

/// Sends bytes (keys, paste) to the program.
#[no_mangle]
pub unsafe extern "C" fn terminal_write(id: TerminalId, bytes: *const u8, len: u64) -> bool {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let bytes = unsafe { read_bytes(bytes, len) };
    catch_unwind(|| terminal::write(id, bytes)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn terminal_resize(id: TerminalId, cols: u32, rows: u32, cell_width: u32, cell_height: u32) -> bool {
    let size = terminal_size(cols, rows, cell_width, cell_height);
    catch_unwind(|| terminal::resize(id, size)).unwrap_or(false)
}

/// The visible grid. `cells` holds `rows * cols` cells row by row;
/// `combining` holds `[cell index, char]` pairs. Free with
/// `terminal_snapshot_free`. All zero for an unknown id.
#[repr(C)]
pub struct TerminalSnapshot {
    pub cols: u32,
    pub rows: u32,
    pub cells: *mut TerminalCell,
    pub combining: *mut u32,
    pub combining_len: u64,
    /// -1 = cursor not visible.
    pub cursor_row: i32,
    pub cursor_col: u32,
    /// 0 block, 1 underline, 2 beam, 3 hollow block, 4 hidden.
    pub cursor_shape: u8,
    pub mode: u32,
    pub display_offset: u32,
    pub history_size: u32,
}

impl TerminalSnapshot {
    fn empty() -> Self {
        TerminalSnapshot {
            cols: 0,
            rows: 0,
            cells: std::ptr::null_mut(),
            combining: std::ptr::null_mut(),
            combining_len: 0,
            cursor_row: -1,
            cursor_col: 0,
            cursor_shape: 4,
            mode: 0,
            display_offset: 0,
            history_size: 0,
        }
    }
}

/// Copies a slice of plain `Copy` values into a malloc'd block.
pub(crate) fn malloc_copy_slice<T: Copy>(items: &[T]) -> *mut T {
    // SAFETY: plain `Copy` values viewed as their bytes: same live allocation, `size_of_val` bytes long.
    let bytes = unsafe { std::slice::from_raw_parts(items.as_ptr().cast::<u8>(), std::mem::size_of_val(items)) };
    malloc_copy(bytes).cast()
}

/// Takes a snapshot of the visible grid and re-arms the redraw callback.
#[no_mangle]
pub extern "C" fn terminal_snapshot(id: TerminalId) -> TerminalSnapshot {
    let Some(snap) = catch_unwind(|| terminal::snapshot(id)).ok().flatten() else {
        return TerminalSnapshot::empty();
    };
    TerminalSnapshot {
        cols: snap.cols,
        rows: snap.rows,
        cells: malloc_copy_slice(&snap.cells),
        combining: malloc_copy_slice(&snap.combining),
        combining_len: snap.combining.len() as u64,
        cursor_row: snap.cursor_row,
        cursor_col: snap.cursor_col,
        cursor_shape: snap.cursor_shape,
        mode: snap.mode,
        display_offset: snap.display_offset,
        history_size: snap.history_size,
    }
}

#[no_mangle]
pub unsafe extern "C" fn terminal_snapshot_free(snapshot: TerminalSnapshot) {
    // SAFETY: the pointer came from this module's malloc and is freed once (module docs: Safety).
    unsafe {
        libc::free(snapshot.cells.cast());
        libc::free(snapshot.combining.cast());
    }
}

/// Scrolls the view through the scrollback (positive = up, into history).
#[no_mangle]
pub extern "C" fn terminal_scroll(id: TerminalId, lines: i32) -> bool {
    catch_unwind(|| terminal::scroll(id, lines)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn terminal_scroll_to_bottom(id: TerminalId) -> bool {
    catch_unwind(|| terminal::scroll_to_bottom(id)).unwrap_or(false)
}

/// Drops the scrollback (the screen itself stays).
#[no_mangle]
pub extern "C" fn terminal_clear_scrollback(id: TerminalId) -> bool {
    catch_unwind(|| terminal::clear_scrollback(id)).unwrap_or(false)
}

/// Starts a selection at a visible cell. `kind`: 0 characters, 1 word,
/// 2 line, 3 block. `right`: the pointer is on the cell's right half.
#[no_mangle]
pub extern "C" fn terminal_select_start(id: TerminalId, kind: u8, row: u32, col: u32, right: bool) -> bool {
    let kind = match kind {
        1 => terminal::SelectKind::Word,
        2 => terminal::SelectKind::Line,
        3 => terminal::SelectKind::Block,
        _ => terminal::SelectKind::Simple,
    };
    catch_unwind(|| terminal::select_start(id, kind, row, col, right)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn terminal_select_update(id: TerminalId, row: u32, col: u32, right: bool) -> bool {
    catch_unwind(|| terminal::select_update(id, row, col, right)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn terminal_select_all(id: TerminalId) -> bool {
    catch_unwind(|| terminal::select_all(id)).unwrap_or(false)
}

#[no_mangle]
pub extern "C" fn terminal_select_clear(id: TerminalId) -> bool {
    catch_unwind(|| terminal::select_clear(id)).unwrap_or(false)
}

/// The selected text as malloc'd UTF-8 (free with `rust_bytes_free`), NULL
/// when nothing is selected.
#[no_mangle]
pub unsafe extern "C" fn terminal_selection_text(id: TerminalId, out_len: *mut u64) -> *mut u8 {
    let text = catch_unwind(|| terminal::selection_text(id)).ok().flatten().unwrap_or_default();
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = text.len() as u64 };
    }
    malloc_copy(text.as_bytes())
}

/// Colors reported to programs that ask for them: `pairs` is `count`
/// pairs of `[slot, 0xRRGGBB]` (slot 0–255 palette, 256 foreground, 257
/// background, 258 cursor).
#[no_mangle]
pub unsafe extern "C" fn terminal_set_palette(id: TerminalId, pairs: *const u32, count: u64) -> bool {
    let values: &[u32] = if pairs.is_null() || count == 0 {
        &[]
    } else {
        // SAFETY: non-NULL, and the caller passes `count` (index, rgb) pairs (module docs: Safety).
        unsafe { std::slice::from_raw_parts(pairs, count as usize * 2) }
    };
    let colors: Vec<(usize, [u8; 3])> = values
        .chunks_exact(2)
        .map(|p| (p[0] as usize, [(p[1] >> 16) as u8, (p[1] >> 8) as u8, p[1] as u8]))
        .collect();
    catch_unwind(|| terminal::set_palette(id, &colors)).unwrap_or(false)
}

/// Title, foreground process, folder and exit state as JSON
/// (`{"title":…,"foreground":…,"cwd":…,"exited":false,"exitCode":null,
/// "bell":false,"clipboard":null}`), malloc'd (free with `rust_bytes_free`).
/// NULL for an unknown id. Reading consumes `bell` and `clipboard`.
#[no_mangle]
pub unsafe extern "C" fn terminal_info(id: TerminalId, out_len: *mut u64) -> *mut u8 {
    let json = catch_unwind(|| terminal::info(id)).ok().flatten().map(|info| {
        serde_json::json!({
            "title": info.title,
            "foreground": info.foreground,
            "cwd": info.cwd,
            "exited": info.exited,
            "exitCode": info.exit_code,
            "bell": info.bell,
            "clipboard": info.clipboard,
        })
        .to_string()
    });
    let json = json.unwrap_or_default();
    if !out_len.is_null() {
        // SAFETY: `out_len` is non-NULL here and writable (module docs: Safety).
        unsafe { *out_len = json.len() as u64 };
    }
    malloc_copy(json.as_bytes())
}

/// Force-quits the foreground job (never the shell at its prompt).
#[no_mangle]
pub extern "C" fn terminal_kill_foreground(id: TerminalId) -> bool {
    catch_unwind(|| terminal::kill_foreground(id)).unwrap_or(false)
}

/// Ends the session (the shell gets SIGHUP). Waits for a callback already
/// running; none runs after this returns, so `ctx` can be freed then.
#[no_mangle]
pub extern "C" fn terminal_close(id: TerminalId) -> bool {
    catch_unwind(|| terminal::close(id)).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::INVALID_ID;

    fn text_of(id: BufferId) -> String {
        manager::lock_global().text(id).unwrap()
    }

    #[test]
    fn recorded_edits_undo_redo_and_clean_through_the_ffi() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            let id = buffer_open(b"ab".as_ptr(), 2);
            let sel = |n| Selection { start: n, end: n };
            for (i, c) in ["x", "y"].iter().enumerate() {
                let at = 2 + i as u64;
                buffer_edit_recorded(id, at, at, c.as_ptr(), 1, sel(at), sel(at + 1));
            }
            assert_eq!(text_of(id), "abxy");
            assert!(buffer_can_undo(id) && buffer_undo_bytes(id) > 0);

            let r = buffer_undo(id);
            assert!(r.ok && r.clean && r.has_span);
            assert_eq!((r.span_start, r.span_old_len, r.span_new_len), (2, 2, 0));
            assert_eq!(r.selection, sel(2));
            assert_eq!(text_of(id), "ab");
            assert!(!buffer_is_dirty(id));
            assert!(!buffer_undo(id).ok, "one step: typing coalesced");

            let r = buffer_redo(id);
            assert!(r.ok && !r.clean && buffer_is_dirty(id));
            assert_eq!(r.selection, sel(4));

            // An unrecorded edit drops the history its offsets no longer fit.
            buffer_apply_edit(id, 0, 0, b"z".as_ptr(), 1);
            assert!(!buffer_can_undo(id) && !buffer_undo(id).ok);
            buffer_close(id);
            assert!(!buffer_undo(id).ok && !buffer_can_redo(id) && buffer_undo_bytes(id) == 0);
        }
    }

    #[test]
    fn round_trip_with_interior_nul() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            let bytes: &[u8] = b"a\0b\xe2\x9c\x93"; // 'a', NUL, 'b', ✓
            let id = buffer_open(bytes.as_ptr(), bytes.len() as u64);
            assert_ne!(id, 0);
            assert_eq!(buffer_stats(id).bytes, 6);

            let mut out_len: u64 = 0;
            let ptr = buffer_get_text(id, &mut out_len);
            assert_eq!(out_len, 6);
            assert!(!ptr.is_null());
            // `buffer_get_text` returned `out_len` bytes at `ptr`.
            let round = std::slice::from_raw_parts(ptr, out_len as usize);
            assert_eq!(round, bytes);
            rust_bytes_free(ptr);

            buffer_close(id);
            assert_eq!(buffer_stats(id), BufferStats::default());
        }
    }

    #[test]
    fn unknown_id_is_safe() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            buffer_close(INVALID_ID);
            assert_eq!(buffer_stats(INVALID_ID), BufferStats::default());
            assert_eq!(
                buffer_apply_edit(INVALID_ID, 0, 0, std::ptr::null(), 0),
                BufferStats::default()
            );
            assert!(!buffer_is_dirty(INVALID_ID));
            buffer_mark_saved(INVALID_ID);
            let mut out_len: u64 = 42;
            assert!(buffer_get_text(INVALID_ID, &mut out_len).is_null());
            assert_eq!(out_len, 0);
            assert_eq!(buffer_utf16_to_line(INVALID_ID, 0), 0);
        }
    }

    #[test]
    fn line_lookup_matches_ropey_semantics() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            let text = b"ab\ncd\n";
            let id = buffer_open(text.as_ptr(), text.len() as u64);
            assert_eq!(buffer_utf16_to_line(id, 0), 0);
            assert_eq!(buffer_utf16_to_line(id, 2), 0); // \n terminates line 0
            assert_eq!(buffer_utf16_to_line(id, 3), 1); // "cd\n"
            assert_eq!(buffer_utf16_to_line(id, 6), 2); // trailing empty line
            buffer_close(id);
        }
    }

    #[test]
    fn empty_text_round_trip() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            let id = buffer_open(std::ptr::null(), 0);
            let mut out_len: u64 = 1;
            let ptr = buffer_get_text(id, &mut out_len);
            assert_eq!(out_len, 0);
            if !ptr.is_null() {
                rust_bytes_free(ptr);
            }
            buffer_close(id);
        }
    }

    #[cfg(unix)]
    unsafe extern "C" fn count_wakeups(ctx: *mut c_void, _id: TerminalId) {
        // SAFETY: the test passes a pointer to an `AtomicUsize` that outlives the terminal.
        let counter = unsafe { &*(ctx as *const std::sync::atomic::AtomicUsize) };
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(unix)]
    fn snapshot_text(id: TerminalId) -> String {
        let snap = terminal_snapshot(id);
        // SAFETY: a non-NULL snapshot holds `cols * rows` cells, and it is freed once.
        unsafe {
            let cells = if snap.cells.is_null() { &[][..] } else { std::slice::from_raw_parts(snap.cells, (snap.cols * snap.rows) as usize) };
            let text: String = cells.iter().map(|c| char::from_u32(c.ch).unwrap_or(' ')).collect();
            terminal_snapshot_free(snap);
            text
        }
    }

    #[test]
    #[cfg(unix)]
    fn terminal_round_trip_through_the_c_api() {
        let counter = Box::new(std::sync::atomic::AtomicUsize::new(0));
        let config = r#"{"shell": ["/bin/sh"], "env": {"PS1": "$ "}}"#;
        // SAFETY: `config` is live for the call, and `counter` outlives the
        // terminal: the callback never runs once `terminal_close` returns.
        let opened = unsafe {
            terminal_open(config.as_ptr(), config.len() as u64, 60, 10, 8, 16, Some(count_wakeups), &*counter as *const _ as *mut c_void)
        };
        assert_ne!(opened.id, 0);
        assert!(opened.error.is_null());
        let id = opened.id;

        let input = b"echo ffi-ok\r";
        // SAFETY: `input` is live for the call.
        assert!(unsafe { terminal_write(id, input.as_ptr(), input.len() as u64) });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while snapshot_text(id).matches("ffi-ok").count() < 2 {
            assert!(std::time::Instant::now() < deadline, "no output: {}", snapshot_text(id));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(counter.load(std::sync::atomic::Ordering::SeqCst) > 0, "callback ran");

        let mut len = 0u64;
        // SAFETY: `terminal_info` returns `len` bytes at `info`, freed once.
        let json: serde_json::Value = unsafe {
            let info = terminal_info(id, &mut len);
            let json = serde_json::from_slice(std::slice::from_raw_parts(info, len as usize)).unwrap();
            rust_bytes_free(info);
            json
        };
        assert_eq!(json["exited"], false);

        assert!(terminal_close(id));
        // The callback never runs once close returns, so the context can go.
        let after = counter.load(std::sync::atomic::Ordering::SeqCst);
        drop(counter);
        assert!(after > 0);
        let snap = terminal_snapshot(id);
        assert!(snap.cells.is_null() && snap.cols == 0);
        // SAFETY: the snapshot is freed once.
        unsafe { terminal_snapshot_free(snap) };
    }

    #[test]
    #[cfg(unix)]
    fn terminal_that_cannot_start_reports_why() {
        let config = r#"{"shell": ["/nonexistent/korupsi-shell"]}"#;
        // SAFETY: `config` is live for the call; a failed open returns
        // `error_len` bytes at `error`, freed once.
        unsafe {
            let opened = terminal_open(config.as_ptr(), config.len() as u64, 80, 24, 8, 16, None, std::ptr::null_mut());
            assert_eq!(opened.id, 0);
            let message = std::slice::from_raw_parts(opened.error, opened.error_len as usize);
            assert!(String::from_utf8_lossy(message).contains("korupsi-shell"));
            rust_bytes_free(opened.error);
        }
    }
}
