//! CLI entry point for `makelar-daemon`.
//!
//! Subcommands:
//! - `makelar-daemon start [--data-dir <dir>] [--with-phone] [--web <addr>]`
//! - `makelar-daemon serve --acp`
//! - `makelar-daemon serve --web [--bind 127.0.0.1:3080]`
//! - `makelar-daemon run --prompt <text> [--cwd <dir>] [--engine <id>] [--model <m>] [--json]`
//! - `makelar-daemon rpc`
//! - `makelar-daemon service <install|uninstall|status>`
//! - `makelar-daemon status`
//! - `makelar-daemon thread <start|send|list|read|wait|stop> …`
//! - `makelar-daemon serve --mcp [--access read|drive|approve]`
//! - `makelar-daemon workflows` (`start` runs them while the app is closed)

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use makelar_daemon::acp_server::serve_acp_io;
use makelar_daemon::client::DaemonClient;
use makelar_daemon::daemon::{DaemonHub, LiveExecutor};
use makelar_daemon::protocol::{default_daemon_dir, CreateSessionParams};
use makelar_daemon::rpc::{run_once, serve_rpc_io};
use makelar_daemon::service::{install_service, is_service_installed, uninstall_service};
use makelar_daemon::web::{WebServer, DEFAULT_WEB_BIND};

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `thread …`: conversations of the running daemon from a
/// script. `--wait` exits 0 when the turn is done, 1 when it failed, 2 when
/// it waits for an approval. The prompt is `--prompt`, or stdin with
/// `--prompt -` or none given.
fn thread_cli(rest: &[String], data_dir: &std::path::Path) -> Result<(), String> {
    use makelar_daemon::threads::{self, Outcome, Rpc};
    use std::io::Read;
    let client = DaemonClient::from_dir(data_dir).map_err(|e| format!("{e} (start it with `makelar-daemon start`)"))?;
    let json_out = has_flag(rest, "--json");
    let prompt = || -> Result<String, String> {
        match flag_value(rest, "--prompt").as_deref() {
            Some("-") | None => {
                let mut text = String::new();
                io::stdin().read_to_string(&mut text).map_err(|e| e.to_string())?;
                Some(text.trim().to_owned()).filter(|t| !t.is_empty()).ok_or_else(|| "give --prompt <text> or pipe it in".into())
            }
            Some(p) => Ok(p.to_owned()),
        }
    };
    let id_arg = || rest.get(1).filter(|a| !a.starts_with("--")).cloned().ok_or("which thread? give its id");
    let secs = flag_value(rest, "--timeout").and_then(|t| t.parse().ok()).unwrap_or(3_600);
    let finish = |id: &str, out: Outcome| -> Result<(), String> {
        if json_out {
            println!("{}", out.to_json(id));
        } else {
            match &out {
                Outcome::Done(text) => println!("{text}"),
                Outcome::Failed(e) => eprintln!("failed: {e}"),
                Outcome::NeedsInput(w) => eprintln!("{id} waits for approval: {}", w.iter().map(|(a, t)| format!("{a} ({t})")).collect::<Vec<_>>().join(", ")),
                Outcome::Running => eprintln!("{id} is still running"),
            }
        }
        let code = out.exit_code();
        if code != 0 {
            std::process::exit(code);
        }
        Ok(())
    };
    match rest.first().map(String::as_str).unwrap_or("list") {
        "start" => {
            let mut cwd = flag_value(rest, "--cwd").unwrap_or_else(|| std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|_| ".".into()));
            if let Some(name) = flag_value(rest, "--worktree") {
                cwd = threads::worktree(std::path::Path::new(&cwd), &name)?.to_string_lossy().into_owned();
            }
            let id = threads::launch(&client, &cwd, &flag_value(rest, "--engine").unwrap_or_else(|| "api".into()), &flag_value(rest, "--model").unwrap_or_default(), &prompt()?)?;
            if has_flag(rest, "--wait") {
                finish(&id, threads::wait(&client, &id, 0, std::time::Duration::from_secs(secs))?)
            } else {
                println!("{}", if json_out { serde_json::json!({ "id": id }).to_string() } else { id });
                Ok(())
            }
        }
        "send" => {
            let id = id_arg()?;
            let from = threads::last_seq(&client, &id)?;
            client.call("session/send", serde_json::json!({ "sessionId": id, "prompt": prompt()? }))?;
            if has_flag(rest, "--wait") {
                finish(&id, threads::wait(&client, &id, from, std::time::Duration::from_secs(secs))?)
            } else {
                Ok(())
            }
        }
        "wait" => {
            let id = id_arg()?;
            finish(&id, threads::wait(&client, &id, 0, std::time::Duration::from_secs(secs))?)
        }
        "read" => {
            print!("{}", threads::transcript(&client, &id_arg()?)?);
            Ok(())
        }
        "stop" => Rpc::call(&client, "session/stop", serde_json::json!({ "sessionId": id_arg()? })).map(|_| ()),
        "list" => {
            let list = Rpc::call(&client, "session/list", serde_json::json!({}))?;
            if json_out {
                println!("{}", list["sessions"]);
            } else {
                for s in list["sessions"].as_array().into_iter().flatten() {
                    println!("{}\t{}\t{}\t{}", s["id"].as_str().unwrap_or_default(), s["status"].as_str().unwrap_or_default(), s["workspace"].as_str().unwrap_or_default(), s["title"].as_str().unwrap_or_default());
                }
            }
            Ok(())
        }
        "configure" => {
            let id = rest.get(1).ok_or("thread configure <id> [--engine <e>] [--model <m>]")?;
            let engine = flag_value(rest, "--engine");
            let model = flag_value(rest, "--model");
            let mut patch = serde_json::json!({ "sessionId": id });
            if let Some(e) = engine {
                patch["engine"] = serde_json::Value::String(e);
            }
            if let Some(m) = model {
                patch["model"] = serde_json::Value::String(m);
            }
            let s = client.call("session/configure", patch)?;
            println!(
                "Thread {id} now runs on {} {}.",
                s["engine"].as_str().unwrap_or("?"),
                s["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("(default model)")
            );
            Ok(())
        }
        other => Err(format!("thread {other}? Use start, send, wait, read, stop, list, or configure.")),
    }
}

/// `makelar-daemon project [list|add <path>|remove <name-or-path>]`:
/// the projects in Vibe's sidebar.
fn project_cli(args: &[String]) -> Result<(), String> {
    use makelar_daemon::projects;
    let dir = projects::data_dir().ok_or("Makelar Code's data folder wasn't found.")?;
    match args.first().map(String::as_str).unwrap_or("list") {
        "list" => {
            let list = projects::list(&dir);
            if list.is_empty() {
                println!("No projects.");
            }
            for p in list {
                println!("{p}");
            }
            Ok(())
        }
        "add" => {
            let name = projects::add(&dir, args.get(1).ok_or("project add <path>")?)?;
            println!("Added the project {name}. The app's sidebar shows it on its next refresh.");
            Ok(())
        }
        "remove" => {
            let name = projects::remove(&dir, args.get(1).ok_or("project remove <name-or-path>")?)?;
            println!("Took {name} out of the sidebar; its conversations stay on disk.");
            Ok(())
        }
        other => Err(format!("project {other}? Use list, add <path>, or remove <name-or-path>.")),
    }
}

/// `makelar-daemon update`: whether a newer Korupsi release
/// is out. The daemon ships inside the app, so the app installs it
/// (*App: Check for Updates…*).
fn update_cli() -> Result<(), String> {
    const URL: &str = "https://api.github.com/repos/reistudiodev/korupsi/releases/latest";
    let current = makelar_daemon::protocol::DAEMON_VERSION;
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "15", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: makelar-daemon", URL])
        .output()
        .map_err(|e| format!("Couldn't run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("404") {
            println!("makelar-daemon {current}: no Korupsi release is published yet (or the repository is private), so there's nothing newer.");
            return Ok(());
        }
        return Err(format!("Couldn't reach GitHub Releases: {}", err.trim()));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    let latest = v["tag_name"].as_str().unwrap_or_default().trim_start_matches('v');
    if newer(current, latest) {
        println!("Korupsi {latest} is out (this is {current}). Install it from the app: App: Check for Updates…");
        if let Some(url) = v["html_url"].as_str() {
            println!("{url}");
        }
    } else {
        println!("makelar-daemon {current} is up to date.");
    }
    Ok(())
}

/// `candidate` is a later x.y.z than `current`.
fn newer(current: &str, candidate: &str) -> bool {
    let parse = |s: &str| -> Option<(u64, u64, u64)> {
        let mut it = s.split(['.', '-', '+']).map(|p| p.parse::<u64>().ok());
        Some((it.next()??, it.next()??, it.next()??))
    };
    matches!((parse(current), parse(candidate)), (Some(a), Some(b)) if b > a)
}

/// `makelar-daemon workflow [list|start <name>|resume <id>|cancel <id>|signal <id> <msg>]`.
fn workflow_cli(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    match sub {
        "list" => {
            print!("{}", makelar_daemon::workflows::list_text());
            Ok(())
        }
        "start" => {
            let name = args.get(1).ok_or("workflow start <name> [input] [--cwd <folder>]")?;
            let input = args.get(2).filter(|a| !a.starts_with("--")).cloned().unwrap_or_default();
            let cwd = flag_value(args, "--cwd").unwrap_or_else(|| std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default());
            let id = makelar_daemon::workflows::start(name, &input, &cwd)?;
            println!("Queued run {id}. The app runs it while it's open; else `makelar-daemon start` does.");
            Ok(())
        }
        "resume" | "cancel" | "signal" => {
            let id = args.get(1).ok_or_else(|| format!("workflow {sub} <run-id>"))?;
            let payload = args[2..].join(" ");
            println!("{}", makelar_daemon::workflows::act(sub, id, &payload)?);
            Ok(())
        }
        other => Err(format!("workflow {other}? Use list, start, resume, cancel, or signal.")),
    }
}

fn main() {
    if let Err(e) = run_cli() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run_cli() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        return Err("Usage: makelar-daemon <start|serve|run|rpc|service|status|desktop>".into());
    };
    let rest = &args[1..];
    let data_dir = flag_value(rest, "--data-dir")
        .map(PathBuf::from)
        .unwrap_or_else(default_daemon_dir);

    match cmd {
        // Hand this terminal's conversation to the Korupsi app (`/desktop`).
        "desktop" => makelar_daemon::desktop::run(
            flag_value(rest, "--cwd"),
            flag_value(rest, "--session"),
            has_flag(rest, "--new"),
            flag_value(rest, "--prompt"),
            has_flag(rest, "--print"),
        ),
        "start" => {
            let hub = DaemonHub::new(data_dir.clone(), Arc::new(LiveExecutor::new()))?;
            let schedules_file = data_dir.join("schedules.json");
            hub.spawn_schedule_watcher(schedules_file);
            // Makelar Code's workflow runs, while the app is closed.
            makelar_daemon::workflows::spawn_runner();
            if has_flag(rest, "--with-phone") {
                let info = hub.start_phone_bridge(None);
                eprintln!("makelar-daemon phone bridge: {info}");
            }
            let _web = flag_value(rest, "--web").and_then(|bind| match WebServer::start(&bind, hub.clone()) {
                Ok(srv) => {
                    eprintln!("makelar-daemon web UI: http://{}/?token={}", srv.addr, hub.token);
                    Some(srv)
                }
                Err(e) => {
                    eprintln!("makelar-daemon web UI failed: {e}");
                    None
                }
            });
            // Every conversation's events, posted to a URL.
            if let Some(url) = flag_value(rest, "--events-webhook") {
                makelar_daemon::threads::spawn_webhook(Arc::new(hub.clone()), url.clone(), std::time::Duration::from_secs(2));
                eprintln!("makelar-daemon posts events to {url}");
            }
            // OpenTelemetry OTLP/HTTP collector endpoint.
            if let Some(ep) = flag_value(rest, "--otel-endpoint") {
                let _ = agent_runtime::otel::save_config(&agent_runtime::otel::OtelConfig {
                    endpoint: ep.clone(),
                    headers: std::env::var("OTEL_EXPORTER_OTLP_HEADERS").unwrap_or_default(),
                    service_name: "korupsi-daemon".into(),
                });
                eprintln!("makelar-daemon exporting OpenTelemetry spans to {ep}");
            }
            let sock = hub.default_socket();
            eprintln!("makelar-daemon listening on {}", sock.display());
            #[cfg(unix)]
            {
                hub.serve_unix_socket(&sock)
            }
            #[cfg(not(unix))]
            {
                Err("Unix socket daemon mode requires macOS/Linux".into())
            }
        }
        "thread" => thread_cli(rest, &data_dir),
        // A server over SSH with the daemon on it.
        "ssh" => match rest.first().map(String::as_str) {
            Some("list") | None => {
                for e in makelar_daemon::ssh::list(&data_dir) {
                    println!("{}  {}", e.host, e.mcp_url());
                }
                Ok(())
            }
            Some("stop") => {
                let host = rest.get(1).ok_or("Usage: makelar-daemon ssh stop <user@host>")?;
                makelar_daemon::ssh::stop(&data_dir, host).map(|e| println!("Closed the tunnel to {}.", e.host))
            }
            Some(host) => {
                let env = makelar_daemon::ssh::bootstrap(&data_dir, host, &|step| eprintln!("{step}"))?;
                println!("{}", env.mcp_url());
                Ok(())
            }
        },
        // How an MCP client reaches this daemon.
        "mcp" => match rest.first().map(String::as_str) {
            Some("url") => {
                let token = makelar_daemon::protocol::load_or_create_token(&data_dir)?;
                let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "makelar-daemon".into());
                let url = makelar_daemon::web::mcp_url(&data_dir, &token);
                if has_flag(rest, "--json") {
                    let v = match &url {
                        Some(url) => serde_json::json!({ "type": "http", "url": url }),
                        None => serde_json::json!({ "type": "stdio", "command": exe, "args": ["serve", "--mcp"] }),
                    };
                    println!("{v}");
                } else {
                    match url {
                        Some(url) => println!("{url}"),
                        None => println!("No web server running (start it with `makelar-daemon start --web 127.0.0.1:7878`). Over stdio: {exe} serve --mcp"),
                    }
                }
                Ok(())
            }
            _ => Err("Usage: makelar-daemon mcp url [--json]".into()),
        },
        "project" | "projects" => project_cli(rest),
        "workflow" | "workflows" => workflow_cli(rest),
        "update" => update_cli(),
        "serve" => {
            if has_flag(rest, "--mcp") {
                let access = flag_value(rest, "--access").map(|a| makelar_daemon::threads::Access::parse(&a).ok_or(format!("--access is read, drive or approve, not {a}"))).transpose()?.unwrap_or(makelar_daemon::threads::Access::Drive);
                let stdin = io::stdin();
                let stdout = io::stdout();
                // The running daemon's conversations; else ones of its own.
                match DaemonClient::from_dir(&data_dir).ok().filter(|c| c.ping().is_ok()) {
                    Some(client) => makelar_daemon::threads::serve_mcp(stdin.lock(), stdout.lock(), &client, access),
                    None => {
                        let hub = DaemonHub::new(data_dir, Arc::new(LiveExecutor::new()))?;
                        makelar_daemon::threads::serve_mcp(stdin.lock(), stdout.lock(), &hub, access)
                    }
                }
            } else if has_flag(rest, "--acp") {
                let stdin = io::stdin();
                let stdout = io::stdout();
                serve_acp_io(stdin.lock(), stdout.lock(), Arc::new(LiveExecutor::new()))
            } else if has_flag(rest, "--web") {
                let bind = flag_value(rest, "--bind").unwrap_or_else(|| DEFAULT_WEB_BIND.into());
                let hub = DaemonHub::new(data_dir, Arc::new(LiveExecutor::new()))?;
                if has_flag(rest, "--with-phone") {
                    let _ = hub.start_phone_bridge(None);
                }
                let srv = WebServer::start(&bind, hub.clone())?;
                println!("Makelar Web UI listening on http://{}/?token={}", srv.addr, hub.token);
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            } else {
                Err("specify `--acp` or `--web`".into())
            }
        }
        "run" => {
            let prompt = flag_value(rest, "--prompt").ok_or("missing --prompt <text>")?;
            let params = CreateSessionParams {
                workspace: flag_value(rest, "--cwd").unwrap_or_else(|| ".".into()),
                engine: flag_value(rest, "--engine").unwrap_or_else(|| "api".into()),
                model: flag_value(rest, "--model").unwrap_or_default(),
                base_url: flag_value(rest, "--base-url"),
                api_key: flag_value(rest, "--api-key"),
                prompt: None,
                title: None,
                client_request_id: None,
            };
            let json_mode = has_flag(rest, "--json");
            let stdout = io::stdout();
            run_once(&params, &prompt, json_mode, stdout.lock(), Arc::new(LiveExecutor::new())).map(|_| ())
        }
        "rpc" => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            serve_rpc_io(stdin.lock(), stdout.lock(), Arc::new(LiveExecutor::new()))
        }
        "service" => {
            let sub = rest.first().map(String::as_str).unwrap_or("status");
            let home = home_dir();
            match sub {
                "install" => {
                    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("makelar-daemon"));
                    let spec = install_service(&home, &exe, &data_dir, true)?;
                    println!("Installed {} service at {}", spec.platform, spec.unit_path.display());
                    Ok(())
                }
                "uninstall" => {
                    let p = uninstall_service(&home, true)?;
                    println!("Removed background service unit {}", p.display());
                    Ok(())
                }
                _ => {
                    println!("installed={}", is_service_installed(&home));
                    Ok(())
                }
            }
        }
        "status" => {
            let client = DaemonClient::from_dir(&data_dir)?;
            let st = client.ping()?;
            println!("{}", serde_json::to_string_pretty(&st).unwrap_or_default());
            Ok(())
        }
        other => Err(format!("unknown subcommand `{other}`")),
    }
}
