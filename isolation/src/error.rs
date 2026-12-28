//! Typed error hierarchy for `korupsi-isolation`.

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum IsolationError {
    #[error("no supported container runtime found (install Kiri via `brew install --cask libracoder/kiri/kiri`, or start OrbStack/Colima/Docker)")]
    RuntimeNotFound,

    #[error("container runtime command failed ({command}): {stderr}")]
    RuntimeCommand { command: String, stderr: String },

    #[error("security policy violation: {0}")]
    PolicyViolation(String),

    #[error("unsafe ingest rejected ({path}): {reason}")]
    UnsafeIngest { path: PathBuf, reason: String },

    #[error("egress proxy error: {0}")]
    Proxy(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, IsolationError>;
