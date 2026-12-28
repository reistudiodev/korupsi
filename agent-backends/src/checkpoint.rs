//! Snapshot and restore working directory state for rewind.
//!
//! Uses `git stash create` / `git rev-parse HEAD` combined with tracked backups of untracked files
//! before each agent turn, allowing the user to rewind code, conversation, or both.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    /// Git commit / stash hash at the moment checkpoint was taken, if git repo exists.
    pub git_hash: Option<String>,
    /// Snapshot of files before they were touched by agent tools in this turn.
    /// Key: absolute file path.
    /// Value: None if the file did not exist before this turn, or Some(content) if it existed.
    pub file_snapshots: HashMap<String, Option<Vec<u8>>>,
}

/// Captures the current workspace state.
pub fn create_checkpoint(workspace: Option<&Path>) -> Checkpoint {
    let mut git_hash = None;
    if let Some(ws) = workspace {
        if ws.join(".git").exists() {
            // Try `git stash create -u` which captures tracked and untracked changes without modifying the working tree or reflog
            let output = Command::new("git")
                .args(["stash", "create", "-u"])
                .current_dir(ws)
                .output()
                .or_else(|_| Command::new("git").args(["stash", "create"]).current_dir(ws).output());
            if let Ok(out) = output {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    git_hash = Some(s);
                }
            }

            // If working directory is clean or stash create returned empty, get current HEAD
            if git_hash.is_none() {
                let head_out = Command::new("git")
                    .args(["rev-parse", "HEAD"])
                    .current_dir(ws)
                    .output();
                if let Ok(out) = head_out {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !s.is_empty() {
                        git_hash = Some(s);
                    }
                }
            }
        }
    }

    Checkpoint {
        git_hash,
        file_snapshots: HashMap::new(),
    }
}

/// Records a file's pre-modification state before an agent tool modifies or creates it.
pub fn record_file(checkpoint: &mut Checkpoint, path: &Path) {
    let path_str = path.to_string_lossy().to_string();
    if checkpoint.file_snapshots.contains_key(&path_str) {
        return; // Already captured the original state at the start of this turn
    }

    if path.exists() {
        if let Ok(content) = std::fs::read(path) {
            checkpoint.file_snapshots.insert(path_str, Some(content));
        }
    } else {
        // File does not exist yet (will be created by tool)
        checkpoint.file_snapshots.insert(path_str, None);
    }
}

/// Restores the code state back to what this checkpoint recorded.
pub fn restore_code(workspace: Option<&Path>, checkpoint: &Checkpoint) -> Result<(), String> {
    // 1. If we have git hash and workspace is git repo, restore tracked files
    if let (Some(ws), Some(hash)) = (workspace, &checkpoint.git_hash) {
        if ws.join(".git").exists() {
            let output = Command::new("git")
                .args(["restore", "--source", hash, "--worktree", "--staged", "--", "."])
                .current_dir(ws)
                .output();
            if let Ok(out) = output {
                if !out.status.success() {
                    // Fallback to git checkout for older git versions
                    let _ = Command::new("git")
                        .args(["checkout", hash, "--", "."])
                        .current_dir(ws)
                        .output();
                }
            }
        }
    }

    // 2. Restore file snapshots (handles untracked files or file additions/deletions)
    for (path_str, snapshot) in &checkpoint.file_snapshots {
        let p = Path::new(path_str);
        match snapshot {
            Some(content) => {
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::write(p, content) {
                    return Err(format!("Failed to restore {}: {}", p.display(), e));
                }
            }
            None => {
                // Was created during this turn, remove it
                if p.exists() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_restores_file_snapshots() {
        let dir = std::env::temp_dir().join(format!("korupsi_agent_cp_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("a.txt");
        std::fs::write(&file_a, "version 1").unwrap();

        let mut cp = create_checkpoint(Some(&dir));
        record_file(&mut cp, &file_a);

        // Modify file_a
        std::fs::write(&file_a, "version 2").unwrap();
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "version 2");

        // Restore
        restore_code(Some(&dir), &cp).unwrap();
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "version 1");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removes_newly_created_files_on_restore() {
        let dir = std::env::temp_dir().join(format!("korupsi_agent_cp_test_new_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let new_file = dir.join("brand_new.txt");

        let mut cp = create_checkpoint(Some(&dir));
        record_file(&mut cp, &new_file);

        // Tool creates new_file
        std::fs::write(&new_file, "created by agent").unwrap();
        assert!(new_file.exists());

        // Restore
        restore_code(Some(&dir), &cp).unwrap();
        assert!(!new_file.exists(), "newly created file should be removed on rollback");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
