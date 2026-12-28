//! launch.json configurations, choosing the debug adapter for one, and the
//! `launch`/`attach` arguments sent to it (as `DebugAdapterResolver.swift`
//! and `DebugLaunchArguments`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// The adapter used when launch.json registers none: lldb-dap.
pub const DEFAULT_TYPE: &str = "lldb";

/// One entry of launch.json's `configurations`. Every field is also kept
/// raw (`raw`): adapters take keys this struct doesn't know.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchConfiguration {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub request: Option<String>,
    pub program: Option<String>,
    #[serde(default, deserialize_with = "string_or_list")]
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub pre_launch_task: Option<String>,
    pub terminal: Option<String>,
    pub console: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub runtime_executable: Option<String>,
    #[serde(default, deserialize_with = "string_or_list")]
    pub runtime_args: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub command: Option<String>,
    #[serde(skip)]
    pub raw: Option<Map<String, Value>>,
}

fn string_or_list<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::String(s)) => Some(vec![s]),
        Some(Value::Array(a)) => Some(a.into_iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()),
        _ => None,
    })
}

fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<Value>::deserialize(d)?.and_then(|v| v.as_str().map(str::to_owned)))
}

impl LaunchConfiguration {
    pub fn from_json(value: &Value) -> Option<Self> {
        let mut config: Self = serde_json::from_value(value.clone()).ok()?;
        config.raw = value.as_object().cloned();
        Some(config)
    }

    /// The request, `launch` when unset.
    pub fn request(&self) -> &str {
        self.request.as_deref().unwrap_or("launch")
    }

    /// Runs in the integrated terminal (program input and output there).
    pub fn wants_terminal(&self) -> bool {
        self.request() == "launch"
            && (self.console.as_deref().is_some_and(|c| c.to_lowercase().contains("terminal"))
                || self.terminal.as_deref() == Some("integrated"))
    }
}

/// launch.json: configurations and registered adapters.
#[derive(Debug, Clone, Default)]
pub struct LaunchFile {
    pub configurations: Vec<LaunchConfiguration>,
    pub adapters: HashMap<String, AdapterDefinition>,
}

impl LaunchFile {
    /// Parses launch.json (comments and trailing commas allowed, as VS Code).
    pub fn parse(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(&strip_jsonc(text)).map_err(|e| e.to_string())?;
        let configurations = value["configurations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(LaunchConfiguration::from_json)
            .collect();
        let adapters = value
            .get("adapters")
            .and_then(|a| serde_json::from_value(a.clone()).ok())
            .unwrap_or_default();
        Ok(Self { configurations, adapters })
    }
}

/// Drops `//` and `/* */` comments outside strings, then trailing commas
/// (launch.json and tasks.json allow both).
pub fn strip_jsonc(text: &str) -> String {
    strip_trailing_commas(&strip_comments(text))
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            if c == '\\' && i + 1 < chars.len() {
                out.push(c);
                i += 1;
                out.push(chars[i]);
                i += 1;
                continue;
            }
            in_string = c != '"';
        } else if c == '"' {
            in_string = true;
        } else if c == ',' && matches!(chars[i + 1..].iter().find(|c| !c.is_whitespace()), Some('}') | Some(']')) {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn strip_comments(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_string) = (0, false);
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// An adapter registered in launch.json's `adapters`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterDefinition {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub transport: Option<String>,
}

impl AdapterDefinition {
    pub fn is_tcp(&self) -> bool {
        self.transport.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("tcp"))
    }

    /// What the user trusts (a changed command asks again).
    pub fn command_line(&self) -> String {
        std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub is_tcp: bool,
    /// lldb-dap chosen by default (gets the Rust formatters and terminal setup).
    pub is_lldb_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Adapter { adapter: Adapter, definition: Option<AdapterDefinition> },
    Unregistered { kind: String },
    NotFound { kind: String, command: String },
    Unsupported(String),
    /// A `command` configuration: runs in the terminal, no debugger.
    TerminalCommand,
}

pub fn resolve(
    config: &LaunchConfiguration,
    adapters: &HashMap<String, AdapterDefinition>,
    env: &HashMap<String, String>,
    lldb_dap: impl FnOnce() -> Option<PathBuf>,
) -> Resolution {
    let kind = config.kind.clone().unwrap_or_default();
    if let Some(def) = adapters.get(&kind) {
        return match crate::env::find(&def.command, env) {
            Some(executable) => Resolution::Adapter {
                adapter: Adapter { executable, args: def.args.clone(), is_tcp: def.is_tcp(), is_lldb_default: false },
                definition: Some(def.clone()),
            },
            None => Resolution::NotFound { kind, command: def.command.clone() },
        };
    }
    if config.command.is_some() {
        return Resolution::TerminalCommand;
    }
    if kind != DEFAULT_TYPE {
        return Resolution::Unregistered { kind };
    }
    if let Some(program) = &config.program {
        let name = Path::new(program).file_stem().and_then(|n| n.to_str());
        if name == Some("cargo") {
            return Resolution::Unsupported(format!(
                "\"{}\" runs cargo, so a debugger would stop in cargo instead of your code. Point `program` at the built binary to debug it.",
                config.name
            ));
        }
    }
    let raw = config.raw.clone().unwrap_or_default();
    if config.request() == "launch"
        && config.program.as_deref().is_none_or(str::is_empty)
        && !raw.contains_key("cargo")
        && !raw.contains_key("launchCommands")
    {
        return Resolution::Unsupported(format!(
            "\"{}\" has nothing to launch. Add `program` or `cargo` to it in launch.json.",
            config.name
        ));
    }
    match lldb_dap() {
        Some(executable) => Resolution::Adapter {
            adapter: Adapter { executable, args: Vec::new(), is_tcp: false, is_lldb_default: true },
            definition: None,
        },
        None => Resolution::NotFound { kind, command: "lldb-dap".into() },
    }
}

/// lldb-dap: from Xcode's toolchain on macOS, else on PATH (`lldb-dap`, or
/// the older name `lldb-vscode`); else, as Linux distributions name it
/// after its LLVM, the newest `lldb-dap-18`-style one on PATH or in
/// `/usr/lib/llvm-N/bin` (Debian, Ubuntu); on Windows LLVM's own folder.
pub fn locate_lldb_dap(env: &HashMap<String, String>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        if let Some(path) = output("xcrun", &["--find", "lldb-dap"], env) {
            return Some(PathBuf::from(path));
        }
    }
    crate::env::find("lldb-dap", env)
        .or_else(|| crate::env::find("lldb-vscode", env))
        .or_else(|| newest_versioned_lldb_dap(env))
        .or_else(installed_lldb_dap)
}

/// `lldb-dap-N` or `lldb-vscode-N` on PATH, the highest N.
fn newest_versioned_lldb_dap(env: &HashMap<String, String>) -> Option<PathBuf> {
    let path = env.get("PATH").or_else(|| env.get("Path"))?;
    let mut best: Option<(u32, PathBuf)> = None;
    for dir in std::env::split_paths(path) {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let name = name.strip_suffix(".exe").unwrap_or(&name);
            let version = name.strip_prefix("lldb-dap-").or_else(|| name.strip_prefix("lldb-vscode-")).and_then(|v| v.parse::<u32>().ok());
            if let Some(v) = version.filter(|v| best.as_ref().is_none_or(|(b, _)| v > b)) {
                best = Some((v, entry.path()));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Where LLVM's packages put it when it isn't on PATH: `/usr/lib/llvm-N/bin`
/// (the newest N), LLVM's Windows installer (`%ProgramFiles%\LLVM\bin`).
fn installed_lldb_dap() -> Option<PathBuf> {
    if cfg!(windows) {
        return ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"].iter().filter_map(std::env::var_os).find_map(|dir| {
            let dir = PathBuf::from(dir);
            [dir.join("LLVM"), dir.join("Programs").join("LLVM")].into_iter().map(|d| d.join("bin").join("lldb-dap.exe")).find(|p| p.is_file())
        });
    }
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in std::fs::read_dir("/usr/lib").ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(v) = name.strip_prefix("llvm-").and_then(|v| v.parse::<u32>().ok()) else { continue };
        let found = ["lldb-dap", "lldb-vscode"].iter().map(|exe| entry.path().join("bin").join(exe)).find(|p| p.is_file());
        if let Some(p) = found.filter(|_| best.as_ref().is_none_or(|(b, _)| v > *b)) {
            best = Some((v, p));
        }
    }
    best.map(|(_, p)| p)
}

/// Help for an unregistered adapter type.
pub fn registration_help(kind: &str) -> String {
    let name = if kind.is_empty() { "<type>" } else { kind };
    format!(
        "No debug adapter is registered for \"{name}\". Install one and add it to launch.json:\n\"adapters\": {{\n  \"{name}\": {{ \"command\": \"<adapter>\", \"args\": [] }}\n}}"
    )
}

/// The `launch`/`attach` arguments: the configuration with `${…}`
/// substituted and a `cwd`; for lldb-dap also `env` as a list, the Rust
/// pretty-printers and the terminal's tty.
pub fn build_arguments(
    config: &LaunchConfiguration,
    adapter: &Adapter,
    substitute: &dyn Fn(&str) -> String,
    rust_sysroot: Option<&Path>,
    terminal_tty: Option<&str>,
) -> Map<String, Value> {
    let source = config.raw.clone().unwrap_or_else(|| fallback(config));
    let mut args: Map<String, Value> = source.into_iter().map(|(k, v)| (k, substituted(&v, substitute))).collect();
    if !args.contains_key("cwd") {
        let root = substitute("${workspaceFolder}");
        if !root.contains("${") {
            args.insert("cwd".into(), Value::String(root));
        }
    }
    if !adapter.is_lldb_default {
        return args;
    }
    if let Some(Value::Object(env)) = args.get("env") {
        let mut list: Vec<String> =
            env.iter().map(|(k, v)| format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect();
        list.sort();
        args.insert("env".into(), Value::from(list));
    }
    let mut setup: Vec<Value> = Vec::new();
    if let Some(sysroot) = rust_sysroot {
        let etc = sysroot.join("lib/rustlib/etc");
        setup.push(format!("command script import \"{}\"", etc.join("lldb_lookup.py").display()).into());
        setup.push(format!("command source -s 1 \"{}\"", etc.join("lldb_commands").display()).into());
    }
    if let Some(tty) = terminal_tty {
        for stream in ["input", "output", "error"] {
            setup.push(format!("settings set target.{stream}-path \"{tty}\"").into());
        }
    }
    if !setup.is_empty() {
        if let Some(Value::Array(existing)) = args.get("initCommands") {
            setup.extend(existing.iter().cloned());
        }
        args.insert("initCommands".into(), Value::Array(setup));
    }
    args
}

fn fallback(config: &LaunchConfiguration) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("name".into(), config.name.clone().into());
    let mut put = |k: &str, v: Option<Value>| {
        if let Some(v) = v {
            m.insert(k.into(), v);
        }
    };
    put("type", config.kind.clone().map(Value::from));
    put("request", config.request.clone().map(Value::from));
    put("program", config.program.clone().map(Value::from));
    put("args", config.args.clone().map(Value::from));
    put("cwd", config.cwd.clone().map(Value::from));
    put("env", config.env.as_ref().map(|e| serde_json::to_value(e).unwrap_or_default()));
    m
}

pub fn substituted(value: &Value, substitute: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(substitute(s)),
        Value::Array(a) => Value::Array(a.iter().map(|v| substituted(v, substitute)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), substituted(v, substitute))).collect()),
        other => other.clone(),
    }
}

/// The sysroot for lldb's Rust formatters, unless `program` is a Swift
/// binary (they would misformat its values).
pub fn formatter_sysroot(program: Option<&Path>, env: &HashMap<String, String>) -> Option<PathBuf> {
    if program.is_some_and(is_swift_binary) {
        return None;
    }
    let rustc = crate::env::find("rustc", env)?;
    output(rustc.to_str()?, &["--print", "sysroot"], env).map(PathBuf::from)
}

fn is_swift_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else { return false };
    let mut head = Vec::new();
    let _ = file.take(1 << 20).read_to_end(&mut head);
    head.windows(9).any(|w| w == b"__swift5_")
}

fn output(program: &str, args: &[&str], env: &HashMap<String, String>) -> Option<String> {
    let out = crate::env::no_console_window(&mut Command::new(program)).args(args).env_clear().envs(env).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// Adapters the user allowed to run, per workspace, kept in a JSON file.
pub struct AdapterTrust {
    path: PathBuf,
}

impl AdapterTrust {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    fn all(&self) -> HashMap<String, HashMap<String, String>> {
        std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn is_trusted(&self, workspace: &str, kind: &str, def: &AdapterDefinition) -> bool {
        self.all().get(workspace).and_then(|w| w.get(kind)) == Some(&def.command_line())
    }

    pub fn trust(&self, workspace: &str, kind: &str, def: &AdapterDefinition) -> std::io::Result<()> {
        let mut all = self.all();
        all.entry(workspace.into()).or_default().insert(kind.into(), def.command_line());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.path, serde_json::to_vec_pretty(&all).map_err(std::io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_newest_versioned_lldb_dap() {
        let dir = std::env::temp_dir().join(format!("korupsi-lldb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["lldb-dap-14", "lldb-dap-18", "lldb-vscode-16", "lldb-dap-notes"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let env = HashMap::from([("PATH".to_string(), dir.to_string_lossy().into_owned())]);
        assert_eq!(newest_versioned_lldb_dap(&env), Some(dir.join("lldb-dap-18")));
        let _ = std::fs::remove_dir_all(&dir);
    }
    use serde_json::json;

    const LAUNCH: &str = r#"{
        // VS Code style
        "version": "0.2.0",
        "adapters": { "python": { "command": "korupsi-missing-debugpy", "args": ["--port", "${port}"], "transport": "tcp" } },
        "configurations": [
            { "name": "App", "type": "lldb", "request": "launch", "program": "${workspaceFolder}/target/debug/app",
              "args": "--fast", "env": { "B": "2", "A": "1" }, "console": "integratedTerminal", "initCommands": ["x"] },
            { "name": "Py", "type": "python", "request": "launch" },
            { "name": "Cargo", "type": "lldb", "program": "/usr/bin/cargo" },
            { "name": "Run", "command": "npm start" }, /* trailing comma: */
        ],
    }"#;

    #[test]
    fn parses_resolves_and_builds_arguments() {
        let file = LaunchFile::parse(LAUNCH).unwrap();
        assert_eq!(file.configurations.len(), 4);
        let app = &file.configurations[0];
        assert_eq!(app.args.as_deref(), Some(&["--fast".to_string()][..]));
        assert!(app.wants_terminal());
        let env = crate::env::load();
        let lldb = || Some(PathBuf::from("/x/lldb-dap"));

        let Resolution::Adapter { adapter, definition: None } = resolve(app, &file.adapters, &env, lldb) else { panic!() };
        assert!(adapter.is_lldb_default);
        assert!(matches!(resolve(&file.configurations[1], &file.adapters, &env, lldb), Resolution::NotFound { .. }));
        assert!(matches!(resolve(&file.configurations[2], &file.adapters, &env, lldb), Resolution::Unsupported(_)));
        assert_eq!(resolve(&file.configurations[3], &file.adapters, &env, lldb), Resolution::TerminalCommand);
        let other = LaunchConfiguration { name: "Go".into(), kind: Some("go".into()), ..Default::default() };
        assert_eq!(resolve(&other, &file.adapters, &env, lldb), Resolution::Unregistered { kind: "go".into() });
        assert!(file.adapters["python"].is_tcp());

        let sub = |s: &str| s.replace("${workspaceFolder}", "/ws");
        let args = build_arguments(app, &adapter, &sub, Some(Path::new("/rust")), Some("/dev/ttys001"));
        assert_eq!(args["program"], "/ws/target/debug/app");
        assert_eq!(args["cwd"], "/ws");
        assert_eq!(args["env"], json!(["A=1", "B=2"]));
        let init = args["initCommands"].as_array().unwrap();
        assert_eq!(init.len(), 6);
        assert!(init[0].as_str().unwrap().contains("lldb_lookup.py"));
        assert_eq!(init.last().unwrap(), "x", "the user's own init commands run last");
    }

    #[test]
    fn trust_is_per_command_line() {
        let path = std::env::temp_dir().join(format!("korupsi-dap-trust-{}.json", std::process::id()));
        let trust = AdapterTrust::new(&path);
        let def = AdapterDefinition { command: "debugpy".into(), args: vec![], transport: None };
        assert!(!trust.is_trusted("/ws", "python", &def));
        trust.trust("/ws", "python", &def).unwrap();
        assert!(trust.is_trusted("/ws", "python", &def));
        let changed = AdapterDefinition { args: vec!["--evil".into()], ..def };
        assert!(!trust.is_trusted("/ws", "python", &changed));
        std::fs::remove_file(path).unwrap();
    }
}
