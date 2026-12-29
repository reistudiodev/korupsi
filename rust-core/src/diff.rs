//! Line diffs for the Source Control diff tab and plugin change reviews.
//!
//! Built for the editor's sizes (millions of lines): the text stays here,
//! the diff is `imara-diff`'s histogram algorithm (git's, after trimming
//! the common prefix and suffix), and the rows a view shows are described
//! by one `Block` per run of lines, not one entry per line. A view asks for
//! the few rows on screen (`rows`); staging part of a file writes the
//! result straight to a file (`apply`), so a big file never crosses the FFI
//! whole.
//!
//! Rows, in both layouts, are grouped in hunks as git shows them: a header,
//! then the changes with up to `CONTEXT` unchanged lines around them.
//!
//! Changed lines are named by a *change id*: a removed line `i` (0-based in
//! `before`) is `i`, an added line `j` is `before_len + j`. Selections are
//! ranges of change ids.

use std::ops::Range;
use std::path::Path;

use imara_diff::{Algorithm, Diff, InternedInput};

/// Unchanged lines shown around each change, as git does.
pub(crate) const CONTEXT: u32 = 3;

/// Bytes looked at for a NUL, as git does, to call a file binary.
const BINARY_PROBE: usize = 8000;

/// One side's text, split into lines that keep their "\n" (and the "\r" of
/// CRLF), so joining lines gives the bytes back exactly.
pub struct Text {
    bytes: Vec<u8>,
    /// Start of each line, then the end of the text.
    starts: Vec<usize>,
}

impl Text {
    pub fn new(bytes: Vec<u8>) -> Text {
        let mut starts = Vec::with_capacity(bytes.len() / 40 + 2);
        starts.push(0);
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        if starts.last() != Some(&bytes.len()) {
            starts.push(bytes.len());
        }
        Text { bytes, starts }
    }

    pub fn len(&self) -> u32 {
        (self.starts.len() - 1) as u32
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Line `i` with its line ending.
    pub fn line(&self, i: u32) -> &[u8] {
        let i = i as usize;
        &self.bytes[self.starts[i]..self.starts[i + 1]]
    }

    /// Line `i` without its line ending, for display.
    pub fn line_content(&self, i: u32) -> &[u8] {
        let mut line = self.line(i);
        if line.last() == Some(&b'\n') {
            line = &line[..line.len() - 1];
        }
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        line
    }

    fn lines(&self) -> impl Iterator<Item = &[u8]> {
        (0..self.len()).map(|i| self.line(i))
    }

    fn looks_binary(&self) -> bool {
        self.bytes[..self.bytes.len().min(BINARY_PROBE)].contains(&0)
    }

    /// Longest line in bytes, for the view's width.
    fn longest(&self) -> usize {
        self.starts.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0)
    }
}

/// A run of changed lines: `before` replaced by `after` (either may be empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub before: Range<u32>,
    pub after: Range<u32>,
}

/// Changes close enough to share their context, shown under one header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// Lines shown, context included.
    pub before: Range<u32>,
    pub after: Range<u32>,
    /// Indexes into `LineDiff::changes`.
    pub changes: Range<usize>,
    /// Row of the header in the unified and split layouts.
    pub unified_row: u64,
    pub split_row: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Unified,
    Split,
}

/// What one side of a row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RowKind {
    /// "@@ -a,b +c,d @@" (both sides of a split row).
    Header = 0,
    Context = 1,
    Removed = 2,
    Added = 3,
    /// Nothing: the shorter side of a split change.
    Empty = 4,
}

/// One side of a row: what it is and which line it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub kind: RowKind,
    /// 0-based line in its side (`before` for Context and Removed, `after`
    /// for Added); the hunk index for a Header.
    pub line: u32,
}

/// A row: `left` alone in the unified layout; `left` = before and `right`
/// = after in the split layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub left: Cell,
    pub right: Cell,
    pub hunk: u32,
}

/// A run of rows of one shape.
#[derive(Debug, Clone)]
enum BlockKind {
    Header,
    /// Unchanged lines from `before`/`after`.
    Context { before: u32, after: u32 },
    Removed { before: u32 },
    Added { after: u32 },
    /// Split layout: a change's removed lines beside its added lines.
    Pair { before: Range<u32>, after: Range<u32> },
}

#[derive(Debug, Clone)]
struct Block {
    first_row: u64,
    len: u64,
    hunk: u32,
    kind: BlockKind,
}

pub struct LineDiff {
    pub before: Text,
    pub after: Text,
    pub changes: Vec<Change>,
    pub hunks: Vec<Hunk>,
    pub binary: bool,
    unified: Vec<Block>,
    split: Vec<Block>,
    pub added: u64,
    pub removed: u64,
}

impl LineDiff {
    pub fn new(before: Vec<u8>, after: Vec<u8>) -> LineDiff {
        let before = Text::new(before);
        let after = Text::new(after);
        let binary = before.looks_binary() || after.looks_binary();
        let changes = if binary || before.bytes == after.bytes { Vec::new() } else { compute(&before, &after) };
        let added = changes.iter().map(|c| (c.after.end - c.after.start) as u64).sum();
        let removed = changes.iter().map(|c| (c.before.end - c.before.start) as u64).sum();
        let mut diff = LineDiff { before, after, changes, hunks: Vec::new(), binary, unified: Vec::new(), split: Vec::new(), added, removed };
        diff.build_hunks();
        diff
    }

    pub fn row_count(&self, layout: Layout) -> u64 {
        self.blocks(layout).last().map_or(0, |b| b.first_row + b.len)
    }

    /// Bytes in the longest line of either side.
    pub fn longest_line(&self) -> usize {
        self.before.longest().max(self.after.longest())
    }

    /// The change id of an added line `j`.
    pub fn added_id(&self, j: u32) -> u64 {
        self.before.len() as u64 + j as u64
    }

    fn blocks(&self, layout: Layout) -> &[Block] {
        match layout {
            Layout::Unified => &self.unified,
            Layout::Split => &self.split,
        }
    }

    /// Rows `start..start + count` (clamped).
    pub fn rows(&self, layout: Layout, start: u64, count: u64) -> Vec<Row> {
        let blocks = self.blocks(layout);
        let total = self.row_count(layout);
        let end = start.saturating_add(count).min(total);
        let mut out = Vec::with_capacity(end.saturating_sub(start) as usize);
        if start >= end {
            return out;
        }
        let mut b = blocks.partition_point(|b| b.first_row + b.len <= start);
        let mut row = start;
        while row < end && b < blocks.len() {
            let block = &blocks[b];
            let last = (block.first_row + block.len).min(end);
            while row < last {
                out.push(row_in(block, (row - block.first_row) as u32));
                row += 1;
            }
            b += 1;
        }
        out
    }

    /// The change ids of a hunk, as ranges.
    pub fn hunk_ids(&self, hunk: usize) -> Vec<Range<u64>> {
        let Some(h) = self.hunks.get(hunk) else { return Vec::new() };
        let mut ids = Vec::new();
        for c in &self.changes[h.changes.clone()] {
            if !c.before.is_empty() {
                ids.push(c.before.start as u64..c.before.end as u64);
            }
            if !c.after.is_empty() {
                ids.push(self.added_id(c.after.start)..self.added_id(c.after.end));
            }
        }
        ids
    }

    /// Every change id, as ranges.
    pub fn all_ids(&self) -> Vec<Range<u64>> {
        (0..self.hunks.len()).flat_map(|h| self.hunk_ids(h)).collect()
    }

    /// `before` with only the `selected` changed lines applied: a selected
    /// removal removes its line, a selected addition adds its line, and
    /// the rest of `before` stays. With `invert`, every change except the
    /// selected ones is applied (what unstaging or discarding the selected
    /// lines leaves).
    pub fn apply(&self, selected: &[Range<u64>], invert: bool) -> Vec<u8> {
        let mut ranges: Vec<Range<u64>> = selected.iter().filter(|r| r.start < r.end).cloned().collect();
        ranges.sort_by_key(|r| r.start);
        let picked = |id: u64| {
            let i = ranges.partition_point(|r| r.end <= id);
            (i < ranges.len() && ranges[i].start <= id) != invert
        };
        let mut out = Vec::with_capacity(self.before.bytes.len().max(self.after.bytes.len()));
        let mut at = 0u32; // next `before` line
        for c in &self.changes {
            out.extend_from_slice(self.span(&self.before, at..c.before.start));
            // Removed lines that aren't removed stay, in place; then the
            // added lines that are added.
            for i in c.before.clone() {
                if !picked(i as u64) {
                    out.extend_from_slice(self.before.line(i));
                }
            }
            for j in c.after.clone() {
                if picked(self.added_id(j)) {
                    out.extend_from_slice(self.after.line(j));
                }
            }
            at = c.before.end;
        }
        out.extend_from_slice(self.span(&self.before, at..self.before.len()));
        out
    }

    fn span<'t>(&self, text: &'t Text, lines: Range<u32>) -> &'t [u8] {
        if lines.start >= lines.end {
            return &[];
        }
        &text.bytes[text.starts[lines.start as usize]..text.starts[lines.end as usize]]
    }

    /// Groups changes into hunks (changes whose context overlaps share
    /// one, as git does) and lays out the rows of both layouts.
    fn build_hunks(&mut self) {
        let (bn, an) = (self.before.len(), self.after.len());
        let mut groups: Vec<Range<usize>> = Vec::new();
        for (i, c) in self.changes.iter().enumerate() {
            if let Some(last) = groups.last_mut() {
                let prev = &self.changes[last.end - 1];
                if c.before.start - prev.before.end <= 2 * CONTEXT {
                    last.end = i + 1;
                    continue;
                }
            }
            groups.push(i..i + 1);
        }
        let (mut urow, mut srow) = (0u64, 0u64);
        for (h, group) in groups.into_iter().enumerate() {
            let h32 = h as u32;
            let first = &self.changes[group.start];
            let last = &self.changes[group.end - 1];
            let before = first.before.start.saturating_sub(CONTEXT)..(last.before.end + CONTEXT).min(bn);
            let lead = first.before.start - before.start;
            let after = first.after.start - lead..(last.after.end + (before.end - last.before.end)).min(an);
            self.hunks.push(Hunk { before: before.clone(), after, changes: group.clone(), unified_row: urow, split_row: srow });

            push(&mut self.unified, &mut urow, h32, 1, BlockKind::Header);
            push(&mut self.split, &mut srow, h32, 1, BlockKind::Header);
            let (mut b, mut a) = (before.start, first.after.start - lead);
            for c in &self.changes[group] {
                let same = c.before.start - b;
                for blocks in [(&mut self.unified, &mut urow), (&mut self.split, &mut srow)] {
                    push(blocks.0, blocks.1, h32, same as u64, BlockKind::Context { before: b, after: a });
                }
                let (rm, ad) = (c.before.end - c.before.start, c.after.end - c.after.start);
                push(&mut self.unified, &mut urow, h32, rm as u64, BlockKind::Removed { before: c.before.start });
                push(&mut self.unified, &mut urow, h32, ad as u64, BlockKind::Added { after: c.after.start });
                push(&mut self.split, &mut srow, h32, rm.max(ad) as u64, BlockKind::Pair { before: c.before.clone(), after: c.after.clone() });
                b = c.before.end;
                a = c.after.end;
            }
            let trail = before.end - b;
            for blocks in [(&mut self.unified, &mut urow), (&mut self.split, &mut srow)] {
                push(blocks.0, blocks.1, h32, trail as u64, BlockKind::Context { before: b, after: a });
            }
        }
    }
}

fn push(blocks: &mut Vec<Block>, row: &mut u64, hunk: u32, len: u64, kind: BlockKind) {
    if len == 0 {
        return;
    }
    blocks.push(Block { first_row: *row, len, hunk, kind });
    *row += len;
}

fn row_in(block: &Block, k: u32) -> Row {
    let cell = |kind, line| Cell { kind, line };
    let empty = cell(RowKind::Empty, 0);
    let (left, right) = match &block.kind {
        BlockKind::Header => (cell(RowKind::Header, block.hunk), cell(RowKind::Header, block.hunk)),
        BlockKind::Context { before, after } => (cell(RowKind::Context, before + k), cell(RowKind::Context, after + k)),
        BlockKind::Removed { before } => (cell(RowKind::Removed, before + k), empty),
        BlockKind::Added { after } => (cell(RowKind::Added, after + k), empty),
        BlockKind::Pair { before, after } => (
            if before.start + k < before.end { cell(RowKind::Removed, before.start + k) } else { empty },
            if after.start + k < after.end { cell(RowKind::Added, after.start + k) } else { empty },
        ),
    };
    Row { left, right, hunk: block.hunk }
}

/// The runs of changed lines, with git's slider heuristic (a moved blank
/// line or brace lands where a person would put it).
fn compute(before: &Text, after: &Text) -> Vec<Change> {
    let mut input: InternedInput<&[u8]> = InternedInput::default();
    input.reserve(before.len(), after.len());
    input.update_before(before.lines());
    input.update_after(after.lines());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    diff.hunks().map(|h| Change { before: h.before, after: h.after }).collect()
}

/// Writes next to `path`, then renames over it, keeping its permissions
/// (an executable stays executable).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = dir.join(format!(".{name}.korupsi-{}", std::process::id()));
    std::fs::write(&temp, bytes)?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&temp, meta.permissions());
    }
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diff(a: &str, b: &str) -> LineDiff {
        LineDiff::new(a.as_bytes().to_vec(), b.as_bytes().to_vec())
    }

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    /// Unified rows as "kind:line" for compact asserts.
    fn shape(d: &LineDiff, layout: Layout) -> Vec<String> {
        d.rows(layout, 0, u64::MAX)
            .iter()
            .map(|r| {
                let c = |c: Cell| match c.kind {
                    RowKind::Header => "H".to_string(),
                    RowKind::Context => format!("={}", c.line),
                    RowKind::Removed => format!("-{}", c.line),
                    RowKind::Added => format!("+{}", c.line),
                    RowKind::Empty => ".".to_string(),
                };
                match layout {
                    Layout::Unified => c(r.left),
                    Layout::Split => format!("{}|{}", c(r.left), c(r.right)),
                }
            })
            .collect()
    }

    #[test]
    fn all_or_nothing_gives_either_side_back() {
        let d = diff("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
        assert_eq!(text(d.apply(&[], false)), "a\nb\nc\nd\n");
        assert_eq!(text(d.apply(&d.all_ids(), false)), "a\nB\nc\nd\ne\n");
        assert_eq!(text(d.apply(&[], true)), "a\nB\nc\nd\ne\n");
        assert_eq!((d.added, d.removed), (2, 1));
    }

    #[test]
    fn only_the_selected_lines() {
        let d = diff("a\nb\nc\nd\n", "a\nB\nc\nd\ne\n");
        let e = d.added_id(4);
        assert_eq!(text(d.apply(std::slice::from_ref(&(e..e + 1)), false)), "a\nb\nc\nd\ne\n");
        // Half a replacement: "b" removed, "B" not added.
        assert_eq!(text(d.apply(std::slice::from_ref(&(1..2)), false)), "a\nc\nd\n");
        // Everything but "e": what discarding "e" leaves.
        assert_eq!(text(d.apply(std::slice::from_ref(&(e..e + 1)), true)), "a\nB\nc\nd\n");
    }

    #[test]
    fn rows_of_both_layouts() {
        let d = diff("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(shape(&d, Layout::Unified), ["H", "=0", "-1", "+1", "=2", "+3"]);
        assert_eq!(shape(&d, Layout::Split), ["H|H", "=0|=0", "-1|+1", "=2|=2", ".|+3"]);
        // A window of rows starts mid-block.
        let window: Vec<_> = d.rows(Layout::Unified, 2, 2).iter().map(|r| r.left.kind).collect();
        assert_eq!(window, [RowKind::Removed, RowKind::Added]);
    }

    #[test]
    fn far_apart_changes_are_separate_hunks() {
        let lines: Vec<String> = (1..=30).map(|n| format!("line {n}\n")).collect();
        let mut edited = lines.clone();
        edited[1] = "changed 2\n".into();
        edited[27] = "changed 28\n".into();
        let d = diff(&lines.concat(), &edited.concat());
        assert_eq!(d.hunks.len(), 2);
        assert_eq!((d.hunks[0].before.clone(), d.hunks[0].after.clone()), (0..5, 0..5));
        assert_eq!(d.hunks[1].unified_row, 7, "header, 1 + 3 context, -, +, … then the second header");
        // Staging only the first hunk.
        let mut expected = lines.clone();
        expected[1] = "changed 2\n".into();
        assert_eq!(text(d.apply(&d.hunk_ids(0), false)), expected.concat());
    }

    #[test]
    fn one_change_in_a_huge_file_is_one_small_hunk() {
        let n = 2_000_000;
        let mut a = String::with_capacity(n * 16);
        for i in 0..n {
            a.push_str(&format!("let line{i} = {i}\n"));
        }
        let b = a.replacen("let line1000000 = ", "let LINE1000000 = ", 1);
        let t = std::time::Instant::now();
        let d = diff(&a, &b);
        let took = t.elapsed();
        assert_eq!((d.added, d.removed), (1, 1));
        assert_eq!(d.row_count(Layout::Unified), 9);
        eprintln!("2M lines, 1 change: {took:?}");
    }

    #[test]
    fn line_endings_and_a_missing_last_newline_survive() {
        let d = diff("x\r\ny\r\n", "x\r\nY\r\n");
        assert_eq!(text(d.apply(&d.all_ids(), false)), "x\r\nY\r\n");
        assert_eq!(d.before.line_content(1), b"y");
        let eof = diff("a", "a\nb\n");
        assert_eq!((eof.removed, eof.added), (1, 2), "\"a\" without its newline is a change");
        assert_eq!(text(eof.apply(&eof.all_ids(), false)), "a\nb\n");
    }

    #[test]
    fn binary_and_unchanged() {
        let bin = LineDiff::new(vec![0x89, b'P', 0, 1], vec![0x89, b'P', 0, 2]);
        assert!(bin.binary);
        assert!(bin.hunks.is_empty());
        let same = diff("a\n", "a\n");
        assert_eq!(same.row_count(Layout::Unified), 0);
        let new_file = diff("", "a\nb\n");
        assert_eq!(shape(&new_file, Layout::Unified), ["H", "+0", "+1"]);
    }
}
