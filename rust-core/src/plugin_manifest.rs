//! `plugin.json` schema and validation. The Swift app decodes manifests
//! itself; this is the single place that decides whether one is acceptable,
//! so the rules don't drift between the app and future tooling.

use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: String,
    pub version: String,
    /// The plugin's program. Optional: a plugin that only contributes data
    /// (themes) runs no code at all.
    #[serde(default)]
    pub entry: String,
    #[serde(default)]
    pub activation_events: Vec<String>,
    pub ui: Option<UiSpec>,
    pub permissions: Option<Permissions>,
    #[serde(default)]
    pub contributes: Contributes,
    /// Resource limits replacing plugin-host's defaults.
    pub limits: Option<Limits>,
}

/// 0 means "no limit" for CPU and idle time.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub memory_mb: Option<u64>,
    pub cpu_secs: Option<u64>,
    pub idle_secs: Option<u64>,
    pub open_files: Option<u64>,
}

const MAX_MEMORY_MB: u64 = 8192;
const MAX_OPEN_FILES: u64 = 10_240;

/// Data a plugin adds to the editor without running code — no permission
/// prompt, the editor reads the files itself.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contributes {
    #[serde(default)]
    pub themes: Vec<ThemeContribution>,
    #[serde(default)]
    pub languages: Vec<LanguageContribution>,
    #[serde(default)]
    pub custom_editors: Vec<CustomEditorContribution>,
}

#[derive(Debug, Deserialize)]
pub struct ThemeContribution {
    pub id: String,
    pub label: String,
    /// "dark" or "light": the window chrome around the theme.
    pub appearance: String,
    /// JSON file relative to the plugin folder.
    pub path: String,
}

/// A custom editor that replaces the default text editor for specific file
/// extensions. When the user opens a file with a matching extension, the
/// editor activates the plugin's panel and tells it to load the file.
#[derive(Debug, Deserialize)]
pub struct CustomEditorContribution {
    pub id: String,
    /// File extensions without the dot ("csv", "xlsx").
    pub extensions: Vec<String>,
    /// Display name ("Spreadsheet Viewer").
    pub title: String,
}

/// A language's syntax highlighting: file extensions and a grammar the
/// editor's generic tokenizer reads. Like themes, no code runs.
#[derive(Debug, Deserialize)]
pub struct LanguageContribution {
    pub id: String,
    pub label: String,
    /// Lowercase extensions without the dot ("rs", "tsx").
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Whole file names (".env"), for files whose extension says nothing;
    /// a name also claims itself followed by a dot (".env.local").
    #[serde(default)]
    pub filenames: Vec<String>,
    /// Grammar JSON relative to the plugin folder.
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct UiSpec {
    #[serde(rename = "type")]
    pub kind: String,
    /// "inspector" for the right-hand panel. Omit for plugins that only
    /// provide a custom editor (no panel sidebar).
    pub panel: Option<String>,
    /// HTML file for "webview"; unused by "declarative" (the plugin
    /// describes its UI over the protocol and the editor draws it natively).
    #[serde(default)]
    pub entry: String,
    pub title: String,
    /// Image shown for the plugin, relative to its folder ("assets/logo.png").
    #[serde(default)]
    pub logo: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Permissions {
    /// Access to the open workspace folder: "none", "read" or "readwrite".
    /// The user approves it; the sandbox enforces it.
    pub workspace: Option<String>,
    pub network: Option<NetworkPerm>,
    /// No sandbox at all (plugins that drive general tools, like Claude
    /// Code). The user is warned explicitly.
    #[serde(default, rename = "fullAccess")]
    pub full_access: bool,
    pub filesystem: Option<FsPerm>,
    /// The editor API (`editor:request`): "read" (open files, the active
    /// file and selection, choose files) or "edit" (also propose changes
    /// as a diff the user accepts). Separate from `fullAccess`: even an
    /// unsandboxed plugin can't drive the editor unless it asks.
    pub editor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkPerm {
    pub allowed: bool,
    pub allowed_hosts: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct FsPerm {
    pub read: Option<Vec<String>>,
    pub write: Option<Vec<String>>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Validation {
    pub ok: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// UI types this build can render: an HTML panel, or a native SwiftUI
/// panel the plugin describes with `ui:render`.
const UI_TYPES: &[&str] = &["webview", "declarative"];
const UI_PANELS: &[&str] = &["inspector"];
const WORKSPACE_ACCESS: &[&str] = &["none", "read", "readwrite"];
const EDITOR_ACCESS: &[&str] = &["none", "read", "edit"];

pub fn validate(json: &str) -> Validation {
    let manifest: Manifest = match serde_json::from_str(json) {
        Ok(m) => m,
        Err(e) => return Validation { ok: false, errors: vec![format!("invalid plugin.json: {e}")] },
    };
    let mut errors = Vec::new();

    // The name doubles as the plugin's directory, log file and IPC key.
    let name_ok = !manifest.name.is_empty()
        && manifest.name.len() <= 64
        && manifest.name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !name_ok {
        errors.push("name must be 1-64 characters of a-z, 0-9, '-' or '_'".into());
    }
    if manifest.version.trim().is_empty() {
        errors.push("version is required".into());
    }
    let runs_code = !manifest.entry.is_empty();
    if runs_code {
        if let Some(e) = relative_path_error("entry", &manifest.entry) {
            errors.push(e);
        }
    } else if manifest.ui.is_some() {
        errors.push("entry is required for a plugin with a panel or custom editor UI".into());
    } else if manifest.contributes.themes.is_empty() && manifest.contributes.languages.is_empty() {
        errors.push("entry is required unless the plugin contributes themes or languages".into());
    }
    for (i, theme) in manifest.contributes.themes.iter().enumerate() {
        let field = format!("contributes.themes[{i}]");
        let id_ok = !theme.id.is_empty() && theme.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !id_ok {
            errors.push(format!("{field}.id must be letters, digits, '-' or '_'"));
        }
        if theme.label.trim().is_empty() {
            errors.push(format!("{field}.label is required"));
        }
        if !["dark", "light"].contains(&theme.appearance.as_str()) {
            errors.push(format!("{field}.appearance must be \"dark\" or \"light\""));
        }
        if let Some(e) = relative_path_error(&format!("{field}.path"), &theme.path) {
            errors.push(e);
        }
    }
    for (i, language) in manifest.contributes.languages.iter().enumerate() {
        let field = format!("contributes.languages[{i}]");
        let id_ok = !language.id.is_empty() && language.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !id_ok {
            errors.push(format!("{field}.id must be letters, digits, '-' or '_'"));
        }
        if language.label.trim().is_empty() {
            errors.push(format!("{field}.label is required"));
        }
        if language.extensions.is_empty() && language.filenames.is_empty() {
            errors.push(format!("{field}.extensions must list at least one extension (or filenames one file name)"));
        }
        for name in &language.filenames {
            if name.trim().is_empty() || name.contains('/') || name.contains('\\') {
                errors.push(format!("{field}.filenames: \"{name}\" must be a file name, not a path"));
            }
        }
        for ext in &language.extensions {
            let ext_ok = !ext.is_empty()
                && !ext.starts_with('.')
                && ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'+' || b == b'-');
            if !ext_ok {
                errors.push(format!("{field}.extensions: \"{ext}\" must be lowercase, without a dot"));
            }
        }
        if let Some(e) = relative_path_error(&format!("{field}.path"), &language.path) {
            errors.push(e);
        }
    }
    for (i, editor) in manifest.contributes.custom_editors.iter().enumerate() {
        let field = format!("contributes.customEditors[{i}]");
        if editor.id.trim().is_empty() {
            errors.push(format!("{field}.id is required"));
        }
        if editor.extensions.is_empty() {
            errors.push(format!("{field}.extensions must list at least one extension"));
        }
        for ext in &editor.extensions {
            let ext_ok = !ext.is_empty()
                && !ext.starts_with('.')
                && ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'+' || b == b'-');
            if !ext_ok {
                errors.push(format!("{field}.extensions: \"{ext}\" must be lowercase, without a dot"));
            }
        }
        if editor.title.trim().is_empty() {
            errors.push(format!("{field}.title is required"));
        }
    }
    if let Some(ui) = &manifest.ui {
        if !UI_TYPES.contains(&ui.kind.as_str()) {
            errors.push(format!("ui.type \"{}\" is not supported (expected one of {:?})", ui.kind, UI_TYPES));
        }
        if let Some(panel) = &ui.panel {
            if !UI_PANELS.contains(&panel.as_str()) {
                errors.push(format!("ui.panel \"{panel}\" is not supported (expected one of {UI_PANELS:?})"));
            }
        }
        if ui.kind == "webview" {
            if let Some(e) = relative_path_error("ui.entry", &ui.entry) {
                errors.push(e);
            }
        }
        if ui.title.trim().is_empty() {
            errors.push("ui.title is required".into());
        }
        if let Some(e) = ui.logo.as_deref().and_then(|logo| relative_path_error("ui.logo", logo)) {
            errors.push(e);
        }
    }
    if let Some(limits) = &manifest.limits {
        if limits.memory_mb.is_some_and(|m| m == 0 || m > MAX_MEMORY_MB) {
            errors.push(format!("limits.memoryMb must be 1-{MAX_MEMORY_MB}"));
        }
        if limits.open_files.is_some_and(|n| !(16..=MAX_OPEN_FILES).contains(&n)) {
            errors.push(format!("limits.openFiles must be 16-{MAX_OPEN_FILES}"));
        }
    }
    if let Some(access) = manifest.permissions.as_ref().and_then(|p| p.workspace.as_deref()) {
        if !WORKSPACE_ACCESS.contains(&access) {
            errors.push(format!("permissions.workspace \"{access}\" is not supported (expected one of {WORKSPACE_ACCESS:?})"));
        }
    }
    if let Some(access) = manifest.permissions.as_ref().and_then(|p| p.editor.as_deref()) {
        if !EDITOR_ACCESS.contains(&access) {
            errors.push(format!("permissions.editor \"{access}\" is not supported (expected one of {EDITOR_ACCESS:?})"));
        }
    }
    Validation { ok: errors.is_empty(), errors }
}

/// Paths in a manifest must stay inside the plugin's folder.
fn relative_path_error(field: &str, path: &str) -> Option<String> {
    if path.is_empty() {
        Some(format!("{field} is required"))
    } else if path.starts_with('/') || path.split('/').any(|c| c == "..") {
        Some(format!("{field} must be a relative path inside the plugin folder"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"{
        "name": "chat-plugin", "version": "0.1.0", "entry": "chat-plugin",
        "activationEvents": ["onPanel"],
        "ui": {"type": "webview", "panel": "inspector", "entry": "ui/index.html", "title": "Chat"},
        "permissions": {"network": {"allowed": true, "allowedHosts": ["api.example.com"]}}
    }"#;

    #[test]
    fn accepts_valid_manifest() {
        assert_eq!(validate(VALID), Validation { ok: true, errors: vec![] });
    }

    #[test]
    fn rejects_bad_json() {
        let v = validate("{");
        assert!(!v.ok);
        assert!(v.errors[0].starts_with("invalid plugin.json"));
    }

    #[test]
    fn rejects_paths_outside_plugin_folder() {
        let v = validate(&VALID.replace("\"entry\": \"chat-plugin\"", "\"entry\": \"../evil\""));
        assert!(!v.ok);
        let v = validate(&VALID.replace("ui/index.html", "/etc/passwd"));
        assert!(!v.ok);
    }

    #[test]
    fn rejects_bad_name_and_unknown_ui_type() {
        let v = validate(&VALID.replace("chat-plugin\", \"version", "Chat Plugin\", \"version").replace("webview", "canvas"));
        assert_eq!(v.errors.len(), 2, "{:?}", v.errors);
    }

    #[test]
    fn full_access_and_limits_are_accepted() {
        let v = validate(r#"{"name":"claude-code","version":"1","entry":"claude-code",
            "permissions":{"fullAccess":true},
            "limits":{"memoryMb":2048,"cpuSecs":0,"idleSecs":0,"openFiles":4096}}"#);
        assert!(v.ok, "{:?}", v.errors);
    }

    #[test]
    fn editor_permission_is_read_or_edit() {
        for access in ["read", "edit"] {
            let v = validate(&format!(r#"{{"name":"p","version":"1","entry":"p","permissions":{{"editor":"{access}"}}}}"#));
            assert!(v.ok, "{access}: {:?}", v.errors);
        }
        let v = validate(r#"{"name":"p","version":"1","entry":"p","permissions":{"editor":"write"}}"#);
        assert_eq!(v.errors.len(), 1, "{:?}", v.errors);
    }

    #[test]
    fn out_of_range_limits_are_rejected() {
        let v = validate(r#"{"name":"p","version":"1","entry":"p","limits":{"memoryMb":99999,"openFiles":1}}"#);
        assert_eq!(v.errors.len(), 2, "{:?}", v.errors);
    }

    #[test]
    fn theme_only_plugin_needs_no_entry() {
        let v = validate(r#"{"name":"dracula","version":"1","contributes":{"themes":[
            {"id":"dracula","label":"Dracula","appearance":"dark","path":"themes/dracula.json"}]}}"#);
        assert!(v.ok, "{:?}", v.errors);
    }

    #[test]
    fn bad_theme_contribution_is_rejected() {
        let v = validate(r#"{"name":"t","version":"1","contributes":{"themes":[
            {"id":"a b","label":"","appearance":"sepia","path":"../x.json"}]}}"#);
        assert_eq!(v.errors.len(), 4, "{:?}", v.errors);
    }

    #[test]
    fn language_only_plugin_needs_no_entry() {
        let v = validate(r#"{"name":"language-rust","version":"1","contributes":{"languages":[
            {"id":"rust","label":"Rust","extensions":["rs"],"path":"grammars/rust.json"}]}}"#);
        assert!(v.ok, "{:?}", v.errors);
    }

    #[test]
    fn ui_logo_stays_inside_the_plugin() {
        let manifest = |logo: &str| format!(
            r#"{{"name":"t","version":"1","entry":"t","ui":{{"type":"declarative","title":"T","logo":"{logo}"}}}}"#
        );
        let ok = validate(&manifest("assets/logo.png"));
        assert!(ok.ok, "{:?}", ok.errors);
        assert!(!validate(&manifest("../logo.png")).ok);
        assert!(!validate(&manifest("/tmp/logo.png")).ok);
    }

    #[test]
    fn language_can_claim_file_names() {
        let v = validate(r#"{"name":"language-env","version":"1","contributes":{"languages":[
            {"id":"env","label":"Env","extensions":["env"],"filenames":[".env"],"path":"grammars/env.json"}]}}"#);
        assert!(v.ok, "{:?}", v.errors);
        let v = validate(r#"{"name":"t","version":"1","contributes":{"languages":[
            {"id":"env","label":"Env","filenames":[".env"],"path":"g.json"}]}}"#);
        assert!(v.ok, "file names alone are enough: {:?}", v.errors);
        let v = validate(r#"{"name":"t","version":"1","contributes":{"languages":[
            {"id":"env","label":"Env","filenames":["a/.env"],"path":"g.json"}]}}"#);
        assert!(!v.ok);
    }

    #[test]
    fn bad_language_contribution_is_rejected() {
        let v = validate(r#"{"name":"t","version":"1","contributes":{"languages":[
            {"id":"r s","label":"","extensions":[".RS",""],"path":"../x.json"}]}}"#);
        assert_eq!(v.errors.len(), 5, "{:?}", v.errors);
        let v = validate(r#"{"name":"t","version":"1","contributes":{"languages":[
            {"id":"rust","label":"Rust","extensions":[],"path":"g.json"}]}}"#);
        assert_eq!(v.errors.len(), 1, "{:?}", v.errors);
    }

    #[test]
    fn plugin_without_entry_or_contributions_is_rejected() {
        assert!(!validate(r#"{"name":"t","version":"1"}"#).ok);
    }

    #[test]
    fn workspace_permission_must_be_known() {
        let ok = validate(r#"{"name":"p","version":"1","entry":"p","permissions":{"workspace":"readwrite"}}"#);
        assert!(ok.ok, "{:?}", ok.errors);
        let bad = validate(r#"{"name":"p","version":"1","entry":"p","permissions":{"workspace":"everything"}}"#);
        assert!(!bad.ok);
    }

    #[test]
    fn declarative_ui_needs_no_entry() {
        let v = validate(r#"{"name":"native-chat","version":"1","entry":"native-chat",
            "ui":{"type":"declarative","panel":"inspector","title":"Chat"}}"#);
        assert!(v.ok, "{:?}", v.errors);
        let v = validate(r#"{"name":"web","version":"1","entry":"web",
            "ui":{"type":"webview","panel":"inspector","title":"Web"}}"#);
        assert!(!v.ok, "a webview still needs its HTML entry");
    }

    #[test]
    fn ui_is_optional() {
        let v = validate(r#"{"name":"bg","version":"1","entry":"bg"}"#);
        assert!(v.ok, "{:?}", v.errors);
    }

    #[test]
    fn custom_editor_contribution_is_accepted() {
        let v = validate(r#"{"name":"spreadsheet","version":"1","entry":"spreadsheet",
            "contributes":{"customEditors":[
                {"id":"csv-view","extensions":["csv","tsv"],"title":"CSV Viewer"},
                {"id":"xlsx-view","extensions":["xlsx","xls"],"title":"Excel Viewer"}
            ]}}"#);
        assert!(v.ok, "{:?}", v.errors);
    }

    #[test]
    fn bad_custom_editor_contribution_is_rejected() {
        let v = validate(r#"{"name":"t","version":"1","entry":"t",
            "contributes":{"customEditors":[
                {"id":"","extensions":[".CSV"],"title":""}
            ]}}"#);
        assert_eq!(v.errors.len(), 3, "{:?}", v.errors);
    }
}
