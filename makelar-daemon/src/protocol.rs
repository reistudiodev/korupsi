//! Wire protocol, authentication token, and paths for `makelar-daemon`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Default daemon runtime directory (`~/.korupsi/daemon`).
pub fn default_daemon_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".korupsi").join("daemon")
}

pub fn default_socket_path(dir: &Path) -> PathBuf {
    dir.join("makelar.sock")
}

pub fn default_token_path(dir: &Path) -> PathBuf {
    dir.join("daemon.token")
}

/// Generates a 256-bit cryptographically random hex token.
pub fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("rng error: {e}"))?;
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Loads or creates the per-user daemon auth token with strict `0600` permissions on Unix.
pub fn load_or_create_token(dir: &Path) -> Result<String, String> {
    fs::create_dir_all(dir).map_err(|e| format!("create daemon dir: {e}"))?;
    set_dir_mode_0700(dir);
    let path = default_token_path(dir);
    if let Ok(existing) = fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() >= 32 {
            return Ok(trimmed.to_string());
        }
    }
    let token = generate_token()?;
    fs::write(&path, format!("{token}\n")).map_err(|e| format!("write daemon token: {e}"))?;
    set_file_mode_0600(&path);
    Ok(token)
}

pub fn read_token(dir: &Path) -> Option<String> {
    fs::read_to_string(default_token_path(dir))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(unix)]
pub fn set_file_mode_0600(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub fn set_file_mode_0600(_path: &Path) {}

#[cfg(unix)]
pub fn set_dir_mode_0700(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
pub fn set_dir_mode_0700(_path: &Path) {}

/// Constant-time token comparison.
pub fn verify_token(expected: &str, supplied: &str) -> bool {
    let a = expected.as_bytes();
    let b = supplied.as_bytes();
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionParams {
    #[serde(default)]
    pub workspace: String,
    #[serde(default = "default_engine")]
    pub engine: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    /// The caller's own id for this launch: launching again
    /// with it returns the same conversation instead of a second one.
    #[serde(default)]
    pub client_request_id: Option<String>,
}

fn default_engine() -> String {
    "api".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApproval {
    pub id: String,
    pub session_id: String,
    pub tool: String,
    pub input: Value,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonEvent {
    pub seq: u64,
    pub at: u64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub engine: String,
    pub model: String,
    pub status: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub event_count: usize,
    pub pending_approvals: Vec<PendingApproval>,
    pub last_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub version: String,
    pub pid: u32,
    pub uptime_secs: u64,
    pub session_count: usize,
    pub running_sessions: usize,
    pub pending_approvals: usize,
    pub phone_status: String,
    pub phone_pair_url: Option<String>,
    pub phone_code: Option<String>,
}
