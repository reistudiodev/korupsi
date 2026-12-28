//! Tree-sitter syntax trees for highlighting: one tree per buffer, parsed
//! again incrementally when the text changes (the edit is found by
//! comparing the text with the one parsed last, so undo, reloads and edits
//! from another pane are covered without each telling us), and queried for
//! the lines on screen only. Multi-line block comments, template strings
//! and raw strings come out right, which the line-local grammar rules
//! can't do.
//!
//! The grammars' own `highlights.scm` queries decide the colors: a
//! capture's name maps to a [`Highlight`]. For a byte covered by several
//! captures the innermost node wins, and for one node the first pattern
//! (the queries list specific patterns before generic ones).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use ropey::Rope;
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Node, Parser, Point, Query, QueryCursor, Tree};

use crate::manager::BufferId;

/// Bigger texts aren't parsed (the first parse runs on the caller's thread).
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// What a highlighted span is, as the editor colors it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Highlight {
    Plain = 0,
    Keyword,
    Type,
    String,
    Comment,
    Number,
    Function,
    Attribute,
}

impl Highlight {
    /// A capture name ("keyword.return", "string.special.key", …).
    fn from_capture(name: &str) -> Highlight {
        let head = name.split('.').next().unwrap_or(name);
        match (head, name) {
            (_, "constant.builtin" | "variable.builtin") => Highlight::Keyword,
            ("keyword" | "conditional" | "repeat" | "include" | "exception", _) => Highlight::Keyword,
            ("type" | "constructor" | "tag", _) => Highlight::Type,
            ("string" | "escape" | "character", _) => Highlight::String,
            ("comment", _) => Highlight::Comment,
            ("number" | "float" | "constant" | "boolean", _) => Highlight::Number,
            ("function" | "method", _) => Highlight::Function,
            ("attribute" | "label" | "annotation", _) => Highlight::Attribute,
            _ => Highlight::Plain,
        }
    }
}

struct Lang {
    language: Language,
    query: Query,
    /// Per capture index: its highlight.
    kinds: Vec<Highlight>,
}

/// The language for a file, by its extension ("rust", "tsx", …).
pub fn language_for_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "rs" => "rust",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "py" | "pyi" | "pyw" => "python",
        "go" => "go",
        "json" => "json",
        "java" => "java",
        "sh" | "bash" | "zsh" => "bash",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "css" => "css",
        "html" | "htm" => "html",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        _ => return None,
    })
}

/// The compiled grammar and query (built once per language, on first use).
fn lang(id: &str) -> Option<&'static Lang> {
    static LANGS: OnceLock<Mutex<HashMap<String, Option<&'static Lang>>>> = OnceLock::new();
    let mut langs = LANGS.get_or_init(Default::default).lock().unwrap();
    if let Some(l) = langs.get(id) {
        return *l;
    }
    let js = format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_javascript::JSX_HIGHLIGHT_QUERY);
    let (language, source): (Language, String) = match id {
        "rust" => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY.into()),
        "javascript" => (tree_sitter_javascript::LANGUAGE.into(), js),
        // TypeScript's query adds to JavaScript's; its patterns go first.
        "typescript" => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            format!("{}\n{}", tree_sitter_typescript::HIGHLIGHTS_QUERY, tree_sitter_javascript::HIGHLIGHT_QUERY),
        ),
        "tsx" => (tree_sitter_typescript::LANGUAGE_TSX.into(), format!("{}\n{js}", tree_sitter_typescript::HIGHLIGHTS_QUERY)),
        "python" => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY.into()),
        "go" => (tree_sitter_go::LANGUAGE.into(), tree_sitter_go::HIGHLIGHTS_QUERY.into()),
        "json" => (tree_sitter_json::LANGUAGE.into(), tree_sitter_json::HIGHLIGHTS_QUERY.into()),
        "java" => (tree_sitter_java::LANGUAGE.into(), tree_sitter_java::HIGHLIGHTS_QUERY.into()),
        "bash" => (tree_sitter_bash::LANGUAGE.into(), tree_sitter_bash::HIGHLIGHT_QUERY.into()),
        "c" => (tree_sitter_c::LANGUAGE.into(), tree_sitter_c::HIGHLIGHT_QUERY.into()),
        // C++'s query adds to C's.
        "cpp" => (tree_sitter_cpp::LANGUAGE.into(), format!("{}\n{}", tree_sitter_cpp::HIGHLIGHT_QUERY, tree_sitter_c::HIGHLIGHT_QUERY)),
        "css" => (tree_sitter_css::LANGUAGE.into(), tree_sitter_css::HIGHLIGHTS_QUERY.into()),
        "html" => (tree_sitter_html::LANGUAGE.into(), tree_sitter_html::HIGHLIGHTS_QUERY.into()),
        "yaml" => (tree_sitter_yaml::LANGUAGE.into(), tree_sitter_yaml::HIGHLIGHTS_QUERY.into()),
        "toml" => (tree_sitter_toml_ng::LANGUAGE.into(), tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into()),
        _ => return None,
    };
    let built = match Query::new(&language, &source) {
        Ok(query) => {
            // Config files' keys stand out (in code a property is plain).
            let keys = matches!(id, "yaml" | "toml");
            let kinds = query.capture_names().iter().map(|n| if keys && n.starts_with("property") { Highlight::Type } else { Highlight::from_capture(n) }).collect();
            Some(&*Box::leak(Box::new(Lang { language, query, kinds })))
        }
        Err(e) => {
            eprintln!("tree-sitter: the {id} highlight query doesn't compile: {e}");
            None
        }
    };
    langs.insert(id.to_owned(), built);
    built
}

/// A buffer's parser, its tree and the text that tree is for.
struct Doc {
    lang: &'static Lang,
    parser: Parser,
    tree: Option<Tree>,
    text: Rope,
    version: Option<u64>,
}

fn docs() -> &'static Mutex<HashMap<BufferId, Doc>> {
    static DOCS: OnceLock<Mutex<HashMap<BufferId, Doc>>> = OnceLock::new();
    DOCS.get_or_init(Default::default)
}

/// Which tree-sitter language a buffer is in (`language_for_path`'s ids);
/// `None` drops its tree. False when the language has no grammar here.
pub fn set_buffer_language(buffer: BufferId, language: Option<&str>) -> bool {
    let mut docs = docs().lock().unwrap();
    docs.remove(&buffer);
    let Some(lang) = language.and_then(lang) else { return false };
    let mut parser = Parser::new();
    if parser.set_language(&lang.language).is_err() {
        return false;
    }
    docs.insert(buffer, Doc { lang, parser, tree: None, text: Rope::new(), version: None });
    true
}

/// Whether the buffer has a tree-sitter language.
pub fn has_language(buffer: BufferId) -> bool {
    docs().lock().unwrap().contains_key(&buffer)
}

/// The buffer closed.
pub fn forget_buffer(buffer: BufferId) {
    if let Ok(mut docs) = docs().lock() {
        docs.remove(&buffer);
    }
}

/// The highlighted spans of lines `first..=last` of `rope` (the buffer's
/// text at `version`): per line, (start, end, highlight) in bytes from the
/// line's start, sorted, without gaps filled. `None` when the buffer has
/// no tree-sitter language or the text is too big.
pub fn highlight_lines(buffer: BufferId, version: Option<u64>, rope: &Rope, first: usize, last: usize) -> Option<Vec<Vec<(usize, usize, Highlight)>>> {
    if rope.len_bytes() > MAX_BYTES {
        return None;
    }
    let mut docs = docs().lock().unwrap();
    let doc = docs.get_mut(&buffer)?;
    reparse(doc, version, rope)?;
    let tree = doc.tree.as_ref()?;
    let last = last.min(rope.len_lines().saturating_sub(1));
    if first > last {
        return Some(Vec::new());
    }
    let start = rope.line_to_byte(first);
    let end = if last + 1 < rope.len_lines() { rope.line_to_byte(last + 1) } else { rope.len_bytes() };

    // Per byte on screen: (highlight, length of the node that set it, pattern).
    let mut marks = vec![(Highlight::Plain, usize::MAX, usize::MAX); end - start];
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(start..end);
    let text = |node: Node| rope.byte_slice(node.byte_range()).chunks().map(str::as_bytes);
    let mut captures = cursor.captures(&doc.lang.query, tree.root_node(), text);
    while let Some((m, i)) = captures.next() {
        let capture = m.captures[*i];
        let kind = doc.lang.kinds[capture.index as usize];
        let range = capture.node.byte_range();
        let len = range.len();
        for b in range.start.max(start)..range.end.min(end) {
            let mark = &mut marks[b - start];
            if len < mark.1 || (len == mark.1 && m.pattern_index < mark.2) {
                *mark = (kind, len, m.pattern_index);
            }
        }
    }

    let mut out = Vec::with_capacity(last - first + 1);
    for line in first..=last {
        let a = rope.line_to_byte(line) - start;
        let b = if line + 1 < rope.len_lines() { rope.line_to_byte(line + 1) } else { rope.len_bytes() } - start;
        let mut spans: Vec<(usize, usize, Highlight)> = Vec::new();
        for (at, &(kind, _, _)) in marks[a..b].iter().enumerate() {
            if kind == Highlight::Plain {
                continue;
            }
            match spans.last_mut() {
                Some(s) if s.1 == at && s.2 == kind => s.1 = at + 1,
                _ => spans.push((at, at + 1, kind)),
            }
        }
        out.push(spans);
    }
    Some(out)
}

/// The bracket at byte `at` (or just before it) and the one it pairs
/// with, as the syntax tree has them: (that bracket, its partner), bytes.
/// Brackets in strings and comments aren't nodes, so they never pair.
pub fn matching_bracket(buffer: BufferId, version: Option<u64>, rope: &Rope, at: usize) -> Option<(usize, usize)> {
    if rope.len_bytes() > MAX_BYTES {
        return None;
    }
    let mut docs = docs().lock().unwrap();
    let doc = docs.get_mut(&buffer)?;
    reparse(doc, version, rope)?;
    let tree = doc.tree.as_ref()?;
    let pairs = [("(", ")"), ("[", "]"), ("{", "}")];
    for b in [Some(at), at.checked_sub(1)].into_iter().flatten() {
        if b >= rope.len_bytes() {
            continue;
        }
        let node = tree.root_node().descendant_for_byte_range(b, b + 1)?;
        if node.child_count() != 0 || node.start_byte() != b {
            continue;
        }
        let kind = node.kind();
        let Some(&(open, close)) = pairs.iter().find(|(o, c)| *o == kind || *c == kind) else { continue };
        let parent = node.parent()?;
        let mut cursor = parent.walk();
        let siblings: Vec<Node> = parent.children(&mut cursor).collect();
        let me = siblings.iter().position(|n| n.id() == node.id())?;
        let partner = if kind == open {
            siblings[me + 1..].iter().find(|n| n.kind() == close)
        } else {
            siblings[..me].iter().rev().find(|n| n.kind() == open)
        };
        if let Some(p) = partner {
            return Some((b, p.start_byte()));
        }
    }
    None
}

/// The foldable regions as the syntax tree has them: a bracket pair over
/// several lines (to the line before the closer, as VS Code), a multi-line
/// comment, or an indented block without brackets (Python's) from its
/// header line. One region per first line, the largest. `None` when the
/// buffer has no tree-sitter language (the grammar rules fold it then).
pub fn fold_ranges(buffer: BufferId, version: Option<u64>, rope: &Rope) -> Option<Vec<super::folding::FoldRange>> {
    use super::folding::{FoldKind, FoldRange};
    if rope.len_bytes() > MAX_BYTES {
        return None;
    }
    let mut docs = docs().lock().unwrap();
    let doc = docs.get_mut(&buffer)?;
    reparse(doc, version, rope)?;
    let tree = doc.tree.as_ref()?;
    let mut found: HashMap<usize, (usize, FoldKind)> = HashMap::new();
    let mut add = |start: usize, end: usize, kind: FoldKind| {
        if end > start {
            let slot = found.entry(start).or_insert((end, kind));
            if end > slot.0 {
                *slot = (end, kind);
            }
        }
    };
    let mut cursor = tree.walk();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let (top, bottom) = (node.start_position().row, node.end_position().row);
        if bottom > top {
            let kind = node.kind();
            if kind.contains("comment") {
                add(top, bottom, FoldKind::Comment);
            } else {
                let children: Vec<Node> = node.children(&mut cursor).collect();
                let opener = children.iter().find(|c| matches!(c.kind(), "{" | "[" | "("));
                let closer = children.iter().rev().find(|c| matches!(c.kind(), "}" | "]" | ")"));
                match (opener, closer) {
                    (Some(o), Some(c)) => add(o.start_position().row, c.start_position().row.saturating_sub(1), FoldKind::Block),
                    // A block without brackets: from the line that opens it.
                    _ if matches!(kind, "block" | "body" | "suite") => {
                        let header = node.parent().map_or(top, |p| p.start_position().row);
                        let end = if node.end_position().column == 0 { bottom - 1 } else { bottom };
                        add(header, end, FoldKind::Block);
                    }
                    _ => {}
                }
                stack.extend(children.into_iter().filter(|c| c.end_position().row > c.start_position().row));
            }
        }
    }
    let mut out: Vec<FoldRange> = found.into_iter().map(|(start_line, (end_line, kind))| FoldRange { start_line, end_line, kind }).collect();
    out.sort_by_key(|r| r.start_line);
    Some(out)
}

/// Brings the doc's tree up to `rope`: an incremental parse over the one
/// edit between the text parsed last and this one.
fn reparse(doc: &mut Doc, version: Option<u64>, rope: &Rope) -> Option<()> {
    if doc.tree.is_some() && doc.version == version && version.is_some() {
        return Some(());
    }
    if let Some(tree) = doc.tree.as_mut() {
        match edit_between(&doc.text, rope) {
            Some(edit) => tree.edit(&edit),
            None => {
                doc.version = version;
                return Some(());
            }
        }
    }
    let len = rope.len_bytes();
    let mut read = |byte: usize, _: Point| -> &[u8] {
        if byte >= len {
            return &[];
        }
        let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
        &chunk.as_bytes()[byte - chunk_start..]
    };
    let tree = doc.parser.parse_with_options(&mut read, doc.tree.as_ref(), None)?;
    doc.tree = Some(tree);
    doc.text = rope.clone();
    doc.version = version;
    Some(())
}

/// The one edit turning `old` into `new`, as tree-sitter takes it.
fn edit_between(old: &Rope, new: &Rope) -> Option<InputEdit> {
    let e = crate::rope_edit::between(old, new)?;
    let point = |rope: &Rope, byte: usize| {
        let row = rope.byte_to_line(byte);
        Point { row, column: byte - rope.line_to_byte(row) }
    };
    Some(InputEdit {
        start_byte: e.start,
        old_end_byte: e.old_end,
        new_end_byte: e.new_end,
        start_position: point(old, e.start),
        old_end_position: point(old, e.old_end),
        new_end_position: point(new, e.new_end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_follow_the_tree() {
        let buffer: BufferId = 9_000_007;
        assert!(set_buffer_language(buffer, language_for_path("a.rs")));
        // A brace in a string doesn't open anything; the comment folds.
        let text = "/* one\n   two */\nfn a() {\n    let s = \"{\";\n    if x {\n        y();\n    }\n}\n";
        let rope = Rope::from_str(text);
        let folds: Vec<(usize, usize)> = fold_ranges(buffer, Some(1), &rope).unwrap().iter().map(|r| (r.start_line, r.end_line)).collect();
        assert_eq!(folds, vec![(0, 1), (2, 6), (4, 5)]);
        forget_buffer(buffer);

        let py: BufferId = 9_000_008;
        assert!(set_buffer_language(py, language_for_path("a.py")));
        let rope = Rope::from_str("def f():\n    a = 1\n    return a\n\nx = 2\n");
        let folds: Vec<(usize, usize)> = fold_ranges(py, Some(1), &rope).unwrap().iter().map(|r| (r.start_line, r.end_line)).collect();
        assert_eq!(folds, vec![(0, 2)]);
        forget_buffer(py);
    }

    fn kinds(spans: &[(usize, usize, Highlight)], line: &str) -> Vec<(String, Highlight)> {
        spans.iter().map(|&(a, b, k)| (line[a..b].to_owned(), k)).collect()
    }

    #[test]
    fn block_comments_and_strings_span_lines_and_follow_edits() {
        let buffer: BufferId = 9_000_001;
        assert!(set_buffer_language(buffer, language_for_path("a.rs")));
        let text = "/* one\n   two */\nfn main() {\n    let s = \"a\nb\";\n}\n";
        let rope = Rope::from_str(text);
        let lines = highlight_lines(buffer, Some(1), &rope, 0, 4).unwrap();
        assert_eq!(kinds(&lines[1], "   two */"), vec![("   two */".into(), Highlight::Comment)], "the comment's second line");
        assert!(kinds(&lines[2], "fn main() {").contains(&("fn".into(), Highlight::Keyword)));
        assert!(kinds(&lines[2], "fn main() {").contains(&("main".into(), Highlight::Function)));
        assert_eq!(kinds(&lines[4], "b\";"), vec![("b\"".into(), Highlight::String)], "the string's second line");

        // Closing the comment early: the next line is code again (an
        // incremental parse from the edit found between the texts).
        let mut edited = rope.clone();
        edited.insert(6, " */");
        let lines = highlight_lines(buffer, Some(2), &edited, 1, 1).unwrap();
        assert!(lines[0].iter().all(|s| s.2 != Highlight::Comment || s.0 > 3), "{:?}", lines[0]);
        forget_buffer(buffer);
        assert!(!has_language(buffer));
    }

    #[test]
    fn every_bundled_query_compiles() {
        for id in ["rust", "javascript", "typescript", "tsx", "python", "go", "json", "java", "bash", "c", "cpp", "css", "html", "yaml", "toml"] {
            assert!(lang(id).is_some(), "{id}");
        }
        let buffer: BufferId = 9_000_002;
        assert!(set_buffer_language(buffer, language_for_path("x.ts")));
        let line = "const t = `a ${b} c`; // done";
        let rope = Rope::from_str("const t = `a ${b} c`; // done\n");
        let spans = highlight_lines(buffer, None, &rope, 0, 0).unwrap();
        let got = kinds(&spans[0], line);
        assert!(got.contains(&("const".into(), Highlight::Keyword)), "{got:?}");
        assert!(got.contains(&("// done".into(), Highlight::Comment)), "{got:?}");
        assert!(got.iter().any(|(t, k)| t.starts_with('`') && *k == Highlight::String), "{got:?}");
        forget_buffer(buffer);
    }

    #[test]
    fn an_edit_is_found_between_two_texts() {
        let old = Rope::from_str("abc\ndef\n");
        let new = Rope::from_str("abc\ndXef\n");
        let e = edit_between(&old, &new).unwrap();
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (5, 5, 6));
        assert_eq!(e.start_position, Point { row: 1, column: 1 });
        assert!(edit_between(&old, &old.clone()).is_none());
        let e = edit_between(&Rope::from_str("aaa"), &Rope::from_str("aa")).unwrap();
        assert_eq!((e.start_byte, e.old_end_byte, e.new_end_byte), (2, 3, 2));
    }
}
