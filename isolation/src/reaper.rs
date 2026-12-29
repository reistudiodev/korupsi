//! Orphan container & ephemeral volume reaper.
//!
//! If Korupsi crashes (`SIGKILL` / power loss) while an isolated container is
//! running, the next startup scans containers labeled `korupsi.isolation=true`
//! and destroys any container whose owning `korupsi.host_pid` is no longer alive.

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::runtime::{ContainerRuntime, ManagedContainer};

/// Summary of one orphan-cleanup pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReapReport {
    pub inspected: usize,
    pub destroyed_ids: Vec<String>,
    pub kept_live_ids: Vec<String>,
}

/// Cleans up orphaned isolated containers left behind by dead host processes.
pub struct Reaper;

impl Reaper {
    /// Scans `runtime` for managed containers whose `host_pid` is no longer alive
    /// (never touching containers owned by the current process or another live
    /// Korupsi process) and destroys both container and workspace volume.
    pub fn reap_orphans(runtime: &dyn ContainerRuntime) -> Result<ReapReport> {
        Self::reap_with_liveness(runtime, std::process::id(), is_pid_alive)
    }

    /// Testable variant accepting a custom PID liveness predicate.
    pub fn reap_with_liveness<F>(
        runtime: &dyn ContainerRuntime,
        current_pid: u32,
        pid_alive: F,
    ) -> Result<ReapReport>
    where
        F: Fn(u32) -> bool,
    {
        let containers = runtime.list_managed()?;
        let mut report = ReapReport {
            inspected: containers.len(),
            ..ReapReport::default()
        };

        for c in containers {
            if is_orphan(&c, current_pid, &pid_alive) {
                let vol = (!c.session_id.is_empty())
                    .then(|| format!("korupsi-iso-ws-{}", c.session_id));
                runtime.destroy(&c.id, vol.as_deref())?;
                report.destroyed_ids.push(c.id.0);
            } else {
                report.kept_live_ids.push(c.id.0);
            }
        }
        Ok(report)
    }
}

fn is_orphan<F: Fn(u32) -> bool>(c: &ManagedContainer, current_pid: u32, pid_alive: &F) -> bool {
    match c.host_pid {
        Some(pid) if pid == current_pid => false,
        Some(pid) => !pid_alive(pid),
        // Missing host_pid label on a managed container is treated as orphan.
        None => true,
    }
}

#[cfg(unix)]
fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // `kill -0 <pid>` checks process existence without sending a signal.
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(unix))]
fn is_pid_alive(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use korupsi_sync::LockExt;

    use super::*;
    use crate::policy::IsolationConfig;
    use crate::runtime::{ContainerId, ExecOutput, RuntimeInfo};

    struct MockRuntime {
        items: Vec<ManagedContainer>,
        destroyed: Mutex<Vec<(String, Option<String>)>>,
    }

    impl ContainerRuntime for MockRuntime {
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
        fn exec_with_stdin(
            &self,
            _: &ContainerId,
            _: &[&str],
            _: Option<&str>,
            _: &[u8],
        ) -> Result<ExecOutput> {
            unimplemented!()
        }
        fn stop(&self, _: &ContainerId) -> Result<()> {
            Ok(())
        }
        fn destroy(&self, id: &ContainerId, vol: Option<&str>) -> Result<()> {
            self.destroyed
                .locked()
                .push((id.0.clone(), vol.map(str::to_owned)));
            Ok(())
        }
        fn list_managed(&self) -> Result<Vec<ManagedContainer>> {
            Ok(self.items.clone())
        }
    }

    #[test]
    fn reaps_dead_pid_containers_and_preserves_live_ones() {
        let rt = MockRuntime {
            items: vec![
                ManagedContainer {
                    id: ContainerId("cid-dead".into()),
                    name: "korupsi-iso-dead".into(),
                    session_id: "dead1".into(),
                    host_pid: Some(99999),
                    network: "offline".into(),
                    status: "Up 2 minutes".into(),
                },
                ManagedContainer {
                    id: ContainerId("cid-self".into()),
                    name: "korupsi-iso-self".into(),
                    session_id: "self1".into(),
                    host_pid: Some(1000),
                    network: "offline".into(),
                    status: "Up 1 minute".into(),
                },
                ManagedContainer {
                    id: ContainerId("cid-other-live".into()),
                    name: "korupsi-iso-live".into(),
                    session_id: "live1".into(),
                    host_pid: Some(2000),
                    network: "registry-only".into(),
                    status: "Up 1 minute".into(),
                },
            ],
            destroyed: Mutex::new(Vec::new()),
        };

        let report = Reaper::reap_with_liveness(&rt, 1000, |pid| pid == 2000).unwrap();
        assert_eq!(report.inspected, 3);
        assert_eq!(report.destroyed_ids, vec!["cid-dead"]);
        assert_eq!(report.kept_live_ids, vec!["cid-self", "cid-other-live"]);

        let destroyed = rt.destroyed.lock().unwrap();
        assert_eq!(
            destroyed.as_slice(),
            &[("cid-dead".into(), Some("korupsi-iso-ws-dead1".into()))]
        );
    }
}
