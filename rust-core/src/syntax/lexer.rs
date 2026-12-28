//! One pass over a document that knows where code is: strings (with
//! escapes, and JavaScript template literals spanning lines with `${…}`
//! code inside), line comments and block comments. Brackets are reported
//! only when they are code, so a `{` in a string never starts a fold.

use std::ops::Range;

use ropey::Rope;

use super::rules::Rules;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bracket {
    pub line: usize,
    pub ch: char,
    pub open: bool,
}

#[derive(Debug, Default)]
pub struct Lexed {
    /// Code brackets in document order.
    pub brackets: Vec<Bracket>,
    /// Block comments as (first line, last line).
    pub block_comments: Vec<(usize, usize)>,
    /// Byte ranges that are not code (strings, comments), sorted.
    pub non_code: Vec<Range<usize>>,
}

impl Lexed {
    /// Whether a byte offset is inside a string or comment.
    pub fn is_code(&self, byte: usize) -> bool {
        let i = self.non_code.partition_point(|r| r.end <= byte);
        !self.non_code.get(i).is_some_and(|r| r.start <= byte)
    }
}

enum State {
    Code,
    /// In a string opened by this delimiter.
    Str(char),
    /// In a block comment closed by this text.
    Block { close: String, start_line: usize },
}

/// Lexes `rope`. Brackets and comments are collected only when asked (the
/// definition finder needs just `non_code`).
pub fn lex(rope: &Rope, rules: &Rules, collect_brackets: bool) -> Lexed {
    let mut out = Lexed::default();
    let mut state = State::Code;
    // Template literal frames: brace depth of the `${…}` code currently
    // open inside each backtick string (innermost last).
    let mut templates: Vec<usize> = Vec::new();
    let mut non_code_start: Option<usize> = None;
    let mut line_start_byte = 0usize;

    for (line_no, line) in rope.lines().enumerate() {
        let text: String = line.chars().collect();
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let rest = &text[i..];
            let ch = rest.chars().next().unwrap_or(' ');
            let len = ch.len_utf8();
            let abs = line_start_byte + i;
            match &state {
                State::Code => {
                    if let Some(prefix) = rules.line_comments.iter().find(|p| rest.starts_with(p.as_str())) {
                        let _ = prefix;
                        // To the end of the line (terminator excluded).
                        let end = line_start_byte + text.trim_end_matches(['\n', '\r']).len();
                        out.non_code.push(abs..end.max(abs));
                        break;
                    }
                    if let Some((open, close)) =
                        rules.block_comments.iter().find(|(open, _)| rest.starts_with(open.as_str()))
                    {
                        state = State::Block { close: close.clone(), start_line: line_no };
                        non_code_start = Some(abs);
                        i += open.len();
                        continue;
                    }
                    if rules.string_delimiters.contains(&ch) {
                        state = State::Str(ch);
                        non_code_start = Some(abs);
                        if ch == '`' {
                            templates.push(0);
                        }
                        i += len;
                        continue;
                    }
                    if collect_brackets {
                        if rules.brackets.iter().any(|&(open, _)| open == ch) {
                            out.brackets.push(Bracket { line: line_no, ch, open: true });
                        } else if rules.brackets.iter().any(|&(_, close)| close == ch) {
                            out.brackets.push(Bracket { line: line_no, ch, open: false });
                        }
                    }
                    // Inside `${…}`: track braces to find the `}` that
                    // returns to the template string.
                    if let Some(depth) = templates.last_mut() {
                        if ch == '{' {
                            *depth += 1;
                        } else if ch == '}' {
                            if *depth == 0 {
                                // Back into the template literal. The `}`
                                // was pushed as a bracket above; drop it.
                                if collect_brackets {
                                    out.brackets.pop();
                                }
                                state = State::Str('`');
                                non_code_start = Some(abs);
                            } else {
                                *depth -= 1;
                            }
                        }
                    }
                    i += len;
                }
                State::Str(delimiter) => {
                    let delimiter = *delimiter;
                    if Some(ch) == rules.string_escape {
                        i += len;
                        if let Some(next) = text[i..].chars().next() {
                            i += next.len_utf8();
                        }
                        continue;
                    }
                    if delimiter == '`' && rest.starts_with("${") {
                        if let Some(start) = non_code_start.take() {
                            out.non_code.push(start..abs);
                        }
                        state = State::Code;
                        i += 2;
                        continue;
                    }
                    if ch == delimiter {
                        if let Some(start) = non_code_start.take() {
                            out.non_code.push(start..abs + len);
                        }
                        if delimiter == '`' {
                            templates.pop();
                        }
                        state = State::Code;
                        i += len;
                        continue;
                    }
                    if delimiter != '`' && (ch == '\n' || ch == '\r') {
                        // An unterminated ordinary string ends with its line.
                        if let Some(start) = non_code_start.take() {
                            out.non_code.push(start..abs);
                        }
                        state = State::Code;
                    }
                    i += len;
                }
                State::Block { close, start_line } => {
                    if rest.starts_with(close.as_str()) {
                        let end = abs + close.len();
                        if let Some(start) = non_code_start.take() {
                            out.non_code.push(start..end);
                        }
                        if collect_brackets && line_no > *start_line {
                            out.block_comments.push((*start_line, line_no));
                        }
                        i += close.len();
                        state = State::Code;
                        continue;
                    }
                    i += len;
                }
            }
        }
        line_start_byte += line.len_bytes();
    }
    if let Some(start) = non_code_start {
        out.non_code.push(start..line_start_byte);
    }
    out
}
