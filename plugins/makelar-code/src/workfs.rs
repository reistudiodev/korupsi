//! The workspace's files and git as the engine sees them: this Mac's disk,
//! or in Isolation Mode the container's — the engine runs there and its
//! paths (`/workspace/…`) point there. Diffs, Review All Changes and
//! checkpoints read and write through here, so in Isolation Mode they
//! never touch the folder on this Mac.

use std::io;
use std::path::Path;
use std::process::Command;

use korupsi_isolation::ContainerTarget;

/// The isolated container, with this plugin's workspace standing for its
/// `/workspace`; `None` outside Isolation Mode.
pub fn container() -> Option<ContainerTarget> {
    let workspace = std::env::var("KORUPSI_WORKSPACE").ok();
    crate::engine::runtime::isolation_target(workspace.as_deref())
}

/// A file's text; `None` when it isn't there (or isn't text).
pub fn read(path: &Path) -> Option<String> {
    match container() {
        Some(target) => target.read_text(&path.to_string_lossy()),
        None => std::fs::read_to_string(path).ok(),
    }
}

pub fn exists(path: &Path) -> bool {
    match container() {
        Some(target) => target.exists(&path.to_string_lossy()),
        None => path.exists(),
    }
}

pub fn write(path: &Path, text: &str) -> io::Result<()> {
    match container() {
        Some(target) => target.write_text(&path.to_string_lossy(), text),
        None => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, text)
        }
    }
}

pub fn remove(path: &Path) -> io::Result<()> {
    match container() {
        Some(target) => target.remove(&path.to_string_lossy()),
        None => std::fs::remove_file(path),
    }
}

/// `git <args>` in `dir`, or in the container's workspace in Isolation
/// Mode; its output when it succeeded.
pub fn git(dir: &Path, args: &[&str]) -> Option<String> {
    if let Some(target) = container() {
        return target.git(args);
    }
    let out = Command::new("git").args(args).current_dir(dir).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `path` as the last commit has it.
pub fn head_text(path: &Path) -> Option<String> {
    if let Some(target) = container() {
        let full = target.inside(&path.to_string_lossy())?;
        let rel = full.strip_prefix(&format!("{}/", target.workdir.trim_end_matches('/')))?.to_owned();
        return target.git(&["show", &format!("HEAD:{rel}")]);
    }
    let dir = path.parent()?;
    let out = Command::new("git").arg("-C").arg(dir).args(["show", &format!("HEAD:./{}", path.file_name()?.to_str()?)]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}
