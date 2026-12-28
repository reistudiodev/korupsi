//! Threads from outside the app: the `thread` command line
//! (`makelar-daemon thread start --prompt … --wait`) and an MCP server
//! (`makelar-daemon serve --mcp`) that lets another agent start, follow
//! and steer Makelar conversations. Both talk to the daemon's sessions:
//! a running daemon over its socket, else one in this process.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::client::DaemonClient;
use crate::daemon::DaemonHub;

/// Something that answers the daemon's methods.
pub trait Rpc {
    fn call(&self, method: &str, params: Value) -> Result<Value, String>;
}

impl Rpc for DaemonClient {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        DaemonClient::call(self, method, params)
    }
}

impl Rpc for Arc<DaemonHub> {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.dispatch(method, &params)
    }
}

/// How a turn ended, as `thread … --wait` exits: 0, 1, 2.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done(String),
    Failed(String),
    /// Waiting for approvals (their ids, tools).
    NeedsInput(Vec<(String, String)>),
    /// Still running when the wait ran out.
    Running,
}

impl Outcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Done(_) => 0,
            Outcome::Failed(_) | Outcome::Running => 1,
            Outcome::NeedsInput(_) => 2,
        }
    }

    pub fn to_json(&self, id: &str) -> Value {
        match self {
            Outcome::Done(text) => json!({ "id": id, "status": "done", "text": text }),
            Outcome::Failed(error) => json!({ "id": id, "status": "failed", "error": error }),
            Outcome::NeedsInput(waiting) => json!({
                "id": id, "status": "needs_input",
                "approvals": waiting.iter().map(|(a, t)| json!({ "approvalId": a, "tool": t })).collect::<Vec<_>>(),
            }),
            Outcome::Running => json!({ "id": id, "status": "running" }),
        }
    }
}

/// The highest event number of a session so far.
pub fn last_seq(rpc: &dyn Rpc, id: &str) -> Result<u64, String> {
    let events = rpc.call("session/attach", json!({ "sessionId": id, "fromSeq": 0 }))?;
    Ok(events["events"].as_array().and_then(|e| e.last()).and_then(|e| e["seq"].as_u64()).unwrap_or(0))
}

/// Events every conversation had since `cursor`: the cursor
/// to ask with next time (opaque: each conversation's last event seen) and
/// the events, oldest first, as `{thread, seq, at, kind, payload}`. An
/// empty cursor starts from now; `kinds` keeps only those ("" all).
/// Streamed text pieces are left out: a turn's text comes with
/// `turn_complete`.
pub fn poll_events(rpc: &dyn Rpc, cursor: &str, kinds: &[String]) -> Result<(String, Vec<Value>), String> {
    let start_now = cursor.trim().is_empty();
    // `<id>:<seq>,…`: safe in a URL as it is.
    let mut seen: std::collections::BTreeMap<String, u64> =
        cursor.split(',').filter_map(|p| p.rsplit_once(':')).filter_map(|(id, n)| Some((id.to_owned(), n.parse().ok()?))).collect();
    let mut out = Vec::new();
    let sessions = rpc.call("session/list", json!({}))?;
    for id in sessions["sessions"].as_array().into_iter().flatten().filter_map(|s| s["id"].as_str()) {
        let from = seen.get(id).copied().unwrap_or(0);
        let events = rpc.call("session/attach", json!({ "sessionId": id, "fromSeq": from }))?;
        let list = events["events"].as_array().cloned().unwrap_or_default();
        if let Some(last) = list.last().and_then(|e| e["seq"].as_u64()) {
            seen.insert(id.to_owned(), last);
        } else {
            seen.entry(id.to_owned()).or_insert(from);
        }
        if start_now {
            continue;
        }
        out.extend(
            list.into_iter()
                .filter(|e| !e["kind"].as_str().is_some_and(|k| k.ends_with("_delta")))
                .filter(|e| kinds.is_empty() || kinds.iter().any(|k| e["kind"].as_str() == Some(k.as_str())))
                .map(|e| json!({ "thread": id, "seq": e["seq"], "at": e["at"], "kind": e["kind"], "payload": e["payload"] })),
        );
    }
    out.sort_by_key(|e| e["at"].as_u64().unwrap_or(0));
    // Never empty once read: an empty cursor means "from now".
    let next = seen.iter().map(|(id, n)| format!("{id}:{n}")).collect::<Vec<_>>().join(",");
    Ok((if next.is_empty() { ",".into() } else { next }, out))
}

/// [`poll_events`], waiting up to `timeout` for something to happen.
pub fn wait_events(rpc: &dyn Rpc, cursor: &str, kinds: &[String], timeout: Duration) -> Result<(String, Vec<Value>), String> {
    let until = Instant::now() + timeout;
    let mut cursor = cursor.to_owned();
    loop {
        let (next, events) = poll_events(rpc, &cursor, kinds)?;
        if !events.is_empty() || Instant::now() >= until {
            return Ok((next, events));
        }
        // From now on: an empty cursor's first call only set the start.
        cursor = next;
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Posts every new event batch to `url` (`--events-webhook`)
/// as `{"events": […]}`, every `every`, for as long as the daemon runs.
pub fn spawn_webhook(rpc: std::sync::Arc<dyn Rpc + Send + Sync>, url: String, every: Duration) {
    std::thread::spawn(move || {
        let mut cursor = String::new();
        loop {
            if let Ok((next, events)) = poll_events(rpc.as_ref(), &cursor, &[]) {
                cursor = next;
                if !events.is_empty() {
                    let body = json!({ "events": events }).to_string();
                    let posted = std::process::Command::new("curl")
                        .args(["-s", "-m", "10", "-X", "POST", "-H", "Content-Type: application/json", "--data-binary", "@-", &url])
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn();
                    if let Ok(mut child) = posted {
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(body.as_bytes());
                        }
                        let _ = child.wait();
                    }
                }
            }
            std::thread::sleep(every);
        }
    });
}

/// Follows session `id` from event `from` until its turn ends, it waits
/// for an approval, or `timeout` passes.
pub fn wait(rpc: &dyn Rpc, id: &str, from: u64, timeout: Duration) -> Result<Outcome, String> {
    let until = Instant::now() + timeout;
    let mut seen = from;
    let mut pending: Vec<(String, String)> = Vec::new();
    loop {
        let events = rpc.call("session/attach", json!({ "sessionId": id, "fromSeq": seen }))?;
        for e in events["events"].as_array().into_iter().flatten() {
            let seq = e["seq"].as_u64().unwrap_or(0);
            if seq <= seen && seen > 0 {
                continue;
            }
            seen = seen.max(seq);
            let p = &e["payload"];
            match e["kind"].as_str().unwrap_or_default() {
                "turn_complete" if p["isError"] == true => return Ok(Outcome::Failed(p["error"].as_str().unwrap_or("failed").to_owned())),
                "turn_complete" => return Ok(Outcome::Done(p["text"].as_str().unwrap_or_default().to_owned())),
                "session_stopped" => return Ok(Outcome::Failed("stopped".into())),
                "approval_requested" => pending.push((p["approvalId"].as_str().unwrap_or_default().to_owned(), p["tool"].as_str().unwrap_or_default().to_owned())),
                "approval_resolved" => pending.retain(|(a, _)| Some(a.as_str()) != p["approvalId"].as_str()),
                _ => {}
            }
        }
        if !pending.is_empty() {
            return Ok(Outcome::NeedsInput(pending));
        }
        if Instant::now() >= until {
            return Ok(Outcome::Running);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A conversation's messages so far, as text.
pub fn transcript(rpc: &dyn Rpc, id: &str) -> Result<String, String> {
    let events = rpc.call("session/attach", json!({ "sessionId": id, "fromSeq": 0 }))?;
    let mut out = String::new();
    for e in events["events"].as_array().into_iter().flatten() {
        let p = &e["payload"];
        match e["kind"].as_str().unwrap_or_default() {
            "user_message" => out.push_str(&format!("User: {}\n\n", p["text"].as_str().unwrap_or_default())),
            "turn_complete" if p["isError"] == true => out.push_str(&format!("(failed: {})\n\n", p["error"].as_str().unwrap_or_default())),
            "turn_complete" => out.push_str(&format!("Assistant: {}\n\n", p["text"].as_str().unwrap_or_default())),
            "approval_requested" => out.push_str(&format!("(waiting for approval {} of {})\n\n", p["approvalId"].as_str().unwrap_or_default(), p["tool"].as_str().unwrap_or_default())),
            _ => {}
        }
    }
    Ok(out)
}

/// A git worktree `name` of the repository at `cwd` (made if needed), as
/// Makelar Code makes them: `.claude/worktrees/<name>` on `worktree-<name>`.
pub fn worktree(cwd: &Path, name: &str) -> Result<PathBuf, String> {
    let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(cwd).args(args).output().map_err(|e| e.to_string());
    let top = git(&["rev-parse", "--show-toplevel"])?;
    if !top.status.success() {
        return Err(format!("{} isn't in a git repository", cwd.display()));
    }
    let root = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
    let dir = root.join(".claude/worktrees").join(name);
    if dir.join(".git").exists() {
        return Ok(dir);
    }
    let branch = format!("worktree-{name}");
    let exists = git(&["rev-parse", "--verify", "--quiet", &branch])?.status.success();
    let target = dir.to_string_lossy().into_owned();
    let made = if exists { git(&["worktree", "add", "-q", &target, &branch])? } else { git(&["worktree", "add", "-q", "-b", &branch, &target])? };
    if !made.status.success() {
        return Err(String::from_utf8_lossy(&made.stderr).trim().to_owned());
    }
    Ok(dir)
}

/// Starts a conversation and sends its first message; its id.
pub fn launch(rpc: &dyn Rpc, cwd: &str, engine: &str, model: &str, prompt: &str) -> Result<String, String> {
    launch_once(rpc, cwd, engine, model, prompt, None).map(|(id, _)| id)
}

/// The conversation launched with `client_request_id` before, if any.
pub fn launched_as(rpc: &dyn Rpc, client_request_id: &str) -> Result<Option<String>, String> {
    let list = rpc.call("session/list", json!({}))?;
    Ok(list["sessions"].as_array().into_iter().flatten().find(|s| s["clientRequestId"].as_str() == Some(client_request_id)).and_then(|s| s["id"].as_str().map(str::to_owned)))
}

/// [`launch`], once per `client_request_id`: a retried call
/// gets the conversation the first one started. (id, new).
pub fn launch_once(rpc: &dyn Rpc, cwd: &str, engine: &str, model: &str, prompt: &str, client_request_id: Option<&str>) -> Result<(String, bool), String> {
    if let Some(id) = client_request_id.map(|c| launched_as(rpc, c)).transpose()?.flatten() {
        return Ok((id, false));
    }
    let title: String = prompt.lines().next().unwrap_or_default().chars().take(60).collect();
    let made = rpc.call("session/create", json!({ "workspace": cwd, "engine": engine, "model": model, "title": title, "clientRequestId": client_request_id }))?;
    let id = made["id"].as_str().ok_or("the daemon made no session")?.to_owned();
    rpc.call("session/send", json!({ "sessionId": id, "prompt": prompt }))?;
    Ok((id, true))
}

/// What a connected agent may do over MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    /// List and read.
    Read,
    /// Also start, message and stop conversations.
    Drive,
    /// Also answer their approvals.
    Approve,
}

impl Access {
    pub fn parse(s: &str) -> Option<Access> {
        match s {
            "read" => Some(Access::Read),
            "drive" => Some(Access::Drive),
            "approve" => Some(Access::Approve),
            _ => None,
        }
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({ "name": name, "description": description, "inputSchema": { "type": "object", "properties": properties, "required": required } })
}

/// The MCP tools offered at `access`.
pub fn mcp_tools(access: Access) -> Vec<Value> {
    let id = json!({ "type": "string", "description": "The conversation's id." });
    let mut tools = vec![
        tool(
            "thread_list",
            "List Makelar conversations: id, title, folder, engine, status, pending approvals, clientRequestId.",
            json!({ "client_request_id": { "type": "string", "description": "Only the one launched with this id." } }),
            &[],
        ),
        tool("thread_read", "A conversation's messages so far.", json!({ "id": id }), &["id"]),
        tool(
            "thread_events",
            "What happened in every conversation since `cursor` (started, messages, turns done or failed, approvals asked, stopped). Give back the cursor it returns next time; an empty one starts from now. With timeout_s it waits up to that long for something new.",
            json!({
                "cursor": { "type": "string" },
                "kinds": { "type": "array", "items": { "type": "string" }, "description": "Only these kinds, e.g. turn_complete, approval_request." },
                "timeout_s": { "type": "integer" }
            }),
            &[],
        ),
        tool(
            "thread_wait",
            "Wait until a conversation's turn ends or it needs an approval (up to timeout_s, default 600).",
            json!({ "id": id, "timeout_s": { "type": "integer" } }),
            &["id"],
        ),
    ];
    if access >= Access::Drive {
        tools.extend([
            tool(
                "thread_launch",
                "Start a Makelar conversation in a folder and send it a task. With wait, returns when it's done (or needs an approval).",
                json!({
                    "prompt": { "type": "string" }, "cwd": { "type": "string", "description": "Absolute folder." },
                    "engine": { "type": "string", "description": "api (default) or a provider id." }, "model": { "type": "string" },
                    "worktree": { "type": "string", "description": "Work in a new git worktree of this name." },
                    "notify_thread": { "type": "string", "description": "Caller thread id to wake with the result when this thread finishes (R12)." },
                    "client_request_id": { "type": "string", "description": "Your own id for this launch: retrying with it returns the conversation already started instead of a second one." },
                    "wait": { "type": "boolean" }
                }),
                &["prompt", "cwd"],
            ),
            tool("thread_message", "Send a conversation another message.", json!({ "id": id, "prompt": { "type": "string" }, "wait": { "type": "boolean" } }), &["id", "prompt"]),
            tool("thread_stop", "Stop a conversation's turn.", json!({ "id": id }), &["id"]),
        ]);
    }
    if access >= Access::Approve {
        tools.push(tool(
            "thread_approve",
            "Answer a conversation's approval request.",
            json!({ "id": id, "approval_id": { "type": "string" }, "allow": { "type": "boolean" }, "reason": { "type": "string" } }),
            &["id", "approval_id", "allow"],
        ));
    }
    tools
}

/// Runs MCP tool `name`; its text result.
pub fn call_tool(rpc: &dyn Rpc, access: Access, name: &str, args: &Value) -> Result<String, String> {
    let need = match name {
        "thread_list" | "thread_read" | "thread_wait" | "thread_events" => Access::Read,
        "thread_launch" | "thread_message" | "thread_stop" => Access::Drive,
        "thread_approve" => Access::Approve,
        other => return Err(format!("No tool `{other}`.")),
    };
    if access < need {
        return Err(format!("`{name}` isn't allowed: this server runs with --access {}.", match access {
            Access::Read => "read",
            Access::Drive => "drive",
            Access::Approve => "approve",
        }));
    }
    let s = |k: &str| args[k].as_str().map(str::to_owned).ok_or_else(|| format!("`{k}` is required."));
    let wait_for = |id: &str, from: u64, secs: u64| -> Result<String, String> {
        let out = wait(rpc, id, from, Duration::from_secs(secs))?;
        Ok(out.to_json(id).to_string())
    };
    match name {
        "thread_list" => {
            let all = rpc.call("session/list", json!({}))?["sessions"].clone();
            Ok(match args["client_request_id"].as_str().filter(|c| !c.is_empty()) {
                Some(c) => Value::Array(all.as_array().into_iter().flatten().filter(|s| s["clientRequestId"].as_str() == Some(c)).cloned().collect()),
                None => all,
            }
            .to_string())
        }
        "thread_read" => transcript(rpc, &s("id")?),
        "thread_events" => {
            let kinds: Vec<String> = args["kinds"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)).collect();
            let wait = Duration::from_secs(args["timeout_s"].as_u64().unwrap_or(0).min(300));
            let (cursor, events) = wait_events(rpc, args["cursor"].as_str().unwrap_or_default(), &kinds, wait)?;
            Ok(json!({ "cursor": cursor, "events": events }).to_string())
        }
        "thread_wait" => {
            let id = s("id")?;
            wait_for(&id, 0, args["timeout_s"].as_u64().unwrap_or(600))
        }
        "thread_launch" => {
            let mut cwd = s("cwd")?;
            if let Some(name) = args["worktree"].as_str().filter(|n| !n.trim().is_empty()) {
                cwd = worktree(Path::new(&cwd), name.trim())?.to_string_lossy().into_owned();
            }
            let request = args["client_request_id"].as_str().filter(|c| !c.trim().is_empty());
            let (id, new) = launch_once(rpc, &cwd, args["engine"].as_str().unwrap_or("api"), args["model"].as_str().unwrap_or_default(), &s("prompt")?, request)?;
            if !new {
                return Ok(json!({ "id": id, "status": "already launched", "client_request_id": request }).to_string());
            }
            let notify = args["notify_thread"].as_str().filter(|n| !n.trim().is_empty()).map(str::to_owned);
            if args["wait"] == true {
                let res = wait_for(&id, 0, 600)?;
                if let Some(caller) = notify {
                    let _ = rpc.call("session/send", json!({ "sessionId": caller, "prompt": format!("[Child thread {id} finished]\n{res}") }));
                }
                Ok(res)
            } else {
                Ok(json!({ "id": id, "status": "running", "notify_thread": notify }).to_string())
            }
        }
        "thread_message" => {
            let id = s("id")?;
            let from = last_seq(rpc, &id)?;
            rpc.call("session/send", json!({ "sessionId": id, "prompt": s("prompt")? }))?;
            if args["wait"] == true {
                wait_for(&id, from, 600)
            } else {
                Ok(json!({ "id": id, "status": "running" }).to_string())
            }
        }
        "thread_stop" => rpc.call("session/stop", json!({ "sessionId": s("id")? })).map(|_| "Stopped.".into()),
        _ => rpc
            .call("session/approve", json!({ "sessionId": s("id")?, "approvalId": s("approval_id")?, "allow": args["allow"] == true, "reason": args["reason"] }))
            .map(|_| "Answered.".into()),
    }
}

/// Serves MCP (JSON-RPC 2.0, one message per line) on `input`/`output`.
pub fn serve_mcp<R: BufRead, W: Write>(input: R, mut output: W, rpc: &dyn Rpc, access: Access) -> Result<(), String> {
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(reply) = mcp_reply(&msg, rpc, access) else { continue };
        writeln!(output, "{reply}").map_err(|e| e.to_string())?;
        output.flush().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The answer to one MCP message (None for a notification): what both the
/// stdio server and the web server's `POST /mcp` send.
pub fn mcp_reply(msg: &Value, rpc: &dyn Rpc, access: Access) -> Option<Value> {
    {
        let id = msg.get("id").cloned()?;
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(json!({
                "protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "makelar", "version": crate::protocol::DAEMON_VERSION },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": mcp_tools(access) })),
            "tools/call" => {
                let p = &msg["params"];
                let res = call_tool(rpc, access, p["name"].as_str().unwrap_or_default(), &p["arguments"]);
                Ok(match res {
                    Ok(text) => json!({ "content": [{ "type": "text", "text": text }] }),
                    Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
                })
            }
            other => Err(json!({ "code": -32601, "message": format!("Unknown method {other}") })),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::TurnExecutor;
    use crate::protocol::CreateSessionParams;

    struct Echo;
    impl TurnExecutor for Echo {
        fn execute_turn(
            &self,
            _session_id: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            _emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
            request_approval: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>,
        ) -> Result<String, String> {
            if prompt.contains("ASK") {
                let (allow, _) = request_approval("run_command", json!({ "command": "ls" }));
                return Ok(if allow { "ran".into() } else { "skipped".into() });
            }
            if prompt.contains("FAIL") {
                return Err("broke".into());
            }
            Ok(format!("echo: {prompt}"))
        }
    }

    fn hub() -> Arc<DaemonHub> {
        let dir = std::env::temp_dir().join(format!("makelar-threads-{}-{}", std::process::id(), crate::protocol::now_secs()));
        DaemonHub::new(dir, Arc::new(Echo)).unwrap()
    }

    #[test]
    fn events_come_once_each_after_the_cursor() {
        let h = hub();
        let start: Value = serde_json::from_str(&call_tool(&h, Access::Read, "thread_events", &json!({})).unwrap()).unwrap();
        assert_eq!(start["events"], json!([]), "an empty cursor starts from now");
        call_tool(&h, Access::Drive, "thread_launch", &json!({ "prompt": "hi", "cwd": "/tmp", "wait": true })).unwrap();
        let got: Value = serde_json::from_str(&call_tool(&h, Access::Read, "thread_events", &json!({ "cursor": start["cursor"] })).unwrap()).unwrap();
        let kinds: Vec<&str> = got["events"].as_array().unwrap().iter().filter_map(|e| e["kind"].as_str()).collect();
        assert!(kinds.contains(&"session_created") && kinds.contains(&"turn_complete"), "{kinds:?}");
        let only: Value = serde_json::from_str(&call_tool(&h, Access::Read, "thread_events", &json!({ "cursor": start["cursor"], "kinds": ["turn_complete"] })).unwrap()).unwrap();
        assert!(only["events"].as_array().unwrap().iter().all(|e| e["kind"] == "turn_complete"));
        let again: Value = serde_json::from_str(&call_tool(&h, Access::Read, "thread_events", &json!({ "cursor": got["cursor"] })).unwrap()).unwrap();
        assert_eq!(again["events"], json!([]), "each once");
    }

    #[test]
    fn a_launch_retried_with_its_client_request_id_starts_nothing_new() {
        let h = hub();
        let args = json!({ "prompt": "fix it", "cwd": "/tmp", "client_request_id": "req-1" });
        let first: Value = serde_json::from_str(&call_tool(&h, Access::Drive, "thread_launch", &args).unwrap()).unwrap();
        let again: Value = serde_json::from_str(&call_tool(&h, Access::Drive, "thread_launch", &args).unwrap()).unwrap();
        assert_eq!(first["id"], again["id"]);
        assert_eq!(again["status"], "already launched");
        let listed: Value = serde_json::from_str(&call_tool(&h, Access::Read, "thread_list", &json!({ "client_request_id": "req-1" })).unwrap()).unwrap();
        assert_eq!(listed.as_array().map(Vec::len), Some(1));
        assert_eq!(listed[0]["clientRequestId"], "req-1");
    }

    #[test]
    fn launch_wait_and_exit_codes() {
        let h = hub();
        let id = launch(&h, "/tmp", "api", "", "hello").unwrap();
        let done = wait(&h, &id, 0, Duration::from_secs(5)).unwrap();
        assert_eq!(done, Outcome::Done("echo: hello".into()));
        assert_eq!(done.exit_code(), 0);
        let id = launch(&h, "/tmp", "api", "", "FAIL").unwrap();
        assert_eq!(wait(&h, &id, 0, Duration::from_secs(5)).unwrap().exit_code(), 1);
        let id = launch(&h, "/tmp", "api", "", "ASK").unwrap();
        let asked = wait(&h, &id, 0, Duration::from_secs(5)).unwrap();
        let Outcome::NeedsInput(waiting) = &asked else { panic!("{asked:?}") };
        assert_eq!(asked.exit_code(), 2);
        h.dispatch("session/approve", &json!({ "sessionId": id, "approvalId": waiting[0].0, "allow": true })).unwrap();
        let from = 0;
        let mut out = wait(&h, &id, from, Duration::from_secs(5)).unwrap();
        // The resolved approval is followed by the turn's end.
        for _ in 0..20 {
            if matches!(out, Outcome::Done(_)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            out = wait(&h, &id, 0, Duration::from_secs(1)).unwrap();
        }
        assert_eq!(out, Outcome::Done("ran".into()));
        assert!(transcript(&h, &id).unwrap().contains("Assistant: ran"));
    }

    #[test]
    fn mcp_lists_tools_by_access_and_runs_them() {
        let h = hub();
        assert_eq!(mcp_tools(Access::Read).len(), 4);
        assert_eq!(mcp_tools(Access::Approve).len(), 8);
        assert!(call_tool(&h, Access::Read, "thread_launch", &json!({ "prompt": "x", "cwd": "/tmp" })).unwrap_err().contains("--access read"));
        let input = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "thread_launch", "arguments": { "prompt": "hi", "cwd": "/tmp", "wait": true } } }),
        ]
        .map(|v| v.to_string())
        .join("\n");
        let mut out = Vec::new();
        serve_mcp(input.as_bytes(), &mut out, &h, Access::Drive).unwrap();
        let replies: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(replies.len(), 3, "no reply to a notification");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "makelar");
        assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 7);
        let text = replies[2]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("\"status\":\"done\"") && text.contains("echo: hi"), "{text}");
    }

    #[test]
    fn move_branch_name_is_sanitized() {
        assert_eq!(move_branch_name("abc-123-def-456-789"), "korupsi/moved/abc-123-def-");
    }
}

/// Branch name used when moving a thread's unpushed work to a linked machine.
pub fn move_branch_name(thread_id: &str) -> String {
    let short: String = thread_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(12)
        .collect();
    format!("korupsi/moved/{}", if short.is_empty() { "thread" } else { &short })
}

/// Commits any uncommitted work in `workspace` onto a `korupsi/moved/<id>` branch
/// so a linked machine can fetch and continue the thread.
pub fn prepare_move_branch(workspace: &Path, thread_id: &str) -> Result<String, String> {
    let branch = move_branch_name(thread_id);
    let run = |args: &[&str]| -> Result<String, String> {
        let out = std::process::Command::new("git").args(args).current_dir(workspace).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    };
    run(&["checkout", "-B", &branch])?;
    let status = run(&["status", "--porcelain"])?;
    if !status.trim().is_empty() {
        run(&["add", "-A"])?;
        run(&["commit", "-m", &format!("WIP: move thread {thread_id}")])?;
    }
    Ok(branch)
}
