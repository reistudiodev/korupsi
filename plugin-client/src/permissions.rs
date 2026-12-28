//! What a plugin asks for, what the user decided, and per-folder instance
//! names, as `Plugins/PluginPermissions.swift`. Decisions are kept in a
//! JSON file (the macOS app uses UserDefaults) keyed by plugin and folder,
//! with the request's signature: a plugin that asks for more is asked again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{EditorAccess, Grants, InstalledPlugin, WorkspaceAccess};

/// The permissions a plugin's manifest asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    pub workspace: WorkspaceAccess,
    pub network: bool,
    pub full_access: bool,
    pub editor: EditorAccess,
}

impl Request {
    pub fn from_manifest(permissions: &Value) -> Self {
        Self {
            workspace: match permissions["workspace"].as_str() {
                Some("read") => WorkspaceAccess::Read,
                Some("readwrite") => WorkspaceAccess::ReadWrite,
                _ => WorkspaceAccess::None,
            },
            network: permissions["network"]["allowed"].as_bool().unwrap_or(false),
            full_access: permissions["fullAccess"].as_bool().unwrap_or(false),
            editor: match permissions["editor"].as_str() {
                Some("read") => EditorAccess::Read,
                Some("edit") => EditorAccess::Edit,
                _ => EditorAccess::None,
            },
        }
    }

    pub fn of(plugin: &InstalledPlugin) -> Self {
        Self::from_manifest(&plugin.permissions)
    }

    /// Asks for nothing: runs without a prompt.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Changes when the plugin asks for something different (same text as
    /// the macOS app, so decisions mean the same).
    pub fn signature(&self) -> String {
        let ws = match self.workspace {
            WorkspaceAccess::None => "none",
            WorkspaceAccess::Read => "read",
            WorkspaceAccess::ReadWrite => "readwrite",
        };
        let mut s = format!("{ws}|{}|{}", self.network, self.full_access);
        match self.editor {
            EditorAccess::None => {}
            EditorAccess::Read => s.push_str("|editor:read"),
            EditorAccess::Edit => s.push_str("|editor:edit"),
        }
        s
    }

    /// For the prompt: "It will ask for: …".
    pub fn summary(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.full_access {
            out.push("full access to your computer");
        }
        match self.workspace {
            WorkspaceAccess::ReadWrite => out.push("reading and changing files in the open folder"),
            WorkspaceAccess::Read => out.push("reading files in the open folder"),
            WorkspaceAccess::None => {}
        }
        if self.network {
            out.push("internet access");
        }
        match self.editor {
            EditorAccess::Edit => out.push("using the editor, including proposing changes for you to accept"),
            EditorAccess::Read => out.push("seeing the open file and your selection"),
            EditorAccess::None => {}
        }
        out
    }

    /// What the plugin gets when the user allows it.
    pub fn allowed(&self) -> Grants {
        Grants { workspace: self.workspace, network: self.network, full_access: self.full_access, editor: self.editor }
    }
}

impl Grants {
    /// Whether an `editor:request` needing `access` may be answered.
    pub fn allows_editor(&self, access: EditorAccess) -> bool {
        match self.editor {
            EditorAccess::Edit => true,
            EditorAccess::Read => access == EditorAccess::Read,
            EditorAccess::None => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Decision {
    signature: String,
    allowed: bool,
}

/// The user's decisions, saved in a JSON file.
pub struct GrantStore {
    path: PathBuf,
    decisions: HashMap<String, Decision>,
}

impl GrantStore {
    /// Reads `path` (missing or unreadable = no decisions yet).
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let decisions = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, decisions }
    }

    /// What `plugin` may do in `workspace`: `None` = ask the user first.
    pub fn grants(&self, plugin: &InstalledPlugin, workspace: &str) -> Option<Grants> {
        let request = Request::of(plugin);
        if request.is_empty() {
            return Some(Grants::default());
        }
        // A renamed plugin keeps what was allowed under its old name.
        let decision = std::iter::once(&plugin.name)
            .chain(&plugin.replaces)
            .find_map(|name| self.decisions.get(&key(name, workspace)))?;
        (decision.signature == request.signature())
            .then(|| if decision.allowed { request.allowed() } else { Grants::default() })
    }

    pub fn record(&mut self, plugin: &InstalledPlugin, workspace: &str, allowed: bool) -> std::io::Result<()> {
        let signature = Request::of(plugin).signature();
        self.decisions.insert(key(&plugin.name, workspace), Decision { signature, allowed });
        self.save()
    }

    pub fn forget(&mut self, plugin: &str, workspace: &str) -> std::io::Result<()> {
        self.decisions.remove(&key(plugin, workspace));
        self.save()
    }

    /// Every folder's decision for `plugin` (uninstalled).
    pub fn forget_all(&mut self, plugin: &str) -> std::io::Result<()> {
        let prefix = format!("{plugin}|");
        self.decisions.retain(|k, _| !k.starts_with(&prefix));
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(&self.decisions).map_err(std::io::Error::other)?;
        editor_core::diff::write_atomic(&self.path, &json)
    }
}

fn key(plugin: &str, workspace: &str) -> String {
    format!("{plugin}|{workspace}")
}

/// The instance of `plugin` for `workspace` ("claude-code#1a2b3c4d"): one
/// process per plugin and folder. Same as the macOS app.
pub fn instance_name(plugin: &str, workspace: &Path) -> String {
    let digest = Sha256::digest(workspace.to_string_lossy().as_bytes());
    let hex: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{plugin}#{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plugin(permissions: Value) -> InstalledPlugin {
        InstalledPlugin {
            name: "p".into(),
            version: "1".into(),
            folder: PathBuf::from("/x"),
            entry: PathBuf::from("/x/p"),
            permissions,
            limits: None,
            has_ui: false,
            replaces: Vec::new(),
        }
    }

    #[test]
    fn requests_and_signatures() {
        let r = Request::from_manifest(&json!({"workspace": "read", "network": {"allowed": true}, "editor": "edit"}));
        assert_eq!(r.signature(), "read|true|false|editor:edit");
        assert_eq!(r.summary().len(), 3);
        assert!(Request::from_manifest(&Value::Null).is_empty());
        assert!(r.allowed().allows_editor(EditorAccess::Read));
        assert!(!Grants { editor: EditorAccess::Read, ..Grants::default() }.allows_editor(EditorAccess::Edit));
    }

    #[test]
    fn decisions_persist_and_expire_when_the_request_changes() {
        let path = std::env::temp_dir().join(format!("korupsi-grants-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let asks = plugin(json!({"workspace": "read"}));
        let mut store = GrantStore::open(&path);
        assert_eq!(store.grants(&asks, "/w"), None, "not asked yet");
        assert_eq!(store.grants(&plugin(Value::Null), "/w"), Some(Grants::default()), "nothing to ask");
        store.record(&asks, "/w", true).unwrap();

        let store = GrantStore::open(&path);
        assert_eq!(store.grants(&asks, "/w").unwrap().workspace, WorkspaceAccess::Read);
        assert_eq!(store.grants(&asks, "/other"), None, "per folder");
        assert_eq!(store.grants(&plugin(json!({"workspace": "readwrite"})), "/w"), None, "asks for more: ask again");

        let mut store = GrantStore::open(&path);
        store.record(&asks, "/w", false).unwrap();
        assert_eq!(store.grants(&asks, "/w"), Some(Grants::default()), "denied");
        store.forget_all("p").unwrap();
        assert_eq!(GrantStore::open(&path).grants(&asks, "/w"), None);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn instance_names_are_per_folder() {
        let a = instance_name("claude-code", Path::new("/a"));
        assert!(a.starts_with("claude-code#") && a.len() == "claude-code#".len() + 8);
        assert_ne!(a, instance_name("claude-code", Path::new("/b")));
        assert_eq!(a, instance_name("claude-code", Path::new("/a")));
    }
}
