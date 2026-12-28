//! Local IPC client for attaching to `makelar-daemon` over the `0600` Unix
//! domain socket.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::protocol::{
    default_daemon_dir, default_socket_path, read_token, CreateSessionParams, DaemonEvent,
    DaemonStatus, SessionSummary,
};

#[derive(Debug, Clone)]
pub struct DaemonClient {
    pub socket_path: PathBuf,
    pub token: String,
}

impl DaemonClient {
    pub fn from_dir(dir: &Path) -> Result<Self, String> {
        let token = read_token(dir)
            .ok_or_else(|| format!("daemon token not found in {}", dir.display()))?;
        Ok(Self {
            socket_path: default_socket_path(dir),
            token,
        })
    }

    pub fn default_local() -> Result<Self, String> {
        Self::from_dir(&default_daemon_dir())
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            let mut stream = UnixStream::connect(&self.socket_path)
                .map_err(|e| format!("connect daemon socket {}: {e}", self.socket_path.display()))?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let req = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "token": self.token,
                "method": method,
                "params": params,
            });
            let line = format!("{req}\n");
            stream.write_all(line.as_bytes()).map_err(|e| format!("write daemon: {e}"))?;
            stream.flush().map_err(|e| format!("flush daemon: {e}"))?;
            let mut reader = BufReader::new(stream);
            let mut resp_line = String::new();
            reader.read_line(&mut resp_line).map_err(|e| format!("read daemon: {e}"))?;
            let v: Value = serde_json::from_str(resp_line.trim())
                .map_err(|e| format!("invalid daemon JSON: {e}"))?;
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                return Err(err["message"].as_str().unwrap_or("daemon error").to_string());
            }
            Ok(v["result"].clone())
        }
        #[cfg(not(unix))]
        {
            let _ = (method, params);
            Err("Unix domain socket daemon client is currently supported on Unix/macOS".into())
        }
    }

    pub fn ping(&self) -> Result<DaemonStatus, String> {
        let v = self.call("daemon/ping", json!({}))?;
        serde_json::from_value(v).map_err(|e| format!("decode daemon status: {e}"))
    }

    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>, String> {
        let v = self.call("session/list", json!({}))?;
        serde_json::from_value(v["sessions"].clone())
            .map_err(|e| format!("decode sessions: {e}"))
    }

    pub fn create_session(&self, params: &CreateSessionParams) -> Result<SessionSummary, String> {
        let v = self.call("session/create", serde_json::to_value(params).unwrap_or_default())?;
        serde_json::from_value(v).map_err(|e| format!("decode created session: {e}"))
    }

    pub fn send_prompt(&self, session_id: &str, prompt: &str) -> Result<Value, String> {
        self.call("session/send", json!({ "sessionId": session_id, "prompt": prompt }))
    }

    pub fn attach_events(&self, session_id: &str, from_seq: u64) -> Result<Vec<DaemonEvent>, String> {
        let v = self.call("session/attach", json!({ "sessionId": session_id, "fromSeq": from_seq }))?;
        serde_json::from_value(v["events"].clone()).map_err(|e| format!("decode events: {e}"))
    }

    pub fn approve(&self, session_id: &str, approval_id: &str, allow: bool, reason: Option<&str>) -> Result<Value, String> {
        self.call(
            "session/approve",
            json!({ "sessionId": session_id, "approvalId": approval_id, "allow": allow, "reason": reason }),
        )
    }

    pub fn stop_session(&self, session_id: &str) -> Result<Value, String> {
        self.call("session/stop", json!({ "sessionId": session_id }))
    }

    pub fn phone_status(&self) -> Result<Value, String> {
        self.call("phone/status", json!({}))
    }
}
