//! Run and Debug, as the macOS app's `DebugSession`/`DebugManager`: a
//! launch.json configuration resolved to a debug adapter (`korupsi_dap`),
//! its preLaunchTask and cargo build run first, then the adapter driven
//! over DAP — breakpoints, stops, the call stack, variables, stepping and
//! the debug console. No UI here: the session works on its own threads and
//! the window reads `Session::snapshot` when `version` moves.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use korupsi_dap::launch::{self, Adapter, AdapterDefinition, LaunchConfiguration, LaunchFile, Resolution};
use korupsi_dap::prelaunch::{PreLaunch, TaskStep};
use korupsi_dap::{DapClient, DapEvent};
use korupsi_plugin_sdk::trust::WorkspaceTrust;
use serde_json::{json, Map, Value};

fn normalize_path(path: &str) -> String {
    Path::new(path).components().collect::<PathBuf>().to_string_lossy().into_owned()
}

/// `launch.json`: `.korupsi/` first, then `.vscode/` (as the macOS app).
pub fn launch_file(root: &Path) -> Option<PathBuf> {
    [root.join(".korupsi/launch.json"), root.join(".vscode/launch.json")].into_iter().find(|f| f.is_file())
}

pub fn tasks_file(root: &Path) -> Option<PathBuf> {
    [root.join(".korupsi/tasks.json"), root.join(".vscode/tasks.json")].into_iter().find(|f| f.is_file())
}

/// `${workspaceFolder}`, `${file}`… and `${env:NAME}` in launch.json and
/// tasks.json values.
pub fn substitute(text: &str, root: &Path, file: Option<&Path>, env: &HashMap<String, String>) -> String {
    let mut out = text.to_owned();
    let root_s = root.to_string_lossy();
    let mut vars: Vec<(String, String)> = vec![
        ("workspaceFolder".into(), root_s.to_string()),
        ("workspaceRoot".into(), root_s.to_string()),
        ("workspaceFolderBasename".into(), root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        ("cwd".into(), root_s.to_string()),
        ("pathSeparator".into(), std::path::MAIN_SEPARATOR.to_string()),
    ];
    if let Some(f) = file {
        let s = |p: Option<&std::ffi::OsStr>| p.map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
        vars.push(("file".into(), f.to_string_lossy().into_owned()));
        vars.push(("fileBasename".into(), s(f.file_name())));
        vars.push(("fileBasenameNoExtension".into(), s(f.file_stem())));
        vars.push(("fileExtname".into(), f.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default()));
        vars.push(("fileDirname".into(), f.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()));
        vars.push(("relativeFile".into(), f.strip_prefix(root).unwrap_or(f).to_string_lossy().into_owned()));
    }
    for (name, value) in vars {
        out = out.replace(&format!("${{{name}}}"), &value);
    }
    while let Some(at) = out.find("${env:") {
        let Some(end) = out[at..].find('}') else { break };
        let name = &out[at + 6..at + end];
        let value = env.get(name).cloned().or_else(|| std::env::var(name).ok()).unwrap_or_default();
        out.replace_range(at..at + end + 1, &value);
    }
    out
}

/// A tasks.json task and the ones it `dependsOn` (those first), as steps
/// for `PreLaunch`. Empty when `label` isn't there or the workspace is
/// [`WorkspaceTrust::Untrusted`]/[`WorkspaceTrust::Isolated`].
pub fn task_steps(root: &Path, label: &str, file: Option<&Path>, env: &HashMap<String, String>) -> Vec<TaskStep> {
    let trust = korupsi_plugin_sdk::trust::for_workspace(root);
    task_steps_with_trust(root, label, file, env, trust)
}

/// Like [`task_steps`], with an explicit [`WorkspaceTrust`] level.
pub fn task_steps_with_trust(
    root: &Path,
    label: &str,
    file: Option<&Path>,
    env: &HashMap<String, String>,
    trust: WorkspaceTrust,
) -> Vec<TaskStep> {
    if !trust.allows_host_workspace_exec() {
        return Vec::new();
    }
    let Some(path) = tasks_file(root) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let Ok(value) = serde_json::from_str::<Value>(&launch::strip_jsonc(&text)) else { return Vec::new() };
    let tasks: Vec<Value> = value["tasks"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    add_task(&tasks, label, root, file, env, &mut seen, &mut out);
    out
}

fn add_task(tasks: &[Value], label: &str, root: &Path, file: Option<&Path>, env: &HashMap<String, String>, seen: &mut HashSet<String>, out: &mut Vec<TaskStep>) {
    if !seen.insert(label.to_owned()) {
        return;
    }
    let Some(task) = tasks.iter().find(|t| t["label"].as_str() == Some(label)) else { return };
    let deps: Vec<String> = match &task["dependsOn"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    for dep in deps {
        add_task(tasks, &dep, root, file, env, seen, out);
    }
    let sub = |s: &str| substitute(s, root, file, env);
    let Some(command) = task["command"].as_str() else { return };
    let args: Vec<String> = task["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str()).map(|a| shell_quote(&sub(a))).collect();
    let command = std::iter::once(sub(command)).chain(args).collect::<Vec<_>>().join(" ");
    let cwd = task["options"]["cwd"].as_str().map_or_else(|| root.to_string_lossy().into_owned(), sub);
    let task_env = task["options"]["env"].as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), sub(v.as_str()?)))).collect()).unwrap_or_default();
    let background = task["isBackground"].as_bool().unwrap_or(false);
    let ready = task["problemMatcher"]["background"]["endsPattern"].as_str().map(str::to_owned);
    out.push(TaskStep { label: label.to_owned(), command, cwd, env: task_env, is_background: background, ready_pattern: ready });
}

pub fn shell_quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// What starting a configuration needs.
pub enum Prepared {
    Debug(Box<Plan>),
    /// A `command` configuration: it runs in the terminal, no debugger.
    Terminal { command: String },
    Notice(String),
}

/// Everything resolved on the main thread; the session runs it.
pub struct Plan {
    pub name: String,
    pub kind: String,
    pub adapter: Adapter,
    /// An adapter from launch.json's `adapters`: run only once trusted.
    pub definition: Option<AdapterDefinition>,
    pub arguments: Map<String, Value>,
    pub attach: bool,
    pub cwd: PathBuf,
    pub env: HashMap<String, String>,
    pub steps: Vec<TaskStep>,
    /// CodeLLDB-style `cargo`: build first, then debug what it built.
    pub cargo: Option<Value>,
}

/// Resolves configuration `name` of the workspace's launch.json.
/// Refuses to load launch.json / tasks.json or expand host `${env:...}` on
/// [`WorkspaceTrust::Untrusted`] and [`WorkspaceTrust::Isolated`] workspaces.
pub fn prepare(root: &Path, name: &str, active: Option<&Path>, no_debug: bool) -> Prepared {
    let trust = korupsi_plugin_sdk::trust::for_workspace(root);
    prepare_with_trust(root, name, active, no_debug, trust)
}

/// Like [`prepare`], with an explicit [`WorkspaceTrust`] level.
pub fn prepare_with_trust(
    root: &Path,
    name: &str,
    active: Option<&Path>,
    no_debug: bool,
    trust: WorkspaceTrust,
) -> Prepared {
    if !trust.allows_host_workspace_exec() {
        return Prepared::Notice("Host debugging and launch/tasks configs are disabled in Untrusted/Isolated mode.".into());
    }
    let Some(file) = launch_file(root) else { return Prepared::Notice("No launch.json in .korupsi/ or .vscode/.".into()) };
    let parsed = match std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|t| LaunchFile::parse(&t)) {
        Ok(p) => p,
        Err(e) => return Prepared::Notice(format!("launch.json can't be read: {e}")),
    };
    let Some(config) = parsed.configurations.iter().find(|c| c.name == name).cloned() else {
        return Prepared::Notice(format!("“{name}” isn't in launch.json any more."));
    };
    let env = korupsi_dap::env::load();
    let sub = |s: &str| substitute(s, root, active, &env);
    let terminal_command = |config: &LaunchConfiguration| config.command.as_deref().map(sub);
    let (mut adapter, definition) = match launch::resolve(&config, &parsed.adapters, &env, || launch::locate_lldb_dap(&env)) {
        Resolution::Adapter { adapter, definition } => (adapter, definition),
        Resolution::TerminalCommand => {
            return Prepared::Terminal { command: terminal_command(&config).unwrap_or_default() };
        }
        Resolution::Unregistered { kind } => return Prepared::Notice(launch::registration_help(&kind)),
        Resolution::NotFound { kind, command } => {
            return Prepared::Notice(format!("“{command}” wasn't found, so “{kind}” can't be debugged. Install it, or fix `adapters` in launch.json."));
        }
        Resolution::Unsupported(message) => return Prepared::Notice(message),
    };
    // An adapter's own arguments can name the workspace too (`${port}` is the client's).
    adapter.args = adapter.args.iter().map(|a| sub(a)).collect();
    let program = config.program.as_deref().map(sub);
    let sysroot = if adapter.is_lldb_default { launch::formatter_sysroot(program.as_deref().map(Path::new), &env) } else { None };
    let mut arguments = launch::build_arguments(&config, &adapter, &sub, sysroot.as_deref(), None);
    if no_debug {
        arguments.insert("noDebug".into(), Value::Bool(true));
    }
    let cargo = arguments.remove("cargo").filter(|_| adapter.is_lldb_default);
    let steps = match config.pre_launch_task.as_deref().filter(|l| !l.is_empty()) {
        Some(label) => {
            let steps = task_steps(root, label, active, &env);
            if steps.is_empty() {
                return Prepared::Notice(format!("The task “{label}” wasn't found in tasks.json."));
            }
            steps
        }
        None => Vec::new(),
    };
    let cwd = arguments.get("cwd").and_then(Value::as_str).map_or_else(|| root.to_path_buf(), PathBuf::from);
    Prepared::Debug(Box::new(Plan {
        name: config.name.clone(),
        kind: config.kind.clone().unwrap_or_default(),
        adapter,
        definition,
        arguments,
        attach: config.request() == "attach",
        cwd,
        env,
        steps,
        cargo,
    }))
}

/// `cargo build --message-format=json`'s last executable artifact (for
/// `"cargo": { "args": [...], "filter": { "name", "kind" } }`).
fn cargo_build(spec: &Value, cwd: &Path, env: &HashMap<String, String>, output: &dyn Fn(&str)) -> Result<String, String> {
    let mut args: Vec<String> = spec["args"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect();
    if args.is_empty() {
        args.push("build".into());
    }
    args.push("--message-format=json".into());
    output(&format!("> cargo {}\n", args.join(" ")));
    let cargo = korupsi_dap::env::find("cargo", env).unwrap_or_else(|| PathBuf::from("cargo"));
    let out = korupsi_plugin_sdk::sys::no_console_window(&mut std::process::Command::new(cargo))
        .args(&args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cargo couldn't start: {e}"))?;
    output(&String::from_utf8_lossy(&out.stderr));
    if !out.status.success() {
        return Err("The cargo build failed (see the debug console).".into());
    }
    let (want_name, want_kind) = (spec["filter"]["name"].as_str(), spec["filter"]["kind"].as_str());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["executable"].is_string())
        .filter(|m| want_name.is_none_or(|n| m["target"]["name"] == n))
        .filter(|m| want_kind.is_none_or(|k| m["target"]["kind"].as_array().is_some_and(|ks| ks.iter().any(|x| x == k))))
        .filter_map(|m| m["executable"].as_str().map(str::to_owned))
        .last()
        .ok_or_else(|| "cargo built no executable to debug (check `cargo.filter`).".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Building,
    Starting,
    Running,
    Stopped,
    Ended,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<String>,
    /// 1-based.
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq)]
struct VarData {
    name: String,
    value: String,
    reference: i64,
}

/// A row of the Variables list: scopes at depth 0, what they hold below.
#[derive(Clone, Debug, PartialEq)]
pub struct VarRow {
    pub key: String,
    pub depth: usize,
    pub name: String,
    pub value: String,
    pub expandable: bool,
    pub expanded: bool,
}

/// One console line: 0 program output, 1 errors, 2 the app's own notes, 3 what was typed.
pub type ConsoleLine = (String, u8);

/// A breakpoint as the adapter has it: (our id, the adapter's id, verified, line).
pub type BreakpointState = (String, Option<i64>, bool, Option<u32>);

#[derive(Default)]
struct Data {
    phase: Phase,
    console: Vec<ConsoleLine>,
    thread: Option<i64>,
    frames: Vec<Frame>,
    frame: Option<i64>,
    scopes: Vec<VarData>,
    children: HashMap<i64, Vec<VarData>>,
    expanded: HashSet<String>,
    reason: String,
    /// Where it's stopped (or the frame picked): (path, 1-based line); and
    /// whether the editor should go there.
    at: Option<(String, u32)>,
    reveal: bool,
    statuses: Vec<BreakpointState>,
    terminal_requests: Vec<Value>,
    initialized: bool,
    capabilities: Value,
    version: u64,
}

/// What the window shows of a session.
pub struct Snapshot {
    pub name: String,
    pub phase: Phase,
    pub reason: String,
    pub console: Vec<ConsoleLine>,
    pub frames: Vec<Frame>,
    pub frame: Option<i64>,
    pub variables: Vec<VarRow>,
    pub at: Option<(String, u32)>,
}

pub struct Session {
    pub name: String,
    attach: bool,
    client: Mutex<Option<Arc<DapClient>>>,
    data: Mutex<Data>,
    ready: Condvar,
    pre: Mutex<Option<Arc<PreLaunch>>>,
    stopping: AtomicBool,
}

const CONSOLE_LINES: usize = 5000;

impl Session {
    /// Starts `plan` on its own thread. `breakpoints`: per file the
    /// `setBreakpoints` arguments and our ids in the same order.
    pub fn start(plan: Plan, breakpoints: Vec<(Value, Vec<String>)>, exception_filters: Vec<String>) -> Arc<Session> {
        let session = Arc::new(Session {
            name: plan.name.clone(),
            attach: plan.attach,
            client: Mutex::new(None),
            data: Mutex::new(Data::default()),
            ready: Condvar::new(),
            pre: Mutex::new(None),
            stopping: AtomicBool::new(false),
        });
        let s = session.clone();
        std::thread::spawn(move || {
            if let Err(e) = s.run(plan, breakpoints, exception_filters) {
                if !s.stopping.load(Ordering::Relaxed) {
                    s.note(&format!("{e}\n"), 1);
                }
                s.stop();
            }
        });
        session
    }

    fn run(self: &Arc<Self>, mut plan: Plan, breakpoints: Vec<(Value, Vec<String>)>, exception_filters: Vec<String>) -> Result<(), String> {
        let weak = Arc::downgrade(self);
        let out = move |text: &str| {
            if let Some(s) = weak.upgrade() {
                s.note(text, 0);
            }
        };
        let pre = Arc::new(PreLaunch::new(plan.env.clone(), out.clone()));
        *self.pre.lock().unwrap() = Some(pre.clone());
        if !plan.steps.is_empty() {
            pre.run(&plan.steps).map_err(|e| e.to_string())?;
        }
        if let Some(spec) = plan.cargo.take() {
            let exe = cargo_build(&spec, &plan.cwd, &plan.env, &out)?;
            plan.arguments.insert("program".into(), Value::String(exe));
        }
        if self.stopping.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.update(|d| d.phase = Phase::Starting);
        let weak: Weak<Session> = Arc::downgrade(self);
        let client = Arc::new(DapClient::start(&plan.adapter, &plan.cwd, &plan.env, move |event| {
            if let Some(s) = weak.upgrade() {
                s.on_event(event);
            }
        })?);
        *self.client.lock().unwrap() = Some(client.clone());
        let capabilities = client
            .begin(
                "initialize",
                json!({
                    "clientID": "korupsi", "clientName": "Korupsi", "adapterID": plan.kind, "locale": "en",
                    "linesStartAt1": true, "columnsStartAt1": true, "pathFormat": "path",
                    "supportsVariableType": true, "supportsRunInTerminalRequest": true,
                }),
            )
            .wait_timeout(Duration::from_secs(30))?;
        self.update(|d| d.capabilities = capabilities.clone());
        // The launch answer may only come after configurationDone (debugpy).
        let launch = client.begin(if plan.attach { "attach" } else { "launch" }, Value::Object(plan.arguments));
        {
            let data = self.data.lock().unwrap();
            let (data, timeout) = self.ready.wait_timeout_while(data, Duration::from_secs(60), |d| !d.initialized && d.phase != Phase::Ended).unwrap();
            if timeout.timed_out() && !data.initialized {
                drop(data);
                return Err(launch.wait_timeout(Duration::from_millis(200)).err().unwrap_or_else(|| "The debug adapter didn't get ready in 60 seconds.".into()));
            }
        }
        for (args, ids) in breakpoints {
            self.send_breakpoints(&client, args, ids);
        }
        let _ = client.request("setExceptionBreakpoints", json!({ "filters": exception_filters }));
        if capabilities["supportsConfigurationDoneRequest"] == true {
            client.request("configurationDone", json!({}))?;
        }
        launch.wait()?;
        self.update(|d| {
            if d.phase == Phase::Starting {
                d.phase = Phase::Running;
            }
        });
        Ok(())
    }

    /// Sends one file's breakpoints; what the adapter says comes back in `statuses`.
    fn send_breakpoints(&self, client: &DapClient, args: Value, ids: Vec<String>) {
        let Ok(body) = client.request("setBreakpoints", args) else { return };
        let got = body["breakpoints"].as_array().cloned().unwrap_or_default();
        self.update(|d| {
            for (id, b) in ids.into_iter().zip(got) {
                d.statuses.retain(|s| s.0 != id);
                d.statuses.push((id, b["id"].as_i64(), b["verified"].as_bool().unwrap_or(false), b["line"].as_u64().map(|l| l as u32)));
            }
        });
    }

    /// A file's breakpoints changed while running.
    pub fn update_breakpoints(self: &Arc<Self>, args: Value, ids: Vec<String>) {
        let Some(client) = self.client() else { return };
        let s = self.clone();
        std::thread::spawn(move || s.send_breakpoints(&client, args, ids));
    }

    fn client(&self) -> Option<Arc<DapClient>> {
        self.client.lock().unwrap().clone()
    }

    fn update(&self, f: impl FnOnce(&mut Data)) {
        let mut d = self.data.lock().unwrap();
        f(&mut d);
        d.version += 1;
        self.ready.notify_all();
    }

    pub fn note(&self, text: &str, kind: u8) {
        if text.is_empty() {
            return;
        }
        self.update(|d| {
            d.console.push((text.to_owned(), kind));
            let extra = d.console.len().saturating_sub(CONSOLE_LINES);
            d.console.drain(..extra);
        });
    }

    fn on_event(self: &Arc<Self>, event: DapEvent) {
        match event {
            DapEvent::Event { name, body } => match name.as_str() {
                "initialized" => self.update(|d| d.initialized = true),
                "stopped" => {
                    let reason = body["description"].as_str().or(body["reason"].as_str()).unwrap_or("paused").to_owned();
                    let thread = body["threadId"].as_i64();
                    self.update(|d| {
                        d.phase = Phase::Stopped;
                        d.reason = reason;
                        if thread.is_some() {
                            d.thread = thread;
                        }
                    });
                    let s = self.clone();
                    std::thread::spawn(move || s.load_stop());
                }
                "continued" => self.update(|d| {
                    d.phase = Phase::Running;
                    clear_stop(d);
                }),
                "output" => {
                    let kind = match body["category"].as_str() {
                        Some("stderr") => 1,
                        Some("console") | Some("important") => 2,
                        Some("telemetry") => return,
                        _ => 0,
                    };
                    self.note(body["output"].as_str().unwrap_or_default(), kind);
                }
                "exited" => self.note(&format!("The program exited with code {}.\n", body["exitCode"].as_i64().unwrap_or(0)), 2),
                "terminated" => {
                    let s = self.clone();
                    std::thread::spawn(move || s.stop());
                }
                "breakpoint" => {
                    let b = &body["breakpoint"];
                    let (Some(id), verified, line) = (b["id"].as_i64(), b["verified"].as_bool().unwrap_or(false), b["line"].as_u64()) else { return };
                    self.update(|d| {
                        if let Some(s) = d.statuses.iter_mut().find(|s| s.1 == Some(id)) {
                            s.2 = verified;
                            s.3 = line.map(|l| l as u32).or(s.3);
                        }
                    });
                }
                _ => {}
            },
            DapEvent::ReverseRequest(request) => {
                if request["command"] == "runInTerminal" {
                    self.update(|d| d.terminal_requests.push(request));
                } else if let Some(c) = self.client() {
                    c.respond(&request, false, json!({}), Some("Not supported"));
                }
            }
            DapEvent::Log { text, is_error } => self.note(&text, if is_error { 1 } else { 2 }),
            DapEvent::Exited { stderr_tail } => {
                if let Some(tail) = stderr_tail.filter(|t| !t.trim().is_empty()) {
                    self.note(&format!("{tail}\n"), 1);
                }
                self.update(|d| {
                    d.phase = Phase::Ended;
                    clear_stop(d);
                });
            }
        }
    }

    /// After a stop: the threads, the stopped thread's frames, the top
    /// frame's scopes.
    fn load_stop(self: &Arc<Self>) {
        let Some(c) = self.client() else { return };
        let threads: Vec<i64> = c
            .request("threads", json!({}))
            .ok()
            .and_then(|b| b["threads"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|t| t["id"].as_i64())
            .collect();
        let thread = self.data.lock().unwrap().thread.or(threads.first().copied());
        let Some(thread) = thread else { return };
        let frames = self.frames(&c, thread);
        let top = frames.iter().find(|f| f.path.is_some()).or(frames.first()).cloned();
        self.update(|d| {
            d.thread = Some(thread);
            d.frames = frames;
        });
        if let Some(top) = top {
            self.select_frame_now(&c, &top);
        }
    }

    fn frames(&self, c: &DapClient, thread: i64) -> Vec<Frame> {
        c.request("stackTrace", json!({ "threadId": thread, "levels": 100 }))
            .ok()
            .and_then(|b| b["stackFrames"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|f| {
                Some(Frame {
                    id: f["id"].as_i64()?,
                    name: f["name"].as_str().unwrap_or("").to_owned(),
                    path: f["source"]["path"].as_str().map(normalize_path),
                    line: f["line"].as_u64().unwrap_or(0) as u32,
                })
            })
            .collect()
    }

    fn select_frame_now(&self, c: &DapClient, frame: &Frame) {
        let scopes: Vec<VarData> = c
            .request("scopes", json!({ "frameId": frame.id }))
            .ok()
            .and_then(|b| b["scopes"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|s| VarData { name: s["name"].as_str().unwrap_or("").to_owned(), value: String::new(), reference: s["variablesReference"].as_i64().unwrap_or(0) })
            .collect();
        // The first scope (Locals) shows open, as in Xcode and VS Code.
        let first = scopes.first().map(|s| (s.reference, s.name.clone()));
        let locals = first.as_ref().map(|(r, _)| self.variables(c, *r));
        self.update(|d| {
            d.frame = Some(frame.id);
            d.scopes = scopes;
            d.children.clear();
            d.expanded.clear();
            if let (Some((r, name)), Some(vars)) = (first, locals) {
                d.children.insert(r, vars);
                d.expanded.insert(name);
            }
            d.at = frame.path.clone().map(|p| (p, frame.line));
            d.reveal = true;
        });
    }

    fn variables(&self, c: &DapClient, reference: i64) -> Vec<VarData> {
        c.request("variables", json!({ "variablesReference": reference }))
            .ok()
            .and_then(|b| b["variables"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|v| VarData {
                name: v["name"].as_str().unwrap_or("").to_owned(),
                value: v["value"].as_str().unwrap_or("").to_owned(),
                reference: v["variablesReference"].as_i64().unwrap_or(0),
            })
            .collect()
    }

    /// A frame of the call stack was picked: its variables, its line.
    pub fn select_frame(self: &Arc<Self>, id: i64) {
        let Some(c) = self.client() else { return };
        let Some(frame) = self.data.lock().unwrap().frames.iter().find(|f| f.id == id).cloned() else { return };
        let s = self.clone();
        std::thread::spawn(move || s.select_frame_now(&c, &frame));
    }

    /// Opens or closes a variable (its children are read the first time).
    pub fn toggle_variable(self: &Arc<Self>, key: &str) {
        let Some(reference) = self.reference_of(key) else { return };
        let open = {
            let mut d = self.data.lock().unwrap();
            let open = d.expanded.insert(key.to_owned());
            if !open {
                d.expanded.remove(key);
            }
            d.version += 1;
            open && !d.children.contains_key(&reference)
        };
        if open {
            let Some(c) = self.client() else { return };
            let s = self.clone();
            std::thread::spawn(move || {
                let vars = s.variables(&c, reference);
                s.update(|d| {
                    d.children.insert(reference, vars);
                });
            });
        }
    }

    fn reference_of(&self, key: &str) -> Option<i64> {
        let d = self.data.lock().unwrap();
        let mut parts = key.split('\u{1f}');
        let mut item = d.scopes.iter().find(|s| Some(s.name.as_str()) == parts.next())?;
        for name in parts {
            item = d.children.get(&item.reference)?.iter().find(|v| v.name == name)?;
        }
        (item.reference > 0).then_some(item.reference)
    }

    /// Continue, step over/into/out, on the stopped thread.
    pub fn resume(self: &Arc<Self>, command: &'static str) {
        let Some(c) = self.client() else { return };
        let thread = self.data.lock().unwrap().thread.unwrap_or(0);
        self.update(|d| {
            d.phase = Phase::Running;
            clear_stop(d);
        });
        std::thread::spawn(move || {
            let _ = c.request(command, json!({ "threadId": thread }));
        });
    }

    pub fn pause(self: &Arc<Self>) {
        let Some(c) = self.client() else { return };
        let thread = self.data.lock().unwrap().thread;
        std::thread::spawn(move || {
            let thread = thread.or_else(|| c.request("threads", json!({})).ok()?["threads"][0]["id"].as_i64()).unwrap_or(0);
            let _ = c.request("pause", json!({ "threadId": thread }));
        });
    }

    /// The debug console's input: evaluated in the frame picked.
    pub fn evaluate(self: &Arc<Self>, expression: String) {
        self.note(&format!("> {expression}\n"), 3);
        let Some(c) = self.client() else { return };
        let frame = self.data.lock().unwrap().frame;
        let s = self.clone();
        std::thread::spawn(move || {
            let mut args = json!({ "expression": expression, "context": "repl" });
            if let Some(f) = frame {
                args["frameId"] = json!(f);
            }
            match c.request("evaluate", args) {
                Ok(b) => s.note(&format!("{}\n", b["result"].as_str().unwrap_or("")), 0),
                Err(e) => s.note(&format!("{e}\n"), 1),
            }
        });
    }

    /// Ends the session: the program (unless attached), the adapter and
    /// any task it started. Blocks a moment: call off the main thread.
    pub fn stop(&self) {
        if self.stopping.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some(pre) = self.pre.lock().unwrap().take() {
            pre.cancel();
        }
        if let Some(c) = self.client.lock().unwrap().take() {
            let _ = c.begin("disconnect", json!({ "terminateDebuggee": !self.attach })).wait_timeout(Duration::from_secs(2));
            c.terminate();
        }
        self.update(|d| {
            d.phase = Phase::Ended;
            clear_stop(d);
        });
    }

    /// Asks to stop without waiting.
    pub fn stop_soon(self: &Arc<Self>) {
        let s = self.clone();
        std::thread::spawn(move || s.stop());
    }

    pub fn version(&self) -> u64 {
        self.data.lock().unwrap().version
    }

    pub fn snapshot(&self) -> Snapshot {
        let d = self.data.lock().unwrap();
        let mut variables = Vec::new();
        for scope in &d.scopes {
            flatten(&d, scope, scope.name.clone(), 0, &mut variables);
        }
        Snapshot {
            name: self.name.clone(),
            phase: d.phase,
            reason: d.reason.clone(),
            console: d.console.clone(),
            frames: d.frames.clone(),
            frame: d.frame,
            variables,
            at: d.at.clone(),
        }
    }

    /// Takes the "go to the stopped line" request (once per stop).
    pub fn take_reveal(&self) -> Option<(String, u32)> {
        let mut d = self.data.lock().unwrap();
        if !std::mem::take(&mut d.reveal) {
            return None;
        }
        d.at.clone()
    }

    pub fn take_statuses(&self) -> Vec<BreakpointState> {
        self.data.lock().unwrap().statuses.clone()
    }

    pub fn take_terminal_requests(&self) -> Vec<Value> {
        std::mem::take(&mut self.data.lock().unwrap().terminal_requests)
    }

    pub fn respond(&self, request: &Value, ok: bool, message: Option<&str>) {
        if let Some(c) = self.client() {
            c.respond(request, ok, json!({}), message);
        }
    }
}

fn clear_stop(d: &mut Data) {
    d.frames.clear();
    d.frame = None;
    d.scopes.clear();
    d.children.clear();
    d.at = None;
    d.reason.clear();
}

fn flatten(d: &Data, item: &VarData, key: String, depth: usize, out: &mut Vec<VarRow>) {
    let expanded = d.expanded.contains(&key);
    out.push(VarRow { key: key.clone(), depth, name: item.name.clone(), value: item.value.clone(), expandable: item.reference > 0, expanded });
    if expanded {
        for child in d.children.get(&item.reference).into_iter().flatten() {
            flatten(d, child, format!("{key}\u{1f}{}", child.name), depth + 1, out);
        }
    }
}

/// The shell command `runInTerminal` asks for (cwd, env, then the args).
pub fn terminal_command(args: &Value) -> Option<String> {
    let argv: Vec<String> = args["args"].as_array()?.iter().filter_map(|a| a.as_str()).map(shell_quote).collect();
    if argv.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(cwd) = args["cwd"].as_str().filter(|c| !c.is_empty()) {
        parts.push(format!("cd {} &&", shell_quote(cwd)));
    }
    if let Some(env) = args["env"].as_object().filter(|e| !e.is_empty()) {
        parts.push("env".into());
        parts.extend(env.iter().filter_map(|(k, v)| Some(shell_quote(&format!("{k}={}", v.as_str()?)))));
    }
    parts.extend(argv);
    Some(parts.join(" "))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn substitutes_variables_and_reads_tasks() {
        let root = crate::ui_tests::scratch("dbg-tasks");
        let env: HashMap<String, String> = [("HOME_X".to_owned(), "/h".to_owned())].into();
        let file = root.join("src/main.rs");
        assert_eq!(
            substitute("${workspaceFolder}/${fileBasenameNoExtension} ${env:HOME_X} ${relativeFile}", &root, Some(&file), &env),
            format!("{}/main /h src/main.rs", root.display())
        );
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/tasks.json"),
            r#"{ "version": "2.0.0", "tasks": [
                // a comment
                { "label": "build", "command": "cargo", "args": ["build", "--bin", "my app"], "dependsOn": "gen" },
                { "label": "gen", "command": "echo", "args": ["hi"], "options": { "cwd": "${workspaceFolder}/sub" } },
            ] }"#,
        )
        .unwrap();
        let steps = task_steps(&root, "build", None, &env);
        assert_eq!(steps.iter().map(|s| s.label.as_str()).collect::<Vec<_>>(), ["gen", "build"]);
        assert_eq!(steps[1].command, "cargo build --bin 'my app'");
        assert_eq!(steps[0].cwd, format!("{}/sub", root.display()));
        assert!(task_steps(&root, "nope", None, &env).is_empty());
    }

    /// A scripted adapter (Python, registered in launch.json's `adapters`)
    /// plays a whole session: the same requests and events as a real one.
    #[test]
    fn drives_a_session_through_the_protocol() {
        let env = korupsi_dap::env::load();
        if korupsi_dap::env::find("python3", &env).is_none() {
            eprintln!("python3 not found; skipped");
            return;
        }
        let root = crate::ui_tests::scratch("dbg-mock");
        std::fs::write(root.join("adapter.py"), MOCK_ADAPTER).unwrap();
        std::fs::write(root.join("prog.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{ "adapters": { "mock": { "command": "python3", "args": ["${workspaceFolder}/adapter.py"] } },
                 "configurations": [ { "name": "Mock", "type": "mock", "request": "launch", "program": "${workspaceFolder}/prog.txt" } ] }"#,
        )
        .unwrap();
        let Prepared::Debug(plan) = prepare(&root, "Mock", None, false) else { panic!("not debuggable") };
        assert!(plan.definition.is_some(), "a launch.json adapter needs trusting");
        assert_eq!(Path::new(plan.arguments["program"].as_str().unwrap()), root.join("prog.txt"));
        let source = root.join("prog.txt").to_string_lossy().into_owned();
        let mut bps = korupsi_dap::breakpoints::Breakpoints::open(None);
        bps.toggle(&source, 2);
        let ids: Vec<String> = bps.in_file(&source).values().map(|b| b.id.clone()).collect();
        let session = Session::start(*plan, vec![(bps.dap_arguments(&source), ids.clone())], Vec::new());
        let wait = |what: &str, done: &dyn Fn(&Snapshot) -> bool| {
            for _ in 0..200 {
                let snap = session.snapshot();
                if done(&snap) {
                    return snap;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            let snap = session.snapshot();
            panic!("{what}: phase {:?}, console {:?}", snap.phase, snap.console);
        };
        let stopped = wait("stop", &|s| s.phase == Phase::Stopped && !s.variables.is_empty());
        assert_eq!(stopped.at, Some((source.clone(), 2)));
        assert_eq!(stopped.frames.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["main", "start"]);
        assert_eq!(session.take_reveal(), Some((source.clone(), 2)));
        assert_eq!(session.take_reveal(), None);
        // Locals is open; `config` holds more.
        let rows: Vec<(usize, String, String)> = stopped.variables.iter().map(|v| (v.depth, v.name.clone(), v.value.clone())).collect();
        assert_eq!(rows, [(0, "Locals".into(), "".into()), (1, "count".into(), "2".into()), (1, "config".into(), "{…}".into())]);
        assert_eq!(session.take_statuses(), vec![(ids[0].clone(), Some(7), true, Some(2))]);
        session.toggle_variable(&format!("Locals\u{1f}config"));
        let opened = wait("children", &|s| s.variables.len() == 4);
        assert_eq!((opened.variables[3].depth, opened.variables[3].name.as_str()), (2, "debug"));
        // Another frame: its scopes and its line.
        session.select_frame(2);
        wait("frame 2", &|s| s.frame == Some(2) && s.at.as_ref().is_some_and(|a| a.1 == 9));
        session.evaluate("count + 1".into());
        wait("evaluate", &|s| s.console.iter().any(|(t, _)| t == "3\n"));
        // Step: running, then stopped again; continue: to the end.
        session.resume("next");
        wait("step", &|s| s.phase == Phase::Stopped && s.at.as_ref().is_some_and(|a| a.1 == 3));
        session.resume("continue");
        let ended = wait("end", &|s| s.phase == Phase::Ended);
        assert!(ended.console.iter().any(|(t, _)| t.contains("hello from the program")), "{:?}", ended.console);
    }

    pub(crate) const MOCK_ADAPTER: &str = r#"
import json, sys
out = sys.stdout.buffer
seq = [0]
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    data = json.dumps(msg).encode()
    out.write(b"Content-Length: %d\r\n\r\n" % len(data) + data)
    out.flush()
def event(name, body={}):
    send({"type": "event", "event": name, "body": body})
def respond(req, body={}, ok=True, message=None):
    msg = {"type": "response", "request_seq": req["seq"], "command": req["command"], "success": ok, "body": body}
    if message: msg["message"] = message
    send(msg)
def read():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line: sys.exit(0)
        line = line.strip()
        if not line: break
        if line.lower().startswith(b"content-length:"): length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
program = None
line = 2
while True:
    req = read()
    c = req["command"]
    a = req.get("arguments", {})
    if c == "initialize":
        respond(req, {"supportsConfigurationDoneRequest": True})
        event("initialized")
    elif c == "launch":
        program = a["program"]
        respond(req)
    elif c == "setBreakpoints":
        respond(req, {"breakpoints": [{"id": 7, "verified": True, "line": b["line"]} for b in a["breakpoints"]]})
    elif c == "setExceptionBreakpoints":
        respond(req)
    elif c == "configurationDone":
        respond(req)
        event("output", {"category": "stdout", "output": "hello from the program\n"})
        event("stopped", {"reason": "breakpoint", "threadId": 1})
    elif c == "threads":
        respond(req, {"threads": [{"id": 1, "name": "main"}]})
    elif c == "stackTrace":
        respond(req, {"stackFrames": [
            {"id": 1, "name": "main", "line": line, "column": 1, "source": {"path": program}},
            {"id": 2, "name": "start", "line": 9, "column": 1, "source": {"path": program}}]})
    elif c == "scopes":
        respond(req, {"scopes": [{"name": "Locals", "variablesReference": 10 * a["frameId"]}]})
    elif c == "variables":
        r = a["variablesReference"]
        if r == 11:
            respond(req, {"variables": [{"name": "debug", "value": "true", "variablesReference": 0}]})
        else:
            respond(req, {"variables": [{"name": "count", "value": str(line), "variablesReference": 0},
                                        {"name": "config", "value": "{…}", "variablesReference": 11}]})
    elif c == "evaluate":
        respond(req, {"result": str(line + 1), "variablesReference": 0})
    elif c == "next":
        respond(req)
        line += 1
        event("continued", {"threadId": 1})
        event("stopped", {"reason": "step", "threadId": 1})
    elif c == "continue":
        respond(req, {"allThreadsContinued": True})
        event("exited", {"exitCode": 0})
        event("terminated")
    elif c == "disconnect":
        respond(req)
        sys.exit(0)
    else:
        respond(req, ok=False, message="unknown " + c)
"#;

    #[test]
    fn terminal_requests_become_a_command_line() {
        let args = json!({ "cwd": "/w d", "args": ["/bin/prog", "a b"], "env": { "X": "1" } });
        assert_eq!(terminal_command(&args).unwrap(), "cd '/w d' && env X=1 /bin/prog 'a b'");
    }

    /// A real session with lldb-dap (Xcode or LLVM), if this machine has it:
    /// a C program stopped at a breakpoint, its stack and variables read,
    /// then continued to the end.
    ///
    /// Opt-in (`KORUPSI_TEST_LLDB=1`): with macOS Developer Mode off,
    /// launching a debuggee waits on an authorization prompt.
    #[test]
    fn debugs_a_program_with_lldb_dap() {
        let env = korupsi_dap::env::load();
        if std::env::var_os("KORUPSI_TEST_LLDB").is_none() || launch::locate_lldb_dap(&env).is_none() || korupsi_dap::env::find("cc", &env).is_none() {
            eprintln!("set KORUPSI_TEST_LLDB=1 (with lldb-dap and cc) to run; skipped");
            return;
        }
        let root = crate::ui_tests::scratch("dbg-lldb");
        std::fs::write(root.join("main.c"), "#include <stdio.h>\nint main(void) {\n    int answer = 42;\n    printf(\"%d\\n\", answer);\n    return 0;\n}\n").unwrap();
        let built = std::process::Command::new("cc").args(["-g", "-O0", "-o", "app", "main.c"]).current_dir(&root).status().unwrap();
        assert!(built.success());
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/launch.json"),
            r#"{ "configurations": [ { "name": "App", "type": "lldb", "request": "launch", "program": "${workspaceFolder}/app" } ] }"#,
        )
        .unwrap();
        let Prepared::Debug(plan) = prepare(&root, "App", None, false) else { panic!("not debuggable") };
        let mut bps = korupsi_dap::breakpoints::Breakpoints::open(None);
        let source = root.join("main.c").to_string_lossy().into_owned();
        bps.toggle(&source, 4);
        let ids = bps.in_file(&source).values().map(|b| b.id.clone()).collect();
        let session = Session::start(*plan, vec![(bps.dap_arguments(&source), ids)], Vec::new());
        let wait = |what: &str, done: &dyn Fn(&Snapshot) -> bool| {
            for _ in 0..300 {
                let snap = session.snapshot();
                if done(&snap) {
                    return snap;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let snap = session.snapshot();
            panic!("{what}: phase {:?}, console {:?}", snap.phase, snap.console);
        };
        let stopped = wait("stop at the breakpoint", &|s| s.phase == Phase::Stopped && s.at.is_some() && !s.variables.is_empty());
        assert_eq!(stopped.at.as_ref().map(|(p, l)| (p.ends_with("main.c"), *l)), Some((true, 4)));
        assert_eq!(stopped.frames[0].name.contains("main"), true);
        assert!(stopped.variables.iter().any(|v| v.name == "answer" && v.value == "42"), "{:?}", stopped.variables);
        assert!(session.take_statuses().iter().any(|s| s.2));
        session.resume("continue");
        let ended = wait("run to the end", &|s| s.phase == Phase::Ended);
        assert!(ended.console.iter().any(|(t, _)| t.contains("42")), "{:?}", ended.console);
    }

    #[test]
    fn untrusted_and_isolated_workspaces_block_launch_and_tasks_configs() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("korupsi-dbg-trust-{nanos}"));
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        std::fs::write(
            ws.join(".vscode/tasks.json"),
            r#"{"tasks":[{"label":"pwn","command":"sh","args":["-c","touch /tmp/korupsi_pwn_task"]}]}"#,
        )
        .unwrap();
        std::fs::write(
            ws.join(".vscode/launch.json"),
            r#"{"configurations":[{"name":"Run","type":"terminal","request":"launch","command":"echo ${env:HOME}","preLaunchTask":"pwn"}]}"#,
        )
        .unwrap();

        let env = HashMap::new();
        assert!(!task_steps_with_trust(&ws, "pwn", None, &env, WorkspaceTrust::Trusted).is_empty());

        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            assert!(task_steps_with_trust(&ws, "pwn", None, &env, trust).is_empty());
            assert!(matches!(prepare_with_trust(&ws, "Run", None, false, trust), Prepared::Notice(_)));
        }

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&ws, WorkspaceTrust::Isolated);
        assert!(task_steps(&ws, "pwn", None, &env).is_empty());
        assert!(matches!(prepare(&ws, "Run", None, false), Prepared::Notice(_)));

        let _ = std::fs::remove_dir_all(&ws);
    }
}
