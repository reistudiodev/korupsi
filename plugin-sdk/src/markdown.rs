//! A Markdown reply as native blocks. SwiftUI's `Text` handles inline
//! Markdown (bold, code, links) but not headings, lists, tables or fenced
//! code, so the reply is split here and each block becomes its own node.
//! Built to cope with half-streamed text: an unfinished fence or table
//! still renders.

use crate::view::*;

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(String),
    Heading(String),
    /// `marker`: "•" for bullets, "1." for numbered items. `depth`: nesting.
    Item { marker: String, text: String, depth: usize },
    Code(String),
    Table { header: Vec<String>, rows: Vec<Vec<String>> },
    Quote(String),
    Rule,
}

pub fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut quote: Vec<&str> = Vec::new();
    let mut table: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;

    fn flush(paragraph: &mut Vec<&str>, quote: &mut Vec<&str>, table: &mut Vec<&str>, out: &mut Vec<Block>) {
        if !paragraph.is_empty() {
            out.push(Block::Paragraph(paragraph.join("\n")));
            paragraph.clear();
        }
        if !quote.is_empty() {
            out.push(Block::Quote(quote.join("\n")));
            quote.clear();
        }
        if !table.is_empty() {
            out.extend(table_block(table));
            table.clear();
        }
    }

    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            match code.take() {
                Some(lines) => out.push(Block::Code(lines.join("\n"))),
                None => {
                    flush(&mut paragraph, &mut quote, &mut table, &mut out);
                    code = Some(Vec::new());
                }
            }
            continue;
        }
        if let Some(lines) = code.as_mut() {
            lines.push(line);
            continue;
        }
        if trimmed.starts_with('|') {
            if table.is_empty() {
                flush(&mut paragraph, &mut quote, &mut table, &mut out);
            }
            table.push(trimmed);
            continue;
        }
        if !table.is_empty() {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
        }
        if let Some(q) = trimmed.strip_prefix('>') {
            if !paragraph.is_empty() {
                flush(&mut paragraph, &mut quote, &mut table, &mut out);
            }
            quote.push(q.strip_prefix(' ').unwrap_or(q));
            continue;
        }
        if !quote.is_empty() {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
        } else if is_rule(trimmed) {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
            out.push(Block::Rule);
        } else if let Some(heading) = trimmed.strip_prefix('#') {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
            out.push(Block::Heading(heading.trim_start_matches('#').trim().to_string()));
        } else if let Some((marker, item)) = list_item(trimmed) {
            flush(&mut paragraph, &mut quote, &mut table, &mut out);
            let depth = (line.len() - trimmed.len()) / 2;
            out.push(Block::Item { marker, text: item.to_string(), depth });
        } else {
            paragraph.push(trimmed);
        }
    }
    flush(&mut paragraph, &mut quote, &mut table, &mut out);
    // An unclosed fence (still streaming) is shown as code so far.
    if let Some(lines) = code {
        out.push(Block::Code(lines.join("\n")));
    }
    out
}

/// "- x", "* x", "+ x" → "•"; "1. x", "2) x" → "1.".
fn list_item(line: &str) -> Option<(String, &str)> {
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(prefix) {
            return Some(("•".into(), rest));
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 {
        let rest = line[digits..].strip_prefix(". ").or_else(|| line[digits..].strip_prefix(") "))?;
        return Some((format!("{}.", &line[..digits]), rest));
    }
    None
}

/// "---", "***", "___" (three or more, spaces allowed).
fn is_rule(line: &str) -> bool {
    let chars: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3 && ["-", "*", "_"].iter().any(|m| chars.iter().all(|c| c.to_string() == *m))
}

/// `| a | b |` → ["a", "b"]. Pipes escaped as `\|` stay in the cell.
fn cells(line: &str) -> Vec<String> {
    let inner = line.trim().trim_start_matches('|');
    let inner = inner.strip_suffix('|').filter(|s| !s.ends_with('\\')).unwrap_or(inner);
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.next_if_eq(&'|').is_some() => cell.push('|'),
            '|' => out.push(std::mem::take(&mut cell)),
            _ => cell.push(c),
        }
    }
    out.push(cell);
    out.into_iter().map(|c| c.trim().to_string()).collect()
}

/// `|---|:--:|` under the header row.
fn is_separator(line: &str) -> bool {
    let c = cells(line);
    !c.is_empty() && c.iter().all(|cell| !cell.is_empty() && cell.chars().all(|ch| matches!(ch, '-' | ':')))
}

/// Table lines as a table when the second is a separator; otherwise (a
/// header still streaming, or stray pipes) as plain text.
fn table_block(lines: &[&str]) -> Vec<Block> {
    if lines.len() >= 2 && is_separator(lines[1]) {
        let header = cells(lines[0]);
        let width = header.len();
        let rows = lines[2..]
            .iter()
            .map(|l| {
                let mut row = cells(l);
                row.resize(width, String::new());
                row
            })
            .collect();
        return vec![Block::Table { header, rows }];
    }
    vec![Block::Paragraph(lines.join("\n"))]
}

/// URL scheme of links that run a plugin action instead of opening a page.
pub const ACTION_SCHEME: &str = "korupsi-action";

/// A URL for a Markdown link that, when clicked in the panel, runs `action`
/// like a button would (the editor sends it to the plugin):
/// `[main.rs](korupsi-action:open:42:src/main.rs)`.
pub fn action_url(action: &str) -> String {
    let mut url = format!("{ACTION_SCHEME}:");
    for byte in action.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:;".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The reply as native views: headings, lists with their marker on the
/// first line, tables, code, quotes and rules.
pub fn rich_text(source: &str) -> Node {
    vstack(blocks(source).into_iter().map(|b| match b {
        Block::Paragraph(p) => markdown(&p),
        Block::Heading(h) => text(&h).font("headline"),
        Block::Item { marker, text: t, depth } => {
            let marker = if depth > 0 && marker == "•" { "◦".to_string() } else { marker };
            // Nested items step in one em space per level.
            let marker = format!("{}{marker}", "\u{2003}".repeat(depth));
            hstack([text(&marker).foreground("secondary"), markdown(&t)]).spacing(6.0).top_aligned()
        }
        Block::Code(c) => code(&c),
        Block::Table { header, rows } => table(&header, &rows),
        Block::Quote(q) => hstack([text("▎").foreground("tertiary"), markdown(&q).foreground("secondary")]).spacing(4.0).top_aligned(),
        Block::Rule => divider(),
    }))
    .spacing(8.0)
    .align("leading")
}

#[cfg(test)]
mod tests {
    #[test]
    fn action_urls_escape_what_markdown_would_break_on() {
        assert_eq!(action_url("open:42:src/main.rs"), "korupsi-action:open:42:src/main.rs");
        assert_eq!(action_url("open:0:my dir/a (1).rs"), "korupsi-action:open:0:my%20dir/a%20%281%29.rs");
    }

    use super::*;

    fn bullet(text: &str) -> Block {
        Block::Item { marker: "•".into(), text: text.into(), depth: 0 }
    }

    #[test]
    fn splits_paragraphs_headings_lists_and_code() {
        let text = "## Summary\nIt prints **hi**.\nSecond line.\n\n- one\n2. two\n\n```rust\nfn main() {}\n```\nAfter.";
        assert_eq!(
            blocks(text),
            [
                Block::Heading("Summary".into()),
                Block::Paragraph("It prints **hi**.\nSecond line.".into()),
                bullet("one"),
                Block::Item { marker: "2.".into(), text: "two".into(), depth: 0 },
                Block::Code("fn main() {}".into()),
                Block::Paragraph("After.".into()),
            ]
        );
    }

    #[test]
    fn unclosed_fence_while_streaming_is_code() {
        assert_eq!(blocks("```\nlet x"), [Block::Code("let x".into())]);
    }

    #[test]
    fn tables_become_tables() {
        let text = "**Config added**\n| File | Purpose |\n|---|:--|\n| `vite.config.js` | Tailwind plugin |\n| a \\| b | c |\nAfter.";
        assert_eq!(
            blocks(text),
            [
                Block::Paragraph("**Config added**".into()),
                Block::Table {
                    header: vec!["File".into(), "Purpose".into()],
                    rows: vec![vec!["`vite.config.js`".into(), "Tailwind plugin".into()], vec!["a | b".into(), "c".into()]],
                },
                Block::Paragraph("After.".into()),
            ]
        );
    }

    #[test]
    fn a_header_without_separator_yet_is_text() {
        assert_eq!(blocks("| File | Purpose |"), [Block::Paragraph("| File | Purpose |".into())]);
    }

    #[test]
    fn short_rows_are_padded() {
        let b = blocks("| a | b |\n|---|---|\n| 1 |");
        assert_eq!(b, [Block::Table { header: vec!["a".into(), "b".into()], rows: vec![vec!["1".into(), String::new()]] }]);
    }

    #[test]
    fn rules_quotes_and_nesting() {
        assert_eq!(blocks("a\n\n---\n\nb"), [Block::Paragraph("a".into()), Block::Rule, Block::Paragraph("b".into())]);
        assert_eq!(blocks("> note\n> more\nnext"), [Block::Quote("note\nmore".into()), Block::Paragraph("next".into())]);
        assert_eq!(blocks("- a\n  - b"), [bullet("a"), Block::Item { marker: "•".into(), text: "b".into(), depth: 1 }]);
    }

    #[test]
    fn dashes_in_text_are_not_rules() {
        assert!(!is_rule("--x"));
        assert!(is_rule("- - -"));
    }
}
