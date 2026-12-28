//! A language's structural rules, read from the same grammar JSON its
//! plugin ships for highlighting. Every field is optional; a grammar
//! without them simply gets no folding or definitions.

use std::collections::HashSet;

use regex::Regex;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RulesJson {
    line_comments: Vec<String>,
    block_comments: Vec<[String; 2]>,
    string_delimiters: Option<Vec<String>>,
    string_escape: Option<String>,
    brackets: Vec<[String; 2]>,
    folding: Option<FoldingJson>,
    word_pattern: Option<String>,
    keywords: Vec<String>,
    definitions: Vec<DefinitionJson>,
    imports: Vec<PatternJson>,
    import_resolution: Option<ImportResolution>,
    default_export: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FoldingJson {
    #[serde(default = "brackets_strategy")]
    strategy: String,
    #[serde(default)]
    block_comments: bool,
    #[serde(default = "two")]
    min_lines: u32,
}

fn brackets_strategy() -> String {
    "brackets".into()
}

fn two() -> u32 {
    2
}

#[derive(Debug, Deserialize)]
struct DefinitionJson {
    pattern: String,
    #[serde(default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct PatternJson {
    pattern: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportResolution {
    /// Tried in order after the specifier as written (".ts", ".js"…).
    pub extensions: Vec<String>,
    /// File stems tried inside a folder ("index").
    pub index_files: Vec<String>,
    /// Read `compilerOptions.baseUrl`/`paths` from tsconfig.json or
    /// jsconfig.json (aliases such as `@/components`).
    pub tsconfig_paths: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldStrategy {
    Brackets,
    Indent,
}

#[derive(Debug, Clone)]
pub struct Folding {
    pub strategy: FoldStrategy,
    pub block_comments: bool,
    /// A region spans at least this many lines (its first line included).
    pub min_lines: u32,
}

#[derive(Debug)]
pub struct Definition {
    pub pattern: Regex,
    pub kind: String,
}

/// Compiled rules for one language.
#[derive(Debug)]
pub struct Rules {
    pub line_comments: Vec<String>,
    pub block_comments: Vec<(String, String)>,
    /// Single-character string delimiters. A backtick spans lines and
    /// interpolates `${…}` (JavaScript template literals); the others end
    /// at the end of the line.
    pub string_delimiters: Vec<char>,
    pub string_escape: Option<char>,
    pub brackets: Vec<(char, char)>,
    pub folding: Option<Folding>,
    /// An identifier, unanchored ("[A-Za-z_$][A-Za-z0-9_$]*").
    pub word: Regex,
    pub word_source: String,
    pub keywords: HashSet<String>,
    pub definitions: Vec<Definition>,
    pub imports: Vec<Regex>,
    pub resolution: ImportResolution,
    pub default_export: Option<Regex>,
    /// File extensions of the language ("ts", "js"), from the plugin
    /// manifest: the workspace fallback only reads these files.
    pub extensions: Vec<String>,
}

const DEFAULT_WORD: &str = "[A-Za-z_][A-Za-z0-9_]*";

impl Rules {
    /// Parses a grammar file. Unknown keys (the highlighting ones) are
    /// ignored; a broken pattern is an error naming it.
    pub fn from_json(json: &str) -> Result<Rules, String> {
        let raw: RulesJson = serde_json::from_str(json).map_err(|e| format!("grammar JSON: {e}"))?;
        let word_source = raw.word_pattern.clone().unwrap_or_else(|| DEFAULT_WORD.to_string());
        let word = Regex::new(&word_source).map_err(|e| format!("wordPattern: {e}"))?;
        // `WORD` in a pattern stands for the language's identifier.
        let expand = |pattern: &str, what: &str| -> Result<Regex, String> {
            let source = format!("(?m){}", pattern.replace("WORD", &format!("(?:{word_source})")));
            Regex::new(&source).map_err(|e| format!("{what}: {e}"))
        };

        let mut definitions = Vec::new();
        for (i, def) in raw.definitions.iter().enumerate() {
            let pattern = expand(&def.pattern, &format!("definitions[{i}]"))?;
            if pattern.capture_names().all(|n| n != Some("name")) {
                return Err(format!("definitions[{i}]: needs a (?<name>…) group"));
            }
            definitions.push(Definition { pattern, kind: def.kind.clone() });
        }
        let mut imports = Vec::new();
        for (i, import) in raw.imports.iter().enumerate() {
            let pattern = expand(&import.pattern, &format!("imports[{i}]"))?;
            if pattern.capture_names().all(|n| n != Some("path")) {
                return Err(format!("imports[{i}]: needs a (?<path>…) group"));
            }
            imports.push(pattern);
        }
        let default_export = raw.default_export.as_deref().map(|p| expand(p, "defaultExport")).transpose()?;

        let single = |s: &str| {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };
        let brackets = raw
            .brackets
            .iter()
            .filter_map(|[open, close]| Some((single(open)?, single(close)?)))
            .collect();
        let string_delimiters = raw
            .string_delimiters
            .unwrap_or_else(|| vec!["\"".into(), "'".into()])
            .iter()
            .filter_map(|s| single(s))
            .collect();
        let folding = raw.folding.map(|f| Folding {
            strategy: if f.strategy == "indent" { FoldStrategy::Indent } else { FoldStrategy::Brackets },
            block_comments: f.block_comments,
            min_lines: f.min_lines.max(2),
        });

        Ok(Rules {
            line_comments: raw.line_comments.into_iter().filter(|s| !s.is_empty()).collect(),
            block_comments: raw
                .block_comments
                .into_iter()
                .filter(|[a, b]| !a.is_empty() && !b.is_empty())
                .map(|[a, b]| (a, b))
                .collect(),
            string_delimiters,
            string_escape: raw.string_escape.as_deref().map_or(Some('\\'), single),
            brackets,
            folding,
            word,
            word_source,
            keywords: raw.keywords.into_iter().collect(),
            definitions,
            imports,
            resolution: raw.import_resolution.unwrap_or_default(),
            default_export,
            extensions: Vec::new(),
        })
    }
}
