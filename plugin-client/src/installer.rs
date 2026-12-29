//! Installing plugins from a folder or a `.korupsiplugin` package (a zip),
//! as `Plugins/PluginInstaller.swift`: unpack, find the `plugin.json`,
//! validate it (`editor_core::plugin_manifest`), check its program can run
//! and that nothing links outside it, then move it into the plugins folder.
//! A replaced or removed plugin goes to the Trash / Recycle Bin.

use std::path::{Path, PathBuf};

use crate::InstalledPlugin;

pub const FILE_EXTENSION: &str = "korupsiplugin";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    UnpackFailed,
    NoManifest,
    Invalid(Vec<String>),
    MissingExecutable(String),
    SymbolicLink(String),
    Io(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::UnpackFailed => f.write_str("The file isn't a plugin package, or it's damaged."),
            Failure::NoManifest => f.write_str("It doesn't contain a plugin.json."),
            Failure::Invalid(p) => write!(f, "Its plugin.json has problems: {}.", p.join("; ")),
            Failure::MissingExecutable(e) => write!(f, "Its program \"{e}\" is missing or can't be run."),
            Failure::SymbolicLink(p) => write!(f, "It contains a link to a file outside the plugin (\"{p}\")."),
            Failure::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for Failure {}

/// A plugin ready to install.
pub struct Package {
    pub plugin: InstalledPlugin,
    pub folder: PathBuf,
    /// The temporary folder a package was unpacked into (removed after).
    scratch: Option<PathBuf>,
}

impl Drop for Package {
    fn drop(&mut self) {
        if let Some(dir) = &self.scratch {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Checks a plugin folder or package; unpacks a package to a temp folder.
pub fn prepare(source: &Path) -> Result<Package, Failure> {
    let mut scratch = None;
    let root = if source.is_dir() {
        source.to_path_buf()
    } else {
        let dir = std::env::temp_dir().join(format!("korupsi-plugin-{}-{}", std::process::id(), unique()));
        std::fs::create_dir_all(&dir).map_err(|e| Failure::Io(e.to_string()))?;
        scratch = Some(dir.clone());
        if unzip(source, &dir).is_err() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(Failure::UnpackFailed);
        }
        dir
    };
    let fail = |e: Failure| {
        if let Some(dir) = &scratch {
            let _ = std::fs::remove_dir_all(dir);
        }
        Err(e)
    };
    let Some(folder) = manifest_folder(&root) else { return fail(Failure::NoManifest) };
    let json = match std::fs::read_to_string(folder.join("plugin.json")) {
        Ok(j) => j,
        Err(e) => return fail(Failure::Io(e.to_string())),
    };
    let validation = editor_core::plugin_manifest::validate(&json);
    if !validation.ok {
        return fail(Failure::Invalid(validation.errors));
    }
    let plugin = match InstalledPlugin::read(&folder) {
        Ok(p) => p,
        Err(e) => return fail(Failure::Invalid(vec![e])),
    };
    if plugin.runs_code() && !runnable(&plugin.entry) {
        let entry = plugin.entry.strip_prefix(&folder).unwrap_or(&plugin.entry).display().to_string();
        return fail(Failure::MissingExecutable(entry));
    }
    if let Some(link) = first_symlink(&folder, &folder) {
        return fail(Failure::SymbolicLink(link));
    }
    Ok(Package { plugin, folder, scratch })
}

/// Installs into `plugins_dir/<name>`. Whatever was there, and `existing`
/// (the installed copy, if it lives elsewhere), goes to the Trash first.
pub fn install(package: Package, plugins_dir: &Path, existing: Option<&InstalledPlugin>) -> Result<PathBuf, Failure> {
    let io = |e: std::io::Error| Failure::Io(e.to_string());
    std::fs::create_dir_all(plugins_dir).map_err(io)?;
    let destination = plugins_dir.join(&package.plugin.name);
    let source = package.folder.canonicalize().map_err(io)?;
    if destination.canonicalize().ok().as_deref() == Some(source.as_path()) {
        return Ok(destination);
    }
    if let Some(existing) = existing {
        if existing.folder.canonicalize().ok().as_deref() != Some(source.as_path()) && existing.folder.exists() {
            discard(&existing.folder)?;
        }
    }
    if destination.exists() {
        discard(&destination)?;
    }
    // Unpacked into a temp folder: move it (rename, or copy across volumes).
    if package.scratch.is_none() || std::fs::rename(&package.folder, &destination).is_err() {
        copy_dir(&package.folder, &destination).map_err(io)?;
    }
    Ok(destination)
}

/// Removes a plugin. On Windows `host` (the plugin-host binary, see
/// [`crate::locate_host`]) first takes back the folder permissions its
/// sandbox was given and deletes its AppContainer; the plugin's folder is
/// removed even if that fails, and the failure is reported.
pub fn uninstall(plugin: &InstalledPlugin, host: Option<&Path>) -> Result<(), Failure> {
    let forgotten = if cfg!(windows) { host.map(|h| forget_sandbox(h, &plugin.name)) } else { None };
    discard(&plugin.folder)?;
    match forgotten {
        Some(Err(e)) => Err(Failure::Io(format!("The plugin was removed, but its sandbox permissions weren't: {e}"))),
        _ => Ok(()),
    }
}

/// `plugin-host --appcontainer-forget NAME`.
fn forget_sandbox(host: &Path, name: &str) -> Result<(), String> {
    let out = crate::no_console_window(&mut std::process::Command::new(host))
        .args(["--appcontainer-forget", name])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn discard(path: &Path) -> Result<(), Failure> {
    trash::delete(path).or_else(|_| std::fs::remove_dir_all(path)).map_err(|e| Failure::Io(e.to_string()))
}

fn unzip(archive: &Path, into: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
    // `extract` refuses paths outside `into` and keeps Unix permissions.
    zip.extract(into).map_err(|e| e.to_string())
}

/// The folder with `plugin.json`: the root, or its only folder (a zip of a
/// folder; macOS's `__MACOSX` ignored).
fn manifest_folder(root: &Path) -> Option<PathBuf> {
    if root.join("plugin.json").is_file() {
        return Some(root.to_path_buf());
    }
    let folders: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().is_some_and(|n| n != "__MACOSX" && !n.to_string_lossy().starts_with('.')))
        .collect();
    match folders.as_slice() {
        [only] if only.join("plugin.json").is_file() => Some(only.clone()),
        _ => None,
    }
}

fn first_symlink(dir: &Path, root: &Path) -> Option<String> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        let kind = entry.file_type().ok()?;
        if kind.is_symlink() {
            return Some(path.strip_prefix(root).unwrap_or(&path).display().to_string());
        }
        if kind.is_dir() {
            if let Some(found) = first_symlink(&path, root) {
                return Some(found);
            }
        }
    }
    None
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("korupsi-installer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn plugin_folder(at: &Path) {
        std::fs::create_dir_all(at).unwrap();
        std::fs::write(at.join("plugin.json"), r#"{"name": "demo", "version": "1.0.0", "entry": "demo"}"#).unwrap();
        std::fs::write(at.join("demo"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(at.join("demo"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn installs_a_package_and_replaces_it() {
        let work = temp("pkg");
        // A zip of a folder, as `scripts/package-plugin.sh` makes.
        let package = work.join("demo.korupsiplugin");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&package).unwrap());
        let exe = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        zip.start_file("demo/plugin.json", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(br#"{"name": "demo", "version": "1.0.0", "entry": "demo"}"#).unwrap();
        zip.start_file("demo/demo", exe).unwrap();
        zip.write_all(b"#!/bin/sh\n").unwrap();
        zip.finish().unwrap();

        let plugins = work.join("plugins");
        let installed = install(prepare(&package).unwrap(), &plugins, None).unwrap();
        assert_eq!(installed, plugins.join("demo"));
        assert!(runnable(&installed.join("demo")), "keeps the program runnable");

        // Installing again replaces it.
        let again = install(prepare(&package).unwrap(), &plugins, None).unwrap();
        assert!(again.join("plugin.json").is_file());
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn refuses_broken_plugins() {
        let work = temp("bad");
        assert!(matches!(prepare(&work), Err(Failure::NoManifest)));

        let missing = work.join("missing");
        plugin_folder(&missing);
        std::fs::remove_file(missing.join("demo")).unwrap();
        assert!(matches!(prepare(&missing), Err(Failure::MissingExecutable(_))));

        let invalid = work.join("invalid");
        std::fs::create_dir_all(&invalid).unwrap();
        std::fs::write(invalid.join("plugin.json"), r#"{"name": "Bad Name", "version": ""}"#).unwrap();
        assert!(matches!(prepare(&invalid), Err(Failure::Invalid(e)) if e.iter().any(|m| m.contains("name"))));

        let linked = work.join("linked");
        plugin_folder(&linked);
        std::os::unix::fs::symlink("/etc/passwd", linked.join("secret")).unwrap();
        assert_eq!(prepare(&linked).err(), Some(Failure::SymbolicLink("secret".into())));

        let not_zip = work.join("x.korupsiplugin");
        std::fs::write(&not_zip, "nope").unwrap();
        assert!(matches!(prepare(&not_zip), Err(Failure::UnpackFailed)));
        std::fs::remove_dir_all(&work).unwrap();
    }
}
