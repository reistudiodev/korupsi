//! The editor's connection to `plugin-host`: JSON Lines over its stdin and
//! stdout (see `plugin-host/src/protocol.rs`). One host serves the whole
//! app; it starts on first use, and stops every plugin when the app quits
//! or crashes (its stdin closes).
//!
//! This is the Rust twin of the macOS app's `PluginHostClient.swift`, for
//! the Slint app. Writes go through a thread of their own, so a busy host
//! never stalls the UI; what the host says arrives as [`Event`]s on the
//! callback given to [`HostClient::new`], called on a reader thread (hand
//! it to the UI thread yourself).

pub mod installer;
mod manifest;
pub mod permissions;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{json, Value};

pub use manifest::{discover, InstalledPlugin};

/// What the user allowed a plugin (asked before it first runs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grants {
    pub workspace: WorkspaceAccess,
    pub network: bool,
    pub full_access: bool,
    pub editor: EditorAccess,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceAccess {
    #[default]
    None,
    Read,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorAccess {
    #[default]
    None,
    Read,
    Edit,
}

/// What the app last heard about a plugin instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Running { pid: i32 },
    /// crash, cpu, memory, unresponsive, protocol, idle, user, exit, shutdown.
    Exited { reason: String },
    /// Crashed repeatedly; stays stopped until spawned again explicitly.
    Disabled,
    Failed { message: String },
}

/// Something the host reported.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Ready { version: String },
    Status { plugin: String, status: Status },
    /// A JSON-RPC message from the plugin (`ui:render`, `editor:request`, …).
    Message { plugin: String, payload: Value },
    /// An error about a plugin, or about the host (`plugin` is `None`).
    Error { plugin: Option<String>, message: String },
    /// The host process ended; every plugin went with it. The next send
    /// starts it again.
    HostExited,
}

type Callback = Arc<dyn Fn(Event) + Send + Sync>;

struct Running {
    child: Child,
    tx: Sender<String>,
}

pub struct HostClient {
    binary: PathBuf,
    log_dir: Option<PathBuf>,
    on_event: Callback,
    statuses: Arc<Mutex<HashMap<String, Status>>>,
    host: Mutex<Option<Running>>,
}

impl HostClient {
    /// `binary`: the plugin-host executable (see [`locate_host`]).
    pub fn new(binary: PathBuf, on_event: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Self {
            binary,
            log_dir: None,
            on_event: Arc::new(on_event),
            statuses: Arc::default(),
            host: Mutex::new(None),
        }
    }

    /// Where plugin logs go (the host's own default otherwise).
    pub fn with_log_dir(mut self, dir: PathBuf) -> Self {
        self.log_dir = Some(dir);
        self
    }

    pub fn status(&self, instance: &str) -> Option<Status> {
        self.statuses.lock().unwrap().get(instance).cloned()
    }

    pub fn is_running(&self, instance: &str) -> bool {
        matches!(self.status(instance), Some(Status::Running { .. }))
    }

    /// Starts a plugin instance (one per plugin and workspace), or
    /// re-reports it if it's already running. It gets exactly `grants`.
    pub fn spawn(&self, plugin: &InstalledPlugin, instance: &str, workspace: Option<&str>, grants: Grants) -> Result<(), String> {
        let mut config = json!({
            "name": instance,
            "dataName": plugin.name,
            "entry": plugin.entry.to_string_lossy(),
            "grants": grants,
        });
        if let Some(ws) = workspace {
            config["workspace"] = json!(ws);
        }
        if let Some(limits) = &plugin.limits {
            config["limits"] = limits.clone();
        }
        self.send(json!({ "type": "spawn", "plugin": config }))
    }

    pub fn kill(&self, instance: &str) -> Result<(), String> {
        self.send(json!({ "type": "kill", "name": instance }))
    }

    /// An event from the plugin's panel.
    pub fn ui_event(&self, instance: &str, params: Value) -> Result<(), String> {
        self.send(json!({ "type": "ui:event", "plugin": instance, "params": params }))
    }

    /// The editor's answer to the plugin's `editor:request`.
    pub fn editor_response(&self, instance: &str, params: Value) -> Result<(), String> {
        self.send(json!({ "type": "editor:response", "plugin": instance, "params": params }))
    }

    /// An editor change the plugin is told about (`{type: "activeFile", path}`).
    pub fn editor_event(&self, instance: &str, params: Value) -> Result<(), String> {
        self.send(json!({ "type": "editor:event", "plugin": instance, "params": params }))
    }

    /// Closing stdin makes the host stop every plugin and exit; this waits
    /// for it.
    pub fn shutdown(&self) {
        if let Some(Running { mut child, tx }) = self.host.lock().unwrap().take() {
            drop(tx);
            let _ = child.wait();
        }
    }

    fn send(&self, message: Value) -> Result<(), String> {
        let mut host = self.host.lock().unwrap();
        let alive = host.as_mut().is_some_and(|h| h.child.try_wait().ok().flatten().is_none());
        if !alive {
            *host = Some(self.start()?);
        }
        host.as_ref().unwrap().tx.send(message.to_string()).map_err(|_| "plugin-host stopped".to_string())
    }

    fn start(&self) -> Result<Running, String> {
        let mut cmd = Command::new(&self.binary);
        no_console_window(&mut cmd);
        if let Some(dir) = &self.log_dir {
            cmd.arg("--log-dir").arg(dir);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("couldn't start plugin-host ({}): {e}", self.binary.display()))?;
        let mut stdin = child.stdin.take().ok_or("plugin-host has no stdin")?;
        let stdout = child.stdout.take().ok_or("plugin-host has no stdout")?;

        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("plugin-host-writer".into())
            .spawn(move || {
                for line in rx {
                    if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let (on_event, statuses) = (self.on_event.clone(), self.statuses.clone());
        std::thread::Builder::new()
            .name("plugin-host-reader".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                    if let Some(event) = parse(&msg, &statuses) {
                        on_event(event);
                    }
                }
                // Every plugin went down with the host.
                let mut st = statuses.lock().unwrap();
                let running: Vec<String> =
                    st.iter().filter(|(_, s)| matches!(s, Status::Running { .. })).map(|(n, _)| n.clone()).collect();
                for name in running {
                    st.insert(name.clone(), Status::Exited { reason: "crash".into() });
                }
                drop(st);
                on_event(Event::HostExited);
            })
            .map_err(|e| e.to_string())?;
        Ok(Running { child, tx })
    }
}

impl Drop for HostClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Turns a host message into an event, keeping `statuses` current.
fn parse(msg: &Value, statuses: &Mutex<HashMap<String, Status>>) -> Option<Event> {
    let plugin = msg["plugin"].as_str().map(str::to_owned);
    let set = |name: &str, status: Status| {
        statuses.lock().unwrap().insert(name.to_owned(), status.clone());
        Some(Event::Status { plugin: name.to_owned(), status })
    };
    match msg["type"].as_str()? {
        "host:ready" => Some(Event::Ready { version: msg["version"].as_str().unwrap_or_default().to_owned() }),
        "plugin:spawned" => set(plugin.as_deref()?, Status::Running { pid: msg["pid"].as_i64()? as i32 }),
        "plugin:exited" => {
            set(plugin.as_deref()?, Status::Exited { reason: msg["reason"].as_str().unwrap_or("crash").to_owned() })
        }
        "plugin:disabled" => set(plugin.as_deref()?, Status::Disabled),
        "plugin:message" => Some(Event::Message { plugin: plugin?, payload: msg["payload"].clone() }),
        "error" => {
            let message = msg["message"].as_str().unwrap_or("unknown error").to_owned();
            if let Some(name) = &plugin {
                // A stopped plugin stays reported as stopped; only spawn
                // failures replace its status.
                let mut st = statuses.lock().unwrap();
                if !matches!(st.get(name), Some(Status::Running { .. } | Status::Exited { .. })) {
                    st.insert(name.clone(), Status::Failed { message: message.clone() });
                }
            }
            Some(Event::Error { plugin, message })
        }
        _ => None,
    }
}

/// No console window for a console program started from the windowed app
/// (Windows opens one otherwise; nothing to do elsewhere).
pub(crate) fn no_console_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// `KORUPSI_PLUGIN_HOST`, else `plugin-host` next to the running executable
/// (installed app), else in a `target/{release,debug}` folder above it
/// (development).
pub fn locate_host() -> Option<PathBuf> {
    let name = if cfg!(windows) { "plugin-host.exe" } else { "plugin-host" };
    if let Some(path) = std::env::var_os("KORUPSI_PLUGIN_HOST").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let exe = std::env::current_exe().ok()?;
    let beside = exe.with_file_name(name);
    if beside.is_file() {
        return Some(beside);
    }
    exe.ancestors()
        .flat_map(|dir| ["release", "debug"].map(|profile| dir.join("target").join(profile).join(name)))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_messages_and_tracks_status() {
        let statuses = Mutex::default();
        let ev = |v: Value| parse(&v, &statuses);
        assert_eq!(ev(json!({"type": "host:ready", "version": "1"})), Some(Event::Ready { version: "1".into() }));
        ev(json!({"type": "plugin:spawned", "plugin": "a", "pid": 7}));
        assert_eq!(statuses.lock().unwrap()["a"], Status::Running { pid: 7 });
        // An error about a running plugin doesn't hide that it runs.
        ev(json!({"type": "error", "plugin": "a", "message": "x"}));
        assert_eq!(statuses.lock().unwrap()["a"], Status::Running { pid: 7 });
        ev(json!({"type": "error", "plugin": "b", "message": "no binary"}));
        assert_eq!(statuses.lock().unwrap()["b"], Status::Failed { message: "no binary".into() });
        ev(json!({"type": "plugin:exited", "plugin": "a", "reason": "user"}));
        assert_eq!(statuses.lock().unwrap()["a"], Status::Exited { reason: "user".into() });
        assert!(matches!(
            ev(json!({"type": "plugin:message", "plugin": "a", "payload": {"method": "ui:render"}})),
            Some(Event::Message { .. })
        ));
    }

    #[test]
    fn grants_serialize_as_the_host_reads_them() {
        let g = Grants { workspace: WorkspaceAccess::ReadWrite, full_access: true, editor: EditorAccess::Edit, network: false };
        assert_eq!(
            serde_json::to_value(g).unwrap(),
            json!({"workspace": "readwrite", "network": false, "fullAccess": true, "editor": "edit"})
        );
    }
}
