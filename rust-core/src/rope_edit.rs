//! The one edit between two versions of a text: what changed from the
//! first byte that differs to the last. Syntax trees (tree-sitter's
//! `InputEdit`) and language servers (incremental `didChange`) take their
//! edits from this, so every way the text changed (typing, undo, reload,
//! another pane, a plugin) is covered without each one reporting it.

use ropey::Rope;

/// `old[start..old_end]` became `new[start..new_end]` (bytes, on char
/// boundaries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RopeEdit {
    pub start: usize,
    pub old_end: usize,
    pub new_end: usize,
}

/// The edit turning `old` into `new`; `None` when they're the same.
pub fn between(old: &Rope, new: &Rope) -> Option<RopeEdit> {
    let (old_len, new_len) = (old.len_bytes(), new.len_bytes());
    // Whole chunks first: an edit leaves the rope's other leaves as they
    // were, so only the changed one is compared byte by byte.
    let mut prefix = 0;
    for (x, y) in old.chunks().zip(new.chunks()) {
        if x != y {
            break;
        }
        prefix += x.len();
    }
    prefix += old.bytes_at(prefix).zip(new.bytes_at(prefix)).take_while(|(a, b)| a == b).count();
    if prefix == old_len && prefix == new_len {
        return None;
    }
    // Back to the start of a char ("é" and "ê" share their first byte).
    prefix = old.char_to_byte(old.byte_to_char(prefix));
    let most = old_len.min(new_len) - prefix;
    let mut suffix = 0;
    let (mut a, mut b) = (old.chunks_at_byte(old_len).0, new.chunks_at_byte(new_len).0);
    while let (Some(x), Some(y)) = (a.prev(), b.prev()) {
        if x != y || suffix + x.len() > most {
            break;
        }
        suffix += x.len();
    }
    let (mut a, mut b) = (old.bytes_at(old_len - suffix), new.bytes_at(new_len - suffix));
    while suffix < most {
        match (a.prev(), b.prev()) {
            (Some(x), Some(y)) if x == y => suffix += 1,
            _ => break,
        }
    }
    // And the end on a char's start too (the same in both: those bytes match).
    let mut old_end = old_len - suffix;
    let c = old.byte_to_char(old_end);
    if old.char_to_byte(c) != old_end {
        let up = old.char_to_byte(c + 1) - old_end;
        old_end += up;
        suffix -= up;
    }
    Some(RopeEdit { start: prefix, old_end, new_end: new_len - suffix })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(a: &str, b: &str) -> Option<(usize, usize, usize)> {
        between(&Rope::from_str(a), &Rope::from_str(b)).map(|e| (e.start, e.old_end, e.new_end))
    }

    #[test]
    fn finds_the_changed_span() {
        assert_eq!(edit("abc\ndef\n", "abc\ndXef\n"), Some((5, 5, 6)));
        assert_eq!(edit("same", "same"), None);
        assert_eq!(edit("aaa", "aa"), Some((2, 3, 2)));
        assert_eq!(edit("é", "ê"), Some((0, 2, 2)), "whole chars");
        assert_eq!(edit("xé", "xè"), Some((1, 3, 3)));
        assert_eq!(edit("ab", "aéb"), Some((1, 1, 3)));

        // A big text (many leaves), edited in the middle and at the start.
        let big: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
        let old = Rope::from_str(&big);
        let mut new = old.clone();
        let at = old.line_to_char(10_000);
        new.insert(at, "NEW");
        let byte = old.char_to_byte(at);
        let e = between(&old, &new).unwrap();
        assert_eq!((e.start, e.old_end, e.new_end), (byte, byte, byte + 3));
        new.remove(at..at + 3);
        new.remove(0..1);
        let e = between(&old, &new).unwrap();
        assert_eq!((e.start, e.old_end, e.new_end), (0, 1, 0));
    }
}
