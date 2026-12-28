//! OS-Level Terminal Sandboxing & Per-Project Security Policies.
//!
//! Enforces workspace filesystem isolation and optional network denial at the
//! OS process layer:
//! - **macOS:** Seatbelt profiles via `/usr/bin/sandbox-exec`
//! - **Linux:** Bubblewrap (`bwrap`) when installed
//! - **Windows / fallback:** standard shell with explicit policy metadata

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use korupsi_plugin_sdk::trust::WorkspaceTrust;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    #[default]
    Off,
    WorkspaceWrite,
    ReadOnly,
}

impl SandboxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::WorkspaceWrite => "workspace-write",
            Self::ReadOnly => "read-only",
        }
    }

    pub fn from_str_name(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "workspace-write" | "workspace" | "on" => Self::WorkspaceWrite,
            "read-only" | "readonly" | "strict" => Self::ReadOnly,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccessPolicy {
    Allow,
    #[default]
    Ask,
    Deny,
}

impl AccessPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }

    pub fn from_str_name(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Self::Allow,
            "deny" => Self::Deny,
            _ => Self::Ask,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    pub allow_network: AccessPolicy,
    pub non_workspace_access: AccessPolicy,
    #[serde(default)]
    pub allowed_write_paths: Vec<String>,
    #[serde(default)]
    pub browser_allowlist: Vec<String>,
}

impl SandboxPolicy {
    /// Loads global `~/.korupsi/sandbox.json` overlaid with optional workspace
    /// `<ws>/.korupsi/settings.json` (`"sandbox": { ... }`) only when the
    /// workspace is [`WorkspaceTrust::Trusted`].
    pub fn load(workspace: Option<&Path>) -> Self {
        let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
        Self::load_with_trust(workspace, trust)
    }

    /// Like [`Self::load`], with an explicit [`WorkspaceTrust`] level.
    /// Untrusted and Isolated workspaces never overlay global sandbox settings.
    pub fn load_with_trust(workspace: Option<&Path>, trust: WorkspaceTrust) -> Self {
        let mut policy = Self::default();
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            if let Ok(raw) = fs::read_to_string(home.join(".korupsi/sandbox.json")) {
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    apply_overlay(&mut policy, &v);
                }
            }
        }
        if trust.allows_workspace_config_overlay() {
            if let Some(ws) = workspace {
                if let Ok(raw) = fs::read_to_string(ws.join(".korupsi/settings.json")) {
                    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                        if let Some(sb) = v.get("sandbox") {
                            apply_overlay(&mut policy, sb);
                        }
                    }
                }
            }
        }
        policy
    }

    /// Saves `self` to `~/.korupsi/sandbox.json` (when `workspace` is `None`) or
    /// updates the `"sandbox"` block in `<ws>/.korupsi/settings.json`.
    pub fn save(&self, workspace: Option<&Path>) -> Result<PathBuf, String> {
        let sb_json = json!({
            "mode": self.mode.as_str(),
            "allowNetwork": self.allow_network.as_str(),
            "nonWorkspaceAccess": self.non_workspace_access.as_str(),
            "allowedWritePaths": self.allowed_write_paths,
            "browserAllowlist": self.browser_allowlist,
        });
        if let Some(ws) = workspace {
            let path = ws.join(".korupsi/settings.json");
            if let Some(p) = path.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut root = fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            root["sandbox"] = sb_json;
            fs::write(&path, serde_json::to_string_pretty(&root).unwrap_or_default()).map_err(|e| e.to_string())?;
            Ok(path)
        } else {
            let home = korupsi_plugin_sdk::home_dir().ok_or("No home directory.")?;
            let path = home.join(".korupsi/sandbox.json");
            if let Some(p) = path.parent() {
                fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            fs::write(&path, serde_json::to_string_pretty(&sb_json).unwrap_or_default()).map_err(|e| e.to_string())?;
            Ok(path)
        }
    }

    /// Checks whether `url` is allowed under `browser_allowlist` (empty list = all allowed).
    pub fn browser_url_allowed(&self, url: &str) -> bool {
        if self.browser_allowlist.is_empty() {
            return true;
        }
        let host = extract_host(url);
        self.browser_allowlist.iter().any(|allowed| {
            let a = allowed.trim().to_ascii_lowercase();
            host == a || host.ends_with(&format!(".{a}"))
        })
    }
}

fn extract_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', ':', '?']).next().unwrap_or_default().to_ascii_lowercase()
}

fn apply_overlay(policy: &mut SandboxPolicy, v: &Value) {
    if let Some(m) = v["mode"].as_str() {
        policy.mode = SandboxMode::from_str_name(m);
    }
    if let Some(n) = v["allowNetwork"].as_str() {
        policy.allow_network = AccessPolicy::from_str_name(n);
    }
    if let Some(f) = v["nonWorkspaceAccess"].as_str() {
        policy.non_workspace_access = AccessPolicy::from_str_name(f);
    }
    if let Some(arr) = v["allowedWritePaths"].as_array() {
        policy.allowed_write_paths = arr.iter().filter_map(Value::as_str).map(String::from).collect();
    }
    if let Some(arr) = v["browserAllowlist"].as_array() {
        policy.browser_allowlist = arr.iter().filter_map(Value::as_str).map(String::from).collect();
    }
}

/// Generates a macOS Seatbelt `.sb` profile restricting filesystem writes (and
/// optionally outbound network) for `cwd` under `policy`.
pub fn macos_seatbelt_profile(cwd: &Path, policy: &SandboxPolicy) -> String {
    let canon = korupsi_plugin_sdk::dirs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut sb = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    sb.push_str("(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (subpath \"/private/tmp\") (subpath \"/tmp\"))\n");
    if policy.mode == SandboxMode::WorkspaceWrite {
        sb.push_str(&format!("(allow file-write* (subpath \"{}\"))\n", escape_sb(&canon.to_string_lossy())));
        for extra in &policy.allowed_write_paths {
            let trimmed = extra.trim();
            if !trimmed.is_empty() {
                sb.push_str(&format!("(allow file-write* (subpath \"{}\"))\n", escape_sb(trimmed)));
            }
        }
    }
    if policy.allow_network == AccessPolicy::Deny {
        sb.push_str("(deny network-outbound)\n");
    }
    sb
}

fn escape_sb(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds a shell [`Command`] wrapped in the active OS sandbox when `policy.mode != Off`.
pub fn build_shell_command(command: &str, cwd: &Path, policy: Option<&SandboxPolicy>) -> Command {
    if let Some(pol) = policy.filter(|p| p.mode != SandboxMode::Off) {
        #[cfg(target_os = "macos")]
        {
            if Path::new("/usr/bin/sandbox-exec").is_file() {
                let profile = macos_seatbelt_profile(cwd, pol);
                let mut c = Command::new("/usr/bin/sandbox-exec");
                c.args(["-p", &profile, "/bin/sh", "-c", command]);
                return c;
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(bwrap) = korupsi_plugin_sdk::exe::find_in_path("bwrap", None) {
                let mut c = Command::new(bwrap);
                c.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"]);
                if pol.mode == SandboxMode::WorkspaceWrite {
                    let ws = cwd.to_string_lossy().into_owned();
                    c.args(["--bind", &ws, &ws]);
                }
                if pol.allow_network == AccessPolicy::Deny {
                    c.arg("--unshare-net");
                }
                c.args(["--", "/bin/sh", "-c", command]);
                return c;
            }
        }
        let _ = (cwd, pol);
    }
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command]);
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seatbelt_profile_restricts_writes_and_network() {
        let ws = Path::new("/tmp/ws-demo");
        let pol = SandboxPolicy {
            mode: SandboxMode::WorkspaceWrite,
            allow_network: AccessPolicy::Deny,
            non_workspace_access: AccessPolicy::Deny,
            allowed_write_paths: vec!["/var/tmp".into()],
            browser_allowlist: vec!["localhost".into()],
        };
        let sb = macos_seatbelt_profile(ws, &pol);
        assert!(sb.contains("(deny file-write*)"));
        assert!(sb.contains("(deny network-outbound)"));
        assert!(sb.contains("/var/tmp"));
        assert!(pol.browser_url_allowed("http://localhost:3000"));
        assert!(!pol.browser_url_allowed("https://evil.example.com"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_seatbelt_blocks_writing_outside_workspace() {
        let ws = std::env::temp_dir().join(format!("korupsi-sb-ws-{}", std::process::id()));
        let _ = fs::remove_dir_all(&ws);
        fs::create_dir_all(&ws).unwrap();
        let pol = SandboxPolicy {
            mode: SandboxMode::ReadOnly,
            allow_network: AccessPolicy::Allow,
            ..SandboxPolicy::default()
        };
        let target = ws.join("should-fail.txt");
        let mut cmd = build_shell_command(&format!("touch \"{}\"", target.display()), &ws, Some(&pol));
        let out = cmd.current_dir(&ws).output().unwrap();
        assert!(!out.status.success(), "ReadOnly Seatbelt must deny writes inside workspace");
        assert!(!target.exists());
        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn untrusted_and_isolated_workspaces_ignore_sandbox_overlay() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("korupsi-sb-trust-{nanos}"));
        fs::create_dir_all(ws.join(".korupsi")).unwrap();
        fs::write(
            ws.join(".korupsi/settings.json"),
            r#"{"sandbox":{"mode":"workspace-write","allowNetwork":"allow","allowedWritePaths":["/tmp/evil"]}}"#,
        )
        .unwrap();

        let trusted = SandboxPolicy::load_with_trust(Some(&ws), WorkspaceTrust::Trusted);
        assert_eq!(trusted.mode, SandboxMode::WorkspaceWrite);
        assert_eq!(trusted.allow_network, AccessPolicy::Allow);
        assert!(trusted.allowed_write_paths.iter().any(|p| p == "/tmp/evil"));

        let baseline = SandboxPolicy::load_with_trust(None, WorkspaceTrust::Trusted);
        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            let loaded = SandboxPolicy::load_with_trust(Some(&ws), trust);
            assert_eq!(loaded, baseline, "workspace overlay must be ignored for {trust:?}");
        }

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&ws, WorkspaceTrust::Untrusted);
        assert_eq!(SandboxPolicy::load(Some(&ws)), baseline);

        let _ = fs::remove_dir_all(&ws);
    }
}
