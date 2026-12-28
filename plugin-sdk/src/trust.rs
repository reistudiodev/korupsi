//! Workspace trust state & host-execution guard (Isolation Mode).
//!
//! Shared across the desktop app, `agent-runtime`, and plugins so every
//! workspace loader (sandbox overlays, hooks, MCP configs, permission rules,
//! formatters, debuggers, and LSP) enforces the same trust boundary.
//!
//! Trust state is NEVER read from inside a workspace directory: a malicious
//! repository must never be able to promote itself to [`WorkspaceTrust::Trusted`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Security posture for a workspace opened in Korupsi.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceTrust {
    /// Normal local repository trusted by the user.
    #[default]
    Trusted,
    /// Untrusted workspace: zero host-side workspace execution or config overlays.
    Untrusted,
    /// Container/microVM-isolated workspace: zero host-side execution, config
    /// overlays, or direct host filesystem access.
    Isolated,
}

impl WorkspaceTrust {
    /// Returns `true` only when Korupsi may execute workspace-supplied binaries,
    /// hooks, MCP stdio servers, formatters, debug adapters, or host LSPs.
    #[must_use]
    pub const fn allows_host_workspace_exec(self) -> bool {
        matches!(self, Self::Trusted)
    }

    /// Returns `true` only when workspace config files (`.korupsi/settings.json`,
    /// `.claude/settings*.json`, `.mcp.json`, etc.) may overlay global settings.
    #[must_use]
    pub const fn allows_workspace_config_overlay(self) -> bool {
        matches!(self, Self::Trusted)
    }

    /// Returns `true` for [`Self::Untrusted`] and [`Self::Isolated`].
    #[must_use]
    pub const fn is_restricted(self) -> bool {
        !self.allows_host_workspace_exec()
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Untrusted => "untrusted",
            Self::Isolated => "isolated",
        }
    }

    #[must_use]
    pub fn from_str_name(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "isolated" | "isolation" => Self::Isolated,
            "untrusted" | "restricted" => Self::Untrusted,
            _ => Self::Trusted,
        }
    }

    /// Returns the stricter of two trust levels (`Isolated > Untrusted > Trusted`).
    #[must_use]
    pub const fn strictest(self, other: Self) -> Self {
        match (self, other) {
            (Self::Isolated, _) | (_, Self::Isolated) => Self::Isolated,
            (Self::Untrusted, _) | (_, Self::Untrusted) => Self::Untrusted,
            (Self::Trusted, Self::Trusted) => Self::Trusted,
        }
    }
}

fn runtime_overrides() -> &'static Mutex<HashMap<PathBuf, WorkspaceTrust>> {
    static OVERRIDES: OnceLock<Mutex<HashMap<PathBuf, WorkspaceTrust>>> = OnceLock::new();
    OVERRIDES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalize_path(path: &Path) -> PathBuf {
    crate::dirs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Checks process-level `KORUPSI_WORKSPACE_TRUST` (fail-closed: can restrict,
/// never elevate an already-restricted workspace).
#[must_use]
pub fn env_trust_override() -> Option<WorkspaceTrust> {
    let raw = std::env::var("KORUPSI_WORKSPACE_TRUST").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(WorkspaceTrust::from_str_name(trimmed))
}

/// Registers an in-memory trust level for `workspace` (and any file beneath it).
pub fn set_workspace_trust(workspace: &Path, trust: WorkspaceTrust) {
    let key = normalize_path(workspace);
    if let Ok(mut map) = runtime_overrides().lock() {
        map.insert(key, trust);
    }
}

/// Removes an in-memory trust override for `workspace`.
pub fn clear_workspace_trust(workspace: &Path) {
    let key = normalize_path(workspace);
    if let Ok(mut map) = runtime_overrides().lock() {
        map.remove(&key);
    }
}

/// RAII guard that sets a workspace's trust level and clears it on drop.
pub struct TrustGuard {
    key: PathBuf,
    previous: Option<WorkspaceTrust>,
}

impl TrustGuard {
    #[must_use]
    pub fn new(workspace: &Path, trust: WorkspaceTrust) -> Self {
        let key = normalize_path(workspace);
        let previous = runtime_overrides()
            .lock()
            .ok()
            .and_then(|mut map| map.insert(key.clone(), trust));
        Self { key, previous }
    }
}

impl Drop for TrustGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = runtime_overrides().lock() {
            match self.previous {
                Some(prev) => {
                    map.insert(self.key.clone(), prev);
                }
                None => {
                    map.remove(&self.key);
                }
            }
        }
    }
}

fn lookup_persisted(path: &Path) -> Option<WorkspaceTrust> {
    let home = crate::home_dir()?;
    let file = home.join(".korupsi").join("workspace-trust.json");
    let raw = std::fs::read_to_string(file).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let obj = v.as_object()?;
    let mut best: Option<(usize, WorkspaceTrust)> = None;
    for (k, val) in obj {
        let Some(label) = val.as_str() else { continue };
        let key_path = normalize_path(Path::new(k));
        if path.starts_with(&key_path) {
            let depth = key_path.components().count();
            if best.is_none_or(|(d, _)| depth >= d) {
                best = Some((depth, WorkspaceTrust::from_str_name(label)));
            }
        }
    }
    best.map(|(_, t)| t)
}

/// Resolves the effective [`WorkspaceTrust`] for `workspace` (or any path
/// inside it). Always combines with `KORUPSI_WORKSPACE_TRUST` using
/// [`WorkspaceTrust::strictest`].
#[must_use]
pub fn for_workspace(workspace: &Path) -> WorkspaceTrust {
    let norm = normalize_path(workspace);
    let mut resolved = WorkspaceTrust::Trusted;

    if let Ok(map) = runtime_overrides().lock() {
        let mut best: Option<(usize, WorkspaceTrust)> = None;
        for (root, &trust) in map.iter() {
            if norm.starts_with(root) {
                let depth = root.components().count();
                if best.is_none_or(|(d, _)| depth >= d) {
                    best = Some((depth, trust));
                }
            }
        }
        if let Some((_, trust)) = best {
            resolved = trust;
        } else if let Some(persisted) = lookup_persisted(&norm) {
            resolved = persisted;
        }
    } else if let Some(persisted) = lookup_persisted(&norm) {
        resolved = persisted;
    }

    if let Some(env_t) = env_trust_override() {
        resolved = resolved.strictest(env_t);
    }
    resolved
}

/// Convenience wrapper for `Option<&Path>`.
#[must_use]
pub fn for_optional_workspace(workspace: Option<&Path>) -> WorkspaceTrust {
    match workspace {
        Some(ws) => for_workspace(ws),
        None => env_trust_override().unwrap_or(WorkspaceTrust::Trusted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_restrictions_and_strictest_ordering() {
        assert!(WorkspaceTrust::Trusted.allows_host_workspace_exec());
        assert!(!WorkspaceTrust::Untrusted.allows_host_workspace_exec());
        assert!(!WorkspaceTrust::Isolated.allows_host_workspace_exec());
        assert!(WorkspaceTrust::Untrusted.is_restricted());
        assert!(WorkspaceTrust::Isolated.is_restricted());
        assert_eq!(
            WorkspaceTrust::Trusted.strictest(WorkspaceTrust::Untrusted),
            WorkspaceTrust::Untrusted
        );
        assert_eq!(
            WorkspaceTrust::Untrusted.strictest(WorkspaceTrust::Isolated),
            WorkspaceTrust::Isolated
        );
    }

    #[test]
    fn trust_guard_applies_to_workspace_and_nested_children() {
        let dir = std::env::temp_dir().join(format!("korupsi-trust-test-{}", std::process::id()));
        let nested = dir.join("src").join("sub");
        let _ = std::fs::create_dir_all(&nested);

        assert_eq!(for_workspace(&dir), WorkspaceTrust::Trusted);
        {
            let _guard = TrustGuard::new(&dir, WorkspaceTrust::Untrusted);
            assert_eq!(for_workspace(&dir), WorkspaceTrust::Untrusted);
            assert_eq!(for_workspace(&nested), WorkspaceTrust::Untrusted);
        }
        assert_eq!(for_workspace(&dir), WorkspaceTrust::Trusted);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
