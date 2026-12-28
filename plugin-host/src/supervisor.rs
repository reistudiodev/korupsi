//! Plugin processes: spawn, message routing, kill, restart.
//!
//! Each plugin gets a writer thread (owns its stdin, so a plugin that stops
//! reading blocks only that thread, never the state lock) and a reader
//! thread (forwards its stdout, then reaps it and decides on a restart).

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdout, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::process::{self, Ending, Group};
use crate::protocol::{emit, emit_error, SpawnConfig};

/// Longest accepted line from a plugin; anything longer is a protocol
/// violation (and would otherwise be buffered without bound).
const MAX_LINE: usize = 1024 * 1024;
const TERM_GRACE: Duration = Duration::from_secs(2);
/// Circuit breaker: this many crashes inside the window disables a plugin
/// until the app explicitly spawns it again.
const MAX_CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const PROTOCOL_VERSION: u32 = 1;
/// Response ids the host uses for its own requests; never forwarded.
const HOST_ID_PREFIX: &str = "host-";
const HEARTBEAT_ID_PREFIX: &str = "host-hb-";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillReason {
    /// `kill` from the app.
    User,
    Idle,
    Memory,
    Unresponsive,
    /// Oversized line from the plugin.
    Protocol,
    Shutdown,
}

impl KillReason {
    fn as_str(self) -> &'static str {
        match self {
            KillReason::User => "user",
            KillReason::Idle => "idle",
            KillReason::Memory => "memory",
            KillReason::Unresponsive => "unresponsive",
            KillReason::Protocol => "protocol",
            KillReason::Shutdown => "shutdown",
        }
    }
}

/// Shared between a plugin's state entry and its reader thread, which
/// outlives the entry when the plugin is killed.
struct ProcessShared {
    kill_reason: Mutex<Option<KillReason>>,
    exited: AtomicBool,
}

pub struct RunningPlugin {
    pub pid: i32,
    /// Distinguishes a restarted plugin from the instance it replaced.
    pub generation: u64,
    pub config: SpawnConfig,
    pub last_activity: Instant,
    pub last_ping: Instant,
    pub outstanding_ping: Option<Instant>,
    ping_seq: u64,
    tx: Sender<String>,
    shared: Arc<ProcessShared>,
    /// The plugin and everything it started.
    pub group: Arc<Group>,
}

impl RunningPlugin {
    fn send(&self, msg: &Value) {
        let _ = self.tx.send(msg.to_string());
    }

    pub fn send_ping(&mut self, now: Instant) {
        self.ping_seq += 1;
        self.last_ping = now;
        self.outstanding_ping = Some(now);
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": format!("{HEARTBEAT_ID_PREFIX}{}", self.ping_seq),
            "method": "ping",
        }));
    }
}

#[derive(Default)]
pub struct State {
    pub plugins: HashMap<String, RunningPlugin>,
    crashes: HashMap<String, Vec<Instant>>,
    disabled: HashSet<String>,
    pending_restart: HashSet<String>,
    shutting_down: bool,
    next_generation: u64,
    pub log_dir: Option<PathBuf>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

/// A panic on one plugin's thread must not wedge every other plugin.
pub fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Starts a plugin. `explicit` (a `spawn` from the app) also clears the
/// circuit breaker; restarts pass false. Spawning a running plugin just
/// reports it again.
pub fn spawn_plugin(config: SpawnConfig, explicit: bool) -> Result<(), String> {
    let name = config.name.clone();
    let log_dir = {
        let mut st = state();
        if st.shutting_down {
            return Err("plugin-host is shutting down".into());
        }
        if explicit {
            st.disabled.remove(&name);
            st.crashes.remove(&name);
            st.pending_restart.remove(&name);
        }
        if let Some(p) = st.plugins.get(&name) {
            emit(&json!({ "type": "plugin:spawned", "plugin": name, "pid": p.pid }));
            return Ok(());
        }
        st.log_dir.clone()
    };

    let data_name = config.data_name.clone().unwrap_or_else(|| name.clone());
    let layout = crate::sandbox::Layout::prepare(&config.entry, &data_name, config.workspace.as_deref())
        .map_err(|e| format!("cannot start {}: {e}", config.entry))?;
    let mut cmd = crate::sandbox::command(&layout, config.grants, &config.args).map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log_file(log_dir, &name).map(Stdio::from).unwrap_or_else(Stdio::inherit));
    process::prepare(&mut cmd, &config.limits);

    let mut child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", config.entry))?;
    let pid = child.id() as i32;
    let group = match process::attach(&child, &config.limits) {
        Ok(group) => Arc::new(group),
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("cannot limit {}: {e}", config.entry));
        }
    };
    let exit_group = Arc::clone(&group);
    let mut stdin = child.stdin.take().ok_or("plugin has no stdin")?;
    let stdout = child.stdout.take().ok_or("plugin has no stdout")?;

    // Writer thread. Dropping the sender closes the plugin's stdin, which
    // a well-behaved plugin treats as "exit now".
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in rx {
            if writeln!(stdin, "{line}").and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });

    let shared = Arc::new(ProcessShared { kill_reason: Mutex::new(None), exited: AtomicBool::new(false) });
    let now = Instant::now();
    let generation = {
        let mut st = state();
        if st.plugins.contains_key(&name) || st.shutting_down {
            // Lost a race with another spawn of the same plugin (or with
            // shutdown): this instance is surplus.
            drop(st);
            drop(tx);
            group.kill();
            let _ = child.wait();
            return Ok(());
        }
        st.next_generation += 1;
        let generation = st.next_generation;
        let plugin = RunningPlugin {
            pid,
            generation,
            config: config.clone(),
            last_activity: now,
            last_ping: now,
            outstanding_ping: None,
            ping_seq: 0,
            tx,
            shared: shared.clone(),
            group,
        };
        plugin.send(&json!({
            "jsonrpc": "2.0",
            "id": format!("{HOST_ID_PREFIX}init"),
            "method": "initialize",
            "params": {
                "protocolVersion": PROTOCOL_VERSION,
                "hostVersion": env!("CARGO_PKG_VERSION"),
                // Granted workspace (null if none), what was granted, and
                // the plugin's private data folder.
                "workspace": layout.workspace.as_ref()
                    .filter(|_| config.grants.effective_workspace() != crate::sandbox::WorkspaceAccess::None)
                    .map(|p| p.display().to_string()),
                "permissions": {
                    "fullAccess": config.grants.full_access,
                    "workspace": match config.grants.effective_workspace() {
                        crate::sandbox::WorkspaceAccess::None => "none",
                        crate::sandbox::WorkspaceAccess::Read => "read",
                        crate::sandbox::WorkspaceAccess::ReadWrite => "readwrite",
                    },
                    "network": config.grants.network,
                    "editor": config.grants.editor.as_str(),
                },
                "dataDirectory": layout.data_dir.display().to_string(),
            },
        }));
        st.plugins.insert(name.clone(), plugin);
        generation
    };

    emit(&json!({ "type": "plugin:spawned", "plugin": name, "pid": pid }));

    std::thread::spawn(move || {
        read_plugin_output(&name, generation, stdout);
        let status = child.wait();
        on_exit(name, generation, &shared, &exit_group, status.ok(), config);
    });
    Ok(())
}

fn log_file(dir: Option<PathBuf>, name: &str) -> Option<File> {
    let dir = dir?;
    std::fs::create_dir_all(&dir).ok()?;
    OpenOptions::new().create(true).append(true).open(dir.join(format!("{name}.log"))).ok()
}

/// Forwards each line of the plugin's stdout until EOF.
fn read_plugin_output(name: &str, generation: u64, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match (&mut reader).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if buf.len() > MAX_LINE {
            eprintln!("plugin-host: {name} sent a line over {MAX_LINE} bytes");
            kill_plugin(name, Some(generation), KillReason::Protocol);
            return;
        }
        handle_plugin_line(name, generation, &buf);
    }
}

fn handle_plugin_line(name: &str, generation: u64, line: &[u8]) {
    let msg: Value = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(_) if line.iter().all(u8::is_ascii_whitespace) => return,
        Err(e) => {
            eprintln!("plugin-host: {name} sent invalid JSON: {e}");
            return;
        }
    };

    // Responses to the host's own requests (initialize, heartbeat).
    if let Some(id) = msg.get("id").and_then(Value::as_str) {
        if id.starts_with(HOST_ID_PREFIX) && msg.get("method").is_none() {
            if id.starts_with(HEARTBEAT_ID_PREFIX) {
                let mut st = state();
                if let Some(p) = st.plugins.get_mut(name).filter(|p| p.generation == generation) {
                    p.outstanding_ping = None;
                }
            }
            return;
        }
    }

    if let Some(p) = state().plugins.get_mut(name).filter(|p| p.generation == generation) {
        p.last_activity = Instant::now();
    }
    emit(&json!({ "type": "plugin:message", "plugin": name, "payload": msg }));
}

fn on_exit(
    name: String,
    generation: u64,
    shared: &ProcessShared,
    group: &Group,
    status: Option<ExitStatus>,
    config: SpawnConfig,
) {
    shared.exited.store(true, Ordering::SeqCst);
    let killed = shared.kill_reason.lock().unwrap_or_else(|e| e.into_inner()).take();
    let code = status.and_then(|s| s.code());
    let (signal, ending) = status.as_ref().map(|s| process::ending(s, group)).unwrap_or((None, Ending::Other));
    let reason = match killed {
        Some(k) => k.as_str(),
        None if ending == Ending::Cpu => "cpu",
        None if code == Some(0) => "exit",
        None => "crash",
    };
    emit(&json!({ "type": "plugin:exited", "plugin": name, "code": code, "signal": signal, "reason": reason }));

    let mut st = state();
    if st.plugins.get(&name).is_some_and(|p| p.generation == generation) {
        st.plugins.remove(&name);
    }
    // Faults restart; user/idle/shutdown stops and clean exits don't. A
    // newer instance already running means the app respawned it.
    let restart = matches!(reason, "crash" | "cpu" | "memory" | "unresponsive" | "protocol");
    if !restart || st.shutting_down || st.plugins.contains_key(&name) {
        return;
    }

    let now = Instant::now();
    let crashes = st.crashes.entry(name.clone()).or_default();
    crashes.retain(|t| now - *t < CRASH_WINDOW);
    crashes.push(now);
    let attempt = crashes.len();
    if attempt >= MAX_CRASHES {
        st.crashes.remove(&name);
        st.disabled.insert(name.clone());
        emit(&json!({ "type": "plugin:disabled", "plugin": name, "crashes": attempt }));
        return;
    }
    st.pending_restart.insert(name.clone());
    drop(st);

    // Backoff 1s, 2s, 4s, ...
    let delay = Duration::from_secs(1 << (attempt - 1));
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let go = {
            let mut st = state();
            st.pending_restart.remove(&name) && !st.plugins.contains_key(&name) && !st.shutting_down
        };
        if go {
            if let Err(e) = spawn_plugin(config, false) {
                emit_error(Some(&name), e);
            }
        }
    });
}

/// Sends a notification to a running plugin.
pub fn forward_to_plugin(name: &str, method: &str, params: Value) -> Result<(), String> {
    let mut st = state();
    let p = st.plugins.get_mut(name).ok_or_else(|| format!("plugin {name} is not running"))?;
    p.last_activity = Instant::now();
    p.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    Ok(())
}

/// Stops a plugin: closes its stdin, SIGTERMs its process group, and
/// SIGKILLs it if it is still alive after the grace period. `generation`
/// guards against killing a newer instance than the caller looked at.
pub fn kill_plugin(name: &str, generation: Option<u64>, reason: KillReason) {
    let plugin = {
        let mut st = state();
        st.pending_restart.remove(name);
        match st.plugins.get(name) {
            Some(p) if generation.is_none_or(|g| g == p.generation) => st.plugins.remove(name),
            _ => None,
        }
    };
    let Some(RunningPlugin { tx, shared, group, .. }) = plugin else { return };
    *shared.kill_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
    drop(tx);
    group.terminate();
    std::thread::spawn(move || {
        if !wait_exited(&[shared.as_ref()], TERM_GRACE) {
            group.kill();
        }
    });
}

/// Stops every plugin and waits for them, so none outlives the host.
pub fn shutdown_all() {
    let plugins: Vec<RunningPlugin> = {
        let mut st = state();
        st.shutting_down = true;
        st.pending_restart.clear();
        st.plugins.drain().map(|(_, p)| p).collect()
    };
    let mut alive = Vec::new();
    for RunningPlugin { tx, shared, group, .. } in plugins {
        *shared.kill_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(KillReason::Shutdown);
        drop(tx);
        group.terminate();
        alive.push((group, shared));
    }
    let shared: Vec<&ProcessShared> = alive.iter().map(|(_, s)| s.as_ref()).collect();
    if !wait_exited(&shared, TERM_GRACE) {
        for (group, s) in &alive {
            if !s.exited.load(Ordering::SeqCst) {
                group.kill();
            }
        }
        wait_exited(&shared, Duration::from_millis(500));
    }
}

fn wait_exited(processes: &[&ProcessShared], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if processes.iter().all(|p| p.exited.load(Ordering::SeqCst)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
