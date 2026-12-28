//! What a language server's answers do to the text: a completion put in
//! (its snippet's placeholders filled with their defaults, the caret at the
//! first tab stop, and its extra edits such as an import at the top), and
//! LSP positions (line, UTF-16 column) turned into chars and back.

use editor_core::manager;
use korupsi_lsp::Position;

use super::{char_at_col, line_end, Editor};

impl Editor {
    /// The char at an LSP position (clamped to its line's end).
    pub fn char_at_lsp(&self, p: Position) -> usize {
        let rope = self.rope();
        let line = (p.line as usize).min(rope.len_lines().saturating_sub(1));
        let start = rope.line_to_char(line);
        let base = rope.char_to_utf16_cu(start);
        rope.utf16_cu_to_char((base + p.character as usize).min(rope.len_utf16_cu())).min(line_end(&rope, line))
    }

    /// The UTF-16 column of screen cell `col` on `line`; `None` past the
    /// line's text (hovering blank space shows nothing).
    pub fn utf16_at_cell(&self, line: usize, col: usize) -> Option<usize> {
        let rope = self.rope();
        if line >= rope.len_lines() {
            return None;
        }
        let at = char_at_col(&rope, line, col);
        if at >= line_end(&rope, line) && col > 0 && super::col_of(&rope, rope.line_to_char(line), at) < col {
            return None;
        }
        Some(rope.char_to_utf16_cu(at) - rope.char_to_utf16_cu(rope.line_to_char(line)))
    }

    /// Where the identifier the caret is in (or right after) starts.
    pub fn word_start(&self) -> usize {
        let rope = self.rope();
        let mut at = self.cursor.min(rope.len_chars());
        while at > 0 && is_word(rope.char(at - 1)) {
            at -= 1;
        }
        at
    }

    /// The text from `from` to the caret (what's been typed of a word).
    pub fn typed_since(&self, from: usize) -> String {
        let rope = self.rope();
        let to = self.cursor.min(rope.len_chars());
        if from > to {
            return String::new();
        }
        rope.slice(from..to).to_string()
    }

    /// A completion: `main` (chars) replaced by `text` (a snippet when
    /// `snippet`), and `extra` edits (chars) elsewhere, as one Undo step;
    /// the caret goes to the snippet's first tab stop (else the end).
    pub fn apply_completion(&mut self, main: (usize, usize), text: &str, snippet: bool, extra: Vec<(usize, usize, String)>) {
        let Some(id) = self.id else { return };
        let (text, stops) = if snippet { snippet_stops(text) } else { (text.to_owned(), Vec::new()) };
        let end = text.chars().count();
        let mut edits: Vec<(usize, usize, String, bool)> = extra.into_iter().map(|(a, b, t)| (a, b, t, false)).collect();
        edits.push((main.0, main.1, text, true));
        // Last first: an edit never moves the ones still to come.
        edits.sort_by(|a, b| b.0.cmp(&a.0).then(b.3.cmp(&a.3)));
        manager::global().lock().unwrap().begin_group(id);
        let mut main_start = main.0;
        for (a, b, t, is_main) in &edits {
            self.anchor = None;
            self.cursor = *a;
            self.replace(*a, *b, t);
            if !is_main && *a < main_start {
                main_start = (main_start as isize + t.chars().count() as isize - (*b - *a) as isize) as usize;
            }
        }
        manager::global().lock().unwrap().end_group(id);
        self.extra.clear();
        let len = self.rope().len_chars();
        // The first tab stop selected (its placeholder); ⇥ goes to the next.
        let mut stops: Vec<(usize, usize)> = stops.into_iter().map(|(a, b)| ((main_start + a).min(len), (main_start + b).min(len))).collect();
        let (a, b) = if stops.is_empty() { ((main_start + end).min(len), (main_start + end).min(len)) } else { stops.remove(0) };
        self.anchor = (a != b).then_some(a);
        self.cursor = b;
        self.goal_col = None;
        // Only the end ($0) left: nothing to step to.
        self.snippet_stops = if stops.len() == 1 && stops[0].0 == (main_start + end).min(len) { Vec::new() } else { stops };
    }

    /// ⇥ after a snippet: selects its next placeholder. False when there's none.
    pub fn next_snippet_stop(&mut self) -> bool {
        if self.snippet_stops.is_empty() {
            return false;
        }
        let (a, b) = self.snippet_stops.remove(0);
        let len = self.rope().len_chars();
        self.anchor = (a != b).then_some(a.min(len));
        self.cursor = b.min(len);
        self.goal_col = None;
        true
    }
}

impl Editor {
    /// A server's edits to this file (a rename, a quick fix), all at
    /// once as one Undo step; the caret keeps its place among them.
    pub fn apply_lsp_edits(&mut self, edits: &[(korupsi_lsp::Range, String)]) {
        let Some(id) = self.id else { return };
        if edits.is_empty() {
            return;
        }
        // Positions are in the text before any of them.
        let mut chars: Vec<(usize, usize, &str)> = edits.iter().map(|(r, t)| (self.char_at_lsp(r.start), self.char_at_lsp(r.end), t.as_str())).collect();
        chars.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        let mut caret = self.cursor;
        manager::global().lock().unwrap().begin_group(id);
        for (a, b, t) in chars {
            let (keep, extra) = (self.cursor, std::mem::take(&mut self.extra));
            self.anchor = None;
            self.cursor = a;
            self.replace(a, b, t);
            self.extra = extra;
            self.cursor = keep;
            if b <= caret {
                caret = (caret as isize + t.chars().count() as isize - (b - a) as isize) as usize;
            } else if a < caret {
                caret = a + t.chars().count();
            }
        }
        manager::global().lock().unwrap().end_group(id);
        self.extra.clear();
        self.anchor = None;
        self.cursor = caret.min(self.rope().len_chars());
        self.goal_col = None;
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// A snippet's text with `$1`, `${2:default}`, `${3|a,b|}` turned into their
/// defaults (the first choice), and the char offset of the caret: tab stop
/// 1 (else 0, else the end). `\$` is a dollar.
#[cfg(test)]
pub fn expand_snippet(snippet: &str) -> (String, usize) {
    let chars: Vec<char> = snippet.chars().collect();
    let mut out = String::new();
    let mut stops: Vec<(u32, usize, usize)> = Vec::new();
    expand(&chars, &mut 0, &mut out, &mut stops, false);
    let len = out.chars().count();
    let caret = stops.iter().filter(|s| s.0 > 0).min_by_key(|s| s.0).or_else(|| stops.iter().find(|s| s.0 == 0)).map_or(len, |s| s.1);
    (out, caret)
}

/// A snippet's text and its tab stops in the order ⇥ visits them (1, 2, …
/// then 0, the end): each a char range of the text (its placeholder).
pub fn snippet_stops(snippet: &str) -> (String, Vec<(usize, usize)>) {
    let chars: Vec<char> = snippet.chars().collect();
    let mut out = String::new();
    let mut stops: Vec<(u32, usize, usize)> = Vec::new();
    expand(&chars, &mut 0, &mut out, &mut stops, false);
    let mut order: Vec<(u32, usize, usize)> = Vec::new();
    for s in stops {
        // A number seen twice (a mirror): its first place.
        if !order.iter().any(|o| o.0 == s.0) {
            order.push(s);
        }
    }
    order.sort_by_key(|s| if s.0 == 0 { u32::MAX } else { s.0 });
    (out, order.into_iter().map(|s| (s.1, s.2)).collect())
}

fn expand(chars: &[char], i: &mut usize, out: &mut String, stops: &mut Vec<(u32, usize, usize)>, nested: bool) {
    while *i < chars.len() {
        let c = chars[*i];
        if nested && c == '}' {
            return;
        }
        if c == '\\' && *i + 1 < chars.len() {
            out.push(chars[*i + 1]);
            *i += 2;
            continue;
        }
        if c == '$' && *i + 1 < chars.len() {
            let n = chars[*i + 1];
            if n.is_ascii_digit() {
                let mut j = *i + 1;
                let mut num = 0u32;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    num = num * 10 + chars[j].to_digit(10).unwrap();
                    j += 1;
                }
                let at = out.chars().count();
                stops.push((num, at, at));
                *i = j;
                continue;
            }
            if n == '{' {
                let mut j = *i + 2;
                let mut num = 0u32;
                let mut digits = false;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    num = num * 10 + chars[j].to_digit(10).unwrap();
                    j += 1;
                    digits = true;
                }
                if digits {
                    let at = out.chars().count();
                    let stop = stops.len();
                    stops.push((num, at, at));
                    match chars.get(j) {
                        Some(':') => {
                            *i = j + 1;
                            expand(chars, i, out, stops, true);
                            *i += 1;
                            stops[stop].2 = out.chars().count();
                        }
                        Some('|') => {
                            // A choice: the first one.
                            let mut k = j + 1;
                            while k < chars.len() && chars[k] != ',' && chars[k] != '|' {
                                out.push(chars[k]);
                                k += 1;
                            }
                            stops[stop].2 = out.chars().count();
                            while k < chars.len() && chars[k] != '}' {
                                k += 1;
                            }
                            *i = k + 1;
                        }
                        _ => *i = j + 1,
                    }
                    continue;
                }
                // ${VAR} / ${VAR:default}: the default.
                let mut k = *i + 2;
                while k < chars.len() && chars[k] != ':' && chars[k] != '}' {
                    k += 1;
                }
                if chars.get(k) == Some(&':') {
                    *i = k + 1;
                    expand(chars, i, out, stops, true);
                    *i += 1;
                } else {
                    *i = k + 1;
                }
                continue;
            }
        }
        out.push(c);
        *i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_expand_to_their_defaults() {
        assert_eq!(expand_snippet("println!(\"$1\")$0"), ("println!(\"\")".into(), 10));
        assert_eq!(expand_snippet("fn ${1:name}(${2:args}) {\n\t$0\n}"), ("fn name(args) {\n\t\n}".into(), 3));
        assert_eq!(expand_snippet("${1|a,b|} \\$x"), ("a $x".into(), 0));
        assert_eq!(expand_snippet("plain"), ("plain".into(), 5));
        assert_eq!(expand_snippet("${1:outer ${2:inner}}!"), ("outer inner!".into(), 0));
    }

    #[test]
    fn tab_steps_through_a_snippets_placeholders() {
        assert_eq!(snippet_stops("f(${1:a}, ${2:b})$0"), ("f(a, b)".into(), vec![(2, 3), (5, 6), (7, 7)]));
        let mut e = Editor::new();
        e.id = Some(manager::global().lock().unwrap().open("x\n"));
        e.cursor = 1;
        e.apply_completion((0, 1), "add(${1:a}, ${2:b})$0", true, Vec::new());
        assert_eq!(e.selected_text().as_deref(), Some("a"));
        e.insert("first");
        assert!(e.next_snippet_stop());
        assert_eq!(e.selected_text().as_deref(), Some("b"), "the stop moved with the typing");
        e.insert("2");
        assert!(e.next_snippet_stop());
        assert_eq!(e.cursor, "add(first, 2)".len());
        assert!(!e.next_snippet_stop());
    }

    #[test]
    fn a_completion_with_an_import_is_one_step() {
        let mut e = Editor::new();
        e.id = Some(manager::global().lock().unwrap().open("fn main() {\n    Has\n}\n"));
        e.cursor = 19;
        assert_eq!(e.word_start(), 16);
        assert_eq!(e.typed_since(16), "Has");
        e.apply_completion((16, 19), "HashMap::new($1)", true, vec![(0, 0, "use std::collections::HashMap;\n".into())]);
        assert_eq!(e.rope().to_string(), "use std::collections::HashMap;\nfn main() {\n    HashMap::new()\n}\n");
        assert_eq!(e.cursor, 31 + 16 + 13, "between the parentheses");
        assert!(!e.next_snippet_stop(), "one stop only");
        e.undo(false);
        assert_eq!(e.rope().to_string(), "fn main() {\n    Has\n}\n");
        assert_eq!(e.char_at_lsp(Position::new(1, 7)), 19);
        assert_eq!(e.utf16_at_cell(1, 6), Some(6));
        assert_eq!(e.utf16_at_cell(1, 30), None, "past the text");
    }

    #[test]
    fn server_edits_apply_together_and_keep_the_caret() {
        use korupsi_lsp::Range;
        let mut e = Editor::new();
        e.id = Some(manager::global().lock().unwrap().open("let foo = 1;\nfoo + foo\n"));
        e.cursor = 20; // after the second foo's "f"... on line 1
        let r = |l: usize, a: usize, b: usize| Range { start: Position::new(l, a), end: Position::new(l, b) };
        e.apply_lsp_edits(&[(r(0, 4, 7), "total".into()), (r(1, 0, 3), "total".into()), (r(1, 6, 9), "total".into())]);
        assert_eq!(e.rope().to_string(), "let total = 1;\ntotal + total\n");
        assert_eq!(e.cursor, 28, "moved by the edits before it");
        e.undo(false);
        assert_eq!(e.rope().to_string(), "let foo = 1;\nfoo + foo\n", "one step");
    }
}
