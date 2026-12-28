//! Write a Korupsi plugin by implementing [`Plugin`] and calling [`run`]:
//!
//! ```no_run
//! use korupsi_plugin_sdk::{run, send_ui_update, Plugin};
//! use serde_json::{json, Value};
//!
//! struct Hello;
//! impl Plugin for Hello {
//!     fn on_ui_event(&mut self, params: Value) {
//!         if params["type"] == "hello" {
//!             send_ui_update(json!({ "type": "hello:reply", "text": "hi" }));
//!         }
//!     }
//! }
//!
//! fn main() { run(Hello) }
//! ```
//!
//! stdout carries the protocol, so log with `eprintln!` (it goes to the
//! plugin's log file).
//!
//! For a native panel (drawn by the editor with SwiftUI, no WebView) use
//! [`app::run_app`] with the builders in [`view`].

pub mod app;
pub mod chatlog;
pub mod dirs;
pub mod editor;
pub mod exe;
pub mod keys;
pub mod markdown;
pub mod preview;
pub mod protocol;
pub mod sys;
pub mod trust;
mod ui;
pub mod view;

use std::io::{self, BufRead, Write};

use serde::Serialize;
use serde_json::Value;

use protocol::{Incoming, InitializeParams, Response, RpcError};
pub use ui::{editor_request, send_notify, send_ui_update};

pub trait Plugin {
    /// Called once, before any other message.
    fn on_initialize(&mut self, params: &InitializeParams) {
        let _ = params;
    }

    /// A request from the host; the result is sent back as the response.
    fn on_request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let _ = params;
        Err(format!("method not found: {method}"))
    }

    /// An event from the plugin's panel (`postMessage` in the WebView).
    /// Reply with [`send_ui_update`].
    fn on_ui_event(&mut self, params: Value) {
        let _ = params;
    }

    /// The editor's answer to [`editor::request_tagged`].
    fn on_editor_reply(&mut self, tag: &str, reply: editor::Reply) {
        let _ = (tag, reply);
    }

    /// Something changed in the editor: `{type: "activeFile", path}` when
    /// the user switches tabs (`path` null for no file). Needs editor access.
    fn on_editor_event(&mut self, params: Value) {
        let _ = params;
    }
}

/// Runs the message loop until the host closes stdin.
pub fn run<P: Plugin>(mut plugin: P) {
    editor::mark_loop_thread();
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Incoming = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("plugin: ignoring malformed message: {e}");
                continue;
            }
        };

        let outcome = match msg.method.as_str() {
            "initialize" => {
                let params = serde_json::from_value(msg.params).unwrap_or_default();
                plugin.on_initialize(&params);
                Ok(Value::Null)
            }
            // Host heartbeat. Answered here so a plugin busy in its own
            // handler is (correctly) reported as unresponsive.
            "ping" => Ok(Value::String("pong".into())),
            "ui:event" => {
                plugin.on_ui_event(msg.params);
                Ok(Value::Null)
            }
            "editor:response" => {
                if let Some((tag, reply)) = editor::take_response(&msg.params) {
                    plugin.on_editor_reply(&tag, reply);
                }
                Ok(Value::Null)
            }
            "editor:event" => {
                plugin.on_editor_event(msg.params);
                Ok(Value::Null)
            }
            other => plugin.on_request(other, msg.params),
        };

        // Notifications get no response.
        if let Some(id) = msg.id {
            let response = match outcome {
                Ok(result) => Response { jsonrpc: "2.0", id, result: Some(result), error: None },
                Err(message) => Response {
                    jsonrpc: "2.0",
                    id,
                    result: None,
                    error: Some(RpcError { code: -32601, message }),
                },
            };
            write_message(&response);
        }
    }
}

/// Writes one message as one line. The stdout lock is held for the whole
/// line, so messages from other threads never interleave.
pub(crate) fn write_message<T: Serialize>(msg: &T) {
    let Ok(line) = serde_json::to_string(msg) else { return };
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Writes a notification (`{"jsonrpc":"2.0","method":…,"params":…}`).
pub(crate) fn write_notification(method: &str, params: Value) {
    write_message(&protocol::Notification { jsonrpc: "2.0", method, params });
}

/// The user's home folder: `HOME`, else `USERPROFILE` (Windows sets only
/// that one).
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(std::path::PathBuf::from)
}
