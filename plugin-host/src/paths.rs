//! Where the host keeps logs and plugin data, by platform convention.
//!
//! - macOS: ~/Library/Logs/Korupsi, ~/Library/Application Support/Korupsi
//! - Linux: $XDG_STATE_HOME/korupsi (~/.local/state), $XDG_DATA_HOME/korupsi (~/.local/share)
//! - Windows: %LOCALAPPDATA%\Korupsi\Logs, %APPDATA%\Korupsi

use std::path::{Component, Path, PathBuf};

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Default folder for plugin logs (`--log-dir` overrides it).
pub fn log_root() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Logs/Korupsi/plugins")
    } else if cfg!(windows) {
        env_dir("LOCALAPPDATA").unwrap_or_else(|| home().join("AppData/Local")).join("Korupsi/Logs/plugins")
    } else {
        env_dir("XDG_STATE_HOME").unwrap_or_else(|| home().join(".local/state")).join("korupsi/plugins")
    }
}

/// The app's data folder; plugins get private folders inside it.
pub fn data_root() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/Korupsi")
    } else if cfg!(windows) {
        env_dir("APPDATA").unwrap_or_else(|| home().join("AppData/Roaming")).join("Korupsi")
    } else {
        env_dir("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local/share")).join("korupsi")
    }
}

/// The folder plugin temp folders go in: the system temp folder, even when
/// the host was started from inside a plugin (a Korupsi terminal), whose
/// `TMPDIR` is already that plugin's `…/korupsi-plugins/<name>`. Without
/// this every such start nested one level deeper.
pub fn plugin_temp_root() -> PathBuf {
    outside_plugin_temp(&std::env::temp_dir()).join(PLUGIN_TEMP)
}

const PLUGIN_TEMP: &str = "korupsi-plugins";

/// `path` up to (not including) its first `korupsi-plugins` component.
fn outside_plugin_temp(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == Component::Normal(PLUGIN_TEMP.as_ref()) {
            break;
        }
        out.push(part);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_temp_never_nests() {
        let system = Path::new("/var/folders/x/T");
        assert_eq!(outside_plugin_temp(system), system);
        let nested = system.join("korupsi-plugins/a-1/korupsi-plugins/a-1/korupsi-plugins/b");
        assert_eq!(outside_plugin_temp(&nested), system);
    }
}
