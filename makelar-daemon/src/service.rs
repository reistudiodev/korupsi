//! OS background service installer (`launchd` on macOS, `systemd --user` on
//! Linux) so `makelar-daemon` keeps sessions and cron schedules alive even when
//! Korupsi Editor is closed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LAUNCHD_LABEL: &str = "com.korupsi.makelar-daemon";
pub const SYSTEMD_UNIT: &str = "makelar-daemon.service";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSpec {
    pub platform: &'static str,
    pub unit_path: PathBuf,
    pub content: String,
}

pub fn render_launchd_plist(binary: &Path, data_dir: &Path, log_dir: &Path) -> String {
    let bin = xml_escape(&binary.display().to_string());
    let data = xml_escape(&data_dir.display().to_string());
    let stdout = xml_escape(&log_dir.join("makelar-daemon.out.log").display().to_string());
    let stderr = xml_escape(&log_dir.join("makelar-daemon.err.log").display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>start</string>
    <string>--data-dir</string>
    <string>{data}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>{stdout}</string>
  <key>StandardErrorPath</key>
  <string>{stderr}</string>
</dict>
</plist>
"#
    )
}

pub fn render_systemd_unit(binary: &Path, data_dir: &Path) -> String {
    format!(
        "[Unit]\nDescription=Korupsi Makelar Background Daemon\nAfter=network.target\n\n[Service]\nExecStart={} start --data-dir {}\nRestart=on-failure\nRestartSec=3\n\n[Install]\nWantedBy=default.target\n",
        binary.display(),
        data_dir.display()
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn default_service_spec(home: &Path, binary: &Path, data_dir: &Path) -> ServiceSpec {
    if cfg!(target_os = "macos") {
        let log_dir = home.join("Library").join("Logs").join("Korupsi");
        ServiceSpec {
            platform: "launchd",
            unit_path: home
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{LAUNCHD_LABEL}.plist")),
            content: render_launchd_plist(binary, data_dir, &log_dir),
        }
    } else {
        ServiceSpec {
            platform: "systemd-user",
            unit_path: home
                .join(".config")
                .join("systemd")
                .join("user")
                .join(SYSTEMD_UNIT),
            content: render_systemd_unit(binary, data_dir),
        }
    }
}

/// Writes the OS service unit file and optionally registers it with launchctl/systemctl.
pub fn install_service(home: &Path, binary: &Path, data_dir: &Path, activate: bool) -> Result<ServiceSpec, String> {
    let spec = default_service_spec(home, binary, data_dir);
    if let Some(parent) = spec.unit_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create service dir: {e}"))?;
    }
    if cfg!(target_os = "macos") {
        let _ = fs::create_dir_all(home.join("Library").join("Logs").join("Korupsi"));
    }
    fs::write(&spec.unit_path, &spec.content).map_err(|e| format!("write service unit: {e}"))?;
    if activate {
        if cfg!(target_os = "macos") {
            let _ = Command::new("launchctl")
                .args(["unload", "-w", &spec.unit_path.to_string_lossy()])
                .output();
            let out = Command::new("launchctl")
                .args(["load", "-w", &spec.unit_path.to_string_lossy()])
                .output()
                .map_err(|e| format!("launchctl load: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "launchctl load failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        } else if cfg!(target_os = "linux") {
            let _ = Command::new("systemctl").args(["--user", "daemon-reload"]).output();
            let out = Command::new("systemctl")
                .args(["--user", "enable", "--now", SYSTEMD_UNIT])
                .output()
                .map_err(|e| format!("systemctl enable: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "systemctl enable failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
    }
    Ok(spec)
}

pub fn uninstall_service(home: &Path, deactivate: bool) -> Result<PathBuf, String> {
    let spec = default_service_spec(home, Path::new("makelar-daemon"), Path::new("."));
    if deactivate && spec.unit_path.exists() {
        if cfg!(target_os = "macos") {
            let _ = Command::new("launchctl")
                .args(["unload", "-w", &spec.unit_path.to_string_lossy()])
                .output();
        } else if cfg!(target_os = "linux") {
            let _ = Command::new("systemctl")
                .args(["--user", "disable", "--now", SYSTEMD_UNIT])
                .output();
        }
    }
    if spec.unit_path.exists() {
        fs::remove_file(&spec.unit_path).map_err(|e| format!("remove service unit: {e}"))?;
    }
    Ok(spec.unit_path)
}

pub fn is_service_installed(home: &Path) -> bool {
    default_service_spec(home, Path::new("makelar-daemon"), Path::new("."))
        .unit_path
        .exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_and_installs_service_unit_in_temp_home() {
        let dir = std::env::temp_dir().join(format!("makelar-svc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bin = Path::new("/usr/local/bin/makelar-daemon");
        let data = dir.join("data");

        let plist = render_launchd_plist(bin, &data, &dir.join("logs"));
        assert!(plist.contains(LAUNCHD_LABEL));
        assert!(plist.contains("<key>KeepAlive</key>"));
        let unit = render_systemd_unit(bin, &data);
        assert!(unit.contains("ExecStart=/usr/local/bin/makelar-daemon start"));

        assert!(!is_service_installed(&dir));
        let spec = install_service(&dir, bin, &data, false).expect("install");
        assert!(spec.unit_path.exists());
        assert!(is_service_installed(&dir));

        uninstall_service(&dir, false).expect("uninstall");
        assert!(!is_service_installed(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
