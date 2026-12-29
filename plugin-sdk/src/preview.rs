//! Dev servers a project declares for previewing, as Claude
//! Desktop's `launch.json` "preview" configurations:
//!
//! ```jsonc
//! // .korupsi/launch.json
//! {
//!   "autoVerify": true,
//!   "configurations": [
//!     { "type": "preview", "name": "web", "runtimeExecutable": "npm",
//!       "runtimeArgs": ["run", "dev", "--", "--port", "3000"],
//!       "port": 3000, "autoPort": true, "cwd": "${workspaceFolder}/web",
//!       "env": { "NODE_ENV": "development" }, "url": "http://localhost:${port}/" }
//!   ]
//! }
//! ```
//!
//! `autoPort` picks a free port when the given one is taken: `PORT` is set
//! and `--port N`, `--port=N` and `-p N` in `runtimeArgs` are rewritten.
//!
//! Servers run detached, their output in a log file, and are listed in a
//! state file under `~/.korupsi/previews/<folder>/`, so the editor's
//! Dev servers menu and an agent's `preview_*` tools (other processes) see
//! and stop the same servers.

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// One `"type": "preview"` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PreviewConfig {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub port: Option<u16>,
    pub auto_port: bool,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
}

/// What a project's launch.json declares for previews.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Previews {
    /// Check the page after edits (screenshot + console errors)
    pub auto_verify: bool,
    pub configs: Vec<PreviewConfig>,
}

/// The launch.json the previews come from: `.korupsi/` first, then
/// `.claude/` (Claude Desktop's), then `.vscode/`.
pub fn launch_file(root: &Path) -> Option<PathBuf> {
    [".korupsi/launch.json", ".claude/launch.json", ".vscode/launch.json"].into_iter().map(|f| root.join(f)).find(|f| f.is_file())
}

/// Why a preview couldn't be read, started or found.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("Can't read {}: {source}", path.display())]
    Read { path: PathBuf, source: std::io::Error },
    /// launch.json isn't valid (`path`: the file, when it was read from one).
    #[error("{}{reason}", path.as_ref().map(|p| format!("{}: ", p.display())).unwrap_or_default())]
    Invalid { path: Option<PathBuf>, reason: String },
    #[error("No preview configurations: add one with \"type\": \"preview\" to .korupsi/launch.json")]
    NoConfigurations,
    #[error("No preview configuration named `{name}` (there are: {})", known.join(", "))]
    UnknownConfiguration { name: String, known: Vec<String> },
    #[error("No home folder for the servers' state and logs")]
    NoHome,
    #[error("Can't write {}: {source}", path.display())]
    Write { path: PathBuf, source: std::io::Error },
    #[error("Can't start `{program}` in {}: {source}", cwd.display())]
    Spawn { program: String, cwd: PathBuf, source: std::io::Error },
    /// The server quit before its port answered; `log`: its last lines.
    #[error("`{name}` exited at once:\n{log}")]
    ExitedAtOnce { name: String, log: String },
    #[error("`{0}` hasn't run here")]
    NeverRan(String),
}

/// Callers that show errors as text can still use `?`.
impl From<PreviewError> for String {
    fn from(e: PreviewError) -> Self {
        e.to_string()
    }
}

/// The project's preview configurations (none without a launch.json).
pub fn load(root: &Path) -> Result<Previews, PreviewError> {
    let Some(file) = launch_file(root) else { return Ok(Previews::default()) };
    let text = std::fs::read_to_string(&file).map_err(|source| PreviewError::Read { path: file.clone(), source })?;
    parse(&text).map_err(|e| match e {
        PreviewError::Invalid { reason, .. } => PreviewError::Invalid { path: Some(file), reason },
        other => other,
    })
}

/// The preview configurations in launch.json `text` (comments and
/// trailing commas allowed, as VS Code's).
///
/// ```
/// use korupsi_plugin_sdk::preview::{parse, PreviewError};
///
/// let previews = parse(r#"{
///     // Only "preview" entries count.
///     "configurations": [
///         { "type": "preview", "name": "web", "runtimeArgs": ["run", "dev"], "port": 5173 },
///         { "type": "node", "name": "server" },
///     ],
/// }"#)?;
/// assert_eq!(previews.configs.len(), 1);
/// assert_eq!((previews.configs[0].program.as_str(), previews.configs[0].port), ("npm", Some(5173)));
/// # Ok::<(), PreviewError>(())
/// ```
pub fn parse(text: &str) -> Result<Previews, PreviewError> {
    let value: Value = serde_json::from_str(&strip_jsonc(text)).map_err(|e| PreviewError::Invalid { path: None, reason: format!("not valid JSON ({e})") })?;
    let configs = value["configurations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "preview")
        .filter_map(|c| {
            let name = c["name"].as_str()?.to_owned();
            let program = c["runtimeExecutable"].as_str().unwrap_or("npm").to_owned();
            let strings = |v: &Value| v.as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_owned)).collect::<Vec<_>>();
            Some(PreviewConfig {
                name,
                program,
                args: strings(&c["runtimeArgs"]),
                port: c["port"].as_u64().and_then(|p| u16::try_from(p).ok()),
                auto_port: c["autoPort"].as_bool().unwrap_or(false),
                cwd: c["cwd"].as_str().map(str::to_owned),
                env: c["env"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect(),
                url: c["url"].as_str().map(str::to_owned),
            })
        })
        .collect();
    Ok(Previews { auto_verify: value["autoVerify"].as_bool().unwrap_or(false), configs })
}

/// `text` without `//` and `/* */` comments and trailing commas (outside
/// strings).
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut in_str, mut escaped) = (false, false);
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    // Trailing commas: `,` followed (past whitespace) by `]` or `}`.
    let bytes: Vec<char> = out.chars().collect();
    let mut kept = String::with_capacity(out.len());
    let mut in_str = false;
    let mut escaped = false;
    for (i, &c) in bytes.iter().enumerate() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => in_str = false,
                _ => {}
            }
        } else if c == '"' {
            in_str = true;
        } else if c == ',' && bytes[i + 1..].iter().find(|n| !n.is_whitespace()).is_some_and(|n| *n == ']' || *n == '}') {
            continue;
        }
        kept.push(c);
    }
    kept
}

/// Whether nothing on this machine listens on `port`.
pub fn port_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok() && TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(80)).is_err()
}

/// `want` when it's free (or not `auto`), else a free port the OS picks.
pub fn choose_port(want: Option<u16>, auto: bool) -> Option<u16> {
    match want {
        Some(p) if !auto || port_free(p) => Some(p),
        _ if auto || want.is_none() => TcpListener::bind(("127.0.0.1", 0)).ok().and_then(|l| l.local_addr().ok()).map(|a| a.port()).or(want),
        _ => want,
    }
}

/// `args` with the port after `--port` / `-p` (or in `--port=N`) set to `port`.
pub fn with_port(args: &[String], port: u16) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut next_is_port = false;
    for a in args {
        if next_is_port && a.parse::<u16>().is_ok() {
            out.push(port.to_string());
        } else if a.starts_with("--port=") {
            out.push(format!("--port={port}"));
        } else {
            out.push(a.clone());
        }
        next_is_port = a == "--port" || a == "-p";
    }
    out
}

/// `${workspaceFolder}` and `${port}` in `text`.
fn substitute(text: &str, root: &Path, port: Option<u16>) -> String {
    let t = text.replace("${workspaceFolder}", &root.to_string_lossy());
    match port {
        Some(p) => t.replace("${port}", &p.to_string()),
        None => t,
    }
}

/// How a configuration runs: program, arguments, folder, environment, the
/// port it gets and the page to open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub port: Option<u16>,
    pub url: Option<String>,
}

/// `config` in `root`, on `port` (from `choose_port`).
pub fn plan(config: &PreviewConfig, root: &Path, port: Option<u16>) -> Plan {
    let mut env: BTreeMap<String, String> = config.env.iter().map(|(k, v)| (k.clone(), substitute(v, root, port))).collect();
    let mut args: Vec<String> = config.args.iter().map(|a| substitute(a, root, port)).collect();
    if let Some(p) = port {
        env.insert("PORT".into(), p.to_string());
        args = with_port(&args, p);
    }
    let cwd = config.cwd.as_deref().map(|c| PathBuf::from(substitute(c, root, port))).map(|c| if c.is_absolute() { c } else { root.join(c) }).unwrap_or_else(|| root.to_path_buf());
    let url = config.url.as_deref().map(|u| substitute(u, root, port)).or_else(|| port.map(|p| format!("http://localhost:{p}/")));
    Plan { program: config.program.clone(), args, cwd, env, port, url }
}

/// A server started from a configuration (the state file's entries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub name: String,
    pub pid: u32,
    pub port: Option<u16>,
    pub url: Option<String>,
    pub log: PathBuf,
    pub started: u64,
}

/// `~/.korupsi/previews/<folder as a name>/`: the servers of `root`.
pub fn state_dir(root: &Path) -> Option<PathBuf> {
    let slug: String = root.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    crate::home_dir().map(|h| h.join(".korupsi/previews").join(slug))
}

fn state_file(root: &Path) -> Option<PathBuf> {
    state_dir(root).map(|d| d.join("servers.json"))
}

fn read_state(root: &Path) -> Vec<Running> {
    let Some(text) = state_file(root).and_then(|f| std::fs::read_to_string(f).ok()) else { return Vec::new() };
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some(Running {
                name: r["name"].as_str()?.to_owned(),
                pid: u32::try_from(r["pid"].as_u64()?).ok()?,
                port: r["port"].as_u64().and_then(|p| u16::try_from(p).ok()),
                url: r["url"].as_str().map(str::to_owned),
                log: PathBuf::from(r["log"].as_str()?),
                started: r["started"].as_u64().unwrap_or(0),
            })
        })
        .collect()
}

fn write_state(root: &Path, servers: &[Running]) -> Result<(), PreviewError> {
    let file = state_file(root).ok_or(PreviewError::NoHome)?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|source| PreviewError::Write { path: dir.to_path_buf(), source })?;
    }
    let list: Vec<Value> = servers
        .iter()
        .map(|r| json!({ "name": r.name, "pid": r.pid, "port": r.port, "url": r.url, "log": r.log.to_string_lossy(), "started": r.started }))
        .collect();
    std::fs::write(&file, serde_json::to_string_pretty(&list).unwrap_or_default()).map_err(|source| PreviewError::Write { path: file, source })
}

/// Whether process `pid` still runs.
fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // Signal 0: only asks whether it exists (and is ours).
        // SAFETY: signal 0 only checks the pid.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
    }
}

/// The servers of `root` still running (the state file loses the others).
pub fn running(root: &Path) -> Vec<Running> {
    let all = read_state(root);
    let live: Vec<Running> = all.iter().filter(|r| alive(r.pid)).cloned().collect();
    if live.len() != all.len() {
        let _ = write_state(root, &live);
    }
    live
}

/// Starts configuration `name` of `root` (stopping a copy already running),
/// its output to a log file; waits up to `wait` for its port to answer.
pub fn start(root: &Path, name: &str, wait: Duration) -> Result<Running, PreviewError> {
    let previews = load(root)?;
    let config = previews.configs.iter().find(|c| c.name == name).ok_or_else(|| {
        if previews.configs.is_empty() {
            PreviewError::NoConfigurations
        } else {
            PreviewError::UnknownConfiguration { name: name.to_owned(), known: previews.configs.iter().map(|c| c.name.clone()).collect() }
        }
    })?;
    let _ = stop(root, name);
    let port = choose_port(config.port, config.auto_port);
    let plan = plan(config, root, port);
    let dir = state_dir(root).ok_or(PreviewError::NoHome)?;
    std::fs::create_dir_all(&dir).map_err(|source| PreviewError::Write { path: dir.clone(), source })?;
    let log = dir.join(format!("{}.log", name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>()));
    let out = std::fs::File::create(&log).map_err(|source| PreviewError::Write { path: log.clone(), source })?;
    let err = out.try_clone().map_err(|source| PreviewError::Write { path: log.clone(), source })?;
    let mut cmd = std::process::Command::new(&plan.program);
    cmd.args(&plan.args).current_dir(&plan.cwd).envs(&plan.env).stdin(std::process::Stdio::null()).stdout(out).stderr(err);
    // Its own process group: stopping it stops what it started (a bundler's
    // workers) too.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    crate::sys::no_console_window(&mut cmd);
    let child = cmd.spawn().map_err(|source| PreviewError::Spawn { program: plan.program.clone(), cwd: plan.cwd.clone(), source })?;
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let running = Running { name: name.to_owned(), pid: child.id(), port: plan.port, url: plan.url, log, started };
    let mut all: Vec<Running> = running_except(root, name);
    all.push(running.clone());
    write_state(root, &all)?;
    if let Some(p) = running.port {
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], p)), Duration::from_millis(200)).is_ok() {
                break;
            }
            if !alive(running.pid) {
                return Err(PreviewError::ExitedAtOnce { name: name.to_owned(), log: tail(&running.log, 20) });
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(running)
}

fn running_except(root: &Path, name: &str) -> Vec<Running> {
    running(root).into_iter().filter(|r| r.name != name).collect()
}

/// Stops server `name` of `root` (and what it started). Ok(false) when it
/// wasn't running.
pub fn stop(root: &Path, name: &str) -> Result<bool, PreviewError> {
    let all = running(root);
    let Some(server) = all.iter().find(|r| r.name == name) else { return Ok(false) };
    kill_tree(server.pid);
    write_state(root, &all.iter().filter(|r| r.name != name).cloned().collect::<Vec<_>>())?;
    Ok(true)
}

/// Stops every server of `root`; how many.
pub fn stop_all(root: &Path) -> usize {
    let all = running(root);
    for s in &all {
        kill_tree(s.pid);
    }
    let _ = write_state(root, &[]);
    all.len()
}

fn kill_tree(pid: u32) {
    #[cfg(unix)]
    // SAFETY: `kill` takes no pointers; a stale pid just fails.
    unsafe {
        // The group it leads (process_group(0)), then itself.
        libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(not(unix))]
    {
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &pid.to_string()]);
        crate::sys::no_console_window(&mut cmd);
        let _ = cmd.output();
    }
}

/// The last `lines` lines of a log.
pub fn tail(log: &Path, lines: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// Server `name`'s recent output.
pub fn logs(root: &Path, name: &str, lines: usize) -> Result<String, PreviewError> {
    let log = state_dir(root).map(|d| d.join(format!("{}.log", name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>())));
    match log.filter(|l| l.is_file()) {
        Some(l) => Ok(tail(&l, lines)),
        None => Err(PreviewError::NeverRan(name.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAUNCH: &str = r#"{
        // Claude Desktop's shape, with comments
        "autoVerify": true,
        "configurations": [
            { "type": "node", "name": "debug me", "program": "x.js" },
            { "type": "preview", "name": "web", "runtimeExecutable": "npm",
              "runtimeArgs": ["run", "dev", "--", "--port", "3000"], /* the default */
              "port": 3000, "autoPort": true, "cwd": "${workspaceFolder}/web",
              "env": { "API": "http://localhost:${port}/api" }, },
        ],
    }"#;

    #[test]
    fn launch_json_previews_are_read_comments_and_all() {
        let p = parse(LAUNCH).unwrap();
        assert!(p.auto_verify);
        assert_eq!(p.configs.len(), 1, "only the preview configurations");
        let web = &p.configs[0];
        assert_eq!((web.name.as_str(), web.program.as_str(), web.port, web.auto_port), ("web", "npm", Some(3000), true));
        assert_eq!(web.args, ["run", "dev", "--", "--port", "3000"]);
        assert_eq!(parse(r#"{ "url": "http://a//b", "configurations": [] }"#).unwrap(), Previews::default());
    }

    #[test]
    fn a_plan_moves_the_server_to_its_port() {
        let web = parse(LAUNCH).unwrap().configs.remove(0);
        let plan = plan(&web, Path::new("/repo"), Some(4123));
        assert_eq!(plan.args, ["run", "dev", "--", "--port", "4123"]);
        assert_eq!(plan.env["PORT"], "4123");
        assert_eq!(plan.env["API"], "http://localhost:4123/api");
        assert_eq!(plan.cwd, PathBuf::from("/repo/web"));
        assert_eq!(plan.url.as_deref(), Some("http://localhost:4123/"));
        assert_eq!(with_port(&["-p".into(), "80".into(), "--port=81".into()], 9), ["-p", "9", "--port=9"]);
    }

    #[test]
    fn auto_port_steps_aside_from_a_taken_port() {
        let taken = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = taken.local_addr().unwrap().port();
        let picked = choose_port(Some(port), true).unwrap();
        assert_ne!(picked, port);
        assert_eq!(choose_port(Some(port), false), Some(port), "without autoPort the port is the port");
    }

    #[cfg(unix)]
    #[test]
    fn a_server_starts_lists_logs_and_stops() {
        let root = std::env::temp_dir().join(format!("kpreview-{}", std::process::id()));
        std::fs::create_dir_all(root.join(".korupsi")).unwrap();
        std::fs::write(
            root.join(".korupsi/launch.json"),
            r#"{ "configurations": [ { "type": "preview", "name": "sleepy", "runtimeExecutable": "sh", "runtimeArgs": ["-c", "echo up on $PORT; sleep 30"], "port": 1, "autoPort": true } ] }"#,
        )
        .unwrap();
        let server = start(&root, "sleepy", Duration::from_millis(300)).unwrap();
        assert!(server.port.is_some_and(|p| p != 1), "port 1 is taken or privileged: another one");
        assert_eq!(running(&root).len(), 1);
        std::thread::sleep(Duration::from_millis(200));
        assert!(logs(&root, "sleepy", 5).unwrap().contains("up on"));
        assert!(stop(&root, "sleepy").unwrap());
        std::thread::sleep(Duration::from_millis(200));
        assert!(running(&root).is_empty());
        let unknown = start(&root, "nope", Duration::ZERO).unwrap_err();
        assert!(matches!(&unknown, PreviewError::UnknownConfiguration { known, .. } if known == &["sleepy"]), "{unknown}");
        let _ = std::fs::remove_dir_all(state_dir(&root).unwrap());
        let _ = std::fs::remove_dir_all(&root);
    }
}
