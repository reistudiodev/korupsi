//! Staging, unstaging and discarding single lines, as
//! `Git/GitLineStaging.swift`: diff the two sides with `editor_core`'s
//! line diff, build the new content with only the chosen changes, and
//! write it to the index (`hash-object` + `update-index`) or the file.

use std::ops::Range;
use std::path::PathBuf;

use editor_core::diff::LineDiff;

use crate::{ChangeKind, Error, Git, Result};

/// A file's changes on one side: the index (staged) or the working tree.
pub struct FileDiff {
    pub path: String,
    pub staged: bool,
    pub diff: LineDiff,
    /// Why lines can't be staged one by one (conflict, binary, symlink).
    pub line_actions_unavailable: Option<String>,
}

/// Change ids of every changed line in the diff.
pub fn all_lines(diff: &LineDiff) -> Vec<Range<u64>> {
    diff.all_ids()
}

impl Git {
    /// Bytes of `HEAD:path` / `:path` (index); empty when it doesn't exist.
    fn blob(&self, spec: &str) -> Vec<u8> {
        let out = self.command(&["cat-file", "blob", spec]).output();
        match out {
            Ok(o) if o.status.success() => o.stdout,
            _ => Vec::new(),
        }
    }

    pub fn file_diff(&self, path: &str, staged: bool) -> Result<FileDiff> {
        let (before, after) = if staged {
            (self.blob(&format!("HEAD:{path}")), self.blob(&format!(":{path}")))
        } else {
            (self.blob(&format!(":{path}")), std::fs::read(self.root.join(path)).unwrap_or_default())
        };
        let diff = LineDiff::new(before, after);
        let unmerged = self.status()?.changes.iter().any(|c| c.path == path && c.kind == ChangeKind::Unmerged);
        let problem = if unmerged {
            Some("Resolve the conflict in the file first.")
        } else if diff.binary {
            Some("Binary file: stage or discard it as a whole.")
        } else if self.mode(path).as_deref() == Some("120000") {
            Some("Symbolic link: stage or discard it as a whole.")
        } else {
            None
        };
        Ok(FileDiff { path: path.into(), staged, diff, line_actions_unavailable: problem.map(str::to_owned) })
    }

    /// Stages the selected lines of an unstaged diff.
    pub fn stage_lines(&self, d: &FileDiff, lines: &[Range<u64>]) -> Result<()> {
        self.refuse_lines(d)?;
        self.write_index(&d.path, d.diff.apply(lines, false), true)
    }

    /// Unstages the selected lines of a staged diff.
    pub fn unstage_lines(&self, d: &FileDiff, lines: &[Range<u64>]) -> Result<()> {
        self.refuse_lines(d)?;
        // A new file with every line unstaged leaves the index.
        if d.diff.before.is_empty() && covers_all(&d.diff, lines) {
            return self.run(&["rm", "--cached", "-f", "-q", "--", &d.path]).map(drop);
        }
        self.write_index(&d.path, d.diff.apply(lines, true), false)
    }

    /// Reverts the selected lines of an unstaged diff in the working tree.
    pub fn discard_lines(&self, d: &FileDiff, lines: &[Range<u64>]) -> Result<()> {
        self.refuse_lines(d)?;
        let file = self.root.join(&d.path);
        editor_core::diff::write_atomic(&file, &d.diff.apply(lines, true)).map_err(|e| Error::Failed(e.to_string()))
    }

    fn refuse_lines(&self, d: &FileDiff) -> Result<()> {
        match &d.line_actions_unavailable {
            Some(why) => Err(Error::Failed(why.clone())),
            None => Ok(()),
        }
    }

    /// Puts `content` in the index as `path`. `clean`: run the file through
    /// its filters (line endings, LFS) as `git add` would.
    fn write_index(&self, path: &str, content: Vec<u8>, clean: bool) -> Result<()> {
        let temp = temp_file("stage");
        std::fs::write(&temp, content).map_err(|e| Error::Failed(format!("Couldn't prepare the change: {e}")))?;
        let temp_str = temp.to_string_lossy().into_owned();
        let path_arg = format!("--path={path}");
        let args: Vec<&str> = if clean {
            vec!["hash-object", "-w", &path_arg, &temp_str]
        } else {
            vec!["hash-object", "-w", "--no-filters", &temp_str]
        };
        let hashed = self.run(&args);
        let _ = std::fs::remove_file(&temp);
        let sha = hashed?.trim().to_owned();
        let mode = self.mode(path).unwrap_or_else(|| new_file_mode(&self.root.join(path)));
        self.run(&["update-index", "--add", "--cacheinfo", &format!("{mode},{sha},{path}")]).map(drop)
    }

    /// The index mode of `path` ("100644", "100755", "120000").
    fn mode(&self, path: &str) -> Option<String> {
        let out = self.run(&["ls-files", "-s", "--", path]).ok()?;
        let first = out.split(' ').next()?;
        (first.len() == 6).then(|| first.to_owned())
    }
}

fn covers_all(diff: &LineDiff, lines: &[Range<u64>]) -> bool {
    diff.all_ids().iter().all(|r| (r.start..r.end).all(|id| lines.iter().any(|l| l.contains(&id))))
}

fn new_file_mode(file: &std::path::Path) -> String {
    if korupsi_executable(file) { "100755" } else { "100644" }.into()
}

#[cfg(unix)]
fn korupsi_executable(file: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn korupsi_executable(_file: &std::path::Path) -> bool {
    false
}

fn temp_file(kind: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!("korupsi-{kind}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)))
}
