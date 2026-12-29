//! Drives the real plugin-host binary with the example plugins, on all
//! three OSes: the grant tests run under Seatbelt (macOS), Landlock (Linux)
//! or an AppContainer (Windows).
#![expect(clippy::unwrap_used, reason = "integration test: a failed step fails the test")]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Builds chat-plugin and stress-plugin once, into their own target dir
/// so this doesn't contend with the cargo invocation running the tests.
fn plugin_bin(name: &str) -> String {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        // Beside the build when CARGO_TARGET_DIR moves it (CI, containers).
        let base = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
        let target = base.join("plugin-host-tests");
        let plugins = ["chat-plugin", "stress-plugin", "native-chat", "editor-demo"];
        let status = Command::new(env!("CARGO"))
            .args(["build", "-q", "-p", "chat-plugin", "-p", "stress-plugin", "-p", "native-chat", "-p", "editor-demo"])
            .env("CARGO_TARGET_DIR", &target)
            .current_dir(&root)
            .status()
            .expect("run cargo build");
        assert!(status.success(), "building example plugins failed");
        // Stage only the binaries in a tiny folder: on Windows the sandbox
        // grants the plugin folder's ACL recursively, which would otherwise
        // walk Cargo's deps/ and incremental/ trees on every spawn.
        let bin_dir = target.join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create test plugin bin dir");
        let debug = target.join("debug");
        for p in plugins {
            let file = format!("{p}{}", std::env::consts::EXE_SUFFIX);
            std::fs::copy(debug.join(&file), bin_dir.join(&file)).expect("copy example plugin");
        }
        bin_dir
    });
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)).to_string_lossy().into_owned()
}

struct Host {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
}

impl Host {
    fn start() -> Host {
        let log_dir = std::env::temp_dir().join(format!("korupsi-plugin-host-test-{}", std::process::id()));
        let mut child = Command::new(env!("CARGO_BIN_EXE_plugin-host"))
            .args(["--log-dir".as_ref(), log_dir.as_os_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start plugin-host");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let v: Value = serde_json::from_str(&line).expect("host emits JSON lines");
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        let host = Host { child, stdin, rx };
        host.expect("host:ready", |m| m["type"] == "host:ready");
        host
    }

    fn send(&mut self, msg: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
    }

    fn spawn(&mut self, plugin: Value) -> i32 {
        let name = plugin["name"].clone();
        self.send(json!({ "type": "spawn", "plugin": plugin }));
        let m = self.expect("plugin:spawned", |m| m["type"] == "plugin:spawned" && m["plugin"] == name);
        m["pid"].as_i64().unwrap() as i32
    }

    fn ui_event(&mut self, plugin: &str, params: Value) {
        self.send(json!({ "type": "ui:event", "plugin": plugin, "params": params }));
    }

    /// Waits up to 15s for a matching message; panics with everything seen.
    fn expect(&self, what: &str, pred: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(m) if pred(&m) => return m,
                Ok(m) => seen.push(m),
                Err(_) => break,
            }
        }
        panic!("timed out waiting for {what}; got {seen:#?}");
    }

    fn expect_exit(&self, plugin: &str) -> Value {
        self.expect("plugin:exited", |m| m["type"] == "plugin:exited" && m["plugin"] == plugin)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn chat() -> Value {
    json!({ "name": "chat-plugin", "entry": plugin_bin("chat-plugin") })
}

fn stress(limits: Value) -> Value {
    json!({ "name": "stress-plugin", "entry": plugin_bin("stress-plugin"), "limits": limits })
}

fn is_ui_update(m: &Value, kind: &str) -> bool {
    m["type"] == "plugin:message" && m["payload"]["method"] == "ui:update" && m["payload"]["params"]["type"] == kind
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks the pid.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(windows)]
fn alive(pid: i32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the process handle is NULL-checked and closed once; `code` is a live out-parameter.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

/// `canonicalize`, without Windows' `\\?\` prefix (what a process sees as
/// its working directory).
fn real(p: &std::path::Path) -> String {
    let path = path_of(&std::fs::canonicalize(p).unwrap());
    path.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(path)
}

#[test]
fn chat_round_trip() {
    let mut host = Host::start();
    host.spawn(chat());

    host.ui_event("chat-plugin", json!({ "type": "ping" }));
    host.expect("pong", |m| is_ui_update(m, "pong"));

    host.ui_event("chat-plugin", json!({ "type": "chat:send", "text": "hi" }));
    let m = host.expect("chat:response", |m| is_ui_update(m, "chat:response"));
    assert_eq!(m["payload"]["params"]["text"], "Echo: hi");
}

fn is_notification(m: &Value, method: &str) -> bool {
    m["type"] == "plugin:message" && m["payload"]["method"] == method
}

#[test]
fn native_ui_renders_and_reacts_to_actions() {
    let mut host = Host::start();
    host.spawn(json!({ "name": "native-chat", "entry": plugin_bin("native-chat") }));

    // Opening the panel draws the first screen: the empty state.
    host.ui_event("native-chat", json!({ "type": "panel:opened" }));
    let first = host.expect("ui:render", |m| is_notification(m, "ui:render"));
    let root = &first["payload"]["params"]["root"];
    assert_eq!(root["type"], "vstack");
    assert_eq!(root["children"][0]["type"], "empty");

    // Send: the panel re-renders with both bubbles and the field is cleared.
    host.ui_event("native-chat", json!({ "type": "action", "action": "send", "values": { "input": "hi" } }));
    let next = host.expect("ui:render", |m| is_notification(m, "ui:render"));
    let log = &next["payload"]["params"]["root"]["children"][0];
    assert_eq!(log["type"], "scroll");
    let bubbles: Vec<&Value> = log["children"].as_array().unwrap().iter().collect();
    assert_eq!(bubbles.len(), 2);
    assert_eq!(bubbles[0]["children"][0]["props"]["text"], "hi");
    assert!(bubbles[1]["children"][0]["props"]["text"].as_str().unwrap_or_default().starts_with("Echo: hi"));
    let set = host.expect("ui:setValues", |m| is_notification(m, "ui:setValues"));
    assert_eq!(set["payload"]["params"]["values"]["input"], "");

    // An empty message changes nothing and renders nothing.
    host.ui_event("native-chat", json!({ "type": "action", "action": "send", "values": { "input": "  " } }));
    host.ui_event("native-chat", json!({ "type": "panel:opened" }));
    let again = host.expect("ui:render", |m| is_notification(m, "ui:render"));
    assert_eq!(again["payload"]["params"]["root"]["children"][0]["children"].as_array().unwrap().len(), 2);
}

#[test]
fn editor_requests_round_trip_through_the_host() {
    let mut host = Host::start();
    host.spawn(json!({ "name": "editor-demo", "entry": plugin_bin("editor-demo"), "grants": { "editor": "edit" } }));

    // A button asks the editor; the request leaves the host as a plugin message.
    host.ui_event("editor-demo", json!({ "type": "action", "action": "active", "values": {} }));
    let request = host.expect("editor:request", |m| is_notification(m, "editor:request"));
    let params = &request["payload"]["params"];
    assert_eq!(params["method"], "editor/activeFile");
    let id = params["id"].clone();
    assert!(id.is_u64(), "{params}");

    // The editor's answer reaches the plugin, which draws it.
    host.send(json!({ "type": "editor:response", "plugin": "editor-demo", "params": { "id": id, "result": { "path": "/w/src/lib.rs" } } }));
    let drawn = host.expect("ui:render with the answer", |m| is_notification(m, "ui:render") && m.to_string().contains("/w/src/lib.rs"));
    assert!(drawn.to_string().contains("Editor access: edit"), "the grant reaches the plugin");

    // Refusals arrive as errors, and editor events as on_editor_event.
    host.ui_event("editor-demo", json!({ "type": "action", "action": "choose", "values": {} }));
    let request = host.expect("editor:request", |m| is_notification(m, "editor:request"));
    let id = request["payload"]["params"]["id"].clone();
    host.send(json!({ "type": "editor:response", "plugin": "editor-demo", "params": { "id": id, "error": "denied for this test" } }));
    host.expect("ui:render with the error", |m| is_notification(m, "ui:render") && m.to_string().contains("denied for this test"));
    host.send(json!({ "type": "editor:event", "plugin": "editor-demo", "params": { "type": "activeFile", "path": "/w/README.md" } }));
    host.expect("ui:render with the active file", |m| is_notification(m, "ui:render") && m.to_string().contains("Active file: /w/README.md"));
}

/// A temp "workspace" with a file, and a file outside it.
struct Dirs {
    root: PathBuf,
    workspace: PathBuf,
    outside: PathBuf,
}

impl Dirs {
    fn new(tag: &str) -> Dirs {
        let root = std::env::temp_dir().join(format!("korupsi-sbx-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let workspace = root.join("ws");
        let outside = root.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(workspace.join("a.txt"), "inside").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();
        Dirs { root, workspace, outside }
    }
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs one stress-plugin probe and returns (ok, error).
fn probe(host: &mut Host, params: Value) -> (bool, String) {
    host.ui_event("stress-plugin", params);
    let m = host.expect("probe", |m| is_ui_update(m, "probe"));
    let p = &m["payload"]["params"];
    (p["ok"].as_bool().unwrap(), p["error"].as_str().unwrap_or("").to_string())
}

fn sandboxed(dirs: &Dirs, workspace: &str, network: bool) -> Value {
    json!({
        "name": "stress-plugin", "entry": plugin_bin("stress-plugin"),
        "workspace": dirs.workspace.to_string_lossy(),
        "grants": { "workspace": workspace, "network": network },
        // Its own data folder, so its own AppContainer on Windows: tests
        // running in parallel mustn't change each other's grants.
        "data_name": format!("stress-{workspace}"),
    })
}

fn path_of(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn sandbox_without_grants_blocks_files_and_network() {
    let dirs = Dirs::new("none");
    let mut host = Host::start();
    host.spawn(sandboxed(&dirs, "none", false));
    let (ok, err) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": path_of(&dirs.workspace.join("a.txt")) }));
    assert!(!ok, "workspace readable without a grant");
    // EPERM / EACCES on Unix, ERROR_ACCESS_DENIED on Windows.
    assert!(err.contains("not permitted") || err.contains("denied"), "{err}");
    let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": path_of(&dirs.outside.join("secret.txt")) }));
    assert!(!ok, "a file outside the workspace is readable");
    #[cfg(unix)]
    {
        let home_file = std::env::var("HOME").unwrap() + "/.zshrc";
        let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": home_file }));
        assert!(!ok, "home readable");
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "connect", "addr": addr }));
    assert!(!ok, "network allowed without a grant");
}

#[test]
fn sandbox_read_grant_is_read_only_and_workspace_only() {
    let dirs = Dirs::new("read");
    let mut host = Host::start();
    host.spawn(sandboxed(&dirs, "read", false));
    let (ok, err) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": path_of(&dirs.workspace.join("a.txt")) }));
    assert!(ok, "{err}");
    let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": path_of(&dirs.outside.join("secret.txt")) }));
    assert!(!ok, "read outside the workspace");
    let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "write", "path": path_of(&dirs.workspace.join("new.txt")) }));
    assert!(!ok, "wrote with a read grant");

    // The plugin learns the workspace and runs in it.
    host.ui_event("stress-plugin", json!({ "type": "stress", "mode": "whoami" }));
    let m = host.expect("whoami", |m| is_ui_update(m, "whoami"));
    let real = real(&dirs.workspace);
    assert_eq!(m["payload"]["params"]["workspace"], real);
    assert_eq!(m["payload"]["params"]["cwd"], real);
}

#[test]
fn sandbox_readwrite_and_network_grants() {
    let dirs = Dirs::new("rw");
    let mut host = Host::start();
    host.spawn(sandboxed(&dirs, "readwrite", true));
    let (ok, err) = probe(&mut host, json!({ "type": "stress", "mode": "write", "path": path_of(&dirs.workspace.join("new.txt")) }));
    assert!(ok, "{err}");
    assert_eq!(std::fs::read_to_string(dirs.workspace.join("new.txt")).unwrap(), "x");
    let (ok, _) = probe(&mut host, json!({ "type": "stress", "mode": "write", "path": path_of(&dirs.outside.join("x.txt")) }));
    assert!(!ok, "wrote outside the workspace");

    // An AppContainer never reaches loopback servers outside it, even with
    // the internetClient capability (Windows network isolation), so this
    // part is checked on macOS and Linux only.
    #[cfg(unix)]
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (ok, err) = probe(&mut host, json!({ "type": "stress", "mode": "connect", "addr": addr }));
        assert!(ok, "{err}");
    }
}

#[test]
fn native_chat_reads_the_workspace_it_was_granted() {
    let dirs = Dirs::new("chat");
    let mut host = Host::start();
    host.spawn(json!({
        "name": "native-chat", "entry": plugin_bin("native-chat"),
        "workspace": path_of(&dirs.workspace), "grants": { "workspace": "read" },
        "data_name": "native-chat-read",
    }));
    let mut send = |text: &str| -> String {
        host.ui_event("native-chat", json!({ "type": "action", "action": "send", "values": { "input": text } }));
        let m = host.expect("ui:render", |m| is_notification(m, "ui:render"));
        let log = &m["payload"]["params"]["root"]["children"][0]["children"];
        let last = log.as_array().and_then(|a| a.last()).cloned().unwrap_or_default();
        last["children"][0]["props"]["text"].as_str().unwrap_or_default().to_string()
    };
    assert!(send("/ls").contains("a.txt"));
    assert!(send("/read a.txt").contains("inside"));
    assert!(send("/read ../outside/secret.txt").contains("inside the workspace"));
}

#[test]
fn full_access_is_unsandboxed_and_runs_in_the_workspace() {
    let dirs = Dirs::new("full");
    let mut host = Host::start();
    host.spawn(json!({
        "name": "stress-plugin", "entry": plugin_bin("stress-plugin"),
        "workspace": path_of(&dirs.workspace),
        "grants": { "fullAccess": true },
        "limits": { "cpuSecs": 0, "idleSecs": 0, "openFiles": 4096 },
    }));
    let (ok, err) = probe(&mut host, json!({ "type": "stress", "mode": "read", "path": path_of(&dirs.outside.join("secret.txt")) }));
    assert!(ok, "{err}");
    host.ui_event("stress-plugin", json!({ "type": "stress", "mode": "whoami" }));
    let m = host.expect("whoami", |m| is_ui_update(m, "whoami"));
    assert_eq!(m["payload"]["params"]["cwd"], real(&dirs.workspace));
}

#[test]
fn spawning_a_running_plugin_reports_the_same_pid() {
    let mut host = Host::start();
    let pid = host.spawn(chat());
    assert_eq!(host.spawn(chat()), pid);
}

#[test]
fn ui_event_to_stopped_plugin_is_an_error() {
    let mut host = Host::start();
    host.ui_event("nope", json!({ "type": "ping" }));
    host.expect("error", |m| m["type"] == "error" && m["plugin"] == "nope");
}

#[test]
fn user_kill_does_not_restart() {
    let mut host = Host::start();
    let pid = host.spawn(chat());
    host.send(json!({ "type": "kill", "name": "chat-plugin" }));
    assert_eq!(host.expect_exit("chat-plugin")["reason"], "user");
    assert!(!alive(pid));
    host.ui_event("chat-plugin", json!({ "type": "ping" }));
    host.expect("error", |m| m["type"] == "error");
}

#[test]
fn cpu_limit_stops_infinite_loop_and_restarts() {
    let mut host = Host::start();
    let first = host.spawn(stress(json!({ "cpuSecs": 1, "heartbeatSecs": 60 })));
    host.ui_event("stress-plugin", json!({ "type": "stress", "mode": "loop" }));
    assert_eq!(host.expect_exit("stress-plugin")["reason"], "cpu");
    let m = host.expect("restart", |m| m["type"] == "plugin:spawned");
    assert_ne!(m["pid"].as_i64().unwrap() as i32, first);
}

#[test]
fn memory_limit_stops_leak() {
    let mut host = Host::start();
    host.spawn(stress(json!({ "memoryMb": 64 })));
    host.ui_event("stress-plugin", json!({ "type": "stress", "mode": "leak" }));
    assert_eq!(host.expect_exit("stress-plugin")["reason"], "memory");
}

#[test]
fn heartbeat_stops_hung_plugin() {
    let mut host = Host::start();
    host.spawn(stress(json!({ "heartbeatSecs": 1, "heartbeatTimeoutSecs": 1 })));
    host.ui_event("stress-plugin", json!({ "type": "stress", "mode": "hang" }));
    assert_eq!(host.expect_exit("stress-plugin")["reason"], "unresponsive");
}

#[test]
fn idle_plugin_is_stopped_without_restart() {
    let mut host = Host::start();
    host.spawn(json!({ "name": "chat-plugin", "entry": plugin_bin("chat-plugin"), "limits": { "idleSecs": 1 } }));
    assert_eq!(host.expect_exit("chat-plugin")["reason"], "idle");
    // No restart within the first backoff step.
    assert!(host.rx.recv_timeout(Duration::from_millis(1500)).is_err());
}

#[test]
fn circuit_breaker_disables_crash_looping_plugin() {
    let mut host = Host::start();
    host.send(json!({ "type": "spawn", "plugin": {
        "name": "stress-plugin", "entry": plugin_bin("stress-plugin"), "args": ["--crash-on-start"],
    }}));
    for _ in 0..3 {
        assert_eq!(host.expect_exit("stress-plugin")["reason"], "crash");
    }
    host.expect("plugin:disabled", |m| m["type"] == "plugin:disabled");
}

#[test]
fn closing_stdin_stops_every_plugin() {
    let mut host = Host::start();
    let a = host.spawn(chat());
    let b = host.spawn(stress(json!({})));
    host.stdin = None;
    let status = host.child.wait().unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(2);
    while (alive(a) || alive(b)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(a) && !alive(b), "plugins outlived the host");
}
