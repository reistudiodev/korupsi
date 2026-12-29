//! Making a worktree tab's worktree (for every engine but Claude Code,
//! which makes its own with `--worktree`), and finishing its work: bring
//! its changes into another branch (as uncommitted changes, nothing
//! committed or pushed), push it as a branch of its own, or remove the
//! worktree. Also pushes a normal tab's branch.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").args(args).current_dir(dir).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err })
}

/// What a push stopped by its Cancel button ends with.
pub const PUSH_CANCELLED: &str = "Push cancelled.";

/// [`git`], killed as soon as `cancel` is set: then [`PUSH_CANCELLED`].
fn git_cancellable(dir: &Path, args: &[&str], cancel: &AtomicBool) -> Result<String, String> {
    use std::io::Read as _;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PUSH_CANCELLED.into());
        }
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => {
                let (mut out, mut err) = (String::new(), String::new());
                child.stdout.take().map(|mut o| o.read_to_string(&mut out));
                child.stderr.take().map(|mut e| e.read_to_string(&mut err));
                if status.success() {
                    return Ok(out.trim().to_string());
                }
                return Err(if err.trim().is_empty() { out.trim().to_string() } else { err.trim().to_string() });
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

/// Where worktrees go, as Claude Code makes them.
pub const DEFAULT_LOCATION: &str = ".claude/worktrees";
/// What a worktree's branch is called before its name, as Claude Code does.
pub const DEFAULT_PREFIX: &str = "worktree-";

/// Where new worktrees go and what their branches are called
/// (`makelarCode.worktree.location` / `.branchPrefix`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    /// Relative to the repository's root, absolute, or `~/…`; None:
    /// [`DEFAULT_LOCATION`].
    pub location: Option<String>,
    /// None: [`DEFAULT_PREFIX`].
    pub branch_prefix: Option<String>,
}

impl Config {
    /// The folder the worktrees of the repository at `root` go in. Outside
    /// the repository, they go in a folder named after it, so one location
    /// can serve many repositories.
    pub fn base(&self, root: &Path) -> PathBuf {
        let location = self.location.as_deref().map(str::trim).filter(|l| !l.is_empty()).unwrap_or(DEFAULT_LOCATION);
        let path = match location.strip_prefix("~/") {
            Some(rest) => korupsi_plugin_sdk::home_dir().map_or_else(|| root.join(rest), |h| h.join(rest)),
            None if Path::new(location).is_absolute() => PathBuf::from(location),
            None => root.join(location),
        };
        let path = normalized(&path);
        if path.starts_with(root) {
            path
        } else {
            path.join(root.file_name().unwrap_or_else(|| std::ffi::OsStr::new("repo")))
        }
    }

    /// The branch worktree `name` works on.
    pub fn branch(&self, name: &str) -> String {
        format!("{}{name}", self.branch_prefix.as_deref().map(str::trim).unwrap_or(DEFAULT_PREFIX))
    }
}

/// `path` with its `.` and `..` worked out (without touching the disk).
fn normalized(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A worktree [`create`] made or found.
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    pub dir: PathBuf,
    /// The files `.worktreeinclude` had copied in (relative paths); empty
    /// for one that was already there.
    pub copied: Vec<String>,
    /// Made just now (not one that was already there): its setup scripts
    /// are to run (`project_actions`).
    pub fresh: bool,
}

/// Makes worktree `name` of the workspace's repository as Claude Code
/// does: `.claude/worktrees/<name>` on a new branch `worktree-<name>` from
/// what's checked out (or where `config` says), so the sidebar and Bring
/// Changes / Push / Remove treat it the same, then copies in the ignored
/// files `.worktreeinclude` lists. An existing one of that name is reused.
pub fn create(workspace: &Path, name: &str, config: &Config) -> Result<Made, String> {
    let root = PathBuf::from(git(workspace, &["rev-parse", "--show-toplevel"]).map_err(|_| "This folder isn't in a git repository, so it can't have worktrees.".to_string())?);
    let base = config.base(&root);
    let dir = base.join(name);
    if dir.join(".git").exists() {
        return Ok(Made { dir, copied: Vec::new(), fresh: false });
    }
    let branch = config.branch(name);
    git(&root, &["check-ref-format", "--branch", &branch]).map_err(|_| format!("“{branch}” can't be a branch name: check the worktree branch prefix in Settings."))?;
    let target = dir.to_string_lossy().into_owned();
    let layout = WorktreeLayout::load(&root);
    let made = if let Some(cmd) = layout.as_ref().and_then(|l| l.create.as_deref()) {
        // The project's own script makes it, once approved.
        if !layout_approved(&approvals_file(), &main_root(&root), "create", cmd) {
            return Err(unapproved("create", cmd));
        }
        let base_branch = git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
        let _ = std::fs::create_dir_all(&base);
        run_layout(&root, cmd, &layout_env(&root, &dir, &branch, &base_branch)).and_then(|out| {
            if dir.is_dir() { Ok(out) } else { Err(format!("The worktree-layout create script ran but made no folder at {target}.")) }
        })
    } else if git(&root, &["rev-parse", "--verify", "--quiet", &branch]).is_ok() {
        git(&root, &["worktree", "add", "-q", &target, &branch])
    } else {
        git(&root, &["worktree", "add", "-q", "-b", &branch, &target])
    };
    made.map_err(|e| format!("Couldn't make the worktree: {e}"))?;
    if base.starts_with(&root) {
        keep_out_of_status(&root, &base);
    }
    // Apply optional .korupsi/worktree-layout.json.
    if let Some(layout) = layout {
        let _ = apply_sparse_checkout(&dir, &layout.sparse_paths);
        let _ = update_submodules(&dir, &layout.submodules);
        for rel in &layout.cow_dirs {
            let src = root.join(rel);
            let dst = dir.join(rel);
            if src.exists() && !dst.exists() {
                let _ = apfs_clone_dir(&src, &dst);
            }
        }
    }
    Ok(Made { copied: copy_included(&root, &dir), dir, fresh: true })
}

/// The worktrees made in the workspace's repository, at the default
/// location and the one `config` sets, as the sidebar lists them.
pub fn list(workspace: &Path, config: &Config) -> Vec<PathBuf> {
    let root = git(workspace, &["rev-parse", "--show-toplevel"]).map(PathBuf::from).unwrap_or_else(|_| workspace.to_path_buf());
    let mut bases = vec![workspace.join(DEFAULT_LOCATION), root.join(DEFAULT_LOCATION), config.base(&root)];
    bases.dedup();
    let mut dirs: Vec<PathBuf> = bases
        .iter()
        .filter_map(|base| std::fs::read_dir(base).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Has git leave the worktrees folder inside the repository out of its
/// status (`.git/info/exclude`, never a tracked file) unless it already does.
fn keep_out_of_status(root: &Path, base: &Path) {
    let Ok(rel) = base.strip_prefix(root) else { return };
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() || git(root, &["check-ignore", "-q", &rel]).is_ok() {
        return;
    }
    let Ok(common) = git(root, &["rev-parse", "--git-common-dir"]) else { return };
    let info = root.join(common).join("info");
    let exclude = info.join("exclude");
    let line = format!("/{rel}/");
    let text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if text.lines().any(|l| l.trim() == line) {
        return;
    }
    let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    let _ = std::fs::create_dir_all(&info);
    let _ = std::fs::write(&exclude, format!("{text}{sep}{line}\n"));
}

/// Copies into the new worktree `dir` the files of `root` that git ignores
/// and `.worktreeinclude` (gitignore patterns) lists, `.env` and such, so
/// the project runs there as it does here. Nothing is overwritten and links
/// aren't followed. The relative paths copied.
pub fn copy_included(root: &Path, dir: &Path) -> Vec<String> {
    let include = root.join(".worktreeinclude");
    if !include.is_file() {
        return Vec::new();
    }
    let from = format!("--exclude-from={}", include.to_string_lossy());
    let Ok(listed) = git(root, &["ls-files", "-z", "--others", "--ignored", &from]) else { return Vec::new() };
    let wanted: Vec<&str> = listed.split('\0').filter(|p| !p.is_empty()).collect();
    let ignored = git_ignored(root, &wanted);
    let mut copied = Vec::new();
    for rel in wanted.into_iter().filter(|p| ignored.contains(*p)) {
        let (src, dst) = (root.join(rel), dir.join(rel));
        let is_file = std::fs::symlink_metadata(&src).is_ok_and(|m| m.file_type().is_file());
        if !is_file || dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            if std::fs::create_dir_all(parent).is_err() {
                continue;
            }
        }
        if std::fs::copy(&src, &dst).is_ok() {
            copied.push(rel.to_string());
        }
    }
    copied
}

/// Which of `paths` (relative to `root`) git ignores.
fn git_ignored(root: &Path, paths: &[&str]) -> std::collections::HashSet<String> {
    use std::io::Write;
    use std::process::Stdio;
    let Ok(mut child) = Command::new("git")
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Default::default();
    };
    if let Some(mut stdin) = child.stdin.take() {
        let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
        // A thread: a long list could fill the pipe while git's output waits.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let Ok(out) = child.wait_with_output() else { return Default::default() };
    String::from_utf8_lossy(&out.stdout).split('\0').filter(|p| !p.is_empty()).map(String::from).collect()
}

/// The branch checked out in `dir` (none when detached).
pub fn branch(dir: &Path) -> Option<String> {
    git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).ok().filter(|b| !b.is_empty() && b != "HEAD")
}

/// A worktree of the workspace as the sidebar lists it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub name: String,
    pub dir: String,
    pub branch: Option<String>,
    /// The branch its work is measured against.
    pub base: Option<String>,
    /// Its branch's commits not in `base`.
    pub ahead: usize,
    /// Files changed but not committed.
    pub changes: usize,
    /// It has had commits, all of them are in `base` and nothing is left
    /// uncommitted: done with.
    pub merged: bool,
    /// Its pull request was merged (asked of `gh` now and then).
    pub pr_merged: bool,
}

/// `dir`'s branch measured against `base` (the workspace's branch when it
/// was made, else `fallback`). Runs git: off the render thread.
pub fn status(workspace: &Path, dir: &Path, base: Option<&str>, fallback: Option<&str>) -> Status {
    let branch = branch(dir);
    let base = base.or(fallback).filter(|b| Some(*b) != branch.as_deref()).map(String::from);
    let ahead = match (&branch, &base) {
        (Some(b), Some(base)) => git(workspace, &["rev-list", "--count", &format!("{base}..{b}")]).ok().and_then(|n| n.parse().ok()).unwrap_or(0),
        _ => 0,
    };
    // The branch's reflog: "Created from …", then one line per commit.
    let committed = branch
        .as_deref()
        .and_then(|b| git(workspace, &["reflog", "show", "--format=%H", &format!("refs/heads/{b}")]).ok())
        .is_some_and(|log| log.lines().count() > 1);
    let changes = uncommitted(dir);
    Status {
        name: name(dir),
        dir: dir.to_string_lossy().into_owned(),
        merged: committed && ahead == 0 && changes == 0 && base.is_some(),
        pr_merged: false,
        branch,
        base,
        ahead,
        changes,
    }
}

/// Files changed but not committed in `dir`.
pub fn uncommitted(dir: &Path) -> usize {
    git(dir, &["status", "--porcelain"]).map(|s| s.lines().count()).unwrap_or(0)
}

/// The worktree's name: its folder's.
fn name(worktree: &Path) -> String {
    worktree.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "worktree".into())
}

/// Commits what's left uncommitted in the worktree, so pushing takes all
/// of its work. True if there was something.
fn commit_leftovers(worktree: &Path) -> Result<bool, String> {
    if uncommitted(worktree) == 0 {
        return Ok(false);
    }
    git(worktree, &["add", "-A"])?;
    git(worktree, &["commit", "-m", &format!("Work from worktree {}", name(worktree))])
        .map_err(|e| format!("Couldn't commit the worktree's changes: {e}"))?;
    Ok(true)
}

/// Where `branch` is checked out among the repository's worktrees.
fn checked_out_at(repo: &Path, branch: &str) -> Option<PathBuf> {
    let list = git(repo, &["worktree", "list", "--porcelain"]).ok()?;
    let wanted = format!("branch refs/heads/{branch}");
    let mut path = None;
    for line in list.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        } else if line == wanted {
            return path;
        }
    }
    None
}

/// The remote to push to: `origin`, else the first one.
fn remote(dir: &Path) -> Result<String, String> {
    let remotes = git(dir, &["remote"])?;
    let all: Vec<&str> = remotes.lines().map(str::trim).filter(|r| !r.is_empty()).collect();
    all.iter().find(|r| **r == "origin").or(all.first()).map(|r| r.to_string()).ok_or_else(|| "This repository has no remote to push to.".into())
}

/// Brings the worktree's work (its commits and what's uncommitted) into
/// `target` as uncommitted changes: nothing is committed, merged or pushed,
/// and the worktree keeps its copy. It lands where `target` is checked out,
/// else the workspace switches to it first. If it doesn't apply cleanly,
/// nothing is changed.
pub fn bring_to(workspace: &Path, worktree: &Path, target: &str) -> Result<String, String> {
    let branch = branch(worktree).ok_or("The worktree isn't on a branch.")?;
    if branch == target {
        return Err(format!("The worktree is already on {target}."));
    }
    let base = git(worktree, &["merge-base", target, "HEAD"]).map_err(|e| format!("Couldn't find where {branch} left {target}: {e}"))?;
    let (patch, files) = work_since(worktree, &base)?;
    if files.is_empty() {
        return Ok(format!("{branch} has nothing {target} doesn't have."));
    }
    let (dir, switched) = match checked_out_at(workspace, target) {
        Some(dir) => (dir, false),
        None => {
            git(workspace, &["switch", target]).map_err(|e| format!("Couldn't switch the workspace to {target}: {e}"))?;
            (workspace.to_path_buf(), true)
        }
    };
    let patch_file = scratch(worktree, "patch");
    std::fs::write(&patch_file, &patch).map_err(|e| e.to_string())?;
    let applied = git(&dir, &["apply", "--binary", &patch_file.to_string_lossy()]);
    let _ = std::fs::remove_file(&patch_file);
    if let Err(e) = applied {
        return Err(format!(
            "{target} has changed some of the same lines, so nothing was brought over: {e}. Ask Claude in this tab to merge {target} into the worktree and settle it, then try again."
        ));
    }
    let n = files.len();
    let mut msg = format!(
        "Brought {} from {branch} into {target} as uncommitted changes. Nothing was committed or pushed.",
        if n == 1 { "1 file".to_string() } else { format!("{n} files") }
    );
    if switched {
        msg.push_str(&format!(" The workspace is now on {target}."));
    }
    Ok(msg)
}

/// The worktree's work since `base` as a binary patch, untracked files
/// included, and the files it touches. A scratch index leaves the
/// worktree's own alone.
fn work_since(worktree: &Path, base: &str) -> Result<(String, Vec<String>), String> {
    let index = scratch(worktree, "index");
    let run = |args: &[&str]| -> Result<String, String> {
        let out = Command::new("git").args(args).current_dir(worktree).env("GIT_INDEX_FILE", &index).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    };
    let result = (|| {
        run(&["read-tree", "HEAD"])?;
        run(&["add", "-A"])?;
        let patch = run(&["diff", "--cached", "--binary", base])?;
        let files = run(&["diff", "--cached", "--name-only", base])?.lines().map(String::from).collect();
        Ok((patch, files))
    })();
    let _ = std::fs::remove_file(&index);
    result
}

/// A throwaway file path for `worktree`'s git operations.
fn scratch(worktree: &Path, what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    std::env::temp_dir().join(format!("korupsi_{}_{what}_{}_{nanos}", name(worktree), std::process::id()))
}

/// Pushes the worktree's work as the remote branch `as_branch` (the
/// worktree's name), tracking it. `cancel` stops the push; a commit made
/// first stays.
pub fn push_as(worktree: &Path, as_branch: &str, cancel: &AtomicBool) -> Result<String, String> {
    let committed = commit_leftovers(worktree)?;
    let remote = remote(worktree)?;
    if let Err(e) = git_cancellable(worktree, &["push", "-u", &remote, &format!("HEAD:refs/heads/{as_branch}")], cancel) {
        return Err(match e.as_str() {
            PUSH_CANCELLED if committed => format!("{PUSH_CANCELLED} The worktree's changes stay committed."),
            PUSH_CANCELLED => e,
            _ => format!("Couldn't push: {e}"),
        });
    }
    let mut msg = format!("Pushed the worktree to {remote}/{as_branch}.");
    if committed {
        msg.push_str(" Its uncommitted changes were committed first.");
    }
    Ok(msg)
}

/// Pushes the branch checked out in `dir` (its commits only) until
/// `cancel` is set.
pub fn push_current(dir: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let branch = branch(dir).ok_or("The workspace isn't on a branch.")?;
    let remote = remote(dir)?;
    git_cancellable(dir, &["push", "-u", &remote, &branch], cancel).map_err(|e| if e == PUSH_CANCELLED { e } else { format!("Couldn't push {branch}: {e}") })?;
    let mut msg = format!("Pushed {branch} to {remote}/{branch}.");
    match uncommitted(dir) {
        0 => {}
        1 => msg.push_str(" 1 uncommitted file wasn't pushed."),
        n => msg.push_str(&format!(" {n} uncommitted files weren't pushed.")),
    }
    Ok(msg)
}

/// Fast APFS copy-on-write clone of a directory on macOS (`cp -cR`),
/// falling back to standard recursive copy on non-APFS filesystems.
pub fn apfs_clone_dir(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() {
        return Err(format!("Source directory does not exist: {}", src.display()));
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("cp").args(["-cR", &src.to_string_lossy(), &dst.to_string_lossy()]).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
    }
    let out = Command::new("cp").args(["-R", &src.to_string_lossy(), &dst.to_string_lossy()]).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Applies git sparse-checkout cone paths to a worktree.
pub fn apply_sparse_checkout(dir: &Path, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    git(dir, &["sparse-checkout", "init", "--cone"])?;
    let mut args = vec!["sparse-checkout", "set"];
    args.extend(paths.iter().map(String::as_str));
    git(dir, &args).map(|_| ())
}

/// Updates submodules in a worktree according to policy: `"none"`, `"init"`,
/// or `"recursive"`.
pub fn update_submodules(dir: &Path, policy: &str) -> Result<(), String> {
    match policy {
        "init" => git(dir, &["submodule", "update", "--init"]).map(|_| ()),
        "recursive" => git(dir, &["submodule", "update", "--init", "--recursive"]).map(|_| ()),
        _ => Ok(()),
    }
}

/// Project-defined worktree create/remove layout scripts from
/// `.korupsi/worktree-layout.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeLayout {
    pub create: Option<String>,
    pub remove: Option<String>,
    pub sparse_paths: Vec<String>,
    pub submodules: String,
    pub cow_dirs: Vec<String>,
}

impl WorktreeLayout {
    /// What `.korupsi/worktree-layout.json` says, if the project has one.
    pub fn load(workspace: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(workspace.join(".korupsi/worktree-layout.json")).ok()?;
        let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
        let strs = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect();
        Some(Self {
            create: v["create"].as_str().map(String::from),
            remove: v["remove"].as_str().map(String::from),
            sparse_paths: strs("sparse_paths"),
            submodules: v["submodules"].as_str().unwrap_or_default().to_string(),
            cow_dirs: strs("cow_dirs"),
        })
    }
}

/// The main checkout of `dir`'s repository, also from inside one of its
/// worktrees: what layout approvals are kept under.
pub fn main_root(dir: &Path) -> PathBuf {
    git(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok()
        .map(PathBuf::from)
        .filter(|common| common.file_name().is_some_and(|n| n == ".git"))
        .and_then(|common| common.parent().map(Path::to_path_buf))
        .or_else(|| git(dir, &["rev-parse", "--show-toplevel"]).ok().map(PathBuf::from))
        .unwrap_or_else(|| dir.to_path_buf())
}

/// Where approved layout commands are kept: per computer, never in the repo.
pub(crate) fn approvals_file() -> PathBuf {
    korupsi_plugin_sdk::home_dir().unwrap_or_default().join(".korupsi").join("layout-approvals.json")
}

fn approval_key(root: &Path, kind: &str, cmd: &str) -> String {
    format!("{}\n{kind}\n{cmd}", root.display())
}

/// This exact `cmd` was approved as `root`'s `kind` ("create"/"remove")
/// script. A changed command needs approving again.
pub fn layout_approved(file: &Path, root: &Path, kind: &str, cmd: &str) -> bool {
    let key = approval_key(root, kind, cmd);
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
        .is_some_and(|list| list.contains(&key))
}

/// Approves (or with `allow` false, forgets) `root`'s layout commands as
/// they are now. What it approved, as (kind, command).
pub fn approve_layout(file: &Path, root: &Path, allow: bool) -> Result<Vec<(String, String)>, String> {
    let layout = WorktreeLayout::load(root).unwrap_or_default();
    let cmds: Vec<(String, String)> = [("create", layout.create), ("remove", layout.remove)]
        .into_iter()
        .filter_map(|(k, c)| c.map(|c| (k.to_owned(), c)))
        .collect();
    let mut list: Vec<String> = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let prefix = format!("{}\n", root.display());
    list.retain(|k| !k.starts_with(&prefix));
    if allow {
        list.extend(cmds.iter().map(|(k, c)| approval_key(root, k, c)));
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(file, serde_json::to_string_pretty(&list).unwrap_or_default()).map_err(|e| e.to_string())?;
    Ok(cmds)
}

fn unapproved(kind: &str, cmd: &str) -> String {
    format!("This project's worktree layout wants to run its {kind} script:\n\n    {cmd}\n\nIt runs only once you approve that exact command: send `/trust-layout`, then try again.")
}

/// The variables a layout script gets.
fn layout_env(root: &Path, dir: &Path, branch: &str, base: &str) -> Vec<(String, String)> {
    let root_s = root.to_string_lossy().into_owned();
    let dir_s = dir.to_string_lossy().into_owned();
    let parent = dir.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut env = Vec::new();
    {
        let prefix = "KORUPSI";
        env.push((format!("{prefix}_PROJECT_ROOT"), root_s.clone()));
        env.push((format!("{prefix}_WORKTREE_ROOT"), parent.clone()));
        env.push((format!("{prefix}_WORKTREE_PROJECT_PATH"), dir_s.clone()));
        env.push((format!("{prefix}_WORKTREE_BRANCH"), branch.to_owned()));
        env.push((format!("{prefix}_WORKTREE_BASE"), base.to_owned()));
        env.push((format!("{prefix}_WORKTREE_REPOSITORIES"), root_s.clone()));
    }
    env
}

/// How long a layout script may run.
const LAYOUT_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

/// Runs `cmd` with `sh -c` in `root`. Its output, or why it failed.
fn run_layout(root: &Path, cmd: &str, env: &[(String, String)]) -> Result<String, String> {
    use std::io::Read as _;
    use std::process::Stdio;
    let mut child = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(root)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > LAYOUT_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("it ran longer than 10 minutes and was stopped".into());
            }
            None => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    };
    let (mut out, mut err) = (String::new(), String::new());
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_string(&mut out);
    }
    if let Some(mut s) = child.stderr.take() {
        let _ = s.read_to_string(&mut err);
    }
    if status.success() {
        Ok(out.trim().to_owned())
    } else {
        let why = if err.trim().is_empty() { out.trim() } else { err.trim() };
        Err(if why.is_empty() { format!("exit status {}", status.code().unwrap_or(-1)) } else { why.to_owned() })
    }
}

/// Deletes the worktree's folder (uncommitted changes with it) and its
/// branch once that's merged; an unmerged branch is kept.
pub fn remove(workspace: &Path, worktree: &Path) -> Result<String, String> {
    let branch = branch(worktree);
    // The project's remove script cleans up first; unapproved,
    // the worktree goes anyway and the message says the script didn't run.
    let mut note = String::new();
    let root = main_root(workspace);
    if let Some(cmd) = WorktreeLayout::load(&root).and_then(|l| l.remove) {
        if layout_approved(&approvals_file(), &root, "remove", &cmd) {
            let env = layout_env(&root, worktree, branch.as_deref().unwrap_or_default(), "");
            if let Err(e) = run_layout(&root, &cmd, &env) {
                note = format!(" The worktree-layout remove script failed: {e}");
            }
        } else {
            note = format!(" Its remove script `{cmd}` didn't run: it isn't approved (`/trust-layout`).");
        }
    }
    remove_checkout(workspace, worktree, branch).map(|m| m + &note)
}

fn remove_checkout(workspace: &Path, worktree: &Path, branch: Option<String>) -> Result<String, String> {
    // Claude Code locks the worktrees it makes: a second --force removes those.
    let path = worktree.to_string_lossy();
    git(workspace, &["worktree", "remove", "--force", "--force", &path]).map_err(|e| format!("Couldn't remove the worktree: {e}"))?;
    let Some(branch) = branch else { return Ok(format!("Removed the worktree {}.", name(worktree))) };
    Ok(match git(workspace, &["branch", "-d", &branch]) {
        Ok(_) => format!("Removed the worktree {} and its branch {branch}.", name(worktree)),
        Err(_) => format!("Removed the worktree {}. Its branch {branch} isn't merged, so it was kept.", name(worktree)),
    })
}

// ── Pull Request Workflow ──────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrStatus {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub checks: String,
    pub review: String,
}

/// Drafts a concise Pull Request title and Markdown body from the worktree's
/// commits and diff stats against `base`.
pub fn draft_pr_summary(worktree: &Path, base: Option<&str>) -> (String, String) {
    let base_ref = base.unwrap_or("main");
    let commits = git(worktree, &["log", &format!("{base_ref}..HEAD"), "--pretty=format:- %s"]).unwrap_or_default();
    let diff_stat = git(worktree, &["diff", "--stat", &format!("{base_ref}..HEAD")]).unwrap_or_default();
    let first_subject = commits
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("- "))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Changes from {}", name(worktree)));
    let mut body = String::from("## Summary\n\n");
    if commits.trim().is_empty() {
        body.push_str(&format!("Changes prepared in worktree `{}`.\n", name(worktree)));
    } else {
        body.push_str(&commits);
        body.push('\n');
    }
    if !diff_stat.trim().is_empty() {
        body.push_str("\n## Diff Stat\n\n```\n");
        body.push_str(diff_stat.trim());
        body.push_str("\n```\n");
    }
    (first_subject, body)
}

/// Converts a GitHub/GitLab SSH or HTTPS remote URL into a compare/PR URL
/// when `gh`/`glab` is unavailable.
pub fn compare_pr_url(remote_url: &str, base: &str, head: &str) -> Option<String> {
    let clean = remote_url.trim().trim_end_matches(".git");
    let https = if let Some(rest) = clean.strip_prefix("git@") {
        let (host, path) = rest.split_once(':')?;
        format!("https://{host}/{path}")
    } else if clean.starts_with("https://") || clean.starts_with("http://") {
        clean.to_string()
    } else {
        return None;
    };
    if https.contains("gitlab") {
        Some(format!("{https}/-/merge_requests/new?merge_request[source_branch]={head}&merge_request[target_branch]={base}"))
    } else {
        Some(format!("{https}/compare/{base}...{head}?expand=1"))
    }
}

/// Drafts a PR's (title, body) from (branch, base, commits, diff stat).
pub type DraftFn<'a> = dyn Fn(&str, &str, &str, &str) -> Option<(String, String)> + 'a;

/// Pushes the worktree branch and opens a Pull Request via `gh` (or `glab`),
/// falling back to the remote's web compare URL.
/// Without a `title` and `body`, they are what `write(branch, base,
/// commits, diff stat)` returns (the text generator), else
/// the drafted summary.
pub fn create_pr(
    worktree: &Path,
    base: Option<&str>,
    title: Option<&str>,
    body: Option<&str>,
    write: &DraftFn<'_>,
) -> Result<String, String> {
    let _ = commit_leftovers(worktree)?;
    let head = branch(worktree).ok_or("Worktree is on a detached HEAD.")?;
    let base_ref = base.unwrap_or("main");
    git(worktree, &["push", "-u", "origin", &head]).map_err(|e| format!("Couldn't push {head}: {e}"))?;
    let (draft_title, draft_body) = draft_pr_summary(worktree, Some(base_ref));
    let written = if title.is_none() && body.is_none() {
        let commits = git(worktree, &["log", &format!("{base_ref}..HEAD"), "--pretty=format:- %s%n%b"]).unwrap_or_default();
        let stat = git(worktree, &["diff", "--stat", &format!("{base_ref}..HEAD")]).unwrap_or_default();
        write(&head, base_ref, &commits, &stat)
    } else {
        None
    };
    let (draft_title, draft_body) = match written {
        Some((t, b)) => (t, if b.trim().is_empty() { draft_body } else { b }),
        None => (draft_title, draft_body),
    };
    let title = title.filter(|t| !t.trim().is_empty()).unwrap_or(&draft_title);
    let body = body.filter(|b| !b.trim().is_empty()).unwrap_or(&draft_body);

    if let Ok(out) = Command::new("gh")
        .args(["pr", "create", "--base", base_ref, "--head", &head, "--title", title, "--body", body])
        .current_dir(worktree)
        .output()
    {
        if out.status.success() {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if url.is_empty() { format!("Created PR for {head}.") } else { url });
        }
    }
    if let Ok(out) = Command::new("glab")
        .args(["mr", "create", "--target-branch", base_ref, "--source-branch", &head, "--title", title, "--description", body, "--yes"])
        .current_dir(worktree)
        .output()
    {
        if out.status.success() {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if url.is_empty() { format!("Created MR for {head}.") } else { url });
        }
    }
    let remote = git(worktree, &["remote", "get-url", "origin"]).unwrap_or_default();
    if let Some(url) = compare_pr_url(&remote, base_ref, &head) {
        return Ok(format!("Pushed {head}. Open PR: {url}"));
    }
    Ok(format!("Pushed {head} to origin (install `gh` or `glab` to create PRs directly)."))
}

/// Queries live PR status and CI check summary via `gh pr view`.
pub fn pr_status(worktree: &Path) -> Option<PrStatus> {
    let out = Command::new("gh")
        .args(["pr", "view", "--json", "number,title,url,state,reviewDecision,statusCheckRollup"])
        .current_dir(worktree)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let checks = v["statusCheckRollup"].as_array().map(|arr| {
        let mut pass = 0usize;
        let mut fail = 0usize;
        let mut pending = 0usize;
        for c in arr {
            let concl = c["conclusion"].as_str().unwrap_or_default();
            let status = c["status"].as_str().unwrap_or_default();
            if matches!(concl, "SUCCESS" | "NEUTRAL" | "SKIPPED") {
                pass += 1;
            } else if matches!(concl, "FAILURE" | "TIMED_OUT" | "CANCELLED") {
                fail += 1;
            } else if !status.is_empty() {
                pending += 1;
            }
        }
        format!("{pass} pass, {fail} fail, {pending} pending")
    }).unwrap_or_default();
    Some(PrStatus {
        number: v["number"].as_u64().unwrap_or(0),
        title: v["title"].as_str().unwrap_or_default().to_string(),
        url: v["url"].as_str().unwrap_or_default().to_string(),
        state: v["state"].as_str().unwrap_or_default().to_string(),
        checks,
        review: v["reviewDecision"].as_str().unwrap_or_default().to_string(),
    })
}

/// Fetches PR review comments formatted cleanly for "Fix PR Comments".
pub fn fetch_pr_comments(worktree: &Path) -> Result<String, String> {
    let out = Command::new("gh")
        .args(["pr", "view", "--json", "number,title,comments,reviews"])
        .current_dir(worktree)
        .output()
        .map_err(|e| format!("Couldn't run `gh`: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let mut lines = Vec::new();
    for c in v["comments"].as_array().into_iter().flatten() {
        let author = c["author"]["login"].as_str().unwrap_or("reviewer");
        let body = c["body"].as_str().unwrap_or_default().trim();
        if !body.is_empty() {
            lines.push(format!("- **{author}:** {body}"));
        }
    }
    for r in v["reviews"].as_array().into_iter().flatten() {
        let author = r["author"]["login"].as_str().unwrap_or("reviewer");
        let state = r["state"].as_str().unwrap_or_default();
        let body = r["body"].as_str().unwrap_or_default().trim();
        if !body.is_empty() {
            lines.push(format!("- **{author}** ({state}): {body}"));
        }
    }
    if lines.is_empty() {
        return Err("No review comments found on this PR.".into());
    }
    Ok(format!(
        "Please address these Pull Request review comments for PR #{} ({}):\n\n{}",
        v["number"].as_u64().unwrap_or(0),
        v["title"].as_str().unwrap_or_default(),
        lines.join("\n")
    ))
}

/// Merges the worktree's PR via `gh pr merge --squash --delete-branch` and
/// removes the local worktree. `drop_agent_credits`: the squash commit's
/// body is the PR's commit messages without agents' co-author trailers.
pub fn merge_pr_and_cleanup(workspace: &Path, worktree: &Path, drop_agent_credits: bool) -> Result<String, String> {
    let mut cmd = Command::new("gh");
    cmd.args(["pr", "merge", "--squash", "--delete-branch"]);
    if drop_agent_credits {
        if let Some(body) = squash_body_without_agents(worktree) {
            cmd.args(["--body", &body]);
        }
    }
    let out = cmd
        .current_dir(worktree)
        .output()
        .map_err(|e| format!("Couldn't run `gh pr merge`: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let removed = remove(workspace, worktree).unwrap_or_else(|e| format!("Merged PR (worktree cleanup note: {e})"));
    Ok(format!("Merged PR. {removed}"))
}

/// The PR's commit messages, as GitHub's squash body lists them, with
/// agents' `Co-Authored-By:` lines removed; `None` when `gh` can't say.
fn squash_body_without_agents(worktree: &Path) -> Option<String> {
    let out = Command::new("gh").args(["pr", "view", "--json", "commits"]).current_dir(worktree).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(squash_body(&v))
}

fn squash_body(pr: &serde_json::Value) -> String {
    let messages: Vec<String> = pr["commits"]
        .as_array()
        .map(|commits| {
            commits
                .iter()
                .map(|c| {
                    let head = c["messageHeadline"].as_str().unwrap_or_default();
                    let body = c["messageBody"].as_str().unwrap_or_default().trim();
                    let full = if body.is_empty() { format!("* {head}") } else { format!("* {head}\n\n{body}") };
                    crate::scm::strip_agent_coauthors(&full)
                })
                .collect()
        })
        .unwrap_or_default();
    messages.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squash_body_drops_agent_credits_and_keeps_people() {
        let pr = serde_json::json!({ "commits": [
            { "messageHeadline": "Add login", "messageBody": "Co-Authored-By: Claude Opus <noreply@anthropic.com>\nCo-Authored-By: Ana <ana@x.io>" },
            { "messageHeadline": "Fix typo", "messageBody": "" }
        ]});
        let body = squash_body(&pr);
        assert_eq!(body, "* Add login\n\nCo-Authored-By: Ana <ana@x.io>\n\n* Fix typo");
    }

    struct Repo(PathBuf);

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A repository on `main` with one commit, plus a worktree `wt` on
    /// branch `worktree-wt`.
    fn repo(tag: &str) -> (Repo, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("korupsi_wt_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "T"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&ws, args).unwrap();
        }
        std::fs::write(ws.join("a.txt"), "one\n").unwrap();
        git(&ws, &["add", "-A"]).unwrap();
        git(&ws, &["commit", "-qm", "first"]).unwrap();
        let wt = ws.join(".claude/worktrees/wt");
        git(&ws, &["worktree", "add", "-q", "-b", "worktree-wt", wt.to_str().unwrap()]).unwrap();
        (Repo(root), ws, wt)
    }

    #[test]
    fn status_counts_the_work_ahead_and_sees_it_merged() {
        let (_r, ws, wt) = repo("status");
        let fresh = status(&ws, &wt, Some("main"), None);
        assert_eq!((fresh.name.as_str(), fresh.branch.as_deref(), fresh.base.as_deref()), ("wt", Some("worktree-wt"), Some("main")));
        assert_eq!((fresh.ahead, fresh.merged), (0, false), "nothing done yet isn't merged");

        std::fs::write(wt.join("b.txt"), "login\n").unwrap();
        assert_eq!(status(&ws, &wt, Some("main"), None).changes, 1);
        git(&wt, &["add", "-A"]).unwrap();
        git(&wt, &["commit", "-qm", "login"]).unwrap();
        let ahead = status(&ws, &wt, None, Some("main"));
        assert_eq!((ahead.ahead, ahead.changes, ahead.merged), (1, 0, false), "the fallback base");

        git(&ws, &["merge", "-q", "worktree-wt"]).unwrap();
        assert!(status(&ws, &wt, Some("main"), None).merged);
    }

    #[test]
    fn bringing_leaves_the_work_uncommitted_in_the_checked_out_target() {
        let (_r, ws, wt) = repo("bring");
        std::fs::write(wt.join("a.txt"), "two\n").unwrap();
        git(&wt, &["commit", "-qam", "two"]).unwrap();
        std::fs::write(wt.join("b.txt"), "login\n").unwrap();
        let msg = bring_to(&ws, &wt, "main").unwrap();
        assert!(msg.contains("Brought 2 files") && msg.contains("uncommitted"), "{msg}");
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "two\n");
        assert_eq!(std::fs::read_to_string(ws.join("b.txt")).unwrap(), "login\n");
        assert_eq!(git(&ws, &["rev-list", "--count", "main"]).unwrap(), "1", "nothing committed on main");
        assert_eq!(git(&wt, &["status", "--porcelain"]).unwrap(), "?? b.txt", "the worktree keeps its changes as they were");
    }

    #[test]
    fn bringing_into_a_branch_not_checked_out_switches_the_workspace_to_it() {
        let (_r, ws, wt) = repo("switch");
        git(&ws, &["branch", "auth"]).unwrap();
        std::fs::write(wt.join("register.txt"), "r\n").unwrap();
        let msg = bring_to(&ws, &wt, "auth").unwrap();
        assert!(msg.contains("now on auth"), "{msg}");
        assert_eq!(branch(&ws).as_deref(), Some("auth"));
        assert!(ws.join("register.txt").exists());
    }

    #[test]
    fn a_clash_changes_nothing() {
        let (_r, ws, wt) = repo("conflict");
        std::fs::write(wt.join("a.txt"), "worktree\n").unwrap();
        std::fs::write(wt.join("new.txt"), "n\n").unwrap();
        std::fs::write(ws.join("a.txt"), "main\n").unwrap();
        git(&ws, &["commit", "-qam", "main side"]).unwrap();
        let err = bring_to(&ws, &wt, "main").unwrap_err();
        assert!(err.contains("nothing was brought over"), "{err}");
        assert_eq!(git(&ws, &["status", "--porcelain", "--untracked-files=no"]).unwrap(), "");
        assert!(!ws.join("new.txt").exists(), "not even the new file");
        assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "main\n");
    }

    #[test]
    fn nothing_new_is_said_plainly() {
        let (_r, ws, wt) = repo("nothing");
        assert!(bring_to(&ws, &wt, "main").unwrap().contains("has nothing"));
    }

    #[test]
    fn removing_deletes_a_merged_branch_and_keeps_an_unmerged_one() {
        let (_r, ws, wt) = repo("remove");
        git(&ws, &["worktree", "lock", wt.to_str().unwrap()]).unwrap();
        assert!(remove(&ws, &wt).unwrap().contains("and its branch"));
        assert!(!wt.exists());

        let other = ws.join(".claude/worktrees/other");
        git(&ws, &["worktree", "add", "-q", "-b", "worktree-other", other.to_str().unwrap()]).unwrap();
        std::fs::write(other.join("c.txt"), "c\n").unwrap();
        commit_leftovers(&other).unwrap();
        assert!(remove(&ws, &other).unwrap().contains("kept"));
        assert!(git(&ws, &["rev-parse", "--verify", "worktree-other"]).is_ok());
    }

    #[test]
    fn pushing_as_the_worktree_name_makes_that_remote_branch() {
        let (r, ws, wt) = repo("push");
        let bare = r.0.join("remote.git");
        git(&r.0, &["init", "-q", "--bare", bare.to_str().unwrap()]).unwrap();
        git(&ws, &["remote", "add", "origin", bare.to_str().unwrap()]).unwrap();
        std::fs::write(wt.join("d.txt"), "d\n").unwrap();
        let msg = push_as(&wt, "wt", &AtomicBool::new(false)).unwrap();
        assert!(msg.contains("origin/wt"), "{msg}");
        assert!(git(&bare, &["rev-parse", "--verify", "refs/heads/wt"]).is_ok());
    }

    #[test]
    fn a_cancelled_push_keeps_the_commit_made_before_it() {
        let (r, ws, wt) = repo("push_cancel");
        let bare = r.0.join("remote.git");
        git(&r.0, &["init", "-q", "--bare", bare.to_str().unwrap()]).unwrap();
        git(&ws, &["remote", "add", "origin", bare.to_str().unwrap()]).unwrap();
        std::fs::write(wt.join("e.txt"), "e\n").unwrap();
        let err = push_as(&wt, "wt", &AtomicBool::new(true)).unwrap_err();
        assert!(err.starts_with(PUSH_CANCELLED) && err.contains("stay committed"), "{err}");
        assert_eq!(uncommitted(&wt), 0, "the commit stays");
        assert!(git(&bare, &["rev-parse", "--verify", "refs/heads/wt"]).is_err(), "nothing pushed");
    }

    #[test]
    fn any_engine_gets_a_worktree_like_claude_codes() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("makelar_wt_create_{nanos}"));
        std::fs::create_dir_all(&ws).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@e.st"], &["config", "user.name", "T"], &["commit", "-q", "--allow-empty", "-m", "first"]] {
            git(&ws, args).unwrap();
        }
        let dir = create(&ws, "fix-parser", &Config::default()).unwrap().dir;
        assert!(dir.ends_with(".claude/worktrees/fix-parser") && dir.join(".git").exists());
        assert_eq!(branch(&dir).as_deref(), Some("worktree-fix-parser"));
        assert_eq!(create(&ws, "fix-parser", &Config::default()).unwrap().dir, dir, "made once, then reused");
        assert_eq!(list(&ws, &Config::default()).len(), 1);
        assert!(git(&ws, &["status", "--porcelain"]).unwrap().is_empty(), "the worktrees folder stays out of git status");
        let outside = std::env::temp_dir().join(format!("makelar_wt_none_{nanos}"));
        std::fs::create_dir_all(&outside).unwrap();
        assert!(create(&outside, "x", &Config::default()).is_err());
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// A repository with one commit, in a folder of its own under a fresh
    /// temporary folder (both returned; the second is removed on drop).
    fn bare_repo(tag: &str) -> (Repo, PathBuf) {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let top = std::env::temp_dir().join(format!("makelar_wt_{tag}_{nanos}"));
        let ws = top.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@e.st"], &["config", "user.name", "T"], &["config", "commit.gpgsign", "false"]] {
            git(&ws, args).unwrap();
        }
        (Repo(top), ws)
    }

    #[test]
    fn worktreeinclude_copies_only_ignored_files_it_lists() {
        let (_r, ws) = bare_repo("include");
        std::fs::write(ws.join(".gitignore"), ".env\n.env.local\nsecret.key\ntarget/\nconfig/local.toml\n").unwrap();
        std::fs::write(ws.join(".worktreeinclude"), ".env*\nconfig/local.toml\nnotes.txt\n").unwrap();
        std::fs::write(ws.join("app.rs"), "fn main() {}\n").unwrap();
        git(&ws, &["add", "-A"]).unwrap();
        git(&ws, &["commit", "-qm", "first"]).unwrap();
        std::fs::write(ws.join(".env"), "A=1\n").unwrap();
        std::fs::write(ws.join(".env.local"), "B=2\n").unwrap();
        std::fs::write(ws.join("secret.key"), "not listed\n").unwrap();
        std::fs::create_dir_all(ws.join("config")).unwrap();
        std::fs::write(ws.join("config/local.toml"), "x = 1\n").unwrap();
        std::fs::create_dir_all(ws.join("target")).unwrap();
        std::fs::write(ws.join("target/out"), "").unwrap();
        // Listed but not ignored: a file in progress, not the worktree's.
        std::fs::write(ws.join("notes.txt"), "draft\n").unwrap();

        let made = create(&ws, "env", &Config::default()).unwrap();
        let mut copied = made.copied.clone();
        copied.sort();
        assert_eq!(copied, [".env", ".env.local", "config/local.toml"]);
        assert_eq!(std::fs::read_to_string(made.dir.join(".env")).unwrap(), "A=1\n");
        assert!(!made.dir.join("secret.key").exists() && !made.dir.join("notes.txt").exists() && !made.dir.join("target").exists());

        // Already there: kept, and nothing copied again.
        std::fs::write(made.dir.join(".env"), "mine\n").unwrap();
        assert!(copy_included(&ws, &made.dir).iter().all(|p| p != ".env"));
        assert_eq!(std::fs::read_to_string(made.dir.join(".env")).unwrap(), "mine\n");
        assert!(create(&ws, "env", &Config::default()).unwrap().copied.is_empty(), "reused: no copying");
    }

    #[test]
    fn without_a_worktreeinclude_nothing_is_copied() {
        let (_r, ws) = bare_repo("noinclude");
        std::fs::write(ws.join(".gitignore"), ".env\n").unwrap();
        git(&ws, &["add", "-A"]).unwrap();
        git(&ws, &["commit", "-qm", "first"]).unwrap();
        std::fs::write(ws.join(".env"), "A=1\n").unwrap();
        let made = create(&ws, "plain", &Config::default()).unwrap();
        assert!(made.copied.is_empty() && !made.dir.join(".env").exists());
    }

    #[test]
    fn location_and_branch_prefix_come_from_the_config() {
        let (r, ws) = bare_repo("config");
        git(&ws, &["commit", "-q", "--allow-empty", "-m", "first"]).unwrap();
        let inside = Config { location: Some(".korupsi/worktrees".into()), branch_prefix: Some("makelar/".into()) };
        let made = create(&ws, "login", &inside).unwrap();
        assert!(made.dir.ends_with("proj/.korupsi/worktrees/login"), "{}", made.dir.display());
        assert_eq!(branch(&made.dir).as_deref(), Some("makelar/login"));
        assert!(git(&ws, &["status", "--porcelain"]).unwrap().is_empty(), "excluded locally");
        assert!(list(&ws, &inside).iter().any(|d| d.ends_with("login")));

        // Outside the repository: in a folder named after it.
        let shared = r.0.join("all-worktrees");
        let outside = Config { location: Some(shared.to_string_lossy().into_owned()), branch_prefix: None };
        let made = create(&ws, "api", &outside).unwrap();
        assert!(made.dir.ends_with("all-worktrees/proj/api"), "{}", made.dir.display());
        assert_eq!(branch(&made.dir).as_deref(), Some("worktree-api"));
        assert!(list(&ws, &outside).iter().any(|d| d.ends_with("api")));

        let bad = Config { location: None, branch_prefix: Some("bad..prefix".into()) };
        assert!(create(&ws, "x", &bad).unwrap_err().contains("branch prefix"));
    }

    #[test]
    fn relative_locations_resolve_against_the_repository() {
        let root = Path::new("/w/proj");
        assert_eq!(Config::default().base(root), Path::new("/w/proj/.claude/worktrees"));
        let up = Config { location: Some("../wt".into()), branch_prefix: None };
        assert_eq!(up.base(root), Path::new("/w/wt/proj"));
        let blank = Config { location: Some("  ".into()), branch_prefix: Some(String::new()) };
        assert_eq!(blank.base(root), Path::new("/w/proj/.claude/worktrees"));
        assert_eq!(blank.branch("x"), "x", "an empty prefix is allowed");
    }

    #[test]
    fn drafts_pr_summary_and_builds_compare_urls() {
        let (_r, _ws, wt) = repo("pr_draft");
        std::fs::write(wt.join("feature.rs"), "pub fn feat() {}\n").unwrap();
        git(&wt, &["add", "-A"]).unwrap();
        git(&wt, &["commit", "-qm", "Add feature module"]).unwrap();
        let (title, body) = draft_pr_summary(&wt, Some("main"));
        assert_eq!(title, "Add feature module");
        assert!(body.contains("feature.rs"));
        assert_eq!(
            compare_pr_url("git@github.com:reistudio/korupsi.git", "main", "worktree-wt").as_deref(),
            Some("https://github.com/reistudio/korupsi/compare/main...worktree-wt?expand=1")
        );
        assert_eq!(
            compare_pr_url("https://gitlab.com/org/repo.git", "main", "feat").as_deref(),
            Some("https://gitlab.com/org/repo/-/merge_requests/new?merge_request[source_branch]=feat&merge_request[target_branch]=main")
        );
    }

    #[test]
    fn layout_scripts_need_their_exact_command_approved() {
        let (_repo, ws, wt) = repo("layout");
        let ws = std::fs::canonicalize(&ws).unwrap();
        let file = ws.parent().unwrap().join("approvals.json");
        std::fs::create_dir_all(ws.join(".korupsi")).unwrap();
        std::fs::write(
            ws.join(".korupsi/worktree-layout.json"),
            r#"{ "create": "git worktree add -q -b \"$KORUPSI_WORKTREE_BRANCH\" \"$KORUPSI_WORKTREE_PROJECT_PATH\"", "remove": "echo bye", "submodules": "none" }"#,
        )
        .unwrap();
        let layout = WorktreeLayout::load(&ws).expect("from worktree-layout.json");
        assert_eq!(layout.submodules, "none");
        let script = layout.create.clone().unwrap();
        // A worktree's checkout keeps approvals under the main one.
        assert_eq!(main_root(&wt), ws);
        assert!(!layout_approved(&file, &ws, "create", &script));
        let approved = approve_layout(&file, &ws, true).unwrap();
        assert_eq!(approved.len(), 2);
        assert!(layout_approved(&file, &ws, "create", &script));
        assert!(!layout_approved(&file, &ws, "create", "rm -rf /"), "another command isn't approved");
        approve_layout(&file, &ws, false).unwrap();
        assert!(!layout_approved(&file, &ws, "create", &script));
        // The script makes the worktree with the variables it's given.
        let dir = ws.join(".claude/worktrees/made");
        run_layout(&ws, &script, &layout_env(&ws, &dir, "worktree-made", "main")).unwrap();
        assert!(dir.join(".git").exists());
        assert_eq!(branch(&dir).as_deref(), Some("worktree-made"));
        assert!(run_layout(&ws, "echo nope >&2; exit 3", &[]).unwrap_err().contains("nope"));
        // Unapproved, create refuses and says how to approve.
        let err = create(&ws, "other", &Config::default()).unwrap_err();
        assert!(err.contains("/trust-layout"), "{err}");
    }
}
