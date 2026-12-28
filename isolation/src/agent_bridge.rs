//! AI Agent Isolation Bridge:
//! - **Path A (Direct API Engines):** LLM runs on host (API key never leaves host),
//!   while [`ContainerToolExecutor`] routes `Read`, `Write`, `Edit`, `Delete`,
//!   `Search`, and `Bash` strictly into the isolated container.
//! - **Path B (CLI Engines):** [`IsolatedCliAgentSpec`] spawns `claude`/`codex`/etc.
//!   wholly inside the container pointing at the host UDS proxy with a disposable
//!   dummy token (zero real API keys in container env).
//! - **Fail-Closed Gate:** OAuth/Keychain-only host engines that cannot be proxied
//!   are explicitly rejected (`PolicyViolation`) — never silently fallen back to host!

use std::collections::HashMap;
use std::sync::Arc;

use crate::client::IsoClient;
use crate::error::{IsolationError, Result};
use crate::runtime::{ContainerId, ContainerRuntime, ExecOutput, RuntimeProvider};

/// Authentication / execution strategy for an AI engine in Isolation Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IsolatedAgentAuth {
    /// Direct API engine on host; tools execute inside the container via [`ContainerToolExecutor`].
    DirectApiHostTools,
    /// CLI engine inside container authenticating via Host UDS Proxy + disposable dummy token.
    ApiKeyViaUdsProxy,
    /// Host-bound OAuth/Keychain CLI that cannot run inside Linux container without host secrets.
    /// Always fail-closed (never silently spawned on host!).
    OAuthHostOnly,
}

/// Fail-closed check before starting any AI agent on an Isolated workspace.
pub fn ensure_engine_allowed_in_isolation(engine_name: &str, auth: IsolatedAgentAuth) -> Result<()> {
    match auth {
        IsolatedAgentAuth::DirectApiHostTools | IsolatedAgentAuth::ApiKeyViaUdsProxy => Ok(()),
        IsolatedAgentAuth::OAuthHostOnly => Err(IsolationError::PolicyViolation(format!(
            "engine `{engine_name}` uses host OAuth/Keychain credentials and cannot run safely \
             inside an isolated container (no silent host fallback). Switch to a Direct API \
             engine or API-key proxy mode."
        ))),
    }
}

/// Launch specification for spawning a CLI coding agent wholly inside an
/// isolated container behind the host UDS LLM proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedCliAgentSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

impl IsolatedCliAgentSpec {
    /// Builds `kiri/docker exec -i -w /workspace -e ... <cid> <cli_bin> <cli_args...>`.
    /// Rejects any `dummy_token` that looks like a real provider API key!
    pub fn build(
        provider: &RuntimeProvider,
        container_id: &ContainerId,
        workspace_dir: &str,
        cli_bin: &str,
        cli_args: &[String],
        proxy_loopback_port: u16,
        dummy_token: &str,
    ) -> Result<Self> {
        if looks_like_real_api_key(dummy_token) {
            return Err(IsolationError::PolicyViolation(
                "refusing to pass a real provider API key into an isolated container; use a disposable session dummy token".into(),
            ));
        }

        let mut env = HashMap::new();
        env.insert("DOCKER_HOST".into(), provider.docker_host_uri());

        let base_url = format!("http://127.0.0.1:{proxy_loopback_port}");
        let mut args = vec![
            "exec".into(),
            "-i".into(),
            "-w".into(),
            workspace_dir.to_owned(),
            "-e".into(),
            format!("ANTHROPIC_BASE_URL={base_url}"),
            "-e".into(),
            format!("OPENAI_BASE_URL={base_url}"),
            "-e".into(),
            format!("ANTHROPIC_API_KEY={dummy_token}"),
            "-e".into(),
            format!("OPENAI_API_KEY={dummy_token}"),
            "-e".into(),
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1".into(),
            container_id.as_str().to_owned(),
            cli_bin.to_owned(),
        ];
        args.extend(cli_args.iter().cloned());

        Ok(Self {
            program: provider.cli_path.to_string_lossy().into_owned(),
            args,
            env,
        })
    }
}

/// Guard against accidentally passing a real Anthropic/OpenAI/Google key into container env.
#[must_use]
pub fn looks_like_real_api_key(token: &str) -> bool {
    let t = token.trim();
    t.starts_with("sk-ant-")
        || t.starts_with("sk-proj-")
        || t.starts_with("sk-or-")
        || t.starts_with("AIza")
        || t.starts_with("ghp_")
        || t.starts_with("github_pat_")
}

/// Path A (Direct API) container tool backend: executes every file, search, and
/// shell tool call strictly inside the isolated container — never touching the host!
pub struct ContainerToolExecutor {
    runtime: Arc<dyn ContainerRuntime>,
    client: Arc<IsoClient>,
}

impl ContainerToolExecutor {
    #[must_use]
    pub fn new(runtime: Arc<dyn ContainerRuntime>, client: Arc<IsoClient>) -> Self {
        Self { runtime, client }
    }

    pub fn read_file(&self, rel_path: &str) -> Result<String> {
        self.client.read_to_string(rel_path)
    }

    pub fn write_file(&self, rel_path: &str, content: &str) -> Result<()> {
        self.client.write_file(rel_path, content.as_bytes())
    }

    pub fn edit_file(&self, rel_path: &str, old_str: &str, new_str: &str) -> Result<()> {
        let current = self.client.read_to_string(rel_path)?;
        if !current.contains(old_str) {
            return Err(IsolationError::RuntimeCommand {
                command: "edit_file".into(),
                stderr: format!("target snippet not found in `{rel_path}`"),
            });
        }
        let updated = current.replacen(old_str, new_str, 1);
        self.client.write_file(rel_path, updated.as_bytes())
    }

    pub fn delete_file(&self, rel_path: &str) -> Result<()> {
        self.client.delete_path(rel_path)
    }

    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<String>> {
        let entries = self.client.list_dir(rel_path)?;
        Ok(entries.into_iter().map(|e| e.rel_path).collect())
    }

    pub fn search(&self, query: &str, max_matches: usize) -> Result<Vec<String>> {
        let hits = self.client.search_grep(query, max_matches)?;
        Ok(hits
            .into_iter()
            .map(|m| format!("{}:{}: {}", m.rel_path, m.line, m.text))
            .collect())
    }

    /// Runs a shell command strictly inside `/workspace` of the isolated container.
    pub fn run_command(&self, command: &str) -> Result<ExecOutput> {
        self.runtime.exec(
            self.client.container_id(),
            &["/bin/sh", "-c", command],
            Some(self.client.workspace_dir()),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
    fn oauth_host_only_engine_fails_closed_without_host_fallback() {
        assert!(ensure_engine_allowed_in_isolation("direct-api", IsolatedAgentAuth::DirectApiHostTools).is_ok());
        assert!(ensure_engine_allowed_in_isolation("claude-proxy", IsolatedAgentAuth::ApiKeyViaUdsProxy).is_ok());
        let err = ensure_engine_allowed_in_isolation("claude-oauth", IsolatedAgentAuth::OAuthHostOnly).unwrap_err();
        assert!(err.to_string().contains("no silent host fallback"));
    }

    #[test]
    fn cli_agent_spec_rejects_real_api_keys_and_accepts_disposable_dummy_token() {
        let p = mock_provider();
        let cid = ContainerId("cid-ai".into());

        for real_key in ["sk-ant-api03-abc", "sk-proj-xyz", "ghp_123456", "AIzaSySecret"] {
            assert!(
                IsolatedCliAgentSpec::build(&p, &cid, "/workspace", "claude", &[], 18080, real_key).is_err(),
                "must refuse real key {real_key}"
            );
        }

        let spec = IsolatedCliAgentSpec::build(
            &p,
            &cid,
            "/workspace",
            "claude",
            &["--print".into()],
            18080,
            "korupsi-dummy-session-01",
        )
        .unwrap();
        let joined = spec.args.join(" ");
        assert!(joined.contains("ANTHROPIC_BASE_URL=http://127.0.0.1:18080"));
        assert!(joined.contains("ANTHROPIC_API_KEY=korupsi-dummy-session-01"));
        assert!(!joined.contains("sk-ant-"));
    }
}
