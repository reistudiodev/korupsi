//! Git for the editor, through the `git` command line (what the user has
//! configured: credentials, hooks, signing). The Rust twin of the macOS
//! app's `Git/GitClient.swift`, `GitStatus.swift` and `GitOperations.swift`.
//!
//! Calls block; run them off the UI thread.

pub mod conflict;
pub mod graph;
mod parse;
pub mod staging;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub use parse::{parse_log, parse_refs, parse_remotes, parse_stashes, parse_status};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    LocalBranch,
    RemoteBranch,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    /// Short name: "main", "origin/main", "v1.0".
    pub name: String,
    pub kind: RefKind,
    /// HEAD points at this branch.
    pub is_head: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    /// Unix seconds.
    pub time: i64,
    pub subject: String,
    pub refs: Vec<Ref>,
    /// The commit HEAD points at (also when detached).
    pub is_head: bool,
}

impl Commit {
    pub fn short_hash(&self) -> &str {
        &self.hash[..self.hash.len().min(8)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Ordinary,
    Renamed,
    Unmerged,
    Untracked,
}

/// One changed file, from `git status --porcelain=v2`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Repository-relative, with `/`.
    pub path: String,
    /// Old path of a rename or copy.
    pub original_path: Option<String>,
    pub kind: ChangeKind,
    /// Status letters as git prints them ('.' = unchanged).
    pub index: char,
    pub worktree: char,
}

impl FileChange {
    pub fn has_staged_changes(&self) -> bool {
        matches!(self.kind, ChangeKind::Ordinary | ChangeKind::Renamed) && self.index != '.'
    }

    pub fn has_unstaged_changes(&self) -> bool {
        matches!(self.kind, ChangeKind::Untracked | ChangeKind::Unmerged) || self.worktree != '.'
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Checked-out branch; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Short commit hash; `None` before the first commit.
    pub head_short_hash: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub changes: Vec<FileChange>,
}

impl Status {
    pub fn staged(&self) -> impl Iterator<Item = &FileChange> {
        self.changes.iter().filter(|c| c.has_staged_changes())
    }

    pub fn unstaged(&self) -> impl Iterator<Item = &FileChange> {
        self.changes.iter().filter(|c| c.has_unstaged_changes())
    }

    pub fn has_conflicts(&self) -> bool {
        self.changes.iter().any(|c| c.kind == ChangeKind::Unmerged)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stash {
    /// "stash@{0}"
    pub reference: String,
    pub message: String,
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    NotRepository,
    /// git's own message.
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotRepository => f.write_str("This folder is not a Git repository."),
            Error::Failed(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// What one git invocation printed.
#[derive(Debug, Clone)]
pub struct Output {
    /// Exit status; -1 when git couldn't be started.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `git` in one repository.
#[derive(Debug, Clone)]
pub struct Git {
    pub root: PathBuf,
    program: PathBuf,
}

impl Git {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), program: PathBuf::from("git") }
    }

    /// Uses this `git` instead of the one on PATH.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = program.into();
        self
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.arg("-C").arg(&self.root).args(args);
        // Never block on a prompt or an editor: there is no terminal.
        // (Credentials come from the credential helper or ssh-agent.)
        cmd.env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true").env("GIT_PAGER", "cat");
        // Reads (the status the views refresh after every change) never take
        // index.lock, so they can't make a command run just after them fail
        // with "index.lock exists" (VS Code does the same).
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        if std::env::var_os("GIT_SSH_COMMAND").is_none() {
            cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        cmd.stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    /// Everything `git <args>` printed, whatever its exit status (push and
    /// pull report progress on stderr).
    pub fn capture(&self, args: &[&str]) -> Output {
        match self.command(args).output() {
            Ok(out) => Output {
                status: out.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            },
            Err(e) => Output { status: -1, stdout: String::new(), stderr: format!("Couldn't run git: {e}") },
        }
    }

    /// `git <args>`'s output; its message as the error on a non-zero exit.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self.capture(args);
        if out.status == 0 {
            return Ok(out.stdout);
        }
        let stderr = out.stderr.trim();
        if stderr.contains("not a git repository") {
            return Err(Error::NotRepository);
        }
        let message = if stderr.is_empty() { out.stdout.trim() } else { stderr };
        Err(Error::Failed(if message.is_empty() {
            format!("git {} failed", args.first().unwrap_or(&""))
        } else {
            message.to_owned()
        }))
    }

    /// `git <args>` with its output written to `file` (a big blob never
    /// becomes a string). False if git failed.
    pub fn write_to(&self, args: &[&str], file: &Path) -> bool {
        let Ok(out) = std::fs::File::create(file) else { return false };
        self.command(args).stdout(out).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    // ── Reading ──────────────────────────────────────────────────────────

    pub fn status(&self) -> Result<Status> {
        Ok(parse_status(&self.run(&["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all"])?))
    }

    /// Branches, remotes, tags and HEAD, newest first, children before parents.
    pub fn log(&self, limit: usize) -> Result<Vec<Commit>> {
        let n = limit.to_string();
        let out = self.run(&[
            "log", "--branches", "--remotes", "--tags", "HEAD", "--topo-order", "--decorate=full", "-n", &n,
            "--format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s%x1e",
        ])?;
        Ok(parse_log(&out))
    }

    /// Local branch names.
    pub fn branches(&self) -> Result<Vec<String>> {
        let out = self.run(&["branch", "--format=%(refname:short)"])?;
        Ok(out.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
    }

    pub fn stashes(&self) -> Result<Vec<Stash>> {
        Ok(parse_stashes(&self.run(&["stash", "list", "--format=%gd%x1f%s%x1f%ct"])?))
    }

    pub fn remotes(&self) -> Result<Vec<Remote>> {
        Ok(parse_remotes(&self.run(&["remote", "-v"])?))
    }

    /// Unified diff of a file: staged (index vs HEAD) or not (worktree vs index).
    pub fn diff(&self, path: &str, staged: bool) -> Result<String> {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", path]);
        self.run(&args)
    }

    /// Remote that push and publish target: the upstream's, else "origin",
    /// else the first.
    pub fn default_remote(&self, status: &Status) -> Option<String> {
        if let Some(name) = status.upstream.as_deref().and_then(|u| u.split('/').next()) {
            return Some(name.to_owned());
        }
        let remotes = self.remotes().ok()?;
        remotes.iter().find(|r| r.name == "origin").or(remotes.first()).map(|r| r.name.clone())
    }

    // ── Changes ──────────────────────────────────────────────────────────

    pub fn stage(&self, paths: &[&str]) -> Result<()> {
        let mut args = vec!["add", "--"];
        args.extend(paths);
        self.run(&args).map(drop)
    }

    pub fn unstage(&self, paths: &[&str]) -> Result<()> {
        let mut args = vec!["restore", "--staged", "--"];
        args.extend(paths);
        self.run(&args).map(drop)
    }

    /// Reverts every unstaged edit and deletes untracked files (not ignored ones).
    pub fn discard_all(&self) -> Result<()> {
        self.run(&["restore", "--worktree", "--", ":/"])?;
        self.run(&["clean", "-f", "-d", "-q", "--", ":/"]).map(drop)
    }

    // ── Commit ───────────────────────────────────────────────────────────

    pub fn commit(&self, message: &str) -> Result<()> {
        self.run(&["commit", "-m", message]).map(drop)
    }

    /// Adds the staged changes to the last commit; a message replaces its message.
    pub fn amend(&self, message: Option<&str>) -> Result<()> {
        match message.filter(|m| !m.trim().is_empty()) {
            Some(m) => self.run(&["commit", "--amend", "-m", m]),
            None => self.run(&["commit", "--amend", "--no-edit"]),
        }
        .map(drop)
    }

    /// Moves HEAD back one commit, keeping its changes staged. Returns the
    /// undone commit's message (to put back in the field).
    pub fn undo_last_commit(&self) -> Result<String> {
        let message = self.run(&["log", "-1", "--format=%B"])?.trim().to_owned();
        self.run(&["reset", "--soft", "HEAD~1"])?;
        Ok(message)
    }

    /// The full message of a commit.
    pub fn commit_message(&self, hash: &str) -> Result<String> {
        Ok(self.run(&["log", "-1", "--format=%B", hash])?.trim().to_owned())
    }

    /// Moves the current branch to `hash`: "soft" keeps the changes staged,
    /// "mixed" unstaged, "hard" throws them away.
    pub fn reset_to(&self, hash: &str, mode: &str) -> Result<()> {
        let flag = format!("--{mode}");
        self.run(&["reset", &flag, hash]).map(drop)
    }

    pub fn cherry_pick(&self, hash: &str) -> Result<()> {
        self.run(&["cherry-pick", hash]).map(drop)
    }

    pub fn revert(&self, hash: &str) -> Result<()> {
        self.run(&["revert", "--no-edit", hash]).map(drop)
    }

    /// Checks out a commit with no branch (detached HEAD).
    pub fn checkout_detached(&self, hash: &str) -> Result<()> {
        self.run(&["switch", "--detach", hash]).map(drop)
    }

    /// Creates a branch at `hash` and switches to it.
    pub fn create_branch_at(&self, name: &str, hash: &str) -> Result<()> {
        self.run(&["switch", "-c", name, hash]).map(drop)
    }

    pub fn tag_commit(&self, name: &str, hash: &str) -> Result<()> {
        self.run(&["tag", name, hash]).map(drop)
    }

    // ── Sync ─────────────────────────────────────────────────────────────

    pub fn fetch(&self) -> Result<()> {
        self.run(&["fetch", "--all", "--prune"]).map(drop)
    }

    pub fn pull(&self, rebase: bool) -> Result<()> {
        self.run(&["pull", if rebase { "--rebase" } else { "--no-rebase" }]).map(drop)
    }

    /// Pushes the current branch; one without an upstream is published.
    pub fn push(&self, force: bool) -> Result<()> {
        let status = self.status()?;
        if status.upstream.is_none() {
            return self.publish(&status);
        }
        if force { self.run(&["push", "--force-with-lease"]) } else { self.run(&["push"]) }.map(drop)
    }

    pub fn publish(&self, status: &Status) -> Result<()> {
        let branch = status
            .branch
            .as_deref()
            .ok_or_else(|| Error::Failed("HEAD is detached: check out a branch to publish it.".into()))?;
        let remote = self
            .default_remote(status)
            .ok_or_else(|| Error::Failed("This repository has no remote. Add one first.".into()))?;
        self.run(&["push", "-u", &remote, branch]).map(drop)
    }

    /// Pull, then push (VS Code's Sync).
    pub fn sync(&self) -> Result<()> {
        self.pull(false)?;
        self.push(false)
    }

    // ── Branches, remotes, stashes, tags ─────────────────────────────────

    pub fn checkout(&self, branch: &str) -> Result<()> {
        self.run(&["switch", branch]).map(drop)
    }

    pub fn create_branch(&self, name: &str) -> Result<()> {
        self.run(&["switch", "-c", name]).map(drop)
    }

    pub fn rename_current_branch(&self, name: &str) -> Result<()> {
        self.run(&["branch", "-m", name]).map(drop)
    }

    pub fn delete_branch(&self, name: &str, force: bool) -> Result<()> {
        self.run(&["branch", if force { "-D" } else { "-d" }, name]).map(drop)
    }

    pub fn merge(&self, branch: &str) -> Result<()> {
        self.run(&["merge", "--no-edit", branch]).map(drop)
    }

    pub fn rebase_onto(&self, branch: &str) -> Result<()> {
        self.run(&["rebase", branch]).map(drop)
    }

    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        self.run(&["remote", "add", name, url]).map(drop)
    }

    pub fn remove_remote(&self, name: &str) -> Result<()> {
        self.run(&["remote", "remove", name]).map(drop)
    }

    pub fn stash(&self, include_untracked: bool, message: Option<&str>) -> Result<()> {
        let mut args = vec!["stash", "push"];
        if include_untracked {
            args.push("--include-untracked");
        }
        if let Some(m) = message.filter(|m| !m.is_empty()) {
            args.extend(["-m", m]);
        }
        self.run(&args).map(drop)
    }

    pub fn apply_stash(&self, reference: &str, pop: bool) -> Result<()> {
        self.run(&["stash", if pop { "pop" } else { "apply" }, reference]).map(drop)
    }

    pub fn drop_stash(&self, reference: &str) -> Result<()> {
        self.run(&["stash", "drop", reference]).map(drop)
    }

    /// Tags HEAD; a message makes it an annotated tag.
    pub fn create_tag(&self, name: &str, message: Option<&str>) -> Result<()> {
        match message.filter(|m| !m.is_empty()) {
            Some(m) => self.run(&["tag", "-a", name, "-m", m]),
            None => self.run(&["tag", name]),
        }
        .map(drop)
    }

    pub fn delete_tag(&self, name: &str) -> Result<()> {
        self.run(&["tag", "-d", name]).map(drop)
    }
}

#[cfg(test)]
mod tests;
