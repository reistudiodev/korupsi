//! Code Review Graph integration for Claude Code.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn augmented_path() -> String {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        dirs.push(home.join(".gemini/antigravity-ide/bin"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".cargo/bin"));
        dirs.push(home.join(".pyenv/shims"));

        let nvm_versions = home.join(".nvm/versions/node");
        if let Ok(entries) = std::fs::read_dir(&nvm_versions) {
            for entry in entries.flatten() {
                let bin = entry.path().join("bin");
                if bin.is_dir() {
                    dirs.push(bin);
                }
            }
        }
        dirs.push(home.join(".nvm/versions/node/v22.19.0/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/opt/homebrew/sbin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.push(PathBuf::from("/bin"));
    dirs.push(PathBuf::from("/usr/sbin"));
    dirs.push(PathBuf::from("/sbin"));

    let mut parts: Vec<String> = Vec::new();
    for d in dirs {
        let s = d.to_string_lossy().to_string();
        if !parts.contains(&s) {
            parts.push(s);
        }
    }
    if let Ok(cur) = std::env::var("PATH") {
        for p in std::env::split_paths(&cur) {
            let s = p.to_string_lossy().to_string();
            if !parts.contains(&s) {
                parts.push(s);
            }
        }
    }
    parts.join(":")
}

fn command(crg: &Path) -> Command {
    let mut cmd = Command::new(crg);
    cmd.env("PATH", augmented_path());
    cmd
}

pub fn find_binary() -> Option<PathBuf> {
    let path = augmented_path();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("code-review-graph");
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    korupsi_plugin_sdk::exe::is_executable(path)
}

pub fn is_available() -> bool {
    find_binary().is_some()
}

pub fn check_status(workspace: &Path) -> Option<String> {
    let crg = find_binary()?;
    if !workspace.join(".code-review-graph").exists() {
        return Some("Not built yet".to_string());
    }
    let out = command(&crg)
        .arg("status")
        .current_dir(workspace)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return Some("Not built yet".to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut nodes = "";
    let mut edges = "";
    let mut files = "";
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Nodes:") {
            nodes = rest.trim();
        } else if let Some(rest) = line.strip_prefix("Edges:") {
            edges = rest.trim();
        } else if let Some(rest) = line.strip_prefix("Files:") {
            files = rest.trim();
        }
    }
    if !nodes.is_empty() && nodes != "0" {
        Some(format!("{nodes} nodes · {edges} edges · {files} files"))
    } else {
        Some("Empty graph (build required)".to_string())
    }
}

pub fn build(workspace: &Path, platform: &str) -> Result<String, String> {
    let crg = find_binary().ok_or_else(|| "code-review-graph is not installed or not in PATH".to_string())?;
    // Ensure platform MCP is registered
    let _ = command(&crg)
        .args(["install", "--repo", &workspace.to_string_lossy(), "--platform", platform, "-y", "--no-skills", "--no-hooks"])
        .current_dir(workspace)
        .output();
    let out = command(&crg)
        .arg("build")
        .current_dir(workspace)
        .output()
        .map_err(|e| format!("Failed to run code-review-graph build: {e}"))?;
    if out.status.success() {
        let status = check_status(workspace).unwrap_or_else(|| "Built successfully".to_string());
        Ok(status)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(if err.trim().is_empty() { "Build failed with exit code non-zero".to_string() } else { err.to_string() })
    }
}

pub fn update(workspace: &Path) -> Result<String, String> {
    let crg = find_binary().ok_or_else(|| "code-review-graph is not installed or not in PATH".to_string())?;
    let out = command(&crg)
        .arg("update")
        .current_dir(workspace)
        .output()
        .map_err(|e| format!("Failed to run code-review-graph update: {e}"))?;
    if out.status.success() {
        let status = check_status(workspace).unwrap_or_else(|| "Updated successfully".to_string());
        Ok(status)
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(if err.trim().is_empty() { "Update failed with exit code non-zero".to_string() } else { err.to_string() })
    }
}

pub fn register(workspace: &Path, platform: &str) -> Result<String, String> {
    let crg = find_binary().ok_or_else(|| "code-review-graph is not installed or not in PATH".to_string())?;
    let out = command(&crg)
        .args(["install", "--repo", &workspace.to_string_lossy(), "--platform", platform, "-y", "--no-skills", "--no-hooks"])
        .current_dir(workspace)
        .output()
        .map_err(|e| format!("Failed to register platform: {e}"))?;
    if out.status.success() {
        Ok(format!("Successfully registered code-review-graph for {platform}"))
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(if err.trim().is_empty() { "Registration failed".to_string() } else { err.to_string() })
    }
}

pub fn ensure_claude_mcp_registered(install: Option<&crate::claude::Install>, workspace: &Path) -> Result<(), String> {
    let servers = crate::mcp::list_servers(Some(workspace));
    if servers.iter().any(|s| s.name == "code-review-graph") {
        return Ok(());
    }
    let crg = find_binary().ok_or_else(|| "code-review-graph not found".to_string())?;
    let bin = install.map(|i| i.binary.as_path());
    crate::mcp::add_server(
        bin,
        Some(workspace),
        "code-review-graph",
        &crg.to_string_lossy(),
        &["serve".to_string()],
        "project",
    )
}
