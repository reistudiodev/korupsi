//! Finding and marking executables the same way on every platform. Unix
//! checks the permission bits; Windows has none, so a file is executable
//! by its extension (`PATHEXT`), and a bare command name is tried with each.

use std::io;
use std::path::{Path, PathBuf};

/// Whether `path` is a file the OS will run.
pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        let runnable = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| path_exts().iter().any(|p| p.eq_ignore_ascii_case(ext)));
        runnable && path.is_file()
    }
}

/// `cmd` in `dir`, if it's there and runnable (on Windows also `cmd.exe`,
/// `cmd.cmd`, …).
pub fn executable_in(dir: &Path, cmd: &str) -> Option<PathBuf> {
    let candidate = dir.join(cmd);
    if is_executable(&candidate) {
        return Some(candidate);
    }
    #[cfg(windows)]
    if Path::new(cmd).extension().is_none() {
        return path_exts().iter().map(|ext| dir.join(format!("{cmd}.{ext}"))).find(|p| is_executable(p));
    }
    None
}

/// `cmd` in the folders of `path_env` (a PATH-style list), else of `PATH`.
pub fn find_in_path(cmd: &str, path_env: Option<&str>) -> Option<PathBuf> {
    let path = match path_env {
        Some(p) => p.into(),
        None => std::env::var_os("PATH")?,
    };
    std::env::split_paths(&path).find_map(|dir| executable_in(&dir, cmd))
}

/// Makes a file runnable (mode 755). Nothing to do on Windows.
pub fn make_executable(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

#[cfg(windows)]
fn path_exts() -> Vec<String> {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .map(|e| e.trim_start_matches('.').to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_runnable_files() {
        let dir = std::env::temp_dir().join(format!("korupsi-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        assert!(!is_executable(&tool));
        assert_eq!(find_in_path("tool", dir.to_str()), None);
        make_executable(&tool).unwrap();
        assert!(is_executable(&tool));
        assert_eq!(find_in_path("tool", dir.to_str()), Some(tool));
        assert_eq!(find_in_path("missing", dir.to_str()), None);
    }
}
