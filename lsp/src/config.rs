//! Which server serves which language, and where a project's root is.
//! Built-in defaults (as VS Code's popular extensions start them), changed
//! or added to by the user's `lsp.json`:
//!
//! ```json
//! { "servers": {
//!     "rust-analyzer": { "command": "/opt/ra/rust-analyzer" },
//!     "clangd": { "enabled": false },
//!     "zls": { "command": "zls", "languages": ["zig"], "extensions": ["zig"], "rootMarkers": ["build.zig"] }
//! } }
//! ```

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct ServerConfig {
    /// Its name ("rust-analyzer"), also the key in `lsp.json`.
    pub name: String,
    /// Programs to try, first found wins (`pyright` has two names).
    pub commands: Vec<String>,
    pub args: Vec<String>,
    /// LSP language ids it serves ("rust", "typescriptreact"…).
    pub languages: Vec<String>,
    /// Files whose folder is a project root (`Cargo.toml`, `go.mod`…).
    pub root_markers: Vec<String>,
    /// The outermost folder with a marker (a Cargo workspace), not the
    /// nearest (a package in a monorepo).
    pub outermost_root: bool,
    pub initialization_options: Value,
    pub enabled: bool,
    /// What to tell the user when it isn't installed.
    pub install_hint: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub servers: Vec<ServerConfig>,
    /// File extensions of languages the user added: extension → language id.
    pub extra_extensions: Vec<(String, String)>,
}

fn server(name: &str, commands: &[&str], args: &[&str], languages: &[&str], markers: &[&str], outermost: bool, hint: &str) -> ServerConfig {
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    ServerConfig {
        name: name.into(),
        commands: own(commands),
        args: own(args),
        languages: own(languages),
        root_markers: own(markers),
        outermost_root: outermost,
        initialization_options: Value::Null,
        enabled: true,
        install_hint: hint.into(),
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            servers: vec![
                server("rust-analyzer", &["rust-analyzer"], &[], &["rust"], &["Cargo.toml"], true, "rustup component add rust-analyzer"),
                server(
                    "typescript-language-server",
                    &["typescript-language-server"],
                    &["--stdio"],
                    &["typescript", "typescriptreact", "javascript", "javascriptreact"],
                    &["tsconfig.json", "jsconfig.json", "package.json"],
                    false,
                    "npm install -g typescript typescript-language-server",
                ),
                server(
                    "pyright",
                    &["basedpyright-langserver", "pyright-langserver"],
                    &["--stdio"],
                    &["python"],
                    &["pyproject.toml", "pyrightconfig.json", "setup.py", "setup.cfg", "requirements.txt"],
                    false,
                    "npm install -g pyright (or pip install basedpyright)",
                ),
                server("gopls", &["gopls"], &[], &["go"], &["go.work", "go.mod"], false, "go install golang.org/x/tools/gopls@latest"),
                server("sourcekit-lsp", &["sourcekit-lsp"], &[], &["swift"], &["Package.swift"], false, "install Xcode or a Swift toolchain"),
                server(
                    "clangd",
                    &["clangd"],
                    &[],
                    &["c", "cpp", "objective-c", "objective-cpp"],
                    &["compile_commands.json", "compile_flags.txt", ".clangd", "CMakeLists.txt", "Makefile"],
                    false,
                    "install clangd (LLVM)",
                ),
            ],
            extra_extensions: Vec::new(),
        }
    }
}

impl Config {
    /// The defaults changed by `lsp.json`'s text (bad JSON: the defaults).
    pub fn with_overrides(json: &str) -> Self {
        let mut config = Self::default();
        let Ok(v) = serde_json::from_str::<Value>(json) else { return config };
        let Some(servers) = v["servers"].as_object() else { return config };
        let strings = |v: &Value| v.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect::<Vec<_>>());
        for (name, o) in servers {
            let i = match config.servers.iter().position(|s| &s.name == name) {
                Some(i) => i,
                None => {
                    config.servers.push(server(name, &[name.as_str()], &[], &[], &[], false, ""));
                    config.servers.len() - 1
                }
            };
            let s = &mut config.servers[i];
            if let Some(c) = o["command"].as_str() {
                s.commands = vec![c.to_owned()];
            }
            if let Some(a) = strings(&o["args"]) {
                s.args = a;
            }
            if let Some(l) = strings(&o["languages"]) {
                s.languages = l;
            }
            if let Some(m) = strings(&o["rootMarkers"]) {
                s.root_markers = m;
            }
            if let Some(e) = o["enabled"].as_bool() {
                s.enabled = e;
            }
            if !o["initializationOptions"].is_null() {
                s.initialization_options = o["initializationOptions"].clone();
            }
            if let (Some(exts), Some(lang)) = (strings(&o["extensions"]), s.languages.first().cloned()) {
                config.extra_extensions.extend(exts.into_iter().map(|e| (e.trim_start_matches('.').to_ascii_lowercase(), lang.clone())));
            }
        }
        config
    }

    /// The LSP language id of a file, by its extension.
    pub fn language_of(&self, path: &Path) -> Option<String> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if let Some((_, lang)) = self.extra_extensions.iter().find(|(e, _)| *e == ext) {
            return Some(lang.clone());
        }
        Some(
            match ext.as_str() {
                "rs" => "rust",
                "ts" | "mts" | "cts" => "typescript",
                "tsx" => "typescriptreact",
                "js" | "mjs" | "cjs" => "javascript",
                "jsx" => "javascriptreact",
                "py" | "pyi" => "python",
                "go" => "go",
                "swift" => "swift",
                "c" | "h" => "c",
                "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
                "m" => "objective-c",
                "mm" => "objective-cpp",
                _ => return None,
            }
            .to_owned(),
        )
    }

    /// The server for a language, if one is configured and on.
    pub fn server_for(&self, language: &str) -> Option<&ServerConfig> {
        self.servers.iter().find(|s| s.enabled && s.languages.iter().any(|l| l == language))
    }
}

/// The project root for `file`: the folder with one of `markers` (nearest,
/// or outermost) inside `workspace`; else `workspace` when the file is in
/// it; else the file's own folder.
pub fn root_for(file: &Path, workspace: &Path, markers: &[String], outermost: bool) -> PathBuf {
    let inside = file.starts_with(workspace);
    let mut found = None;
    for dir in file.ancestors().skip(1) {
        if inside && !dir.starts_with(workspace) {
            break;
        }
        if markers.iter().any(|m| dir.join(m).exists()) {
            found = Some(dir.to_path_buf());
            if !outermost {
                break;
            }
        }
    }
    found.unwrap_or_else(|| if inside { workspace.to_path_buf() } else { file.parent().unwrap_or(file).to_path_buf() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_change_add_and_turn_off_servers() {
        let c = Config::with_overrides(
            r#"{"servers": {"clangd": {"enabled": false}, "rust-analyzer": {"command": "/x/ra"},
                 "zls": {"command": "zls", "languages": ["zig"], "extensions": [".zig"], "rootMarkers": ["build.zig"]}}}"#,
        );
        assert!(c.server_for("c").is_none());
        assert_eq!(c.server_for("rust").unwrap().commands, vec!["/x/ra"]);
        assert_eq!(c.language_of(Path::new("/a/b.zig")).as_deref(), Some("zig"));
        assert_eq!(c.server_for("zig").unwrap().root_markers, vec!["build.zig"]);
        assert_eq!(c.language_of(Path::new("/a/b.tsx")).as_deref(), Some("typescriptreact"));
        assert_eq!(Config::with_overrides("not json"), Config::default());
    }

    #[test]
    fn roots_are_found_by_markers() {
        let dir = std::env::temp_dir().join(format!("korupsi-lsp-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ws/crates/a/src")).unwrap();
        std::fs::write(dir.join("ws/Cargo.toml"), "").unwrap();
        std::fs::write(dir.join("ws/crates/a/Cargo.toml"), "").unwrap();
        let file = dir.join("ws/crates/a/src/lib.rs");
        let markers = vec!["Cargo.toml".to_owned()];
        assert_eq!(root_for(&file, &dir.join("ws"), &markers, false), dir.join("ws/crates/a"));
        assert_eq!(root_for(&file, &dir.join("ws"), &markers, true), dir.join("ws"));
        assert_eq!(root_for(&file, &dir.join("ws"), &["go.mod".to_owned()], false), dir.join("ws"), "no marker: the workspace");
        std::fs::remove_dir_all(&dir).ok();
    }
}
