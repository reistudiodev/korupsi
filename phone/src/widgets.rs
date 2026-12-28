//! The Home Screen widgets agents made for the phone: the
//! `phone_widget` tool (agent-runtime) writes `~/.korupsi/phone/widgets.json`;
//! phones get the list with their welcome and again whenever it changes.

use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

/// `~/.korupsi/phone`; that it exists tells agents a phone is set up here.
pub fn dir() -> PathBuf {
    crate::session::home().join(".korupsi").join("phone")
}

pub fn path() -> PathBuf {
    dir().join("widgets.json")
}

pub fn load() -> Vec<Value> {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["widgets"].as_array().cloned())
        .unwrap_or_default()
}

/// When the file last changed (`None`: there is none).
pub fn stamp() -> Option<SystemTime> {
    std::fs::metadata(path()).and_then(|m| m.modified()).ok()
}
