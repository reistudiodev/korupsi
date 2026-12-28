//! Resolving a merge conflict, as the macOS app's `GitConflictView`: the
//! file's text with each conflict shown as its two sides (and the base,
//! in diff3 style), Accept Current / Incoming / Both per conflict or for
//! all of them, and Mark as Resolved (`git add`) once none is left. Each
//! choice writes the file straight away; editing by hand is Open File.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use korupsi_git::conflict::{ConflictFile, Resolution, Segment};
use korupsi_git::Git;

use crate::ConflictRow;

pub struct ConflictView {
    pub root: PathBuf,
    /// Repository-relative.
    pub path: String,
    pub file: ConflictFile,
}

crate::window::window_local! {
    static VIEW: RefCell<Option<ConflictView>> = const { RefCell::new(None) };
}

pub fn open(root: &Path, path: &str) -> Result<(), String> {
    let file = read(root, path)?;
    VIEW.with(|v| *v.borrow_mut() = Some(ConflictView { root: root.to_path_buf(), path: path.into(), file }));
    Ok(())
}

fn read(root: &Path, path: &str) -> Result<ConflictFile, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| format!("Can't read {path}: {e}"))?;
    Ok(ConflictFile::parse(&text))
}

/// Reads the file again (edited by hand, or changed on disk).
pub fn reload() -> Result<(), String> {
    let Some((root, path)) = with(|v| (v.root.clone(), v.path.clone())) else { return Ok(()) };
    let file = read(&root, &path)?;
    VIEW.with(|v| {
        if let Some(v) = v.borrow_mut().as_mut() {
            v.file = file;
        }
    });
    Ok(())
}

pub fn close() {
    VIEW.with(|v| *v.borrow_mut() = None);
}

pub fn with<T>(f: impl FnOnce(&ConflictView) -> T) -> Option<T> {
    VIEW.with(|v| v.borrow().as_ref().map(f))
}

pub fn count() -> usize {
    with(|v| v.file.hunks().count()).unwrap_or(0)
}

/// "current", "incoming" or "both".
fn resolution(name: &str) -> Option<Resolution> {
    Some(match name {
        "current" => Resolution::Current,
        "incoming" => Resolution::Incoming,
        "both" => Resolution::Both,
        _ => return None,
    })
}

/// Resolves conflict `index` (or all of them, `None`) and writes the file.
pub fn resolve(index: Option<usize>, with_side: &str) -> Result<String, String> {
    let r = resolution(with_side).ok_or("unknown side")?;
    let (file, text) = with(|v| {
        let text = match index {
            Some(i) => v.file.resolving(i, r),
            None => v.file.resolving_all(r),
        };
        (v.root.join(&v.path), text)
    })
    .ok_or("No conflict is open")?;
    editor_core::diff::write_atomic(&file, text.as_bytes()).map_err(|e| e.to_string())?;
    reload()?;
    let left = count();
    Ok(match left {
        0 => "No conflicts left: Mark as Resolved to stage the file".into(),
        1 => "1 conflict left".into(),
        n => format!("{n} conflicts left"),
    })
}

/// Stages the file (the merge can go on). Refused while conflicts are left.
pub fn mark_resolved() -> Result<String, String> {
    if count() > 0 {
        return Err("Resolve every conflict first".into());
    }
    let (root, path) = with(|v| (v.root.clone(), v.path.clone())).ok_or("No conflict is open")?;
    Git::new(&root).stage(&[&path]).map_err(|e| e.to_string())?;
    Ok(format!("Marked {path} as resolved"))
}

/// The rows: the text around the conflicts (long runs cut to their ends),
/// and per conflict a header, its sides and their labels.
/// Kinds: 0 header, 1 text, 2 current, 3 base, 4 incoming, 5 a side's label, 6 "⋯ n lines".
pub fn rows() -> Vec<ConflictRow> {
    const AROUND: usize = 4;
    with(|v| {
        let mut out = Vec::new();
        let row = |kind: i32, text: &str, hunk: i32| ConflictRow { kind, text: text.replace('\t', "    ").into(), hunk };
        let mut index = 0;
        let last = v.file.segments.len().saturating_sub(1);
        for (s, segment) in v.file.segments.iter().enumerate() {
            match segment {
                Segment::Common(lines) => {
                    // Only the lines next to a conflict: the rest is "⋯".
                    let head = if s == 0 { 0 } else { AROUND };
                    let tail = if s == last { 0 } else { AROUND };
                    if lines.len() <= head + tail + 1 {
                        out.extend(lines.iter().map(|l| row(1, l, -1)));
                    } else {
                        out.extend(lines[..head].iter().map(|l| row(1, l, -1)));
                        out.push(row(6, &format!("⋯ {} lines", lines.len() - head - tail), -1));
                        out.extend(lines[lines.len() - tail..].iter().map(|l| row(1, l, -1)));
                    }
                }
                Segment::Conflict(h) => {
                    let i = index as i32;
                    out.push(row(0, &format!("Conflict {} · lines {}–{}", index + 1, h.start_line, h.end_line), i));
                    let label = |name: &str, fallback: &str| if name.is_empty() { fallback.to_owned() } else { format!("{fallback} ({name})") };
                    out.push(row(5, &label(&h.current_label, "Current"), i));
                    out.extend(h.current.iter().map(|l| row(2, l, i)));
                    if let Some(base) = &h.base {
                        out.push(row(5, "Base", i));
                        out.extend(base.iter().map(|l| row(3, l, i)));
                    }
                    out.push(row(5, &label(&h.incoming_label, "Incoming"), i));
                    out.extend(h.incoming.iter().map(|l| row(4, l, i)));
                    index += 1;
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_tests::{git_out, repo};

    /// A repository mid-merge with a conflict in `f.txt`.
    fn conflicted() -> PathBuf {
        let dir = repo("conflict", &[("f.txt", "top\nmiddle\nbottom\n")]);
        let git = |args: &[&str]| {
            std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
        };
        git(&["switch", "-q", "-c", "other"]);
        std::fs::write(dir.join("f.txt"), "top\ntheirs\nbottom\n").unwrap();
        git(&["commit", "-qam", "theirs"]);
        git(&["switch", "-q", "main"]);
        std::fs::write(dir.join("f.txt"), "top\nours\nbottom\n").unwrap();
        git(&["commit", "-qam", "ours"]);
        git(&["merge", "other"]);
        dir
    }

    #[test]
    fn resolves_a_conflict_and_marks_it() {
        let dir = conflicted();
        assert!(std::fs::read_to_string(dir.join("f.txt")).unwrap().contains("<<<<<<<"));
        open(&dir, "f.txt").unwrap();
        assert_eq!(count(), 1);
        let kinds: Vec<i32> = rows().iter().map(|r| r.kind).collect();
        assert_eq!(kinds, [1, 0, 5, 2, 5, 4, 1]);
        assert!(mark_resolved().is_err());

        assert!(resolve(Some(0), "both").unwrap().contains("No conflicts left"));
        assert_eq!(std::fs::read_to_string(dir.join("f.txt")).unwrap(), "top\nours\ntheirs\nbottom\n");
        mark_resolved().unwrap();
        assert!(!git_out(&dir, &["status", "--porcelain"]).starts_with("UU"));
        close();
        assert_eq!(count(), 0);
    }
}
