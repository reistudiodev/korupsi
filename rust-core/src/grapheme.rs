//! Grapheme cluster boundaries over a rope.
//!
//! The editor moves the caret and deletes by *user-perceived character*,
//! not by Unicode scalar: 🇮🇩 (two scalars), 👨‍👩‍👧 (five, joined by ZWJ),
//! `e` + combining acute, a Hangul syllable from jamo, CRLF. The cursor
//! walks ropey's chunks so a cluster that straddles a chunk boundary is
//! still found — the pattern from ropey's documentation.

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// Byte offset of the first boundary after `byte` (the end of text if none).
/// `byte` must be on a char boundary.
pub(crate) fn next_boundary(rope: &Rope, byte: usize) -> usize {
    let len = rope.len_bytes();
    if byte >= len {
        return len;
    }
    let (mut chunk, mut chunk_start, _, _) = rope.chunk_at_byte(byte);
    let mut cursor = GraphemeCursor::new(byte, len, true);
    loop {
        match cursor.next_boundary(chunk, chunk_start) {
            Ok(None) => return len,
            Ok(Some(n)) => return n,
            Err(GraphemeIncomplete::NextChunk) => {
                chunk_start += chunk.len();
                chunk = rope.chunk_at_byte(chunk_start).0;
            }
            Err(GraphemeIncomplete::PreContext(n)) => {
                let (ctx, ctx_start, _, _) = rope.chunk_at_byte(n - 1);
                cursor.provide_context(ctx, ctx_start);
            }
            // Not produced by next_boundary; never panic across the FFI.
            Err(_) => return rope.char_to_byte(rope.byte_to_char(byte) + 1),
        }
    }
}

/// Byte offset of the last boundary before `byte` (0 if none).
/// `byte` must be on a char boundary.
pub(crate) fn prev_boundary(rope: &Rope, byte: usize) -> usize {
    if byte == 0 {
        return 0;
    }
    let byte = byte.min(rope.len_bytes());
    let (mut chunk, mut chunk_start, _, _) = rope.chunk_at_byte(byte);
    let mut cursor = GraphemeCursor::new(byte, rope.len_bytes(), true);
    loop {
        match cursor.prev_boundary(chunk, chunk_start) {
            Ok(None) => return 0,
            Ok(Some(n)) => return n,
            Err(GraphemeIncomplete::PrevChunk) => {
                let (prev, prev_start, _, _) = rope.chunk_at_byte(chunk_start - 1);
                chunk = prev;
                chunk_start = prev_start;
            }
            Err(GraphemeIncomplete::PreContext(n)) => {
                let (ctx, ctx_start, _, _) = rope.chunk_at_byte(n - 1);
                cursor.provide_context(ctx, ctx_start);
            }
            Err(_) => return rope.char_to_byte(rope.byte_to_char(byte) - 1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every boundary walking forward, then backward, as byte offsets.
    fn walk(text: &str) -> (Vec<usize>, Vec<usize>) {
        let rope = Rope::from_str(text);
        let mut forward = vec![0];
        while *forward.last().unwrap() < text.len() {
            forward.push(next_boundary(&rope, *forward.last().unwrap()));
        }
        let mut backward = vec![text.len()];
        while *backward.last().unwrap() > 0 {
            backward.push(prev_boundary(&rope, *backward.last().unwrap()));
        }
        backward.reverse();
        (forward, backward)
    }

    fn clusters(text: &str) -> Vec<&str> {
        let (forward, backward) = walk(text);
        assert_eq!(forward, backward, "forward and backward walks disagree");
        forward.windows(2).map(|w| &text[w[0]..w[1]]).collect()
    }

    #[test]
    fn clusters_are_user_perceived_characters() {
        assert_eq!(clusters("a🇮🇩b"), ["a", "🇮🇩", "b"]);
        assert_eq!(clusters("👨‍👩‍👧!"), ["👨‍👩‍👧", "!"]);
        assert_eq!(clusters("e\u{301}x"), ["e\u{301}", "x"]);
        assert_eq!(clusters("\u{1112}\u{1161}\u{11AB}"), ["\u{1112}\u{1161}\u{11AB}"]); // 한 as jamo
        // Unicode 15.1 keeps a Devanagari conjunct together (Swift agrees).
        assert_eq!(clusters("नमस्ते"), ["न", "म", "स्ते"]);
        assert_eq!(clusters("a\r\nb"), ["a", "\r\n", "b"]);
        assert_eq!(clusters("مرحبا"), ["م", "ر", "ح", "ب", "ا"]);
        assert_eq!(clusters("日本語"), ["日", "本", "語"]);
    }

    #[test]
    fn ends_and_empty() {
        let empty = Rope::from_str("");
        assert_eq!(next_boundary(&empty, 0), 0);
        assert_eq!(prev_boundary(&empty, 0), 0);
        let r = Rope::from_str("ab");
        assert_eq!(next_boundary(&r, 2), 2);
        assert_eq!(next_boundary(&r, 99), 2);
        assert_eq!(prev_boundary(&r, 0), 0);
        assert_eq!(prev_boundary(&r, 99), 1);
    }

    #[test]
    fn clusters_across_rope_chunk_boundaries() {
        // Long enough to span many ropey chunks (~1 KiB each); every flag and
        // family emoji must still come out whole, wherever chunks split.
        let unit = "ab🇮🇩👨‍👩‍👧e\u{301}\r\n";
        let text = unit.repeat(400);
        let got = clusters(&text);
        let expected: Vec<&str> = std::iter::repeat(["a", "b", "🇮🇩", "👨‍👩‍👧", "e\u{301}", "\r\n"])
            .take(400)
            .flatten()
            .collect();
        assert_eq!(got, expected);
        assert!(Rope::from_str(&text).chunks().count() > 4, "test must cross chunks");
    }
}
