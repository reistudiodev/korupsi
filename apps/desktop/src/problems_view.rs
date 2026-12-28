//! The Problems panel under the editor (View ▸ Problems, ⇧⌘M), as VS
//! Code's: every problem the language servers report, grouped by file, with
//! Errors / Warnings / Infos toggles and a text filter; clicking one opens
//! it. Also what plugins read through `editor/getDiagnostics`.

use std::path::{Path, PathBuf};

use korupsi_lsp::Severity;
use serde_json::{json, Value};

/// Which problems show.
#[derive(Clone, Debug)]
pub struct Filter {
    pub errors: bool,
    pub warnings: bool,
    pub infos: bool,
    /// Words that must all appear in the message, source or file path.
    pub text: String,
}

impl Default for Filter {
    fn default() -> Self {
        Self { errors: true, warnings: true, infos: true, text: String::new() }
    }
}

impl Filter {
    fn takes(&self, severity: Severity) -> bool {
        match severity {
            Severity::Error => self.errors,
            Severity::Warning => self.warnings,
            _ => self.infos,
        }
    }
}

/// One row: a file's header (`severity` 0) or one of its problems.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// 0 a file header; 1 error, 2 warning, 3 info, 4 hint.
    pub severity: i32,
    /// File header: its name; a problem: the message.
    pub text: String,
    /// File header: its folder; a problem: "rustc(E0425)".
    pub detail: String,
    /// File header: how many problems; a problem: "[Ln 3, Col 5]".
    pub place: String,
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    pub len: usize,
}

/// One problem as `lsp::all_problems` gives them, plus its source.
pub type Problem = (PathBuf, usize, usize, usize, Severity, String, String);

/// The panel's rows for `problems` under `filter`, files in path order
/// (errors first inside each), and the counts shown in the header
/// (errors, warnings, infos) before filtering.
pub fn rows(root: &Path, problems: &[Problem], filter: &Filter) -> (Vec<Row>, [usize; 3]) {
    let mut counts = [0; 3];
    for p in problems {
        counts[match p.4 {
            Severity::Error => 0,
            Severity::Warning => 1,
            _ => 2,
        }] += 1;
    }
    let words: Vec<String> = filter.text.to_lowercase().split_whitespace().map(str::to_owned).collect();
    let mut kept: Vec<&Problem> = problems
        .iter()
        .filter(|p| filter.takes(p.4))
        .filter(|p| {
            let hay = format!("{} {} {}", p.5, p.6, crate::sidebar::relative(root, &p.0)).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .collect();
    kept.sort_by(|a, b| (&a.0, a.4, a.1, a.2).cmp(&(&b.0, b.4, b.1, b.2)));
    let mut out = Vec::new();
    let mut i = 0;
    while i < kept.len() {
        let path = &kept[i].0;
        let n = kept[i..].iter().take_while(|p| &p.0 == path).count();
        let rel = crate::sidebar::relative(root, path);
        let (dir, name) = match rel.rsplit_once('/') {
            Some((d, n)) => (d.to_owned(), n.to_owned()),
            None => (String::new(), rel.clone()),
        };
        out.push(Row { severity: 0, text: name, detail: dir, place: n.to_string(), path: path.clone(), line: 0, col: 0, len: 0 });
        for p in &kept[i..i + n] {
            out.push(Row {
                severity: p.4 as i32,
                text: p.5.clone(),
                detail: p.6.clone(),
                place: format!("[Ln {}, Col {}]", p.1 + 1, p.2 + 1),
                path: p.0.clone(),
                line: p.1,
                col: p.2,
                len: p.3,
            });
        }
        i += n;
    }
    (out, counts)
}

/// `editor/getDiagnostics` for a plugin: every problem, or one file's
/// (`path`, relative to the workspace or absolute), as
/// `[{path, relativePath, line, character, length, severity, message, source}]`
/// (0-based line, UTF-16 column, severity "error" | "warning" | "info" | "hint").
pub fn to_json(root: &Path, problems: &[Problem], only: Option<&Path>) -> Value {
    let items: Vec<Value> = problems
        .iter()
        .filter(|p| only.is_none_or(|o| p.0 == o))
        .map(|p| {
            json!({
                "path": p.0.to_string_lossy(),
                "relativePath": crate::sidebar::relative(root, &p.0),
                "line": p.1,
                "character": p.2,
                "length": p.3,
                "severity": match p.4 {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Information => "info",
                    Severity::Hint => "hint",
                },
                "message": p.5,
                "source": p.6,
            })
        })
        .collect();
    Value::Array(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problems() -> Vec<Problem> {
        let root = Path::new("/w");
        vec![
            (root.join("src/b.rs"), 4, 2, 1, Severity::Warning, "unused variable `x`".into(), "rustc".into()),
            (root.join("src/a.rs"), 9, 0, 3, Severity::Error, "cannot find value `y`".into(), "rustc(E0425)".into()),
            (root.join("src/b.rs"), 1, 0, 1, Severity::Error, "mismatched types".into(), "rustc(E0308)".into()),
            (root.join("main.py"), 0, 0, 1, Severity::Information, "import sorted".into(), "Ruff".into()),
        ]
    }

    #[test]
    fn grouped_by_file_errors_first() {
        let (rows, counts) = rows(Path::new("/w"), &problems(), &Filter::default());
        assert_eq!(counts, [2, 1, 1]);
        let lines: Vec<String> = rows.iter().map(|r| format!("{} {}", r.severity, r.text)).collect();
        assert_eq!(
            lines,
            ["0 main.py", "3 import sorted", "0 a.rs", "1 cannot find value `y`", "0 b.rs", "1 mismatched types", "2 unused variable `x`"]
        );
        assert_eq!(rows[2].detail, "src");
        assert_eq!(rows[4].place, "2");
        assert_eq!(rows[5].place, "[Ln 2, Col 1]");
    }

    #[test]
    fn toggles_and_text_filter() {
        let only_errors = Filter { warnings: false, infos: false, ..Filter::default() };
        let (r, counts) = rows(Path::new("/w"), &problems(), &only_errors);
        assert_eq!(counts, [2, 1, 1], "counts are before filtering");
        assert_eq!(r.iter().filter(|r| r.severity > 0).count(), 2);
        let text = Filter { text: "B.RS unused".into(), ..Filter::default() };
        let (r, _) = rows(Path::new("/w"), &problems(), &text);
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[1].text, "unused variable `x`");
    }

    #[test]
    fn plugins_get_json() {
        let v = to_json(Path::new("/w"), &problems(), Some(Path::new("/w/src/a.rs")));
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["severity"], "error");
        assert_eq!(v[0]["relativePath"], "src/a.rs");
        assert_eq!(v[0]["line"], 9);
        assert_eq!(to_json(Path::new("/w"), &problems(), None).as_array().unwrap().len(), 4);
    }
}
