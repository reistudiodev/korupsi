//! The Pi process: found on the user's machine (or the repo's own build in
//! .cache/pi), started in the workspace in RPC mode, fed commands on
//! stdin, read on a thread. Dropping the session kills the process.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::events::{self, Event};
use crate::settings::{self, Settings};

/// The approval gate, shipped inside the plugin and written to its data
/// folder at start (Pi loads extensions from files).
const APPROVAL_EXTENSION: &str = include_str!("../../ai-agent/extensions/korupsi-approval.ts");

/// RTK's own Pi extension: rewrites bash commands to `rtk …` so their
/// output reaches the model compressed. Needs the `rtk` binary on PATH.
const RTK_EXTENSION: &str = include_str!("../../ai-agent/extensions/rtk.ts");

/// The code graph: a `code_graph` tool (extension) that runs `korupsi-graph`
/// (find, callers, callees, tests, impact) over code-review-graph, which
/// must be installed.
const GRAPH_EXTENSION: &str = include_str!("../../ai-agent/extensions/code-graph.ts");
const GRAPH_CLI: &str = include_str!("../../ai-agent/tools/korupsi-graph");

/// Dynamic provider adapter: registers custom base URLs and model metadata for
/// OpenAI-compatible and Anthropic-compatible protocols.
const PROVIDER_EXTENSION: &str = include_str!("../../ai-agent/extensions/korupsi-provider.ts");

/// Always loaded: a smaller system prompt (Pi's own docs pointers out) and
/// the runaway guard (asks to continue every 50 tool calls in a request).
const PROMPT_EXTENSION: &str = include_str!("../../ai-agent/extensions/korupsi-prompt.ts");
const GUARD_EXTENSION: &str = include_str!("../../ai-agent/extensions/korupsi-guard.ts");

/// ask_user: the model stops to ask the user, the panel draws the question.
const ASK_EXTENSION: &str = include_str!("../../ai-agent/extensions/ask-user.ts");

/// RTK built by scripts/build-rtk.sh, for development.
const DEV_RTK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ai-agent/bin/rtk");

/// Makelar (Pi, rebranded) compiled by scripts/build-makelar.sh, for development.
const DEV_MAKELAR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../ai-agent/bin/makelar/makelar");

/// Pi's build fetched by scripts/build-makelar.sh, for development.
/// It reads the same package.json, so it also runs as Makelar.
const DEV_CLI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../.cache/pi/packages/coding-agent/dist/cli.js");

/// How to start Pi, and the user's shell PATH (Pi's bash tool needs git,
/// cargo, node… and an app started from the Dock only has /usr/bin).
#[derive(Debug, Clone, PartialEq)]
pub struct Install {
    pub program: PathBuf,
    /// Arguments before Pi's own (the cli.js path when run with node).
    pub prefix: Vec<String>,
    pub path_env: Option<String>,
}

/// Looks for Makelar: the path from settings, $KORUPSI_MAKELAR, the binary
/// shipped next to the plugin, this repo's builds, then `makelar` on the
/// login shell's PATH. A plain upstream `pi` is not used: it would show
/// Pi's name and may not match the extensions' API.
pub fn locate(custom: Option<&str>) -> Result<Install, String> {
    let path_env = login_shell_path();
    let from_env = std::env::var("KORUPSI_MAKELAR").ok();
    for candidate in [custom.map(str::to_string), from_env].into_iter().flatten() {
        if let Some(install) = install_for(Path::new(&candidate), path_env.as_deref()) {
            return Ok(install);
        }
    }
    let shipped = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("bin/makelar/makelar")));
    [shipped, Some(PathBuf::from(DEV_MAKELAR)), Some(PathBuf::from(DEV_CLI))]
        .into_iter()
        .flatten()
        .find_map(|p| install_for(&p, path_env.as_deref()))
        .or_else(|| find_in_path("makelar", path_env.as_deref()).map(|program| Install { program, prefix: Vec::new(), path_env: path_env.clone() }))
        .ok_or_else(|| "Makelar Code's agent (`makelar`) is missing. Reinstall the plugin, or set the path to a `makelar` binary in Settings.".to_string())
}

fn install_for(path: &Path, path_env: Option<&str>) -> Option<Install> {
    if path.extension().is_some_and(|e| e == "js") {
        let node = find_in_path("node", path_env)?;
        path.is_file().then(|| Install {
            program: node,
            prefix: vec![path.to_string_lossy().into_owned()],
            path_env: path_env.map(str::to_string),
        })
    } else {
        is_executable(path).then(|| Install { program: path.to_path_buf(), prefix: Vec::new(), path_env: path_env.map(str::to_string) })
    }
}

pub(crate) fn find_in_path(cmd: &str, path_env: Option<&str>) -> Option<PathBuf> {
    korupsi_plugin_sdk::exe::find_in_path(cmd, path_env)
}

pub(crate) fn is_executable(path: &Path) -> bool {
    korupsi_plugin_sdk::exe::is_executable(path)
}

/// Kills `pid` and every process below it. Pi runs each bash command in a
/// process group of its own and only cleans them up when it exits normally,
/// so killing Pi alone leaves a hung `cargo test` spinning forever.
pub fn kill_tree(pid: u32) {
    korupsi_plugin_sdk::sys::kill_tree(pid);
}

/// The login shell's PATH, with a timeout: a slow shell config must not
/// hang the panel.
fn login_shell_path() -> Option<String> {
    korupsi_plugin_sdk::sys::login_shell_path(Duration::from_secs(5))
}

/// RTK's binary: this repo's build (scripts/build-rtk.sh), one shipped in
/// the plugin's `bin/`, or `rtk` on the PATH.
pub fn locate_rtk(path_env: Option<&str>) -> Option<PathBuf> {
    let shipped = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("bin/rtk")));
    [Some(PathBuf::from(DEV_RTK)), shipped].into_iter().flatten().find(|p| is_executable(p)).or_else(|| find_in_path("rtk", path_env))
}

/// RTK's own count for `workspace`: tokens its compressed command output
/// saved, and the average share it cut. None if it has nothing yet.
pub fn rtk_gain(rtk: &Path, workspace: &Path) -> Option<(u64, f64)> {
    let out = Command::new(rtk).args(["gain", "--project", "--format", "json"]).current_dir(workspace).stderr(Stdio::null()).output().ok()?;
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    let saved = v["summary"]["total_saved"].as_u64()?;
    (saved > 0).then(|| (saved, v["summary"]["avg_savings_pct"].as_f64().unwrap_or(0.0)))
}

/// Whether code-review-graph (the code graph's backend) is installed.
pub fn graph_available(path_env: Option<&str>) -> bool {
    find_in_path("code-review-graph", path_env).is_some()
}

/// Writes `korupsi-graph` to `data_dir/tools` and returns that folder (to
/// put on Pi's PATH for the `code_graph` tool).
pub fn install_graph_cli(data_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = data_dir.join("tools");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("korupsi-graph");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(GRAPH_CLI) {
        std::fs::write(&path, GRAPH_CLI)?;
    }
    korupsi_plugin_sdk::exe::make_executable(&path)?;
    Ok(dir)
}

/// Writes the extensions where Pi can load them, in load order: RTK before
/// the guard and approval, so the approval card shows the command that will
/// run; the guard before approval, so a stopped run asks nothing more.
pub fn install_extensions(data_dir: &Path, rtk: bool, graph: bool, ask: bool) -> std::io::Result<Vec<PathBuf>> {
    let dir = data_dir.join("extensions");
    std::fs::create_dir_all(&dir)?;
    let mut files = vec![
        ("korupsi-provider.ts", PROVIDER_EXTENSION),
        ("korupsi-prompt.ts", PROMPT_EXTENSION),
    ];
    if rtk {
        files.push(("rtk.ts", RTK_EXTENSION));
    }
    if graph {
        files.push(("code-graph.ts", GRAPH_EXTENSION));
    }
    if ask {
        files.push(("ask-user.ts", ASK_EXTENSION));
    }
    files.push(("korupsi-guard.ts", GUARD_EXTENSION));
    files.push(("korupsi-approval.ts", APPROVAL_EXTENSION));
    files
        .into_iter()
        .map(|(name, text)| {
            let path = dir.join(name);
            if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
                std::fs::write(&path, text)?;
            }
            Ok(path)
        })
        .collect()
}

pub struct StartOptions<'a> {
    pub install: &'a Install,
    pub settings: &'a Settings,
    pub api_key: Option<&'a str>,
    pub workspace: Option<&'a str>,
    /// Where Pi keeps session files (so a restart can continue).
    pub session_dir: Option<&'a Path>,
    /// Continue this session instead of starting a new one.
    pub resume: Option<&'a str>,
    /// Extension files, in load order.
    pub extensions: &'a [PathBuf],
    /// RTK's binary: its folder goes first on Pi's PATH.
    pub rtk: Option<&'a Path>,
    /// Folder holding `korupsi-graph` (`install_graph_cli`), put on Pi's
    /// PATH; the `code_graph` extension must be in `extensions`.
    pub graph: Option<&'a Path>,
    /// Trust the workspace's own Pi config (`.pi/mcp.json` and the like).
    pub trust_project: bool,
    /// Enable MCP support (-e builtin:mcp).
    pub mcp_enabled: bool,
}

/// The arguments after `install.prefix`.
pub fn args(o: &StartOptions<'_>) -> Vec<String> {
    let provider = o.settings.effective_provider();
    let mut args: Vec<String> = ["--mode", "rpc", "--provider", provider, "--model", &o.settings.model, "--thinking", &o.settings.thinking]
        .map(str::to_string)
        .into();
    for flag in &o.settings.custom_flags {
        if !args.contains(flag) {
            args.push(flag.clone());
        }
    }
    // Only our extensions and skills: the user's own (Pi discovers every
    // skill in ~/.agents/skills, ~4.8k tokens of descriptions on one
    // machine) would ride along in every model call and change the prompt
    // behind the panel's back.
    args.push("--no-extensions".into());
    args.push("--no-skills".into());
    for ext in o.extensions {
        args.extend(["-e".into(), ext.to_string_lossy().into_owned()]);
    }
    if o.mcp_enabled {
        args.extend(["-e".into(), "builtin:mcp".into()]);
    }
    if o.trust_project {
        args.push("--approve".into());
    }
    match o.session_dir {
        Some(dir) => args.extend(["--session-dir".into(), dir.to_string_lossy().into_owned()]),
        None => args.push("--no-session".into()),
    }
    if let (Some(id), Some(_)) = (o.resume, o.session_dir) {
        args.extend(["--session".into(), id.to_string()]);
    }
    args
}

/// A running Pi. Dropping it stops the process.
pub struct Session {
    child: Arc<Mutex<Child>>,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicU64,
}

impl Session {
    /// `on_event` runs on the reader thread for every event; `on_exit` once
    /// when the process ends, with the tail of its stderr.
    pub fn start(
        o: StartOptions<'_>,
        on_event: impl Fn(Event) + Send + 'static,
        on_exit: impl FnOnce(String) + Send + 'static,
    ) -> std::io::Result<Session> {
        let mut cmd = Command::new(&o.install.program);
        cmd.args(&o.install.prefix).args(args(&o));
        let rtk_dir = o.rtk.and_then(Path::parent).map(|d| d.to_string_lossy().into_owned());
        let graph_dir = o.graph.map(|d| d.to_string_lossy().into_owned());
        let path = [rtk_dir, graph_dir, o.install.path_env.clone()].into_iter().flatten().collect::<Vec<_>>().join(":");
        if !path.is_empty() {
            cmd.env("PATH", path);
        }
        if let Some(ws) = o.workspace {
            cmd.current_dir(ws);
        }
        // Custom environment variables from settings JSON (e.g. makelarCode.environmentVariables)
        for (k, v) in &o.settings.env {
            cmd.env(k, v);
        }
        cmd.env("KORUPSI_MODEL", &o.settings.model);
        if let Some(t) = &o.settings.api_type {
            cmd.env("KORUPSI_API_TYPE", t);
        }
        if let Some(url) = &o.settings.base_url {
            cmd.env("KORUPSI_BASE_URL", url);
            if o.settings.api_type.as_deref() == Some("anthropic") {
                cmd.env("ANTHROPIC_BASE_URL", url);
            } else {
                cmd.env("OPENAI_BASE_URL", url);
            }
        }
        // BytePlus / Ark default base URL if not already specified
        if (o.settings.provider == "byteplus" || o.settings.provider == "ark") && !o.settings.env.iter().any(|(k, _)| k == "OPENAI_BASE_URL") {
            cmd.env("OPENAI_BASE_URL", "https://ark.cn-beijing.volces.com/api/v3");
        }
        if let (Some(var), Some(key)) = (settings::key_env(&o.settings.provider), o.api_key) {
            cmd.env(var, key);
        }
        if let Some(key) = o.api_key.or(o.settings.api_key.as_deref()) {
            if o.settings.api_type.as_deref() == Some("anthropic") {
                cmd.env("ANTHROPIC_API_KEY", key);
            } else if o.settings.provider == "byteplus" || o.settings.provider == "ark" {
                cmd.env("OPENAI_API_KEY", key);
                cmd.env("ARK_API_KEY", key);
            } else if o.settings.provider == "deepseek" && o.settings.base_url.is_none() {
                cmd.env("DEEPSEEK_API_KEY", key);
            } else {
                cmd.env("OPENAI_API_KEY", key);
            }
        }
        cmd.env("KORUPSI_APPROVAL", &o.settings.approval);
        if o.rtk.is_some() {
            // Our build has no telemetry endpoint compiled in; say no anyway.
            cmd.env("RTK_TELEMETRY_DISABLED", "1");
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
        let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
        let child = Arc::new(Mutex::new(child));

        // stderr: forwarded to the plugin log, last lines kept for errors.
        let tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let tail_writer = tail.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("pi: {line}");
                let mut t = tail_writer.lock().unwrap_or_else(|e| e.into_inner());
                t.push(line);
                if t.len() > 8 {
                    t.remove(0);
                }
            }
        });

        // stdout: one record per LF. `lines()` splits on '\n' only, so the
        // U+2028/U+2029 Pi's JSON strings may hold stay inside their record.
        let waiter = child.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for event in events::parse(line.trim_end_matches('\r')) {
                    on_event(event);
                }
            }
            let _ = waiter.lock().unwrap_or_else(|e| e.into_inner()).wait();
            let tail = tail.lock().unwrap_or_else(|e| e.into_inner()).join("\n");
            on_exit(tail);
        });

        Ok(Session { child, stdin: Mutex::new(stdin), next_id: AtomicU64::new(1) })
    }

    /// A fresh command id ("k1", "k2"…).
    pub fn next_id(&self) -> String {
        format!("k{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    pub fn send(&self, command: &Value) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        writeln!(stdin, "{command}")?;
        stdin.flush()
    }

    pub fn kill(&self) {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(child.try_wait(), Ok(None)) {
            kill_tree(child.id());
        }
        let _ = child.kill();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn kill_tree_reaches_detached_grandchildren() {
        // The grandchild sits in a process group of its own, as Pi's bash commands do.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "perl -e 'setpgrp(0,0); sleep 100' & echo $!; wait"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let grandchild = line.trim().to_string();
        std::thread::sleep(Duration::from_millis(200));
        kill_tree(child.id());
        let _ = child.wait();
        std::thread::sleep(Duration::from_millis(100));
        let alive = Command::new("kill").args(["-0", &grandchild]).stderr(Stdio::null()).status().unwrap().success();
        assert!(!alive, "grandchild {grandchild} survived");
    }

    fn options<'a>(install: &'a Install, settings: &'a Settings) -> StartOptions<'a> {
        StartOptions { install, settings, api_key: None, workspace: None, session_dir: None, resume: None, extensions: &[], rtk: None, graph: None, trust_project: false, mcp_enabled: false }
    }

    #[test]
    fn args_pick_model_and_rpc_mode() {
        let install = Install { program: "pi".into(), prefix: vec![], path_env: None };
        let settings = Settings::default();
        let args = args(&options(&install, &settings));
        assert_eq!(&args[..8], ["--mode", "rpc", "--provider", "deepseek", "--model", "deepseek-flash", "--thinking", "off"]);
        assert!(args.contains(&"--no-session".to_string()));
        assert!(args.contains(&"--no-extensions".to_string()));
        assert!(args.contains(&"--no-skills".to_string()));
    }

    #[test]
    fn args_enable_mcp_builtin_extension() {
        let install = Install { program: "pi".into(), prefix: vec![], path_env: None };
        let settings = Settings::default();
        let mut opt = options(&install, &settings);
        opt.mcp_enabled = true;
        let args = args(&opt);
        assert!(args.windows(2).any(|w| w[0] == "-e" && w[1] == "builtin:mcp"));
    }

    #[test]
    fn resume_needs_a_session_dir() {
        let install = Install { program: "pi".into(), prefix: vec![], path_env: None };
        let settings = Settings::default();
        let dir = PathBuf::from("/tmp/s");
        let mut o = options(&install, &settings);
        o.resume = Some("abc");
        assert!(!args(&o).contains(&"--session".to_string()));
        o.session_dir = Some(&dir);
        let a = args(&o);
        assert!(a.windows(2).any(|w| w == ["--session", "abc"]));
        assert!(a.windows(2).any(|w| w == ["--session-dir", "/tmp/s"]));
    }

    #[test]
    fn js_entry_runs_with_node() {
        let install = install_for(Path::new(DEV_CLI), std::env::var("PATH").ok().as_deref());
        if Path::new(DEV_CLI).is_file() {
            let install = install.expect("dev build should be usable");
            assert!(install.program.ends_with("node"));
            assert_eq!(install.prefix, [DEV_CLI]);
        }
    }

    #[test]
    fn writes_the_extensions_in_load_order() {
        let dir = std::env::temp_dir().join(format!("korupsi-ext-{}", std::process::id()));
        let names = |exts: Vec<PathBuf>| exts.iter().map(|e| e.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let base = install_extensions(&dir, false, false, false).unwrap();
        assert_eq!(std::fs::read_to_string(base.last().unwrap()).unwrap(), APPROVAL_EXTENSION);
        assert_eq!(names(base), ["korupsi-provider.ts", "korupsi-prompt.ts", "korupsi-guard.ts", "korupsi-approval.ts"]);
        assert_eq!(
            names(install_extensions(&dir, true, true, true).unwrap()),
            ["korupsi-provider.ts", "korupsi-prompt.ts", "rtk.ts", "code-graph.ts", "ask-user.ts", "korupsi-guard.ts", "korupsi-approval.ts"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn graph_cli_is_installed_executable() {
        let dir = std::env::temp_dir().join(format!("korupsi-graph-{}", std::process::id()));
        let tools = install_graph_cli(&dir).unwrap();
        assert!(is_executable(&tools.join("korupsi-graph")));
        let exts = install_extensions(&dir, false, true, false).unwrap();
        assert!(exts.iter().any(|e| e.ends_with("code-graph.ts")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extensions_load_in_order() {
        let install = Install { program: "pi".into(), prefix: vec![], path_env: None };
        let settings = Settings::default();
        let exts = [PathBuf::from("/a/rtk.ts"), PathBuf::from("/a/korupsi-approval.ts")];
        let mut o = options(&install, &settings);
        o.extensions = &exts;
        let a = args(&o);
        let loaded: Vec<&String> = a.windows(2).filter(|w| w[0] == "-e").map(|w| &w[1]).collect();
        assert_eq!(loaded, ["/a/rtk.ts", "/a/korupsi-approval.ts"]);
    }
}
