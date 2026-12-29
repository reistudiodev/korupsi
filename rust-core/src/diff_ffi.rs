//! C ABI for `diff`: a diff lives here under an id (like buffers), and a
//! view asks for the rows it draws. Panic-free and callable from any
//! thread; opening a diff (the slow part) is meant for a background thread.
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

use std::collections::HashMap;
use std::ops::Range;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use crate::diff::{Cell, Layout, LineDiff, RowKind};
use crate::ffi::{malloc_copy, malloc_copy_slice, read_bytes, read_str};

pub type DiffId = u64;

/// `DiffRowCell::change_id` of a line that isn't a change.
pub const DIFF_NO_CHANGE: u64 = u64::MAX;

fn diffs() -> MutexGuard<'static, HashMap<DiffId, Arc<LineDiff>>> {
    static DIFFS: OnceLock<Mutex<HashMap<DiffId, Arc<LineDiff>>>> = OnceLock::new();
    DIFFS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn get(id: DiffId) -> Option<Arc<LineDiff>> {
    diffs().get(&id).cloned()
}

fn insert(diff: LineDiff) -> DiffId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    diffs().insert(id, Arc::new(diff));
    id
}

/// A file's bytes; a missing or unreadable file (or an empty path) is empty.
fn read_file(path: &str) -> Vec<u8> {
    if path.is_empty() {
        return Vec::new();
    }
    std::fs::read(path).unwrap_or_default()
}

/// Diffs two files (an empty path, or a missing file, is empty: a new or
/// deleted file). Returns the diff's id; 0 if diffing failed.
#[no_mangle]
pub unsafe extern "C" fn diff_open_files(before_path: *const u8, before_len: u64, after_path: *const u8, after_len: u64) -> DiffId {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (before, after) = unsafe { (read_str(before_path, before_len), read_str(after_path, after_len)) };
    catch_unwind(|| insert(LineDiff::new(read_file(before), read_file(after)))).unwrap_or(0)
}

/// Diffs two texts (bytes). Returns the diff's id; 0 if diffing failed.
#[no_mangle]
pub unsafe extern "C" fn diff_open_bytes(before: *const u8, before_len: u64, after: *const u8, after_len: u64) -> DiffId {
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let (before, after) = unsafe { (read_bytes(before, before_len).to_vec(), read_bytes(after, after_len).to_vec()) };
    catch_unwind(AssertUnwindSafe(|| insert(LineDiff::new(before, after)))).unwrap_or(0)
}

/// Frees a diff. Unknown id: no-op.
#[no_mangle]
pub extern "C" fn diff_close(id: DiffId) {
    diffs().remove(&id);
}

#[repr(C)]
#[derive(Default)]
pub struct DiffInfo {
    pub added: u64,
    pub removed: u64,
    pub hunks: u64,
    pub unified_rows: u64,
    pub split_rows: u64,
    pub before_lines: u64,
    pub after_lines: u64,
    /// Bytes in the longest line, for the view's width.
    pub longest_line: u64,
    /// A NUL in the first 8000 bytes: no line diff (`hunks` is 0).
    pub binary: bool,
}

/// What a diff holds. Unknown id: zeroed.
#[no_mangle]
pub extern "C" fn diff_info(id: DiffId) -> DiffInfo {
    let Some(d) = get(id) else { return DiffInfo::default() };
    DiffInfo {
        added: d.added,
        removed: d.removed,
        hunks: d.hunks.len() as u64,
        unified_rows: d.row_count(Layout::Unified),
        split_rows: d.row_count(Layout::Split),
        before_lines: d.before.len() as u64,
        after_lines: d.after.len() as u64,
        longest_line: d.longest_line() as u64,
        binary: d.binary,
    }
}

/// One side of a row. `kind`: 0 header, 1 context, 2 removed, 3 added,
/// 4 empty. `line`: 1-based line number in its side (0 for header/empty).
/// `text_start`/`text_len`: the line without its ending (the header's
/// "@@ … @@" for a header) in `DiffRows::text`, as bytes (normally UTF-8).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiffRowCell {
    pub kind: u8,
    pub line: u64,
    pub text_start: u64,
    pub text_len: u64,
    /// The change id of a removed or added line, else `DIFF_NO_CHANGE`.
    pub change_id: u64,
}

/// A row: `left` alone in the unified layout; before (`left`) beside
/// after (`right`) in the split layout.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DiffRow {
    pub left: DiffRowCell,
    pub right: DiffRowCell,
    pub hunk: u64,
}

/// Rows and the text they point into. Free with `diff_rows_free`.
#[repr(C)]
pub struct DiffRows {
    pub rows: *mut DiffRow,
    pub count: u64,
    pub text: *mut u8,
    pub text_len: u64,
}

/// Rows `start..start + count` of a layout (clamped). Unknown id: none.
#[no_mangle]
pub extern "C" fn diff_rows(id: DiffId, split: bool, start: u64, count: u64) -> DiffRows {
    let empty = DiffRows { rows: std::ptr::null_mut(), count: 0, text: std::ptr::null_mut(), text_len: 0 };
    let Some(d) = get(id) else { return empty };
    let layout = if split { Layout::Split } else { Layout::Unified };
    let built = catch_unwind(AssertUnwindSafe(|| {
        let mut text = Vec::new();
        let rows: Vec<DiffRow> = d
            .rows(layout, start, count)
            .into_iter()
            .map(|r| DiffRow { left: cell(&d, r.left, false, &mut text), right: cell(&d, r.right, true, &mut text), hunk: r.hunk as u64 })
            .collect();
        (rows, text)
    }));
    let Ok((rows, text)) = built else { return empty };
    DiffRows { rows: malloc_copy_slice(&rows), count: rows.len() as u64, text: malloc_copy(&text), text_len: text.len() as u64 }
}

/// `right`: the row's right cell, whose context line is an `after` line
/// (the left one's is a `before` line).
fn cell(d: &LineDiff, c: Cell, right: bool, text: &mut Vec<u8>) -> DiffRowCell {
    let start = text.len() as u64;
    let (line, change_id) = match c.kind {
        RowKind::Header => {
            text.extend_from_slice(header(d, c.line as usize).as_bytes());
            (0, DIFF_NO_CHANGE)
        }
        RowKind::Context => {
            let side = if right { &d.after } else { &d.before };
            text.extend_from_slice(side.line_content(c.line));
            (c.line as u64 + 1, DIFF_NO_CHANGE)
        }
        RowKind::Removed => {
            text.extend_from_slice(d.before.line_content(c.line));
            (c.line as u64 + 1, c.line as u64)
        }
        RowKind::Added => {
            text.extend_from_slice(d.after.line_content(c.line));
            (c.line as u64 + 1, d.added_id(c.line))
        }
        RowKind::Empty => (0, DIFF_NO_CHANGE),
    };
    DiffRowCell { kind: c.kind as u8, line, text_start: start, text_len: text.len() as u64 - start, change_id }
}

/// "@@ -12,7 +12,9 @@", as git writes it (an empty side starts at the
/// line before).
fn header(d: &LineDiff, hunk: usize) -> String {
    let h = &d.hunks[hunk];
    let side = |r: &Range<u32>| {
        let len = r.end - r.start;
        let start = if len == 0 { r.start } else { r.start + 1 };
        format!("{start},{len}")
    };
    format!("@@ -{} +{} @@", side(&h.before), side(&h.after))
}

#[no_mangle]
pub unsafe extern "C" fn diff_rows_free(rows: DiffRows) {
    // SAFETY: both came from `malloc_copy*`; the caller frees the rows once.
    unsafe {
        crate::ffi::rust_bytes_free(rows.rows.cast());
        crate::ffi::rust_bytes_free(rows.text);
    }
}

/// Where a hunk's header is in each layout.
#[repr(C)]
#[derive(Default)]
pub struct DiffHunkInfo {
    pub unified_row: u64,
    pub split_row: u64,
}

/// Unknown id or hunk: zeroed.
#[no_mangle]
pub extern "C" fn diff_hunk(id: DiffId, hunk: u64) -> DiffHunkInfo {
    get(id)
        .and_then(|d| d.hunks.get(hunk as usize).map(|h| DiffHunkInfo { unified_row: h.unified_row, split_row: h.split_row }))
        .unwrap_or_default()
}

/// Change ids as `[start, end)` pairs. Free `ranges` with `rust_bytes_free`.
#[repr(C)]
pub struct DiffRanges {
    pub ranges: *mut u64,
    pub count: u64,
}

/// The change ids of a hunk, or of every hunk when `hunk` is u64::MAX.
#[no_mangle]
pub extern "C" fn diff_change_ids(id: DiffId, hunk: u64) -> DiffRanges {
    let none = DiffRanges { ranges: std::ptr::null_mut(), count: 0 };
    let Some(d) = get(id) else { return none };
    let ids = if hunk == u64::MAX { d.all_ids() } else { d.hunk_ids(hunk as usize) };
    let flat: Vec<u64> = ids.into_iter().flat_map(|r| [r.start, r.end]).collect();
    DiffRanges { ranges: malloc_copy_slice(&flat), count: (flat.len() / 2) as u64 }
}

/// Writes the diff's "before" with only the selected changes applied (all
/// but them with `invert`) to `out_path`. `ranges` holds `range_count`
/// `[start, end)` pairs of change ids. An existing file is replaced
/// atomically and keeps its permissions. Returns NULL on success, else a
/// one-line message (free with `rust_bytes_free`, `error_len` set).
#[no_mangle]
pub unsafe extern "C" fn diff_apply(
    id: DiffId,
    ranges: *const u64,
    range_count: u64,
    invert: bool,
    out_path: *const u8,
    out_path_len: u64,
    error_len: *mut u64,
) -> *mut u8 {
    let fail = |message: String| {
        if !error_len.is_null() {
            // SAFETY: `error_len` is non-NULL here and writable (module docs: Safety).
            unsafe { *error_len = message.len() as u64 };
        }
        malloc_copy(message.as_bytes())
    };
    let Some(d) = get(id) else { return fail("The diff is no longer open.".into()) };
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let path = unsafe { read_str(out_path, out_path_len) };
    if path.is_empty() {
        return fail("No file to write.".into());
    }
    // SAFETY: the caller passes readable `(ptr, len)` pairs (module docs: Safety).
    let pairs = unsafe { read_bytes(ranges.cast(), range_count * 16) };
    let (words, _) = pairs.as_chunks::<8>();
    let selected: Vec<Range<u64>> = words.chunks_exact(2).map(|w| u64::from_ne_bytes(w[0])..u64::from_ne_bytes(w[1])).collect();
    let result = catch_unwind(AssertUnwindSafe(|| crate::diff::write_atomic(Path::new(path), &d.apply(&selected, invert))));
    match result {
        Ok(Ok(())) => std::ptr::null_mut(),
        Ok(Err(e)) => fail(format!("Couldn't write {path}: {e}")),
        Err(_) => fail("Applying the change failed.".into()),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_text_and_apply_through_the_ffi() {
        // SAFETY: every pointer passed in points at live local data of the
        // length given, and everything handed out is freed once.
        unsafe {
            let (a, b) = ("a\nb\n", "a\nB\n");
            let id = diff_open_bytes(a.as_ptr(), a.len() as u64, b.as_ptr(), b.len() as u64);
            assert_ne!(id, 0);
            let info = diff_info(id);
            assert_eq!((info.added, info.removed, info.hunks, info.unified_rows), (1, 1, 1, 4));

            let rows = diff_rows(id, false, 0, 10);
            // `diff_rows` returned `count` rows at `rows`.
            let all = std::slice::from_raw_parts(rows.rows, rows.count as usize);
            // and `text_len` bytes of text at `text`.
            let text = std::slice::from_raw_parts(rows.text, rows.text_len as usize);
            let at = |c: &DiffRowCell| std::str::from_utf8(&text[c.text_start as usize..(c.text_start + c.text_len) as usize]).unwrap().to_string();
            assert_eq!(at(&all[0].left), "@@ -1,2 +1,2 @@");
            assert_eq!((all[2].left.kind, at(&all[2].left), all[2].left.change_id), (2, "b".to_string(), 1));
            assert_eq!((all[3].left.kind, at(&all[3].left), all[3].left.line), (3, "B".to_string(), 2));
            diff_rows_free(rows);

            // Split: each side's context line is from its own file, even where
            // the line numbers differ.
            let (a, b) = ("x\nkeep\n", "new\nx\nkeep\n");
            let moved = diff_open_bytes(a.as_ptr(), a.len() as u64, b.as_ptr(), b.len() as u64);
            let split = diff_rows(moved, true, 0, 10);
            // `diff_rows` returned `count` rows at `rows`.
            let rows = std::slice::from_raw_parts(split.rows, split.count as usize);
            // and `text_len` bytes of text at `text`.
            let text = std::slice::from_raw_parts(split.text, split.text_len as usize);
            let at = |c: &DiffRowCell| std::str::from_utf8(&text[c.text_start as usize..(c.text_start + c.text_len) as usize]).unwrap().to_string();
            let keep = rows.iter().find(|r| r.left.kind == 1 && at(&r.left) == "keep").unwrap();
            assert_eq!((keep.left.line, keep.right.line, at(&keep.right)), (2, 3, "keep".to_string()));
            diff_rows_free(split);
            diff_close(moved);

            let dir = std::env::temp_dir().join(format!("korupsi-diff-ffi-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let out = dir.join("out.txt");
            let out_path = out.to_string_lossy().into_owned();
            let all_ids = diff_change_ids(id, u64::MAX);
            let mut len = 0u64;
            let err = diff_apply(id, all_ids.ranges, all_ids.count, false, out_path.as_ptr(), out_path.len() as u64, &mut len);
            assert!(err.is_null());
            assert_eq!(std::fs::read_to_string(&out).unwrap(), "a\nB\n");
            crate::ffi::rust_bytes_free(all_ids.ranges.cast());
            diff_close(id);
            assert_eq!(diff_info(id).hunks, 0, "closed");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
