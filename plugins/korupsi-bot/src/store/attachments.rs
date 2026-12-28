//! Files a bot hands over in chat (`attach_file`): a copy kept under the bot's
//! folder (`files/<entry id>/<name>`), so what was handed over stays as it
//! was when the bot goes on editing (or deletes) the original. Only files in
//! the bot's own folders can be handed over.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Store;

/// The largest file a bot can hand over.
pub const MAX_BYTES: u64 = 100 * 1024 * 1024;

/// A file handed over in a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMark {
    pub name: String,
    pub bytes: u64,
    /// Where the kept copy is.
    pub path: String,
}

fn files_dir(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("files")
}

/// The kept copy of the file handed over in entry `entry_id`.
pub fn kept_path(store: &Store, bot_id: &str, entry_id: &str) -> Option<PathBuf> {
    if entry_id.is_empty() || !entry_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    fs::read_dir(files_dir(store, bot_id).join(entry_id)).ok()?.flatten().map(|e| e.path()).find(|p| p.is_file())
}

/// `path` (relative to `cwd` when not absolute) copied for entry `entry_id`,
/// when it's a file inside one of `roots` and not too big.
pub fn keep(store: &Store, bot_id: &str, entry_id: &str, path: &str, cwd: &Path, roots: &[PathBuf]) -> Result<FileMark, String> {
    let given = Path::new(path.trim());
    let full = if given.is_absolute() { given.to_path_buf() } else { cwd.join(given) };
    // Resolved, so `..` and links can't reach out of the bot's folders.
    let real = fs::canonicalize(&full).map_err(|_| format!("No file at `{}`.", full.display()))?;
    let inside = roots.iter().filter_map(|r| fs::canonicalize(r).ok()).any(|r| real.starts_with(&r));
    if !inside {
        return Err("Only files in your working folder or your own folder can be handed over.".into());
    }
    let meta = fs::metadata(&real).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("`{}` is a folder; hand over a file (zip a folder first).", real.display()));
    }
    if meta.len() > MAX_BYTES {
        return Err(format!("`{}` is {} MB; the limit is {} MB.", real.display(), meta.len() / (1024 * 1024), MAX_BYTES / (1024 * 1024)));
    }
    let name = real.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("That path has no file name.")?;
    let dir = files_dir(store, bot_id).join(entry_id);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let copy = dir.join(&name);
    fs::copy(&real, &copy).map_err(|e| format!("Couldn't keep a copy: {e}"))?;
    Ok(FileMark { name, bytes: meta.len(), path: copy.to_string_lossy().into_owned() })
}

/// "12 KB", "3.4 MB".
pub fn size_label(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} bytes"),
        b if b < 1024 * 1024 => format!("{} KB", b.div_ceil(1024)),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;

    #[test]
    fn a_file_in_the_bots_folders_is_kept_and_others_are_refused() {
        let dir = std::env::temp_dir().join(format!("kbot-attach-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.join("data"));
        let work = dir.join("work");
        let outside = dir.join("outside");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(work.join("report.csv"), "a,b\n1,2\n").unwrap();
        fs::write(outside.join("secret.txt"), "no").unwrap();
        let roots = vec![work.clone()];

        let mark = keep(&store, "b", "e1", "report.csv", &work, &roots).unwrap();
        assert_eq!((mark.name.as_str(), mark.bytes), ("report.csv", 8));
        assert_eq!(fs::read_to_string(&mark.path).unwrap(), "a,b\n1,2\n");
        // The copy stays as it was when the original changes.
        fs::write(work.join("report.csv"), "changed").unwrap();
        assert_eq!(fs::read_to_string(kept_path(&store, "b", "e1").unwrap()).unwrap(), "a,b\n1,2\n");

        assert!(keep(&store, "b", "e2", &outside.join("secret.txt").to_string_lossy(), &work, &roots).is_err());
        assert!(keep(&store, "b", "e3", "../outside/secret.txt", &work, &roots).is_err());
        assert!(keep(&store, "b", "e4", ".", &work, &roots).unwrap_err().contains("folder"));
        assert!(keep(&store, "b", "e5", "missing.txt", &work, &roots).is_err());
        assert!(kept_path(&store, "b", "../e1").is_none());
        assert_eq!(size_label(8), "8 bytes");
        assert_eq!(size_label(2048), "2 KB");
        let _ = fs::remove_dir_all(dir);
    }
}
