//! Watches the workspace folder for changes made outside the app (an agent
//! editing files, a `git checkout`, a build), as the macOS app's
//! `WorkspaceWatcher`: the OS's own events (FSEvents, inotify,
//! ReadDirectoryChangesW), build and dependency folders left out, and a
//! burst of events (a checkout of a thousand files) taken as one change
//! once it has been quiet for a moment.
//!
//! FSEvents and ReadDirectoryChangesW watch a whole tree at once. Linux's
//! inotify watches one folder at a time, from a per-user budget
//! (`fs.inotify.max_user_watches`): there the folders macOS's events are
//! filtered for (node_modules, target, git's objects…) aren't watched at
//! all, new folders are added as they appear, and running out of budget
//! leaves the rest watched (`limited`).

use korupsi_sync::LockExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, RecursiveMode, Watcher as _};

/// Folders whose churn never changes what the app shows (the macOS list).
const NOISE: &[&str] = &["node_modules", "target", "DerivedData", ".build", ".Trash"];

/// How long the folder must stay quiet before a change is reported.
const QUIET: Duration = Duration::from_millis(300);

/// What changed since the last report.
#[derive(Default, Debug, PartialEq)]
pub struct Changes {
    /// Files or folders of the workspace (the explorer, open tabs, git status).
    pub files: bool,
    /// Git's own state (a commit, a branch switch, staging from a terminal).
    pub git: bool,
}

#[derive(Default)]
struct Pending {
    changes: Changes,
    last: Option<Instant>,
    /// Folders made since (Linux: watched on the next `take`).
    new_dirs: Vec<PathBuf>,
}

pub struct Watcher {
    pub root: PathBuf,
    pending: Arc<Mutex<Pending>>,
    inner: notify::RecommendedWatcher,
    /// Linux: some folders aren't watched, inotify's budget ran out.
    pub limited: bool,
}

impl Watcher {
    pub fn start(root: &Path) -> notify::Result<Self> {
        let pending = Arc::new(Mutex::new(Pending::default()));
        let (sink, base) = (pending.clone(), root.to_path_buf());
        let mut inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let mut p = sink.locked();
            for path in &event.paths {
                match classify(&base, path) {
                    Some(Kind::Files) => p.changes.files = true,
                    Some(Kind::Git) => p.changes.git = true,
                    None => continue,
                }
                if PER_FOLDER && matches!(event.kind, EventKind::Create(_)) && path.is_dir() {
                    p.new_dirs.push(path.clone());
                }
                p.last = Some(Instant::now());
            }
        })?;
        let limited = if PER_FOLDER {
            // The root itself must be watched; then what's below, as far as
            // the budget goes.
            inner.watch(root, RecursiveMode::NonRecursive)?;
            let mut limited = add_tree(&mut inner, root);
            // Git's state: .git itself (HEAD, index) and every ref.
            let git = root.join(".git");
            if !limited && git.is_dir() {
                limited = watch_one(&mut inner, &git) || add_tree(&mut inner, &git.join("refs"));
            }
            limited
        } else {
            inner.watch(root, RecursiveMode::Recursive)?;
            false
        };
        Ok(Self { root: root.to_path_buf(), pending, inner, limited })
    }

    /// What changed, once the folder has been quiet for a moment; None
    /// while nothing did or events are still coming in.
    pub fn take(&mut self) -> Option<Changes> {
        let new_dirs = std::mem::take(&mut self.pending.locked().new_dirs);
        for dir in new_dirs {
            if !self.limited {
                self.limited = add_tree(&mut self.inner, &dir);
            }
        }
        let mut p = self.pending.locked();
        if p.last.is_none_or(|at| at.elapsed() < QUIET) {
            return None;
        }
        p.last = None;
        Some(std::mem::take(&mut p.changes))
    }
}

enum Kind {
    Files,
    Git,
}

/// Whether folders are watched one by one (Linux's inotify).
const PER_FOLDER: bool = cfg!(target_os = "linux");

/// Watches `top` and the folders below it, one at a time, leaving out the
/// ones whose changes `classify` drops anyway (inside `.git`, only what
/// `start` asks for: it is never walked from the root). true when the
/// budget ran out.
fn add_tree(inner: &mut notify::RecommendedWatcher, top: &Path) -> bool {
    let in_git = top.components().any(|c| c.as_os_str() == ".git");
    let walk = ignore::WalkBuilder::new(top)
        .standard_filters(false)
        .filter_entry(move |e| {
            let name = e.file_name().to_string_lossy();
            in_git || !(NOISE.contains(&name.as_ref()) || name == ".git")
        })
        .build();
    for entry in walk.flatten() {
        if entry.file_type().is_some_and(|t| t.is_dir()) && watch_one(inner, entry.path()) {
            return true;
        }
    }
    false
}

/// Watches one folder (not what's below it); true when inotify's budget
/// ran out.
fn watch_one(inner: &mut notify::RecommendedWatcher, dir: &Path) -> bool {
    matches!(inner.watch(dir, RecursiveMode::NonRecursive), Err(e) if matches!(e.kind, notify::ErrorKind::MaxFilesWatch))
}

/// Which kind of change a path is, or None for noise.
fn classify(root: &Path, path: &Path) -> Option<Kind> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let names: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    if names.first() == Some(&".git") {
        // Objects and logs change with every git command; the index, HEAD
        // and refs are what the status and the branch come from.
        return match names.get(1) {
            Some(&"objects") | Some(&"logs") => None,
            _ if names.last().is_some_and(|n| n.ends_with(".lock")) => None,
            _ => Some(Kind::Git),
        };
    }
    if names.iter().any(|n| NOISE.contains(n) || *n == ".git") || names.last().is_some_and(|n| *n == ".DS_Store") {
        return None;
    }
    Some(Kind::Files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(rel: &str) -> Option<bool> {
        classify(Path::new("/w"), &Path::new("/w").join(rel)).map(|k| matches!(k, Kind::Git))
    }

    #[test]
    fn sorts_paths_into_files_git_and_noise() {
        assert_eq!(kind("src/main.rs"), Some(false));
        assert_eq!(kind(".git/index"), Some(true));
        assert_eq!(kind(".git/refs/heads/main"), Some(true));
        assert_eq!(kind(".git/objects/ab/cdef"), None);
        assert_eq!(kind(".git/index.lock"), None);
        assert_eq!(kind("target/debug/app"), None);
        assert_eq!(kind("web/node_modules/x/index.js"), None);
        assert_eq!(kind("sub/.git/HEAD"), None);
        assert_eq!(kind(".DS_Store"), None);
    }

    #[test]
    fn reports_a_change_once_it_is_quiet() {
        let dir = std::env::temp_dir().join(format!("korupsi-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap();
        let mut w = Watcher::start(&dir).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let mut got = None;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(c) = w.take() {
                got = Some(c);
                break;
            }
        }
        assert_eq!(got, Some(Changes { files: true, git: false }));
        assert_eq!(w.take(), None);
        // A folder made later is watched too (one by one on Linux).
        std::fs::create_dir_all(dir.join("new")).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let _ = w.take();
        std::fs::write(dir.join("new").join("b.txt"), "y").unwrap();
        let mut got = None;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(c) = w.take() {
                got = Some(c);
                break;
            }
        }
        assert_eq!(got, Some(Changes { files: true, git: false }));
        assert!(!w.limited);
        std::fs::remove_dir_all(&dir).ok();
    }
}
