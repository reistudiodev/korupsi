//! Jump to Definition from grammar rules (no language server, no index):
//! the word under the cursor is looked up, in order, through this file's
//! imports (following the path to the file that defines it), then the
//! file itself, then the rest of the workspace. Open buffers are read with
//! their unsaved edits; other files from disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ropey::Rope;
use serde::Serialize;

use super::lexer::{self, Lexed};
use super::rules::Rules;
use crate::manager::{self, BufferId};

/// Files above this size are not scanned.
const MAX_SCAN_BYTES: usize = 4 * 1024 * 1024;
/// At most this many workspace results.
const MAX_RESULTS: usize = 20;

/// Where a definition is: 0-based line, UTF-16 column and length of the
/// name, so the editor can select it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub path: String,
    pub line: usize,
    pub character: usize,
    pub length: usize,
    /// "function", "class", … from the grammar; "import" for a package
    /// import that can't be followed; "file" for the top of a module.
    pub kind: String,
    /// The line, trimmed (for a list of several results).
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Imported {
    /// `import X from` / `const X = require(...)`
    Default,
    /// `import { a as b }`: the name in the other module.
    Named(String),
    /// `import * as ns`
    Namespace,
}

#[derive(Debug, Clone)]
struct Import {
    local: String,
    imported: Imported,
    path: String,
    /// Where the statement starts (for packages we can't follow).
    byte: usize,
}

/// Definitions of the word at `offset_utf16` in `buffer`. Empty when the
/// position isn't an identifier in code, or nothing defines it.
/// `cancel` stops the workspace scan.
pub fn find_definitions(buffer: BufferId, offset_utf16: usize, root: Option<&Path>, cancel: &AtomicBool) -> Vec<Location> {
    let Some(rules) = super::rules_for_buffer(buffer) else { return Vec::new() };
    let (rope, path) = {
        let manager = manager::lock_global();
        let Some(rope) = manager.rope_snapshot(buffer) else { return Vec::new() };
        (rope, manager.path(buffer))
    };
    if rope.len_bytes() > MAX_SCAN_BYTES {
        return Vec::new();
    }
    let current = path.map(PathBuf::from);
    let files = Files::new();
    find_in_text(&rope, current.as_deref(), offset_utf16, root, &rules, &files, cancel)
}

fn find_in_text(
    rope: &Rope,
    current: Option<&Path>,
    offset_utf16: usize,
    root: Option<&Path>,
    rules: &Rules,
    files: &Files,
    cancel: &AtomicBool,
) -> Vec<Location> {
    let text = rope.to_string();
    let char_index = rope.utf16_cu_to_char(offset_utf16.min(rope.len_utf16_cu()));
    let byte = rope.char_to_byte(char_index);
    let Some((start, end)) = word_at(&text, byte, rules) else { return Vec::new() };
    let word = &text[start..end];
    if rules.keywords.contains(word) {
        return Vec::new();
    }
    let lexed = lexer::lex(rope, rules, false);
    if !lexed.is_code(start) {
        return Vec::new();
    }
    let display = current.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let imports = parse_imports(&text, &lexed, rules);

    // `ns.name` where `ns` is `import * as ns`: look in that module.
    let before = text[..start].trim_end();
    if let Some(object) = before.strip_suffix('.').and_then(|s| word_ending(s, rules)) {
        if let Some(import) = imports.iter().find(|i| i.local == object && i.imported == Imported::Namespace) {
            if let Some(target) = resolve(&import.path, current, root, rules) {
                return definitions_in_file(&target, word, rules, files);
            }
        }
    } else if let Some(import) = imports.iter().find(|i| i.local == word) {
        let Some(target) = resolve(&import.path, current, root, rules) else {
            // A package (`react`): the import line is the best we can do.
            return vec![location(&display, &text, import.byte, 0, "import")];
        };
        let found = match &import.imported {
            Imported::Named(name) => definitions_in_file(&target, name, rules, files),
            Imported::Default => default_export(&target, rules, files),
            Imported::Namespace => Vec::new(),
        };
        if !found.is_empty() {
            return found;
        }
        // The module exists but the name wasn't found in it (a re-export,
        // say): open the module.
        return vec![Location {
            path: target.to_string_lossy().into_owned(),
            line: 0,
            character: 0,
            length: 0,
            kind: "file".into(),
            preview: String::new(),
        }];
    }

    // This file: definitions of `word`.
    let local = definitions_in_text(&text, &lexed, rules, word);

    // If the identifier under the cursor IS a definition itself (e.g. `function x()`
    // or `class Cart`), jumping to its definition would bring us to where we
    // already are. Instead, look up all call sites and usages (references).
    if local.iter().any(|(b, _)| *b == start) {
        let refs = find_references_in_text(
            &text,
            &lexed,
            word,
            rules,
            files,
            current,
            root,
            cancel,
            &local,
        );
        if !refs.is_empty() {
            return refs;
        }
        return Vec::new();
    }

    if let Some(&(byte, ref kind)) = local
        .iter()
        .filter(|(b, _)| *b <= start)
        .next_back()
        .or_else(|| local.first())
    {
        if byte == start {
            let refs = find_references_in_text(
                &text,
                &lexed,
                word,
                rules,
                files,
                current,
                root,
                cancel,
                &local,
            );
            if !refs.is_empty() {
                return refs;
            }
            return Vec::new();
        }
        return vec![location(&display, &text, byte, word.len(), kind)];
    }

    match root {
        Some(root) => workspace_definitions(root, word, rules, files, current, cancel),
        None => Vec::new(),
    }
}

// ── Words ───────────────────────────────────────────────────────────────

/// The identifier containing `byte` (or ending right at it).
fn word_at(text: &str, byte: usize, rules: &Rules) -> Option<(usize, usize)> {
    let byte = byte.min(text.len());
    let line_start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[byte..].find('\n').map_or(text.len(), |i| byte + i);
    let line = &text[line_start..line_end];
    let column = byte - line_start;
    rules
        .word
        .find_iter(line)
        .find(|m| m.start() <= column && column <= m.end())
        .map(|m| (line_start + m.start(), line_start + m.end()))
}

/// The identifier `text` ends with ("ns" in "… ns").
fn word_ending<'a>(text: &'a str, rules: &Rules) -> Option<&'a str> {
    let text = text.trim_end();
    rules.word.find_iter(text).last().filter(|m| m.end() == text.len()).map(|m| m.as_str())
}

// ── Imports ─────────────────────────────────────────────────────────────

fn parse_imports(text: &str, lexed: &Lexed, rules: &Rules) -> Vec<Import> {
    let mut imports = Vec::new();
    for pattern in &rules.imports {
        for caps in pattern.captures_iter(text) {
            let whole = caps.get(0).unwrap();
            if !lexed.is_code(whole.start()) {
                continue;
            }
            let Some(path) = caps.name("path") else { continue };
            let path = path.as_str().to_string();
            let byte = whole.start();
            if let Some(local) = caps.name("default") {
                imports.push(Import { local: local.as_str().into(), imported: Imported::Default, path: path.clone(), byte });
            }
            if let Some(namespace) = caps.name("namespace") {
                imports.push(Import { local: namespace.as_str().into(), imported: Imported::Namespace, path: path.clone(), byte });
            }
            if let Some(named) = caps.name("named") {
                for item in named.as_str().split(',') {
                    // `type X` (TypeScript), `a as b`, `a: b` (require destructuring).
                    let item = item.trim().trim_start_matches("type ").trim();
                    let (name, local) = match item.split_once(" as ").or_else(|| item.split_once(':')) {
                        Some((name, local)) => (name.trim(), local.trim()),
                        None => (item, item),
                    };
                    if name.is_empty() || local.is_empty() {
                        continue;
                    }
                    imports.push(Import {
                        local: local.into(),
                        imported: Imported::Named(name.into()),
                        path: path.clone(),
                        byte,
                    });
                }
            }
        }
    }
    imports
}

/// The file an import specifier points at: relative paths, then
/// tsconfig/jsconfig aliases. `None` for packages.
fn resolve(spec: &str, current: Option<&Path>, root: Option<&Path>, rules: &Rules) -> Option<PathBuf> {
    let dir = current.and_then(Path::parent)?;
    let mut bases: Vec<PathBuf> = Vec::new();
    if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        bases.push(dir.join(spec));
    } else if spec.starts_with('/') {
        bases.push(PathBuf::from(spec));
    } else if rules.resolution.tsconfig_paths {
        if let Some(config) = TsConfig::find(dir, root) {
            bases = config.candidates(spec);
        }
    }
    bases.iter().find_map(|base| try_file(base, rules))
}

fn try_file(base: &Path, rules: &Rules) -> Option<PathBuf> {
    let resolution = &rules.resolution;
    let mut candidates = vec![base.to_path_buf()];
    let as_string = base.to_string_lossy();
    for ext in &resolution.extensions {
        candidates.push(PathBuf::from(format!("{as_string}{ext}")));
    }
    // ESM TypeScript imports "./x.js" meaning "./x.ts".
    if base.extension().is_some() {
        for ext in &resolution.extensions {
            candidates.push(base.with_extension(ext.trim_start_matches('.')));
        }
    }
    for index in &resolution.index_files {
        for ext in &resolution.extensions {
            candidates.push(base.join(format!("{index}{ext}")));
        }
    }
    candidates.into_iter().find(|p| p.is_file()).map(|p| p.canonicalize().unwrap_or(p))
}

/// `compilerOptions.baseUrl` and `paths` of the nearest tsconfig.json or
/// jsconfig.json.
struct TsConfig {
    base_url: PathBuf,
    paths: Vec<(String, Vec<String>)>,
}

impl TsConfig {
    fn find(start: &Path, root: Option<&Path>) -> Option<TsConfig> {
        let mut dir = Some(start);
        while let Some(current) = dir {
            for name in ["tsconfig.json", "jsconfig.json"] {
                let file = current.join(name);
                if let Ok(text) = std::fs::read_to_string(&file) {
                    if let Some(config) = Self::parse(&text, current) {
                        return Some(config);
                    }
                }
            }
            if root.is_some_and(|r| current == r) {
                break;
            }
            dir = current.parent();
        }
        None
    }

    fn parse(text: &str, dir: &Path) -> Option<TsConfig> {
        let value: serde_json::Value = serde_json::from_str(&lenient_json(text)).ok()?;
        let options = value.get("compilerOptions")?;
        let base_url = options.get("baseUrl").and_then(|v| v.as_str()).map_or(dir.to_path_buf(), |b| dir.join(b));
        let paths = options
            .get("paths")
            .and_then(|v| v.as_object())
            .map(|map| {
                map.iter()
                    .map(|(key, targets)| {
                        let targets = targets
                            .as_array()
                            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
                            .unwrap_or_default();
                        (key.clone(), targets)
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(TsConfig { base_url, paths })
    }

    fn candidates(&self, spec: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for (pattern, targets) in &self.paths {
            let rest = match pattern.strip_suffix('*') {
                Some(prefix) => spec.strip_prefix(prefix),
                None => (pattern == spec).then_some(""),
            };
            if let Some(rest) = rest {
                out.extend(targets.iter().map(|t| self.base_url.join(t.replace('*', rest))));
            }
        }
        out.push(self.base_url.join(spec));
        out
    }
}

/// tsconfig allows comments and trailing commas; serde_json doesn't.
fn lenient_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for next in chars.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            _ => out.push(c),
        }
    }
    // Trailing commas before } or ].
    regex::Regex::new(r",(\s*[}\]])").map(|re| re.replace_all(&out, "$1").into_owned()).unwrap_or(out)
}

// ── Definitions ─────────────────────────────────────────────────────────

/// `(byte of the name, kind)` of every definition of `name`, in order.
fn definitions_in_text(text: &str, lexed: &Lexed, rules: &Rules, name: &str) -> Vec<(usize, String)> {
    if rules.keywords.contains(name) {
        return Vec::new();
    }
    let mut found: Vec<(usize, String)> = Vec::new();
    for definition in &rules.definitions {
        for caps in definition.pattern.captures_iter(text) {
            let Some(m) = caps.name("name") else { continue };
            if m.as_str() == name && lexed.is_code(m.start()) {
                found.push((m.start(), definition.kind.clone()));
            }
        }
    }
    found.sort_by_key(|(byte, _)| *byte);
    found.dedup_by_key(|(byte, _)| *byte);
    found
}

fn definitions_in_file(path: &Path, name: &str, rules: &Rules, files: &Files) -> Vec<Location> {
    let Some(text) = files.read(path) else { return Vec::new() };
    let lexed = lexer::lex(&Rope::from_str(&text), rules, false);
    let display = path.to_string_lossy();
    definitions_in_text(&text, &lexed, rules, name)
        .into_iter()
        .map(|(byte, kind)| location(&display, &text, byte, name.len(), &kind))
        .collect()
}

/// `export default …` of a module: the definition it names, or the
/// export line itself.
fn default_export(path: &Path, rules: &Rules, files: &Files) -> Vec<Location> {
    let Some(pattern) = &rules.default_export else { return Vec::new() };
    let Some(text) = files.read(path) else { return Vec::new() };
    let lexed = lexer::lex(&Rope::from_str(&text), rules, false);
    let display = path.to_string_lossy();
    for caps in pattern.captures_iter(&text) {
        let whole = caps.get(0).unwrap();
        if !lexed.is_code(whole.start()) {
            continue;
        }
        if let Some(name) = caps.name("name") {
            let defs = definitions_in_text(&text, &lexed, rules, name.as_str());
            if let Some((byte, kind)) = defs.into_iter().next() {
                return vec![location(&display, &text, byte, name.len(), &kind)];
            }
            return vec![location(&display, &text, name.start(), name.len(), "export")];
        }
        return vec![location(&display, &text, whole.start(), 0, "export")];
    }
    Vec::new()
}

/// Definitions of `name` in every other file of the language under `root`.
fn workspace_definitions(
    root: &Path,
    name: &str,
    rules: &Rules,
    files: &Files,
    current: Option<&Path>,
    cancel: &AtomicBool,
) -> Vec<Location> {
    let current = current.and_then(|p| p.canonicalize().ok());
    let mut results = Vec::new();
    for relative in crate::search::list_files(root, 200_000) {
        if cancel.load(Ordering::Relaxed) || results.len() >= MAX_RESULTS {
            break;
        }
        let extension = relative.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        if !rules.extensions.contains(&extension) {
            continue;
        }
        let path = root.join(&relative);
        if current.as_deref().is_some_and(|c| path.canonicalize().ok().as_deref() == Some(c)) {
            continue;
        }
        let Some(text) = files.read(&path) else { continue };
        // Cheap filter before any regex or lexing.
        if !text.contains(name) {
            continue;
        }
        let has_candidate = rules.definitions.iter().any(|d| {
            d.pattern.captures_iter(&text).any(|c| c.name("name").is_some_and(|m| m.as_str() == name))
        });
        if !has_candidate {
            continue;
        }
        let lexed = lexer::lex(&Rope::from_str(&text), rules, false);
        let display = path.to_string_lossy();
        for (byte, kind) in definitions_in_text(&text, &lexed, rules, name) {
            results.push(location(&display, &text, byte, name.len(), &kind));
            if results.len() >= MAX_RESULTS {
                break;
            }
        }
    }
    results
}

// ── References and Callers ──────────────────────────────────────────────

fn is_call_syntax(after: &str) -> bool {
    let after = after.trim_start();
    if after.starts_with('(') {
        return true;
    }
    if let Some(rest) = after.strip_prefix("::<") {
        if let Some(close) = rest.find('>') {
            let following = rest[close + 1..].trim_start();
            if following.starts_with('(') {
                return true;
            }
        }
    }
    if let Some(rest) = after.strip_prefix('<') {
        if let Some(close) = rest.find('>') {
            let following = rest[close + 1..].trim_start();
            if following.starts_with('(') {
                return true;
            }
        }
    }
    false
}

fn scan_file_references(
    display: &str,
    text: &str,
    lexed: &Lexed,
    word: &str,
    rules: &Rules,
    defs: &[(usize, String)],
    calls: &mut Vec<Location>,
    refs: &mut Vec<Location>,
    imports: &mut Vec<Location>,
    cancel: &AtomicBool,
) {
    if !text.contains(word) {
        return;
    }

    for (byte, _) in text.match_indices(word) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }

        // Verify that this is an exact whole-word identifier match
        let Some((start, end)) = word_at(text, byte, rules) else { continue };
        if start != byte || end != byte + word.len() {
            continue;
        }

        // Must be in code (not in comments or strings)
        if !lexed.is_code(byte) {
            continue;
        }

        // Skip any definition of this name in this file
        if defs.iter().any(|(b, _)| *b == byte) {
            continue;
        }

        let line_start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[byte..].find('\n').map_or(text.len(), |i| byte + i);
        let line = &text[line_start..line_end];
        let trimmed_line = line.trim_start();

        let after = &text[end..];
        let is_call = is_call_syntax(after);

        let is_import = trimmed_line.starts_with("import ")
            || trimmed_line.starts_with("import{")
            || trimmed_line.starts_with("use ")
            || trimmed_line.starts_with("from ")
            || (trimmed_line.contains("require(") && !trimmed_line.starts_with(word));

        if is_call {
            calls.push(location(display, text, byte, word.len(), "call"));
        } else if is_import {
            imports.push(location(display, text, byte, word.len(), "import"));
        } else {
            refs.push(location(display, text, byte, word.len(), "reference"));
        }
    }
}

fn workspace_references(
    root: &Path,
    name: &str,
    rules: &Rules,
    files: &Files,
    current: Option<&Path>,
    cancel: &AtomicBool,
    calls: &mut Vec<Location>,
    refs: &mut Vec<Location>,
    imports: &mut Vec<Location>,
) {
    let current = current.and_then(|p| p.canonicalize().ok());
    for relative in crate::search::list_files(root, 200_000) {
        if cancel.load(Ordering::Relaxed) || calls.len() + refs.len() >= MAX_RESULTS {
            break;
        }
        let extension = relative.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        if !rules.extensions.contains(&extension) {
            continue;
        }
        let path = root.join(&relative);
        if current.as_deref().is_some_and(|c| path.canonicalize().ok().as_deref() == Some(c)) {
            continue;
        }
        let Some(text) = files.read(&path) else { continue };
        if !text.contains(name) {
            continue;
        }
        let lexed = lexer::lex(&Rope::from_str(&text), rules, false);
        let defs = definitions_in_text(&text, &lexed, rules, name);
        let display = path.to_string_lossy();
        scan_file_references(
            &display,
            &text,
            &lexed,
            name,
            rules,
            &defs,
            calls,
            refs,
            imports,
            cancel,
        );
    }
}

fn find_references_in_text(
    text: &str,
    lexed: &Lexed,
    word: &str,
    rules: &Rules,
    files: &Files,
    current: Option<&Path>,
    root: Option<&Path>,
    cancel: &AtomicBool,
    local_defs: &[(usize, String)],
) -> Vec<Location> {
    let display = current.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut calls = Vec::new();
    let mut refs = Vec::new();
    let mut imports = Vec::new();

    scan_file_references(
        &display,
        text,
        lexed,
        word,
        rules,
        local_defs,
        &mut calls,
        &mut refs,
        &mut imports,
        cancel,
    );

    if let Some(root) = root {
        workspace_references(
            root,
            word,
            rules,
            files,
            current,
            cancel,
            &mut calls,
            &mut refs,
            &mut imports,
        );
    }

    if !calls.is_empty() {
        let mut results = calls;
        results.extend(refs);
        results.truncate(MAX_RESULTS);
        return results;
    }

    if !refs.is_empty() {
        refs.truncate(MAX_RESULTS);
        return refs;
    }

    imports.truncate(MAX_RESULTS);
    imports
}

// ── Files and positions ─────────────────────────────────────────────────

/// Reads files, preferring open buffers (unsaved edits).
struct Files {
    open: HashMap<PathBuf, Rope>,
}

impl Files {
    fn new() -> Files {
        let documents = manager::lock_global().open_documents();
        let open = documents
            .into_iter()
            .map(|(path, rope)| (std::fs::canonicalize(&path).unwrap_or_else(|_| PathBuf::from(path)), rope))
            .collect();
        Files { open }
    }

    fn read(&self, path: &Path) -> Option<String> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(rope) = self.open.get(&canonical) {
            return (rope.len_bytes() <= MAX_SCAN_BYTES).then(|| rope.to_string());
        }
        let size = std::fs::metadata(path).ok()?.len() as usize;
        if size > MAX_SCAN_BYTES {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }
}

fn location(path: &str, text: &str, byte: usize, byte_len: usize, kind: &str) -> Location {
    let line_start = text[..byte].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[byte..].find('\n').map_or(text.len(), |i| byte + i);
    let line = text[..line_start].matches('\n').count();
    let preview: String = text[line_start..line_end].trim().chars().take(160).collect();
    Location {
        path: path.to_string(),
        line,
        character: text[line_start..byte].encode_utf16().count(),
        length: text[byte..(byte + byte_len).min(text.len())].encode_utf16().count(),
        kind: kind.to_string(),
        preview,
    }
}

#[cfg(test)]
pub(crate) fn find_in_text_for_tests(
    text: &str,
    current: &Path,
    offset_utf16: usize,
    root: &Path,
    rules: &Rules,
) -> Vec<Location> {
    let files = Files { open: HashMap::new() };
    find_in_text(&Rope::from_str(text), Some(current), offset_utf16, Some(root), rules, &files, &AtomicBool::new(false))
}
