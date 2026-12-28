//! Container runtime abstraction & provider discovery (Kiri priority #1,
//! OrbStack, Colima, Docker Desktop, and Apple `container`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{IsolationError, Result};
use crate::policy::IsolationConfig;

/// Opaque container identifier returned by a [`ContainerRuntime`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContainerId(pub String);

impl ContainerId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Supported container/microVM backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    /// Kiri (`github.com/libracoder/kiri`) — lightweight Rust VM + Docker Engine API.
    Kiri,
    /// OrbStack on macOS.
    OrbStack,
    /// Colima on macOS/Linux.
    Colima,
    /// Docker Desktop on macOS/Windows.
    DockerDesktop,
    /// Native Linux Docker Engine (`/var/run/docker.sock`).
    DockerEngine,
    /// Apple `container` (macOS 26+ Virtualization.framework).
    AppleContainer,
}

impl RuntimeKind {
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Kiri => "Kiri",
            Self::OrbStack => "OrbStack",
            Self::Colima => "Colima",
            Self::DockerDesktop => "Docker Desktop",
            Self::DockerEngine => "Docker Engine",
            Self::AppleContainer => "Apple Container",
        }
    }

    #[must_use]
    pub const fn install_hint(self) -> &'static str {
        match self {
            Self::Kiri => "brew install --cask libracoder/kiri/kiri",
            Self::OrbStack => "brew install --cask orbstack",
            Self::Colima => "brew install colima docker",
            Self::DockerDesktop => "https://www.docker.com/products/docker-desktop/",
            Self::DockerEngine => "https://docs.docker.com/engine/install/",
            Self::AppleContainer => "https://github.com/apple/container",
        }
    }
}

/// Discovered runtime endpoint ready to instantiate a [`ContainerRuntime`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProvider {
    pub kind: RuntimeKind,
    /// Path to the Docker-compatible Unix socket (e.g. `~/.kiri/run/docker.sock`)
    /// or Windows named pipe.
    pub socket_path: PathBuf,
    /// Preferred CLI binary (`kiri` or `docker`).
    pub cli_path: PathBuf,
}

impl RuntimeProvider {
    /// Returns the `DOCKER_HOST` URI for this provider's socket.
    #[must_use]
    pub fn docker_host_uri(&self) -> String {
        let s = self.socket_path.to_string_lossy();
        if s.starts_with("unix://") || s.starts_with("npipe://") || s.starts_with("tcp://") {
            s.into_owned()
        } else if cfg!(windows) {
            format!("npipe://{s}")
        } else {
            format!("unix://{s}")
        }
    }

    /// Auto-detects the best available container runtime on this machine using
    /// Korupsi's priority order: **Kiri → OrbStack → Colima → Docker Desktop / Engine**.
    pub fn detect() -> Result<Self> {
        let home = korupsi_plugin_sdk::home_dir();
        let candidates = default_socket_candidates(home.as_deref());
        let (kind, socket_path) =
            detect_from_candidates(&candidates).ok_or(IsolationError::RuntimeNotFound)?;
        let cli_path = locate_cli(kind, home.as_deref()).ok_or(IsolationError::RuntimeNotFound)?;
        Ok(Self {
            kind,
            socket_path,
            cli_path,
        })
    }
}

/// Candidate socket paths in strict priority order:
/// Kiri → OrbStack → Colima → Docker Desktop → standard `/var/run/docker.sock`.
#[must_use]
pub fn default_socket_candidates(home: Option<&Path>) -> Vec<(RuntimeKind, PathBuf)> {
    let mut out = Vec::new();
    if cfg!(windows) {
        out.push((RuntimeKind::Kiri, PathBuf::from(r"\\.\pipe\kiri")));
        out.push((RuntimeKind::DockerDesktop, PathBuf::from(r"\\.\pipe\docker_engine")));
        return out;
    }

    // 1. Kiri (macOS ~/.kiri/run/docker.sock, Linux /run/kiri/docker.sock)
    if let Some(h) = home {
        out.push((RuntimeKind::Kiri, h.join(".kiri/run/docker.sock")));
    }
    out.push((RuntimeKind::Kiri, PathBuf::from("/run/kiri/docker.sock")));

    // 2. OrbStack (macOS)
    if let Some(h) = home {
        out.push((RuntimeKind::OrbStack, h.join(".orbstack/run/docker.sock")));
    }

    // 3. Colima
    if let Some(h) = home {
        out.push((RuntimeKind::Colima, h.join(".colima/default/docker.sock")));
    }

    // 4. Docker Desktop / standard Docker Engine
    if let Some(h) = home {
        out.push((RuntimeKind::DockerDesktop, h.join(".docker/run/docker.sock")));
    }
    let fallback_kind = if cfg!(target_os = "macos") {
        RuntimeKind::DockerDesktop
    } else {
        RuntimeKind::DockerEngine
    };
    out.push((fallback_kind, PathBuf::from("/var/run/docker.sock")));
    out
}

/// Picks the first existing socket path from `candidates` (preserving priority).
#[must_use]
pub fn detect_from_candidates(candidates: &[(RuntimeKind, PathBuf)]) -> Option<(RuntimeKind, PathBuf)> {
    candidates
        .iter()
        .find(|(_, path)| path.exists())
        .map(|(kind, path)| (*kind, path.clone()))
}

fn locate_cli(kind: RuntimeKind, home: Option<&Path>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if kind == RuntimeKind::Kiri {
        if let Some(h) = home {
            candidates.push(h.join(".kiri/bin/kiri"));
            candidates.push(h.join(".kiri/bin/docker"));
        }
        if let Some(p) = korupsi_plugin_sdk::exe::find_in_path("kiri", None) {
            candidates.push(p);
        }
    }
    if let Some(p) = korupsi_plugin_sdk::exe::find_in_path("docker", None) {
        candidates.push(p);
    }
    for extra in ["/opt/homebrew/bin/docker", "/usr/local/bin/docker", "/usr/bin/docker"] {
        candidates.push(PathBuf::from(extra));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Result of probing a live container runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub kind: RuntimeKind,
    pub server_version: String,
    pub os_arch: String,
    pub socket_path: PathBuf,
}

/// Output captured from a synchronous container exec call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ExecOutput {
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    #[must_use]
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    #[must_use]
    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Whether a container runs, and when it last started. A start time that
/// changes means something restarted it, which empties its tmpfs workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerState {
    pub running: bool,
    pub started_at: String,
}

/// Summary of a container created and labeled by Korupsi Isolation Mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedContainer {
    pub id: ContainerId,
    pub name: String,
    pub session_id: String,
    pub host_pid: Option<u32>,
    pub network: String,
    pub status: String,
}

/// Unified container/microVM runtime interface implemented by
/// [`crate::DockerCompatRuntime`] (Kiri/OrbStack/Colima/Docker) and later
/// `AppleContainerRuntime`.
pub trait ContainerRuntime: Send + Sync {
    /// Verifies that the runtime daemon is reachable and responsive.
    fn probe(&self) -> Result<RuntimeInfo>;

    /// Ensures `image` is present locally (pulling if absent).
    fn ensure_image(&self, image: &str) -> Result<()>;

    /// Creates a hardened container (stopped) and its ephemeral workspace volume.
    fn create(&self, config: &IsolationConfig) -> Result<ContainerId>;

    /// Starts a previously created container.
    fn start(&self, id: &ContainerId) -> Result<()>;

    /// Executes `argv` inside the running container and captures stdout/stderr.
    fn exec(&self, id: &ContainerId, argv: &[&str], workdir: Option<&str>) -> Result<ExecOutput>;

    /// Executes `argv` inside the running container, streaming `stdin_bytes` to stdin.
    fn exec_with_stdin(
        &self,
        id: &ContainerId,
        argv: &[&str],
        workdir: Option<&str>,
        stdin_bytes: &[u8],
    ) -> Result<ExecOutput>;

    /// Gracefully stops a running container.
    fn stop(&self, id: &ContainerId) -> Result<()>;

    /// Forcefully removes the container AND its ephemeral workspace volume.
    fn destroy(&self, id: &ContainerId, workspace_volume: Option<&str>) -> Result<()>;

    /// Lists all containers labeled `korupsi.isolation=true`.
    fn list_managed(&self) -> Result<Vec<ManagedContainer>>;

    /// `exec -i <id> <argv>` as a command to spawn with piped stdio, for a
    /// process that stays (the network bridge, an engine), in `workdir`
    /// with `env` (handed over by name, so values never show in `ps`);
    /// `None` if unsupported.
    fn exec_command(
        &self,
        _id: &ContainerId,
        _argv: &[&str],
        _workdir: Option<&str>,
        _env: &[(String, String)],
    ) -> Option<std::process::Command> {
        None
    }

    /// Whether `rel` exists in named volume `volume`.
    fn volume_has(&self, _volume: &str, _rel: &str) -> Result<bool> {
        Err(IsolationError::RuntimeCommand { command: "volume".into(), stderr: "not supported by this runtime".into() })
    }

    /// Runs `script` (`sh -c`, with `args` as `$1`…) in a throwaway trusted
    /// container with named volume `volume` at `/v`; `network` lets it
    /// download (Alpine's signed packages).
    fn run_in_volume(&self, _volume: &str, _script: &str, _args: &[&str], _network: bool) -> Result<()> {
        Err(IsolationError::RuntimeCommand { command: "volume".into(), stderr: "not supported by this runtime".into() })
    }

    /// Copies host file `src` (when given) into named volume `volume` at
    /// `rel` as an executable, then points `link` (when given) at it. Done by
    /// a throwaway trusted container with no network.
    fn fill_volume(&self, _volume: &str, _rel: &str, _src: Option<&Path>, _link: Option<&str>) -> Result<()> {
        Err(IsolationError::RuntimeCommand { command: "volume".into(), stderr: "not supported by this runtime".into() })
    }

    /// The container's state, or `None` when it no longer exists.
    fn state(&self, _id: &ContainerId) -> Result<Option<ContainerState>> {
        Err(IsolationError::RuntimeCommand {
            command: "inspect".into(),
            stderr: "not supported by this runtime".into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiri_has_highest_detection_priority_over_orbstack_colima_and_docker() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("korupsi-iso-detect-{nanos}"));
        let kiri = root.join("kiri.sock");
        let orb = root.join("orb.sock");
        let colima = root.join("colima.sock");
        let docker = root.join("docker.sock");
        std::fs::create_dir_all(&root).unwrap();
        for p in [&kiri, &orb, &colima, &docker] {
            std::fs::write(p, b"").unwrap();
        }

        let candidates = vec![
            (RuntimeKind::Kiri, kiri.clone()),
            (RuntimeKind::OrbStack, orb.clone()),
            (RuntimeKind::Colima, colima.clone()),
            (RuntimeKind::DockerDesktop, docker.clone()),
        ];
        assert_eq!(detect_from_candidates(&candidates), Some((RuntimeKind::Kiri, kiri.clone())));

        std::fs::remove_file(&kiri).unwrap();
        assert_eq!(detect_from_candidates(&candidates), Some((RuntimeKind::OrbStack, orb.clone())));

        std::fs::remove_file(&orb).unwrap();
        assert_eq!(detect_from_candidates(&candidates), Some((RuntimeKind::Colima, colima.clone())));

        std::fs::remove_file(&colima).unwrap();
        assert_eq!(
            detect_from_candidates(&candidates),
            Some((RuntimeKind::DockerDesktop, docker.clone()))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn default_candidates_list_kiri_first() {
        let candidates = default_socket_candidates(Some(Path::new("/Users/dev")));
        assert_eq!(candidates.first().map(|(k, _)| *k), Some(RuntimeKind::Kiri));
    }
}
