//! Foldable regions: bracket pairs spanning lines, multi-line block
//! comments, or (Python) indentation blocks.

use ropey::Rope;

use super::lexer;
use super::rules::{FoldStrategy, Rules};

/// Above this size a document gets no folding (big inputs stay smooth).
pub const MAX_FOLD_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldKind {
    Block = 0,
    Comment = 1,
}

/// Lines `start_line + 1 ..= end_line` are hidden when folded; the first
/// line stays visible (with a "⋯" marker). For brackets the closing line
/// stays visible too, as in VS Code: `end_line` is the line before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldRange {
    pub start_line: usize,
    pub end_line: usize,
    pub kind: FoldKind,
}

/// Every foldable region, sorted by first line; one per first line (the
/// largest).
pub fn fold_ranges(rope: &Rope, rules: &Rules) -> Vec<FoldRange> {
    let Some(folding) = &rules.folding else { return Vec::new() };
    if rope.len_bytes() > MAX_FOLD_BYTES {
        return Vec::new();
    }
    let min_span = folding.min_lines as usize - 1;
    let mut ranges = Vec::new();

    let lexed = lexer::lex(rope, rules, true);
    if folding.strategy == FoldStrategy::Brackets {
        let mut stack: Vec<(char, usize)> = Vec::new();
        for bracket in &lexed.brackets {
            if bracket.open {
                stack.push((bracket.ch, bracket.line));
                continue;
            }
            let Some(&(open, _)) = rules.brackets.iter().find(|(_, close)| *close == bracket.ch) else { continue };
            // Tolerate mismatches: unwind to the matching opener, if any.
            let Some(pos) = stack.iter().rposition(|(ch, _)| *ch == open) else { continue };
            let (_, open_line) = stack[pos];
            stack.truncate(pos);
            // At least one hidden line, and `min_lines` lines in the region
            // (first line through the line before the closer).
            if bracket.line >= open_line + 2 && bracket.line - open_line >= folding.min_lines as usize {
                ranges.push(FoldRange { start_line: open_line, end_line: bracket.line - 1, kind: FoldKind::Block });
            }
        }
    } else {
        ranges.extend(indent_ranges(rope, min_span));
    }
    if folding.block_comments {
        for &(start, end) in &lexed.block_comments {
            if end - start >= min_span {
                ranges.push(FoldRange { start_line: start, end_line: end, kind: FoldKind::Comment });
            }
        }
    }

    // One region per first line: the one reaching furthest.
    ranges.sort_by(|a, b| a.start_line.cmp(&b.start_line).then(b.end_line.cmp(&a.end_line)));
    ranges.dedup_by_key(|r| r.start_line);
    ranges
}

/// A line opens a region when the following non-blank lines are indented
/// deeper; trailing blank lines are not part of it. One pass with a stack
/// of open blocks (O(lines × depth)).
fn indent_ranges(rope: &Rope, min_span: usize) -> Vec<FoldRange> {
    let mut ranges = Vec::new();
    // (indent, first line, last non-blank line inside)
    let mut stack: Vec<(usize, usize, usize)> = Vec::new();
    let close = |entry: (usize, usize, usize), ranges: &mut Vec<FoldRange>| {
        let (_, start, last) = entry;
        if last > start && last - start >= min_span.max(1) {
            ranges.push(FoldRange { start_line: start, end_line: last, kind: FoldKind::Block });
        }
    };
    for (line_no, line) in rope.lines().enumerate() {
        let mut width = 0;
        let mut blank = true;
        for ch in line.chars() {
            match ch {
                ' ' => width += 1,
                '\t' => width += 4,
                '\n' | '\r' => break,
                _ => {
                    blank = false;
                    break;
                }
            }
        }
        if blank {
            continue;
        }
        while stack.last().is_some_and(|&(indent, _, _)| width <= indent) {
            let entry = stack.pop().unwrap();
            close(entry, &mut ranges);
        }
        for entry in stack.iter_mut() {
            entry.2 = line_no;
        }
        stack.push((width, line_no, line_no));
    }
    while let Some(entry) = stack.pop() {
        close(entry, &mut ranges);
    }
    ranges
}
