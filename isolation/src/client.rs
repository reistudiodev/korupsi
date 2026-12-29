//! Host-side client (`IsoClient`) and high-level session manager (`IsoSession`)
//! for Zero-Host-Files isolated workspaces.

use korupsi_sync::LockExt;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use crate::egress_proxy::EgressProxy;
use crate::net_gate::{BridgeHandle, NetGate};
use crate::error::{IsolationError, Result};
use crate::ingest::{ingest_into_container, validate_archive_entry_path, IngestReport, IngestSource};
use crate::policy::{IsolationConfig, NetworkProfile};
use crate::protocol::{
    base64_decode, base64_encode, parse_proc_net_tcp, FsEntry, GitStatusEntry, IsoRequest,
    IsoResponse, ListeningPort, SearchMatch, MAX_READ_BYTES,
};
use crate::runtime::{ContainerId, ContainerRuntime, ContainerState};

struct AgentPipe {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl AgentPipe {
    fn call(&mut self, req: &IsoRequest) -> Result<IsoResponse> {
        let line = serde_json::to_string(req)
            .map_err(|e| IsolationError::PolicyViolation(e.to_string()))?;
        writeln!(self.stdin, "{line}")?;
        self.stdin.flush()?;
        let mut resp_line = String::new();
        let n = self.stdout.read_line(&mut resp_line)?;
        if n == 0 {
            return Err(IsolationError::RuntimeCommand {
                command: "korupsi-iso-agent".into(),
                stderr: "agent closed stdout unexpectedly".into(),
            });
        }
        serde_json::from_str(&resp_line).map_err(|e| IsolationError::RuntimeCommand {
            command: "korupsi-iso-agent".into(),
            stderr: format!("invalid agent JSON response: {e}"),
        })
    }
}

impl Drop for AgentPipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Host client communicating with an isolated container's `/workspace` without
/// touching the host filesystem.
pub struct IsoClient {
    runtime: Option<Arc<dyn ContainerRuntime>>,
    container_id: ContainerId,
    session_id: String,
    workspace_dir: String,
    network: NetworkProfile,
    pipe: Mutex<Option<AgentPipe>>,
}

impl IsoClient {
    /// Creates a client backed by `runtime` (and optionally upgrades to a
    /// persistent `korupsi-iso-agent` pipe if present in the container).
    #[must_use]
    pub fn new(
        runtime: Arc<dyn ContainerRuntime>,
        container_id: ContainerId,
        session_id: String,
        workspace_dir: String,
        network: NetworkProfile,
    ) -> Self {
        Self {
            runtime: Some(runtime),
            container_id,
            session_id,
            workspace_dir,
            network,
            pipe: Mutex::new(None),
        }
    }

    /// Connects directly to a spawned `korupsi-iso-agent` process over stdio
    /// (used both for container `exec -i` pipes and fast local unit tests).
    pub fn from_agent_command(
        mut cmd: Command,
        container_id: ContainerId,
        session_id: String,
        workspace_dir: String,
        network: NetworkProfile,
    ) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| IsolationError::RuntimeCommand {
            command: "korupsi-iso-agent".into(),
            stderr: "missing stdin pipe".into(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| IsolationError::RuntimeCommand {
            command: "korupsi-iso-agent".into(),
            stderr: "missing stdout pipe".into(),
        })?;
        let pipe = AgentPipe {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        };
        Ok(Self {
            runtime: None,
            container_id,
            session_id,
            workspace_dir,
            network,
            pipe: Mutex::new(Some(pipe)),
        })
    }

    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    #[must_use]
    pub fn container_id(&self) -> &ContainerId {
        &self.container_id
    }

    #[must_use]
    pub fn workspace_dir(&self) -> &str {
        &self.workspace_dir
    }

    #[must_use]
    pub fn network(&self) -> NetworkProfile {
        self.network
    }

    fn validate_rel(&self, rel_path: &str) -> Result<String> {
        let trimmed = rel_path.trim();
        if trimmed.is_empty() || trimmed == "." {
            return Ok(String::new());
        }
        validate_archive_entry_path(trimmed)?;
        Ok(trimmed.replace('\\', "/"))
    }

    fn container_abs(&self, clean_rel: &str) -> String {
        if clean_rel.is_empty() {
            self.workspace_dir.clone()
        } else {
            format!("{}/{clean_rel}", self.workspace_dir.trim_end_matches('/'))
        }
    }

    fn try_pipe(&self, req: &IsoRequest) -> Result<Option<IsoResponse>> {
        let mut guard = self.pipe.locked();
        let Some(pipe) = guard.as_mut() else {
            return Ok(None);
        };
        match pipe.call(req)? {
            IsoResponse::Error { code, message } => {
                if code == "OutsideWorkspace" {
                    Err(IsolationError::PolicyViolation(format!("{code}: {message}")))
                } else {
                    Err(IsolationError::RuntimeCommand {
                        command: code,
                        stderr: message,
                    })
                }
            }
            other => Ok(Some(other)),
        }
    }

    fn runtime(&self) -> Result<&dyn ContainerRuntime> {
        self.runtime
            .as_deref()
            .ok_or_else(|| IsolationError::RuntimeCommand {
                command: "iso-client".into(),
                stderr: "no runtime attached".into(),
            })
    }

    /// Lists entries inside `rel_path` (relative to `/workspace`).
    pub fn list_dir(&self, rel_path: &str) -> Result<Vec<FsEntry>> {
        let rel = self.validate_rel(rel_path)?;
        if let Some(IsoResponse::Entries { entries }) = self.try_pipe(&IsoRequest::FsList {
            rel_path: rel.clone(),
        })? {
            return Ok(entries);
        }
        let target = self.container_abs(&rel);
        let out = self.runtime()?.exec(
            &self.container_id,
            &[
                "sh",
                "-c",
                "for f in \"$1\"/* \"$1\"/.[!.]* \"$1\"/..?*; do \
                 [ -e \"$f\" ] || continue; \
                 [ -L \"$f\" ] && continue; \
                 b=$(basename \"$f\"); \
                 case \"$b\" in .git|.DS_Store|.metadata_never_index) continue ;; esac; \
                 if [ -d \"$f\" ]; then printf 'D\\t0\\t%s\\n' \"$b\"; \
                 elif [ -f \"$f\" ]; then sz=$(wc -c < \"$f\" | tr -d ' '); printf 'F\\t%s\\t%s\\n' \"$sz\" \"$b\"; fi; \
                 done",
                "--",
                &target,
            ],
            Some(&self.workspace_dir),
        )?;
        if !out.success() {
            return Err(IsolationError::RuntimeCommand {
                command: "fs.list".into(),
                stderr: out.stderr_lossy(),
            });
        }
        let mut entries = Vec::new();
        for line in out.stdout_lossy().lines() {
            let mut parts = line.splitn(3, '\t');
            let kind = parts.next().unwrap_or_default();
            let size = parts.next().unwrap_or("0").parse::<u64>().unwrap_or(0);
            let name = parts.next().unwrap_or_default().to_owned();
            if name.is_empty() {
                continue;
            }
            let rel_path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            entries.push(FsEntry {
                name,
                rel_path,
                is_dir: kind == "D",
                size,
                ignored: false,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    /// Reads raw bytes of a file inside `/workspace` (capped at 20 MiB).
    pub fn read_file(&self, rel_path: &str) -> Result<Vec<u8>> {
        let rel = self.validate_rel(rel_path)?;
        if rel.is_empty() {
            return Err(IsolationError::PolicyViolation("cannot read workspace root as file".into()));
        }
        if let Some(IsoResponse::FileContent {
            content,
            is_base64,
            ..
        }) = self.try_pipe(&IsoRequest::FsRead {
            rel_path: rel.clone(),
        })? {
            return if is_base64 {
                base64_decode(&content)
            } else {
                Ok(content.into_bytes())
            };
        }
        let target = self.container_abs(&rel);
        let out = self.runtime()?.exec(
            &self.container_id,
            &[
                "sh",
                "-c",
                "[ -f \"$1\" ] && [ ! -L \"$1\" ] && cat \"$1\"",
                "--",
                &target,
            ],
            Some(&self.workspace_dir),
        )?;
        if !out.success() {
            return Err(IsolationError::RuntimeCommand {
                command: "fs.read".into(),
                stderr: out.stderr_lossy(),
            });
        }
        if out.stdout.len() > MAX_READ_BYTES {
            return Err(IsolationError::PolicyViolation(format!(
                "file exceeds {MAX_READ_BYTES} bytes limit"
            )));
        }
        Ok(out.stdout)
    }

    /// Reads a UTF-8 text file inside `/workspace`.
    pub fn read_to_string(&self, rel_path: &str) -> Result<String> {
        let bytes = self.read_file(rel_path)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Writes `bytes` to `rel_path` inside `/workspace` (creating parent dirs).
    pub fn write_file(&self, rel_path: &str, bytes: &[u8]) -> Result<()> {
        let rel = self.validate_rel(rel_path)?;
        if rel.is_empty() {
            return Err(IsolationError::PolicyViolation("cannot write to workspace root".into()));
        }
        let (content, is_base64) = match std::str::from_utf8(bytes) {
            Ok(s) => (s.to_owned(), false),
            Err(_) => (base64_encode(bytes), true),
        };
        if let Some(IsoResponse::Ok) = self.try_pipe(&IsoRequest::FsWrite {
            rel_path: rel.clone(),
            content,
            is_base64,
        })? {
            return Ok(());
        }
        let target = self.container_abs(&rel);
        let out = self.runtime()?.exec_with_stdin(
            &self.container_id,
            &[
                "sh",
                "-c",
                "mkdir -p \"$(dirname \"$1\")\" && cat > \"$1\"",
                "--",
                &target,
            ],
            Some(&self.workspace_dir),
            bytes,
        )?;
        if !out.success() {
            return Err(IsolationError::RuntimeCommand {
                command: "fs.write".into(),
                stderr: out.stderr_lossy(),
            });
        }
        Ok(())
    }

    /// Deletes a file or directory inside `/workspace`.
    pub fn delete_path(&self, rel_path: &str) -> Result<()> {
        let rel = self.validate_rel(rel_path)?;
        if rel.is_empty() {
            return Err(IsolationError::PolicyViolation("cannot delete workspace root".into()));
        }
        if let Some(IsoResponse::Ok) = self.try_pipe(&IsoRequest::FsDelete {
            rel_path: rel.clone(),
        })? {
            return Ok(());
        }
        let target = self.container_abs(&rel);
        let out = self.runtime()?.exec(
            &self.container_id,
            &["rm", "-rf", "--", &target],
            Some(&self.workspace_dir),
        )?;
        if !out.success() {
            return Err(IsolationError::RuntimeCommand {
                command: "fs.delete".into(),
                stderr: out.stderr_lossy(),
            });
        }
        Ok(())
    }

    /// Searches files inside `/workspace` for `query`.
    pub fn search_grep(&self, query: &str, max_matches: usize) -> Result<Vec<SearchMatch>> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(IsoResponse::Matches { matches }) = self.try_pipe(&IsoRequest::SearchGrep {
            query: query.to_owned(),
            max_matches,
        })? {
            return Ok(matches);
        }
        let out = self.runtime()?.exec(
            &self.container_id,
            &["grep", "-rnI", "-F", "--", query, "."],
            Some(&self.workspace_dir),
        )?;
        let mut matches = Vec::new();
        for line in out.stdout_lossy().lines() {
            let mut parts = line.splitn(3, ':');
            let raw_path = parts.next().unwrap_or_default().trim_start_matches("./");
            if raw_path.is_empty()
                || raw_path.starts_with(".git/")
                || raw_path.starts_with("node_modules/")
                || raw_path.starts_with("target/")
            {
                continue;
            }
            let line_no = parts.next().unwrap_or("1").parse::<usize>().unwrap_or(1);
            let text = parts.next().unwrap_or_default().to_owned();
            matches.push(SearchMatch {
                rel_path: raw_path.to_owned(),
                line: line_no,
                column: 1,
                text,
            });
            if matches.len() >= max_matches {
                break;
            }
        }
        Ok(matches)
    }

    /// Runs `git status --porcelain` safely inside the container.
    pub fn git_status(&self) -> Result<Vec<GitStatusEntry>> {
        if let Some(IsoResponse::GitStatus { entries }) = self.try_pipe(&IsoRequest::GitStatus)? {
            return Ok(entries);
        }
        let out = self.runtime()?.exec(
            &self.container_id,
            &[
                crate::engines::GIT_IN_CONTAINER,
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain",
            ],
            Some(&self.workspace_dir),
        )?;
        if !out.success() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for line in out.stdout_lossy().lines() {
            if line.len() < 4 {
                continue;
            }
            let mut chars = line.chars();
            let index = chars.next().unwrap_or(' ');
            let worktree = chars.next().unwrap_or(' ');
            entries.push(GitStatusEntry {
                rel_path: line[3..].trim().to_owned(),
                index,
                worktree,
            });
        }
        Ok(entries)
    }

    /// `rel_path` as the last commit has it (`git show HEAD:<path>`), safely
    /// inside the container; `None` when it isn't in it (new, untracked, or
    /// no git there).
    pub fn git_head_text(&self, rel_path: &str) -> Result<Option<String>> {
        validate_archive_entry_path(rel_path)?;
        let spec = format!("HEAD:{rel_path}");
        let out = self.runtime()?.exec(
            &self.container_id,
            &[crate::engines::GIT_IN_CONTAINER, "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "show", &spec],
            Some(&self.workspace_dir),
        )?;
        Ok(out.success().then(|| out.stdout_lossy()))
    }

    /// Runs `git diff` safely inside the container.
    pub fn git_diff(&self, staged: bool) -> Result<String> {
        if let Some(IsoResponse::GitDiff { diff }) = self.try_pipe(&IsoRequest::GitDiff { staged })? {
            return Ok(diff);
        }
        let mut argv = vec![
            crate::engines::GIT_IN_CONTAINER,
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "diff",
            "--no-ext-diff",
        ];
        if staged {
            argv.push("--cached");
        }
        let out = self
            .runtime()?
            .exec(&self.container_id, &argv, Some(&self.workspace_dir))?;
        Ok(out.stdout_lossy())
    }

    /// Discovers TCP listening ports inside the container via `/proc/net/tcp*`.
    pub fn listening_ports(&self) -> Result<Vec<ListeningPort>> {
        if let Some(IsoResponse::ListeningPorts { ports }) =
            self.try_pipe(&IsoRequest::NetListeningPorts)?
        {
            return Ok(ports);
        }
        let mut ports = Vec::new();
        if let Ok(v4) = self.runtime()?.exec(&self.container_id, &["cat", "/proc/net/tcp"], None) {
            if v4.success() {
                ports.extend(parse_proc_net_tcp(&v4.stdout_lossy(), false));
            }
        }
        if let Ok(v6) = self.runtime()?.exec(&self.container_id, &["cat", "/proc/net/tcp6"], None) {
            if v6.success() {
                ports.extend(parse_proc_net_tcp(&v6.stdout_lossy(), true));
            }
        }
        ports.sort_by_key(|p| p.port);
        Ok(ports)
    }
}

/// Complete managed isolated session owning the container, optional UDS egress
/// proxy, and Zero-Host-Files [`IsoClient`]. Automatically destroys resources on
/// [`Self::destroy`] or [`Drop`].
pub struct IsoSession {
    runtime: Arc<dyn ContainerRuntime>,
    config: IsolationConfig,
    container_id: ContainerId,
    client: Arc<IsoClient>,
    _egress_proxy: Option<EgressProxy>,
    uds_dir: Option<PathBuf>,
    destroyed: bool,
    /// When the container started, as its workspace was filled.
    started_at: Option<String>,
    /// The network bridge, while the session lives.
    network: Option<BridgeHandle>,
}

impl IsoSession {
    /// Launches a hardened isolated container, optionally starts the UDS egress
    /// proxy (for [`NetworkProfile::RegistryOnly`]), and ingests `source`.
    pub fn launch(
        runtime: Arc<dyn ContainerRuntime>,
        mut config: IsolationConfig,
        source: Option<&IngestSource>,
    ) -> Result<(Self, IngestReport)> {
        // No host socket goes in: a Unix socket bound into the container
        // doesn't cross Kiri's VM (ENOTSUP). The network is the bridge's
        // stdio instead (`start_network`).
        let egress_proxy: Option<EgressProxy> = None;
        let uds_dir: Option<PathBuf> = None;
        config.uds_dir = None;

        let container_id = runtime.create(&config)?;
        if let Err(e) = runtime.start(&container_id) {
            let _ = runtime.destroy(&container_id, Some(&config.workspace_volume_name()));
            return Err(e);
        }


        let report = if let Some(src) = source {
            match ingest_into_container(runtime.as_ref(), &container_id, &config.workspace_dir, src)
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = runtime.destroy(&container_id, Some(&config.workspace_volume_name()));
                    return Err(e);
                }
            }
        } else {
            IngestReport::default()
        };

        let client = Arc::new(IsoClient::new(
            runtime.clone(),
            container_id.clone(),
            config.session_id.clone(),
            config.workspace_dir.clone(),
            config.network,
        ));
        // The start time the workspace was filled at: a later one means a restart emptied it.
        let started_at = runtime.state(&container_id).ok().flatten().map(|s| s.started_at);

        Ok((
            Self {
                runtime,
                config,
                container_id,
                client,
                _egress_proxy: egress_proxy,
                uds_dir,
                destroyed: false,
                started_at,
                network: None,
            },
            report,
        ))
    }

    /// What [`SessionWatch::check`] needs, to run off the UI thread.
    #[must_use]
    pub fn watch(&self) -> SessionWatch {
        SessionWatch {
            runtime: self.runtime.clone(),
            container_id: self.container_id.clone(),
            workspace_dir: self.config.workspace_dir.clone(),
            started_at: self.started_at.clone(),
        }
    }

    /// Puts the network bridge (`bridge`: its Linux binary) into the container
    /// and serves its connections through `gate` until the session ends.
    /// Without it the container has no network at all.
    pub fn start_network(&mut self, gate: &Arc<NetGate>, bridge: Vec<u8>) {
        self.network = Some(gate.serve(self.runtime.clone(), self.container_id.clone(), bridge));
    }

    /// Waits (up to `timeout`) until the network bridge listens inside the
    /// container (`127.0.0.1:18081`, port `46A1` in `/proc/net/tcp`).
    #[must_use]
    pub fn wait_for_network(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let probe = ["sh", "-c", "grep -qi ':46A1 ' /proc/net/tcp /proc/net/tcp6 2>/dev/null"];
        while std::time::Instant::now() < deadline {
            if self.runtime.exec(&self.container_id, &probe, None).is_ok_and(|o| o.success()) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        false
    }

    /// Copies `source` into the workspace of the running container: for a
    /// Git URL, after [`Self::start_network`] (the clone needs it).
    pub fn ingest(&self, source: &IngestSource) -> Result<IngestReport> {
        ingest_into_container(self.runtime.as_ref(), &self.container_id, &self.config.workspace_dir, source)
    }

    /// Records the start time after [`SessionWatch::refill`] filled the workspace again.
    pub fn set_started_at(&mut self, started_at: Option<String>) {
        self.started_at = started_at;
    }

    #[must_use]
    pub fn client(&self) -> Arc<IsoClient> {
        self.client.clone()
    }

    #[must_use]
    pub fn config(&self) -> &IsolationConfig {
        &self.config
    }

    #[must_use]
    pub fn container_id(&self) -> &ContainerId {
        &self.container_id
    }

    /// Formats `text` for `rel_path` inside the isolated container (never on host).
    pub fn format_file(&self, rel_path: &str, text: &str) -> Result<String> {
        crate::exec_bridge::format_in_container(
            self.runtime.as_ref(),
            &self.container_id,
            &self.config.workspace_dir,
            rel_path,
            text,
        )
    }

    /// Returns a [`crate::ContainerToolExecutor`] for Direct API engines so
    /// every tool call (`Read`/`Write`/`Edit`/`Delete`/`Search`/`Bash`) runs
    /// strictly inside the isolated container.
    #[must_use]
    pub fn tool_executor(&self) -> Arc<crate::agent_bridge::ContainerToolExecutor> {
        Arc::new(crate::agent_bridge::ContainerToolExecutor::new(
            self.runtime.clone(),
            self.client.clone(),
        ))
    }

    /// Explicitly destroys the container, ephemeral workspace, and UDS sockets.
    pub fn destroy(mut self) -> Result<()> {
        self.cleanup();
        Ok(())
    }

    fn cleanup(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        let _ = self
            .runtime
            .destroy(&self.container_id, Some(&self.config.workspace_volume_name()));
        self.network = None;
        self._egress_proxy = None;
        if let Some(dir) = self.uds_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// How a session's container is doing, seen from outside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionHealth {
    /// Running since the workspace was filled.
    Fine,
    /// Restarted outside Korupsi: running again, its workspace volume kept
    /// (what was started in it, and the network bridge, start again).
    Restarted,
    /// Stopped outside Korupsi.
    Stopped,
    /// Removed outside Korupsi.
    Gone,
    /// The runtime didn't answer (asleep, busy): try again later.
    Unknown,
}

/// A session's container, its runtime and the start time its workspace was
/// filled at: checks it and fills it again, off the UI thread.
#[derive(Clone)]
pub struct SessionWatch {
    runtime: Arc<dyn ContainerRuntime>,
    container_id: ContainerId,
    workspace_dir: String,
    started_at: Option<String>,
}

impl SessionWatch {
    /// Compares the container's state with the one the workspace was filled in.
    #[must_use]
    pub fn check(&self) -> SessionHealth {
        match self.runtime.state(&self.container_id) {
            Ok(None) => SessionHealth::Gone,
            Ok(Some(state)) => health(&state, self.started_at.as_deref()),
            Err(_) => SessionHealth::Unknown,
        }
    }

    /// Starts the container if it stopped, and copies `source` in again only
    /// when the workspace is empty (its volume keeps the files otherwise: the
    /// user's changes stay). Returns the new start time, for
    /// [`IsoSession::set_started_at`].
    pub fn refill(&self, source: &IngestSource) -> Result<(IngestReport, Option<String>)> {
        let running = self.runtime.state(&self.container_id)?.is_some_and(|s| s.running);
        if !running {
            self.runtime.start(&self.container_id)?;
        }
        let listing = self.runtime.exec(&self.container_id, &["ls", "-A", &self.workspace_dir], None)?;
        let report = if listing.stdout_lossy().trim().is_empty() {
            ingest_into_container(self.runtime.as_ref(), &self.container_id, &self.workspace_dir, source)?
        } else {
            IngestReport::default()
        };
        Ok((report, self.started_at()))
    }

    /// When the container last started (`None` if unknown).
    #[must_use]
    pub fn started_at(&self) -> Option<String> {
        self.runtime.state(&self.container_id).ok().flatten().map(|s| s.started_at)
    }
}

fn health(state: &ContainerState, filled_at: Option<&str>) -> SessionHealth {
    if !state.running {
        SessionHealth::Stopped
    } else if filled_at.is_some_and(|at| at != state.started_at) {
        SessionHealth::Restarted
    } else {
        SessionHealth::Fine
    }
}

impl Drop for IsoSession {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(running: bool, at: &str) -> ContainerState {
        ContainerState { running, started_at: at.into() }
    }

    #[test]
    fn a_new_start_time_means_a_restart() {
        let filled = Some("2026-12-19T17:27:09Z");
        assert_eq!(health(&state(true, "2026-12-19T17:27:09Z"), filled), SessionHealth::Fine);
        assert_eq!(health(&state(true, "2026-12-19T17:28:18Z"), filled), SessionHealth::Restarted);
        assert_eq!(health(&state(false, "2026-12-19T17:27:09Z"), filled), SessionHealth::Stopped);
        // A runtime that couldn't say when it started: only a stop shows.
        assert_eq!(health(&state(true, "2026-12-19T17:28:18Z"), None), SessionHealth::Fine);
    }
}
