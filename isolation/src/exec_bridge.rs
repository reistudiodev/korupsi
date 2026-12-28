//! Execution bridges for Isolated Terminal PTY (`exec -it`),
//! Containerized LSP (JSON-RPC stdio + bidirectional URI translation), and
//! in-container code formatters (zero host execution of `prettier.config.js`
//! or `node_modules/.bin/prettier`).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use crate::error::{IsolationError, Result};
use crate::runtime::{ContainerId, ContainerRuntime, RuntimeProvider};

/// Launch specification for an interactive PTY terminal attached to an isolated
/// container (`kiri/docker exec -it`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedTerminalSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    /// Always `true` for isolated terminals (blocks OSC 52 clipboard read & write).
    pub block_clipboard: bool,
}

impl IsolatedTerminalSpec {
    /// Builds an interactive container shell spec pinned to `provider`'s socket.
    #[must_use]
    pub fn build(provider: &RuntimeProvider, container_id: &ContainerId, workspace_dir: &str) -> Self {
        let mut env = HashMap::new();
        env.insert("DOCKER_HOST".into(), provider.docker_host_uri());
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());

        Self {
            program: provider.cli_path.to_string_lossy().into_owned(),
            args: vec![
                "exec".into(),
                "-it".into(),
                "-w".into(),
                workspace_dir.to_owned(),
                "-e".into(),
                "TERM=xterm-256color".into(),
                container_id.as_str().to_owned(),
                "/bin/sh".into(),
                "-c".into(),
                // The engines volume's programs too: `claude` (then `/login`)
                // signs in for this container.
                "PATH=\"/opt/korupsi-engines/bin:$PATH\"; export PATH; mkdir -p \"${CODEX_HOME:-/opt/korupsi/codex}\" 2>/dev/null; if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi".into(),
            ],
            env,
            block_clipboard: true,
        }
    }
}

/// Launch specification for running a language server inside an isolated
/// container over JSON-RPC stdio (`kiri/docker exec -i`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedLspSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

impl IsolatedLspSpec {
    /// Wraps `(server_cmd, server_args)` in `kiri/docker exec -i -w /workspace <cid> ...`.
    #[must_use]
    pub fn build(
        provider: &RuntimeProvider,
        container_id: &ContainerId,
        workspace_dir: &str,
        server_cmd: &str,
        server_args: &[String],
    ) -> Self {
        let mut env = HashMap::new();
        env.insert("DOCKER_HOST".into(), provider.docker_host_uri());

        let mut args = vec![
            "exec".into(),
            "-i".into(),
            "-w".into(),
            workspace_dir.to_owned(),
            container_id.as_str().to_owned(),
            server_cmd.to_owned(),
        ];
        args.extend(server_args.iter().cloned());

        Self {
            program: provider.cli_path.to_string_lossy().into_owned(),
            args,
            env,
        }
    }
}

/// Bidirectional LSP URI translator mapping between Korupsi's virtual isolated
/// URIs (`korupsi-iso://<session_id>/...`) and container `file:///workspace/...` URIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspUriTranslator {
    host_prefix: String,
    container_prefix: String,
}

impl LspUriTranslator {
    #[must_use]
    pub fn new(session_id: &str, workspace_dir: &str) -> Self {
        let clean_ws = workspace_dir.trim_end_matches('/');
        Self {
            host_prefix: format!("korupsi-iso://{session_id}"),
            container_prefix: format!("file://{clean_ws}"),
        }
    }

    /// Converts a host virtual URI (`korupsi-iso://<sid>/src/main.rs`) to a
    /// container URI (`file:///workspace/src/main.rs`).
    #[must_use]
    pub fn host_to_container(&self, uri: &str) -> String {
        if let Some(rest) = uri.strip_prefix(&self.host_prefix) {
            format!("{}{rest}", self.container_prefix)
        } else {
            uri.to_owned()
        }
    }

    /// Converts a container URI (`file:///workspace/src/main.rs`) back to a
    /// host virtual URI (`korupsi-iso://<sid>/src/main.rs`).
    #[must_use]
    pub fn container_to_host(&self, uri: &str) -> String {
        if let Some(rest) = uri.strip_prefix(&self.container_prefix) {
            format!("{}{rest}", self.host_prefix)
        } else {
            uri.to_owned()
        }
    }

    /// Recursively rewrites every URI field and `changes` map key inside an LSP
    /// JSON-RPC payload (`didOpen`, `publishDiagnostics`, `gotoDefinition`,
    /// `WorkspaceEdit`, etc.) in the requested direction.
    pub fn rewrite_json(&self, value: &mut Value, to_container: bool) {
        let convert = |s: &str| {
            if to_container {
                self.host_to_container(s)
            } else {
                self.container_to_host(s)
            }
        };
        match value {
            Value::String(s) => {
                if (to_container && s.starts_with(&self.host_prefix))
                    || (!to_container && s.starts_with(&self.container_prefix))
                {
                    *s = convert(s);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.rewrite_json(item, to_container);
                }
            }
            Value::Object(map) => {
                let keys: Vec<String> = map.keys().cloned().collect();
                for key in keys {
                    let needs_rename = (to_container && key.starts_with(&self.host_prefix))
                        || (!to_container && key.starts_with(&self.container_prefix));
                    if needs_rename {
                        if let Some(mut val) = map.remove(&key) {
                            self.rewrite_json(&mut val, to_container);
                            map.insert(convert(&key), val);
                        }
                    } else if let Some(val) = map.get_mut(&key) {
                        self.rewrite_json(val, to_container);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Formatter invocation chosen for a file extension inside an isolated container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerFormatterCmd {
    pub name: &'static str,
    pub argv: Vec<String>,
}

/// Selects the container-side formatter command for `rel_path` (running inside
/// `/workspace`, never on the host Mac).
#[must_use]
pub fn formatter_for_rel_path(rel_path: &str) -> Option<ContainerFormatterCmd> {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    let f = |name: &'static str, argv: &[&str]| ContainerFormatterCmd {
        name,
        argv: argv.iter().map(|s| (*s).to_owned()).collect(),
    };
    match ext.as_str() {
        "rs" => Some(f("rustfmt", &["rustfmt", "--edition", "2021", "--emit", "stdout", "--quiet"])),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "json" | "jsonc" | "css" | "scss" | "less"
        | "html" | "vue" | "md" | "markdown" | "yaml" | "yml" | "graphql" => Some(f(
            "Prettier",
            &[
                "sh",
                "-c",
                "if [ -x ./node_modules/.bin/prettier ]; then exec ./node_modules/.bin/prettier --stdin-filepath \"$1\"; else exec prettier --stdin-filepath \"$1\"; fi",
                "--",
                rel_path,
            ],
        )),
        "py" | "pyi" => Some(f(
            "Ruff",
            &[
                "sh",
                "-c",
                "if command -v ruff >/dev/null 2>&1; then exec ruff format --stdin-filename \"$1\" -; else exec black --quiet --stdin-filename \"$1\" -; fi",
                "--",
                rel_path,
            ],
        )),
        "go" => Some(f("gofmt", &["gofmt"])),
        _ => None,
    }
}

/// Runs the appropriate formatter **inside the container** via stdin/stdout pipe.
pub fn format_in_container(
    runtime: &dyn ContainerRuntime,
    container_id: &ContainerId,
    workspace_dir: &str,
    rel_path: &str,
    text: &str,
) -> Result<String> {
    let cmd = formatter_for_rel_path(rel_path).ok_or_else(|| {
        IsolationError::RuntimeCommand {
            command: "format".into(),
            stderr: format!("no container formatter configured for `{rel_path}`"),
        }
    })?;
    let argv: Vec<&str> = cmd.argv.iter().map(String::as_str).collect();
    let out = runtime.exec_with_stdin(container_id, &argv, Some(workspace_dir), text.as_bytes())?;
    if !out.success() {
        return Err(IsolationError::RuntimeCommand {
            command: cmd.name.into(),
            stderr: out.stderr_lossy().trim().to_owned(),
        });
    }
    String::from_utf8(out.stdout).map_err(|_| IsolationError::RuntimeCommand {
        command: cmd.name.into(),
        stderr: "formatter output was not valid UTF-8".into(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::runtime::RuntimeKind;

    fn mock_provider() -> RuntimeProvider {
        RuntimeProvider {
            kind: RuntimeKind::Kiri,
            socket_path: PathBuf::from("/Users/dev/.kiri/run/docker.sock"),
            cli_path: PathBuf::from("/Users/dev/.kiri/bin/kiri"),
        }
    }

    #[test]
    fn terminal_spec_execs_interactive_shell_with_clipboard_blocked() {
        let spec = IsolatedTerminalSpec::build(&mock_provider(), &ContainerId("cid123".into()), "/workspace");
        assert!(spec.block_clipboard);
        assert_eq!(spec.program, "/Users/dev/.kiri/bin/kiri");
        assert_eq!(spec.args[0], "exec");
        assert_eq!(spec.args[1], "-it");
        assert!(spec.args.contains(&"cid123".to_string()));
        assert_eq!(
            spec.env.get("DOCKER_HOST").map(String::as_str),
            Some("unix:///Users/dev/.kiri/run/docker.sock")
        );
    }

    #[test]
    fn lsp_spec_wraps_server_over_stdio_exec() {
        let spec = IsolatedLspSpec::build(
            &mock_provider(),
            &ContainerId("cid123".into()),
            "/workspace",
            "typescript-language-server",
            &["--stdio".into()],
        );
        assert_eq!(spec.args[0], "exec");
        assert_eq!(spec.args[1], "-i");
        assert!(spec.args.ends_with(&[
            "cid123".to_string(),
            "typescript-language-server".to_string(),
            "--stdio".to_string()
        ]));
    }

    #[test]
    fn lsp_uri_translator_round_trips_nested_json_and_workspace_edit_keys() {
        let tr = LspUriTranslator::new("sess42", "/workspace");
        assert_eq!(
            tr.host_to_container("korupsi-iso://sess42/src/my%20file.rs"),
            "file:///workspace/src/my%20file.rs"
        );
        assert_eq!(
            tr.container_to_host("file:///workspace/src/my%20file.rs"),
            "korupsi-iso://sess42/src/my%20file.rs"
        );

        let mut edit = json!({
            "changes": {
                "file:///workspace/src/main.rs": [
                    { "newText": "fixed", "range": { "start": { "line": 0, "character": 0 } } }
                ]
            },
            "uri": "file:///workspace/src/lib.rs"
        });
        tr.rewrite_json(&mut edit, false);
        assert!(edit["changes"]["korupsi-iso://sess42/src/main.rs"].is_array());
        assert_eq!(edit["uri"], "korupsi-iso://sess42/src/lib.rs");

        tr.rewrite_json(&mut edit, true);
        assert!(edit["changes"]["file:///workspace/src/main.rs"].is_array());
        assert_eq!(edit["uri"], "file:///workspace/src/lib.rs");
    }

    #[test]
    fn selects_container_formatters_by_extension() {
        assert_eq!(formatter_for_rel_path("src/main.rs").unwrap().name, "rustfmt");
        assert_eq!(formatter_for_rel_path("web/app.tsx").unwrap().name, "Prettier");
        assert_eq!(formatter_for_rel_path("scripts/tool.py").unwrap().name, "Ruff");
        assert_eq!(formatter_for_rel_path("cmd/srv.go").unwrap().name, "gofmt");
        assert!(formatter_for_rel_path("README.txt").is_none());
    }
}
