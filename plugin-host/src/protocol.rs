//! Messages between the app and plugin-host: JSON Lines on stdin/stdout.
//! The table in plan.md §5.1 is the contract; fields are only ever added.

use std::io::{self, Write};

use serde::Deserialize;
use serde_json::Value;

/// app → host.
#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
pub enum Command {
    #[serde(rename = "spawn")]
    Spawn { plugin: SpawnConfig },
    #[serde(rename = "kill")]
    Kill { name: String },
    #[serde(rename = "ui:event")]
    UiEvent {
        plugin: String,
        #[serde(default)]
        params: Value,
    },
    /// The editor's answer to a plugin's `editor:request` (`{id, result}` or
    /// `{id, error}`), passed on as an `editor:response` notification.
    #[serde(rename = "editor:response")]
    EditorResponse {
        plugin: String,
        #[serde(default)]
        params: Value,
    },
    /// Something changed in the editor the plugin may care about (the
    /// active file), passed on as an `editor:event` notification.
    #[serde(rename = "editor:event")]
    EditorEvent {
        plugin: String,
        #[serde(default)]
        params: Value,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpawnConfig {
    pub name: String,
    /// Absolute path of the plugin executable.
    pub entry: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Passed through from the manifest; enforced in.
    #[expect(dead_code, reason = "part of the wire format; read by plugins, not the host")]
    #[serde(default)]
    pub permissions: Value,
    #[serde(default)]
    pub limits: Limits,
    /// Folder the user opened; the plugin runs there if it may read it.
    #[serde(default)]
    pub workspace: Option<String>,
    /// What the user allowed (asked by the editor). Default: nothing.
    #[serde(default)]
    pub grants: crate::sandbox::Grants,
    /// Names the plugin's private data folder; defaults to `name`. The
    /// editor runs one instance per workspace but one data folder per plugin.
    #[serde(default)]
    pub data_name: Option<String>,
}

/// Per-plugin resource policy. The app sends none and gets the defaults;
/// tests shrink them.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Limits {
    /// Physical footprint above which the plugin is killed.
    pub memory_mb: u64,
    /// Lifetime CPU seconds (RLIMIT_CPU): stops runaway loops. 0 = none
    /// (long-lived agents).
    pub cpu_secs: u64,
    /// No UI traffic for this long → stopped to free memory. 0 = never.
    pub idle_secs: u64,
    /// RLIMIT_NOFILE.
    pub open_files: u64,
    pub heartbeat_secs: u64,
    pub heartbeat_timeout_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { memory_mb: 512, cpu_secs: 300, idle_secs: 300, open_files: 64, heartbeat_secs: 10, heartbeat_timeout_secs: 30 }
    }
}

/// host → app. The stdout lock is held for the whole line, so messages
/// from the per-plugin reader threads never interleave.
pub fn emit(msg: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{msg}");
    let _ = out.flush();
}

pub fn emit_error(plugin: Option<&str>, message: impl Into<String>) {
    let mut msg = serde_json::json!({ "type": "error", "message": message.into() });
    if let Some(p) = plugin {
        msg["plugin"] = Value::String(p.to_string());
    }
    emit(&msg);
}
