//! What a conversation changed, for the host's Changes list: each file's
//! status and its added and removed lines, and one file's hunks as a
//! preview; and, beside it, what git says isn't committed. Reads files,
//! diffs them and runs git: only ever on a worker (`refresh_changes`),
//! never while drawing.

use std::path::Path;
use std::process::Command;

use imara_diff::{Algorithm, Diff, InternedInput};
use serde_json::{json, Value};

/// Lines of the preview at most; a bigger diff ends with a note.
const PREVIEW_LINES: usize = 400;
/// Unchanged lines shown around each change.
const CONTEXT: u32 = 3;

/// One changed file.
#[derive(Debug, Clone, PartialEq)]
pub struct FileChange {
    pub path: String,
    /// "A" added, "D" deleted, "M" modified; from git also "U" conflicted.
    pub status: &'static str,
    pub added: usize,
    pub removed: usize,
}

fn diff<'a>(before: &'a str, after: &'a str) -> (InternedInput<&'a str>, Diff) {
    let input = InternedInput::new(before, after);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    (input, diff)
}

/// `files`: (path, before, now) as `State::changed_files` gives them.
pub fn summarize(files: &[(String, String, String)]) -> Vec<FileChange> {
    files
        .iter()
        .map(|(path, before, now)| {
            let (_input, d) = diff(before, now);
            let status = if before.is_empty() {
                "A"
            } else if now.is_empty() && !std::path::Path::new(path).exists() {
                "D"
            } else {
                "M"
            };
            FileChange { path: path.clone(), status, added: d.count_additions() as usize, removed: d.count_removals() as usize }
        })
        .collect()
}

/// `path`'s hunks, with a few unchanged lines around each: `{ path, lines:
/// [{ kind: "+" | "-" | " " | "@", text }], truncated }`.
pub fn preview(path: &str, before: &str, now: &str) -> Value {
    let (input, d) = diff(before, now);
    let line = |token: imara_diff::Token| input.interner[token].trim_end_matches(['\n', '\r']).to_string();
    let mut lines: Vec<Value> = Vec::new();
    let mut truncated = false;
    for hunk in d.hunks() {
        if lines.len() >= PREVIEW_LINES {
            truncated = true;
            break;
        }
        let start = hunk.before.start.saturating_sub(CONTEXT);
        let end = (hunk.before.end + CONTEXT).min(input.before.len() as u32);
        lines.push(json!({ "kind": "@", "text": format!("Line {}", hunk.after.start + 1) }));
        for i in start..hunk.before.start {
            lines.push(json!({ "kind": " ", "text": line(input.before[i as usize]) }));
        }
        for i in hunk.before.clone() {
            lines.push(json!({ "kind": "-", "text": line(input.before[i as usize]) }));
        }
        for i in hunk.after.clone() {
            lines.push(json!({ "kind": "+", "text": line(input.after[i as usize]) }));
        }
        for i in hunk.before.end..end {
            lines.push(json!({ "kind": " ", "text": line(input.before[i as usize]) }));
        }
    }
    if lines.len() > PREVIEW_LINES {
        lines.truncate(PREVIEW_LINES);
        truncated = true;
    }
    json!({ "path": path, "lines": lines, "truncated": truncated })
}

/// What isn't committed in the repository a chat works in, under its
/// folder only, against HEAD (staged or not, and untracked files).
#[derive(Debug, Clone, PartialEq)]
pub struct GitChanges {
    /// The repository's top folder; files' paths are under it.
    pub root: String,
    /// None on a detached HEAD.
    pub branch: Option<String>,
    /// Its local branches, for the list's branch menu.
    pub branches: Vec<String>,
    pub files: Vec<FileChange>,
}

/// Untracked files bigger than this aren't read to count their lines.
const COUNT_LIMIT: u64 = 2 << 20;

/// `git <args>` in `dir`, its output if it succeeded. Never takes the
/// index lock (`GIT_OPTIONAL_LOCKS`), so it can't get in the way of the
/// user's or the agent's own git commands.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The uncommitted changes under `dir`; None when it isn't in a git
/// repository (or git isn't there).
pub fn git_changes(dir: &Path) -> Option<GitChanges> {
    let root = git(dir, &["rev-parse", "--show-toplevel"])?.trim().to_string();
    // Also names the branch of a repository with no commit yet.
    let branch = git(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    // Renames as a deletion and an addition: each line names one path.
    let status = git(dir, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all", "--", "."])?;
    // Fails before the first commit: then every file counts as added.
    let counts = git(dir, &["diff", "HEAD", "--numstat", "-z", "--no-renames", "--", "."]).unwrap_or_default();
    let branches = git(dir, &["branch", "--format=%(refname:short)"])
        .map(|out| out.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect())
        .unwrap_or_default();
    Some(GitChanges { files: parse_git(&root, &status, &counts), root, branch, branches })
}

/// Folders not searched for repositories: dependencies and build output,
/// big and never anyone's own repository.
const SKIPPED_DIRS: &[&str] = &["node_modules", "target", "build", "dist", "Pods", "vendor", "DerivedData"];
/// How deep under the chat's folder nested repositories are looked for.
const REPO_DEPTH: usize = 3;

/// Every repository the chat's folder touches: the one it's in (first,
/// when there is one), then each repository inside it (a folder that
/// gathers `backend/`, `mobile/`, … each its own clone), by path. A
/// nested repository's folder isn't listed as an untracked file of the
/// one around it.
pub fn git_repositories(dir: &Path) -> Vec<GitChanges> {
    let mut nested = Vec::new();
    find_repositories(dir, REPO_DEPTH, &mut nested);
    nested.sort();
    let mut repos: Vec<GitChanges> = git_changes(dir).into_iter().collect();
    repos.extend(nested.iter().filter_map(|path| git_changes(path)));
    repos.dedup_by(|a, b| a.root == b.root);
    let roots: Vec<String> = repos.iter().map(|r| format!("{}/", r.root.trim_end_matches('/'))).collect();
    for repo in &mut repos {
        repo.files.retain(|f| !roots.iter().any(|r| f.path == *r || format!("{}/", f.path) == *r));
    }
    repos
}

/// Folders under `dir` (not `dir` itself) with a `.git` (a folder, or a
/// file for a worktree or submodule); not looked inside further.
fn find_repositories(dir: &Path, depth: usize, found: &mut Vec<std::path::PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIPPED_DIRS.contains(&name.as_ref()) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let path = entry.path();
        if path.join(".git").exists() {
            found.push(path);
        } else {
            find_repositories(&path, depth - 1, found);
        }
    }
}

/// `git status --porcelain=v1 -z` and `git diff --numstat -z`, both
/// without renames; paths are from the repository's top `root`.
fn parse_git(root: &str, status: &str, counts: &str) -> Vec<FileChange> {
    let counted: std::collections::HashMap<&str, (usize, usize)> = counts
        .split('\0')
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let (added, removed, path) = (fields.next()?, fields.next()?, fields.next()?);
            // A binary file counts "-": no lines.
            Some((path, (added.parse().unwrap_or(0), removed.parse().unwrap_or(0))))
        })
        .collect();
    let mut files: Vec<FileChange> = status
        .split('\0')
        .filter(|line| line.len() > 3)
        .map(|line| {
            let (code, rel) = (&line[..2], &line[3..]);
            let path = format!("{}/{rel}", root.trim_end_matches('/'));
            let status = match code {
                "??" => "A",
                "DD" | "AA" => "U",
                c if c.contains('U') => "U",
                c if c.contains('A') => "A",
                c if c.contains('D') => "D",
                _ => "M",
            };
            let (added, removed) = match counted.get(rel) {
                Some(&n) => n,
                None if status == "A" => (lines_in(&path), 0),
                None => (0, 0),
            };
            FileChange { path, status, added, removed }
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Lines of a new file git doesn't count (untracked): 0 for a big or
/// binary one.
fn lines_in(path: &str) -> usize {
    let small = std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= COUNT_LIMIT);
    if !small {
        return 0;
    }
    std::fs::read_to_string(path).map(|text| text.lines().count()).unwrap_or(0)
}

/// `path` (under `root`) as committed and as it is now, for a preview or
/// the diff review; empty for a side that isn't there.
pub fn git_versions(root: &str, path: &str) -> (String, String) {
    let rel = path.strip_prefix(root).unwrap_or(path).trim_start_matches('/');
    let before = git(Path::new(root), &["show", &format!("HEAD:{rel}")]).unwrap_or_default();
    (before, std::fs::read_to_string(path).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_counted_by_lines_added_and_removed() {
        let files = vec![
            ("/x/new.rs".to_string(), String::new(), "a\nb\n".to_string()),
            ("/x/edit.rs".to_string(), "one\ntwo\nthree\n".to_string(), "one\n2\nthree\nfour\n".to_string()),
            ("/nowhere/gone.rs".to_string(), "x\n".to_string(), String::new()),
        ];
        let summary = summarize(&files);
        assert_eq!(summary[0], FileChange { path: "/x/new.rs".into(), status: "A", added: 2, removed: 0 });
        assert_eq!((summary[1].status, summary[1].added, summary[1].removed), ("M", 2, 1));
        assert_eq!((summary[2].status, summary[2].removed), ("D", 1));
    }

    #[test]
    fn the_preview_shows_each_change_with_its_surroundings() {
        let before = (1..=20).map(|n| format!("line {n}\n")).collect::<String>();
        let now = before.replace("line 10\n", "line ten\n");
        let preview = preview("/x/a.rs", &before, &now);
        let kinds: String = preview["lines"].as_array().unwrap().iter().map(|l| l["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, "@   -+   ");
        assert_eq!(preview["lines"][0]["text"], "Line 10");
        assert_eq!(preview["lines"][4]["text"], "line 10");
        assert_eq!(preview["lines"][5]["text"], "line ten");
        assert_eq!(preview["truncated"], false);
    }

    #[test]
    fn git_lists_each_uncommitted_file_with_its_lines() {
        let status = [" M src/a.rs", "A  src/new.rs", " D gone.rs", "?? notes.md", "UU both.rs", ""].join("\0");
        let counts = ["3\t1\tsrc/a.rs", "5\t0\tsrc/new.rs", "0\t2\tgone.rs", "-\t-\tlogo.png", ""].join("\0");
        let files = parse_git("/repo", &status, &counts);
        let row = |p: &str| files.iter().find(|f| f.path == p).cloned().unwrap();
        assert_eq!(row("/repo/src/a.rs"), FileChange { path: "/repo/src/a.rs".into(), status: "M", added: 3, removed: 1 });
        assert_eq!((row("/repo/src/new.rs").status, row("/repo/src/new.rs").added), ("A", 5));
        assert_eq!((row("/repo/gone.rs").status, row("/repo/gone.rs").removed), ("D", 2));
        assert_eq!(row("/repo/notes.md").status, "A", "untracked counts as added");
        assert_eq!(row("/repo/both.rs").status, "U");
        assert_eq!(files.len(), 5);
    }

    #[test]
    fn a_folder_outside_git_has_no_git_changes() {
        let dir = std::env::temp_dir().join(format!("no_git_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".git"), "").unwrap(); // not a repository, and stops the search upwards
        assert_eq!(git_changes(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_changes_measure_a_real_repository() {
        let dir = std::env::temp_dir().join(format!("git_changes_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| assert!(Command::new("git").args(args).current_dir(&dir).output().unwrap().status.success(), "{args:?}");
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        run(&["add", "."]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "first"]);
        std::fs::write(dir.join("a.txt"), "one\n2\nthree\n").unwrap();
        std::fs::write(dir.join("b.txt"), "x\ny\n").unwrap();
        let changes = git_changes(&dir).unwrap();
        assert_eq!(changes.branch.as_deref(), Some("main"));
        let summary: Vec<(String, &str, usize, usize)> = changes
            .files
            .iter()
            .map(|f| (Path::new(&f.path).file_name().unwrap().to_string_lossy().into_owned(), f.status, f.added, f.removed))
            .collect();
        assert_eq!(summary, vec![("a.txt".into(), "M", 2, 1), ("b.txt".into(), "A", 2, 0)]);
        let a = changes.files[0].path.clone();
        assert_eq!(git_versions(&changes.root, &a), ("one\ntwo\n".into(), "one\n2\nthree\n".into()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_of_clones_lists_each_repository_with_its_branch() {
        let dir = std::env::temp_dir().join(format!("git_repos_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let init = |sub: &str, branch: &str| {
            let repo = dir.join(sub);
            std::fs::create_dir_all(&repo).unwrap();
            assert!(Command::new("git").args(["init", "-q", "-b", branch]).current_dir(&repo).status().unwrap().success());
            std::fs::write(repo.join("x.txt"), "x\n").unwrap();
        };
        init("mobile", "feature");
        init("apps/backend", "main");
        std::fs::create_dir_all(dir.join("node_modules/dep/.git")).unwrap();
        let repos = git_repositories(&dir);
        let found: Vec<(String, Option<String>, usize)> = repos
            .iter()
            .map(|r| (r.root.strip_prefix(dir.to_str().unwrap()).unwrap_or(&r.root).to_string(), r.branch.clone(), r.files.len()))
            .collect();
        assert_eq!(found, vec![("/apps/backend".into(), Some("main".into()), 1), ("/mobile".into(), Some("feature".into()), 1)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
