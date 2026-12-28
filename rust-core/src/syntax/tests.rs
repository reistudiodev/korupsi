use super::folding::{fold_ranges, FoldKind, FoldRange};
use super::lexer;
use super::rules::Rules;
use ropey::Rope;

const JS: &str = r#"{
    "lineComments": ["//"],
    "blockComments": [["/*", "*/"]],
    "stringDelimiters": ["\"", "'", "`"],
    "brackets": [["{", "}"], ["[", "]"], ["(", ")"]],
    "folding": { "strategy": "brackets", "blockComments": true },
    "wordPattern": "[A-Za-z_$][A-Za-z0-9_$]*",
    "keywords": ["if", "for", "while", "return", "function", "class", "const"]
}"#;

fn js() -> Rules {
    Rules::from_json(JS).unwrap()
}

fn folds(source: &str, rules: &Rules) -> Vec<(usize, usize)> {
    fold_ranges(&Rope::from_str(source), rules).iter().map(|r| (r.start_line, r.end_line)).collect()
}

#[test]
fn functions_and_classes_fold_to_the_line_before_the_closer() {
    let source = "\
function a() {
  return 1;
}
class B {
  m() {
    x();
  }
}
";
    // a: hides line 1; B: hides 4..=6; m: hides line 5.
    assert_eq!(folds(source, &js()), vec![(0, 1), (3, 6), (4, 5)]);
}

#[test]
fn brackets_in_strings_comments_and_templates_do_not_fold() {
    let source = "\
const s = \"{\";
// {
/* { */ const t = '}';
const u = `${ {a: 1}.a } {
not code {
`;
f(`a${b}c`, {
  k: 1,
});
";
    // Only the object passed to f (lines 6..8) folds; the template literal
    // spanning lines 3–5 is a string, not a block.
    assert_eq!(folds(source, &js()), vec![(6, 7)]);
}

#[test]
fn arrays_objects_and_calls_spanning_lines_fold() {
    let source = "\
const list = [
  1,
  2,
];
foo(
  a,
  b
);
";
    assert_eq!(folds(source, &js()), vec![(0, 2), (4, 6)]);
}

#[test]
fn block_comments_fold_whole() {
    let source = "/**\n * Docs\n * more\n */\nfunction f() {}\n";
    let ranges = fold_ranges(&Rope::from_str(source), &js());
    assert_eq!(ranges, vec![FoldRange { start_line: 0, end_line: 3, kind: FoldKind::Comment }]);
}

#[test]
fn one_region_per_first_line() {
    // `({` opens two brackets on line 0; one region is reported.
    let source = "foo({\n  a: 1,\n  b: 2,\n});\n";
    assert_eq!(folds(source, &js()), vec![(0, 2)]);
}

#[test]
fn unbalanced_brackets_are_tolerated() {
    let source = "function a() {\n  if (x) {\n    y();\n}\nz();\n";
    // The inner `if {` closes at line 3; the function never closes.
    assert_eq!(folds(source, &js()), vec![(1, 2)]);
}

#[test]
fn indentation_strategy_for_python() {
    let rules = Rules::from_json(r##"{"lineComments": ["#"], "folding": {"strategy": "indent"}}"##).unwrap();
    let source = "\
class A:
    def f(self):
        return 1

    def g(self):
        pass
x = 1
";
    assert_eq!(folds(source, &rules), vec![(0, 5), (1, 2), (4, 5)]);
}

#[test]
fn no_folding_rules_means_no_regions() {
    let rules = Rules::from_json(r#"{"keywords": ["fn"]}"#).unwrap();
    assert!(folds("fn a() {\n  1\n}\n", &rules).is_empty());
}

#[test]
fn lexer_marks_strings_and_comments_as_non_code() {
    let source = "let a = \"x\"; // c\nb";
    let lexed = lexer::lex(&Rope::from_str(source), &js(), false);
    assert!(lexed.is_code(0), "let");
    assert!(!lexed.is_code(9), "inside the string");
    assert!(!lexed.is_code(15), "inside the comment");
    assert!(lexed.is_code(source.len() - 1), "b on the next line");
}

#[test]
fn bad_patterns_are_reported() {
    let error = Rules::from_json(r#"{"definitions": [{"pattern": "(unclosed", "kind": "x"}]}"#).unwrap_err();
    assert!(error.contains("definitions[0]"), "{error}");
    let error = Rules::from_json(r#"{"definitions": [{"pattern": "function WORD", "kind": "x"}]}"#).unwrap_err();
    assert!(error.contains("name"), "{error}");
}

#[test]
fn buffers_get_folds_through_their_language() {
    super::register_language("test.js", JS, &["js".into()]).unwrap();
    let text = "function a() {\n  1;\n}\n";
    let id = crate::manager::lock_global().open(text);
    assert!(super::buffer_fold_ranges(id).is_empty(), "no language yet");
    super::set_buffer_language(id, Some("test.js"));
    assert_eq!(super::buffer_fold_ranges(id).len(), 1);
    super::set_buffer_language(id, Some("unknown.lang"));
    assert!(super::buffer_fold_ranges(id).is_empty());
    crate::manager::lock_global().close(id);
}

// ── Jump to Definition ──────────────────────────────────────────────────

mod definitions {
    use super::super::definition::find_in_text_for_tests;
    use super::super::rules::Rules;
    use std::path::{Path, PathBuf};

    const GRAMMAR: &str = include_str!("../../../plugins/languages/javascript/grammars/javascript.json");

    fn rules() -> Rules {
        let mut rules = Rules::from_json(GRAMMAR).expect("shipped JavaScript grammar loads");
        rules.extensions = vec!["ts".into(), "tsx".into(), "js".into()];
        rules
    }

    /// A throwaway project: `files` are (relative path, contents).
    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("korupsi-def-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        root.canonicalize().unwrap()
    }

    /// Definitions of the `n`-th occurrence of `word` in `file`.
    fn jump(root: &Path, file: &str, word: &str, n: usize) -> Vec<(String, usize, usize, String)> {
        let path = root.join(file);
        let text = std::fs::read_to_string(&path).unwrap();
        let byte = text.match_indices(word).nth(n).unwrap_or_else(|| panic!("no {word} #{n}")).0;
        let offset = text[..byte].encode_utf16().count() + 1;
        find_in_text_for_tests(&text, &path, offset, root, &rules())
            .into_iter()
            .map(|l| {
                // Results may come back canonical (`\\?\` on Windows) and
                // with `\` separators; compare as forward-slash relative paths.
                let path = Path::new(&l.path);
                let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
                let relative = path
                    .strip_prefix(root)
                    .or_else(|_| path.strip_prefix(&canonical_root))
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or(l.path.clone());
                (relative, l.line, l.character, l.kind)
            })
            .collect()
    }

    #[test]
    fn local_function_class_variable_and_method() {
        let root = project("local", &[(
            "a.ts",
            "function add(a, b) { return a + b; }\n\
             class Cart {\n  total() {\n    return add(1, 2);\n  }\n}\n\
             const fmt = (x) => `${x}`;\n\
             new Cart().total(); fmt(add(3, 4));\n",
        )]);
        assert_eq!(jump(&root, "a.ts", "add", 1), vec![("a.ts".into(), 0, 9, "function".into())]);
        assert_eq!(jump(&root, "a.ts", "Cart", 1), vec![("a.ts".into(), 1, 6, "class".into())]);
        assert_eq!(jump(&root, "a.ts", "fmt", 1), vec![("a.ts".into(), 6, 6, "variable".into())]);
        assert_eq!(jump(&root, "a.ts", "total", 1), vec![("a.ts".into(), 2, 2, "method".into())]);
    }

    #[test]
    fn named_aliased_default_namespace_and_require_imports() {
        let root = project("imports", &[
            ("src/util.ts", "export function slug(s) { return s; }\nexport const PI = 3.14;\n"),
            ("src/Button.tsx", "export default function Button() { return null; }\n"),
            ("src/store/index.ts", "export class Store {}\n"),
            ("src/legacy.js", "function helper() {}\nmodule.exports = { helper };\n"),
            ("src/app.ts", "import Button from './Button';\n\
                            import { slug, PI as Pi } from './util';\n\
                            import * as util from './util';\n\
                            import { Store } from './store';\n\
                            const { helper } = require('./legacy');\n\
                            import React from 'react';\n\
                            slug(Pi); util.slug('x'); new Store(); Button(); helper(); React;\n"),
        ]);
        assert_eq!(jump(&root, "src/app.ts", "slug", 1), vec![("src/util.ts".into(), 0, 16, "function".into())]);
        assert_eq!(jump(&root, "src/app.ts", "Pi", 1), vec![("src/util.ts".into(), 1, 13, "variable".into())], "`PI as Pi` follows PI");
        assert_eq!(jump(&root, "src/app.ts", "slug", 2), vec![("src/util.ts".into(), 0, 16, "function".into())], "util.slug");
        assert_eq!(jump(&root, "src/app.ts", "Store", 1), vec![("src/store/index.ts".into(), 0, 13, "class".into())], "folder → index.ts");
        assert_eq!(jump(&root, "src/app.ts", "Button", 2), vec![("src/Button.tsx".into(), 0, 24, "function".into())], "default export");
        assert_eq!(jump(&root, "src/app.ts", "helper", 1), vec![("src/legacy.js".into(), 0, 9, "function".into())], "require destructuring");
        assert_eq!(jump(&root, "src/app.ts", "React", 1), vec![("src/app.ts".into(), 5, 0, "import".into())], "packages stop at the import");
    }

    #[test]
    fn tsconfig_path_aliases() {
        let root = project("alias", &[
            ("tsconfig.json", "{\n  // comments are allowed\n  \"compilerOptions\": {\n    \"baseUrl\": \".\",\n    \"paths\": { \"@/*\": [\"src/*\"], },\n  },\n}\n"),
            ("src/lib/api.ts", "export async function fetchUser(id) {}\n"),
            ("src/pages/home.ts", "import { fetchUser } from '@/lib/api';\nfetchUser(1);\n"),
        ]);
        assert_eq!(jump(&root, "src/pages/home.ts", "fetchUser", 1), vec![("src/lib/api.ts".into(), 0, 22, "function".into())]);
    }

    #[test]
    fn workspace_fallback_for_globals() {
        let root = project("global", &[
            ("lib/math.js", "function clamp(v, lo, hi) { return v; }\n"),
            ("main.js", "clamp(5, 0, 1);\n"),
            ("node_modules/x/index.js", "function clamp() {}\n"),
        ]);
        assert_eq!(jump(&root, "main.js", "clamp", 0), vec![("lib/math.js".into(), 0, 9, "function".into())], "node_modules is skipped");
    }

    #[test]
    fn strings_comments_keywords_and_unknown_names_find_nothing() {
        let root = project("nothing", &[("a.js", "function f() {}\nconst s = 'f'; // f\nif (x) { f(); }\nnothing();\n")]);
        // Occurrences of "f": 0 in "function", 1 the name, 2 in the string,
        // 3 in the comment, 4 in "if", 5 the call.
        assert!(jump(&root, "a.js", "f", 2).is_empty(), "inside a string");
        assert!(jump(&root, "a.js", "f", 3).is_empty(), "inside a comment");
        assert!(jump(&root, "a.js", "if", 0).is_empty(), "keyword");
        assert!(jump(&root, "a.js", "nothing", 0).is_empty(), "defined nowhere");
        assert_eq!(jump(&root, "a.js", "f", 5), vec![("a.js".into(), 0, 9, "function".into())], "a real call");
    }

    #[test]
    fn clicking_definition_finds_callers_and_references() {
        let root = project("callers", &[
            (
                "src/math.ts",
                "export function add(a, b) {\n    return a + b;\n}\n\nexport const unused = 42;\n",
            ),
            (
                "src/app.ts",
                "import { add } from './math';\n\
                 const x = add(1, 2);\n\
                 const y = add(3, 4);\n",
            ),
        ]);
        // Occurrence 0 in math.ts is `function add` itself (the definition).
        // Jumping on the definition finds where `add` is called!
        let callers = jump(&root, "src/math.ts", "add", 0);
        assert_eq!(
            callers,
            vec![
                ("src/app.ts".into(), 1, 10, "call".into()),
                ("src/app.ts".into(), 2, 10, "call".into()),
            ]
        );

        // Occurrence 0 of `unused` has no callers or usages anywhere -> returns empty.
        let empty = jump(&root, "src/math.ts", "unused", 0);
        assert!(empty.is_empty(), "symbol with no callers returns empty");
    }
}

/// Timing on a large file (run: cargo test --release -p editor_core
/// syntax_timing -- --ignored --nocapture).
#[test]
#[ignore]
fn syntax_timing() {
    let unit = "export function handler(req, res) {\n  const items = [1, 2, 3].map((x) => {\n    return `${x}`; // {\n  });\n  if (items.length) {\n    res.send({ ok: true });\n  }\n}\n";
    let source = unit.repeat(3_900_000 / unit.len());
    let rope = Rope::from_str(&source);
    let rules = Rules::from_json(include_str!("../../../plugins/languages/javascript/grammars/javascript.json")).unwrap();
    let start = std::time::Instant::now();
    let ranges = fold_ranges(&rope, &rules);
    println!("fold_ranges: {} bytes, {} lines, {} regions in {:?}", source.len(), rope.len_lines(), ranges.len(), start.elapsed());
}

/// Worst-case ⌘-click: a name defined nowhere scans the whole repository
/// (run like `syntax_timing`).
#[test]
#[ignore]
fn definition_timing() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
    let mut rules = Rules::from_json(include_str!("../../../plugins/languages/javascript/grammars/javascript.json")).unwrap();
    rules.extensions = vec!["ts".into(), "tsx".into(), "js".into(), "mjs".into()];
    let text = "zzNotDefinedAnywhere();\n";
    let start = std::time::Instant::now();
    let found = super::definition::find_in_text_for_tests(text, &root.join("x.js"), 3, &root, &rules);
    println!("workspace scan of {}: {} results in {:?}", root.display(), found.len(), start.elapsed());
    let text = "createAgentSession();\n";
    let start = std::time::Instant::now();
    let found = super::definition::find_in_text_for_tests(text, &root.join("x.js"), 3, &root, &rules);
    println!("common name: {} results in {:?}", found.len(), start.elapsed());
}
