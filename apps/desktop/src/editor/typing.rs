//! Typing help and line commands, as VS Code and Zed have them: Return
//! keeps (and after an opening bracket adds) indentation, Tab and Shift+Tab
//! indent and outdent, brackets and quotes close themselves, and the line
//! commands (move, copy, delete, join, open a line above or below). Each
//! command is one edit, so one Undo takes it back.

use ropey::Rope;

use super::{char_at_col, line_end, Editor};

const OPENERS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
const QUOTES: [char; 3] = ['"', '\'', '`'];

impl Editor {
    /// The lines the selection (or the caret) is on. A selection ending at
    /// the start of a line doesn't take that line.
    fn line_span(&self) -> (usize, usize) {
        let rope = self.rope();
        let len = rope.len_chars();
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        let first = rope.char_to_line(a.min(len));
        let mut last = rope.char_to_line(b.min(len));
        if last > first && rope.line_to_char(last) == b {
            last -= 1;
        }
        (first, last)
    }

    /// Selection back after an edit: anchor and caret as char indices.
    fn select(&mut self, anchor: usize, cursor: usize) {
        let len = self.rope().len_chars();
        self.cursor = cursor.min(len);
        self.anchor = (anchor != cursor).then_some(anchor.min(len));
        self.goal_col = None;
    }

    // ── Typing ───────────────────────────────────────────────────────────

    /// Typed text. A single bracket or quote closes itself, wraps the
    /// selection, or steps over the closer already there; a closer typed
    /// on a blank line outdents it first.
    pub fn type_text(&mut self, text: &str) {
        let mut chars = text.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else { return self.insert(text) };
        let rope = self.rope();
        let len = rope.len_chars();
        let at = self.cursor.min(len);
        let next = (at < len).then(|| rope.char(at));
        let prev = (at > 0).then(|| rope.char(at - 1));

        if let Some((a, b)) = self.selection() {
            if let Some(close) = closer_of(c).filter(|_| self.pairs(c)) {
                let inner: String = rope.slice(a..b).chars().collect();
                self.anchor = None;
                self.cursor = a;
                self.replace(a, b, &format!("{c}{inner}{close}"));
                return self.select(a + 1, b + 1);
            }
            return self.insert(text);
        }

        // Typing the closer that's already next: step over it.
        let is_closer = OPENERS.iter().any(|&(_, close)| close == c) || QUOTES.contains(&c);
        if is_closer && next == Some(c) && self.pairs(c) {
            self.cursor = at + 1;
            self.goal_col = None;
            return;
        }

        if let Some(close) = closer_of(c).filter(|_| self.pairs(c)) {
            let next_ok = next.is_none_or(|n| n.is_whitespace() || ")]}>,;:".contains(n));
            let quote = QUOTES.contains(&c);
            // A quote right after a word is an apostrophe (don't) or a
            // string's end, not a new string.
            let prev_ok = !quote || prev.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == c));
            if next_ok && prev_ok {
                self.replace(at, at, &format!("{c}{close}"));
                self.cursor = at + 1;
                return;
            }
        }

        // A closing bracket alone on its line lines up with its block.
        if OPENERS.iter().any(|&(_, close)| close == c) {
            let line = rope.char_to_line(at);
            let start = rope.line_to_char(line);
            let before: String = rope.slice(start..at).chars().collect();
            let unit = self.effective_indent_unit(&rope);
            if !before.is_empty() && before.chars().all(|ch| ch == ' ' || ch == '\t') {
                let kept = outdent_once(&before, &unit);
                self.replace(start, at, &format!("{kept}{c}"));
                return;
            }
        }
        self.insert(text)
    }

    /// Whether `c` is closed automatically in this file. Rust's `'` is a
    /// lifetime as often as a char, and prose has apostrophes.
    fn pairs(&self, c: char) -> bool {
        if !self.auto_close {
            return false;
        }
        let lang = self.grammar.as_ref().map(|g| g.id.as_str()).unwrap_or("");
        match c {
            '\'' => !matches!(lang, "rust" | "markdown" | "") && !self.is_markdown(),
            '`' => !matches!(lang, "rust" | "c" | "cpp" | "go" | "python" | "swift" | "java"),
            _ => true,
        }
    }

    /// Return: a new line keeping this line's indentation, one level more
    /// after an opening bracket (or a colon in Python and YAML); between a
    /// bracket pair, the closer goes on its own line below.
    pub fn newline(&mut self) {
        let rope = self.rope();
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        let line = rope.char_to_line(a.min(rope.len_chars()));
        let start = rope.line_to_char(line);
        let indent: String = rope.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let before: String = rope.slice(start..a.max(start)).chars().collect();
        let last = before.trim_end().chars().last();
        let lang = self.grammar.as_ref().map(|g| g.id.as_str()).unwrap_or("");
        let colon_opens = matches!(lang, "python" | "yaml");
        let opens = last.is_some_and(|c| OPENERS.iter().any(|&(o, _)| o == c) || (colon_opens && c == ':'));
        if !opens {
            return self.replace(a, b, &format!("\n{indent}"));
        }
        let unit = indent_unit(&rope);
        let next = (b < rope.len_chars()).then(|| rope.char(b));
        let closes = matches!((last, next), (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}')));
        let inner = format!("\n{indent}{unit}");
        if closes {
            self.replace(a, b, &format!("{inner}\n{indent}"));
            self.cursor = a + inner.chars().count();
        } else {
            self.replace(a, b, &inner);
        }
    }

    /// Backspace between an empty bracket or quote pair takes both.
    pub fn backspace(&mut self) {
        if let Some((a, b)) = self.selection() {
            return self.replace(a, b, "");
        }
        let rope = self.rope();
        let at = self.cursor.min(rope.len_chars());
        if at > 0 && at < rope.len_chars() && self.auto_close {
            let (p, n) = (rope.char(at - 1), rope.char(at));
            if closer_of(p) == Some(n) && self.pairs(p) {
                return self.replace(at - 1, at + 1, "");
            }
        }
        if self.cursor > 0 {
            let from = self.grapheme(self.cursor, false);
            self.replace(from, self.cursor, "");
        }
    }

    /// Tab: indents the selected lines, or inserts up to the next tab stop.
    /// Shift+Tab (`outdent`): outdents the selected lines, or this one.
    pub fn tab(&mut self, outdent: bool) {
        let rope = self.rope();
        let unit = self.effective_indent_unit(&rope);
        let multi = self.selection().is_some_and(|(a, b)| rope.char_to_line(a) != rope.char_to_line(b));
        if !outdent && !multi {
            if unit == "\t" {
                return self.insert("\t");
            }
            let (line, col) = self.caret();
            let _ = line;
            let n = unit.len() - col % unit.len();
            return self.insert(&" ".repeat(n));
        }
        let (first, last) = self.line_span();
        let (anchor, cursor) = (self.anchor.unwrap_or(self.cursor), self.cursor);
        let mut text = String::new();
        // Per line: (old start, new start, chars added (< 0 removed)).
        let mut moved: Vec<(usize, usize, isize)> = Vec::new();
        let start = rope.line_to_char(first);
        let mut new_at = start;
        for n in first..=last {
            let line: String = rope.line(n).chars().collect();
            let blank = line.trim().is_empty();
            let changed = if outdent {
                outdent_once(&line, &unit)
            } else if blank {
                line.clone()
            } else {
                format!("{unit}{line}")
            };
            let delta = changed.chars().count() as isize - line.chars().count() as isize;
            moved.push((rope.line_to_char(n), new_at, delta));
            new_at += changed.chars().count();
            text.push_str(&changed);
        }
        let end = if last + 1 < rope.len_lines() { rope.line_to_char(last + 1) } else { rope.len_chars() };
        let map = |p: usize| -> usize {
            let Some(&(old, new, delta)) = moved.iter().rev().find(|(old, _, _)| *old <= p) else { return p };
            let col = (p - old) as isize;
            new + (col + delta).max(0) as usize
        };
        let (new_anchor, new_cursor) = (map(anchor), map(cursor));
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        self.select(new_anchor, new_cursor);
    }

    // ── Line commands ────────────────────────────────────────────────────

    /// Moves the selected lines (or the caret's) up or down past the
    /// neighbouring line; the selection moves with them.
    pub fn move_lines(&mut self, up: bool) {
        let rope = self.rope();
        let (first, last) = self.line_span();
        let total = rope.len_lines();
        // ropey counts the empty line after a final newline as a line.
        let last_real = if rope.len_chars() > 0 && rope.line(total - 1).len_chars() == 0 { total.saturating_sub(2) } else { total - 1 };
        if (up && first == 0) || (!up && last >= last_real) {
            return;
        }
        let (a, b) = if up { (first - 1, last) } else { (first, last + 1) };
        let eol = line_break(&rope);
        let lines: Vec<String> = (a..=b).map(|n| bare_line(&rope, n)).collect();
        let mut order = lines.clone();
        if up {
            order.rotate_left(1);
        } else {
            order.rotate_right(1);
        }
        let neighbour = if up { &lines[0] } else { &lines[lines.len() - 1] };
        let shift = neighbour.chars().count() + eol.chars().count();
        let (anchor, cursor) = (self.anchor.unwrap_or(self.cursor), self.cursor);
        let start = rope.line_to_char(a);
        let end = line_end(&rope, b);
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &order.join(eol));
        let by = |p: usize| if up { p - shift } else { p + shift };
        let (na, nc) = (by(anchor), by(cursor));
        self.select(na, nc);
        self.reveal();
    }

    /// Copies the selected lines (or the caret's) below them; with `up`
    /// the caret stays on the upper copy.
    pub fn copy_lines(&mut self, up: bool) {
        let rope = self.rope();
        let (first, last) = self.line_span();
        let eol = line_break(&rope);
        let block = (first..=last).map(|n| bare_line(&rope, n)).collect::<Vec<_>>().join(eol);
        let at = line_end(&rope, last);
        let (anchor, cursor) = (self.anchor.unwrap_or(self.cursor), self.cursor);
        self.anchor = None;
        self.cursor = at;
        self.replace(at, at, &format!("{eol}{block}"));
        let shift = if up { 0 } else { block.chars().count() + eol.chars().count() };
        self.select(anchor + shift, cursor + shift);
        self.reveal();
    }

    /// Deletes the selected lines (or the caret's), line breaks and all.
    pub fn delete_lines(&mut self) {
        let rope = self.rope();
        let (first, last) = self.line_span();
        let col = self.caret().1;
        let len = rope.len_chars();
        let (start, end) = if last + 1 < rope.len_lines() {
            (rope.line_to_char(first), rope.line_to_char(last + 1))
        } else if first > 0 {
            // The last line: take the break before it instead.
            (line_end(&rope, first - 1), len)
        } else {
            (0, len)
        };
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, "");
        let rope = self.rope();
        let line = first.min(rope.len_lines().saturating_sub(1));
        self.cursor = char_at_col(&rope, line, col);
        self.goal_col = None;
    }

    /// Joins the next line onto this one (or the selected lines into one),
    /// with one space where the break and indentation were.
    pub fn join_lines(&mut self) {
        let rope = self.rope();
        let (first, mut last) = self.line_span();
        if last == first {
            last = first + 1;
        }
        if last >= rope.len_lines() || (last == rope.len_lines() - 1 && rope.line(last).len_chars() == 0 && first + 1 == last) {
            return;
        }
        let mut text = bare_line(&rope, first);
        let mut caret = 0;
        for n in first + 1..=last {
            let next = bare_line(&rope, n);
            let next = next.trim_start();
            let trimmed = text.trim_end().len();
            text.truncate(trimmed);
            caret = text.chars().count();
            if !next.is_empty() && !text.is_empty() && !next.starts_with([')', ']', '}']) {
                text.push(' ');
            }
            text.push_str(next);
        }
        let start = rope.line_to_char(first);
        let end = line_end(&rope, last);
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        self.select(start + caret, start + caret);
    }

    /// Cmd+Return / Cmd+Shift+Return: a new line below (or above) this
    /// one, indented like it, wherever the caret is on it.
    pub fn open_line(&mut self, above: bool) {
        let rope = self.rope();
        let line = rope.char_to_line(self.cursor.min(rope.len_chars()));
        let indent: String = rope.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let eol = line_break(&rope);
        self.anchor = None;
        if above {
            let at = rope.line_to_char(line);
            self.cursor = at;
            self.replace(at, at, &format!("{indent}{eol}"));
            self.cursor = at + indent.chars().count();
        } else {
            let at = line_end(&rope, line);
            let opens = bare_line(&rope, line).trim_end().ends_with(['{', '(', '[']);
            let extra = if opens { indent_unit(&rope) } else { String::new() };
            self.cursor = at;
            self.replace(at, at, &format!("{eol}{indent}{extra}"));
        }
        self.goal_col = None;
    }

    /// A formatter's output in place of the text: only the lines that
    /// changed are replaced (one undo step), and the caret stays on its
    /// line and column. False when nothing changed.
    pub fn apply_formatted(&mut self, formatted: &str) -> bool {
        let now = self.rope().to_string();
        let Some((start, end, text)) = crate::format::minimal_edit(&now, formatted) else { return false };
        let (line, col) = self.caret();
        let first = self.first_line;
        let rope = self.rope();
        let (l0, l1) = (rope.char_to_line(start), rope.char_to_line(end));
        let new_lines = text.matches('\n').count();
        // Below the replaced lines: moved by how many they grew or shrank;
        // inside them: as far down as they still reach.
        let line = if line >= l1 && end > start {
            (line + new_lines).saturating_sub(l1 - l0)
        } else if line >= l0 {
            l0 + (line - l0).min(new_lines.saturating_sub(1))
        } else {
            line
        };
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        let rope = self.rope();
        let line = line.min(rope.len_lines().saturating_sub(1));
        self.cursor = char_at_col(&rope, line, col);
        self.first_line = first.min(rope.len_lines().saturating_sub(1));
        self.goal_col = None;
        true
    }

    /// Go to Line: 1-based line and optional 1-based column, as typed
    /// after ":" in the palette.
    pub fn go_to(&mut self, line: usize, col: Option<usize>) {
        let line = line.saturating_sub(1);
        self.go_to_line(line);
        if let Some(col) = col {
            let rope = self.rope();
            let line = line.min(rope.len_lines().saturating_sub(1));
            let start = rope.line_to_char(line);
            self.cursor = (start + col.saturating_sub(1)).min(line_end(&rope, line));
            self.reveal();
        }
    }

    /// The status bar's file facts after Ln/Col: "(12 selected)", the
    /// indentation, encoding, line breaks and language.
    #[allow(dead_code)]
    pub fn status_info(&self) -> String {
        let rope = self.rope();
        let mut parts = Vec::new();
        if self.caret_count() > 1 {
            let chosen: usize = self.selections().iter().map(|(a, b)| b - a).sum();
            parts.push(if chosen > 0 { format!("{} selections ({chosen} characters)", self.caret_count()) } else { format!("{} cursors", self.caret_count()) });
        } else if let Some((a, b)) = self.selection() {
            parts.push(format!("({} selected)", b - a));
        }
        let unit = self.effective_indent_unit(&rope);
        parts.push(if unit == "\t" { format!("Tab Size: {}", self.effective_tab_size()) } else { format!("Spaces: {}", unit.len()) });
        parts.push("UTF-8".into());
        parts.push(if line_break(&rope) == "\r\n" { "CRLF" } else { "LF" }.into());
        let lang = self.grammar.as_ref().map(|g| g.id.as_str()).filter(|l| !l.is_empty()).unwrap_or("plaintext");
        parts.push(language_name(lang));
        parts.join("   ")
    }

    /// Status bar metadata without indentation & EOL (which are rendered as
    /// separate clickable buttons in the status bar).
    pub fn status_meta(&self) -> String {
        let mut parts = Vec::new();
        if self.caret_count() > 1 {
            let chosen: usize = self.selections().iter().map(|(a, b)| b - a).sum();
            parts.push(if chosen > 0 { format!("{} selections ({chosen} characters)", self.caret_count()) } else { format!("{} cursors", self.caret_count()) });
        } else if let Some((a, b)) = self.selection() {
            parts.push(format!("({} selected)", b - a));
        }
        parts.push("UTF-8".into());
        let lang = self.grammar.as_ref().map(|g| g.id.as_str()).filter(|l| !l.is_empty()).unwrap_or("plaintext");
        parts.push(language_name(lang));
        parts.join("   ")
    }

    fn effective_tab_size(&self) -> usize {
        self.indent_override
            .map(|(_, size)| size)
            .unwrap_or_else(|| {
                if cfg!(test) {
                    super::TAB
                } else {
                    crate::format::prefs().tab_size
                }
            })
    }

    fn effective_indent_unit(&self, rope: &Rope) -> String {
        if let Some((spaces, size)) = self.indent_override {
            return if spaces { " ".repeat(size.max(1)) } else { "\t".to_string() };
        }
        indent_unit(rope)
    }

    /// Label for the clickable indentation button in the status bar.
    pub fn indent_label(&self) -> String {
        let rope = self.rope();
        let unit = self.effective_indent_unit(&rope);
        if unit == "\t" {
            format!("Tab Size: {}", self.effective_tab_size())
        } else {
            format!("Spaces: {}", unit.len())
        }
    }

    /// Label for the clickable EOL button in the status bar.
    pub fn eol_label(&self) -> &'static str {
        let rope = self.rope();
        if line_break(&rope) == "\r\n" { "CRLF" } else { "LF" }
    }

    /// Cycles buffer indentation override: Spaces 2 → Spaces 4 → Tabs 4 → Spaces 2.
    pub fn cycle_indent(&mut self) -> String {
        let current = self.indent_override.unwrap_or_else(|| {
            let u = indent_unit(&self.rope());
            if u == "\t" { (false, self.effective_tab_size()) } else { (true, u.len()) }
        });
        let next = match current {
            (true, 2) => (true, 4),
            (true, 4) => (false, 4),
            _ => (true, 2),
        };
        self.indent_override = Some(next);
        self.indent_label()
    }

    /// Converts all line breaks in this buffer between LF (`\n`) and CRLF
    /// (`\r\n`) as a single undoable edit, returning the new EOL label.
    pub fn toggle_eol(&mut self) -> &'static str {
        let rope = self.rope();
        let to_crlf = line_break(&rope) != "\r\n";
        let old = rope.to_string();
        let normalized = old.replace("\r\n", "\n");
        let new_text = if to_crlf {
            normalized.replace('\n', "\r\n")
        } else {
            normalized
        };
        if new_text != old {
            self.apply_formatted(&new_text);
        }
        if to_crlf { "CRLF" } else { "LF" }
    }

    /// Optionally trims trailing whitespace on each line and/or ensures a
    /// single trailing newline before saving (as one undoable edit).
    pub fn prepare_for_save(&mut self, trim_ws: bool, final_nl: bool) -> bool {
        if !trim_ws && !final_nl {
            return false;
        }
        let rope = self.rope();
        let old = rope.to_string();
        if old.is_empty() {
            return false;
        }
        let eol = line_break(&rope);
        let mut out = if trim_ws {
            let mut s = String::with_capacity(old.len());
            for chunk in old.split_inclusive('\n') {
                if let Some(body) = chunk.strip_suffix("\r\n") {
                    s.push_str(body.trim_end_matches([' ', '\t']));
                    s.push_str("\r\n");
                } else if let Some(body) = chunk.strip_suffix('\n') {
                    s.push_str(body.trim_end_matches([' ', '\t']));
                    s.push('\n');
                } else {
                    s.push_str(chunk.trim_end_matches([' ', '\t']));
                }
            }
            s
        } else {
            old.clone()
        };
        if final_nl && !out.ends_with('\n') {
            out.push_str(eol);
        }
        if out == old {
            return false;
        }
        self.apply_formatted(&out)
    }

    /// The caret's 1-based line and column.
    #[cfg(test)]
    pub fn line_col(&self) -> (usize, usize) {
        let rope = self.rope();
        let at = self.cursor.min(rope.len_chars());
        let line = rope.char_to_line(at);
        (line + 1, super::col_of(&rope, rope.line_to_char(line), at) + 1)
    }
}

/// "rust" → "Rust", "typescript" → "TypeScript", as VS Code names them.
fn language_name(id: &str) -> String {
    let known = [
        ("cpp", "C++"), ("csharp", "C#"), ("css", "CSS"), ("html", "HTML"), ("javascript", "JavaScript"),
        ("json", "JSON"), ("php", "PHP"), ("plaintext", "Plain Text"), ("sql", "SQL"), ("toml", "TOML"),
        ("typescript", "TypeScript"), ("yaml", "YAML"), ("xml", "XML"),
    ];
    if let Some((_, name)) = known.iter().find(|(k, _)| *k == id) {
        return (*name).into();
    }
    let mut chars = id.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn closer_of(c: char) -> Option<char> {
    OPENERS.iter().find(|&&(o, _)| o == c).map(|&(_, close)| close).or_else(|| QUOTES.contains(&c).then_some(c))
}

/// Line `n` without its line break.
fn bare_line(rope: &Rope, n: usize) -> String {
    let mut s: String = rope.line(n).chars().collect();
    while s.ends_with(['\n', '\r']) {
        s.pop();
    }
    s
}

/// The file's line break: "\r\n" when its first line ends with one.
fn line_break(rope: &Rope) -> &'static str {
    let first = rope.line(0);
    let n = first.len_chars();
    if n >= 2 && first.char(n - 2) == '\r' && first.char(n - 1) == '\n' { "\r\n" } else { "\n" }
}

/// `line` less one level of indentation (`unit`), or less what it has.
fn outdent_once(line: &str, unit: &str) -> String {
    if let Some(rest) = line.strip_prefix('\t') {
        return rest.to_owned();
    }
    let width = if unit == "\t" { super::TAB } else { unit.len() };
    let spaces = line.chars().take(width).take_while(|c| *c == ' ').count();
    line[spaces..].to_owned()
}

/// One level of indentation in this file: a tab when its lines are
/// indented with tabs, else the smallest run of spaces it uses (2, 4 or
/// 8), else four spaces.
fn indent_unit(rope: &Rope) -> String {
    let (mut tabs, mut spaced) = (0usize, 0usize);
    let mut smallest = usize::MAX;
    for line in rope.lines().take(400) {
        match line.chars().next() {
            Some('\t') => tabs += 1,
            Some(' ') => {
                let n = line.chars().take_while(|c| *c == ' ').count();
                // A lone space before `*` is a block comment's body.
                if n >= 2 && line.chars().nth(n).is_some_and(|c| !c.is_whitespace()) {
                    spaced += 1;
                    smallest = smallest.min(n);
                }
            }
            _ => {}
        }
    }
    if tabs > spaced {
        return "\t".into();
    }
    match smallest {
        2 | 3 => "  ".into(),
        8.. if smallest != usize::MAX => "        ".into(),
        _ => "    ".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> Editor {
        let mut e = Editor::new();
        e.untitled();
        e.set_text(text);
        e.cursor = 0;
        e
    }

    fn text(e: &Editor) -> String {
        e.rope().to_string()
    }

    fn at(e: &mut Editor, needle: &str) {
        e.cursor = text(e).find(needle).map(|b| text(e)[..b].chars().count()).unwrap();
        e.anchor = None;
    }

    #[test]
    fn indent_unit_follows_the_file() {
        assert_eq!(indent_unit(&Rope::from_str("a\n  b\n    c\n")), "  ");
        assert_eq!(indent_unit(&Rope::from_str("a\n\tb\n\t\tc\n")), "\t");
        assert_eq!(indent_unit(&Rope::from_str("a\n")), "    ");
        assert_eq!(indent_unit(&Rope::from_str("fn x() {\n    y\n}\n")), "    ");
    }

    #[test]
    fn return_indents_after_an_opener_and_splits_a_pair() {
        let mut e = editor("fn x() {}\n");
        at(&mut e, "}");
        e.newline();
        assert_eq!(text(&e), "fn x() {\n    \n}\n");
        assert_eq!(e.line_col(), (2, 5));
        e.undo(false);
        assert_eq!(text(&e), "fn x() {}\n", "one undo step");

        let mut e = editor("    let a = 1;\n");
        e.cursor = text(&e).trim_end().chars().count();
        e.newline();
        assert_eq!(text(&e), "    let a = 1;\n    \n");
    }

    #[test]
    fn brackets_and_quotes_close_step_over_and_wrap() {
        let mut e = editor("\n");
        e.type_text("(");
        assert_eq!(text(&e), "()\n");
        e.type_text("a");
        e.type_text(")");
        assert_eq!(text(&e), "(a)\n", "typing the closer steps over it");
        assert_eq!(e.cursor, 3);

        let mut e = editor("word\n");
        e.anchor = Some(0);
        e.cursor = 4;
        e.type_text("[");
        assert_eq!(text(&e), "[word]\n");
        assert_eq!(e.selection(), Some((1, 5)));

        let mut e = editor("x\n");
        e.cursor = 1;
        e.type_text("\"");
        assert_eq!(text(&e), "x\"\n", "a quote after a word is not a new string");

        let mut e = editor("\n");
        e.type_text("{");
        e.backspace();
        assert_eq!(text(&e), "\n", "backspace takes the empty pair");
    }

    #[test]
    fn a_closer_on_a_blank_line_outdents() {
        let mut e = editor("{\n        \n");
        e.cursor = text(&e).chars().count() - 1;
        e.auto_close = false;
        e.type_text("}");
        assert_eq!(text(&e), "{\n    }\n");
    }

    #[test]
    fn tab_and_shift_tab_indent_lines() {
        let mut e = editor("a\nb\n\nc\n");
        e.anchor = Some(0);
        e.cursor = 6;
        e.tab(false);
        assert_eq!(text(&e), "    a\n    b\n\n    c\n", "blank lines stay blank");
        e.tab(true);
        assert_eq!(text(&e), "a\nb\n\nc\n");
        e.undo(false);
        assert_eq!(text(&e), "    a\n    b\n\n    c\n");

        let mut e = editor("ab\n");
        e.cursor = 1;
        e.tab(false);
        assert_eq!(text(&e), "a   b\n", "to the next tab stop");
    }

    #[test]
    fn move_copy_delete_lines() {
        let mut e = editor("one\ntwo\nthree\n");
        at(&mut e, "two");
        e.cursor += 1;
        e.move_lines(true);
        assert_eq!(text(&e), "two\none\nthree\n");
        assert_eq!(e.line_col(), (1, 2), "the caret moves with its line");
        e.move_lines(true);
        assert_eq!(text(&e), "two\none\nthree\n", "nothing above the first line");
        e.move_lines(false);
        e.move_lines(false);
        assert_eq!(text(&e), "one\nthree\ntwo\n");
        e.move_lines(false);
        assert_eq!(text(&e), "one\nthree\ntwo\n", "nothing below the last line");

        let mut e = editor("a\nb");
        e.copy_lines(false);
        assert_eq!(text(&e), "a\na\nb");
        assert_eq!(e.line_col().0, 2);
        e.delete_lines();
        assert_eq!(text(&e), "a\nb");
        at(&mut e, "b");
        e.delete_lines();
        assert_eq!(text(&e), "a", "the last line takes the break before it");
    }

    #[test]
    fn join_and_open_lines() {
        let mut e = editor("let a =\n    1;\nx\n");
        e.join_lines();
        assert_eq!(text(&e), "let a = 1;\nx\n");
        assert_eq!(e.line_col(), (1, 8));

        let mut e = editor("    if x {\ny\n");
        e.cursor = 3;
        e.open_line(false);
        assert_eq!(text(&e), "    if x {\n        \ny\n");
        let mut e = editor("    a\n");
        e.cursor = 5;
        e.open_line(true);
        assert_eq!(text(&e), "    \n    a\n");
        assert_eq!(e.line_col(), (1, 5));
    }

    #[test]
    fn status_info_names_the_file() {
        let mut e = editor("a\r\n  b\r\n");
        assert_eq!(e.status_info(), "Spaces: 2   UTF-8   CRLF   Plain Text");
        e.anchor = Some(0);
        e.cursor = 3;
        assert!(e.status_info().starts_with("(3 selected)"));
    }

    #[test]
    fn formatted_text_keeps_the_caret_and_is_one_undo() {
        let mut e = editor("fn  a(){\n}\nlet x=1;\n");
        e.go_to(3, Some(5));
        assert!(e.apply_formatted("fn a() {}\nlet x = 1;\n"));
        assert_eq!(text(&e), "fn a() {}\nlet x = 1;\n");
        assert_eq!(e.line_col().0, 2, "the caret stays on its (reformatted) line");
        assert!(!e.apply_formatted("fn a() {}\nlet x = 1;\n"));
        let mut f = editor("a\nb  \nc\nd\n");
        f.go_to(4, Some(1));
        f.apply_formatted("a\nb\nc\nd\n");
        assert_eq!(f.line_col(), (4, 1), "below the change: same line");
        e.undo(false);
        assert_eq!(text(&e), "fn  a(){\n}\nlet x=1;\n");
    }

    #[test]
    fn go_to_line_and_column() {
        let mut e = editor("a\nbcd\ne\n");
        e.go_to(2, Some(3));
        assert_eq!(e.line_col(), (2, 3));
        e.go_to(99, None);
        assert_eq!(e.line_col().0, 4);
    }

    #[test]
    fn toggle_eol_cycle_indent_and_prepare_for_save_work() {
        let mut e = editor("let a = 1;   \nlet b = 2;\t");
        assert_eq!(e.eol_label(), "LF");
        assert_eq!(e.toggle_eol(), "CRLF");
        assert_eq!(e.eol_label(), "CRLF");
        assert_eq!(text(&e), "let a = 1;   \r\nlet b = 2;\t");

        assert!(e.prepare_for_save(true, true));
        assert_eq!(text(&e), "let a = 1;\r\nlet b = 2;\r\n");

        assert_eq!(e.toggle_eol(), "LF");
        assert_eq!(text(&e), "let a = 1;\nlet b = 2;\n");

        e.indent_override = Some((true, 2));
        assert_eq!(e.indent_label(), "Spaces: 2");
        assert_eq!(e.cycle_indent(), "Spaces: 4");
        assert_eq!(e.cycle_indent(), "Tab Size: 4");
        assert_eq!(e.cycle_indent(), "Spaces: 2");
    }
}
