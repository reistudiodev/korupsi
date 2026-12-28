//! Selecting chat rows by dragging across them.
//!
//! Each body row is its own `StyledText`, so its selection stops at the
//! row's edge. Rust sees the press, the moves and the release from winit
//! (a text keeps its grab, but the window still gets them), finds the
//! rows under the pointer from `chat_list`'s tops, and ⌘C / Ctrl+C copies
//! every selected row's text, as Markdown.

use crate::plugin_view::{Row, RowKind};

/// The drag under way, and the rows it selected (indices of all the
/// body's rows).
#[derive(Default)]
pub struct ChatSelect {
    /// The pointer, in window points.
    pub cursor: (f32, f32),
    /// The body in the window: x, y, width, height.
    pub body: (f32, f32, f32, f32),
    /// The Quote bar's distance from the body's right edge: the composer's
    /// inset, which centers it under a wide window's chat column.
    pub quote_right: f32,
    /// The row the press went down in, while it is down.
    pub anchor: Option<usize>,
    /// The selected rows, first to last.
    pub range: Option<(usize, usize)>,
}

impl ChatSelect {
    /// Whether `(x, y)` is in the body, its scroller (the right 14px) left out.
    pub fn in_body(&self, (x, y): (f32, f32)) -> bool {
        let (bx, by, bw, bh) = self.body;
        x >= bx && x < bx + bw - 14.0 && y >= by && y < by + bh
    }

    /// Whether `(x, y)` is on the selection bar (Go to Source, Ask in Side
    /// Chat, Quote), `width` wide (app.slint's `ChatFind.sel-bar-width`),
    /// drawn while rows are selected, or `words` inside one, at the body's bottom, flush with the
    /// composer's right edge (app.slint: `quote_right` from the right, 10px
    /// from the bottom, 26px high).
    pub fn on_quote_button(&self, (x, y): (f32, f32), width: f32, words: bool) -> bool {
        let (bx, by, bw, bh) = self.body;
        let right = bx + bw - self.quote_right;
        (self.range.is_some() || words) && x >= right - width && x < right && y >= by + bh - 10.0 - 26.0 && y < by + bh - 10.0
    }

    /// Whether `(x, y)` is on the Find in Chat bar, at the body's top right
    /// (app.slint: 22px from the right, 8px from the top, 320 by 32px).
    pub fn on_find_bar(&self, (x, y): (f32, f32)) -> bool {
        let (bx, by, bw, _) = self.body;
        x >= bx + bw - 22.0 - 320.0 && x < bx + bw - 22.0 && y >= by + 8.0 && y < by + 8.0 + 32.0
    }

    /// The body row at window `y`, the body scrolled to `scroll`; above or
    /// below the body, the row at its edge.
    pub fn row_at(&self, y: f32, scroll: f32, tops: &[f32]) -> Option<usize> {
        if tops.is_empty() {
            return None;
        }
        let (_, by, _, bh) = self.body;
        let content = y.clamp(by, by + bh - 1.0) - by + scroll;
        Some(tops.partition_point(|&t| t <= content).saturating_sub(1).min(tops.len() - 1))
    }

    /// The drag is at `row`: rows selected while it is out of the anchor's;
    /// back in it, the row's own text selection again. Whether the
    /// selection changed.
    pub fn drag_to(&mut self, row: usize) -> bool {
        let Some(a) = self.anchor else { return false };
        let range = if row == a { None } else { Some((a.min(row), a.max(row))) };
        let changed = range != self.range;
        self.range = range;
        changed
    }

    /// Older rows came in above: row `a` is now row `k`. Rows past `len` drop it.
    pub fn shift(&mut self, by: isize, len: usize) {
        let mv = |i: usize| i.checked_add_signed(by).filter(|&i| i < len);
        self.anchor = self.anchor.and_then(mv);
        self.range = self.range.and_then(|(f, l)| Some((mv(f)?, mv(l)?)));
    }
}

/// The selected rows' text: blocks a blank line apart, list items, table
/// rows and a long text's chunks a line apart, code fenced.
pub fn text<R: std::borrow::Borrow<Row>>(rows: &[R]) -> String {
    let mut out = String::new();
    let mut tight = false;
    for r in rows {
        let r = r.borrow();
        let chunk_cont = matches!(r.style.as_str(), "chunk-middle" | "chunk-last");
        let chunk_open = matches!(r.style.as_str(), "chunk-first" | "chunk-middle");
        let body = match r.kind {
            RowKind::Text | RowKind::Heading | RowKind::Toggle | RowKind::Activity | RowKind::Empty => {
                if r.style == "list" {
                    if r.label == "▎" { format!("> {}", r.text) } else { format!("{} {}", r.label, r.text) }
                } else if !r.label.is_empty() {
                    format!("{}  {}", r.label, r.text)
                } else {
                    r.text.clone()
                }
            }
            RowKind::Code => {
                let mut s = String::new();
                if !chunk_cont {
                    s.push_str("```\n");
                }
                s.push_str(r.text.trim_end_matches('\n'));
                if !chunk_open {
                    s.push_str("\n```");
                }
                s
            }
            RowKind::Table => r.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join(" | "),
            RowKind::Row => r.items.iter().map(|i| i.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "),
            RowKind::Divider => "---".into(),
            _ => String::new(),
        };
        if body.trim().is_empty() {
            continue;
        }
        let this_tight = r.style == "list" || r.kind == RowKind::Table;
        if !out.is_empty() {
            out.push_str(if chunk_cont || (tight && this_tight) { "\n" } else { "\n\n" });
        }
        out.push_str(&body);
        tight = this_tight;
    }
    out
}

/// The rows whose text holds `query` (any case), for Find in Chat.
pub fn find<R: std::borrow::Borrow<Row>>(rows: &[R], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    rows.iter().enumerate().filter(|(_, r)| text(std::slice::from_ref(*r)).to_lowercase().contains(&q)).map(|(n, _)| n).collect()
}

/// What a selection quotes, to find where it came from: its
/// first line with text, without the quote's "> " and kept short.
pub fn cite_query(text: &str) -> Option<String> {
    let line = text.lines().map(|l| l.trim().trim_start_matches('>').trim()).find(|l| l.chars().filter(|c| c.is_alphanumeric()).count() >= 3)?;
    Some(line.chars().take(80).collect::<String>().trim().to_owned())
}

/// `text` as a Markdown quote ("> " before each line) followed by a blank
/// line, appended to `draft` (a line apart when it has text): Quote puts
/// the selected rows in the composer for a comment under them.
pub fn quote_into(draft: &str, text: &str) -> String {
    let quoted: Vec<String> = text.trim_matches('\n').lines().map(|l| if l.trim().is_empty() { ">".to_owned() } else { format!("> {l}") }).collect();
    let mut out = draft.trim_end().to_owned();
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(&quoted.join("\n"));
    out.push_str("\n\n");
    out
}

/// Whether a quote is too long for the composer: it goes above it as an
/// attachment instead, sent before what's typed (`with_quotes`).
pub fn is_long_quote(text: &str) -> bool {
    text.trim_matches('\n').lines().count() > 8 || text.chars().count() > 600
}

/// An attached quote's chip: its first line with text, cut short, and its
/// length ("fn main() { … · 120 lines").
pub fn quote_title(text: &str) -> String {
    if let Some(body) = terminal_body(text) {
        let lines = body.lines().count();
        return if lines > 1 { format!("Terminal · {lines} lines") } else { format!("Terminal · {}", body.trim()).chars().take(48).collect() };
    }
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let mut title: String = first.chars().take(40).collect();
    if first.chars().count() > 40 {
        title.push('…');
    }
    let lines = text.trim_matches('\n').lines().count();
    if lines > 1 { format!("{title} · {lines} lines") } else { format!("{title} · {} characters", text.chars().count()) }
}

/// Terminal output as the composer attaches it: a console
/// block, trailing blank lines and spaces dropped.
pub fn terminal_block(output: &str) -> String {
    let body: Vec<&str> = output.lines().map(str::trim_end).collect();
    let end = body.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    let start = body.iter().position(|l| !l.is_empty()).unwrap_or(0).min(end);
    // A fence longer than any backtick run inside.
    let ticks = output.split(|c| c != '`').map(str::len).max().unwrap_or(0).max(2) + 1;
    let fence = "`".repeat(ticks);
    format!("{fence}console\n{}\n{fence}", body[start..end].join("\n"))
}

/// The output inside a [`terminal_block`], if `text` is one.
fn terminal_body(text: &str) -> Option<&str> {
    let ticks = text.chars().take_while(|&c| c == '`').count();
    let rest = text.get(ticks..)?.strip_prefix("console\n")?;
    (ticks >= 3).then(|| rest.trim_end().strip_suffix(&"`".repeat(ticks)).unwrap_or(rest).trim_end_matches('\n'))
}

/// The message sent: the attached quotes, each as a Markdown quote, then
/// what was typed under them.
pub fn with_quotes(quotes: &[String], typed: &str) -> String {
    let quoted = quotes.iter().fold(String::new(), |out, q| quote_into(&out, q));
    let typed = typed.trim_start_matches('\n');
    if typed.trim().is_empty() { quoted.trim_end().to_owned() } else { format!("{quoted}{typed}") }
}

/// The line a quote from a file starts with: "`src/main.rs:10`" or
/// "`src/main.rs:10-12`".
pub fn quote_source(path: &str, first: usize, last: usize) -> String {
    if last > first { format!("`{path}:{first}-{last}`") } else { format!("`{path}:{first}`") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn terminal_output_becomes_a_console_chip() {
        let block = super::terminal_block("\n$ cargo test  \nok: 3 passed\n\n");
        assert_eq!(block, "```console\n$ cargo test\nok: 3 passed\n```");
        assert_eq!(super::quote_title(&block), "Terminal · 2 lines");
        assert_eq!(super::quote_title(&super::terminal_block("done")), "Terminal · done");
        // Backticks in the output get a longer fence.
        let fenced = super::terminal_block("x ``` y");
        assert!(fenced.starts_with("````console\n") && fenced.ends_with("\n````"));
        assert_eq!(super::quote_title(&fenced), "Terminal · x ``` y");
    }

    #[test]
    fn a_quote_is_found_by_its_first_line() {
        assert_eq!(super::cite_query("> \n> The parser drops tabs\n> and more").as_deref(), Some("The parser drops tabs"));
        assert_eq!(super::cite_query("> ..\n"), None);
    }

    #[test]
    fn a_press_on_quote_keeps_the_selection() {
        let s = super::ChatSelect { body: (0.0, 0.0, 600.0, 400.0), range: Some((1, 3)), ..Default::default() };
        assert!(s.on_quote_button((540.0, 375.0), 330.0, false));
        // Go to Source, the bar's left end, past the old 260px.
        assert!(s.on_quote_button((300.0, 375.0), 330.0, false));
        assert!(!s.on_quote_button((250.0, 375.0), 330.0, false));
        assert!(!super::ChatSelect { range: None, ..s }.on_quote_button((540.0, 375.0), 330.0, false));
        // Words selected inside one row show the bar too.
        assert!(super::ChatSelect { range: None, ..s }.on_quote_button((540.0, 375.0), 330.0, true));
        // A wide window: the bar sits over the centered composer.
        let wide = super::ChatSelect { body: (0.0, 0.0, 1400.0, 400.0), quote_right: 320.0, ..s };
        assert!(wide.on_quote_button((1000.0, 375.0), 330.0, false), "on the bar, by the composer");
        assert!(!wide.on_quote_button((1350.0, 375.0), 330.0, false), "past it, by the window's edge");
    }

    #[test]
    fn the_find_bar_takes_its_clicks() {
        let s = super::ChatSelect { body: (0.0, 0.0, 600.0, 400.0), ..Default::default() };
        assert!(s.on_find_bar((500.0, 20.0)));
        assert!(!s.on_find_bar((100.0, 20.0)));
        assert!(!s.on_find_bar((500.0, 100.0)));
    }

    #[test]
    fn finds_rows_in_any_case() {
        use super::{Row, RowKind};
        let rows: Vec<Row> = ["Fix the parser", "Lunch", "PARSER tests"].iter().map(|t| Row { kind: RowKind::Text, text: (*t).into(), ..Default::default() }).collect();
        assert_eq!(super::find(&rows, "parser"), [0, 2]);
        assert!(super::find(&rows, "  ").is_empty());
    }

    #[test]
    fn a_quote_from_a_file_names_its_lines() {
        assert_eq!(super::quote_source("src/a.rs", 10, 12), "`src/a.rs:10-12`");
        assert_eq!(super::quote_source("src/a.rs", 3, 3), "`src/a.rs:3`");
        let q = super::quote_into("", &format!("{}\nfn x() {{}}", super::quote_source("a.rs", 1, 1)));
        assert_eq!(q, "> `a.rs:1`\n> fn x() {}\n\n");
    }

    #[test]
    fn quoting_prefixes_every_line_and_leaves_room_for_a_comment() {
        assert_eq!(super::quote_into("", "Done.\n\nThe tests pass."), "> Done.\n>\n> The tests pass.\n\n");
        assert_eq!(super::quote_into("Look at this:  ", "a"), "Look at this:\n\n> a\n\n");
    }

    #[test]
    fn a_long_quote_is_attached_and_sent_before_the_comment() {
        assert!(!super::is_long_quote("one\ntwo"));
        let long: String = (0..120).map(|i| format!("line {i}\n")).collect();
        assert!(super::is_long_quote(&long));
        assert!(super::is_long_quote(&"x".repeat(601)));
        assert_eq!(super::quote_title(&long), "line 0 · 120 lines");
        assert_eq!(super::quote_title(&"y".repeat(700)), format!("{}… · 700 characters", "y".repeat(40)));
        let quotes = vec!["a\nb".to_owned(), "c".to_owned()];
        assert_eq!(super::with_quotes(&quotes, "Why?"), "> a\n> b\n\n> c\n\nWhy?");
        assert_eq!(super::with_quotes(&quotes, "  "), "> a\n> b\n\n> c");
    }

    use super::*;

    fn row(kind: RowKind, text: &str, style: &str) -> Row {
        Row { kind, text: text.into(), style: style.into(), ..Default::default() }
    }

    fn sel() -> ChatSelect {
        ChatSelect { body: (0.0, 100.0, 400.0, 200.0), ..Default::default() }
    }

    #[test]
    fn rows_under_the_pointer() {
        let s = sel();
        let tops = [0.0, 50.0, 120.0, 300.0];
        assert_eq!(s.row_at(100.0, 0.0, &tops), Some(0));
        assert_eq!(s.row_at(160.0, 0.0, &tops), Some(1));
        assert_eq!(s.row_at(160.0, 100.0, &tops), Some(2));
        // Below the body: its last visible row.
        assert_eq!(s.row_at(900.0, 200.0, &tops), Some(3));
        assert_eq!(s.row_at(0.0, 0.0, &[]), None);
        assert!(s.in_body((10.0, 150.0)));
        assert!(!s.in_body((395.0, 150.0)));
    }

    #[test]
    fn selects_once_it_leaves_the_first_row() {
        let mut s = sel();
        s.anchor = Some(4);
        assert!(!s.drag_to(4));
        assert!(s.drag_to(6));
        assert_eq!(s.range, Some((4, 6)));
        assert!(s.drag_to(2));
        assert_eq!(s.range, Some((2, 4)));
        // Back in the first row: its own text selection again.
        assert!(s.drag_to(4));
        assert_eq!(s.range, None);
        assert!(s.drag_to(5));
        s.shift(3, 10);
        assert_eq!((s.anchor, s.range), (Some(7), Some((7, 8))));
        s.shift(2, 10);
        assert_eq!(s.range, None);
    }

    #[test]
    fn copies_as_markdown() {
        let mut item = row(RowKind::Text, "one", "list");
        item.label = "•".into();
        let mut item2 = item.clone();
        item2.text = "two".into();
        let rows = vec![
            row(RowKind::Text, "Hello **there**", ""),
            item,
            item2,
            row(RowKind::Code, "fn a() {}\n", "chunk-first"),
            row(RowKind::Code, "fn b() {}", "chunk-last"),
            row(RowKind::Image, "", ""),
            row(RowKind::Heading, "Done", ""),
        ];
        assert_eq!(text(&rows), "Hello **there**\n\n• one\n• two\n\n```\nfn a() {}\nfn b() {}\n```\n\nDone");
    }
}
