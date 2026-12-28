//! Native Apple `container` runtime (macOS 26+ Virtualization.framework).
//!
//! Each container gets its own lightweight Linux microVM without needing Docker
//! Desktop, implementing the exact same [`ContainerRuntime`] trait as
//! [`crate::DockerCompatRuntime`].

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::error::{IsolationError, Result};
use crate::policy::{
    IsolationConfig, LABEL_HOST_PID, LABEL_MANAGED, LABEL_NETWORK, LABEL_SESSION_ID,
};
use crate::runtime::{
    ContainerId, ContainerRuntime, ExecOutput, ManagedContainer, RuntimeInfo, RuntimeKind,
};

/// Native macOS 26+ microVM container backend powered by Apple's `container` CLI.
#[derive(Debug, Clone)]
pub struct AppleContainerRuntime {
    cli_path: PathBuf,
}

impl AppleContainerRuntime {
    /// Detects Apple's `container` binary on macOS.
    pub fn detect() -> Result<Self> {
        if !cfg!(target_os = "macos") {
            return Err(IsolationError::RuntimeNotFound);
        }
        let candidates = [
            korupsi_plugin_sdk::exe::find_in_path("container", None),
            Some(PathBuf::from("/usr/local/bin/container")),
            Some(PathBuf::from("/opt/homebrew/bin/container")),
        ];
        let cli_path = candidates
            .into_iter()
            .flatten()
            .find(|p| p.is_file())
            .ok_or(IsolationError::RuntimeNotFound)?;
        Ok(Self { cli_path })
    }

    #[must_use]
    pub fn with_cli(cli_path: PathBuf) -> Self {
        Self { cli_path }
    }

    fn run_checked(&self, args: &[String]) -> Result<ExecOutput> {
        let out = Command::new(&self.cli_path)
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
                command: format!("container {}", args.join(" ")),
                stderr: res.stderr_lossy().trim().to_owned(),
            });
        }
        Ok(res)
    }
}

/// Builds hardened `container create` arguments for Apple `container` microVMs.
pub fn build_apple_create_args(config: &IsolationConfig, host_pid: u32) -> Result<Vec<String>> {
    config.validate()?;
    let limits = config.limits.clamped();
    let mut args = vec![
        "create".into(),
        "--name".into(),
        config.container_name(),
        "--cpus".into(),
        format!("{}", limits.cpus.ceil() as u32),
        "--memory".into(),
        format!("{}M", limits.memory_mb),
        "--user".into(),
        config.user.trim().to_owned(),
        "--read-only".into(),
        "--workdir".into(),
        config.workspace_dir.clone(),
        "--env".into(),
        "HOME=/tmp".into(),
        "--env".into(),
        "TERM=xterm-256color".into(),
        "--env".into(),
        "GIT_CONFIG_NOSYSTEM=1".into(),
        "--env".into(),
        "GIT_TERMINAL_PROMPT=0".into(),
        "--label".into(),
        format!("{LABEL_MANAGED}=true"),
        "--label".into(),
        format!("{LABEL_SESSION_ID}={}", config.session_id),
        "--label".into(),
        format!("{LABEL_HOST_PID}={host_pid}"),
        "--label".into(),
        format!("{LABEL_NETWORK}={}", config.network.as_str()),
    ];

    if config.network.uses_network_none() {
        args.push("--network".into());
        args.push("none".into());
    }

    if let Some(uds_dir) = &config.uds_dir {
        args.push("--volume".into());
        args.push(format!("{}:/run/korupsi", uds_dir.to_string_lossy()));
    }

    args.push(config.image.image_ref().to_owned());
    args.push("sleep".into());
    args.push("infinity".into());
    Ok(args)
}

impl ContainerRuntime for AppleContainerRuntime {
    fn probe(&self) -> Result<RuntimeInfo> {
        let out = self.run_checked(&["--version".into()])?;
        Ok(RuntimeInfo {
            kind: RuntimeKind::AppleContainer,
            server_version: out.stdout_lossy().trim().to_owned(),
            os_arch: "linux/arm64-vm".into(),
            socket_path: self.cli_path.clone(),
        })
    }

    fn ensure_image(&self, image: &str) -> Result<()> {
        if self
            .run_checked(&["image".into(), "inspect".into(), image.into()])
            .is_ok()
        {
            return Ok(());
        }
        self.run_checked(&["image".into(), "pull".into(), image.into()])?;
        Ok(())
    }

    fn create(&self, config: &IsolationConfig) -> Result<ContainerId> {
        let args = build_apple_create_args(config, std::process::id())?;
        let out = self.run_checked(&args)?;
        let id = out.stdout_lossy().trim().to_owned();
        Ok(ContainerId(if id.is_empty() {
            config.container_name()
        } else {
            id
        }))
    }

    fn start(&self, id: &ContainerId) -> Result<()> {
        self.run_checked(&["start".into(), id.as_str().into()])?;
        Ok(())
    }

    fn exec(&self, id: &ContainerId, argv: &[&str], workdir: Option<&str>) -> Result<ExecOutput> {
        let mut args = vec!["exec".into()];
        if let Some(wd) = workdir {
            args.push("--workdir".into());
            args.push(wd.into());
        }
        args.push(id.as_str().into());
        args.extend(argv.iter().map(|s| (*s).to_owned()));

        let out = Command::new(&self.cli_path)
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
        let mut args = vec!["exec".into(), "-i".into()];
        if let Some(wd) = workdir {
            args.push("--workdir".into());
            args.push(wd.into());
        }
        args.push(id.as_str().into());
        args.extend(argv.iter().map(|s| (*s).to_owned()));

        let mut child = Command::new(&self.cli_path)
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
        let _ = self.run_checked(&["stop".into(), id.as_str().into()]);
        Ok(())
    }

    fn destroy(&self, id: &ContainerId, _workspace_volume: Option<&str>) -> Result<()> {
        let _ = self.run_checked(&["delete".into(), "--force".into(), id.as_str().into()]);
        Ok(())
    }

    fn list_managed(&self) -> Result<Vec<ManagedContainer>> {
        let out = self.run_checked(&["list".into(), "--all".into(), "--format".into(), "json".into()])?;
        let v: serde_json::Value = serde_json::from_str(out.stdout_lossy().trim()).unwrap_or_default();
        let mut items = Vec::new();
        for entry in v.as_array().into_iter().flatten() {
            let labels = &entry["configuration"]["labels"];
            if labels[LABEL_MANAGED].as_str() != Some("true") {
                continue;
            }
            items.push(ManagedContainer {
                id: ContainerId(
                    entry["configuration"]["id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                ),
                name: entry["configuration"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                session_id: labels[LABEL_SESSION_ID]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                host_pid: labels[LABEL_HOST_PID]
                    .as_str()
                    .and_then(|s| s.parse::<u32>().ok()),
                network: labels[LABEL_NETWORK]
                    .as_str()
                    .unwrap_or("offline")
                    .to_owned(),
                status: entry["status"].as_str().unwrap_or("unknown").to_owned(),
            });
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::NetworkProfile;

    #[test]
    fn apple_container_create_args_enforce_non_root_readonly_and_network_none() {
        let cfg = IsolationConfig {
            session_id: "apple01".into(),
            network: NetworkProfile::Offline,
            ..IsolationConfig::default()
        };
        let args = build_apple_create_args(&cfg, 777).unwrap();
        let joined = args.join(" ");
        assert!(args.iter().any(|a| a == "--read-only"));
        assert!(joined.contains("--user 1000:1000"));
        assert!(joined.contains("--network none"));
        assert!(joined.contains("korupsi.isolation=true"));
        assert!(joined.contains("korupsi.host_pid=777"));
        assert!(!joined.contains("docker.sock"));
        assert!(!joined.contains("ssh-auth.sock"));
    }
}
