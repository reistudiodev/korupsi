//! Hardened Docker-Engine-API-compatible runtime supporting **Kiri**
//! (`~/.kiri/run/docker.sock`, priority #1), OrbStack, Colima, and Docker Desktop.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::error::{IsolationError, Result};
use crate::policy::{
    IsolationConfig, LABEL_HOST_PID, LABEL_MANAGED, LABEL_NETWORK, LABEL_SESSION_ID,
};
use crate::runtime::{
    ContainerId, ContainerRuntime, ContainerState, ExecOutput, ManagedContainer, RuntimeInfo,
    RuntimeProvider,
};

/// Container runtime communicating with Kiri, OrbStack, Colima, or Docker
/// Desktop via their Docker-compatible socket & CLI.
#[derive(Debug, Clone)]
pub struct DockerCompatRuntime {
    provider: RuntimeProvider,
}

impl DockerCompatRuntime {
    /// Auto-detects the highest-priority runtime (Kiri → OrbStack → Colima → Docker).
    pub fn detect() -> Result<Self> {
        Ok(Self {
            provider: RuntimeProvider::detect()?,
        })
    }

    /// Creates a runtime bound to a specific [`RuntimeProvider`].
    #[must_use]
    pub fn with_provider(provider: RuntimeProvider) -> Self {
        Self { provider }
    }

    #[must_use]
    pub fn provider(&self) -> &RuntimeProvider {
        &self.provider
    }

    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.provider.cli_path);
        // Pin DOCKER_HOST so commands always target the detected runtime socket
        // (e.g. ~/.kiri/run/docker.sock) regardless of active shell context.
        cmd.env("DOCKER_HOST", self.provider.docker_host_uri());
        cmd
    }

    fn run_checked(&self, args: &[String]) -> Result<ExecOutput> {
        let out = self
            .base_command()
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;
        let res = ExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        };
        if !res.success() {
            return Err(IsolationError::RuntimeCommand {
                command: args.join(" "),
                stderr: res.stderr_lossy().trim().to_owned(),
            });
        }
        Ok(res)
    }
}

/// Builds the hardened `create` argument vector for Kiri / Docker-compatible
/// runtimes. Pure function so security invariants are exhaustively unit-tested.
pub fn build_create_args(config: &IsolationConfig, host_pid: u32) -> Result<Vec<String>> {
    config.validate()?;
    let limits = config.limits.clamped();
    let (uid, gid) = parse_uid_gid(&config.user);
    let mut args = vec![
        "create".into(),
        "--name".into(),
        config.container_name(),
        "--init".into(),
        // Drop every Linux capability and forbid privilege escalation.
        "--cap-drop=ALL".into(),
        "--security-opt=no-new-privileges:true".into(),
        // Non-root user only.
        format!("--user={}", config.user.trim()),
        // Immutable rootfs + bounded noexec/nosuid /tmp. /workspace is the
        // session's own volume, removed with the container: a restart (the
        // Kiri app's Restart) keeps its files, as a tmpfs wouldn't.
        "--read-only".into(),
        format!("--tmpfs=/tmp:rw,noexec,nosuid,size={}m", limits.tmpfs_mb),
        // `volume-nocopy`: the image's (root-owned) folder isn't copied over
        // the owner `create` gave it.
        format!("--mount=type=volume,src={},dst={},volume-nocopy", config.workspace_volume_name(), config.workspace_dir),
        // Engine programs (engines.rs), read-only: the code can't swap them.
        format!("--mount=type=volume,src={},dst={},readonly", crate::engines::ENGINES_VOLUME, crate::engines::ENGINES_DIR),
        // The network bridge's binary (net_gate.rs), copied in at launch, and
        // engines' own state (Codex's sign-in and sessions).
        format!("--tmpfs=/opt/korupsi:rw,exec,nosuid,nodev,uid={uid},gid={gid},size=128m"),
        format!("--workdir={}", config.workspace_dir),
        // Resource caps (anti fork-bomb / OOM / CPU starvation).
        format!("--pids-limit={}", limits.pids_limit),
        format!("--memory={}m", limits.memory_mb),
        format!("--cpus={:.2}", limits.cpus),
        // Zero host secrets: only safe minimal terminal/git env vars.
        "-e".into(),
        "HOME=/tmp".into(),
        "-e".into(),
        "TERM=xterm-256color".into(),
        "-e".into(),
        "GIT_CONFIG_NOSYSTEM=1".into(),
        "-e".into(),
        "GIT_TERMINAL_PROMPT=0".into(),
        // Codex's sign-in and sessions (engines.rs), for Terminal's `codex login` too.
        "-e".into(),
        format!("CODEX_HOME={}", crate::engines::CODEX_HOME),
        // Managed lifecycle labels for orphan reaper.
        "--label".into(),
        format!("{LABEL_MANAGED}=true"),
        "--label".into(),
        format!("{LABEL_SESSION_ID}={}", config.session_id),
        "--label".into(),
        format!("{LABEL_HOST_PID}={host_pid}"),
        "--label".into(),
        format!("{LABEL_NETWORK}={}", config.network.as_str()),
    ];

    // Every profile enforces `--network=none`: zero direct IP routing to the
    // LAN or `host.kiri.internal`/`host.docker.internal`. Connections go
    // through the proxy env vars to the in-container network bridge, which
    // relays them to the host's gate (net_gate.rs).
    if config.network.uses_network_none() {
        args.push("--network=none".into());
    }
    {
        for kv in [
            "HTTP_PROXY=http://127.0.0.1:18081",
            "HTTPS_PROXY=http://127.0.0.1:18081",
            "http_proxy=http://127.0.0.1:18081",
            "https_proxy=http://127.0.0.1:18081",
            "NO_PROXY=127.0.0.1,localhost",
        ] {
            args.push("-e".into());
            args.push(kv.into());
        }
    }

    // Optional socket-only bind mount for Korupsi-managed UDS proxies.
    if let Some(uds_dir) = &config.uds_dir {
        args.push(format!(
            "--mount=type=bind,src={},dst=/run/korupsi",
            uds_dir.to_string_lossy()
        ));
    }

    // Image + idle entrypoint (never executes repository scripts on start).
    args.push(config.image.image_ref().to_owned());
    args.push("sleep".into());
    args.push("infinity".into());
    Ok(args)
}

fn parse_uid_gid(user: &str) -> (u32, u32) {
    let trimmed = user.trim();
    match trimmed.split_once(':') {
        Some((u, g)) => (
            u.parse::<u32>().unwrap_or(1000),
            g.parse::<u32>().unwrap_or(1000),
        ),
        None => {
            let uid = trimmed.parse::<u32>().unwrap_or(1000);
            (uid, uid)
        }
    }
}

impl ContainerRuntime for DockerCompatRuntime {
    fn probe(&self) -> Result<RuntimeInfo> {
        let out = self.run_checked(&[
            "info".into(),
            "--format".into(),
            "{{json .}}".into(),
        ])?;
        let text = out.stdout_lossy();
        let v: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
        let server_version = v["ServerVersion"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        let os_arch = format!(
            "{}/{}",
            v["OSType"].as_str().unwrap_or("linux"),
            v["Architecture"].as_str().unwrap_or("unknown")
        );
        Ok(RuntimeInfo {
            kind: self.provider.kind,
            server_version,
            os_arch,
            socket_path: self.provider.socket_path.clone(),
        })
    }

    fn ensure_image(&self, image: &str) -> Result<()> {
        let inspect = self.run_checked(&["image".into(), "inspect".into(), image.into()]);
        if inspect.is_ok() {
            return Ok(());
        }
        self.run_checked(&["pull".into(), image.into()])?;
        Ok(())
    }

    fn create(&self, config: &IsolationConfig) -> Result<ContainerId> {
        let args = build_create_args(config, std::process::id())?;
        // The workspace volume, made first and given to the container's user
        // (a new volume is root's).
        let (uid, gid) = parse_uid_gid(&config.user);
        self.ensure_image(HELPER_IMAGE)?;
        self.run_checked(&[
            "run".into(), "--rm".into(), "--network=none".into(),
            "-v".into(), format!("{}:/v", config.workspace_volume_name()),
            HELPER_IMAGE.into(), "chown".into(), format!("{uid}:{gid}"), "/v".into(),
        ])?;
        let out = self.run_checked(&args)?;
        let id = out.stdout_lossy().trim().to_owned();
        if id.is_empty() {
            return Err(IsolationError::RuntimeCommand {
                command: "create".into(),
                stderr: "runtime returned empty container id".into(),
            });
        }
        Ok(ContainerId(id))
    }

    fn start(&self, id: &ContainerId) -> Result<()> {
        self.run_checked(&["start".into(), id.as_str().into()])?;
        Ok(())
    }

    fn exec(&self, id: &ContainerId, argv: &[&str], workdir: Option<&str>) -> Result<ExecOutput> {
        let mut args: Vec<String> = vec!["exec".into()];
        if let Some(wd) = workdir {
            args.push("-w".into());
            args.push(wd.into());
        }
        args.push(id.as_str().into());
        args.extend(argv.iter().map(|s| (*s).to_owned()));

        let out = self
            .base_command()
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;
        Ok(ExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn exec_with_stdin(
        &self,
        id: &ContainerId,
        argv: &[&str],
        workdir: Option<&str>,
        stdin_bytes: &[u8],
    ) -> Result<ExecOutput> {
        let mut args: Vec<String> = vec!["exec".into(), "-i".into()];
        if let Some(wd) = workdir {
            args.push("-w".into());
            args.push(wd.into());
        }
        args.push(id.as_str().into());
        args.extend(argv.iter().map(|s| (*s).to_owned()));

        let mut child = self
            .base_command()
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(stdin_bytes)?;
        }
        let out = child.wait_with_output()?;
        Ok(ExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    fn stop(&self, id: &ContainerId) -> Result<()> {
        let _ = self.run_checked(&["stop".into(), "-t".into(), "3".into(), id.as_str().into()]);
        Ok(())
    }

    fn destroy(&self, id: &ContainerId, workspace_volume: Option<&str>) -> Result<()> {
        let _ = self.run_checked(&["rm".into(), "-f".into(), "-v".into(), id.as_str().into()]);
        if let Some(vol) = workspace_volume {
            let _ = self.run_checked(&["volume".into(), "rm".into(), "-f".into(), vol.into()]);
        }
        Ok(())
    }

    fn list_managed(&self) -> Result<Vec<ManagedContainer>> {
        let out = self.run_checked(&[
            "ps".into(),
            "-a".into(),
            "--filter".into(),
            format!("label={LABEL_MANAGED}=true"),
            "--format".into(),
            "{{.ID}}\t{{.Names}}\t{{.Label \"korupsi.session_id\"}}\t{{.Label \"korupsi.host_pid\"}}\t{{.Label \"korupsi.network\"}}\t{{.Status}}".into(),
        ])?;
        let mut items = Vec::new();
        for line in out.stdout_lossy().lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parts: Vec<&str> = trimmed.split('\t').collect();
            if parts.len() < 6 {
                continue;
            }
            items.push(ManagedContainer {
                id: ContainerId(parts[0].to_owned()),
                name: parts[1].to_owned(),
                session_id: parts[2].to_owned(),
                host_pid: parts[3].parse::<u32>().ok(),
                network: parts[4].to_owned(),
                status: parts[5].to_owned(),
            });
        }
        Ok(items)
    }

    fn exec_command(&self, id: &ContainerId, argv: &[&str], workdir: Option<&str>, env: &[(String, String)]) -> Option<Command> {
        let mut cmd = self.base_command();
        cmd.args(["exec", "-i"]);
        if let Some(wd) = workdir {
            cmd.args(["-w", wd]);
        }
        for (key, value) in env {
            // `-e KEY` takes the value from this process's environment.
            cmd.args(["-e", key]).env(key, value);
        }
        cmd.arg(id.as_str()).args(argv);
        Some(cmd)
    }

    fn volume_has(&self, volume: &str, rel: &str) -> Result<bool> {
        check_volume_path(rel)?;
        self.ensure_image(HELPER_IMAGE)?;
        let out = self
            .base_command()
            .args(["run", "--rm", "--network=none", "-v", &format!("{volume}:/v:ro"), HELPER_IMAGE, "test", "-e", &format!("/v/{rel}")])
            .stdin(Stdio::null())
            .output()?;
        Ok(out.status.success())
    }

    fn run_in_volume(&self, volume: &str, script: &str, args: &[&str], network: bool) -> Result<()> {
        self.ensure_image(HELPER_IMAGE)?;
        let mut cmd = self.base_command();
        cmd.args(["run", "--rm"]);
        if !network {
            cmd.arg("--network=none");
        }
        // Also where isolated containers see it, so what is installed there
        // (npm's paths) is already where it runs from.
        cmd.args(["-v", &format!("{volume}:/v"), "-v", &format!("{volume}:{}", crate::engines::ENGINES_DIR), HELPER_IMAGE, "sh", "-c", script, "--"]).args(args);
        let out = cmd.stdin(Stdio::null()).output()?;
        if !out.status.success() {
            return Err(IsolationError::RuntimeCommand { command: "volume chore".into(), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
        }
        Ok(())
    }

    fn fill_volume(&self, volume: &str, rel: &str, src: Option<&Path>, link: Option<&str>) -> Result<()> {
        check_volume_path(rel)?;
        if let Some(link) = link {
            check_volume_path(link)?;
        }
        self.ensure_image(HELPER_IMAGE)?;
        // Paths go in as arguments, never into the script's text.
        let script = "set -e\n\
            if [ \"$3\" = copy ]; then mkdir -p \"$(dirname \"/v/$1\")\"; cat > \"/v/$1.part\"; chmod 755 \"/v/$1.part\"; mv \"/v/$1.part\" \"/v/$1\"; fi\n\
            if [ -n \"$2\" ]; then mkdir -p \"$(dirname \"/v/$2\")\"; ln -sfn \"/opt/korupsi-engines/$1\" \"/v/$2\"; fi";
        let mut cmd = self.base_command();
        cmd.args(["run", "--rm", "-i", "--network=none", "-v", &format!("{volume}:/v"), HELPER_IMAGE, "sh", "-c", script, "--", rel, link.unwrap_or(""), if src.is_some() { "copy" } else { "" }]);
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        if let (Some(src), Some(mut stdin)) = (src, child.stdin.take()) {
            std::io::copy(&mut std::fs::File::open(src)?, &mut stdin)?;
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(IsolationError::RuntimeCommand { command: "fill volume".into(), stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned() });
        }
        Ok(())
    }

    fn state(&self, id: &ContainerId) -> Result<Option<ContainerState>> {
        let out = self
            .base_command()
            .args(["inspect", "--format", "{{.State.Running}} {{.State.StartedAt}}", id.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.to_ascii_lowercase().contains("no such") {
                return Ok(None);
            }
            return Err(IsolationError::RuntimeCommand { command: "inspect".into(), stderr: stderr.trim().to_owned() });
        }
        Ok(parse_state(&String::from_utf8_lossy(&out.stdout)))
    }
}

/// The small trusted image volume chores run in.
const HELPER_IMAGE: &str = "alpine:3.21";

/// A path inside a volume: relative, no `..`, plain characters only.
fn check_volume_path(rel: &str) -> Result<()> {
    let ok = !rel.is_empty()
        && !rel.starts_with('/')
        && rel.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && rel.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err(IsolationError::PolicyViolation(format!("bad volume path `{rel}`")))
    }
}

/// Parses `inspect --format "{{.State.Running}} {{.State.StartedAt}}"`.
fn parse_state(line: &str) -> Option<ContainerState> {
    let (running, started_at) = line.trim().split_once(' ')?;
    Some(ContainerState { running: running == "true", started_at: started_at.trim().to_owned() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::NetworkProfile;

    #[test]
    fn inspect_state_reads_running_and_start_time() {
        let st = parse_state("true 2026-12-19T17:28:18.857029Z\n").unwrap();
        assert!(st.running);
        assert_eq!(st.started_at, "2026-12-19T17:28:18.857029Z");
        assert!(!parse_state("false 0001-01-01T00:00:00Z").unwrap().running);
        assert!(parse_state("").is_none());
    }

    #[test]
    fn create_args_enforce_all_hardening_invariants() {
        let cfg = IsolationConfig {
            session_id: "sess01".into(),
            network: NetworkProfile::RegistryOnly,
            ..IsolationConfig::default()
        };
        let args = build_create_args(&cfg, 4242).unwrap();
        let joined = args.join(" ");

        assert!(args.iter().any(|a| a == "--cap-drop=ALL"));
        assert!(args.iter().any(|a| a == "--security-opt=no-new-privileges:true"));
        assert!(args.iter().any(|a| a == "--read-only"));
        assert!(args.iter().any(|a| a == "--network=none"));
        assert!(args.iter().any(|a| a == "--user=1000:1000"));
        assert!(args.iter().any(|a| a == "--pids-limit=512"));
        assert!(args.iter().any(|a| a == "--memory=4096m"));
        assert!(args.iter().any(|a| a == "korupsi.isolation=true"));
        assert!(args.iter().any(|a| a == "korupsi.host_pid=4242"));

        // Must never publish ports, run privileged, or mount host sockets/home.
        assert!(!joined.contains("--privileged"));
        assert!(!joined.contains("docker.sock"));
        assert!(!joined.contains("ssh-auth.sock"));
        assert!(!args.iter().any(|a| a == "-p" || a.starts_with("--publish")));
    }

    #[test]
    fn every_network_mode_goes_through_the_bridge_with_no_network_of_its_own() {
        for network in [NetworkProfile::Offline, NetworkProfile::Ask, NetworkProfile::RegistryOnly, NetworkProfile::Open] {
            let cfg = IsolationConfig { session_id: "sess02".into(), network, ..IsolationConfig::default() };
            let args = build_create_args(&cfg, 99).unwrap();
            assert!(args.iter().any(|a| a == "--network=none"), "{network:?}");
            assert!(args.iter().any(|a| a == "HTTPS_PROXY=http://127.0.0.1:18081"), "{network:?}");
            assert!(args.iter().any(|a| a.starts_with("--tmpfs=/opt/korupsi:rw,exec")), "{network:?}");
        }
        let cfg = IsolationConfig { session_id: "sess02".into(), network: NetworkProfile::Open, ..IsolationConfig::default() };
        let args = build_create_args(&cfg, 99).unwrap();
        assert!(args.iter().any(|a| a == "--cap-drop=ALL"));
        assert!(args.iter().any(|a| a == "--security-opt=no-new-privileges:true"));
        assert!(args.iter().any(|a| a == "--read-only"));
    }
}
