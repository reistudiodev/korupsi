//! Chat engines inside an isolated container, so their shell, their files
//! and their temp folder are the container's and never this Mac's.
//!
//! Engine programs live in one named volume, [`ENGINES_VOLUME`], filled on
//! this Mac by a throwaway trusted container and mounted read-only at
//! [`ENGINES_DIR`] in every isolated container: the code under test can run
//! them but never replace them. [`ensure_claude`] puts Claude Code's Linux
//! build there (downloaded from Anthropic, checked against its manifest);
//! [`rehost`] turns the command an engine would run here into the same
//! command run inside the container with `docker exec`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::error::{IsolationError, Result};
use crate::runtime::{ContainerId, ContainerRuntime};

/// The named volume engine programs are kept in.
pub const ENGINES_VOLUME: &str = "korupsi-engines";
/// Where every isolated container sees it (read-only).
pub const ENGINES_DIR: &str = "/opt/korupsi-engines";
/// Claude Code inside the container.
pub const CLAUDE_IN_CONTAINER: &str = "/opt/korupsi-engines/bin/claude";

/// Where Claude Code's builds come from (as its own `install.sh`).
const CLAUDE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";

/// The hosts Claude Code talks to: its API and its sign-in.
pub const CLAUDE_HOSTS: &[&str] = &["api.anthropic.com", "claude.ai", "console.anthropic.com", "platform.claude.com"];

/// git inside the container (Alpine's own build, from the engines volume):
/// the preset images have none, and Git URL sources, diffs against the last
/// commit and the engines all need it.
pub const GIT_IN_CONTAINER: &str = "/opt/korupsi-engines/bin/git";
/// The Alpine release git's packages come from (and the helper image's).
const GIT_ALPINE: &str = "alpine-3.21";

/// The Node.js an npm engine runs on (Alpine's own build).
const NODE_ALPINE: &str = "alpine-3.21";

/// An ACP engine that comes as an npm package: put into the engines volume
/// with npm (its official package) and run on the volume's Node.js.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NpmEngine {
    /// The ACP preset (`agent_runtime::acp::ACP_PRESETS`).
    pub id: &'static str,
    pub package: &'static str,
    pub binary: &'static str,
}

/// The ACP engines that run inside the container (their install hints say
/// `npm i -g <package>`).
pub const NPM_ENGINES: &[NpmEngine] = &[
    NpmEngine { id: "opencode", package: "opencode-ai", binary: "opencode" },
    NpmEngine { id: "gemini", package: "@google/gemini-cli", binary: "gemini" },
    NpmEngine { id: "copilot", package: "@github/copilot", binary: "copilot" },
    NpmEngine { id: "qwen", package: "@qwen-code/qwen-code", binary: "qwen" },
    NpmEngine { id: "cline", package: "cline", binary: "cline" },
    NpmEngine { id: "omp", package: "omp-cli", binary: "omp" },
];

/// The npm engine for ACP preset `id`, when it runs inside the container.
#[must_use]
pub fn npm_engine(id: &str) -> Option<&'static NpmEngine> {
    NPM_ENGINES.iter().find(|e| e.id == id)
}

/// Where an engine's program is inside the container.
#[must_use]
pub fn engine_in_container(binary: &str) -> String {
    format!("{ENGINES_DIR}/bin/{binary}")
}

/// Codex inside the container.
pub const CODEX_IN_CONTAINER: &str = "/opt/korupsi-engines/bin/codex";
/// Codex's state (sign-in, sessions): writable, outside `/tmp` (which
/// Codex refuses) and outside the workspace.
pub const CODEX_HOME: &str = "/opt/korupsi/codex";
/// Where Codex's builds come from (the files `npm i -g @openai/codex` installs).
const CODEX_RELEASES: &str = "https://api.github.com/repos/openai/codex/releases/latest";
/// The hosts Codex talks to: the API, ChatGPT sign-in's backend, the sign-in.
pub const CODEX_HOSTS: &[&str] = &["api.openai.com", "chatgpt.com", "auth.openai.com"];

/// Puts Claude Code's latest Linux build into the engines volume (when it
/// isn't there yet) and points `bin/claude` at it. `os_arch` is the
/// runtime's (`linux/aarch64`); `cache` keeps the download on this Mac.
/// Returns the version.
pub fn ensure_claude(runtime: &dyn ContainerRuntime, os_arch: &str, cache: &Path) -> Result<String> {
    let platform = if os_arch.contains("aarch64") || os_arch.contains("arm64") { "linux-arm64-musl" } else { "linux-x64-musl" };
    let version = String::from_utf8_lossy(&fetch(&format!("{CLAUDE_RELEASES}/latest"))?).trim().to_owned();
    if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(IsolationError::RuntimeCommand { command: "claude version".into(), stderr: format!("unexpected answer `{version}`") });
    }
    let rel = format!("claude/{version}/{platform}/claude");
    if runtime.volume_has(ENGINES_VOLUME, &rel)? {
        runtime.fill_volume(ENGINES_VOLUME, &rel, None, Some("bin/claude"))?;
        return Ok(version);
    }
    let manifest: serde_json::Value = serde_json::from_slice(&fetch(&format!("{CLAUDE_RELEASES}/{version}/manifest.json"))?)
        .map_err(|e| IsolationError::RuntimeCommand { command: "claude manifest".into(), stderr: e.to_string() })?;
    let expected = manifest["platforms"][platform]["checksum"].as_str().unwrap_or_default().to_ascii_lowercase();
    if expected.len() != 64 {
        return Err(IsolationError::RuntimeCommand { command: "claude manifest".into(), stderr: format!("no checksum for {platform}") });
    }
    let file = cache.join("claude").join(&version).join(platform).join("claude");
    if sha256_file(&file).ok().as_deref() != Some(expected.as_str()) {
        std::fs::create_dir_all(file.parent().unwrap_or(cache))?;
        let part = file.with_extension("part");
        download(&format!("{CLAUDE_RELEASES}/{version}/{platform}/claude"), &part)?;
        let got = sha256_file(&part)?;
        if got != expected {
            let _ = std::fs::remove_file(&part);
            return Err(IsolationError::PolicyViolation(format!("Claude Code download failed its checksum ({got} ≠ {expected})")));
        }
        std::fs::rename(&part, &file)?;
    }
    runtime.fill_volume(ENGINES_VOLUME, &rel, Some(&file), Some("bin/claude"))?;
    Ok(version)
}

/// Puts Codex's latest official Linux build (`codex-<arch>-unknown-linux-musl`
/// from its GitHub release, checked against the release's SHA-256 digest)
/// into the engines volume and points `bin/codex` at it. Returns the version.
pub fn ensure_codex(runtime: &dyn ContainerRuntime, os_arch: &str, cache: &Path) -> Result<String> {
    let arch = if os_arch.contains("aarch64") || os_arch.contains("arm64") { "aarch64" } else { "x86_64" };
    let release: serde_json::Value = serde_json::from_slice(&fetch(CODEX_RELEASES)?)
        .map_err(|e| IsolationError::RuntimeCommand { command: "codex release".into(), stderr: e.to_string() })?;
    let tag = release["tag_name"].as_str().unwrap_or_default().to_owned();
    if tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
        return Err(IsolationError::RuntimeCommand { command: "codex release".into(), stderr: format!("unexpected tag `{tag}`") });
    }
    let name = format!("codex-{arch}-unknown-linux-musl");
    let rel = format!("codex/{tag}/{arch}/codex");
    if runtime.volume_has(ENGINES_VOLUME, &rel)? {
        runtime.fill_volume(ENGINES_VOLUME, &rel, None, Some("bin/codex"))?;
        return Ok(tag);
    }
    let asset = release["assets"].as_array().and_then(|a| a.iter().find(|x| x["name"] == format!("{name}.tar.gz").as_str()));
    let (Some(url), Some(expected)) = (
        asset.and_then(|a| a["browser_download_url"].as_str()),
        asset.and_then(|a| a["digest"].as_str()).and_then(|d| d.strip_prefix("sha256:")),
    ) else {
        return Err(IsolationError::RuntimeCommand { command: "codex release".into(), stderr: format!("no {name}.tar.gz with a digest in {tag}") });
    };
    let dir = cache.join("codex").join(&tag).join(arch);
    let file = dir.join("codex");
    // Only a verified download is ever unpacked into `dir`.
    if !file.is_file() {
        std::fs::create_dir_all(&dir)?;
        let tarball = dir.join("codex.tar.gz.part");
        download(url, &tarball)?;
        let got = sha256_file(&tarball)?;
        if got != expected.to_ascii_lowercase() {
            let _ = std::fs::remove_file(&tarball);
            return Err(IsolationError::PolicyViolation(format!("Codex download failed its checksum ({got} ≠ {expected})")));
        }
        let out = Command::new("tar").arg("-xzf").arg(&tarball).arg("-C").arg(&dir).arg(&name).output()?;
        let _ = std::fs::remove_file(&tarball);
        if !out.status.success() {
            return Err(IsolationError::RuntimeCommand { command: "tar codex".into(), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
        }
        std::fs::rename(dir.join(&name), &file)?;
    }
    runtime.fill_volume(ENGINES_VOLUME, &rel, Some(&file), Some("bin/codex"))?;
    Ok(tag)
}

/// Antigravity's `agy` inside the container.
pub const AGY_IN_CONTAINER: &str = "/opt/korupsi-engines/bin/agy";
/// Where agy's releases are (as Makelar's own copy, `agyInstall` in its
/// plugin.json).
const AGY_RELEASES: &str = "https://storage.googleapis.com/antigravity-public/antigravity-cli";
/// The agy release Makelar is tested with, and its musl builds' SHA-512
/// (the same as `agyInstall` in plugins/makelar-code/plugin.json).
pub const AGY_BUILD: &str = "1.5.20-6722198040346624";
const AGY_SHA512: &[(&str, &str, &str)] = &[
    (
        "aarch64",
        "linux-arm-musl/cli_linux_arm64_musl.tar.gz",
        "f474818339e97175d43f31a543bd700f5614ca1b6dfae7794677ecbcd2ab355a2ac1baef9e4294e11f1af33dc219d0d83cd88738d36201c3b5e8ee25c520c645",
    ),
    (
        "x86_64",
        "linux-x64-musl/cli_linux_x64_musl.tar.gz",
        "0d25dec7e1dc0cb27ad18bafcf9ed49a8989f6c5d2449e39f41ea68ec174aaeb841ca8d1164c7615a1fd390bd629f35963d27ff1f9008c31aef85052d4b69b33",
    ),
];
/// The hosts agy talks to: Google's sign-in, its models and its own site.
pub const AGY_HOSTS: &[&str] = &[
    "accounts.google.com",
    "oauth2.googleapis.com",
    "www.googleapis.com",
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "generativelanguage.googleapis.com",
    "antigravity.google",
];

/// Puts Antigravity's tested Linux build ([`AGY_BUILD`], checked against
/// its SHA-512) into the engines volume and points `bin/agy` at it.
/// Returns the version.
pub fn ensure_agy(runtime: &dyn ContainerRuntime, os_arch: &str, cache: &Path) -> Result<String> {
    use sha2::Sha512;
    let arch = if os_arch.contains("aarch64") || os_arch.contains("arm64") { "aarch64" } else { "x86_64" };
    let (_, path, expected) = AGY_SHA512.iter().find(|(a, ..)| *a == arch).copied().unwrap_or(AGY_SHA512[1]);
    let version = AGY_BUILD.split('-').next().unwrap_or(AGY_BUILD).to_owned();
    let rel = format!("agy/{AGY_BUILD}/{arch}/agy");
    if runtime.volume_has(ENGINES_VOLUME, &rel)? {
        runtime.fill_volume(ENGINES_VOLUME, &rel, None, Some("bin/agy"))?;
        return Ok(version);
    }
    let dir = cache.join("agy").join(AGY_BUILD).join(arch);
    let file = dir.join("agy");
    // Only a verified download is ever unpacked into `dir`.
    if !file.is_file() {
        std::fs::create_dir_all(&dir)?;
        let tarball = dir.join("agy.tar.gz.part");
        download(&format!("{AGY_RELEASES}/{AGY_BUILD}/{path}"), &tarball)?;
        let mut hasher = Sha512::new();
        hasher.update(std::fs::read(&tarball)?);
        let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != expected {
            let _ = std::fs::remove_file(&tarball);
            return Err(IsolationError::PolicyViolation("Antigravity download failed its checksum".into()));
        }
        let out = Command::new("tar").arg("-xzf").arg(&tarball).arg("-C").arg(&dir).arg("antigravity").output()?;
        let _ = std::fs::remove_file(&tarball);
        if !out.status.success() {
            return Err(IsolationError::RuntimeCommand { command: "tar agy".into(), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
        }
        std::fs::rename(dir.join("antigravity"), &file)?;
    }
    runtime.fill_volume(ENGINES_VOLUME, &rel, Some(&file), Some("bin/agy"))?;
    Ok(version)
}

/// Puts git into the engines volume (once): Alpine's signed `git` package
/// and what it needs, installed by `apk` in a throwaway trusted container
/// into a root of its own, with `bin/git` running it on those libraries.
pub fn ensure_git(runtime: &dyn ContainerRuntime) -> Result<String> {
    let root = format!("git/{GIT_ALPINE}/root");
    if !runtime.volume_has(ENGINES_VOLUME, &format!("{root}/usr/bin/git"))? {
        let script = "set -e; rm -rf \"/v/$1.part\"; mkdir -p \"/v/$1.part\"; \
            apk add --quiet --no-cache --root \"/v/$1.part\" --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories git ca-certificates-bundle; \
            rm -rf \"/v/$1\"; mv \"/v/$1.part\" \"/v/$1\"";
        runtime.run_in_volume(ENGINES_VOLUME, script, &[&root], true)?;
    }
    let r = format!("{ENGINES_DIR}/{root}");
    let wrapper = format!(
        "#!/bin/sh\n# git from the engines volume, on its own libraries (Korupsi Isolation Mode).\nR={r}\nexport GIT_EXEC_PATH=\"$R/usr/libexec/git-core\" GIT_TEMPLATE_DIR=\"$R/usr/share/git-core/templates\" GIT_SSL_CAINFO=\"${{GIT_SSL_CAINFO:-$R/etc/ssl/certs/ca-certificates.crt}}\" LD_LIBRARY_PATH=\"$R/usr/lib:$R/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\nexec \"$R/usr/bin/git\" \"$@\"\n"
    );
    let tmp = std::env::temp_dir().join(format!("korupsi-git-wrapper-{}", std::process::id()));
    std::fs::write(&tmp, wrapper)?;
    let filled = runtime.fill_volume(ENGINES_VOLUME, &format!("git/{GIT_ALPINE}/git"), Some(&tmp), Some("bin/git"));
    let _ = std::fs::remove_file(&tmp);
    filled?;
    Ok(GIT_ALPINE.to_owned())
}

/// Puts GNU bash into the engines volume (once): Alpine preset images only
/// ship busybox `/bin/sh`, while Claude Code's Bash tool requires `bash` or
/// `zsh` and `SHELL` to be set. Invoked through its own `ld-musl` loader with
/// `--library-path` so `LD_LIBRARY_PATH` is never leaked to child commands.
pub fn ensure_bash(runtime: &dyn ContainerRuntime) -> Result<String> {
    let root = format!("bash/{GIT_ALPINE}/root");
    if !runtime.volume_has(ENGINES_VOLUME, &format!("{root}/bin/bash"))? {
        let script = "set -e; rm -rf \"/v/$1.part\"; mkdir -p \"/v/$1.part\"; \
            apk add --quiet --no-cache --root \"/v/$1.part\" --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories bash; \
            rm -rf \"/v/$1\"; mv \"/v/$1.part\" \"/v/$1\"";
        runtime.run_in_volume(ENGINES_VOLUME, script, &[&root], true)?;
    }
    let r = format!("{ENGINES_DIR}/{root}");
    let wrapper = format!(
        "#!/bin/sh\n# GNU bash from the engines volume, on its own musl loader (Korupsi Isolation Mode).\nR={r}\nfor ld in \"$R\"/lib/ld-musl-*.so.1; do [ -x \"$ld\" ] && exec \"$ld\" --library-path \"$R/usr/lib:$R/lib\" \"$R/bin/bash\" \"$@\"; done\nexec \"$R/bin/bash\" \"$@\"\n"
    );
    let tmp = std::env::temp_dir().join(format!("korupsi-bash-wrapper-{}", std::process::id()));
    std::fs::write(&tmp, wrapper)?;
    let filled = runtime.fill_volume(ENGINES_VOLUME, &format!("bash/{GIT_ALPINE}/bash"), Some(&tmp), Some("bin/bash"));
    let _ = std::fs::remove_file(&tmp);
    filled?;
    Ok(GIT_ALPINE.to_owned())
}

/// Puts Node.js into the engines volume (once): Alpine's signed `nodejs`
/// and `npm` packages in a root of their own, with `bin/node` running it on
/// those libraries (and its ICU data).
pub fn ensure_node(runtime: &dyn ContainerRuntime) -> Result<()> {
    let root = format!("node/{NODE_ALPINE}/root");
    if !runtime.volume_has(ENGINES_VOLUME, &format!("{root}/usr/bin/node"))? {
        let script = "set -e; rm -rf \"/v/$1.part\"; mkdir -p \"/v/$1.part\"; \
            apk add --quiet --no-cache --root \"/v/$1.part\" --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories nodejs npm; \
            rm -rf \"/v/$1\"; mv \"/v/$1.part\" \"/v/$1\"";
        runtime.run_in_volume(ENGINES_VOLUME, script, &[&root], true)?;
    }
    let r = format!("{ENGINES_DIR}/{root}");
    let wrapper = format!(
        "#!/bin/sh\n# Node.js from the engines volume, on its own libraries (Korupsi Isolation Mode).\nR={r}\nfor d in \"$R\"/usr/share/icu/*; do [ -d \"$d\" ] && export ICU_DATA=\"$d\"; done\nexport LD_LIBRARY_PATH=\"$R/usr/lib:$R/lib${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}\"\nexec \"$R/usr/bin/node\" \"$@\"\n"
    );
    let tmp = std::env::temp_dir().join(format!("korupsi-node-wrapper-{}", std::process::id()));
    std::fs::write(&tmp, wrapper)?;
    let filled = runtime.fill_volume(ENGINES_VOLUME, &format!("node/{NODE_ALPINE}/node"), Some(&tmp), Some("bin/node"));
    let _ = std::fs::remove_file(&tmp);
    filled
}

/// Puts npm engine `engine` into the engines volume (once): its official
/// package, installed by npm in a throwaway trusted container straight to
/// where isolated containers run it, and `bin/<binary>` pointing at it.
pub fn ensure_npm_engine(runtime: &dyn ContainerRuntime, engine: &NpmEngine) -> Result<()> {
    ensure_node(runtime)?;
    let prefix = format!("npm/{}", engine.id);
    let program = format!("{prefix}/bin/{}", engine.binary);
    if !runtime.volume_has(ENGINES_VOLUME, &program)? {
        let script = "set -e; export HOME=/tmp PATH=\"/opt/korupsi-engines/bin:$PATH\"; \
            npm=$(ls /opt/korupsi-engines/node/*/root/usr/lib/node_modules/npm/bin/npm-cli.js | head -1); \
            rm -rf \"/opt/korupsi-engines/$1.part\"; \
            node \"$npm\" install -g --no-fund --no-audit --prefix \"/opt/korupsi-engines/$1.part\" \"$2\"; \
            rm -rf \"/opt/korupsi-engines/$1\"; mv \"/opt/korupsi-engines/$1.part\" \"/opt/korupsi-engines/$1\"";
        runtime.run_in_volume(ENGINES_VOLUME, script, &[&prefix, engine.package], true)?;
    }
    runtime.fill_volume(ENGINES_VOLUME, &program, None, Some(&format!("bin/{}", engine.binary)))
}

fn fetch(url: &str) -> Result<Vec<u8>> {
    let out = Command::new("curl").args(["-fsSL", "--max-time", "30", url]).output()?;
    if !out.status.success() {
        return Err(IsolationError::RuntimeCommand { command: format!("curl {url}"), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
    }
    Ok(out.stdout)
}

fn download(url: &str, to: &Path) -> Result<()> {
    let out = Command::new("curl").args(["-fsSL", "--retry", "2", "-o"]).arg(to).arg(url).output()?;
    if !out.status.success() {
        return Err(IsolationError::RuntimeCommand { command: format!("curl {url}"), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The file that says a folder is an isolated session's: the desktop app
/// writes it into the (empty) folder it gives the window and its plugins
/// for the session, and an engine started there runs in the container it
/// names. A file, not the environment: plugin hosts started before Launch
/// never see an environment set after it.
pub const MARKER_FILE: &str = ".korupsi-isolation.json";

/// Writes `dir`'s marker: container `container_id`, its workspace `workdir`.
pub fn write_marker(dir: &Path, container_id: &str, workdir: &str, session_id: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let body = serde_json::json!({ "containerId": container_id, "workdir": workdir, "sessionId": session_id });
    std::fs::write(dir.join(MARKER_FILE), body.to_string())
}

/// `dir`'s marker: (container id, its workspace).
#[must_use]
pub fn read_marker(dir: &Path) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(MARKER_FILE)).ok()?).ok()?;
    let id = v["containerId"].as_str().filter(|s| !s.trim().is_empty())?.to_owned();
    Some((id, v["workdir"].as_str().unwrap_or("/workspace").to_owned()))
}

/// A running isolated container an engine is moved into.
#[derive(Clone)]
pub struct ContainerTarget {
    pub runtime: Arc<dyn ContainerRuntime>,
    pub id: ContainerId,
    /// The container's workspace (`/workspace`).
    pub workdir: String,
    /// The folder this Mac's side calls the workspace: paths under it become
    /// paths under `workdir`.
    pub host_root: Option<PathBuf>,
}

impl ContainerTarget {
    /// The container the desktop app launched for this window: named by
    /// the marker in `host_root` (the session's folder), else by the
    /// environment it gives plugins it starts (`KORUPSI_ISO_CONTAINER_ID`, …).
    #[must_use]
    pub fn from_env(host_root: Option<PathBuf>) -> Option<Self> {
        let (id, workdir) = host_root.as_deref().and_then(read_marker).or_else(|| {
            let id = std::env::var("KORUPSI_ISO_CONTAINER_ID").ok().filter(|s| !s.trim().is_empty())?;
            Some((id, std::env::var("KORUPSI_ISO_WORKDIR").unwrap_or_else(|_| "/workspace".into())))
        })?;
        let runtime = crate::detect_best_runtime().ok()?;
        Some(Self { runtime, id: ContainerId(id), workdir, host_root })
    }

    /// Whether the container is there and running.
    #[must_use]
    pub fn running(&self) -> bool {
        self.runtime.state(&self.id).ok().flatten().is_some_and(|s| s.running)
    }

    /// Whether `program` (a path inside the container) is there to run.
    #[must_use]
    pub fn has(&self, program: &str) -> bool {
        self.runtime.exec(&self.id, &["test", "-x", program], None).is_ok_and(|o| o.success())
    }

    /// `path` (an engine's, or relative to the workspace) as an absolute
    /// path in the container's workspace; `None` outside it or with `..`.
    #[must_use]
    pub fn inside(&self, path: &str) -> Option<String> {
        let mapped = self.map(path);
        let full = if mapped.starts_with('/') { mapped } else { format!("{}/{mapped}", self.workdir.trim_end_matches('/')) };
        let ok = (full == self.workdir || full.starts_with(&format!("{}/", self.workdir.trim_end_matches('/'))))
            && !full.split('/').any(|part| part == "..");
        ok.then_some(full)
    }

    /// The text of a workspace file in the container; `None` if it isn't there.
    #[must_use]
    pub fn read_text(&self, path: &str) -> Option<String> {
        let full = self.inside(path)?;
        let out = self.runtime.exec(&self.id, &["cat", "--", &full], None).ok()?;
        out.success().then(|| out.stdout_lossy())
    }

    /// Whether a workspace path exists in the container.
    #[must_use]
    pub fn exists(&self, path: &str) -> bool {
        self.inside(path).is_some_and(|full| self.runtime.exec(&self.id, &["test", "-e", &full], None).is_ok_and(|o| o.success()))
    }

    /// Writes a workspace file in the container (its folders made first).
    pub fn write_text(&self, path: &str, text: &str) -> std::io::Result<()> {
        let full = self.inside(path).ok_or_else(|| std::io::Error::other(format!("{path} is outside the workspace")))?;
        let out = self
            .runtime
            .exec_with_stdin(&self.id, &["sh", "-c", "mkdir -p \"$(dirname \"$1\")\" && cat > \"$1\"", "--", &full], None, text.as_bytes())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        out.success().then_some(()).ok_or_else(|| std::io::Error::other(out.stderr_lossy()))
    }

    /// Deletes a workspace file in the container.
    pub fn remove(&self, path: &str) -> std::io::Result<()> {
        let full = self.inside(path).ok_or_else(|| std::io::Error::other(format!("{path} is outside the workspace")))?;
        self.runtime.exec(&self.id, &["rm", "-f", "--", &full], None).map(|_| ()).map_err(|e| std::io::Error::other(e.to_string()))
    }

    /// `git <args>` in the container's workspace, hooks and fsmonitor off;
    /// its output when it succeeded.
    #[must_use]
    pub fn git(&self, args: &[&str]) -> Option<String> {
        let argv: Vec<&str> = [GIT_IN_CONTAINER, "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"].into_iter().chain(args.iter().copied()).collect();
        let out = self.runtime.exec(&self.id, &argv, Some(&self.workdir)).ok()?;
        out.success().then(|| out.stdout_lossy())
    }

    /// `path` as the container sees it: under `workdir` when under the host
    /// root, else unchanged.
    fn map(&self, path: &str) -> String {
        if let Some(root) = &self.host_root {
            let root = root.to_string_lossy();
            let root = root.trim_end_matches('/');
            if path == root {
                return self.workdir.clone();
            }
            if let Some(rest) = path.strip_prefix(root).filter(|r| r.starts_with('/')) {
                return format!("{}{rest}", self.workdir);
            }
        }
        path.to_owned()
    }
}

/// Environment an engine on this Mac would get that means nothing (or too
/// much) in the container: this Mac's program path, venv and config folders.
const DROPPED_ENV: &[&str] = &["PATH", "VIRTUAL_ENV", "HOME", "CLAUDE_CONFIG_DIR", "TMPDIR", "SHELL", "USER", "LOGNAME"];

/// What an engine in the container also gets: no self-update, no telemetry
/// (fewer addresses for the Network panel to ask about).
const CONTAINER_ENV: &[(&str, &str)] = &[
    ("DISABLE_AUTOUPDATER", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
];

/// Keys an engine reads from this Mac's environment when its own settings
/// don't set them: handed to it in the container (the user's choice: API
/// keys go into the container; the Network panel guards where they go).
const PASSED_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "ANTHROPIC_MODEL", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX",
    "OPENAI_API_KEY", "OPENAI_BASE_URL", "CODEX_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "DASHSCOPE_API_KEY", "OPENROUTER_API_KEY",
];

/// `cmd` (an engine as it would start on this Mac) as `docker exec` into
/// `target`, running `program` there instead: the same arguments with
/// workspace paths moved to the container's, its working folder likewise,
/// and only the environment it was given (nothing of this Mac's).
pub fn rehost(cmd: &Command, program: &str, target: &ContainerTarget) -> std::io::Result<Command> {
    let args: Vec<String> = cmd.get_args().map(|a| target.map(&a.to_string_lossy())).collect();
    let workdir = cmd.get_current_dir().map_or_else(|| target.workdir.clone(), |d| target.map(&d.to_string_lossy()));
    let mut env: Vec<(String, String)> = Vec::new();
    // Taken out on purpose (an isolation account stands in for this Mac's
    // key): not handed in from this Mac's environment either.
    let removed: Vec<String> = cmd.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_string_lossy().into_owned()).collect();
    for (key, value) in cmd.get_envs() {
        let (key, Some(value)) = (key.to_string_lossy().into_owned(), value) else { continue };
        let value = target.map(&value.to_string_lossy());
        // A path on this Mac outside the workspace means nothing in there
        // (the container's own `/opt/korupsi` paths do).
        let foreign = value.starts_with('/') && !value.starts_with(&target.workdir) && !value.starts_with("/opt/korupsi");
        if DROPPED_ENV.contains(&key.as_str()) || foreign {
            continue;
        }
        env.push((key, value));
    }
    for key in PASSED_ENV {
        if !env.iter().any(|(k, _)| k == key) && !removed.iter().any(|k| k == key) {
            if let Ok(value) = std::env::var(key) {
                env.push(((*key).to_owned(), value));
            }
        }
    }
    for (key, value) in CONTAINER_ENV {
        if !env.iter().any(|(k, _)| k == key) {
            env.push(((*key).to_owned(), (*value).to_owned()));
        }
    }
    let argv: Vec<&str> = std::iter::once(program).chain(args.iter().map(String::as_str)).collect();
    target
        .runtime
        .exec_command(&target.id, &argv, Some(&workdir), &env)
        .ok_or_else(|| std::io::Error::other("this container runtime can't run an engine"))
}

/// Claude Code's command, made fit for the container before [`rehost`]:
/// the system prompt file (on this Mac) goes in as text, and what reaches
/// back to this Mac goes: MCP servers (`--mcp-config`, they'd start here)
/// and Claude in Chrome (`--chrome`).
pub fn rehost_claude(cmd: &Command, target: &ContainerTarget) -> std::io::Result<Command> {
    let mut args = cmd.get_args().map(|a| a.to_string_lossy().into_owned());
    let mut kept: Vec<String> = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mcp-config" => {
                args.next();
            }
            "--chrome" => {}
            "--append-system-prompt-file" => {
                if let Some(text) = args.next().and_then(|p| std::fs::read_to_string(p).ok()) {
                    let text = text.trim();
                    let cap = text.floor_char_boundary(text.len().min(16_000));
                    kept.push("--append-system-prompt".into());
                    kept.push(text[..cap].to_owned());
                }
            }
            _ => kept.push(arg),
        }
    }
    let mut clean = Command::new(cmd.get_program());
    clean.args(&kept);
    if let Some(dir) = cmd.get_current_dir() {
        clean.current_dir(dir);
    }
    copy_env(cmd, &mut clean);
    crate::accounts::apply(&mut clean, "claude");
    launch_in_container(&clean, CLAUDE_IN_CONTAINER, target)
}

/// [`launch_in_container`] with the isolation account of engine `id`
/// (`accounts::ISO_ENGINES`) in its environment.
pub fn launch_with_account(cmd: &Command, program: &str, target: &ContainerTarget, id: &str) -> std::io::Result<Command> {
    let mut clean = Command::new(cmd.get_program());
    clean.args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        clean.current_dir(dir);
    }
    copy_env(cmd, &mut clean);
    crate::accounts::apply(&mut clean, id);
    launch_in_container(&clean, program, target)
}

/// `from`'s environment (and what it takes out) onto `to`.
fn copy_env(from: &Command, to: &mut Command) {
    for (key, value) in from.get_envs() {
        match value {
            Some(value) => to.env(key, value),
            None => to.env_remove(key),
        };
    }
}

/// `cmd` run as `program` inside `target` through [`ENGINE_LAUNCH`]: the
/// engines volume's programs (git, node) first on its PATH.
pub fn launch_in_container(cmd: &Command, program: &str, target: &ContainerTarget) -> std::io::Result<Command> {
    let mut wrapped = Command::new("/bin/sh");
    wrapped.args(["-c", ENGINE_LAUNCH, program]).args(cmd.get_args());
    if let Some(dir) = cmd.get_current_dir() {
        wrapped.current_dir(dir);
    }
    copy_env(cmd, &mut wrapped);
    rehost(&wrapped, "/bin/sh", target)
}

/// How an engine starts in the container: the engines volume's programs
/// (git, bash) first on its PATH, a valid POSIX shell in `SHELL` (Alpine
/// images only ship busybox `sh`, so fall back to the volume's `bash`),
/// Codex's home made (its tmpfs is empty after a restart), then the engine
/// (`$0`) with its arguments.
const ENGINE_LAUNCH: &str = "PATH=\"/opt/korupsi-engines/bin:$PATH\"; export PATH; \
if [ -z \"$SHELL\" ] || [ ! -x \"$SHELL\" ]; then \
if [ -x /bin/bash ]; then SHELL=/bin/bash; \
elif [ -x /usr/bin/bash ]; then SHELL=/usr/bin/bash; \
elif [ -x /opt/korupsi-engines/bin/bash ]; then SHELL=/opt/korupsi-engines/bin/bash; \
else SHELL=/bin/sh; fi; \
export SHELL; fi; \
[ -n \"$CODEX_HOME\" ] && mkdir -p \"$CODEX_HOME\"; exec \"$0\" \"$@\"";

/// Codex's command, made fit for the container before [`rehost`]: its own
/// sandbox off (bubblewrap can't make namespaces in the hardened container;
/// the container is the sandbox), no MCP servers (they'd start on this Mac),
/// and its state in [`CODEX_HOME`].
pub fn rehost_codex(cmd: &Command, target: &ContainerTarget) -> std::io::Result<Command> {
    let mut args = cmd.get_args().map(|a| a.to_string_lossy().into_owned());
    let mut kept: Vec<String> = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--sandbox" => {
                args.next();
                kept.push("--sandbox".into());
                kept.push("danger-full-access".into());
            }
            "-c" | "--config" => match args.next() {
                Some(kv) if kv.starts_with("mcp_servers.") => {}
                Some(kv) => {
                    kept.push(arg);
                    kept.push(kv);
                }
                None => {}
            },
            _ => kept.push(arg),
        }
    }
    // Its home folder made first (the tmpfs is empty after a restart).
    let mut clean = Command::new("/bin/sh");
    clean.args(["-c", ENGINE_LAUNCH, CODEX_IN_CONTAINER]).args(&kept);
    if let Some(dir) = cmd.get_current_dir() {
        clean.current_dir(dir);
    }
    copy_env(cmd, &mut clean);
    clean.env("CODEX_HOME", CODEX_HOME);
    crate::accounts::apply(&mut clean, "codex");
    if let Err(e) = crate::accounts::restore_files(target, "codex") {
        eprintln!("isolation: Codex's sign-in couldn't be put into the container: {e}");
    }
    rehost(&clean, "/bin/sh", target)
}

/// Antigravity's command, made fit for the container: its own sandbox off
/// (the container is the sandbox) and its isolation sign-in put in.
pub fn rehost_agy(cmd: &Command, target: &ContainerTarget) -> std::io::Result<Command> {
    let mut clean = Command::new(cmd.get_program());
    clean.args(cmd.get_args().filter(|a| *a != "--sandbox"));
    if let Some(dir) = cmd.get_current_dir() {
        clean.current_dir(dir);
    }
    copy_env(cmd, &mut clean);
    crate::accounts::apply(&mut clean, "antigravity");
    if let Err(e) = crate::accounts::restore_files(target, "antigravity") {
        eprintln!("isolation: Antigravity's sign-in couldn't be put into the container: {e}");
    }
    launch_in_container(&clean, AGY_IN_CONTAINER, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{ExecOutput, ManagedContainer, RuntimeInfo};
    use crate::policy::IsolationConfig;

    #[test]
    fn agys_build_is_makelars_tested_one() {
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../plugins/makelar-code/plugin.json")).unwrap();
        let spec = &manifest["agyInstall"];
        assert_eq!(spec["build"], AGY_BUILD);
        for (arch, _, sha) in AGY_SHA512 {
            let key = if *arch == "aarch64" { "linux_arm64_musl" } else { "linux_amd64_musl" };
            assert_eq!(spec["sha512"][key].as_str(), Some(*sha), "{key}");
        }
    }

    struct Fake;
    impl ContainerRuntime for Fake {
        fn probe(&self) -> Result<RuntimeInfo> {
            unimplemented!()
        }
        fn ensure_image(&self, _: &str) -> Result<()> {
            Ok(())
        }
        fn create(&self, _: &IsolationConfig) -> Result<ContainerId> {
            unimplemented!()
        }
        fn start(&self, _: &ContainerId) -> Result<()> {
            Ok(())
        }
        fn exec(&self, _: &ContainerId, _: &[&str], _: Option<&str>) -> Result<ExecOutput> {
            unimplemented!()
        }
        fn exec_with_stdin(&self, _: &ContainerId, _: &[&str], _: Option<&str>, _: &[u8]) -> Result<ExecOutput> {
            unimplemented!()
        }
        fn stop(&self, _: &ContainerId) -> Result<()> {
            Ok(())
        }
        fn destroy(&self, _: &ContainerId, _: Option<&str>) -> Result<()> {
            Ok(())
        }
        fn list_managed(&self) -> Result<Vec<ManagedContainer>> {
            Ok(Vec::new())
        }
        fn exec_command(&self, id: &ContainerId, argv: &[&str], workdir: Option<&str>, env: &[(String, String)]) -> Option<Command> {
            let mut cmd = Command::new("docker");
            cmd.args(["exec", "-i", "-w", workdir.unwrap_or("")]);
            for (k, v) in env {
                cmd.args(["-e", k]).env(k, v);
            }
            cmd.arg(id.as_str()).args(argv);
            Some(cmd)
        }
    }

    fn target() -> ContainerTarget {
        ContainerTarget { runtime: Arc::new(Fake), id: ContainerId("cid".into()), workdir: "/workspace".into(), host_root: Some("/Users/me/fake-interview".into()) }
    }

    fn args(cmd: &Command) -> Vec<String> {
        cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn claude_runs_in_the_container_with_workspace_paths_and_none_of_this_macs_env() {
        let prompt = std::env::temp_dir().join(format!("korupsi-prompt-{}.txt", std::process::id()));
        std::fs::write(&prompt, "Be brief.").unwrap();
        let mut cmd = Command::new("/Users/me/.local/bin/claude");
        cmd.args(["--output-format", "stream-json", "--mcp-config", "/Users/me/Library/tools.json", "--chrome", "--add-dir", "/Users/me/fake-interview/src"])
            .arg("--append-system-prompt-file")
            .arg(&prompt)
            .current_dir("/Users/me/fake-interview")
            .env("PATH", "/opt/homebrew/bin")
            .env("CLAUDE_CONFIG_DIR", "/Users/me/.claude-work")
            .env("MY_FLAG", "1");
        let out = rehost_claude(&cmd, &target()).unwrap();
        let a = args(&out);
        let _ = std::fs::remove_file(&prompt);

        assert_eq!(&a[..4], ["exec", "-i", "-w", "/workspace"]);
        let at = a.iter().position(|x| x == "cid").unwrap();
        assert_eq!(&a[at + 1..at + 3], ["/bin/sh", "-c"]);
        assert_eq!(a[at + 4], CLAUDE_IN_CONTAINER);
        let rest = &a[at + 5..];
        assert!(rest.contains(&"/workspace/src".to_owned()), "{rest:?}");
        assert!(rest.windows(2).any(|w| w == ["--append-system-prompt", "Be brief."]), "{rest:?}");
        for gone in ["--mcp-config", "--chrome", "--append-system-prompt-file", "/Users/me/Library/tools.json"] {
            assert!(!rest.iter().any(|x| x == gone), "{gone} must not reach the container");
        }
        let env: Vec<String> = a[..at].windows(2).filter(|w| w[0] == "-e").map(|w| w[1].clone()).collect();
        assert!(env.contains(&"MY_FLAG".to_owned()) && env.contains(&"DISABLE_AUTOUPDATER".to_owned()));
        assert!(!env.iter().any(|k| k == "PATH" || k == "CLAUDE_CONFIG_DIR"), "{env:?}");
        // Values go by environment, never on the command line.
        assert!(!a.iter().any(|x| x.contains("MY_FLAG=")));
    }

    #[test]
    fn codex_runs_unsandboxed_in_the_container_without_mac_mcp_servers() {
        let mut cmd = Command::new("/opt/homebrew/bin/codex");
        cmd.args(["exec", "--json", "--sandbox", "read-only", "-c", "mcp_servers.tools.command=\"/Users/me/bin/tool\"", "-c", "developer_instructions=\"hi\"", "-"])
            .current_dir("/Users/me/fake-interview")
            .env("OPENAI_API_KEY", "sk-test");
        let a = args(&rehost_codex(&cmd, &target()).unwrap());
        let at = a.iter().position(|x| x == "cid").unwrap();
        let rest = &a[at + 1..];
        assert_eq!(&rest[..2], ["/bin/sh", "-c"]);
        assert_eq!(rest[3], CODEX_IN_CONTAINER);
        assert!(rest.windows(2).any(|w| w == ["--sandbox", "danger-full-access"]), "{rest:?}");
        assert!(!rest.iter().any(|x| x.starts_with("mcp_servers.")), "{rest:?}");
        assert!(rest.iter().any(|x| x == "developer_instructions=\"hi\""));
        let env: Vec<&String> = a[..at].windows(2).filter(|w| w[0] == "-e").map(|w| &w[1]).collect();
        assert!(env.iter().any(|k| *k == "CODEX_HOME") && env.iter().any(|k| *k == "OPENAI_API_KEY"), "{env:?}");
    }

    #[test]
    fn only_the_workspace_is_reachable_by_path() {
        let t = target();
        assert_eq!(t.inside("/workspace/src/a.rs").as_deref(), Some("/workspace/src/a.rs"));
        assert_eq!(t.inside("src/a.rs").as_deref(), Some("/workspace/src/a.rs"));
        assert_eq!(t.inside("/Users/me/fake-interview/src/a.rs").as_deref(), Some("/workspace/src/a.rs"));
        for bad in ["/etc/passwd", "/workspace/../etc/passwd", "../x", "/workspace-other/a", "/opt/korupsi-engines/bin/claude"] {
            assert!(t.inside(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_workspace_paths_are_moved() {
        let t = target();
        assert_eq!(t.map("/Users/me/fake-interview"), "/workspace");
        assert_eq!(t.map("/Users/me/fake-interview/a/b.rs"), "/workspace/a/b.rs");
        assert_eq!(t.map("/Users/me/fake-interview-other/x"), "/Users/me/fake-interview-other/x");
        assert_eq!(t.map("--model"), "--model");
    }
}
