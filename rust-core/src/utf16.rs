//! UTF-16 <-> UTF-8 offset conversion.
//!
//! NSTextView/NSString report edit ranges in UTF-16 code units; ropey is
//! byte/char-indexed. ropey 1.6 ships the primitives we need
//! (`len_utf16_cu`, `char_to_utf16_cu`, `utf16_cu_to_char`, `byte_to_char`,
//! `char_to_byte`) — all O(log N) — so this module is just thin clamped
//! wrappers that keep the FFI panic-free.

use ropey::Rope;

/// UTF-16 code-unit offset -> UTF-8 byte offset, clamped to the end of the
/// text. Mid-surrogate offsets clamp down to the start of the char they
/// belong to (ropey's `utf16_cu_to_char` semantics), so an edit range can
/// never split a char in half.
pub(crate) fn utf16_to_byte(rope: &Rope, offset: u64) -> usize {
    let cu = (offset as usize).min(rope.len_utf16_cu());
    rope.char_to_byte(rope.utf16_cu_to_char(cu))
}

/// UTF-8 byte offset -> UTF-16 code-unit offset, clamped to the end of the
/// text. Mid-char byte offsets map to the containing char (ropey's
/// `byte_to_char` semantics).
pub(crate) fn byte_to_utf16(rope: &Rope, offset: u64) -> u64 {
    let byte = (offset as usize).min(rope.len_bytes());
    rope.char_to_utf16_cu(rope.byte_to_char(byte)) as u64
}

/// UTF-16 code-unit offset -> 0-based line index, clamped. A one-past-the-end
/// offset maps to the last line index (ropey's `char_to_line` semantics) —
/// for text ending in `\n` that is the trailing empty line, which keeps the
/// ruler's `utf16_to_line(offset) + 1` formula uniform for every line
/// fragment including the extra line fragment. O(log N).
pub(crate) fn utf16_to_line(rope: &Rope, offset: u64) -> usize {
    let cu = (offset as usize).min(rope.len_utf16_cu());
    rope.try_utf16_cu_to_char(cu)
        .and_then(|c| rope.try_char_to_line(c))
        .unwrap_or_else(|_| rope.len_lines().saturating_sub(1))
}

/// 0-based line index -> UTF-16 code-unit offset of that line's first char,
/// clamped to the last line. O(log N) — the virtualized renderer's
/// line-boundary query (`line_to_char` + `char_to_utf16_cu`).
pub(crate) fn line_to_utf16(rope: &Rope, line: u64) -> u64 {
    let line = (line as usize).min(rope.len_lines().saturating_sub(1));
    match rope.try_line_to_char(line) {
        Ok(c) => rope.char_to_utf16_cu(c) as u64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rope(text: &str) -> Rope {
        Rope::from_str(text)
    }

    #[test]
    fn round_trips_every_char_boundary() {
        let text = "abc\r\n日本語🎌🇮🇩e\u{301}끝\ttab\nlast";
        let rope = rope(text);
        for c in 0..=rope.len_chars() {
            let byte = rope.char_to_byte(c);
            let u16 = byte_to_utf16(&rope, byte as u64);
            assert_eq!(utf16_to_byte(&rope, u16), byte, "char {c}");
        }
    }

    #[test]
    fn mid_surrogate_clamps_to_char_start() {
        // 🎌 (U+1F38C) is two UTF-16 units and four UTF-8 bytes.
        let rope = rope("a🎌b");
        let emoji_byte = rope.char_to_byte(1);
        let second_half = byte_to_utf16(&rope, emoji_byte as u64) + 1;
        assert_eq!(utf16_to_byte(&rope, second_half), emoji_byte);
    }

    #[test]
    fn mid_char_byte_maps_to_containing_char() {
        let rope = rope("a🎌b");
        let emoji_byte = rope.char_to_byte(1);
        assert_eq!(
            byte_to_utf16(&rope, (emoji_byte + 2) as u64),
            byte_to_utf16(&rope, emoji_byte as u64)
        );
    }

    #[test]
    fn offsets_clamp_to_ends() {
        let rope = rope("héllo");
        let total = byte_to_utf16(&rope, rope.len_bytes() as u64);
        assert_eq!(utf16_to_byte(&rope, total + 100), rope.len_bytes());
        assert_eq!(utf16_to_byte(&rope, 0), 0);
        assert_eq!(byte_to_utf16(&rope, rope.len_bytes() as u64 + 100), total);
    }

    #[test]
    fn empty_rope() {
        let rope = rope("");
        assert_eq!(utf16_to_byte(&rope, 0), 0);
        assert_eq!(byte_to_utf16(&rope, 0), 0);
    }

    #[test]
    fn line_of_utf16_offsets() {
        // "ab\ncd\n" -> lines: "ab\n" (0), "cd\n" (1), "" trailing (2).
        let rope = rope("ab\ncd\n");
        let at = |s: &str| {
            let ch = rope.byte_to_char(s.len());
            rope.char_to_utf16_cu(ch) as u64
        };
        assert_eq!(utf16_to_line(&rope, 0), 0);
        assert_eq!(utf16_to_line(&rope, at("ab")), 0); // \n belongs to line 0
        assert_eq!(utf16_to_line(&rope, at("ab\n")), 1); // "cd\n" is line 1
        assert_eq!(utf16_to_line(&rope, at("ab\ncd")), 1); // \n belongs to line 1
        assert_eq!(utf16_to_line(&rope, at("ab\ncd\n")), 2); // past-end -> trailing empty
    }

    #[test]
    fn line_of_utf16_no_trailing_newline() {
        let rope = rope("ab\ncd");
        assert_eq!(utf16_to_line(&rope, rope.len_utf16_cu() as u64), 1);
    }

    #[test]
    fn line_of_utf16_crlf_and_empty_lines() {
        // "a\r\n\r\nb" -> lines: "a\r\n" (0), empty "\r\n" (1), "b" (2).
        let rope = rope("a\r\n\r\nb");
        let at = |s: &str| {
            let ch = rope.byte_to_char(s.len());
            rope.char_to_utf16_cu(ch) as u64
        };
        assert_eq!(utf16_to_line(&rope, at("a")), 0);
        assert_eq!(utf16_to_line(&rope, at("a\r\n")), 1); // the empty line's \r
        assert_eq!(utf16_to_line(&rope, at("a\r\n\r\n")), 2);
    }

    #[test]
    fn line_of_utf16_with_emoji() {
        let rope = rope("🎌\nx");
        assert_eq!(utf16_to_line(&rope, 0), 0);
        assert_eq!(utf16_to_line(&rope, 2), 0); // the \n, 2 units after the emoji
        assert_eq!(utf16_to_line(&rope, 3), 1); // 'x'
    }

    #[test]
    fn line_of_utf16_clamps_and_empty() {
        let r = rope("ab");
        assert_eq!(utf16_to_line(&r, 99), 0);
        let empty = rope("");
        assert_eq!(utf16_to_line(&empty, 0), 0);
        assert_eq!(utf16_to_line(&empty, 99), 0);
    }
}
