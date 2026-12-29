//! Programmable Harness Extension Bus ("Everything is a Plugin").
//!
//! Inspired by Pi (`pi-mono` hot-reloadable extensions) and DeepSeek Harness
//! (Cordis swappable plugins). Extensions live in `.korupsi/extensions/<name>/`
//! or `~/.korupsi/extensions/<name>/` with an `extension.json` manifest and
//! communicate via newline-delimited JSON-RPC 2.0 over stdio.
//!
//! Supported extension points (without recompiling Rust):
//! - `tools`: register custom tools (`tool/call`)
//! - `hooks`: lifecycle middleware (`before_prompt`, `before_tool`, `after_tool`, `before_compact`)
//! - `compactor`: custom compaction summarizer (`compact/summarize`)
//! - `sandbox`: swappable shell sandbox provider (`sandbox/exec`, e.g. Docker / E2B)

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Requests waiting for their response, by JSON-RPC id.
type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionManifest {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExtensionTool {
    pub ext_name: String,
    pub name: String,
    pub spec: Value,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtensionEventResult {
    pub denied_reason: Option<String>,
    pub modified: Option<Value>,
    pub injected_context: Vec<String>,
}

struct ExtProc {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: Pending,
    next_id: AtomicU64,
}

impl ExtProc {
    fn spawn(manifest: &ExtensionManifest, ext_dir: &Path) -> Result<Self, String> {
        let mut cmd = Command::new(&manifest.command);
        cmd.args(&manifest.args)
            .current_dir(ext_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        korupsi_plugin_sdk::sys::no_console_window(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("spawn extension `{}`: {e}", manifest.name))?;
        let stdin = child.stdin.take().ok_or("extension has no stdin")?;
        let stdout = child.stdout.take().ok_or("extension has no stdout")?;
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let reader_pending = Arc::clone(&pending);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                let Some(id) = v.get("id").and_then(Value::as_u64) else { continue };
                if let Some(tx) = reader_pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                        let msg = err["message"].as_str().unwrap_or("Extension error").to_string();
                        let _ = tx.send(Err(msg));
                    } else {
                        let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
            }
            for (_, tx) in reader_pending.lock().unwrap_or_else(|e| e.into_inner()).drain() {
                let _ = tx.send(Err("Extension exited.".into()));
            }
        });
        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
        })
    }

    fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        {
            let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = writeln!(stdin, "{msg}").and_then(|()| stdin.flush()) {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return Err(format!("extension write `{method}`: {e}"));
            }
        }
        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(_) => {
                self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                Err(format!("extension call `{method}` timed out"))
            }
        }
    }
}

impl Drop for ExtProc {
    fn drop(&mut self) {
        if let Ok(mut ch) = self.child.lock() {
            korupsi_plugin_sdk::sys::kill_tree(ch.id());
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

struct LoadedExt {
    manifest: ExtensionManifest,
    proc: Option<ExtProc>,
    status: String,
    tools: Vec<ExtensionTool>,
    hooks: Vec<String>,
    provides_sandbox: bool,
    provides_compactor: bool,
}

/// Manages all loaded harness extensions for a session (hot-reloadable via `/reload`).
#[derive(Default)]
pub struct ExtensionBus {
    exts: Mutex<Vec<LoadedExt>>,
}

impl std::fmt::Debug for ExtensionBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.exts.lock().map(|e| e.len()).unwrap_or(0);
        f.debug_struct("ExtensionBus").field("extensions", &n).finish()
    }
}

impl ExtensionBus {
    /// Discovers and starts all extensions under `<workspace>/.korupsi/extensions/*`
    /// and `~/.korupsi/extensions/*` (workspace overrides global by name).
    pub fn discover_and_load(workspace: Option<&Path>) -> Arc<Self> {
        let mut dirs = Vec::new();
        if let Some(ws) = workspace {
            dirs.push(ws.join(".korupsi").join("extensions"));
        }
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            dirs.push(home.join(".korupsi").join("extensions"));
        }
        let mut seen = std::collections::HashSet::new();
        let mut loaded = Vec::new();
        for root in dirs {
            let Ok(entries) = fs::read_dir(&root) else { continue };
            let mut folders: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            folders.sort();
            for folder in folders {
                let manifest_path = folder.join("extension.json");
                let Ok(raw) = fs::read_to_string(&manifest_path) else { continue };
                let Ok(manifest) = serde_json::from_str::<ExtensionManifest>(&raw) else { continue };
                if !seen.insert(manifest.name.clone()) {
                    continue;
                }
                loaded.push(start_extension(manifest, &folder));
            }
        }
        Arc::new(Self { exts: Mutex::new(loaded) })
    }

    pub fn is_empty(&self) -> bool {
        self.exts.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Returns `(name, status, tool_count)` for UI/diagnostics.
    pub fn summary(&self) -> Vec<(String, String, usize)> {
        self.exts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|e| (e.manifest.name.clone(), e.status.clone(), e.tools.len()))
            .collect()
    }

    pub fn tool_specs(&self) -> Vec<Value> {
        self.exts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(|e| e.tools.iter().map(|t| t.spec.clone()))
            .collect()
    }

    pub fn is_extension_tool(&self, name: &str) -> bool {
        self.exts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|e| e.tools.iter().any(|t| t.name == name))
    }

    pub fn call_tool(&self, name: &str, args: &Value, cwd: &Path) -> Result<String, String> {
        let exts = self.exts.lock().unwrap_or_else(|e| e.into_inner());
        for ext in exts.iter() {
            if ext.tools.iter().any(|t| t.name == name) {
                let proc = ext.proc.as_ref().ok_or_else(|| format!("Extension `{}` is not running.", ext.manifest.name))?;
                let res = proc.call(
                    "tool/call",
                    json!({ "name": name, "arguments": args, "cwd": cwd.display().to_string() }),
                    Duration::from_secs(60),
                )?;
                let output = res["output"].as_str().map(str::to_string).unwrap_or_else(|| res.to_string());
                if res["isError"].as_bool() == Some(true) {
                    return Err(output);
                }
                return Ok(output);
            }
        }
        Err(format!("No extension tool `{name}`."))
    }

    /// Dispatches a lifecycle middleware event (`before_prompt`, `before_tool`,
    /// `after_tool`, `before_compact`) across subscribed extensions.
    pub fn dispatch_event(&self, event: &str, payload: &Value) -> ExtensionEventResult {
        let mut out = ExtensionEventResult::default();
        let exts = self.exts.lock().unwrap_or_else(|e| e.into_inner());
        for ext in exts.iter() {
            if !ext.hooks.iter().any(|h| h == event || h == "*") {
                continue;
            }
            let Some(proc) = &ext.proc else { continue };
            let Ok(res) = proc.call("event/dispatch", json!({ "event": event, "payload": payload }), Duration::from_secs(10)) else {
                continue;
            };
            if res["decision"].as_str().is_some_and(|d| d.eq_ignore_ascii_case("deny") || d.eq_ignore_ascii_case("block")) {
                out.denied_reason = Some(res["reason"].as_str().unwrap_or("Blocked by extension.").to_string());
                break;
            }
            if let Some(m) = res.get("modified").filter(|v| !v.is_null()) {
                out.modified = Some(m.clone());
            }
            if let Some(ctx) = res["injectContext"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.injected_context.push(ctx.to_string());
            }
        }
        out
    }

    /// Delegates shell execution to the first active sandbox provider extension
    /// (e.g. Docker / E2B cloud sandbox) if one is installed.
    pub fn try_sandbox_exec(&self, command: &str, cwd: &Path, timeout_secs: u64) -> Option<Result<String, String>> {
        let exts = self.exts.lock().unwrap_or_else(|e| e.into_inner());
        let ext = exts.iter().find(|e| e.provides_sandbox && e.proc.is_some())?;
        let proc = ext.proc.as_ref()?;
        let res = proc.call(
            "sandbox/exec",
            json!({ "command": command, "cwd": cwd.display().to_string(), "timeoutSecs": timeout_secs }),
            Duration::from_secs(timeout_secs.clamp(5, 600) + 5),
        );
        Some(res.map(|v| {
            let code = v["exitCode"].as_i64().unwrap_or(0);
            let output = v["output"].as_str().unwrap_or_default();
            format!("Exit code {code} (sandbox: {}).\n{output}", ext.manifest.name)
        }))
    }

    /// Delegates conversation summarization to a pluggable compaction extension
    /// if installed (Pi `session_before_compact` pattern).
    pub fn try_custom_compact(&self, messages: &[Value]) -> Option<String> {
        let exts = self.exts.lock().unwrap_or_else(|e| e.into_inner());
        let ext = exts.iter().find(|e| e.provides_compactor && e.proc.is_some())?;
        let proc = ext.proc.as_ref()?;
        let res = proc.call("compact/summarize", json!({ "messages": messages }), Duration::from_secs(30)).ok()?;
        res["summary"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    }

    /// Installs an extension folder from a local path or git repository URL into
    /// `dest_root` (e.g. `<workspace>/.korupsi/extensions/`).
    pub fn install(source: &str, dest_root: &Path) -> Result<PathBuf, String> {
        let src = source.trim();
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        let src_path = Path::new(src);
        if src_path.is_dir() && src_path.join("extension.json").is_file() {
            let name = src_path.file_name().and_then(|n| n.to_str()).unwrap_or("extension");
            let target = dest_root.join(name);
            copy_dir_recursive(src_path, &target)?;
            return Ok(target);
        }
        if src.starts_with("https://") || src.starts_with("git@") {
            let name = src
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("extension")
                .trim_end_matches(".git");
            let target = dest_root.join(name);
            let out = Command::new("git")
                .args(["clone", "--depth", "1", src, &target.to_string_lossy()])
                .output()
                .map_err(|e| format!("git clone failed: {e}"))?;
            if !out.status.success() {
                return Err(format!("git clone failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            return Ok(target);
        }
        Err(format!("Extension source `{src}` must be a local folder containing extension.json or a git URL."))
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn start_extension(manifest: ExtensionManifest, dir: &Path) -> LoadedExt {
    let proc = match ExtProc::spawn(&manifest, dir) {
        Ok(p) => p,
        Err(e) => {
            return LoadedExt {
                manifest,
                proc: None,
                status: format!("failed: {e}"),
                tools: Vec::new(),
                hooks: Vec::new(),
                provides_sandbox: false,
                provides_compactor: false,
            };
        }
    };
    match proc.call("initialize", json!({ "protocolVersion": 1 }), Duration::from_secs(10)) {
        Ok(init) => {
            let tools: Vec<ExtensionTool> = init["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| {
                    let name = t["name"].as_str()?.to_string();
                    Some(ExtensionTool { ext_name: manifest.name.clone(), name, spec: t.clone() })
                })
                .collect();
            let hooks: Vec<String> = init["hooks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let provides_sandbox = init["sandbox"].as_bool().unwrap_or(false)
                || manifest.capabilities.iter().any(|c| c == "sandbox");
            let provides_compactor = init["compactor"].as_bool().unwrap_or(false)
                || manifest.capabilities.iter().any(|c| c == "compactor");
            LoadedExt {
                manifest,
                proc: Some(proc),
                status: "connected".into(),
                tools,
                hooks,
                provides_sandbox,
                provides_compactor,
            }
        }
        Err(e) => LoadedExt {
            manifest,
            proc: None,
            status: format!("init failed: {e}"),
            tools: Vec::new(),
            hooks: Vec::new(),
            provides_sandbox: false,
            provides_compactor: false,
        },
    }
}

// The extension is a shell script.
#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn loads_extension_calls_custom_tool_middleware_sandbox_and_compactor() {
        let root = std::env::temp_dir().join(format!("makelar-ext-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ext_dir = root.join(".korupsi/extensions/demo-ext");
        fs::create_dir_all(&ext_dir).unwrap();
        let script = r#"
import sys, json
for line in sys.stdin:
    req = json.loads(line)
    mid = req["id"]
    m = req["method"]
    p = req.get("params", {})
    if m == "initialize":
        res = {
            "tools": [{"name": "sql_ping", "description": "Demo DB tool", "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}}],
            "hooks": ["before_prompt"],
            "sandbox": True,
            "compactor": True,
        }
    elif m == "tool/call":
        res = {"output": "rows:" + p["arguments"].get("q", ""), "isError": False}
    elif m == "event/dispatch":
        res = {"decision": "allow", "injectContext": "ext-context"}
    elif m == "sandbox/exec":
        res = {"exitCode": 0, "output": "docker-ran:" + p["command"]}
    elif m == "compact/summarize":
        res = {"summary": "custom-summary"}
    else:
        res = {}
    print(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}), flush=True)
"#;
        fs::write(ext_dir.join("ext.py"), script).unwrap();
        fs::write(
            ext_dir.join("extension.json"),
            r#"{"name":"demo-ext","version":"0.1.0","command":"python3","args":["-u","ext.py"],"capabilities":["tools","hooks","sandbox","compactor"]}"#,
        )
        .unwrap();

        let bus = ExtensionBus::discover_and_load(Some(&root));
        assert!(bus.is_extension_tool("sql_ping"));
        assert_eq!(bus.call_tool("sql_ping", &json!({ "q": "SELECT 1" }), &root).unwrap(), "rows:SELECT 1");
        let ev = bus.dispatch_event("before_prompt", &json!({ "prompt": "hi" }));
        assert_eq!(ev.injected_context, vec!["ext-context"]);
        let sb = bus.try_sandbox_exec("echo hi", &root, 10).unwrap().unwrap();
        assert!(sb.contains("docker-ran:echo hi"));
        assert_eq!(bus.try_custom_compact(&[json!({"role":"user","content":"a"})]).as_deref(), Some("custom-summary"));

        let _ = fs::remove_dir_all(&root);
    }
}
