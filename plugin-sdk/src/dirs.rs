//! The folders Korupsi and its plugins share, in each OS's own place. The
//! macOS ones came first; Windows and Linux get theirs:
//!
//! | | macOS | Windows | Linux |
//! |---|---|---|---|
//! | data (plugins, their data) | ~/Library/Application Support/Korupsi | %APPDATA%\Korupsi | $XDG_DATA_HOME/korupsi |
//! | user settings.json | ~/Library/Application Support/Korupsi | %APPDATA%\Korupsi | $XDG_CONFIG_HOME/korupsi |
//! | caches | ~/Library/Caches | %LOCALAPPDATA% | $XDG_CACHE_HOME |
//!
//! The data folder is plugin-host's `paths::data_root`; the editor reads
//! plugins' chat logs from it, so both must name the same place.

use std::io;
use std::path::{Path, PathBuf};

use crate::home_dir;

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where apps keep per-user settings: ~/Library/Application Support,
/// %APPDATA%, $XDG_CONFIG_HOME (~/.config). Other editors' too: VS Code's
/// `Code/User/settings.json` sits in it on every OS.
pub fn config_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library/Application Support"))
    } else if cfg!(windows) {
        env_dir("APPDATA").or_else(|| home_dir().map(|h| h.join("AppData").join("Roaming")))
    } else {
        env_dir("XDG_CONFIG_HOME").or_else(|| home_dir().map(|h| h.join(".config")))
    }
}

/// Korupsi's data folder: the installed plugins and their data.
pub fn data_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library/Application Support/Korupsi"))
    } else if cfg!(windows) {
        env_dir("APPDATA").or_else(|| home_dir().map(|h| h.join("AppData").join("Roaming"))).map(|d| d.join("Korupsi"))
    } else {
        env_dir("XDG_DATA_HOME").or_else(|| home_dir().map(|h| h.join(".local/share"))).map(|d| d.join("korupsi"))
    }
}

/// The installed plugins: `KORUPSI_PLUGINS_DIR`, else `plugins` in
/// [`data_root`].
pub fn plugins_dir() -> Option<PathBuf> {
    env_dir("KORUPSI_PLUGINS_DIR").or_else(|| data_root().map(|d| d.join("plugins")))
}

/// The folder of every plugin's private data folder: the one holding this
/// plugin's own (`KORUPSI_PLUGIN_DATA`, from the host), else `plugin-data`
/// in [`data_root`].
pub fn plugin_data_root() -> Option<PathBuf> {
    env_dir("KORUPSI_PLUGIN_DATA")
        .and_then(|d| d.parent().map(Path::to_path_buf))
        .or_else(|| data_root().map(|d| d.join("plugin-data")))
}

/// Korupsi's user settings.json (Settings ▸ Open User settings.json, where
/// plugins keep the keys they own).
pub fn user_settings_file() -> Option<PathBuf> {
    let folder = if cfg!(any(target_os = "macos", windows)) { "Korupsi" } else { "korupsi" };
    config_root().map(|d| d.join(folder).join("settings.json"))
}

/// Where caches go: ~/Library/Caches, %LOCALAPPDATA%, $XDG_CACHE_HOME
/// (~/.cache).
pub fn cache_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home_dir().map(|h| h.join("Library/Caches"))
    } else if cfg!(windows) {
        env_dir("LOCALAPPDATA").or_else(|| home_dir().map(|h| h.join("AppData").join("Local")))
    } else {
        env_dir("XDG_CACHE_HOME").or_else(|| home_dir().map(|h| h.join(".cache")))
    }
}

/// [`std::fs::canonicalize`], except that on Windows the result keeps the
/// plain form (`C:\Users\…`) instead of `\\?\C:\Users\…` whenever both
/// name the same file. Explorer, file dialogs, git and Claude Code all use
/// the plain form, so paths from them compare equal to ours. The same as
/// `canonicalize` on macOS and Linux.
pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    dunce::canonicalize(path)
}

/// `path` without a `\\?\` prefix the plain form can say (Windows; `path`
/// itself elsewhere).
pub fn simplified(path: &Path) -> &Path {
    dunce::simplified(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_sit_in_their_roots() {
        let data = data_root().unwrap();
        assert!(plugins_dir().unwrap().starts_with(&data) || std::env::var_os("KORUPSI_PLUGINS_DIR").is_some());
        assert!(user_settings_file().unwrap().starts_with(config_root().unwrap()));
        if cfg!(target_os = "macos") {
            // The folders the macOS app has always used.
            let home = home_dir().unwrap();
            assert_eq!(data, home.join("Library/Application Support/Korupsi"));
            assert_eq!(user_settings_file().unwrap(), home.join("Library/Application Support/Korupsi/settings.json"));
            assert_eq!(cache_root().unwrap(), home.join("Library/Caches"));
        }
    }

    #[test]
    fn canonical_paths_have_no_verbatim_prefix() {
        let here = canonicalize(".").unwrap();
        assert!(here.is_absolute());
        assert!(!here.to_string_lossy().starts_with(r"\\?\"));
        assert_eq!(simplified(Path::new(r"\\?\C:\Users\me")), if cfg!(windows) { Path::new(r"C:\Users\me") } else { Path::new(r"\\?\C:\Users\me") });
    }
}
