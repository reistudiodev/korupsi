//! Runs Pi on the benchmark tasks in ai-agent/bench/tasks with the same
//! client the panel uses, checks each result, and writes what it cost.
//!
//!   korupsi-bench [--tasks DIR] [--out DIR] [--label NAME] [--runs N]
//!                 [--model ID] [--thinking LEVEL] [--only TASK_ID]... [--rtk]
//!                 [--graph [--graph-first] | --graph-official | --graph-official-full]
//!                 [--warmup PROMPT]
//!
//! `--graph-official-full` follows code-review-graph's README exactly: its
//! `install`, all of its MCP tools, no build beforehand, and a first message
//! "Build the code review graph for this project" in the same session
//! before the task (`--warmup` overrides that message). Both turns count.
//!   korupsi-bench --verify [--only TASK_ID]...
//!
//! `--verify` makes no model calls: it checks that every task's `check`
//! fails on the untouched task and passes with the reference fix: the
//! task's `solution/` folder copied over it, or its `patch` reversed.
//! A task is a folder with `task.json`:
//!   { "id", "language", "kind", "prompt", "check",
//!     "fixture": "fixture"
//!       | "repo": "<path, relative to this repo, or url>", "commit": "<sha>",
//!         "source": "<url to clone repo from when missing>", "patch": "bug.patch",
//!     "setup": "<cmd>", "timeoutSecs": 600 }
//! A repo task clones `repo` at `commit`, applies `patch` (the bug), and
//! commits that as the base. Each run gets a fresh copy, and `setup` runs
//! before Pi starts (dependencies, a first build) so it isn't timed.
//! Pi works in it unattended (approval "auto"), then `check` decides pass
//! or fail by its exit code. Output: <out>/<date>-<label>/
//!   runs.jsonl   one line per run (pass, tokens, cache, cost, time, tool calls)
//!   summary.md   success rate and cost per successful task
//!   <task>-<n>.diff / .check.log / .log   what Pi changed, what the check
//!   said, and what Pi did (tool calls, final reply)

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use agent_backends::events::{self, Event};
use agent_backends::pi::{self, Session, StartOptions};
use agent_backends::settings::Settings;
use agent_backends::token_meter::{Meter, Totals};
use agent_backends::keychain;
use serde_json::{json, Value};

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

struct Args {
    tasks: PathBuf,
    out: PathBuf,
    label: String,
    runs: usize,
    model: String,
    thinking: String,
    only: Vec<String>,
    verify: bool,
    /// Load RTK's extension (bash output compressed).
    rtk: bool,
    /// Give Pi the `code_graph` tool; the graph is built before Pi starts.
    graph: bool,
    /// Force a code_graph call as the first step of each task (tool_choice).
    graph_first: bool,
    /// code-review-graph's own setup per workspace (`install`: graph
    /// instructions in AGENTS.md; `build`; its MCP server in .pi/mcp.json),
    /// then a plain prompt.
    graph_official: bool,
    /// The official setup with all of its tools and no prior build.
    graph_official_full: bool,
    /// A first message sent in the same session before the task.
    warmup: Option<String>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        tasks: Path::new(REPO).join("ai-agent/bench/tasks"),
        out: Path::new(REPO).join("ai-agent/bench/results"),
        label: "baseline".into(),
        runs: 3,
        model: "deepseek-flash".into(),
        thinking: "off".into(),
        only: Vec::new(),
        verify: false,
        rtk: false,
        graph: false,
        graph_first: false,
        graph_official: false,
        graph_official_full: false,
        warmup: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--tasks" => a.tasks = value()?.into(),
            "--out" => a.out = value()?.into(),
            "--label" => a.label = value()?,
            "--runs" => a.runs = value()?.parse().map_err(|_| "--runs takes a number")?,
            "--model" => a.model = value()?,
            "--thinking" => a.thinking = value()?,
            "--only" => a.only.push(value()?),
            "--verify" => a.verify = true,
            "--rtk" => a.rtk = true,
            "--graph" => a.graph = true,
            "--graph-official" => a.graph_official = true,
            "--graph-official-full" => {
                a.graph_official = true;
                a.graph_official_full = true;
            }
            "--warmup" => a.warmup = Some(value()?),
            "--graph-first" => {
                a.graph = true;
                a.graph_first = true;
            }
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    Ok(a)
}

struct Task {
    id: String,
    dir: PathBuf,
    spec: Value,
}

impl Task {
    fn s(&self, key: &str) -> &str {
        self.spec[key].as_str().unwrap_or_default()
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.spec["timeoutSecs"].as_u64().unwrap_or(600))
    }
}

fn load_tasks(dir: &Path, only: &[String]) -> Result<Vec<Task>, String> {
    let mut tasks = Vec::new();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let file = entry.path().join("task.json");
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let spec: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
        let id = spec["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() || spec["prompt"].as_str().is_none() || spec["check"].as_str().is_none() {
            return Err(format!("{}: needs id, prompt and check", file.display()));
        }
        if only.is_empty() || only.contains(&id) {
            tasks.push(Task { id, dir: entry.path(), spec });
        }
    }
    tasks.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(tasks)
}

/// `sh -c cmd` in `dir`, killed after `timeout`. (exit ok, combined output)
fn shell(cmd: &str, dir: &Path, timeout: Duration) -> (bool, String) {
    let child = Command::new("/bin/sh")
        .args(["-c", &format!("{cmd} 2>&1")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn();
    let Ok(mut child) = child else { return (false, format!("couldn't run: {cmd}")) };
    let mut stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(timeout);
    if out.is_err() {
        pi::kill_tree(child.id());
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false) && out.is_ok();
    (ok, out.unwrap_or_else(|_| format!("timed out after {}s", timeout.as_secs())))
}

/// A fresh workspace for one run, committed as "base" so the diff shows
/// exactly what Pi changed.
fn prepare(task: &Task, work: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work.parent().unwrap_or(work)).map_err(|e| e.to_string())?;
    let quiet = Duration::from_secs(300);
    if !task.s("fixture").is_empty() {
        let src = task.dir.join(task.s("fixture"));
        let (ok, out) = shell(&format!("cp -R '{}' '{}'", src.display(), work.display()), Path::new("/"), quiet);
        if !ok {
            return Err(out);
        }
        let (ok, out) = shell("git init -q && git add -A && git -c user.name=bench -c user.email=bench@korupsi commit -qm base", work, quiet);
        if !ok {
            return Err(out);
        }
    } else if !task.s("repo").is_empty() {
        let repo = repo_path(task)?;
        let (ok, out) = shell(&format!("git clone -q '{repo}' '{}'", work.display()), Path::new("/"), quiet);
        if !ok {
            return Err(out);
        }
        let (ok, out) = shell(&format!("git checkout -q '{}'", task.s("commit")), work, quiet);
        if !ok {
            return Err(out);
        }
        if !task.s("patch").is_empty() {
            let patch = task.dir.join(task.s("patch"));
            let cmd = format!("git apply '{}' && git -c user.name=bench -c user.email=bench@korupsi commit -qam base", patch.display());
            let (ok, out) = shell(&cmd, work, quiet);
            if !ok {
                return Err(format!("patch: {out}"));
            }
        }
    } else {
        return Err("task has neither fixture nor repo".into());
    }
    if !task.s("setup").is_empty() {
        let (ok, out) = shell(task.s("setup"), work, task.timeout());
        if !ok {
            return Err(format!("setup failed:\n{out}"));
        }
    }
    Ok(())
}

/// Where to clone a repo task from: a local path (relative to this repo),
/// cloned first from `source` when it isn't there yet, or a URL.
fn repo_path(task: &Task) -> Result<String, String> {
    let repo = task.s("repo");
    if repo.contains("://") || repo.starts_with("git@") {
        return Ok(repo.to_string());
    }
    let path = Path::new(REPO).join(repo);
    if !path.join(".git").exists() {
        let source = task.s("source");
        if source.is_empty() {
            return Err(format!("{} is missing and the task has no source to clone it from", path.display()));
        }
        eprintln!("cloning {source} …");
        let (ok, out) = shell(&format!("git clone -q '{source}' '{}'", path.display()), Path::new("/"), Duration::from_secs(600));
        if !ok {
            return Err(out);
        }
    }
    Ok(path.to_string_lossy().into_owned())
}

/// code-review-graph set up the way its README says, per repository:
/// `install` (graph instructions into AGENTS.md, which Pi reads), `build`,
/// and its MCP server for Pi in .pi/mcp.json, limited (`serve --tools`) to
/// the five tools AGENTS.md leads with so the other ~25 schemas don't ride
/// along in every call. Pi loads MCP through `builtin:mcp`, which
/// `--no-extensions` turns off. Committed so the run's diff is only what Pi
/// changed.
const OFFICIAL_GRAPH_SETUP: &str = r#"set -e
code-review-graph install --repo . --platform opencode -y --no-hooks --no-skills
code-review-graph build
mkdir -p .pi
cat > .pi/mcp.json <<'JSON'
{
  "mcpServers": {
    "code-review-graph": {
      "command": "code-review-graph",
      "args": ["serve", "--tools", "semantic_search_nodes_tool,query_graph_tool,get_impact_radius_tool,get_review_context_tool,get_minimal_context_tool"],
      "exposure": "direct"
    }
  }
}
JSON
grep -q "code-review-graph MCP tools" AGENTS.md
git add -A && git -c user.name=bench -c user.email=bench@korupsi commit -qm graph-setup"#;

/// As the README has it: `install`, every MCP tool, and no build here (the
/// agent builds the graph when asked, in the warmup message).
const OFFICIAL_GRAPH_SETUP_FULL: &str = r#"set -e
code-review-graph install --repo . --platform opencode -y --no-hooks --no-skills
mkdir -p .pi
cat > .pi/mcp.json <<'JSON'
{ "mcpServers": { "code-review-graph": { "command": "code-review-graph", "args": ["serve"], "exposure": "direct" } } }
JSON
grep -q "code-review-graph MCP tools" AGENTS.md
git add -A && git -c user.name=bench -c user.email=bench@korupsi commit -qm graph-setup"#;

struct Outcome {
    totals: Totals,
    secs: f64,
    error: Option<String>,
    /// Tool calls and the final reply, for reading why a run failed.
    transcript: String,
}

/// One prompt, unattended, until Pi settles or the task times out.
struct Agent<'a> {
    install: &'a pi::Install,
    settings: &'a Settings,
    key: Option<&'a str>,
    extensions: &'a [PathBuf],
    rtk: Option<&'a Path>,
    graph: Option<&'a Path>,
    trust_project: bool,
    warmup: Option<&'a str>,
}

fn run_pi(agent: &Agent<'_>, work: &Path, task: &Task) -> Outcome {
    let (tx, rx) = mpsc::channel::<Option<Event>>();
    let exit_tx = tx.clone();
    let options = StartOptions {
        install: agent.install,
        settings: agent.settings,
        api_key: agent.key,
        workspace: work.to_str(),
        session_dir: None,
        resume: None,
        extensions: agent.extensions,
        rtk: agent.rtk,
        graph: agent.graph,
        trust_project: agent.trust_project,
        mcp_enabled: false,
    };
    let started = Instant::now();
    let mut meter = Meter::new(None);
    meter.start_run();
    let on_exit = move |tail: String| {
        if !tail.trim().is_empty() {
            eprintln!("pi: {tail}");
        }
        let _ = exit_tx.send(None);
    };
    let session = Session::start(options, move |e| drop(tx.send(Some(e))), on_exit);
    let session = match session {
        Ok(s) => s,
        Err(e) => return Outcome { totals: Totals::default(), secs: 0.0, error: Some(format!("couldn't start Pi: {e}")), transcript: String::new() },
    };
    // The warmup (if any), then the task, in one session.
    let mut prompts: Vec<&str> = agent.warmup.into_iter().chain([task.s("prompt")]).collect();
    prompts.reverse();
    if let Some(first) = prompts.pop() {
        let _ = session.send(&events::prompt(&session.next_id(), first));
    }
    let deadline = started + task.timeout();
    let mut error = None;
    let mut transcript = Vec::new();
    let mut reply = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(Event::Settled { .. })) => match prompts.pop() {
                Some(next) => {
                    transcript.push(format!("=== next message: {next}"));
                    let _ = session.send(&events::prompt(&session.next_id(), next));
                }
                None => break,
            },
            Ok(Some(Event::AssistantEnd { model, usage, error: e })) => {
                meter.response(&model, &usage);
                if e.is_some() {
                    error = e;
                }
            }
            Ok(Some(Event::ToolStart { name, args, .. })) => {
                meter.tool_call();
                transcript.push(format!("> {name} {}", serde_json::to_string(&args).unwrap_or_default()));
            }
            Ok(Some(Event::ToolEnd { output, is_error, .. })) => {
                let first = output.lines().next().unwrap_or_default();
                transcript.push(format!("  {}{first}", if is_error { "ERR " } else { "" }));
            }
            Ok(Some(Event::TextDelta(delta))) => reply.push_str(&delta),
            Ok(Some(Event::TextEnd(content))) => {
                transcript.push(format!("< {}", if content.is_empty() { &reply } else { &content }));
                reply.clear();
            }
            Ok(Some(Event::Response { command, success: false, error: e, .. })) if command == "prompt" => {
                error = e.or(Some("prompt refused".into()));
                break;
            }
            // Nothing should ask in "auto"; never leave Pi waiting on one.
            Ok(Some(Event::Approval { request_id, .. })) => drop(session.send(&events::ui_value(&request_id, "Allow"))),
            Ok(Some(Event::Question { request_id, .. })) => drop(session.send(&events::ui_cancel(&request_id))),
            Ok(Some(_)) => {}
            Ok(None) => {
                error = Some("Pi exited".into());
                break;
            }
            Err(_) => {
                error = Some(format!("timed out after {}s", task.timeout().as_secs()));
                break;
            }
        }
    }
    drop(session);
    Outcome { totals: *meter.run(), secs: started.elapsed().as_secs_f64(), error, transcript: transcript.join("\n") }
}

/// Every task's check must fail as given and pass with its reference fix.
fn verify(tasks: &[Task]) -> bool {
    let root = std::env::temp_dir().join(format!("korupsi-bench-verify-{}", std::process::id()));
    let mut all_good = true;
    for task in tasks {
        let solution = task.dir.join("solution");
        let patch = (!task.s("patch").is_empty()).then(|| task.dir.join(task.s("patch")));
        let work = root.join(&task.id);
        let result = (|| {
            let fix = match (&patch, solution.is_dir()) {
                (_, true) => format!("cp -R '{}/.' .", solution.display()),
                (Some(patch), false) => format!("git apply -R '{}'", patch.display()),
                (None, false) => return Err("no solution/ folder or patch".to_string()),
            };
            prepare(task, &work)?;
            let (fails, _) = shell(task.s("check"), &work, task.timeout());
            if fails {
                return Err("check passes before any fix: it measures nothing".into());
            }
            let (ok, out) = shell(&fix, &work, Duration::from_secs(60));
            if !ok {
                return Err(out);
            }
            let (passes, log) = shell(task.s("check"), &work, task.timeout());
            if !passes {
                return Err(format!("check fails with the reference fix:\n{}", last_lines(&log, 15)));
            }
            Ok(())
        })();
        match result {
            Ok(()) => eprintln!("ok    {}", task.id),
            Err(e) => {
                all_good = false;
                eprintln!("FAIL  {}: {e}", task.id);
            }
        }
        let _ = std::fs::remove_dir_all(&work);
    }
    let _ = std::fs::remove_dir_all(&root);
    all_good
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn today() -> String {
    let out = Command::new("date").arg("+%F").output().ok();
    out.and_then(|o| String::from_utf8(o.stdout).ok()).map(|s| s.trim().to_string()).unwrap_or_else(|| "undated".into())
}

fn pi_version() -> String {
    let file = Path::new(REPO).join(".cache/pi/packages/coding-agent/package.json");
    std::fs::read_to_string(file)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["version"].as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into())
}

fn korupsi_commit() -> String {
    let (ok, out) = shell("git rev-parse --short HEAD", Path::new(REPO), Duration::from_secs(10));
    if ok { out.trim().to_string() } else { "unknown".into() }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("{e}");
            }
            eprintln!("usage: korupsi-bench [--tasks DIR] [--out DIR] [--label NAME] [--runs N] [--model ID] [--thinking LEVEL] [--only ID]...");
            std::process::exit(2);
        }
    };
    let tasks = load_tasks(&args.tasks, &args.only).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2)
    });
    if tasks.is_empty() {
        eprintln!("no tasks in {}", args.tasks.display());
        std::process::exit(2);
    }
    if args.verify {
        std::process::exit(if verify(&tasks) { 0 } else { 1 });
    }
    let install = pi::locate(None).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let settings = Settings { model: args.model.clone(), thinking: args.thinking.clone(), approval: "auto".into(), ..Settings::default() };
    let key = std::env::var("DEEPSEEK_API_KEY").ok().filter(|k| !k.is_empty()).or_else(|| keychain::get(&settings.provider));
    if key.is_none() {
        eprintln!("no API key: set DEEPSEEK_API_KEY or save one in the Makelar Code panel");
        std::process::exit(1);
    }

    let out = args.out.join(format!("{}-{}", today(), args.label));
    let out = std::fs::create_dir_all(&out).and_then(|()| out.canonicalize()).unwrap_or(out);
    let work_root = std::env::temp_dir().join(format!("korupsi-bench-{}", std::process::id()));
    std::fs::create_dir_all(&out).expect("results folder");
    let rtk = if args.rtk {
        let found = pi::locate_rtk(install.path_env.as_deref());
        if found.is_none() {
            eprintln!("--rtk: no rtk binary (build it with scripts/build-rtk.sh)");
            std::process::exit(1);
        }
        found
    } else {
        None
    };
    if (args.graph || args.graph_official) && !pi::graph_available(install.path_env.as_deref()) {
        eprintln!("--graph: code-review-graph isn't on the PATH");
        std::process::exit(1);
    }
    // No ask_user here: there's no one to answer in a benchmark.
    let mut extensions = pi::install_extensions(&work_root, rtk.is_some(), args.graph, false).expect("extensions");
    if args.graph_official {
        extensions.insert(0, PathBuf::from("builtin:mcp"));
    }
    if args.graph_first {
        // Read by ai-agent/extensions/code-graph.ts in every Pi we start.
        std::env::set_var("KORUPSI_GRAPH_FIRST", "1");
    }
    let graph = args.graph.then(|| pi::install_graph_cli(&work_root).expect("korupsi-graph"));
    let agent = Agent {
        install: &install,
        settings: &settings,
        key: key.as_deref(),
        extensions: &extensions,
        rtk: rtk.as_deref(),
        graph: graph.as_deref(),
        trust_project: args.graph_official,
        warmup: args
            .warmup
            .as_deref()
            .or(args.graph_official_full.then_some("Build the code review graph for this project")),
    };
    let meta = json!({
        "label": args.label, "model": args.model, "thinking": args.thinking, "runs": args.runs, "rtk": args.rtk, "graph": args.graph, "graphFirst": args.graph_first, "graphOfficial": args.graph_official, "graphOfficialFull": args.graph_official_full, "warmup": args.warmup,
        "pi": pi_version(), "korupsi": korupsi_commit(), "date": today(),
        "tasks": tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
    });
    std::fs::write(out.join("meta.json"), format!("{meta:#}\n")).expect("meta.json");
    let runs_path = out.join("runs.jsonl");
    let _ = std::fs::remove_file(&runs_path);

    let mut records = Vec::new();
    for task in &tasks {
        for n in 1..=args.runs {
            let work = work_root.join(format!("{}-{n}", task.id));
            eprint!("{} #{n} … ", task.id);
            let (outcome, pass) = match prepare(task, &work) {
                Err(e) => (Outcome { totals: Totals::default(), secs: 0.0, error: Some(format!("prepare: {e}")), transcript: String::new() }, false),
                Ok(()) => {
                    if args.graph {
                        // Built up front, untimed, as the panel would have it ready.
                        let (ok, out) = shell("code-review-graph build", &work, Duration::from_secs(300));
                        if !ok {
                            eprintln!("graph build failed: {}", last_lines(&out, 5));
                        }
                    }
                    if args.graph_official {
                        let setup = if args.graph_official_full { OFFICIAL_GRAPH_SETUP_FULL } else { OFFICIAL_GRAPH_SETUP };
                        let (ok, out) = shell(setup, &work, Duration::from_secs(300));
                        if !ok {
                            eprintln!("graph setup failed: {}", last_lines(&out, 5));
                        }
                    }
                    let outcome = run_pi(&agent, &work, task);
                    let _ = std::fs::write(out.join(format!("{}-{n}.log", task.id)), &outcome.transcript);
                    let (pass, log) = shell(task.s("check"), &work, task.timeout());
                    let _ = std::fs::write(out.join(format!("{}-{n}.check.log", task.id)), &log);
                    let (_, diff) = shell("git add -A && git diff --cached", &work, Duration::from_secs(30));
                    let _ = std::fs::write(out.join(format!("{}-{n}.diff", task.id)), diff);
                    (outcome, pass)
                }
            };
            let t = &outcome.totals;
            let record = json!({
                "task": task.id, "language": task.s("language"), "kind": task.s("kind"), "run": n, "pass": pass,
                "secs": (outcome.secs * 10.0).round() / 10.0, "responses": t.responses, "toolCalls": t.tool_calls,
                "input": t.input, "output": t.output, "cacheRead": t.cache_read, "cacheWrite": t.cache_write,
                "cost": t.cost, "error": outcome.error,
            });
            eprintln!(
                "{} · {:.1}s · {} tokens · ${:.4}{}",
                if pass { "PASS" } else { "FAIL" },
                outcome.secs,
                t.tokens(),
                t.cost,
                outcome.error.as_deref().map(|e| format!(" · {}", e.lines().next().unwrap_or(e))).unwrap_or_default()
            );
            let line = format!("{record}\n");
            let _ = std::fs::OpenOptions::new().create(true).append(true).open(&runs_path).and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()));
            records.push(record);
            let _ = std::fs::remove_dir_all(&work);
        }
    }
    let summary = summary(&meta, &records);
    std::fs::write(out.join("summary.md"), &summary).expect("summary.md");
    let _ = std::fs::remove_dir_all(&work_root);
    println!("{summary}");
    println!("Results: {}", out.display());
}

/// Success rate, cost per successful task, and per-task rows.
fn summary(meta: &Value, records: &[Value]) -> String {
    let n = records.len().max(1) as f64;
    let passed = records.iter().filter(|r| r["pass"] == true).count();
    let sum = |key: &str| records.iter().map(|r| r[key].as_f64().unwrap_or(0.0)).sum::<f64>();
    let cost = sum("cost");
    let (input, cache_read, cache_write) = (sum("input"), sum("cacheRead"), sum("cacheWrite"));
    let prompt = input + cache_read + cache_write;
    let tokens = prompt + sum("output");
    let mut md = format!(
        "# Benchmark: {label}\n\n{date} · model `{model}` (thinking {thinking}) · RTK {rtk} · graph {graph} · Pi {pi} · Korupsi {korupsi} · {runs} runs per task\n\n",
        rtk = if meta["rtk"] == true { "on" } else { "off" },
        graph = if meta["graph"] == true { "on" } else { "off" },
        label = meta["label"].as_str().unwrap_or_default(),
        date = meta["date"].as_str().unwrap_or_default(),
        model = meta["model"].as_str().unwrap_or_default(),
        thinking = meta["thinking"].as_str().unwrap_or_default(),
        pi = meta["pi"].as_str().unwrap_or_default(),
        korupsi = meta["korupsi"].as_str().unwrap_or_default(),
        runs = meta["runs"],
    );
    md += "| Metric | Value |\n| --- | --- |\n";
    md += &format!("| Success rate | {:.0}% ({passed}/{}) |\n", passed as f64 / n * 100.0, records.len());
    md += &format!("| Cost per successful task | {} |\n", if passed > 0 { format!("${:.4}", cost / passed as f64) } else { "—".into() });
    md += &format!("| Total cost | ${cost:.4} |\n");
    md += &format!("| Tokens per run | {:.0} |\n", tokens / n);
    md += &format!("| Cache hit | {} |\n", if prompt > 0.0 { format!("{:.0}%", cache_read / prompt * 100.0) } else { "—".into() });
    md += &format!("| Time per run | {:.1}s |\n", sum("secs") / n);
    md += &format!("| Tool calls per run | {:.1} |\n\n", sum("toolCalls") / n);

    md += "| Task | Kind | Pass | Avg tokens | Avg cost | Avg time | Avg tool calls |\n| --- | --- | --- | --- | --- | --- | --- |\n";
    let mut ids: Vec<&str> = records.iter().filter_map(|r| r["task"].as_str()).collect();
    ids.dedup();
    for id in ids {
        let rows: Vec<&Value> = records.iter().filter(|r| r["task"] == id).collect();
        let k = rows.len() as f64;
        let avg = |key: &str| rows.iter().map(|r| r[key].as_f64().unwrap_or(0.0)).sum::<f64>() / k;
        let toks = avg("input") + avg("output") + avg("cacheRead") + avg("cacheWrite");
        md += &format!(
            "| {id} | {} | {}/{} | {:.0} | ${:.4} | {:.1}s | {:.1} |\n",
            rows[0]["kind"].as_str().unwrap_or_default(),
            rows.iter().filter(|r| r["pass"] == true).count(),
            rows.len(),
            toks,
            avg("cost"),
            avg("secs"),
            avg("toolCalls"),
        );
    }
    let errors: Vec<String> = records
        .iter()
        .filter_map(|r| r["error"].as_str().map(|e| format!("- {} #{}: {}", r["task"].as_str().unwrap_or_default(), r["run"], e.lines().next().unwrap_or(e))))
        .collect();
    if !errors.is_empty() {
        md += &format!("\n## Errors\n\n{}\n", errors.join("\n"));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_cost_per_success() {
        let meta = json!({"label": "t", "date": "d", "model": "m", "thinking": "off", "pi": "1", "korupsi": "x", "runs": 2});
        let records = vec![
            json!({"task": "a", "kind": "bugfix", "run": 1, "pass": true, "cost": 0.02, "input": 100, "output": 10, "cacheRead": 300, "cacheWrite": 0, "secs": 10.0, "toolCalls": 3}),
            json!({"task": "a", "kind": "bugfix", "run": 2, "pass": false, "cost": 0.02, "input": 100, "output": 10, "cacheRead": 300, "cacheWrite": 0, "secs": 20.0, "toolCalls": 5, "error": "timed out"}),
        ];
        let md = summary(&meta, &records);
        assert!(md.contains("| Success rate | 50% (1/2) |"), "{md}");
        assert!(md.contains("| Cost per successful task | $0.0400 |"), "{md}");
        assert!(md.contains("| Cache hit | 75% |"), "{md}");
        assert!(md.contains("| a | bugfix | 1/2 |"), "{md}");
        assert!(md.contains("- a #2: timed out"), "{md}");
    }

    #[test]
    fn shell_reports_exit_and_timeout() {
        assert_eq!(shell("echo hi", Path::new("/"), Duration::from_secs(5)), (true, "hi\n".into()));
        assert!(!shell("exit 3", Path::new("/"), Duration::from_secs(5)).0);
        let (ok, out) = shell("sleep 5", Path::new("/"), Duration::from_millis(200));
        assert!(!ok && out.starts_with("timed out"));
    }
}
