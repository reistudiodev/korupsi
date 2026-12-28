//! Recently opened folders, newest first, kept in the app's own settings
//! folder (never the macOS app's): `~/Library/Application Support/Korupsi
//! Desktop`, `%APPDATA%\Korupsi Desktop`, or `$XDG_CONFIG_HOME/korupsi-desktop`.

use std::path::{Path, PathBuf};

const MAX: usize = 30;

pub struct Recent {
    file: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
}

impl Recent {
    pub fn load() -> Self {
        Self::at(settings_dir().map(|d| d.join("recent.json")))
    }

    fn at(file: Option<PathBuf>) -> Self {
        let folders = file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str::<Vec<String>>(&t).ok())
            .unwrap_or_default()
            .into_iter()
            // Saved by an older build as `\\?\C:\…` on Windows: the plain form.
            .map(|p| korupsi_plugin_sdk::dirs::simplified(Path::new(&p)).to_path_buf())
            .filter(|p| p.is_dir())
            .collect();
        Self { file, folders }
    }

    /// A list kept in memory only (tests).
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Self::at(None)
    }

    /// Puts `folder` first and saves the list.
    pub fn add(&mut self, folder: &Path) {
        self.folders.retain(|f| f != folder);
        self.folders.insert(0, folder.to_path_buf());
        self.folders.truncate(MAX);
        self.write();
    }

    /// File ▸ Open Recent ▸ Clear Recently Opened.
    pub fn clear(&mut self) {
        self.folders.clear();
        self.write();
    }

    fn write(&self) {
        let Some(file) = &self.file else { return };
        let list: Vec<String> = self.folders.iter().map(|f| f.to_string_lossy().into_owned()).collect();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, serde_json::to_string_pretty(&list).unwrap_or_default());
    }
}

pub fn settings_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("KORUPSI_DESKTOP_SETTINGS") {
        return Some(dir.into());
    }
    let home = || std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support/Korupsi Desktop"))
    } else if cfg!(windows) {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Korupsi Desktop"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|h| h.join(".config")))
            .map(|d| d.join("korupsi-desktop"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("korupsi-desktop-recent-{}", std::process::id()));
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let file = dir.join("settings/recent.json");
        let mut r = Recent::at(Some(file.clone()));
        r.add(&a);
        r.add(&b);
        r.add(&a);
        assert_eq!(r.folders, vec![a.clone(), b.clone()]);
        std::fs::remove_dir_all(&b).unwrap();
        assert_eq!(Recent::at(Some(file)).folders, vec![a], "gone folders drop out");
    }
}
