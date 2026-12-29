//! JSON-RPC wire protocol & strict workspace path containment shared between
//! the host [`crate::IsoClient`] and the in-container `korupsi-iso-agent` daemon.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{IsolationError, Result};

/// Maximum file size returned by `fs.read` (20 MiB).
pub const MAX_READ_BYTES: usize = 20 * 1024 * 1024;

/// One directory entry inside `/workspace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsEntry {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub ignored: bool,
}

/// One search match returned by `search.grep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchMatch {
    pub rel_path: String,
    pub line: usize,
    pub column: usize,
    pub text: String,
}

/// One changed path from `git status --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusEntry {
    pub rel_path: String,
    pub index: char,
    pub worktree: char,
}

/// Listening TCP port discovered inside the container via `/proc/net/tcp*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningPort {
    pub port: u16,
    pub ipv6: bool,
    pub local_addr: String,
}

/// Request envelope sent from host to `korupsi-iso-agent` (JSON Lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum IsoRequest {
    Ping,
    FsList {
        rel_path: String,
    },
    FsRead {
        rel_path: String,
    },
    FsWrite {
        rel_path: String,
        /// Base64-encoded bytes (or raw UTF-8 when `is_utf8` is true).
        content: String,
        #[serde(default)]
        is_base64: bool,
    },
    FsMkdir {
        rel_path: String,
    },
    FsRename {
        from_rel: String,
        to_rel: String,
    },
    FsDelete {
        rel_path: String,
    },
    SearchGrep {
        query: String,
        #[serde(default = "default_max_matches")]
        max_matches: usize,
    },
    GitStatus,
    GitDiff {
        #[serde(default)]
        staged: bool,
    },
    NetListeningPorts,
}

fn default_max_matches() -> usize {
    200
}

/// Response envelope returned by `korupsi-iso-agent` (JSON Lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IsoResponse {
    Pong { version: String },
    Entries { entries: Vec<FsEntry> },
    FileContent { content: String, is_base64: bool, size: u64 },
    Ok,
    Matches { matches: Vec<SearchMatch> },
    GitStatus { entries: Vec<GitStatusEntry> },
    GitDiff { diff: String },
    ListeningPorts { ports: Vec<ListeningPort> },
    Error { code: String, message: String },
}

/// Resolves `rel_path` strictly inside `workspace_root`.
/// Rejects `..`, leading `/`, Windows prefixes, NUL bytes, and any existing
/// symlink whose canonical target escapes `workspace_root`.
pub fn resolve_contained_path(workspace_root: &Path, rel_path: &str) -> Result<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.contains('\0') {
        return Err(IsolationError::PolicyViolation(
            "path contains NUL byte".into(),
        ));
    }
    if trimmed.is_empty() || trimmed == "." {
        return Ok(workspace_root.to_path_buf());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(IsolationError::PolicyViolation(format!(
            "OutsideWorkspace: absolute path `{trimmed}` rejected"
        )));
    }
    let normalized = trimmed.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(IsolationError::PolicyViolation(format!(
                    "OutsideWorkspace: path traversal in `{trimmed}` rejected"
                )));
            }
        }
    }

    let joined = workspace_root.join(&clean);
    let canon_root = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());

    // If target exists, verify canonical path stays within canonical workspace_root.
    if joined.exists() || joined.symlink_metadata().is_ok() {
        let canon_target = std::fs::canonicalize(&joined).map_err(|_| {
            IsolationError::PolicyViolation(format!(
                "OutsideWorkspace: broken or escaping symlink `{trimmed}`"
            ))
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err(IsolationError::PolicyViolation(format!(
                "OutsideWorkspace: symlink `{trimmed}` escapes workspace"
            )));
        }
    } else if let Some(parent) = joined.parent() {
        if parent.exists() {
            let canon_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
            if !canon_parent.starts_with(&canon_root) {
                return Err(IsolationError::PolicyViolation(format!(
                    "OutsideWorkspace: parent of `{trimmed}` escapes workspace"
                )));
            }
        }
    }

    Ok(joined)
}

/// Parses Linux `/proc/net/tcp` (or `/proc/net/tcp6`) text into listening
/// TCP ports (`st == "0A"` = `TCP_LISTEN`). Pure function for unit testing.
#[must_use]
pub fn parse_proc_net_tcp(content: &str, ipv6: bool) -> Vec<ListeningPort> {
    let mut ports = Vec::new();
    for line in content.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // State 0A = TCP_LISTEN
        if !cols[3].eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((addr_hex, port_hex)) = cols[1].split_once(':') else { continue };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else { continue };
        if port == 0 || ports.iter().any(|p: &ListeningPort| p.port == port && p.ipv6 == ipv6) {
            continue;
        }
        let local_addr = if ipv6 {
            "::".to_owned()
        } else {
            decode_proc_ipv4(addr_hex).unwrap_or_else(|| "0.0.0.0".to_owned())
        };
        ports.push(ListeningPort {
            port,
            ipv6,
            local_addr,
        });
    }
    ports.sort_by_key(|p| p.port);
    ports
}

fn decode_proc_ipv4(hex: &str) -> Option<String> {
    if hex.len() != 8 {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    let b = v.to_le_bytes();
    Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]))
}

/// Minimal base64 encoder (RFC 4648) so `korupsi-iso-agent` needs zero extra deps.
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Minimal base64 decoder (RFC 4648).
pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(IsolationError::PolicyViolation("invalid base64 length".into()));
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0]).ok_or_else(|| IsolationError::PolicyViolation("invalid base64 char".into()))?;
        let b = val(chunk[1]).ok_or_else(|| IsolationError::PolicyViolation("invalid base64 char".into()))?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).ok_or_else(|| IsolationError::PolicyViolation("invalid base64 char".into()))?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).ok_or_else(|| IsolationError::PolicyViolation("invalid base64 char".into()))?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contained_path_blocks_traversal_absolute_and_escaping_symlinks() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("korupsi-proto-ws-{nanos}"));
        let outside = std::env::temp_dir().join(format!("korupsi-proto-out-{nanos}.txt"));
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(&outside, "secret").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws.join("src/escape")).unwrap();

        assert!(resolve_contained_path(&ws, "src/main.rs").is_ok());
        assert!(resolve_contained_path(&ws, ".").is_ok());
        assert!(resolve_contained_path(&ws, "../../etc/shadow").is_err());
        assert!(resolve_contained_path(&ws, "/etc/passwd").is_err());
        assert!(resolve_contained_path(&ws, "src/a\0b").is_err());
        #[cfg(unix)]
        assert!(resolve_contained_path(&ws, "src/escape").is_err());

        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn parses_linux_proc_net_tcp_listening_sockets() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12345
   1: 00000000:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12346
   2: 0100007F:9999 0100007F:0BB8 01 00000000:00000000 00:00000000 00000000  1000        0 12347
";
        let ports = parse_proc_net_tcp(sample, false);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].port, 3000);
        assert_eq!(ports[0].local_addr, "127.0.0.1");
        assert_eq!(ports[1].port, 5173);
        assert_eq!(ports[1].local_addr, "0.0.0.0");
    }

    #[test]
    fn base64_round_trips_binary_and_utf8() {
        let data = b"\x00\x01\xffhello korupsi isolation!";
        let enc = base64_encode(data);
        let dec = base64_decode(&enc).unwrap();
        assert_eq!(dec, data);
    }
}
