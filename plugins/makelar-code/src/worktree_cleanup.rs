//! Worktree cleanup: which of a workspace's worktrees are
//! done with (their work merged into the base, their PR merged, or idle
//! for days) and safe to delete, and which must stay because they hold
//! work: uncommitted files, commits pushed nowhere, or an open tab.
//!
//! The report lists both; "Delete now" removes the safe ones, and with
//! automatic cleanup on, the panel does so by itself (`sweep`) every few
//! hours. Runs git (and `gh`): on a worker.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

use crate::worktree;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Delete safe worktrees without asking.
    pub auto: bool,
    /// Idle this many days counts as done (0: never).
    pub idle_days: u64,
    /// A merged PR counts as done.
    pub pr_merged: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules { auto: false, idle_days: 14, pr_merged: true }
    }
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("worktree-cleanup.json")
}

pub fn load(data_dir: &Path) -> Rules {
    let v: Value = std::fs::read_to_string(file(data_dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let d = Rules::default();
    Rules {
        auto: v["auto"].as_bool().unwrap_or(d.auto),
        idle_days: v["idleDays"].as_u64().unwrap_or(d.idle_days),
        pr_merged: v["prMerged"].as_bool().unwrap_or(d.pr_merged),
    }
}

pub fn save(data_dir: &Path, r: &Rules) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(file(data_dir), json!({ "auto": r.auto, "idleDays": r.idle_days, "prMerged": r.pr_merged }).to_string());
}

/// What is known about one worktree, gathered by [`facts`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Facts {
    pub dir: String,
    pub name: String,
    pub branch: Option<String>,
    /// Files changed but not committed.
    pub uncommitted: usize,
    /// Commits on no remote branch.
    pub unpushed: usize,
    /// Its work is all in its base (`worktree::Status::merged`).
    pub merged: bool,
    pub pr_merged: bool,
    /// Days since its last commit or change.
    pub idle_days: u64,
    /// A tab works in it.
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Candidate {
    pub facts: Facts,
    /// Why it counts as done; None: still in use.
    pub reason: Option<String>,
    /// Why it must stay although done.
    pub keep: Option<String>,
}

impl Candidate {
    pub fn deletable(&self) -> bool {
        self.reason.is_some() && self.keep.is_none()
    }
}

/// Decides one worktree (pure: see [`facts`] for gathering).
pub fn judge(f: Facts, rules: &Rules) -> Candidate {
    let reason = if f.pr_merged && rules.pr_merged {
        Some("PR merged".to_string())
    } else if f.merged {
        Some("merged into its base".to_string())
    } else if rules.idle_days > 0 && f.idle_days >= rules.idle_days {
        Some(format!("idle {} days", f.idle_days))
    } else {
        None
    };
    let keep = if f.open {
        Some("open in a tab".to_string())
    } else if f.uncommitted > 0 {
        Some(format!("{} uncommitted file{}", f.uncommitted, if f.uncommitted == 1 { "" } else { "s" }))
    } else if f.unpushed > 0 && !f.merged && !f.pr_merged {
        Some(format!("{} commit{} pushed nowhere", f.unpushed, if f.unpushed == 1 { "" } else { "s" }))
    } else {
        None
    };
    Candidate { facts: f, reason, keep }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(dir).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether `dir`'s PR is merged, asking `gh` at most every ten minutes
/// per folder (the sidebar asks on every refresh).
pub fn pr_merged_cached(dir: &Path) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static SEEN: OnceLock<Mutex<HashMap<std::path::PathBuf, (Instant, bool)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if let Some(&(at, merged)) = seen.lock().unwrap().get(dir) {
        // Merged stays merged.
        if merged || at.elapsed() < Duration::from_secs(600) {
            return merged;
        }
    }
    let merged = pr_merged(dir);
    seen.lock().unwrap().insert(dir.to_path_buf(), (Instant::now(), merged));
    merged
}

fn pr_merged(dir: &Path) -> bool {
    Command::new("gh")
        .args(["pr", "view", "--json", "state", "-q", ".state"])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "MERGED")
}

/// Facts about worktree `dir` of `workspace`; `base`: what it's measured
/// against; `check_pr`: ask `gh` whether its PR is merged.
pub fn facts(workspace: &Path, dir: &Path, base: Option<&str>, fallback: Option<&str>, open: bool, check_pr: bool, now: u64) -> Facts {
    let st = worktree::status(workspace, dir, base, fallback);
    // Commits reachable from HEAD but from no remote branch.
    let unpushed = git(dir, &["rev-list", "--count", "HEAD", "--not", "--remotes"]).and_then(|n| n.parse().ok()).unwrap_or(0);
    let last_commit: u64 = git(dir, &["log", "-1", "--format=%ct"]).and_then(|t| t.parse().ok()).unwrap_or(0);
    let touched = std::fs::metadata(dir).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let last = last_commit.max(touched);
    Facts {
        dir: st.dir.clone(),
        name: st.name.clone(),
        branch: st.branch.clone(),
        uncommitted: st.changes,
        unpushed,
        merged: st.merged,
        pr_merged: check_pr && st.branch.is_some() && pr_merged(dir),
        idle_days: if last == 0 { 0 } else { now.saturating_sub(last) / 86_400 },
        open,
    }
}

/// The report for `workspace`: every worktree, done ones first.
pub fn assess(workspace: &Path, config: &worktree::Config, rules: &Rules, bases: &std::collections::BTreeMap<String, String>, fallback: Option<&str>, open_dirs: &[String], now: u64) -> Vec<Candidate> {
    let mut list: Vec<Candidate> = worktree::list(workspace, config)
        .into_iter()
        .filter(|d| d.join(".git").exists())
        .map(|dir| {
            let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let open = open_dirs.iter().any(|o| Path::new(o) == dir);
            judge(facts(workspace, &dir, bases.get(&name).map(String::as_str), fallback, open, rules.pr_merged, now), rules)
        })
        .collect();
    list.sort_by_key(|c| (!c.deletable(), c.reason.is_none(), c.facts.name.clone()));
    list
}

/// Removes the deletable worktrees of `report`; one line per removal.
pub fn delete(workspace: &Path, report: &[Candidate]) -> Vec<Result<String, String>> {
    report.iter().filter(|c| c.deletable()).map(|c| worktree::remove(workspace, Path::new(&c.facts.dir))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f() -> Facts {
        Facts { dir: "/w/a".into(), name: "a".into(), branch: Some("worktree-a".into()), ..Facts::default() }
    }

    #[test]
    fn done_worktrees_go_unless_they_hold_work() {
        let r = Rules::default();
        assert!(judge(Facts { merged: true, ..f() }, &r).deletable());
        assert_eq!(judge(Facts { pr_merged: true, unpushed: 3, ..f() }, &r).reason.as_deref(), Some("PR merged"));
        assert!(judge(Facts { pr_merged: true, unpushed: 3, ..f() }, &r).deletable());
        let idle = judge(Facts { idle_days: 30, unpushed: 2, ..f() }, &r);
        assert_eq!((idle.reason.as_deref(), idle.keep.as_deref()), (Some("idle 30 days"), Some("2 commits pushed nowhere")));
        assert_eq!(judge(Facts { merged: true, uncommitted: 1, ..f() }, &r).keep.as_deref(), Some("1 uncommitted file"));
        assert_eq!(judge(Facts { merged: true, open: true, ..f() }, &r).keep.as_deref(), Some("open in a tab"));
        assert!(judge(Facts { idle_days: 3, ..f() }, &r).reason.is_none());
        assert!(judge(Facts { idle_days: 300, ..f() }, &Rules { idle_days: 0, ..r.clone() }).reason.is_none());
        assert!(judge(Facts { pr_merged: true, ..f() }, &Rules { pr_merged: false, ..r }).reason.is_none());
    }

    #[test]
    fn rules_round_trip() {
        let dir = std::env::temp_dir().join(format!("makelar-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(load(&dir), Rules::default());
        let r = Rules { auto: true, idle_days: 7, pr_merged: false };
        save(&dir, &r);
        assert_eq!(load(&dir), r);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
