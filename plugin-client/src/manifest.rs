//! Installed plugins: one folder each with a `plugin.json`. Validation
//! rules live in `editor_core::plugin_manifest`; this only reads what
//! running a plugin needs.

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub name: String,
    pub version: String,
    pub folder: PathBuf,
    /// The program, resolved against the folder (on Windows `.exe` is
    /// added when the manifest names a bare program).
    pub entry: PathBuf,
    /// `permissions` as written (what the user is asked to grant).
    pub permissions: Value,
    /// `limits` as written; the host fills in the rest.
    pub limits: Option<Value>,
    /// Has a panel (`ui`).
    pub has_ui: bool,
    /// `replaces`: earlier names of this plugin. A folder still installed
    /// under one of them is hidden, and its permission grants carry over.
    pub replaces: Vec<String>,
}

impl InstalledPlugin {
    pub fn read(folder: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(folder.join("plugin.json")).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let name = v["name"].as_str().ok_or("plugin.json has no name")?.to_owned();
        let entry = v["entry"].as_str().unwrap_or_default();
        let mut entry_path = folder.join(entry);
        if cfg!(windows) && !entry.is_empty() && entry_path.extension().is_none() {
            entry_path.set_extension("exe");
        }
        Ok(Self {
            name,
            version: v["version"].as_str().unwrap_or_default().to_owned(),
            folder: folder.to_path_buf(),
            entry: entry_path,
            permissions: v["permissions"].clone(),
            limits: v.get("limits").filter(|l| l.is_object()).cloned(),
            has_ui: v.get("ui").is_some_and(|u| u.is_object()),
            replaces: v["replaces"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
        })
    }

    /// Runs code (themes and grammars don't).
    pub fn runs_code(&self) -> bool {
        self.entry != self.folder
    }

    /// Asks for full access (agents that drive the user's tools).
    pub fn wants_full_access(&self) -> bool {
        self.permissions["fullAccess"].as_bool() == Some(true)
    }
}

/// Every readable plugin in `dir`, by name. A plugin another one
/// `replaces` (its old name, left installed) is left out.
pub fn discover(dir: &Path) -> Vec<InstalledPlugin> {
    let mut out: Vec<InstalledPlugin> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("plugin.json").is_file())
        .filter_map(|e| InstalledPlugin::read(&e.path()).ok())
        .collect();
    let replaced: Vec<String> = out.iter().flat_map(|p| p.replaces.clone()).collect();
    out.retain(|p| !replaced.contains(&p.name));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_example_plugins() {
        let plugins = discover(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples"));
        let chat = plugins.iter().find(|p| p.name == "chat-plugin").expect("chat-plugin");
        assert!(chat.runs_code() && chat.has_ui && !chat.wants_full_access());
        assert_eq!(chat.permissions["network"]["allowed"], false);
        let theme = plugins.iter().find(|p| p.name.contains("theme")).expect("a theme");
        assert!(!theme.runs_code());
    }

    #[test]
    fn a_renamed_plugin_hides_its_old_folder() {
        let root = std::env::temp_dir().join(format!("korupsi-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (folder, json) in [
            ("old-viewer", r#"{"name":"old-viewer","entry":"bin/x"}"#),
            ("new-viewer", r#"{"name":"new-viewer","entry":"bin/x","replaces":["old-viewer"]}"#),
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("plugin.json"), json).unwrap();
        }
        let names: Vec<String> = discover(&root).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["new-viewer"]);
        std::fs::remove_dir_all(root.join("new-viewer")).unwrap();
        let names: Vec<String> = discover(&root).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["old-viewer"], "alone, the old one still runs");
        let _ = std::fs::remove_dir_all(root);
    }
}
