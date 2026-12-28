//! Append-only structured audit log for agent tool executions and permission
//! decisions (`<data_dir>/audit/<ws-hash>.jsonl`).
//!
//! Secret values stored in `korupsi-vault` are automatically scrubbed before
//! any entry is written to disk.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    pub at: u64,
    pub engine: String,
    pub model: String,
    pub session_id: String,
    pub tool: String,
    pub target: String,
    /// `"auto"`, `"manual"`, `"denied"`, or `"executed"`.
    pub decision: String,
    pub is_error: bool,
    pub summary: String,
}

/// Stable short hash for a workspace path (or `"global"` when none).
pub fn workspace_slug(workspace: Option<&str>) -> String {
    let Some(ws) = workspace.map(str::trim).filter(|w| !w.is_empty()) else {
        return "global".to_string();
    };
    let hash = Sha256::digest(ws.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &hash[..8] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn log_path(data_dir: &Path, workspace: Option<&str>) -> PathBuf {
    data_dir.join("audit").join(format!("{}.jsonl", workspace_slug(workspace)))
}

pub fn csv_export_path(data_dir: &Path, workspace: Option<&str>) -> PathBuf {
    data_dir.join("audit").join(format!("{}.csv", workspace_slug(workspace)))
}

/// Extracts a concise human-readable target from a tool's JSON input
/// (file path, shell command, URL, or query).
pub fn target_from_input(input: &Value) -> String {
    for key in ["file_path", "path", "command", "url", "pattern", "query"] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return truncate(trimmed, 160);
            }
        }
    }
    String::new()
}

fn truncate(s: &str, max_chars: usize) -> String {
    let single = s.replace(['\n', '\r'], " ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let mut out: String = single.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Appends one scrubbed audit record to `<data_dir>/audit/<ws-hash>.jsonl`.
pub fn append(data_dir: &Path, workspace: Option<&str>, entry: &AuditEntry) {
    let path = log_path(data_dir, workspace);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let vault = korupsi_vault::Vault::open(data_dir, "makelar-mcp");
    let at = if entry.at > 0 {
        entry.at
    } else {
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
    };
    let target = vault.scrub(&truncate(&entry.target, 200));
    let summary = vault.scrub(&truncate(&entry.summary, 240));
    let line = json!({
        "at": at,
        "engine": entry.engine,
        "model": entry.model,
        "sessionId": entry.session_id,
        "tool": entry.tool,
        "target": target,
        "decision": entry.decision,
        "isError": entry.is_error,
        "summary": summary,
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

/// Reads the most recent `limit` audit entries (newest first) along with total
/// entry count in the workspace log.
pub fn recent(data_dir: &Path, workspace: Option<&str>, limit: usize) -> (usize, Vec<AuditEntry>) {
    let Ok(text) = fs::read_to_string(log_path(data_dir, workspace)) else {
        return (0, Vec::new());
    };
    let mut parsed: Vec<AuditEntry> = text
        .lines()
        .filter_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            Some(AuditEntry {
                at: v["at"].as_u64().unwrap_or(0),
                engine: v["engine"].as_str().unwrap_or_default().to_string(),
                model: v["model"].as_str().unwrap_or_default().to_string(),
                session_id: v["sessionId"].as_str().unwrap_or_default().to_string(),
                tool: v["tool"].as_str().unwrap_or_default().to_string(),
                target: v["target"].as_str().unwrap_or_default().to_string(),
                decision: v["decision"].as_str().unwrap_or_default().to_string(),
                is_error: v["isError"].as_bool().unwrap_or(false),
                summary: v["summary"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect();
    let total = parsed.len();
    parsed.reverse();
    parsed.truncate(limit);
    (total, parsed)
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Exports the workspace's audit JSONL log to an RFC 4180 CSV file.
pub fn export_csv(data_dir: &Path, workspace: Option<&str>) -> Result<(PathBuf, usize), String> {
    let src = log_path(data_dir, workspace);
    let dest = csv_export_path(data_dir, workspace);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create audit dir: {e}"))?;
    }
    let mut out = String::from("at,engine,model,session_id,tool,target,decision,is_error,summary\n");
    let mut count = 0usize;
    if let Ok(text) = fs::read_to_string(&src) {
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let row = [
                v["at"].as_u64().unwrap_or(0).to_string(),
                csv_escape(v["engine"].as_str().unwrap_or_default()),
                csv_escape(v["model"].as_str().unwrap_or_default()),
                csv_escape(v["sessionId"].as_str().unwrap_or_default()),
                csv_escape(v["tool"].as_str().unwrap_or_default()),
                csv_escape(v["target"].as_str().unwrap_or_default()),
                csv_escape(v["decision"].as_str().unwrap_or_default()),
                v["isError"].as_bool().unwrap_or(false).to_string(),
                csv_escape(v["summary"].as_str().unwrap_or_default()),
            ]
            .join(",");
            out.push_str(&row);
            out.push('\n');
            count += 1;
        }
    }
    fs::write(&dest, out).map_err(|e| format!("write audit csv: {e}"))?;
    Ok((dest, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_scrubs_secrets_and_exports_csv() {
        let dir = std::env::temp_dir().join(format!("makelar-audit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let vault = korupsi_vault::Vault::open(&dir, "makelar-mcp");
        vault.set("gh_pat", "ghp_superSecretToken123456").unwrap();

        append(
            &dir,
            Some("/tmp/project"),
            &AuditEntry {
                at: 1_700_000_001,
                engine: "claude".into(),
                model: "claude-sonnet-4-5".into(),
                session_id: "s1".into(),
                tool: "Bash".into(),
                target: "curl -H 'Authorization: Bearer ghp_superSecretToken123456' https://api.github.com".into(),
                decision: "manual".into(),
                is_error: false,
                summary: "ok, done".into(),
            },
        );
        let (total, entries) = recent(&dir, Some("/tmp/project"), 10);
        assert_eq!(total, 1);
        assert_eq!(entries.len(), 1);
        assert!(!entries[0].target.contains("ghp_superSecretToken123456"));
        assert!(entries[0].target.contains("[REDACTED]"));

        let (csv_path, count) = export_csv(&dir, Some("/tmp/project")).unwrap();
        assert_eq!(count, 1);
        let csv = fs::read_to_string(&csv_path).unwrap();
        assert!(csv.contains("\"ok, done\""));
        assert!(!csv.contains("ghp_superSecretToken123456"));
        let _ = fs::remove_dir_all(&dir);
    }
}
