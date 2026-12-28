//! Line-local syntax colors from the language plugins' grammar JSON
//! (`plugins/languages/*/grammars/*.json`, the same files the macOS app
//! uses). Spike quality: strings, line comments, keywords, types, numbers
//! and calls; block comments spanning lines are not tracked yet.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Plain,
    Keyword,
    Type,
    String,
    Comment,
    Number,
    Call,
    Attribute,
    Heading,
}

impl Kind {
    /// A grammar's kind name ("heading", "keyword", …); unknown is plain.
    fn named(name: &str) -> Self {
        match name {
            "keyword" => Kind::Keyword,
            "type" => Kind::Type,
            "string" => Kind::String,
            "comment" => Kind::Comment,
            "number" => Kind::Number,
            "function" => Kind::Call,
            "attribute" => Kind::Attribute,
            "heading" => Kind::Heading,
            _ => Kind::Plain,
        }
    }
}

#[derive(Default)]
pub struct Grammar {
    /// The language's id ("rust"): what the core's folding and Jump to
    /// Definition rules are registered under.
    pub id: String,
    line_comments: Vec<String>,
    strings: Vec<char>,
    keywords: HashSet<String>,
    types: HashSet<String>,
    uppercase_is_type: bool,
    /// `"engine": "markdown"`: whole-line prefixes and inline spans instead
    /// of code rules.
    markdown: bool,
    line_prefixes: Vec<(String, Kind)>,
    inline_spans: Vec<(String, String, Kind)>,
}

/// Grammars by file name, then by file extension (lowercase, no dot).
#[derive(Default)]
pub struct Languages {
    by_ext: HashMap<String, std::rc::Rc<Grammar>>,
    by_name: HashMap<String, std::rc::Rc<Grammar>>,
}

impl Languages {
    /// Reads the grammars of every plugin folder, in order. Like the macOS
    /// app, extensions and file names are first-come: put installed plugins
    /// before bundled ones so a newer copy wins.
    pub fn from_plugins(folders: &[PathBuf]) -> Self {
        let mut out = Self::default();
        // The core's structural rules (folding, definitions) come from the
        // same grammars, as the macOS app's LanguageRegistry hands them over.
        // Registering again replaces a language; one no longer installed
        // stays registered but no file is set to it.
        for root in folders {
            let Ok(text) = std::fs::read_to_string(root.join("plugin.json")) else { continue };
            let Ok(manifest) = serde_json::from_str::<Value>(&text) else { continue };
            let langs = manifest["contributes"]["languages"].as_array().cloned().unwrap_or_default();
            for lang in langs {
                let Some(path) = lang["path"].as_str() else { continue };
                let Ok(json) = std::fs::read_to_string(root.join(path)) else { continue };
                let Ok(grammar) = serde_json::from_str::<Value>(&json) else { continue };
                let id = lang["id"].as_str().unwrap_or(path).to_owned();
                let extensions: Vec<String> = strings(&lang["extensions"]).collect();
                let _ = editor_core::syntax::register_language(&id, &json, &extensions);
                let mut grammar = Grammar::from_json(&grammar);
                grammar.id = id;
                let grammar = std::rc::Rc::new(grammar);
                for ext in strings(&lang["extensions"]) {
                    let key = ext.trim_start_matches('.').to_lowercase();
                    out.by_ext.entry(key).or_insert_with(|| grammar.clone());
                }
                for name in strings(&lang["filenames"]).filter(|n| !n.is_empty()) {
                    out.by_name.entry(name.to_lowercase()).or_insert_with(|| grammar.clone());
                }
            }
        }
        out
    }

    /// A file name wins over the extension: ".env.local" is env. A name
    /// claims itself and itself followed by a dot (".env" → ".env.prod").
    pub fn for_path(&self, path: &Path) -> Option<std::rc::Rc<Grammar>> {
        let name = path.file_name()?.to_str()?.to_lowercase();
        let mut stem = name.as_str();
        loop {
            if let Some(g) = self.by_name.get(stem) {
                return Some(g.clone());
            }
            match stem.rfind('.') {
                Some(dot) if dot > 0 => stem = &stem[..dot],
                _ => break,
            }
        }
        let ext = path.extension()?.to_str()?.to_lowercase();
        self.by_ext.get(&ext).cloned()
    }
}

fn strings(value: &Value) -> impl Iterator<Item = String> + '_ {
    value.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned))
}

impl Grammar {
    fn from_json(v: &Value) -> Self {
        Self {
            id: String::new(),
            line_comments: strings(&v["lineComments"]).collect(),
            strings: strings(&v["stringDelimiters"]).filter_map(|s| s.chars().next()).collect(),
            keywords: strings(&v["keywords"]).collect(),
            types: strings(&v["types"]).collect(),
            uppercase_is_type: v["uppercaseIsType"].as_bool().unwrap_or(false),
            markdown: v["engine"].as_str() == Some("markdown"),
            line_prefixes: v["linePrefixes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| Some((r["prefix"].as_str()?.to_owned(), Kind::named(r["kind"].as_str()?))))
                .filter(|(p, _)| !p.is_empty())
                .collect(),
            inline_spans: v["inlineSpans"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| Some((r["open"].as_str()?.to_owned(), r["close"].as_str()?.to_owned(), Kind::named(r["kind"].as_str()?))))
                .filter(|(o, c, _)| !o.is_empty() && !c.is_empty())
                .collect(),
        }
    }

    /// The language's first line-comment marker ("//", "#"…), if any.
    pub fn line_comment(&self) -> Option<&str> {
        self.line_comments.first().map(String::as_str)
    }

    /// Markdown, as the macOS app: a line starting (after spaces) with a
    /// prefix takes its color whole; otherwise inline spans are colored.
    fn markdown_runs(&self, line: &str) -> Vec<(usize, String, Kind)> {
        if line.is_empty() {
            return Vec::new();
        }
        if let Some((_, kind)) = self.line_prefixes.iter().find(|(p, _)| line.trim_start().starts_with(p.as_str())) {
            return vec![(0, line.to_owned(), *kind)];
        }
        let chars: Vec<char> = line.chars().collect();
        let mut out = Vec::new();
        let (mut i, mut plain) = (0, 0);
        while i < chars.len() {
            let Some((open, close, kind)) = self.inline_spans.iter().find(|(o, _, _)| starts_with(&chars, i, o)) else {
                i += 1;
                continue;
            };
            let mut end = i + open.chars().count();
            while end < chars.len() && !starts_with(&chars, end, close) {
                end += 1;
            }
            end = (end + close.chars().count()).min(chars.len());
            if plain < i {
                out.push((plain, chars[plain..i].iter().collect(), Kind::Plain));
            }
            out.push((i, chars[i..end].iter().collect(), *kind));
            (i, plain) = (end, end);
        }
        if plain < chars.len() {
            out.push((plain, chars[plain..].iter().collect(), Kind::Plain));
        }
        out
    }

    /// Splits one line (tabs already expanded) into colored runs, as
    /// `(start column, text, kind)`.
    pub fn runs(&self, line: &str) -> Vec<(usize, String, Kind)> {
        if self.markdown {
            return self.markdown_runs(line);
        }
        let chars: Vec<char> = line.chars().collect();
        let mut out: Vec<(usize, String, Kind)> = Vec::new();
        let mut push = |start: usize, end: usize, kind: Kind| {
            if start >= end {
                return;
            }
            let text: String = chars[start..end].iter().collect();
            match out.last_mut() {
                Some(last) if last.2 == kind && last.0 + last.1.chars().count() == start => last.1.push_str(&text),
                _ => out.push((start, text, kind)),
            }
        };
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if self.line_comments.iter().any(|lc| starts_with(&chars, i, lc)) {
                push(i, chars.len(), Kind::Comment);
                break;
            }
            if self.strings.contains(&c) {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != c {
                    j += if chars[j] == '\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(chars.len());
                push(i, end, Kind::String);
                i = end;
                continue;
            }
            if c.is_ascii_digit() {
                let mut j = i;
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '.') {
                    j += 1;
                }
                push(i, j, Kind::Number);
                i = j;
                continue;
            }
            if c.is_alphabetic() || c == '_' {
                let mut j = i;
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
                let word: String = chars[i..j].iter().collect();
                let kind = if self.keywords.contains(&word) {
                    Kind::Keyword
                } else if self.types.contains(&word) || (self.uppercase_is_type && c.is_uppercase()) {
                    Kind::Type
                } else if chars.get(j) == Some(&'(') || chars.get(j) == Some(&'!') {
                    Kind::Call
                } else {
                    Kind::Plain
                };
                push(i, j, kind);
                i = j;
                continue;
            }
            push(i, i + 1, Kind::Plain);
            i += 1;
        }
        out
    }
}

fn starts_with(chars: &[char], at: usize, prefix: &str) -> bool {
    let mut k = at;
    for p in prefix.chars() {
        if chars.get(k) != Some(&p) {
            return false;
        }
        k += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_wins_and_file_names_claim_dotted_variants() {
        let base = std::env::temp_dir().join(format!("korupsi-desktop-langs-{}", std::process::id()));
        let plugin = |dir: &str, kw: &str, names: &str| {
            let root = base.join(dir);
            std::fs::create_dir_all(root.join("grammars")).unwrap();
            std::fs::write(root.join("grammars/g.json"), format!(r#"{{"keywords":["{kw}"]}}"#)).unwrap();
            std::fs::write(
                root.join("plugin.json"),
                format!(r#"{{"name":"{dir}","contributes":{{"languages":[{{"id":"x","extensions":["rs"],"filenames":[{names}],"path":"grammars/g.json"}}]}}}}"#),
            )
            .unwrap();
            root
        };
        let installed = plugin("installed", "new", r#"".env""#);
        let bundled = plugin("bundled", "old", "");
        let langs = Languages::from_plugins(&[installed, bundled]);
        assert!(langs.for_path(Path::new("a.rs")).unwrap().keywords.contains("new"));
        assert!(langs.for_path(Path::new("dir/.env.local")).is_some());
        assert!(langs.for_path(Path::new("a.txt")).is_none());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn colors_a_rust_line() {
        let g = Grammar::from_json(&serde_json::json!({
            "lineComments": ["//"], "stringDelimiters": ["\""],
            "keywords": ["fn", "let"], "types": ["String"], "uppercaseIsType": true,
        }));
        let runs = g.runs(r#"let s: String = f("a\"b"); // hi"#);
        let kinds: Vec<_> = runs.iter().filter(|r| r.1.trim() != "").map(|r| (r.1.as_str(), r.2)).collect();
        assert_eq!(kinds[0], ("let", Kind::Keyword));
        assert!(kinds.contains(&("String", Kind::Type)));
        assert!(kinds.contains(&("f", Kind::Call)));
        assert!(kinds.contains(&(r#""a\"b""#, Kind::String)));
        assert_eq!(*kinds.last().unwrap(), ("// hi", Kind::Comment));
    }

    #[test]
    fn colors_markdown() {
        let g = Grammar::from_json(&serde_json::json!({
            "engine": "markdown",
            "linePrefixes": [{ "prefix": "#", "kind": "heading" }, { "prefix": ">", "kind": "comment" }],
            "inlineSpans": [{ "open": "`", "close": "`", "kind": "attribute" }],
        }));
        assert_eq!(g.runs("  # Title"), vec![(0, "  # Title".to_string(), Kind::Heading)]);
        assert_eq!(
            g.runs("run `cargo` now `open"),
            vec![
                (0, "run ".to_string(), Kind::Plain),
                (4, "`cargo`".to_string(), Kind::Attribute),
                (11, " now ".to_string(), Kind::Plain),
                (16, "`open".to_string(), Kind::Attribute),
            ]
        );
        // Words aren't treated as code.
        assert_eq!(g.runs("fn let"), vec![(0, "fn let".to_string(), Kind::Plain)]);
    }
}
