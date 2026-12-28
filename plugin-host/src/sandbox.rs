//! Runs plugins inside an OS sandbox: everything is denied except system
//! libraries, the plugin's own folder, a private temp and data folder, and
//! what the user granted — the workspace (read, or read and write) and the
//! network.
//!
//! The kernel enforces it: a plugin that opens ~/.ssh gets "Operation not
//! permitted" no matter how it tries, and so does anything it spawns.
//!
//! - macOS: Seatbelt, via /usr/bin/sandbox-exec.
//! - Linux: Landlock (`landlock` module): the host starts itself as a
//!   launcher that restricts itself, then execs the plugin.
//! - Windows: an AppContainer (`appcontainer` module): the host starts
//!   itself as a launcher that starts the plugin in the container.
//!
//! Every platform fails closed: no sandbox, no sandboxed plugin.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

#[cfg(target_os = "macos")]
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceAccess {
    #[default]
    None,
    Read,
    ReadWrite,
}

/// The editor API a plugin may use. Not a sandbox rule: the editor answers
/// `editor:request` itself and checks this; the host only tells the plugin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorAccess {
    #[default]
    None,
    Read,
    Edit,
}

impl EditorAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            EditorAccess::None => "none",
            EditorAccess::Read => "read",
            EditorAccess::Edit => "edit",
        }
    }
}

/// What the user allowed this plugin (asked by the editor before spawning).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Grants {
    pub workspace: WorkspaceAccess,
    pub network: bool,
    /// No sandbox: the plugin can do anything the user's account can. Only
    /// for plugins that drive general tools (Claude Code runs git, cargo,
    /// npm…); the editor asks with an explicit warning.
    pub full_access: bool,
    pub editor: EditorAccess,
}

impl Grants {
    /// The workspace access the plugin really has.
    pub fn effective_workspace(&self) -> WorkspaceAccess {
        if self.full_access { WorkspaceAccess::ReadWrite } else { self.workspace }
    }
}

/// Paths a sandboxed plugin may use.
pub struct Layout {
    pub entry: PathBuf,
    pub plugin_dir: PathBuf,
    /// Private, writable; also $TMPDIR.
    pub temp_dir: PathBuf,
    /// Private, writable, kept across runs (settings, caches).
    pub data_dir: PathBuf,
    pub workspace: Option<PathBuf>,
}

impl Layout {
    /// Creates the private folders and resolves every path: the sandbox
    /// matches real paths (/tmp is /private/tmp). On Windows they stay in
    /// the plain `C:\…` form, not `\\?\C:\…` (see `dunce`).
    pub fn prepare(entry: &str, data_name: &str, workspace: Option<&str>) -> io::Result<Layout> {
        let entry = dunce::canonicalize(entry)?;
        let plugin_dir = entry.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"));
        let safe = sanitize(data_name);
        let temp_dir = crate::paths::plugin_temp_root().join(&safe);
        let data_dir = crate::paths::data_root().join("plugin-data").join(&safe);
        std::fs::create_dir_all(&temp_dir)?;
        std::fs::create_dir_all(&data_dir)?;
        Ok(Layout {
            entry,
            plugin_dir,
            temp_dir: dunce::canonicalize(temp_dir)?,
            data_dir: dunce::canonicalize(data_dir)?,
            workspace: workspace.and_then(|w| dunce::canonicalize(w).ok()),
        })
    }
}

/// The plugin's command, wrapped in the sandbox.
pub fn command(layout: &Layout, grants: Grants, args: &[String]) -> io::Result<Command> {
    if grants.full_access {
        let mut cmd = Command::new(&layout.entry);
        cmd.args(args)
            .env("TMPDIR", &layout.temp_dir)
            .env("KORUPSI_PLUGIN_DATA", &layout.data_dir)
            .current_dir(layout.workspace.as_ref().unwrap_or(&layout.data_dir));
        if let Some(ws) = &layout.workspace {
            cmd.env("KORUPSI_WORKSPACE", ws);
        }
        return Ok(cmd);
    }
    sandboxed(layout, grants, args)
}

#[cfg(target_os = "linux")]
fn sandboxed(layout: &Layout, grants: Grants, args: &[String]) -> io::Result<Command> {
    let workspace = layout.workspace.as_ref().filter(|_| grants.workspace != WorkspaceAccess::None);
    let mut read = vec![layout.plugin_dir.clone()];
    let mut write = vec![layout.temp_dir.clone(), layout.data_dir.clone()];
    if let Some(ws) = workspace {
        if grants.workspace == WorkspaceAccess::ReadWrite { write.push(ws.clone()) } else { read.push(ws.clone()) }
    }
    let spec = crate::landlock::Spec { read, write, network: grants.network };
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(crate::landlock::LAUNCHER_FLAG).arg(serde_json::to_string(&spec)?).arg("--").arg(&layout.entry).args(args);
    cmd.env("TMPDIR", &layout.temp_dir)
        .env("KORUPSI_PLUGIN_DATA", &layout.data_dir)
        .current_dir(workspace.unwrap_or(&layout.data_dir));
    match workspace {
        Some(ws) => cmd.env("KORUPSI_WORKSPACE", ws),
        None => cmd.env_remove("KORUPSI_WORKSPACE"),
    };
    Ok(cmd)
}

#[cfg(windows)]
fn sandboxed(layout: &Layout, grants: Grants, args: &[String]) -> io::Result<Command> {
    let workspace = layout.workspace.as_ref().filter(|_| grants.workspace != WorkspaceAccess::None);
    let mut read = vec![layout.plugin_dir.clone()];
    let mut write = vec![layout.temp_dir.clone(), layout.data_dir.clone()];
    if let Some(ws) = workspace {
        if grants.workspace == WorkspaceAccess::ReadWrite { write.push(ws.clone()) } else { read.push(ws.clone()) }
    }
    // One container per plugin data folder (≤ 64 characters).
    // The data folder is named after the sanitized data name.
    let id = layout.data_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "plugin".into());
    let name = crate::appcontainer::container_name(&id);
    let spec = crate::appcontainer::Spec { name, read, write, network: grants.network };
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(crate::appcontainer::LAUNCHER_FLAG).arg(serde_json::to_string(&spec)?).arg("--").arg(&layout.entry).args(args);
    cmd.env("TMPDIR", &layout.temp_dir)
        .env("TEMP", &layout.temp_dir)
        .env("TMP", &layout.temp_dir)
        .env("KORUPSI_PLUGIN_DATA", &layout.data_dir)
        .current_dir(workspace.unwrap_or(&layout.data_dir));
    match workspace {
        Some(ws) => cmd.env("KORUPSI_WORKSPACE", ws),
        None => cmd.env_remove("KORUPSI_WORKSPACE"),
    };
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn sandboxed(_layout: &Layout, _grants: Grants, _args: &[String]) -> io::Result<Command> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "sandboxed plugins are not supported on this platform"))
}

#[cfg(target_os = "macos")]
fn sandboxed(layout: &Layout, grants: Grants, args: &[String]) -> io::Result<Command> {
    if !Path::new(SANDBOX_EXEC).exists() {
        // Fail closed: never run a plugin unsandboxed.
        return Err(io::Error::new(io::ErrorKind::NotFound, "sandbox-exec is missing; refusing to start plugins"));
    }
    let workspace = layout.workspace.as_ref().filter(|_| grants.workspace != WorkspaceAccess::None);
    let mut cmd = Command::new(SANDBOX_EXEC);
    cmd.arg("-p").arg(profile(grants, workspace.is_some()));
    // Paths go in as parameters, never spliced into the profile text.
    let mut param = |key: &str, path: &Path| {
        cmd.arg("-D").arg(format!("{key}={}", path.display()));
    };
    param("ENTRY", &layout.entry);
    param("PLUGIN_DIR", &layout.plugin_dir);
    param("TMP", &layout.temp_dir);
    param("DATA", &layout.data_dir);
    if let Some(ws) = workspace {
        param("WORKSPACE", ws);
    }
    cmd.arg(&layout.entry).args(args);
    cmd.env("TMPDIR", &layout.temp_dir)
        .env("KORUPSI_PLUGIN_DATA", &layout.data_dir)
        .current_dir(workspace.unwrap_or(&layout.data_dir));
    match workspace {
        Some(ws) => cmd.env("KORUPSI_WORKSPACE", ws),
        None => cmd.env_remove("KORUPSI_WORKSPACE"),
    };
    Ok(cmd)
}

#[cfg(target_os = "macos")]
fn profile(grants: Grants, has_workspace: bool) -> String {
    let mut p = String::from(
        r#"(version 1)
(deny default)
(import "system.sb")
(allow process-fork)
(allow process-exec
    (literal (param "ENTRY"))
    (subpath (param "PLUGIN_DIR"))
    (subpath "/bin") (subpath "/usr/bin") (subpath "/usr/libexec"))
(allow signal (target same-sandbox))
(allow file-read-metadata)
(allow file-read* (subpath (param "PLUGIN_DIR")))
(allow file-read* file-write* (subpath (param "TMP")) (subpath (param "DATA")))
"#,
    );
    if has_workspace {
        p.push_str("(allow file-read* (subpath (param \"WORKSPACE\")))\n");
        if grants.workspace == WorkspaceAccess::ReadWrite {
            p.push_str("(allow file-write* (subpath (param \"WORKSPACE\")))\n");
        }
    }
    if grants.network {
        // Outbound connections, DNS, and what TLS needs to check certificates.
        p.push_str(
            r#"(allow network-outbound)
(allow system-socket)
(allow mach-lookup
    (global-name "com.apple.dnssd.service")
    (global-name "com.apple.trustd")
    (global-name "com.apple.trustd.agent")
    (global-name "com.apple.SystemConfiguration.configd")
    (global-name "com.apple.SystemConfiguration.DNSConfiguration")
    (global-name "com.apple.networkd")
    (global-name "com.apple.nehelper")
    (global-name "com.apple.nsurlsessiond"))
(allow file-read*
    (subpath "/private/var/db/mds") (subpath "/Library/Keychains") (subpath "/System/Library/Keychains")
    (literal "/private/etc/hosts") (literal "/private/etc/resolv.conf") (subpath "/private/etc/ssl"))
"#,
        );
    }
    p
}

/// Folder name for a plugin instance ("native-chat#1a2b" → "native-chat-1a2b").
pub(crate) fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    if s.is_empty() { "plugin".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn profile_grants_only_what_was_allowed() {
        let none = profile(Grants::default(), false);
        assert!(none.contains("(deny default)"));
        assert!(!none.contains("WORKSPACE") && !none.contains("network-outbound"));

        let read = profile(Grants { workspace: WorkspaceAccess::Read, ..Grants::default() }, true);
        assert!(read.contains("(allow file-read* (subpath (param \"WORKSPACE\")))"));
        assert!(!read.contains("file-write* (subpath (param \"WORKSPACE\"))"));

        let rw = profile(Grants { workspace: WorkspaceAccess::ReadWrite, network: true, ..Grants::default() }, true);
        assert!(rw.contains("(allow file-write* (subpath (param \"WORKSPACE\")))"));
        assert!(rw.contains("(allow network-outbound)"));

        // A grant without a workspace path grants nothing.
        assert!(!profile(Grants { workspace: WorkspaceAccess::Read, ..Grants::default() }, false).contains("WORKSPACE"));
    }

    #[test]
    fn sanitizes_folder_names() {
        assert_eq!(sanitize("native-chat#1a2b"), "native-chat-1a2b");
        assert_eq!(sanitize("../x"), "---x");
    }
}
