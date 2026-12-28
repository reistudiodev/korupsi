//! Find in a buffer and search across the workspace.
//!
//! Both use the `regex` crate; the workspace walk uses `ignore` (so
//! `.gitignore`, `.ignore` and hidden files are respected). These are the
//! engines ripgrep is built on, which is also what VS Code's search runs.
//! Every offset handed back is in UTF-16 code units, like the rest of the
//! FFI, and line numbers follow ropey's line-break rules so they match the
//! editor's gutter.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ignore::overrides::OverrideBuilder;
use ignore::{WalkBuilder, WalkState};
use regex::{Regex, RegexBuilder};
use ropey::Rope;

use crate::manager::{self, BufferId};
use crate::undo::Selection;

/// The three toggles of VS Code's find widget.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// false = the pattern is a literal string.
    pub regex: bool,
}

/// Compiles a find pattern. `^`/`$` match at line boundaries (multi-line
/// mode), as in VS Code. Errors come back as one short line for the UI.
pub(crate) fn build_regex(pattern: &str, options: FindOptions) -> Result<Regex, String> {
    let body = if options.regex {
        pattern.to_owned()
    } else {
        regex::escape(pattern)
    };
    let body = if options.whole_word {
        format!(r"\b(?:{body})\b")
    } else {
        body
    };
    RegexBuilder::new(&body)
        .case_insensitive(!options.case_sensitive)
        .multi_line(true)
        .build()
        .map_err(|e| short_error(&e))
}

/// regex errors are multi-line with a caret diagram; the UI wants only the
/// "error: …" line ("unclosed group").
fn short_error(e: &regex::Error) -> String {
    let text = e.to_string();
    text.lines()
        .find_map(|l| l.trim().strip_prefix("error: ").map(str::to_owned))
        .unwrap_or_else(|| text.lines().last().unwrap_or("invalid pattern").trim().to_owned())
}

/// Walks a text forward once, tracking the UTF-16 offset and the 0-based
/// line index of the current byte position. Advancing is O(distance), so a
/// scan that reports N matches costs O(text) in total, never O(N × line) —
/// which matters for thousands of matches on one multi-MB line.
///
/// Line breaks are ropey's (LF, CR, CRLF, VT, FF, NEL, LS, PS) so line
/// numbers agree with the editor.
struct TextCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    utf16: u64,
    line: u64,
}

impl<'a> TextCursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { bytes: text.as_bytes(), pos: 0, utf16: 0, line: 0 }
    }

    /// `target` must be a char boundary at or after the current position.
    fn advance_to(&mut self, target: usize) {
        let b = self.bytes;
        for i in self.pos..target {
            let c = b[i];
            if c < 0x80 {
                self.utf16 += 1;
                match c {
                    b'\n' | 0x0B | 0x0C => self.line += 1,
                    // CRLF counts once, at the LF.
                    b'\r' if b.get(i + 1) != Some(&b'\n') => self.line += 1,
                    _ => {}
                }
            } else if c >= 0xC0 {
                // Lead byte. A 4-byte sequence is a surrogate pair in UTF-16;
                // continuation bytes (0x80..0xC0) add nothing.
                self.utf16 += if c >= 0xF0 { 2 } else { 1 };
                let next = b.get(i + 1).copied();
                if (c == 0xC2 && next == Some(0x85))
                    || (c == 0xE2 && next == Some(0x80) && matches!(b.get(i + 2), Some(0xA8 | 0xA9)))
                {
                    self.line += 1; // NEL, LS, PS
                }
            }
        }
        self.pos = target;
    }
}

/// Every non-empty match as `[utf16_start, utf16_len]`, at most `max`.
/// Returns whether more matches existed past the cap.
pub(crate) fn find_ranges(text: &str, re: &Regex, max: usize) -> (Vec<[u64; 2]>, bool) {
    let mut cursor = TextCursor::new(text);
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        if m.is_empty() {
            continue; // `a*`, `^`: nothing to highlight or select
        }
        if out.len() == max {
            return (out, true);
        }
        cursor.advance_to(m.start());
        let start = cursor.utf16;
        cursor.advance_to(m.end());
        out.push([start, cursor.utf16 - start]);
    }
    (out, false)
}

/// Searches directly across a `Rope` without flattening it into a giant `String`.
/// Processes line-by-line using chunk borrows, with fast ASCII path and early exit once `max` is reached.
pub(crate) fn find_ranges_in_rope(
    rope: &Rope,
    pattern: &str,
    re: &Regex,
    max: usize,
) -> (Vec<[u64; 2]>, bool) {
    // If the pattern contains newline escapes or literals, regex can match across lines.
    // In that case, fallback to string if under 32MB.
    if (pattern.contains('\n') || pattern.contains(r"\n")) && rope.len_bytes() <= 32 * 1024 * 1024 {
        return find_ranges(&rope.to_string(), re, max);
    }

    let mut out = Vec::new();
    let num_lines = rope.len_lines();
    let mut line_buf = String::new();
    let mut line_utf16_start = 0u64;

    for line_idx in 0..num_lines {
        if out.len() >= max {
            return (out, true);
        }

        let line_slice = rope.line(line_idx);
        let line_utf16_len = line_slice.len_utf16_cu() as u64;

        let line_str = if let Some(s) = line_slice.as_str() {
            s
        } else {
            line_buf.clear();
            for chunk in line_slice.chunks() {
                line_buf.push_str(chunk);
            }
            &line_buf
        };

        if !line_str.is_empty() {
            if line_str.is_ascii() {
                // Fast-path: ASCII byte offsets match UTF-16 code units directly
                for m in re.find_iter(line_str) {
                    if m.is_empty() {
                        continue;
                    }
                    if out.len() >= max {
                        return (out, true);
                    }
                    let match_start = line_utf16_start + m.start() as u64;
                    let match_len = (m.end() - m.start()) as u64;
                    out.push([match_start, match_len]);
                }
            } else {
                // Non-ASCII path (UTF-8 multichar / UTF-16 surrogate pairs)
                let mut cursor_utf16 = 0u64;
                let mut cursor_byte = 0usize;
                for m in re.find_iter(line_str) {
                    if m.is_empty() {
                        continue;
                    }
                    if out.len() >= max {
                        return (out, true);
                    }

                    for c in line_str[cursor_byte..m.start()].chars() {
                        cursor_utf16 += c.len_utf16() as u64;
                    }
                    let match_start = line_utf16_start + cursor_utf16;

                    let mut match_len = 0u64;
                    for c in line_str[m.start()..m.end()].chars() {
                        match_len += c.len_utf16() as u64;
                    }
                    cursor_utf16 += match_len;
                    cursor_byte = m.end();

                    out.push([match_start, match_len]);
                }
            }
        }

        line_utf16_start += line_utf16_len;
    }

    (out, false)
}

/// One match in a workspace search result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Absolute UTF-16 offset in the file — the editor selects by this, so
    /// navigation does not depend on how lines are counted.
    pub offset_utf16: u64,
    pub len_utf16: u64,
    /// 0-based line of the match start.
    pub line: u64,
    /// A short excerpt of the line around the match (never the whole line).
    pub preview: String,
    /// Where the match sits inside `preview`, in UTF-16 units.
    pub preview_match_start: u64,
    pub preview_match_len: u64,
}

const PREVIEW_BEFORE: usize = 40; // chars of context before the match
const PREVIEW_AFTER: usize = 120; // … and after it
const PREVIEW_MATCH: usize = 250; // longest match shown in full

fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// The excerpt shown for a match at bytes `[start, end)`. Bounded work: it
/// looks at most PREVIEW_BEFORE + PREVIEW_MATCH + PREVIEW_AFTER chars, so a
/// match on a 3.5M-char line costs the same as on a short one. A match that
/// spans lines shows its first line only.
fn preview(text: &str, start: usize, end: usize) -> (String, u64, u64) {
    let mut pre_start = start;
    let mut cut_front = false;
    for (n, (i, c)) in text[..start].char_indices().rev().enumerate() {
        if is_line_break(c) {
            break;
        }
        if n == PREVIEW_BEFORE {
            cut_front = true;
            break;
        }
        pre_start = i;
    }
    let prefix = &text[pre_start..start];
    // Indentation is noise in a result list — unless the line was cut, in
    // which case the leading text is mid-line anyway.
    let prefix = if cut_front { prefix } else { prefix.trim_start() };

    let mut match_end = start;
    let mut match_cut = false;
    for (n, (i, c)) in text[start..end].char_indices().enumerate() {
        if is_line_break(c) {
            break;
        }
        if n == PREVIEW_MATCH {
            match_cut = true;
            break;
        }
        match_end = start + i + c.len_utf8();
    }

    let mut suffix_end = match_end;
    let mut cut_back = match_cut;
    if match_end == end {
        for (n, (i, c)) in text[end..].char_indices().enumerate() {
            if is_line_break(c) {
                break;
            }
            if n == PREVIEW_AFTER {
                cut_back = true;
                break;
            }
            suffix_end = end + i + c.len_utf8();
        }
    }

    let shown = &text[start..match_end];
    let mut out = String::with_capacity(prefix.len() + (suffix_end - start) + 8);
    if cut_front {
        out.push('…');
    }
    out.push_str(prefix);
    let match_start = out.encode_utf16().count() as u64;
    out.push_str(shown);
    out.push_str(&text[match_end..suffix_end]);
    if cut_back {
        out.push('…');
    }
    (out, match_start, shown.encode_utf16().count() as u64)
}

/// A shared result budget: workers take one slot per match and stop once
/// it runs out.
struct Budget {
    max: usize,
    used: AtomicUsize,
}

impl Budget {
    fn take(&self) -> bool {
        self.used.fetch_add(1, Ordering::Relaxed) < self.max
    }

    fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed).min(self.max)
    }
}

/// All hits in one text, taking budget per hit. Returns whether the budget
/// ran out (the caller then stops the whole search).
fn hits_in(text: &str, re: &Regex, budget: &Budget) -> (Vec<Hit>, bool) {
    let mut cursor = TextCursor::new(text);
    let mut hits = Vec::new();
    for m in re.find_iter(text) {
        if m.is_empty() {
            continue;
        }
        if !budget.take() {
            return (hits, true);
        }
        cursor.advance_to(m.start());
        let (offset, line) = (cursor.utf16, cursor.line);
        cursor.advance_to(m.end());
        let (preview, preview_match_start, preview_match_len) = preview(text, m.start(), m.end());
        hits.push(Hit {
            offset_utf16: offset,
            len_utf16: cursor.utf16 - offset,
            line,
            preview,
            preview_match_start,
            preview_match_len,
        });
    }
    (hits, false)
}

/// Folders never searched, matching what the sidebar tree hides.
const DEFAULT_EXCLUDES: &[&str] = &[".git/", "node_modules/", "target/", ".build/"];

/// Files larger than this are skipped (not worth loading whole).
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

pub struct WorkspaceQuery<'a> {
    pub root: &'a Path,
    pub pattern: &'a str,
    pub options: FindOptions,
    /// VS Code's "files to include": comma-separated globs, gitignore
    /// syntax (`*.rs`, `src/**`). A bare folder name includes everything
    /// under it. Empty = everything.
    pub include: &'a str,
    /// "files to exclude", same syntax.
    pub exclude: &'a str,
    pub max_results: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub files_searched: u64,
    pub files_matched: u64,
    pub total_matches: u64,
    /// The result cap was hit; more matches exist.
    pub truncated: bool,
    pub cancelled: bool,
}

fn split_globs(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim).filter(|g| !g.is_empty())
}

/// Every file under `root` the workspace search would read (same filters:
/// .gitignore and friends, hidden files, the default excludes), as paths
/// relative to `root` with `/`, sorted, at most `max`. For "@" mentions in
/// plugin chats, filtered in the editor as the user types.
pub fn list_files(root: &Path, max: usize) -> Vec<String> {
    list_files_with(root, max, true)
}

/// `list_files`, with `.gitignore` respected or not (hidden files, `.ignore`
/// files and the default excludes still apply).
pub fn list_files_with(root: &Path, max: usize, respect_gitignore: bool) -> Vec<String> {
    let mut excludes = OverrideBuilder::new(root);
    for glob in DEFAULT_EXCLUDES {
        let _ = excludes.add(&format!("!{glob}"));
    }
    let mut walk = WalkBuilder::new(root);
    walk.standard_filters(true).require_git(false).follow_links(false);
    if !respect_gitignore {
        walk.git_ignore(false).git_global(false).git_exclude(false);
    }
    if let Ok(excludes) = excludes.build() {
        walk.overrides(excludes);
    }
    let mut files: Vec<String> = walk
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| e.path().strip_prefix(root).ok().map(|p| p.to_string_lossy().replace('\\', "/")))
        .take(max)
        .collect();
    files.sort();
    files
}

/// Searches every file under `root`. Files open in the editor are searched
/// from their buffer (`open`, keyed by canonical path) so unsaved edits are
/// found, as in VS Code. `on_file` is called once per file with matches,
/// never concurrently, from the search's worker threads, in no particular
/// order. Setting `cancel` stops the search as soon as possible.
pub fn search_workspace(
    query: &WorkspaceQuery,
    open: &HashMap<PathBuf, Rope>,
    cancel: &AtomicBool,
    on_file: &(dyn Fn(&Path, &[Hit]) + Sync),
) -> Result<Summary, String> {
    if query.pattern.is_empty() {
        return Ok(Summary::default());
    }
    let re = build_regex(query.pattern, query.options)?;

    // Excludes prune the walk. They are ignore-only override globs, so
    // everything else still falls through to .gitignore and friends.
    let mut excludes = OverrideBuilder::new(query.root);
    for glob in split_globs(query.exclude) {
        excludes.add(&format!("!{glob}")).map_err(|e| format!("files to exclude: {e}"))?;
    }
    for glob in DEFAULT_EXCLUDES {
        excludes.add(&format!("!{glob}")).map_err(|e| e.to_string())?;
    }
    let excludes = excludes.build().map_err(|e| e.to_string())?;

    // Includes only narrow the result: checked per file rather than handed
    // to the walker, where a whitelist glob would override .gitignore (and
    // "*.txt" would bring gitignored .txt files back). VS Code behaves the
    // same way: ignore files still apply to an include pattern.
    let mut includes = OverrideBuilder::new(query.root);
    for glob in split_globs(query.include) {
        includes.add(glob).map_err(|e| format!("files to include: {e}"))?;
        if !glob.ends_with("/**") {
            let under = format!("{}/**", glob.trim_end_matches('/'));
            includes.add(&under).map_err(|e| format!("files to include: {e}"))?;
        }
    }
    let includes = includes.build().map_err(|e| e.to_string())?;

    let walker = WalkBuilder::new(query.root)
        .standard_filters(true) // hidden files, .gitignore, .ignore, …
        .require_git(false) // honour .gitignore outside a repo too
        .follow_links(false)
        .overrides(excludes)
        .build_parallel();

    let budget = Budget { max: query.max_results, used: AtomicUsize::new(0) };
    let stop = AtomicBool::new(false); // set when the budget runs out
    let files_searched = AtomicU64::new(0);
    let files_matched = AtomicU64::new(0);
    let emit = Mutex::new(());

    walker.run(|| {
        Box::new(|entry| {
            if cancel.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else { return WalkState::Continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            if !includes.is_empty() && !includes.matched(entry.path(), false).is_whitelist() {
                return WalkState::Continue;
            }
            let Some(text) = load(entry.path(), open) else {
                return WalkState::Continue;
            };
            files_searched.fetch_add(1, Ordering::Relaxed);
            let (hits, exhausted) = hits_in(&text, &re, &budget);
            if !hits.is_empty() && !cancel.load(Ordering::Relaxed) {
                files_matched.fetch_add(1, Ordering::Relaxed);
                let _serial = emit.lock().unwrap_or_else(|p| p.into_inner());
                on_file(entry.path(), &hits);
            }
            if exhausted {
                stop.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
            WalkState::Continue
        })
    });

    Ok(Summary {
        files_searched: files_searched.into_inner(),
        files_matched: files_matched.into_inner(),
        total_matches: budget.used() as u64,
        truncated: stop.into_inner(),
        cancelled: cancel.load(Ordering::Relaxed),
    })
}

/// A file's text for searching: the open buffer if there is one, else the
/// file on disk. Binary files (a NUL in the first 8 KiB, as ripgrep
/// decides) and huge files are skipped; invalid UTF-8 is decoded lossily.
fn load(path: &Path, open: &HashMap<PathBuf, Rope>) -> Option<String> {
    if !open.is_empty() {
        if let Some(rope) = std::fs::canonicalize(path).ok().and_then(|p| open.get(&p)) {
            return Some(rope.to_string());
        }
    }
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    if len > MAX_FILE_BYTES {
        return None;
    }
    // Fast peek: for files > 8KB, read the 8KB header to reject binary before full disk load
    if len > 8192 {
        use std::io::Read;
        if let Ok(mut f) = std::fs::File::open(path) {
            let mut buf = [0u8; 8192];
            if let Ok(n) = f.read(&mut buf) {
                if buf[..n].contains(&0) {
                    return None;
                }
            }
        }
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

// ── Cancellation tokens ─────────────────────────────────────────────────────
// Swift starts a search on a background thread and may supersede it from
// the main thread (the user keeps typing). A token is an id for a shared
// flag, so no pointer has to cross the FFI.

fn tokens() -> &'static Mutex<HashMap<u64, Arc<AtomicBool>>> {
    static TOKENS: OnceLock<Mutex<HashMap<u64, Arc<AtomicBool>>>> = OnceLock::new();
    TOKENS.get_or_init(Default::default)
}

fn lock_tokens() -> std::sync::MutexGuard<'static, HashMap<u64, Arc<AtomicBool>>> {
    tokens().lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn token_new() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    lock_tokens().insert(id, Arc::new(AtomicBool::new(false)));
    id
}

pub(crate) fn token_cancel(id: u64) {
    if let Some(flag) = lock_tokens().get(&id) {
        flag.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn token_free(id: u64) {
    lock_tokens().remove(&id);
}

/// The flag behind a token; an unknown token gets a fresh, never-set flag.
pub(crate) fn token_flag(id: u64) -> Arc<AtomicBool> {
    lock_tokens().get(&id).cloned().unwrap_or_default()
}

// ── Replace (in-buffer & workspace) ─────────────────────────────────────────

/// Adapts `replacement`'s letter casing to match `matched` (VS Code Preserve Case):
/// - ALL UPPERCASE → UPPERCASE
/// - all lowercase → lowercase
/// - Title Case (first char uppercase, rest lowercase) → Title Case
/// - Mixed/other → unchanged
pub fn preserve_case_replacement(matched: &str, replacement: &str) -> String {
    let mut alpha_count = 0usize;
    let mut upper_count = 0usize;
    let mut lower_count = 0usize;
    let mut first_is_upper = false;
    for ch in matched.chars() {
        if ch.is_alphabetic() {
            if alpha_count == 0 {
                first_is_upper = ch.is_uppercase();
            }
            alpha_count += 1;
            if ch.is_uppercase() {
                upper_count += 1;
            } else if ch.is_lowercase() {
                lower_count += 1;
            }
        }
    }
    if alpha_count == 0 {
        return replacement.to_owned();
    }
    if upper_count == alpha_count {
        replacement.to_uppercase()
    } else if lower_count == alpha_count {
        replacement.to_lowercase()
    } else if first_is_upper && lower_count == alpha_count - 1 {
        let mut out = String::with_capacity(replacement.len());
        let mut chars = replacement.chars();
        if let Some(first) = chars.next() {
            for c in first.to_uppercase() {
                out.push(c);
            }
            for rest in chars {
                for c in rest.to_lowercase() {
                    out.push(c);
                }
            }
        }
        out
    } else {
        replacement.to_owned()
    }
}

/// Expands a replacement string against a matched slice (supporting regex
/// `$1` / `${name}` captures when `options.regex` is enabled, and Preserve Case).
pub fn expand_replacement(
    re: &Regex,
    matched: &str,
    replacement: &str,
    options: FindOptions,
    preserve_case: bool,
) -> String {
    let expanded = if options.regex {
        if let Some(caps) = re.captures(matched) {
            let mut dst = String::new();
            caps.expand(replacement, &mut dst);
            dst
        } else {
            replacement.to_owned()
        }
    } else {
        replacement.to_owned()
    };
    if preserve_case {
        preserve_case_replacement(matched, &expanded)
    } else {
        expanded
    }
}

/// Computes the expanded replacement text for a single match at UTF-16 range
/// `[utf16_start, utf16_start + utf16_len)` in buffer `id`.
pub fn compute_replacement_for_range(
    id: BufferId,
    utf16_start: u64,
    utf16_len: u64,
    pattern: &str,
    replacement: &str,
    options: FindOptions,
    preserve_case: bool,
) -> Result<String, String> {
    let re = build_regex(pattern, options)?;
    let matched = manager::lock_global().utf16_slice(id, utf16_start, utf16_start.saturating_add(utf16_len));
    Ok(expand_replacement(&re, &matched, replacement, options, preserve_case))
}

/// Replaces every non-empty match of `pattern` in buffer `id` inside a single
/// recorded undo group, so `Cmd+Z` reverts the whole Replace All in one step.
/// Returns the number of replacements applied.
pub fn replace_all_in_buffer(
    id: BufferId,
    pattern: &str,
    replacement: &str,
    options: FindOptions,
    preserve_case: bool,
) -> Result<u64, String> {
    if pattern.is_empty() {
        return Ok(0);
    }
    let re = build_regex(pattern, options)?;
    let Some(rope) = manager::lock_global().rope_snapshot(id) else {
        return Ok(0);
    };
    let text = rope.to_string();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for m in re.find_iter(&text) {
        if m.is_empty() {
            continue;
        }
        let repl = expand_replacement(&re, m.as_str(), replacement, options, preserve_case);
        edits.push((m.start(), m.end(), repl));
    }
    let count = edits.len() as u64;
    if count == 0 {
        return Ok(0);
    }
    let mut mgr = manager::lock_global();
    let _ = mgr.with_history(id, |h| h.begin_group());
    // Apply from end to start so earlier byte offsets stay valid.
    for (byte_start, byte_end, repl) in edits.into_iter().rev() {
        let u16_start = mgr.byte_to_utf16(id, byte_start as u64);
        let u16_end = mgr.byte_to_utf16(id, byte_end as u64);
        let repl_u16 = repl.encode_utf16().count() as u64;
        let before = Selection { start: u16_start, end: u16_end };
        let after = Selection { start: u16_start + repl_u16, end: u16_start + repl_u16 };
        let _ = mgr.edit_recorded(id, byte_start, byte_end, &repl, before, after);
    }
    let _ = mgr.with_history(id, |h| h.end_group());
    Ok(count)
}

/// Summary of a workspace-wide replace operation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceReplaceSummary {
    pub files_modified: u64,
    pub total_replacements: u64,
    pub modified_open_buffers: Vec<BufferId>,
}

/// Replaces all matches across the workspace.
/// - Open buffers are edited in-place inside a single undo group (unsaved, undoable).
/// - Closed files on disk are written atomically via `save::write_atomic`.
/// - Paths in `excluded_files` (exact or canonical) are skipped.
pub fn replace_in_workspace(
    query: &WorkspaceQuery,
    replacement: &str,
    preserve_case: bool,
    excluded_files: &HashSet<PathBuf>,
) -> Result<WorkspaceReplaceSummary, String> {
    if query.pattern.is_empty() {
        return Ok(WorkspaceReplaceSummary::default());
    }
    let re = build_regex(query.pattern, query.options)?;

    let mut excludes = OverrideBuilder::new(query.root);
    for glob in split_globs(query.exclude) {
        excludes.add(&format!("!{glob}")).map_err(|e| format!("files to exclude: {e}"))?;
    }
    for glob in DEFAULT_EXCLUDES {
        excludes.add(&format!("!{glob}")).map_err(|e| e.to_string())?;
    }
    let excludes = excludes.build().map_err(|e| e.to_string())?;

    let mut includes = OverrideBuilder::new(query.root);
    for glob in split_globs(query.include) {
        includes.add(glob).map_err(|e| format!("files to include: {e}"))?;
        if !glob.ends_with("/**") {
            let under = format!("{}/**", glob.trim_end_matches('/'));
            includes.add(&under).map_err(|e| format!("files to include: {e}"))?;
        }
    }
    let includes = includes.build().map_err(|e| e.to_string())?;

    let open_docs = manager::lock_global().open_document_ids();
    let open_ids: HashMap<PathBuf, BufferId> = open_docs
        .into_iter()
        .map(|(p, id)| (std::fs::canonicalize(&p).unwrap_or_else(|_| PathBuf::from(p)), id))
        .collect();

    let canonical_excluded: HashSet<PathBuf> = excluded_files
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    let walker = WalkBuilder::new(query.root)
        .standard_filters(true)
        .require_git(false)
        .follow_links(false)
        .overrides(excludes)
        .build();

    let mut summary = WorkspaceReplaceSummary::default();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        if !includes.is_empty() && !includes.matched(path, false).is_whitelist() {
            continue;
        }
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if excluded_files.contains(path) || canonical_excluded.contains(&canonical) {
            continue;
        }

        if let Some(&buf_id) = open_ids.get(&canonical) {
            let count = replace_all_in_buffer(buf_id, query.pattern, replacement, query.options, preserve_case)?;
            if count > 0 {
                summary.files_modified += 1;
                summary.total_replacements += count;
                summary.modified_open_buffers.push(buf_id);
            }
            continue;
        }

        // Closed file on disk: check size & binary, then replace and write atomically.
        let Ok(meta) = std::fs::metadata(path) else { continue };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(path) else { continue };
        if bytes[..bytes.len().min(8192)].contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };

        let mut count = 0u64;
        let mut out = String::with_capacity(text.len());
        let mut last_end = 0usize;
        for m in re.find_iter(&text) {
            if m.is_empty() {
                continue;
            }
            out.push_str(&text[last_end..m.start()]);
            out.push_str(&expand_replacement(&re, m.as_str(), replacement, query.options, preserve_case));
            last_end = m.end();
            count += 1;
        }
        if count > 0 {
            out.push_str(&text[last_end..]);
            crate::save::write_atomic(path, &Rope::from_str(&out))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            summary.files_modified += 1;
            summary.total_replacements += count;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_files_follows_the_search_filters() {
        let root = std::env::temp_dir().join(format!("korupsi-list-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for path in ["src/main.rs", "src/lib.rs", "target/debug/out", "notes/ignored.log", "README.md"] {
            let p = root.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        assert_eq!(list_files(&root, 100), ["README.md", "src/lib.rs", "src/main.rs"]);
        assert_eq!(list_files(&root, 1).len(), 1);
        let all = list_files_with(&root, 100, false);
        assert!(all.len() >= 3, "nothing hidden that .gitignore didn't hide: {all:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    use super::*;

    fn opts(case_sensitive: bool, whole_word: bool, regex: bool) -> FindOptions {
        FindOptions { case_sensitive, whole_word, regex }
    }

    fn ranges(text: &str, pattern: &str, o: FindOptions) -> Vec<[u64; 2]> {
        find_ranges(text, &build_regex(pattern, o).unwrap(), usize::MAX).0
    }

    /// UTF-16 offset of the `nth` occurrence of `needle`, computed the slow
    /// obvious way, to check the cursor against.
    fn u16_at(text: &str, needle: &str, nth: usize) -> u64 {
        let byte = text.match_indices(needle).nth(nth).unwrap().0;
        text[..byte].encode_utf16().count() as u64
    }

    #[test]
    fn literal_mode_escapes_regex_syntax() {
        assert!(ranges("axb", "a.b", opts(false, false, false)).is_empty());
        assert_eq!(ranges("a.b", "a.b", opts(false, false, false)), vec![[0, 3]]);
        assert_eq!(ranges("axb", "a.b", opts(false, false, true)), vec![[0, 3]]);
    }

    #[test]
    fn case_and_whole_word_toggles() {
        let text = "Foo foo food";
        assert_eq!(ranges(text, "foo", opts(false, false, false)).len(), 3);
        assert_eq!(ranges(text, "foo", opts(true, false, false)).len(), 2);
        assert_eq!(ranges(text, "foo", opts(false, true, false)).len(), 2);
        assert_eq!(ranges(text, "foo", opts(true, true, false)), vec![[4, 3]]);
    }

    #[test]
    fn invalid_regex_is_a_short_error() {
        let err = build_regex("(abc", opts(false, false, true)).unwrap_err();
        assert!(!err.contains('\n'), "{err}");
        assert!(err.contains("unclosed"), "{err}");
    }

    #[test]
    fn line_anchors_are_multi_line() {
        assert_eq!(ranges("ab\nab", "^ab", opts(false, false, true)).len(), 2);
    }

    #[test]
    fn offsets_are_utf16_across_emoji_and_cjk() {
        let text = "🎌 x 日本 x 🇮🇩 x";
        let r = ranges(text, "x", opts(false, false, false));
        assert_eq!(r.len(), 3);
        for (i, [start, len]) in r.iter().enumerate() {
            assert_eq!(*start, u16_at(text, "x", i));
            assert_eq!(*len, 1);
        }
        // A match containing an emoji spans its surrogate pair.
        assert_eq!(ranges(text, "🎌 x", opts(false, false, false)), vec![[0, 4]]);
    }

    #[test]
    fn empty_matches_are_skipped() {
        assert!(ranges("abc", "x*", opts(false, false, true)).is_empty());
    }

    #[test]
    fn cap_reports_truncation() {
        let re = build_regex("a", opts(false, false, false)).unwrap();
        let (r, truncated) = find_ranges("aaaa", &re, 2);
        assert_eq!(r.len(), 2);
        assert!(truncated);
        let (_, truncated) = find_ranges("aa", &re, 2);
        assert!(!truncated);
    }

    #[test]
    fn line_numbers_agree_with_ropey() {
        // Every break kind ropey knows, plus multi-byte chars between them.
        let text = "a\r\nb\rc\nd\u{2028}e\u{0B}f\u{0C}g\u{85}h\u{2029}日🎌 x\nx";
        let rope = Rope::from_str(text);
        let budget = Budget { max: usize::MAX, used: AtomicUsize::new(0) };
        let re = build_regex("x", opts(false, false, false)).unwrap();
        let (hits, _) = hits_in(text, &re, &budget);
        assert_eq!(hits.len(), 2);
        for hit in hits {
            let char_idx = rope.utf16_cu_to_char(hit.offset_utf16 as usize);
            assert_eq!(hit.line as usize, rope.char_to_line(char_idx), "{hit:?}");
            assert_eq!(rope.char(char_idx), 'x');
        }
    }

    #[test]
    fn preview_is_bounded_on_a_giant_line() {
        let text = format!("{}NEEDLE{}", "a".repeat(100_000), "b".repeat(100_000));
        let (p, start, len) = preview(&text, 100_000, 100_006);
        assert!(p.starts_with('…') && p.ends_with('…'), "{p}");
        assert!(p.chars().count() < PREVIEW_BEFORE + PREVIEW_AFTER + 20);
        let units: Vec<u16> = p.encode_utf16().collect();
        let shown = String::from_utf16(&units[start as usize..(start + len) as usize]).unwrap();
        assert_eq!(shown, "NEEDLE");
    }

    #[test]
    fn preview_trims_indent_and_stops_at_line_end() {
        let text = "first\n        let x = 1;\nlast";
        let at = text.find('x').unwrap();
        let (p, start, len) = preview(text, at, at + 1);
        assert_eq!(p, "let x = 1;");
        assert_eq!((start, len), (4, 1));
    }

    #[test]
    fn multi_line_match_previews_its_first_line() {
        let text = "ab\ncd";
        let (p, start, len) = preview(text, 0, text.len());
        assert_eq!((p.as_str(), start, len), ("ab", 0, 2));
    }

    // ── workspace ───────────────────────────────────────────────────────

    struct TempTree(PathBuf);

    impl TempTree {
        fn new(files: &[(&str, &[u8])]) -> Self {
            static N: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "korupsi-search-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            for (rel, content) in files {
                let path = root.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }
            Self(root)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tree() -> TempTree {
        TempTree::new(&[
            ("a.txt", b"hello world"),
            ("sub/b.rs", b"fn hello() {}\nhello again"),
            (".hidden/c.txt", b"hello"),
            ("target/d.txt", b"hello"),
            ("bin.dat", b"\0\0hello"),
            (".gitignore", b"ignored.txt\n"),
            ("ignored.txt", b"hello"),
        ])
    }

    fn run(
        root: &Path,
        pattern: &str,
        include: &str,
        exclude: &str,
        max: usize,
        open: &HashMap<PathBuf, Rope>,
    ) -> (Vec<(String, Vec<Hit>)>, Summary) {
        let found = Mutex::new(Vec::new());
        let query = WorkspaceQuery {
            root,
            pattern,
            options: FindOptions::default(),
            include,
            exclude,
            max_results: max,
        };
        let summary = search_workspace(&query, open, &AtomicBool::new(false), &|path, hits| {
            let rel = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            found.lock().unwrap().push((rel, hits.to_vec()));
        })
        .unwrap();
        let mut found = found.into_inner().unwrap();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        (found, summary)
    }

    fn names(found: &[(String, Vec<Hit>)]) -> Vec<&str> {
        found.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn skips_hidden_ignored_binary_and_default_excludes() {
        let t = tree();
        let (found, summary) = run(&t.0, "hello", "", "", 100, &HashMap::new());
        assert_eq!(names(&found), ["a.txt", "sub/b.rs"]);
        assert_eq!(summary.total_matches, 3);
        assert_eq!(summary.files_matched, 2);
        assert!(!summary.truncated && !summary.cancelled);
        let b = &found[1].1;
        assert_eq!((b[0].line, b[1].line), (0, 1));
        assert_eq!(b[1].offset_utf16, "fn hello() {}\n".len() as u64);
        assert_eq!(b[1].preview, "hello again");
    }

    #[test]
    fn include_and_exclude_globs() {
        let t = tree();
        let only_rs = run(&t.0, "hello", "*.rs", "", 100, &HashMap::new()).0;
        assert_eq!(names(&only_rs), ["sub/b.rs"]);
        let folder = run(&t.0, "hello", "sub", "", 100, &HashMap::new()).0;
        assert_eq!(names(&folder), ["sub/b.rs"]);
        let no_sub = run(&t.0, "hello", "", "sub", 100, &HashMap::new()).0;
        assert_eq!(names(&no_sub), ["a.txt"]);
        // An exclude beats an include.
        let both = run(&t.0, "hello", "*.rs, *.txt", "*.rs", 100, &HashMap::new()).0;
        assert_eq!(names(&both), ["a.txt"]);
    }

    #[test]
    fn open_buffers_replace_disk_content() {
        let t = tree();
        let mut open = HashMap::new();
        let a = std::fs::canonicalize(t.0.join("a.txt")).unwrap();
        open.insert(a, Rope::from_str("unsaved edit, no greeting"));
        let (found, _) = run(&t.0, "hello", "", "", 100, &open);
        assert_eq!(names(&found), ["sub/b.rs"]);
        let (found, _) = run(&t.0, "unsaved", "", "", 100, &open);
        assert_eq!(names(&found), ["a.txt"]);
    }

    #[test]
    fn result_cap_truncates() {
        let t = tree();
        let (found, summary) = run(&t.0, "hello", "", "", 1, &HashMap::new());
        assert_eq!(summary.total_matches, 1);
        assert!(summary.truncated);
        assert_eq!(found.iter().map(|(_, h)| h.len()).sum::<usize>(), 1);
    }

    #[test]
    fn cancelled_search_reports_it() {
        let t = tree();
        let query = WorkspaceQuery {
            root: &t.0,
            pattern: "hello",
            options: FindOptions::default(),
            include: "",
            exclude: "",
            max_results: 100,
        };
        let cancel = AtomicBool::new(true);
        let summary = search_workspace(&query, &HashMap::new(), &cancel, &|_, _| {
            panic!("no results after cancel")
        })
        .unwrap();
        assert!(summary.cancelled);
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        let t = tree();
        let query = |pattern, include| WorkspaceQuery {
            root: &t.0,
            pattern,
            options: FindOptions { regex: true, ..Default::default() },
            include,
            exclude: "",
            max_results: 10,
        };
        let none = HashMap::new();
        let flag = AtomicBool::new(false);
        assert!(search_workspace(&query("(", ""), &none, &flag, &|_, _| {}).is_err());
        assert!(search_workspace(&query("x", "a/{"), &none, &flag, &|_, _| {}).is_err());
    }

    #[test]
    fn tokens_cancel_and_free() {
        let id = token_new();
        let flag = token_flag(id);
        assert!(!flag.load(Ordering::Relaxed));
        token_cancel(id);
        assert!(flag.load(Ordering::Relaxed));
        token_free(id);
        assert!(!token_flag(id).load(Ordering::Relaxed)); // unknown -> fresh
    }

    #[test]
    fn preserve_case_adapts_upper_lower_and_title() {
        assert_eq!(preserve_case_replacement("FOO", "bar"), "BAR");
        assert_eq!(preserve_case_replacement("foo", "BAR"), "bar");
        assert_eq!(preserve_case_replacement("Foo", "barBaz"), "Barbaz");
        assert_eq!(preserve_case_replacement("fOo", "Bar"), "Bar");
    }

    #[test]
    fn replace_all_supports_regex_captures_preserve_case_and_single_undo() {
        let id = manager::lock_global().open("Foo_1 foo_2 FOO_3");
        let count = replace_all_in_buffer(
            id,
            r"(foo)_(\d)",
            "$2-$1",
            FindOptions { case_sensitive: false, whole_word: false, regex: true },
            false,
        )
        .unwrap();
        assert_eq!(count, 3);
        assert_eq!(manager::lock_global().text(id).unwrap(), "1-Foo 2-foo 3-FOO");

        // Single undo reverts all 3 replacements together.
        let undone = manager::lock_global().undo(id, false).unwrap();
        assert!(undone.ok);
        assert_eq!(manager::lock_global().text(id).unwrap(), "Foo_1 foo_2 FOO_3");

        // Preserve case with literal replace.
        let count2 = replace_all_in_buffer(
            id,
            "foo",
            "bar",
            FindOptions { case_sensitive: false, whole_word: false, regex: false },
            true,
        )
        .unwrap();
        assert_eq!(count2, 3);
        assert_eq!(manager::lock_global().text(id).unwrap(), "Bar_1 bar_2 BAR_3");
        manager::lock_global().close(id);
    }

    #[test]
    fn workspace_replace_updates_open_buffers_and_disk_and_respects_excludes() {
        let t = TempTree::new(&[
            ("a.txt", b"hello open"),
            ("sub/b.rs", b"fn hello() {}\nhello again"),
            ("skip.rs", b"hello skipped"),
        ]);
        let open_path = t.0.join("a.txt");
        let open_id = manager::lock_global().open(&std::fs::read_to_string(&open_path).unwrap());
        manager::lock_global().set_path(open_id, Some(open_path.to_string_lossy().into_owned()));

        let mut excluded = HashSet::new();
        excluded.insert(t.0.join("skip.rs"));

        let query = WorkspaceQuery {
            root: &t.0,
            pattern: "hello",
            options: FindOptions::default(),
            include: "",
            exclude: "",
            max_results: 1000,
        };
        let summary = replace_in_workspace(&query, "salut", true, &excluded).unwrap();
        assert_eq!(summary.files_modified, 2);
        assert_eq!(summary.total_replacements, 3);
        assert_eq!(summary.modified_open_buffers, vec![open_id]);
        assert_eq!(manager::lock_global().text(open_id).unwrap(), "salut open");
        // Closed file updated atomically on disk.
        assert_eq!(
            std::fs::read_to_string(t.0.join("sub/b.rs")).unwrap(),
            "fn salut() {}\nsalut again"
        );
        // Excluded file stays untouched.
        assert_eq!(std::fs::read_to_string(t.0.join("skip.rs")).unwrap(), "hello skipped");
        manager::lock_global().close(open_id);
    }
}
