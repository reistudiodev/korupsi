//! plugin-host: runs Korupsi plugins in separate, resource-limited
//! processes. The app talks to it over stdin/stdout (JSON Lines, see
//! `protocol`); each plugin talks to it over its own stdio (JSON-RPC).
//! When the app goes away (stdin EOF), every plugin is stopped.
//!
//! Usage: plugin-host [--log-dir DIR]

mod appcontainer;
#[cfg(target_os = "linux")]
mod landlock;
mod monitor;
mod paths;
mod process;
mod protocol;
mod sandbox;
mod supervisor;

use std::io::{self, BufRead};
use std::path::PathBuf;

use serde_json::json;

use protocol::{emit, emit_error, Command};
use supervisor::KillReason;

fn main() {
    // Started as the Linux sandbox launcher for one plugin (see `landlock`).
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(landlock::LAUNCHER_FLAG) {
            landlock::launch(args);
        }
    }
    // Uninstalling a plugin: take back its AppContainer grants (Windows).
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(appcontainer::FORGET_FLAG) {
            appcontainer::forget_main(args);
        }
    }
    // The same on Windows, with an AppContainer.
    #[cfg(windows)]
    {
        let mut args = std::env::args().skip(1);
        if args.next().as_deref() == Some(appcontainer::LAUNCHER_FLAG) {
            appcontainer::launch(args);
        }
    }
    supervisor::state().log_dir = Some(log_dir());
    monitor::start();
    emit(&json!({ "type": "host:ready", "version": env!("CARGO_PKG_VERSION") }));

    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let command: Command = match serde_json::from_str(&line) {
            Ok(c) => c,
            Err(e) => {
                emit_error(None, format!("invalid message: {e}"));
                continue;
            }
        };
        match command {
            Command::Spawn { plugin } => {
                let name = plugin.name.clone();
                if let Err(e) = supervisor::spawn_plugin(plugin, true) {
                    emit_error(Some(&name), e);
                }
            }
            Command::Kill { name } => supervisor::kill_plugin(&name, None, KillReason::User),
            Command::UiEvent { plugin, params } => {
                if let Err(e) = supervisor::forward_to_plugin(&plugin, "ui:event", params) {
                    emit_error(Some(&plugin), e);
                }
            }
            // A plugin stopped meanwhile simply misses these: no error.
            Command::EditorResponse { plugin, params } => {
                let _ = supervisor::forward_to_plugin(&plugin, "editor:response", params);
            }
            Command::EditorEvent { plugin, params } => {
                let _ = supervisor::forward_to_plugin(&plugin, "editor:event", params);
            }
        }
    }

    supervisor::shutdown_all();
}

/// `--log-dir DIR`, else the platform's log folder (`paths::log_root`).
fn log_dir() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--log-dir" {
            if let Some(dir) = args.next() {
                return PathBuf::from(dir);
            }
        }
    }
    paths::log_root()
}
