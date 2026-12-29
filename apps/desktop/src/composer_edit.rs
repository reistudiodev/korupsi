//! Markdown help while typing in the plugin composer: a new
//! line goes on with the list it's in, Tab and ⇧Tab move a list item in
//! and out, and a code fence that's opened gets its closing one. Offsets
//! are bytes, as Slint's `TextInput` keeps them.

/// The text after an edit, and where the cursor goes.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub text: String,
    pub cursor: usize,
}

/// The line the cursor is on: (its start, its end).
fn line_at(text: &str, cursor: usize) -> (usize, usize) {
    let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
    (start, end)
}

/// A list item's indent, marker ("- ", "* ", "3. ", "- [ ] ") and text.
fn list_item(line: &str) -> Option<(&str, String, &str)> {
    let body = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - body.len()];
    for bullet in ["- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "- ", "* ", "+ "] {
        if let Some(rest) = body.strip_prefix(bullet) {
            return Some((indent, bullet.to_owned(), rest));
        }
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && digits < 10 {
        let rest = &body[digits..];
        for sep in [". ", ") "] {
            if let Some(text) = rest.strip_prefix(sep) {
                return Some((indent, format!("{}{sep}", &body[..digits]), text));
            }
        }
    }
    None
}

/// The marker the next item gets: numbers count up, ticked boxes start empty.
fn next_marker(marker: &str) -> String {
    let digits: String = marker.chars().take_while(char::is_ascii_digit).collect();
    match digits.parse::<u64>() {
        Ok(n) => format!("{}{}", n + 1, &marker[digits.len()..]),
        Err(_) => marker.replace("[x]", "[ ]").replace("[X]", "[ ]"),
    }
}

/// A new line typed at `cursor` (⇧↩, or ↩ when ⌘↩ sends): `None` leaves it
/// to the field.
pub fn newline(text: &str, cursor: usize) -> Option<Edit> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let (start, end) = line_at(text, cursor);
    if cursor != end {
        return None;
    }
    let line = &text[start..end];
    // An opening fence: the closing one comes with it.
    if line.trim_start().starts_with("```") && text[..start].matches("```").count().is_multiple_of(2) && !text[end..].contains("```") {
        let indent = &line[..line.len() - line.trim_start().len()];
        let insert = format!("\n{indent}\n{indent}```");
        return Some(Edit { text: format!("{}{insert}{}", &text[..cursor], &text[cursor..]), cursor: cursor + 1 + indent.len() });
    }
    let (indent, marker, rest) = list_item(line)?;
    if rest.trim().is_empty() {
        // An empty item ends the list: its marker goes.
        return Some(Edit { text: format!("{}{}", &text[..start], &text[end..]), cursor: start });
    }
    let insert = format!("\n{indent}{}", next_marker(&marker));
    Some(Edit { text: format!("{}{insert}{}", &text[..cursor], &text[cursor..]), cursor: cursor + insert.len() })
}

/// Tab (or ⇧Tab, `out`) on a list item: two spaces in, or out. `None`
/// when the line isn't one.
pub fn indent(text: &str, cursor: usize, out: bool) -> Option<Edit> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let (start, end) = line_at(text, cursor);
    let line = &text[start..end];
    list_item(line)?;
    if out {
        let cut = if line.starts_with('\t') { 1 } else { line.chars().take(2).take_while(|c| *c == ' ').count() };
        if cut == 0 {
            return None;
        }
        return Some(Edit { text: format!("{}{}", &text[..start], &text[start + cut..]), cursor: cursor.saturating_sub(cut).max(start) });
    }
    Some(Edit { text: format!("{}  {}", &text[..start], &text[start..]), cursor: cursor + 2 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_end(text: &str) -> Option<Edit> {
        newline(text, text.len())
    }

    #[test]
    fn lists_go_on_and_end_on_an_empty_item() {
        assert_eq!(at_end("Todo:\n- milk").unwrap().text, "Todo:\n- milk\n- ");
        assert_eq!(at_end("  * a").unwrap().text, "  * a\n  * ");
        assert_eq!(at_end("1. one").unwrap(), Edit { text: "1. one\n2. ".into(), cursor: 10 });
        assert_eq!(at_end("- [x] done").unwrap().text, "- [x] done\n- [ ] ");
        assert_eq!(at_end("a\n- ").unwrap(), Edit { text: "a\n".into(), cursor: 2 });
        assert_eq!(at_end("plain"), None);
        assert_eq!(newline("- milk", 3), None, "only at the end of the line");
    }

    #[test]
    fn an_opened_fence_gets_its_close() {
        let e = at_end("Look:\n```rust").unwrap();
        assert_eq!(e.text, "Look:\n```rust\n\n```");
        assert_eq!(e.cursor, "Look:\n```rust\n".len());
        assert_eq!(at_end("```\ncode\n```"), None, "a closing fence is just a line");
    }

    #[test]
    fn tab_moves_list_items_only() {
        assert_eq!(indent("- a", 3, false).unwrap(), Edit { text: "  - a".into(), cursor: 5 });
        assert_eq!(indent("x\n  - a", 7, true).unwrap(), Edit { text: "x\n- a".into(), cursor: 5 });
        assert_eq!(indent("- a", 3, true), None);
        assert_eq!(indent("plain", 2, false), None);
    }
}
