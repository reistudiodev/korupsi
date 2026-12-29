//! A Language Server Protocol client for the editor: language servers
//! (rust-analyzer, typescript-language-server, pyright, gopls, clangd,
//! sourcekit-lsp…) started per project root, documents kept in sync with
//! incremental changes, and what the servers send back (diagnostics) or
//! answer (completion, hover, definitions…).
//!
//! [`Lsp`] is the entry point: every call returns at once; the work runs
//! on its own thread, so a server starting up or slow to answer never
//! holds the editor up. Positions are LSP's: 0-based lines and UTF-16
//! columns.

pub mod client;
pub mod error;
pub mod config;
pub mod manager;
pub mod types;

pub use client::{LspClient, ServerEvent};
pub use config::{Config, ServerConfig};
pub use error::LspError;
pub use manager::{Event, Lsp, Responder};
pub use types::{Diagnostic, Position, Range, Severity, TextChange};

/// `file://` URI of an absolute path (percent-encoding what URIs can't hold).
pub fn path_to_uri(path: &std::path::Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from(if s.starts_with('/') { "file://" } else { "file:///" });
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The path of a `file://` URI; `None` for other schemes.
pub fn uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let s = String::from_utf8_lossy(&out).into_owned();
    // file:///C:/x on Windows.
    let s = if s.len() > 2 && s.as_bytes()[0] == b'/' && s.as_bytes()[2] == b':' { s[1..].to_owned() } else { s };
    Some(std::path::PathBuf::from(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip() {
        let p = std::path::Path::new("/tmp/a b/ü.rs");
        let uri = path_to_uri(p);
        assert_eq!(uri, "file:///tmp/a%20b/%C3%BC.rs");
        assert_eq!(uri_to_path(&uri).unwrap(), p);
        assert!(uri_to_path("untitled:1").is_none());
    }
}
