//! Turn-by-turn checkpointing and rewind:
//! Saves git status and file snapshots before each agent turn, persisted to
//! disk per session so code rewind survives restarts.
//!
//! In a Git repo on this computer the checkpoint is a commit of the whole
//! working tree, untracked files included (built in a throwaway index, so
//! the real index and the files aren't touched), kept from `git gc` by a
//! hidden ref under `refs/korupsi/checkpoints/`. Restoring it
//! also deletes files made since. In Isolation Mode (git in the container)
//! it's still `git stash create` / `HEAD`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};

/// Checkpoint retention window: prune files older than 30 days.
const RETENTION_SECS: u64 = 30 * 86_400;
/// Where the whole-tree checkpoints' commits are kept from `git gc`.
pub const REF_PREFIX: &str = "refs/korupsi/checkpoints/";

#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    /// Git stash / commit hash at the moment checkpoint was created (if git repo).
    pub git_hash: Option<String>,
    /// Fallback / per-file snapshot for files modified during the turn (path -> original content).
    pub file_snapshots: HashMap<String, Option<String>>,
    /// `git_hash` is a whole-tree commit ([`snapshot_commit`]), untracked
    /// files included; else a stash or `HEAD`.
    pub full_tree: bool,
}

impl Checkpoint {
    pub fn new(git_hash: Option<String>) -> Self {
        Self {
            git_hash,
            file_snapshots: HashMap::new(),
            full_tree: false,
        }
    }

    /// Records the current content of `file_path` before Claude modifies it.
    pub fn record_file(&mut self, file_path: &Path) {
        let key = file_path.to_string_lossy().to_string();
        if self.file_snapshots.contains_key(&key) {
            return;
        }
        let content = if crate::workfs::exists(file_path) {
            crate::workfs::read(file_path)
        } else {
            None // File did not exist before
        };
        self.file_snapshots.insert(key, content);
    }

    fn to_json(&self) -> Value {
        let mut files = serde_json::Map::new();
        for (path, content) in &self.file_snapshots {
            files.insert(
                path.clone(),
                match content {
                    Some(text) => Value::String(text.clone()),
                    None => Value::Null,
                },
            );
        }
        json!({
            "gitHash": self.git_hash,
            "fullTree": self.full_tree,
            "files": Value::Object(files),
        })
    }

    fn from_json(v: &Value) -> Self {
        let git_hash = v.get("gitHash").and_then(Value::as_str).map(String::from);
        let mut file_snapshots = HashMap::new();
        if let Some(obj) = v.get("files").and_then(Value::as_object) {
            for (path, val) in obj {
                file_snapshots.insert(path.clone(), val.as_str().map(String::from));
            }
        }
        let full_tree = v.get("fullTree").and_then(Value::as_bool).unwrap_or(false);
        Self { git_hash, file_snapshots, full_tree }
    }
}

fn store_path(data_dir: &Path, workspace: &str, session_id: &str) -> PathBuf {
    let ws_key = crate::state::bookmark_key(workspace);
    let safe_id: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    data_dir.join("checkpoints").join(format!("{ws_key}-{safe_id}.json"))
}

/// Persists all user-turn checkpoints for `session_id` to `<data_dir>/checkpoints/`.
/// Keyed by 0-based user-turn ordinal so checkpoints re-attach cleanly on reload.
pub fn save_session(data_dir: &Path, workspace: &str, session_id: &str, checkpoints: &[(usize, Checkpoint)]) {
    if session_id.is_empty() || checkpoints.is_empty() {
        return;
    }
    let dir = data_dir.join("checkpoints");
    let _ = std::fs::create_dir_all(&dir);
    let entries: Vec<Value> = checkpoints
        .iter()
        .map(|(turn_index, cp)| json!({ "turn": turn_index, "checkpoint": cp.to_json() }))
        .collect();
    let payload = json!({
        "version": 1,
        "sessionId": session_id,
        "entries": entries,
    });
    let target = store_path(data_dir, workspace, session_id);
    let tmp = target.with_extension("json.tmp");
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &target);
    }
    prune_old(&dir);
}

/// Loads persisted turn-index → `Checkpoint` entries for `session_id`.
pub fn load_session(data_dir: &Path, workspace: &str, session_id: &str) -> Vec<(usize, Checkpoint)> {
    if session_id.is_empty() {
        return Vec::new();
    }
    let path = store_path(data_dir, workspace, session_id);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    val.get("entries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let turn = e.get("turn")?.as_u64()? as usize;
                    let cp = Checkpoint::from_json(e.get("checkpoint")?);
                    Some((turn, cp))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Deletes checkpoint files older than `RETENTION_SECS`.
fn prune_old(dir: &Path) {
    let cutoff = SystemTime::now().checked_sub(Duration::from_secs(RETENTION_SECS));
    let Some(cutoff) = cutoff else { return };
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified < cutoff {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// Creates a checkpoint before a turn starts in `workspace`.
pub fn create_checkpoint(workspace: Option<&Path>) -> Checkpoint {
    let Some(ws) = workspace else {
        return Checkpoint::new(None);
    };

    // 0. The whole tree, pinned by a hidden ref.
    if let Some(commit) = snapshot_commit(ws) {
        keep_ref(ws, &commit);
        return Checkpoint { full_tree: true, ..Checkpoint::new(Some(commit)) };
    }

    // 1. git stash create -u (captures untracked and tracked changes without
    // modifying the working tree); in Isolation Mode, the container's repo.
    let stash = crate::workfs::git(ws, &["stash", "create", "-u"]).or_else(|| crate::workfs::git(ws, &["stash", "create"]));
    if let Some(hash) = stash.map(|h| h.trim().to_string()).filter(|h| !h.is_empty()) {
        return Checkpoint::new(Some(hash));
    }

    // 2. If working directory was clean, record HEAD commit
    if let Some(hash) = crate::workfs::git(ws, &["rev-parse", "HEAD"]).map(|h| h.trim().to_string()).filter(|h| !h.is_empty()) {
        return Checkpoint::new(Some(hash));
    }

    Checkpoint::new(None)
}

/// `git` in `dir` on this computer, with `env`; its output when it worked.
fn git_local(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(["-c", "core.hooksPath=/dev/null"]).args(args).envs(env.iter().copied()).current_dir(dir).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A commit of `ws`'s whole working tree as it is now (tracked changes,
/// deletions and untracked files that aren't ignored), on top of `HEAD`.
/// Built in a copy of the index, so neither the index nor the files
/// change. `None` outside a Git repo or in Isolation Mode.
pub fn snapshot_commit(ws: &Path) -> Option<String> {
    static N: AtomicU32 = AtomicU32::new(0);
    if crate::workfs::container().is_some() {
        return None;
    }
    let index = git_local(ws, &[], &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let index = PathBuf::from(index);
    let tmp = index.with_file_name(format!("korupsi-checkpoint-{}-{}.index", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    // The real index's file stats spare hashing every unchanged file.
    if index.is_file() {
        std::fs::copy(&index, &tmp).ok()?;
    }
    let tmp_str = tmp.to_string_lossy().into_owned();
    let env = [("GIT_INDEX_FILE", tmp_str.as_str())];
    let tree = git_local(ws, &env, &["add", "-A", "--", ":/"]).and_then(|_| git_local(ws, &env, &["write-tree"]));
    let _ = std::fs::remove_file(&tmp);
    let tree = tree.filter(|t| !t.is_empty())?;
    let who = [
        ("GIT_AUTHOR_NAME", "Korupsi"),
        ("GIT_AUTHOR_EMAIL", "checkpoint@korupsi.local"),
        ("GIT_COMMITTER_NAME", "Korupsi"),
        ("GIT_COMMITTER_EMAIL", "checkpoint@korupsi.local"),
    ];
    let mut args = vec!["commit-tree", tree.as_str(), "-m", "Korupsi checkpoint"];
    let head = git_local(ws, &[], &["rev-parse", "--verify", "-q", "HEAD"]);
    if let Some(h) = head.as_deref() {
        args.extend(["-p", h]);
    }
    git_local(ws, &who, &args).filter(|c| !c.is_empty())
}

/// Pins `commit` under [`REF_PREFIX`] so `git gc` keeps it, and drops
/// pins older than the retention window.
fn keep_ref(ws: &Path, commit: &str) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let _ = git_local(ws, &[], &["update-ref", &format!("{REF_PREFIX}{now}-{}", &commit[..commit.len().min(12)]), commit]);
    let cutoff = (now / 1000) as u64 - RETENTION_SECS.min((now / 1000) as u64);
    let list = git_local(ws, &[], &["for-each-ref", "--format=%(refname) %(committerdate:unix)", REF_PREFIX]).unwrap_or_default();
    for (name, at) in list.lines().filter_map(|l| l.rsplit_once(' ')) {
        if at.parse::<u64>().is_ok_and(|t| t < cutoff) {
            let _ = git_local(ws, &[], &["update-ref", "-d", name]);
        }
    }
}

/// The working tree as it is now, pinned like a checkpoint (before a
/// restore, so it can be undone); its commit.
pub fn keep_current(ws: &Path) -> Option<String> {
    let commit = snapshot_commit(ws)?;
    keep_ref(ws, &commit);
    Some(commit)
}

/// Files in the working tree now that `checkpoint` (a whole-tree commit)
/// didn't have: what the turn made, to delete on restore.
fn added_since(ws: &Path, checkpoint: &str) -> Vec<String> {
    let Some(now) = snapshot_commit(ws) else { return Vec::new() };
    git_local(ws, &[], &["diff", "--name-only", "--no-renames", "--diff-filter=A", "-z", checkpoint, &now])
        .map(|out| out.split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Restores files in `workspace` to the state captured in `checkpoint`.
pub fn restore_code(workspace: Option<&Path>, checkpoint: &Checkpoint) -> Result<String, String> {
    let mut restored_git = false;

    // 0. A whole-tree checkpoint: the files as they were, and the ones made
    // since gone. The index stays as it is.
    if let (Some(ws), Some(hash), true) = (workspace, &checkpoint.git_hash, checkpoint.full_tree) {
        let top = git_local(ws, &[], &["rev-parse", "--show-toplevel"]).map(PathBuf::from).ok_or("This folder isn't a Git repository any more.")?;
        let added = added_since(ws, hash);
        git_local(&top, &[], &["restore", "--source", hash, "--worktree", "--", ":/"]).ok_or_else(|| format!("git couldn't restore checkpoint {}", &hash[..hash.len().min(8)]))?;
        for rel in &added {
            let _ = std::fs::remove_file(top.join(rel));
        }
        // Ignored files the turn edited (.env) are only in the snapshots.
        restore_snapshots(checkpoint);
        return Ok(if added.is_empty() { "Code restored to checkpoint.".into() } else { format!("Code restored to checkpoint; {} new file(s) removed.", added.len()) });
    }

    // 1. Restore tracked files via git if hash is available
    // In Isolation Mode the checkpoint's repo and files are the container's:
    // nothing here touches the folder on this Mac.
    if let (Some(ws), Some(hash)) = (workspace, &checkpoint.git_hash) {
        if crate::workfs::git(ws, &["restore", "--source", hash, "--worktree", "--staged", "--", "."]).is_none() {
            // Fallback to git checkout
            let _ = crate::workfs::git(ws, &["checkout", hash, "--", "."]);
        }
        restored_git = true;
    }

    // 2. Restore file snapshots (handles untracked files or workspaces without git)
    restore_snapshots(checkpoint);

    if restored_git || !checkpoint.file_snapshots.is_empty() {
        Ok("Code restored to checkpoint.".to_string())
    } else {
        Ok("No changes to revert.".to_string())
    }
}

/// The files the turn touched, as they were before it.
fn restore_snapshots(checkpoint: &Checkpoint) {
    for (path_str, original_content) in &checkpoint.file_snapshots {
        let path = Path::new(path_str);
        match original_content {
            Some(content) => {
                let _ = crate::workfs::write(path, content);
            }
            None => {
                // File did not exist before this turn; remove it
                if crate::workfs::exists(path) {
                    let _ = crate::workfs::remove(path);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_restores_file_snapshots() {
        let temp_dir = std::env::temp_dir().join(format!("korupsi_test_cp_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let test_file = temp_dir.join("test.txt");

        std::fs::write(&test_file, "original content").unwrap();

        let mut cp = Checkpoint::new(None);
        cp.record_file(&test_file);

        // Modify file
        std::fs::write(&test_file, "modified by agent").unwrap();
        assert_eq!(std::fs::read_to_string(&test_file).unwrap(), "modified by agent");

        // Restore
        let res = restore_code(Some(&temp_dir), &cp);
        assert!(res.is_ok());
        assert_eq!(std::fs::read_to_string(&test_file).unwrap(), "original content");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn removes_newly_created_files_on_restore() {
        let temp_dir = std::env::temp_dir().join(format!("korupsi_test_cp_new_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&temp_dir);
        let new_file = temp_dir.join("new_file.txt");

        let mut cp = Checkpoint::new(None);
        cp.record_file(&new_file); // file does not exist yet

        // Agent creates file
        std::fs::write(&new_file, "created by agent").unwrap();
        assert!(new_file.exists());

        // Restore should remove it
        let res = restore_code(Some(&temp_dir), &cp);
        assert!(res.is_ok());
        assert!(!new_file.exists());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").args(args).current_dir(dir).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn whole_tree_checkpoint_brings_back_files_and_drops_new_ones() {
        let dir = std::env::temp_dir().join(format!("korupsi_cp_tree_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "root"]);
        std::fs::write(dir.join("tracked.txt"), "v1").unwrap();
        git(&dir, &["add", "tracked.txt"]);
        git(&dir, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "one"]);
        std::fs::write(dir.join("tracked.txt"), "v2 unsaved").unwrap();
        std::fs::write(dir.join("notes.txt"), "untracked before").unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored.log\n").unwrap();
        std::fs::write(dir.join("ignored.log"), "keep me").unwrap();

        let cp = create_checkpoint(Some(&dir));
        assert!(cp.full_tree, "a whole-tree checkpoint in a repo");
        let index_before = std::fs::read(dir.join(".git/index")).unwrap();
        let refs = Command::new("git").args(["for-each-ref", REF_PREFIX]).current_dir(&dir).output().unwrap();
        assert!(String::from_utf8_lossy(&refs.stdout).contains(cp.git_hash.as_deref().unwrap()), "pinned by a hidden ref");

        // The turn edits, deletes and creates files.
        std::fs::write(dir.join("tracked.txt"), "agent").unwrap();
        std::fs::remove_file(dir.join("notes.txt")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/new.rs"), "fn x() {}").unwrap();

        let msg = restore_code(Some(&dir), &cp).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("tracked.txt")).unwrap(), "v2 unsaved");
        assert_eq!(std::fs::read_to_string(dir.join("notes.txt")).unwrap(), "untracked before");
        assert!(!dir.join("src/new.rs").exists(), "{msg}");
        assert_eq!(std::fs::read_to_string(dir.join("ignored.log")).unwrap(), "keep me");
        assert_eq!(std::fs::read(dir.join(".git/index")).unwrap(), index_before, "index untouched");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persists_and_loads_session_checkpoints_across_restarts() {
        let data_dir = std::env::temp_dir().join(format!("korupsi_cp_store_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data_dir);
        let mut cp0 = Checkpoint::new(Some("deadbeef".into()));
        cp0.file_snapshots.insert("/tmp/a.rs".into(), Some("fn old() {}".into()));
        cp0.file_snapshots.insert("/tmp/created.rs".into(), None);
        cp0.full_tree = true;

        save_session(&data_dir, "/workspace/demo", "sess-42", &[(0, cp0.clone())]);
        let loaded = load_session(&data_dir, "/workspace/demo", "sess-42");
        assert_eq!(loaded, vec![(0, cp0)]);

        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
