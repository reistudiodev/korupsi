//! Security policy, network profiles, resource limits, and image presets
//! for Isolation Mode.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{IsolationError, Result};

/// Container label marking every container/volume managed by Isolation Mode.
pub const LABEL_MANAGED: &str = "korupsi.isolation";
pub const LABEL_SESSION_ID: &str = "korupsi.session_id";
pub const LABEL_HOST_PID: &str = "korupsi.host_pid";
pub const LABEL_NETWORK: &str = "korupsi.network";

/// Default non-root UID:GID inside official Korupsi isolation images.
pub const DEFAULT_CONTAINER_USER: &str = "1000:1000";
pub const DEFAULT_WORKSPACE_DIR: &str = "/workspace";

/// Default domain allowlist for [`NetworkProfile::RegistryOnly`].
pub const DEFAULT_REGISTRY_ALLOWLIST: &[&str] = &[
    "registry.npmjs.org",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "pypi.org",
    "files.pythonhosted.org",
    "proxy.golang.org",
    "sum.golang.org",
    "github.com",
    "objects.githubusercontent.com",
    "codeload.githubusercontent.com",
];

/// Outbound network posture for an isolated container. Every profile runs
/// the container with `--network=none`; its connections go through the
/// host's [`crate::net_gate::NetGate`], which decides by this profile and
/// reports each one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkProfile {
    /// Nothing goes out (attempts are still reported).
    #[default]
    Offline,
    /// Each new address waits for the user's Allow or Block.
    Ask,
    /// `--network=none` plus host UDS HTTP CONNECT proxy restricted to
    /// [`IsolationConfig::egress_allowlist`] (blocks RFC1918, loopback,
    /// `host.kiri.internal`, and `host.docker.internal`).
    RegistryOnly,
    /// Full outbound network (explicit opt-in with UI warning; host sockets
    /// and capabilities remain strictly dropped).
    Open,
}

impl NetworkProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Ask => "ask",
            Self::RegistryOnly => "registry-only",
            Self::Open => "open",
        }
    }

    /// Whether the container itself MUST run with `--network=none`: always,
    /// Open included (its connections go through the gate, so they are seen).
    #[must_use]
    pub const fn uses_network_none(self) -> bool {
        true
    }
}

/// Official Korupsi-owned base images (repository `devcontainer.json` is
/// always ignored).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ImagePreset {
    #[default]
    Base,
    Node,
    Python,
    Rust,
    Fullstack,
    Custom(String),
}

impl ImagePreset {
    #[must_use]
    pub fn image_ref(&self) -> &str {
        match self {
            Self::Base => "korupsi-iso-base:latest",
            Self::Node => "korupsi-iso-node:latest",
            Self::Python => "korupsi-iso-python:latest",
            Self::Rust => "korupsi-iso-rust:latest",
            Self::Fullstack => "korupsi-iso-fullstack:latest",
            Self::Custom(name) => name.as_str(),
        }
    }
}

/// Hard resource caps protecting the host Mac against fork bombs / OOM / disk fill.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLimits {
    pub memory_mb: u64,
    pub cpus: f32,
    pub pids_limit: u32,
    pub tmpfs_mb: u64,
    pub workspace_mb: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_mb: 4096,
            cpus: 4.0,
            pids_limit: 512,
            tmpfs_mb: 512,
            workspace_mb: 2048,
        }
    }
}

impl ResourceLimits {
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            memory_mb: self.memory_mb.clamp(256, 32_768),
            cpus: self.cpus.clamp(0.5, 16.0),
            pids_limit: self.pids_limit.clamp(64, 4096),
            tmpfs_mb: self.tmpfs_mb.clamp(64, 4096),
            workspace_mb: self.workspace_mb.clamp(128, 16_384),
        }
    }
}

/// Complete configuration for creating one hardened isolated container session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolationConfig {
    pub session_id: String,
    pub image: ImagePreset,
    pub network: NetworkProfile,
    pub limits: ResourceLimits,
    pub egress_allowlist: Vec<String>,
    pub workspace_dir: String,
    pub user: String,
    /// Optional host directory containing ONLY Korupsi-managed UDS proxy sockets
    /// mounted at `/run/korupsi`. Never `$HOME`, `/`, or runtime sockets.
    pub uds_dir: Option<PathBuf>,
}

impl Default for IsolationConfig {
    fn default() -> Self {
        Self {
            session_id: generate_session_id(),
            image: ImagePreset::Base,
            network: NetworkProfile::Offline,
            limits: ResourceLimits::default(),
            egress_allowlist: DEFAULT_REGISTRY_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect(),
            workspace_dir: DEFAULT_WORKSPACE_DIR.to_owned(),
            user: DEFAULT_CONTAINER_USER.to_owned(),
            uds_dir: None,
        }
    }
}

impl IsolationConfig {
    /// Validates all non-negotiable security invariants before container creation.
    pub fn validate(&self) -> Result<()> {
        if self.session_id.trim().is_empty()
            || !self
                .session_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            return Err(IsolationError::PolicyViolation(
                "session_id must be non-empty ASCII alphanumeric, '-', or '_'".into(),
            ));
        }

        let user = self.user.trim();
        if user.is_empty()
            || user == "0"
            || user == "root"
            || user.starts_with("0:")
            || user.starts_with("root:")
        {
            return Err(IsolationError::PolicyViolation(
                "isolated containers must never run as root (UID 0)".into(),
            ));
        }

        if !self.workspace_dir.starts_with('/') || self.workspace_dir == "/" {
            return Err(IsolationError::PolicyViolation(
                "workspace_dir must be a non-root absolute path inside the container".into(),
            ));
        }

        let img = self.image.image_ref().trim();
        if img.is_empty() || img.contains(char::is_whitespace) {
            return Err(IsolationError::PolicyViolation("invalid container image reference".into()));
        }

        if let Some(uds_dir) = &self.uds_dir {
            validate_safe_uds_mount(uds_dir)?;
        }

        Ok(())
    }

    /// Deterministic container name scoped to this Korupsi session.
    #[must_use]
    pub fn container_name(&self) -> String {
        format!("korupsi-iso-{}", self.session_id)
    }

    /// Deterministic ephemeral workspace volume name scoped to this session.
    #[must_use]
    pub fn workspace_volume_name(&self) -> String {
        format!("korupsi-iso-ws-{}", self.session_id)
    }
}

/// Ensures a host UDS mount directory is never `$HOME`, `/`, or any sensitive
/// host socket path (Docker, Kiri, SSH agent).
pub fn validate_safe_uds_mount(path: &Path) -> Result<()> {
    let raw = path.to_string_lossy();
    let forbidden_substrings = [
        "docker.sock",
        "ssh-auth.sock",
        "host-services",
        ".ssh",
        ".aws",
        ".gnupg",
        ".kiri/run",
        ".orbstack/run",
    ];
    for needle in forbidden_substrings {
        if raw.contains(needle) {
            return Err(IsolationError::PolicyViolation(format!(
                "refusing forbidden host mount path containing `{needle}`"
            )));
        }
    }
    if path == Path::new("/") {
        return Err(IsolationError::PolicyViolation("refusing to mount host root `/`".into()));
    }
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        let norm_home = korupsi_plugin_sdk::dirs::canonicalize(&home).unwrap_or(home);
        let norm_path = korupsi_plugin_sdk::dirs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if norm_path == norm_home {
            return Err(IsolationError::PolicyViolation("refusing to mount host `$HOME`".into()));
        }
    }
    Ok(())
}

/// Generates a random 12-hex-char session identifier using OS CSPRNG.
#[must_use]
pub fn generate_session_id() -> String {
    let mut bytes = [0u8; 6];
    let _ = getrandom::fill(&mut bytes);
    let mut out = String::with_capacity(12);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Auto-detected project stack and its corresponding Korupsi-safe official base image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectedStack {
    pub label: &'static str,
    pub image: &'static str,
    pub marker: &'static str,
}

/// Inspects top-level marker files in `dir` (using `symlink_metadata`, never
/// executing anything or following symlinks) to select the matching container image.
#[must_use]
pub fn detect_stack_from_folder(dir: &Path) -> DetectedStack {
    let has = |name: &str| {
        dir.join(name)
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_file())
    };

    if has("pom.xml") {
        return DetectedStack {
            label: "Java (Maven)",
            image: "maven:3.9-eclipse-temurin-21-alpine",
            marker: "pom.xml",
        };
    }
    if has("build.gradle") || has("build.gradle.kts") || has("gradlew") {
        return DetectedStack {
            label: "Java / Kotlin (Gradle)",
            image: "gradle:8-jdk21-alpine",
            marker: "build.gradle",
        };
    }
    if has("Cargo.toml") {
        return DetectedStack {
            label: "Rust",
            image: "rust:alpine",
            marker: "Cargo.toml",
        };
    }
    if has("go.mod") {
        return DetectedStack {
            label: "Go",
            image: "golang:1.23-alpine",
            marker: "go.mod",
        };
    }
    if has("composer.json") || has("artisan") || has("index.php") {
        return DetectedStack {
            label: "PHP",
            image: "php:8.3-cli-alpine",
            marker: "composer.json",
        };
    }
    if has("pyproject.toml") || has("requirements.txt") || has("Pipfile") || has("manage.py") {
        return DetectedStack {
            label: "Python",
            image: "python:3.12-alpine",
            marker: "pyproject.toml",
        };
    }
    if has("package.json") || has("pnpm-lock.yaml") || has("bun.lock") || has("tsconfig.json") {
        return DetectedStack {
            label: "Node / TypeScript",
            image: "node:22-alpine",
            marker: "package.json",
        };
    }
    if has("Gemfile") {
        return DetectedStack {
            label: "Ruby",
            image: "ruby:3.3-alpine",
            marker: "Gemfile",
        };
    }

    // Check extension-based markers (*.csproj / *.sln / *.java / *.php / *.py / *.js).
    if let Ok(read) = std::fs::read_dir(dir) {
        let mut saw_java = false;
        let mut saw_php = false;
        let mut saw_py = false;
        let mut saw_js = false;
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.ends_with(".csproj") || name.ends_with(".sln") {
                return DetectedStack {
                    label: ".NET",
                    image: "mcr.microsoft.com/dotnet/sdk:8.0-alpine",
                    marker: "*.csproj",
                };
            }
            if name.ends_with(".java") {
                saw_java = true;
            } else if name.ends_with(".php") {
                saw_php = true;
            } else if name.ends_with(".py") {
                saw_py = true;
            } else if name.ends_with(".js") || name.ends_with(".ts") {
                saw_js = true;
            }
        }
        if saw_java {
            return DetectedStack {
                label: "Java",
                image: "eclipse-temurin:21-jdk-alpine",
                marker: "*.java",
            };
        }
        if saw_php {
            return DetectedStack {
                label: "PHP",
                image: "php:8.3-cli-alpine",
                marker: "*.php",
            };
        }
        if saw_py {
            return DetectedStack {
                label: "Python",
                image: "python:3.12-alpine",
                marker: "*.py",
            };
        }
        if saw_js {
            return DetectedStack {
                label: "Node / JS",
                image: "node:22-alpine",
                marker: "*.js",
            };
        }
    }

    DetectedStack {
        label: "Alpine (Fast)",
        image: "alpine:3.21",
        marker: "default",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_offline_non_root_and_valid() {
        let cfg = IsolationConfig::default();
        assert_eq!(cfg.network, NetworkProfile::Offline);
        assert!(cfg.network.uses_network_none());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn rejects_root_user_and_forbidden_mounts() {
        let mut cfg = IsolationConfig { user: "0:0".into(), ..IsolationConfig::default() };
        assert!(cfg.validate().is_err());

        cfg.user = "root".into();
        assert!(cfg.validate().is_err());

        cfg.user = "1000:1000".into();
        for bad in [
            "/var/run/docker.sock",
            "/Users/me/.kiri/run/docker.sock",
            "/run/host-services/ssh-auth.sock",
            "/",
        ] {
            cfg.uds_dir = Some(PathBuf::from(bad));
            assert!(cfg.validate().is_err(), "must reject forbidden mount {bad}");
        }
    }

    #[test]
    fn auto_detects_java_php_python_go_rust_node_ruby_dotnet_and_fallback() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("korupsi-stack-detect-{nanos}"));
        let cases = [
            ("java-mvn", "pom.xml", "maven:3.9-eclipse-temurin-21-alpine"),
            ("java-gradle", "build.gradle.kts", "gradle:8-jdk21-alpine"),
            ("php-app", "composer.json", "php:8.3-cli-alpine"),
            ("py-app", "pyproject.toml", "python:3.12-alpine"),
            ("go-app", "go.mod", "golang:1.23-alpine"),
            ("rust-app", "Cargo.toml", "rust:alpine"),
            ("node-app", "package.json", "node:22-alpine"),
            ("ruby-app", "Gemfile", "ruby:3.3-alpine"),
            ("dotnet-app", "Api.csproj", "mcr.microsoft.com/dotnet/sdk:8.0-alpine"),
            ("plain", "README.md", "alpine:3.21"),
        ];
        for (sub, marker, expected_image) in cases {
            let dir = base.join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(marker), "").unwrap();
            assert_eq!(detect_stack_from_folder(&dir).image, expected_image, "case {sub}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
