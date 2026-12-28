//! The explorer: a flattened tree of the workspace, one folder level read
//! at a time (and only for expanded folders). Like VS Code, dotfiles
//! (.env, .github…) and git-ignored files show; ignored ones are dimmed.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    /// Matched by a .gitignore (target/, .env…): shown dimmed.
    pub ignored: bool,
}

/// Never shown, as VS Code's default files.exclude.
const EXCLUDED: &[&str] = &[".git", ".DS_Store", ".hg", ".svn", "Thumbs.db"];

pub struct Tree {
    root: PathBuf,
    expanded: HashSet<PathBuf>,
}

impl Tree {
    pub fn new(root: PathBuf) -> Self {
        Self { root, expanded: HashSet::new() }
    }

    pub fn toggle(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
        }
    }

    /// Folds every folder (the explorer's Collapse All).
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
    }

    /// Unfolds `dir` and every folder above it, so a new file shows.
    pub fn reveal(&mut self, dir: &Path) {
        let mut at = Some(dir);
        while let Some(d) = at.filter(|d| d.starts_with(&self.root) && *d != self.root) {
            self.expanded.insert(d.to_path_buf());
            at = d.parent();
        }
    }

    /// Follows a rename: folders open below `from` stay open below `to`.
    pub fn renamed(&mut self, from: &Path, to: &Path) {
        let moved: Vec<PathBuf> = self.expanded.iter().filter(|p| p.starts_with(from)).cloned().collect();
        for p in moved {
            self.expanded.remove(&p);
            if let Ok(rest) = p.strip_prefix(from) {
                self.expanded.insert(to.join(rest));
            }
        }
    }

    pub fn entries(&self) -> Vec<Entry> {
        let mut out = Vec::new();
        self.walk(&self.root, 0, &mut out);
        out
    }

    fn walk(&self, dir: &Path, depth: usize, out: &mut Vec<Entry>) {
        let Ok(read) = std::fs::read_dir(dir) else { return };
        // What .gitignore keeps; everything else in the folder is ignored.
        let kept: HashSet<PathBuf> = ignore::WalkBuilder::new(dir)
            .max_depth(Some(1))
            .hidden(false)
            .require_git(false)
            .build()
            .flatten()
            .filter(|e| e.depth() == 1)
            .map(|e| e.into_path())
            .collect();
        let mut children: Vec<(String, PathBuf, bool)> = read
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if EXCLUDED.contains(&name.as_str()) {
                    return None;
                }
                // Follows symlinks, so a link to a folder opens as one.
                let is_dir = std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir());
                Some((name, e.path(), is_dir))
            })
            .collect();
        // Folders first, then by name, case-insensitively (as Finder/Explorer).
        children.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        for (name, path, is_dir) in children {
            let expanded = is_dir && self.expanded.contains(&path);
            let ignored = !kept.contains(&path);
            out.push(Entry { name, path: path.clone(), depth, is_dir, expanded, ignored });
            if expanded {
                self.walk(&path, depth + 1, out);
            }
        }
    }
}

/// Checks a name typed in the explorer. "a/b.rs" is allowed (VS Code
/// makes the folders on the way); leaving the folder is not.
fn checked_target(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim().trim_matches('/');
    if name.is_empty() {
        return Err("A name is needed".into());
    }
    if name.split(['/', '\\']).any(|part| part.is_empty() || part == "." || part == "..") {
        return Err(format!("\"{name}\" is not a valid name"));
    }
    let target = parent.join(name);
    if target.symlink_metadata().is_ok() {
        return Err(format!("\"{name}\" already exists"));
    }
    Ok(target)
}

/// Makes an empty file or a folder named `name` in `parent`.
pub fn create(parent: &Path, name: &str, is_dir: bool) -> Result<PathBuf, String> {
    let target = checked_target(parent, name)?;
    let made = if is_dir {
        std::fs::create_dir_all(&target)
    } else {
        target.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            std::fs::OpenOptions::new().write(true).create_new(true).open(&target).map(|_| ())
        })
    };
    made.map(|()| target).map_err(|e| e.to_string())
}

/// Renames `path` in place (same folder) to `name`.
pub fn rename(path: &Path, name: &str) -> Result<PathBuf, String> {
    let parent = path.parent().ok_or("Can't rename the root")?;
    if path.file_name().and_then(|n| n.to_str()) == Some(name.trim()) {
        return Ok(path.to_path_buf());
    }
    let target = checked_target(parent, name)?;
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::rename(path, &target).map(|()| target).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_renames_and_refuses_bad_names() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = create(&dir, "src/main.rs", false).unwrap();
        assert!(file.is_file());
        assert!(create(&dir, "src", true).unwrap_err().contains("already exists"));
        assert!(create(&dir, "../out", false).is_err());
        assert!(create(&dir, "  ", true).is_err());
        let moved = rename(&file, "lib.rs").unwrap();
        assert_eq!(moved, dir.join("src/lib.rs"));
        assert!(!file.exists() && moved.is_file());

        let mut tree = Tree::new(dir.clone());
        tree.reveal(&dir.join("src"));
        assert!(tree.entries().iter().any(|e| e.name == "lib.rs"));
        tree.renamed(&dir.join("src"), &dir.join("code"));
        std::fs::rename(dir.join("src"), dir.join("code")).unwrap();
        assert!(tree.entries().iter().any(|e| e.name == "lib.rs"));
        tree.collapse_all();
        assert_eq!(tree.entries().len(), 1);

        // Dotfiles show; git-ignored ones are dimmed; .git never shows.
        std::fs::write(dir.join(".gitignore"), ".env\n").unwrap();
        std::fs::write(dir.join(".env"), "A=1").unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let entries = tree.entries();
        assert!(entries.iter().any(|e| e.name == ".env" && e.ignored));
        assert!(entries.iter().any(|e| e.name == ".gitignore" && !e.ignored));
        assert!(entries.iter().all(|e| e.name != ".git"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
