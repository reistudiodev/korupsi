//! Markdown preview blocks, as the macOS app's `MarkdownPreviewView`:
//! a line-based block parser (headings, paragraphs, fenced code, quotes,
//! list items, rules, tables). Inline styles (bold, italic, code, links)
//! are left to Slint's `StyledText`.

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading(usize, String),
    Paragraph(String),
    Code(String, String),
    Quote(String),
    /// Marker ("•" or "3.") and text.
    Item(String, String),
    Rule,
    /// One table row; `true` for the header row.
    Row(Vec<String>, bool),
}

pub fn parse(raw: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut code: Option<(String, Vec<&str>)> = None;
    let flush = |paragraph: &mut Vec<&str>, out: &mut Vec<Block>| {
        let text = paragraph.join(" ").trim().to_owned();
        if !text.is_empty() {
            out.push(Block::Paragraph(text));
        }
        paragraph.clear();
    };
    let lines: Vec<&str> = raw.lines().collect();
    // The last block is a list item or quote that a next line continues.
    let mut open_item = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        i += 1;
        if let Some(rest) = trimmed.strip_prefix("```") {
            match code.take() {
                Some((lang, body)) => out.push(Block::Code(lang, body.join("\n"))),
                None => {
                    flush(&mut paragraph, &mut out);
                    code = Some((rest.trim().to_owned(), Vec::new()));
                }
            }
            continue;
        }
        if let Some((_, body)) = &mut code {
            body.push(line);
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut paragraph, &mut out);
            // Ends a list item or quote: what follows is a new paragraph.
            open_item = false;
            continue;
        }
        // Raw HTML (a centered logo…) has no preview; the macOS app shows
        // nothing for it either once rendered by a browser-less view.
        if trimmed.starts_with('<') && trimmed.ends_with('>') {
            flush(&mut paragraph, &mut out);
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___") {
            flush(&mut paragraph, &mut out);
            out.push(Block::Rule);
            continue;
        }
        let level = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&level) {
            flush(&mut paragraph, &mut out);
            out.push(Block::Heading(level, trimmed[level..].trim().to_owned()));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            flush(&mut paragraph, &mut out);
            out.push(Block::Quote(rest.trim().to_owned()));
            open_item = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            flush(&mut paragraph, &mut out);
            out.push(Block::Item("•".into(), rest.trim().to_owned()));
            open_item = true;
            continue;
        }
        if let Some((num, rest)) = trimmed.split_once(". ") {
            if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                flush(&mut paragraph, &mut out);
                out.push(Block::Item(format!("{num}."), rest.trim().to_owned()));
                open_item = true;
                continue;
            }
        }
        // A table: a "|" row followed by a "|---|" separator.
        if trimmed.starts_with('|') && lines.get(i).is_some_and(|next| is_separator(next)) {
            flush(&mut paragraph, &mut out);
            out.push(Block::Row(cells(trimmed), true));
            i += 1;
            while let Some(row) = lines.get(i).map(|l| l.trim()).filter(|l| l.starts_with('|')) {
                out.push(Block::Row(cells(row), false));
                i += 1;
            }
            continue;
        }
        // A line right after a list item or quote continues it.
        if open_item {
            if let Some(Block::Item(_, text) | Block::Quote(text)) = out.last_mut() {
                text.push(' ');
                text.push_str(trimmed);
                continue;
            }
        }
        paragraph.push(trimmed);
    }
    match code {
        Some((lang, body)) => out.push(Block::Code(lang, body.join("\n"))),
        None => flush(&mut paragraph, &mut out),
    }
    out
}

fn is_separator(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|') && line.contains('-') && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn cells(row: &str) -> Vec<String> {
    let row = row.trim().trim_start_matches('|').trim_end_matches('|');
    row.split('|').map(|c| c.trim().to_owned()).collect()
}

/// Markdown as Slint styled text. Slint's own parser takes inline styles
/// (bold, italic, code, links) but gives up on a whole text over a block it
/// doesn't know (a loose list, a rule, a table…), showing `**` and backticks
/// raw. So the blocks are read here (as the preview does) and each becomes
/// one plain paragraph of inline markdown: "•  item", headings bold, quotes
/// with a bar. A block Slint still refuses shows as plain text, alone.
pub fn styled(text: &str) -> slint::StyledText {
    if let Ok(t) = slint::StyledText::from_markdown(&flatten(text)) {
        return t;
    }
    // One bad block mustn't take the others down with it.
    let paragraphs: Vec<String> = parse(text)
        .iter()
        .map(|b| {
            let md = block_markdown(b);
            if slint::StyledText::from_markdown(&md).is_ok() { md } else { escape(&strip_inline(&md)) }
        })
        .collect();
    slint::StyledText::from_markdown(&paragraphs.join("\n\n")).unwrap_or_else(|_| slint::StyledText::from_plain_text(text))
}

/// Bounded LRU cache for `styled()`, so scrolling back and forth across a long
/// chat reuses parsed `StyledText` without re-parsing Markdown on the UI thread
/// and without unbounded memory growth.
pub fn styled_cached(text: &str) -> slint::StyledText {
    use std::cell::RefCell;
    use std::collections::HashMap;

    const MAX_ENTRIES: usize = 256;

    struct Cache {
        tick: u64,
        map: HashMap<String, (u64, slint::StyledText)>,
    }

    thread_local! {
        static CACHE: RefCell<Cache> = RefCell::new(Cache { tick: 0, map: HashMap::new() });
    }

    if text.is_empty() {
        return slint::StyledText::default();
    }
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.tick += 1;
        let now = c.tick;
        if let Some((used, val)) = c.map.get_mut(text) {
            *used = now;
            return val.clone();
        }
        let val = styled(text);
        if c.map.len() >= MAX_ENTRIES {
            // Evict the oldest quarter in one pass so eviction is amortized O(1).
            let mut ticks: Vec<u64> = c.map.values().map(|(t, _)| *t).collect();
            ticks.sort_unstable();
            let cutoff = ticks[ticks.len() / 4];
            c.map.retain(|_, (t, _)| *t > cutoff);
        }
        c.map.insert(text.to_owned(), (now, val.clone()));
        val
    })
}

/// The blocks of `text` as paragraphs of inline markdown only.
fn flatten(text: &str) -> String {
    let blocks = parse(text);
    let md: Vec<String> = blocks.iter().map(|b| block_markdown(b)).collect();
    plain_link_labels(&md.join("\n\n"))
}

/// A link labelled with code (`` [`path`](url) ``) reads as a plain link,
/// as macOS shows it, not a code box underlined.
fn plain_link_labels(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut rest = md;
    while let Some(start) = rest.find("[`") {
        let label = &rest[start + 2..];
        match label.find('`').filter(|&end| label[end..].starts_with("`](") && !label[..end].contains(['[', ']', '\n'])) {
            Some(end) => {
                out.push_str(&rest[..start + 1]);
                out.push_str(&label[..end]);
                rest = &label[end + 1..];
            }
            None => {
                out.push_str(&rest[..start + 2]);
                rest = label;
            }
        }
    }
    out.push_str(rest);
    out
}

fn block_markdown(b: &Block) -> String {
    match b {
        Block::Heading(_, t) => format!("**{t}**"),
        Block::Paragraph(t) => t.clone(),
        // A literal marker (escaped, so it isn't read as a list again).
        Block::Item(marker, t) => format!("{}\u{a0}\u{a0}{t}", escape(marker)),
        Block::Quote(t) => format!("┃\u{a0}*{t}*"),
        Block::Rule => "———".into(),
        Block::Code(_, code) => code.lines().map(|l| format!("`{}`", l.replace('`', "ʼ"))).collect::<Vec<_>>().join("  \n"),
        Block::Row(cells, header) => {
            let row = cells.join(" · ");
            if *header { format!("**{row}**") } else { row }
        }
    }
}

/// Backslash-escapes what markdown would read as markup.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '.' | '-' | '+' | '!') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Text without the inline markers (for a block shown plain).
fn strip_inline(text: &str) -> String {
    text.replace("**", "").replace('`', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blocks() {
        let doc = "# Title\nsome\ntext\n\n- a\n2. b\n> q\n---\n```rs\nfn x() {}\n```\n| A | B |\n|---|:-:|\n| 1 | 2 |\n";
        assert_eq!(
            parse(doc),
            vec![
                Block::Heading(1, "Title".into()),
                Block::Paragraph("some text".into()),
                Block::Item("•".into(), "a".into()),
                Block::Item("2.".into(), "b".into()),
                Block::Quote("q".into()),
                Block::Rule,
                Block::Code("rs".into(), "fn x() {}".into()),
                Block::Row(vec!["A".into(), "B".into()], true),
                Block::Row(vec!["1".into(), "2".into()], false),
            ]
        );
    }

    #[test]
    fn wrapped_list_items_stay_whole() {
        assert_eq!(
            parse("- one\n  two\n\nnext"),
            vec![Block::Item("•".into(), "one two".into()), Block::Paragraph("next".into())]
        );
    }

    #[test]
    fn styles_inside_lists_and_loose_lists() {
        // Each of these used to fall back to plain text (raw `**`): now
        // every block is inline markdown Slint reads.
        for md in ["- **Bold:** item with `code`", "-\n\n  **Loose:** item", "Text\n\n---\n\nafter", "> **quoted**", "1. one\n2. **two**", "```\nlet a = `x`;\n```"] {
            assert!(slint::StyledText::from_markdown(&flatten(md)).is_ok(), "{md:?} → {:?}", flatten(md));
        }
        assert_eq!(flatten("- a\n- **b**"), "•\u{a0}\u{a0}a\n\n•\u{a0}\u{a0}**b**");
        assert_eq!(flatten("2. two"), "2\\.\u{a0}\u{a0}two");
    }

    #[test]
        fn a_code_labelled_link_reads_as_a_plain_link() {
        assert_eq!(plain_link_labels("see [`a/b.rs`](a/b.rs) and `x`"), "see [a/b.rs](a/b.rs) and `x`");
        assert_eq!(plain_link_labels("[`x` y](u) [`z`]"), "[`x` y](u) [`z`]");
    }

    #[test]
    fn unclosed_fence_keeps_its_code() {
        assert_eq!(parse("```\nx"), vec![Block::Code(String::new(), "x".into())]);
    }
}
