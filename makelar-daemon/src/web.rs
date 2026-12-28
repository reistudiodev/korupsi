//! Lightweight local HTTP server & Web UI (`makelar-daemon serve --web`,
//! default `127.0.0.1:3080`).
//!
//! Strictly token-authenticated (`Authorization: Bearer <token>` or `?token=<token>`),
//! zero external HTTP crate dependencies, and self-contained offline HTML/JS UI.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::daemon::DaemonHub;
use crate::protocol::{verify_token, CreateSessionParams};

pub const DEFAULT_WEB_BIND: &str = "127.0.0.1:3080";

pub struct WebServer {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

/// Where the running web server listens, in the data folder.
pub const WEB_FILE: &str = "web.json";

/// The MCP address of the daemon whose data folder is `data_dir`
/// (`POST <url>`, Streamable HTTP's JSON replies), if its web server ran.
pub fn mcp_url(data_dir: &std::path::Path, token: &str) -> Option<String> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(data_dir.join(WEB_FILE)).ok()?).ok()?;
    Some(format!("{}/mcp?token={token}", v["url"].as_str()?))
}

impl WebServer {
    pub fn start(bind: &str, hub: Arc<DaemonHub>) -> Result<Self, String> {
        let listener = TcpListener::bind(bind).map_err(|e| format!("bind web {bind}: {e}"))?;
        let addr = listener.local_addr().map_err(|e| format!("local_addr: {e}"))?;
        // `makelar-daemon mcp url` reads where it listens.
        let _ = std::fs::write(hub.data_dir.join(WEB_FILE), json!({ "url": format!("http://{addr}") }).to_string());
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let hub = hub.clone();
                        thread::spawn(move || handle_http(stream, &hub));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { addr, stop, handle: Some(handle) })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_http(mut stream: TcpStream, hub: &Arc<DaemonHub>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(clone);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        write_response(&mut stream, 400, "text/plain", "Bad Request");
        return;
    }
    let method = parts[0];
    let raw_target = parts[1];
    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));

    let mut content_len: usize = 0;
    let mut auth_header = String::new();
    let mut header_line = String::new();
    while reader.read_line(&mut header_line).unwrap_or(0) > 0 {
        let trimmed = header_line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0).min(1_048_576);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = v.trim().to_string();
            }
        }
        header_line.clear();
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_response(&mut stream, 400, "text/plain", "Incomplete Body");
        return;
    }

    // A guest link: its own token in the path, read-only.
    if let Some(rest) = path.strip_prefix("/guest/") {
        return guest_http(&mut stream, hub, method, rest, &body);
    }

    let token_from_header = auth_header
        .strip_prefix("Bearer ")
        .or_else(|| auth_header.strip_prefix("bearer "))
        .unwrap_or("");
    let token_from_query = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("token="))
        .unwrap_or("");
    let supplied = if !token_from_header.is_empty() {
        token_from_header
    } else {
        token_from_query
    };

    if !verify_token(&hub.token, supplied) {
        write_response(
            &mut stream,
            401,
            "application/json",
            r#"{"error":"unauthorized: supply Authorization: Bearer <token> or ?token=<token>"}"#,
        );
        return;
    }

    match (method, path) {
        ("GET", "/") => {
            write_response(&mut stream, 200, "text/html; charset=utf-8", &render_web_ui(supplied));
        }
        // MCP over HTTP: one JSON-RPC message in, its reply out.
        ("POST", "/mcp") => {
            let access = query.split('&').find_map(|kv| kv.strip_prefix("access=")).and_then(crate::threads::Access::parse).unwrap_or(crate::threads::Access::Drive);
            match serde_json::from_slice::<Value>(&body) {
                Ok(msg) => match crate::threads::mcp_reply(&msg, hub, access) {
                    Some(reply) => write_response(&mut stream, 200, "application/json", &reply.to_string()),
                    None => write_response(&mut stream, 202, "application/json", ""),
                },
                Err(e) => write_response(&mut stream, 400, "application/json", &json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }).to_string()),
            }
        }
        // Every conversation's events as they happen: Server-Sent
        // Events, `cursor=` to go on from where a client stopped.
        ("GET", "/api/events/stream") => {
            let mut cursor = query.split('&').find_map(|kv| kv.strip_prefix("cursor=")).map(|c| c.replace("%3A", ":").replace("%2C", ",")).unwrap_or_default();
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            loop {
                let Ok((next, events)) = crate::threads::poll_events(hub, &cursor, &[]) else { return };
                cursor = next;
                for e in &events {
                    if stream.write_all(format!("event: {}\ndata: {e}\n\n", e["kind"].as_str().unwrap_or("event")).as_bytes()).is_err() {
                        return;
                    }
                }
                // A comment line keeps the connection open and finds a gone client.
                if events.is_empty() && stream.write_all(b": keep-alive\n\n").is_err() {
                    return;
                }
                let _ = stream.flush();
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        ("GET", "/api/status") => {
            let v = serde_json::to_string(&hub.status()).unwrap_or_else(|_| "{}".into());
            write_response(&mut stream, 200, "application/json", &v);
        }
        ("GET", "/api/sessions") => {
            let v = json!({ "sessions": hub.list_sessions() }).to_string();
            write_response(&mut stream, 200, "application/json", &v);
        }
        ("POST", "/api/sessions") => {
            let params: CreateSessionParams = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(e) => {
                    write_response(&mut stream, 400, "application/json", &json!({ "error": e.to_string() }).to_string());
                    return;
                }
            };
            let s = hub.create_session(params);
            write_response(&mut stream, 201, "application/json", &serde_json::to_string(&s).unwrap_or_default());
        }
        ("GET", "/api/phone") => {
            write_response(&mut stream, 200, "application/json", &hub.phone_status().to_string());
        }
        // One conversation's events live, deltas included (the web client's
        // streaming text); `fromSeq=` goes on after a reconnect.
        ("GET", p) if p.starts_with("/api/sessions/") && p.ends_with("/stream") => {
            let sid = p["/api/sessions/".len()..p.len() - "/stream".len()].to_owned();
            let mut from = query.split('&').find_map(|kv| kv.strip_prefix("fromSeq=")).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            if hub.events_since(&sid, u64::MAX).is_err() {
                return write_response(&mut stream, 404, "application/json", r#"{"error":"unknown session"}"#);
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut idle = 0u32;
            loop {
                let Ok(events) = hub.events_since(&sid, from) else { return };
                for e in &events {
                    from = from.max(e.seq);
                    let line = format!("data: {}\n\n", serde_json::to_string(e).unwrap_or_default());
                    if stream.write_all(line.as_bytes()).is_err() {
                        return;
                    }
                }
                idle = if events.is_empty() { idle + 1 } else { 0 };
                // About every 15 s: keeps proxies from closing it and finds a gone client.
                if idle >= 75 {
                    idle = 0;
                    if stream.write_all(b": keep-alive\n\n").is_err() {
                        return;
                    }
                }
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        ("POST", p) if p.starts_with("/api/sessions/") && p.ends_with("/stop") => {
            let sid = &p["/api/sessions/".len()..p.len() - "/stop".len()];
            match hub.stop_session(sid) {
                Ok(()) => write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#),
                Err(e) => write_response(&mut stream, 404, "application/json", &json!({ "error": e }).to_string()),
            }
        }
        ("GET", p) if p.starts_with("/api/sessions/") && p.ends_with("/events") => {
            let sid = &p["/api/sessions/".len()..p.len() - "/events".len()];
            let from_seq = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("fromSeq="))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            match hub.events_since(sid, from_seq) {
                Ok(events) => write_response(&mut stream, 200, "application/json", &json!({ "events": events }).to_string()),
                Err(e) => write_response(&mut stream, 404, "application/json", &json!({ "error": e }).to_string()),
            }
        }
        ("POST", p) if p.starts_with("/api/sessions/") && p.ends_with("/send") => {
            let sid = &p["/api/sessions/".len()..p.len() - "/send".len()];
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            let prompt = v["prompt"].as_str().unwrap_or("");
            match hub.send_prompt(sid, prompt) {
                Ok(()) => write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#),
                Err(e) => write_response(&mut stream, 404, "application/json", &json!({ "error": e }).to_string()),
            }
        }
        ("POST", p) if p.starts_with("/api/sessions/") && p.ends_with("/approve") => {
            let sid = &p["/api/sessions/".len()..p.len() - "/approve".len()];
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            let aid = v["approvalId"].as_str().unwrap_or("");
            let allow = v["allow"].as_bool().unwrap_or(false);
            let reason = v["reason"].as_str().map(String::from);
            match hub.approve(sid, aid, allow, reason) {
                Ok(()) => write_response(&mut stream, 200, "application/json", r#"{"ok":true}"#),
                Err(e) => write_response(&mut stream, 404, "application/json", &json!({ "error": e }).to_string()),
            }
        }
        _ => write_response(&mut stream, 404, "application/json", r#"{"error":"not found"}"#),
    }
}

/// `/guest/<token>` (the page), `/guest/<token>/messages` (what it shows),
/// `POST /guest/<token>/send` (a message, held for the host's approval).
fn guest_http(stream: &mut TcpStream, hub: &Arc<DaemonHub>, method: &str, rest: &str, body: &[u8]) {
    use crate::share;
    let now = crate::protocol::now_secs();
    let (token, what) = rest.split_once('/').unwrap_or((rest, ""));
    let Some(guest) = share::guest_by_token(&hub.data_dir, token, now) else {
        return write_response(stream, 410, "text/plain; charset=utf-8", "This guest link has expired or was stopped.");
    };
    match (method, what) {
        ("GET", "") => write_response(stream, 200, "text/html; charset=utf-8", GUEST_PAGE),
        ("GET", "messages") => {
            let msgs: Vec<Value> = share::transcript_messages(std::path::Path::new(&guest.transcript)).iter().map(|m| json!({ "role": m.role, "text": m.text })).collect();
            let v = json!({ "title": guest.title, "expiresAt": guest.expires_at, "messages": msgs, "waiting": guest.pending.len() });
            write_response(stream, 200, "application/json", &v.to_string());
        }
        ("POST", "send") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_default();
            let text: String = v["text"].as_str().unwrap_or_default().trim().chars().take(share::GUEST_MESSAGE_MAX).collect();
            let author: String = v["author"].as_str().unwrap_or("Guest").trim().chars().take(40).collect();
            if text.is_empty() {
                return write_response(stream, 400, "application/json", r#"{"error":"empty message"}"#);
            }
            let queued = share::update_guests(&hub.data_dir, now, |list| {
                let g = list.iter_mut().find(|g| g.token == guest.token)?;
                (g.pending.len() < share::GUEST_PENDING_MAX).then(|| g.enqueue_message(if author.is_empty() { "Guest".to_string() } else { author }, text))
            });
            match queued {
                Ok(Some(id)) => write_response(stream, 202, "application/json", &json!({ "queued": id }).to_string()),
                Ok(None) => write_response(stream, 429, "application/json", r#"{"error":"too many messages waiting for the host"}"#),
                Err(e) => write_response(stream, 500, "application/json", &json!({ "error": e }).to_string()),
            }
        }
        _ => write_response(stream, 404, "application/json", r#"{"error":"not found"}"#),
    }
}

/// The guest's page: the conversation, live (polled), and a box whose
/// messages the host approves first.
const GUEST_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Korupsi · Guest</title><style>
body{font:15px/1.5 -apple-system,system-ui,sans-serif;max-width:760px;margin:0 auto;padding:16px;background:#111;color:#eee}
h1{font-size:18px}.m{padding:10px 12px;border-radius:10px;margin:8px 0;white-space:pre-wrap;word-wrap:break-word}
.user{background:#24324a}.assistant{background:#1d1d1d;border:1px solid #333}.meta{color:#999;font-size:12px}
form{display:flex;gap:6px;margin-top:16px;position:sticky;bottom:0;background:#111;padding:8px 0}
input,textarea{background:#1d1d1d;color:#eee;border:1px solid #444;border-radius:8px;padding:8px;font:inherit}
textarea{flex:1;height:44px}button{background:#3b82f6;color:#fff;border:0;border-radius:8px;padding:0 14px}
</style></head><body><h1 id="t">…</h1><div class="meta" id="info"></div><div id="log"></div>
<form id="f"><input id="a" placeholder="Your name" size="10"><textarea id="x" placeholder="A message for the host (they approve it first)"></textarea><button>Send</button></form>
<div class="meta" id="s"></div>
<script>
const base=location.pathname.replace(/\/$/,'');let shown=-1;
function esc(s){const d=document.createElement('div');d.textContent=s;return d.innerHTML}
async function poll(){try{const r=await fetch(base+'/messages');if(r.status==410){document.getElementById('info').textContent='This link has expired.';return}
const v=await r.json();document.getElementById('t').textContent=v.title||'Conversation';
document.getElementById('info').textContent='Read-only · until '+new Date(v.expiresAt*1000).toLocaleString()+(v.waiting?' · '+v.waiting+' message(s) waiting for the host':'');
if(v.messages.length!==shown){shown=v.messages.length;const atEnd=innerHeight+scrollY>=document.body.scrollHeight-40;
document.getElementById('log').innerHTML=v.messages.map(m=>'<div class="m '+m.role+'">'+esc(m.text)+'</div>').join('');if(atEnd)scrollTo(0,document.body.scrollHeight)}}catch(e){}
setTimeout(poll,2000)}
document.getElementById('f').onsubmit=async e=>{e.preventDefault();const x=document.getElementById('x');if(!x.value.trim())return;
const r=await fetch(base+'/send',{method:'POST',body:JSON.stringify({author:document.getElementById('a').value,text:x.value})});
document.getElementById('s').textContent=r.ok?'Sent: it shows once the host approves it.':'Not sent ('+r.status+').';if(r.ok)x.value=''};
poll();
</script></body></html>"#;

fn write_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        410 => "Gone",
        429 => "Too Many Requests",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// The web client: sessions, a live chat with streaming
/// replies, tool calls, approvals and Stop, in one self-contained page.
const WEB_UI: &str = include_str!("web_ui.html");

fn render_web_ui(token: &str) -> String {
    // The token is hex; anything else is dropped so it can't leave the string.
    let safe_tok: String = token.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    WEB_UI.replace("__MAKELAR_TOKEN__", &safe_tok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::TurnExecutor;

    struct NoopExec;
    impl TurnExecutor for NoopExec {
        fn execute_turn(
            &self,
            _sid: &str,
            _params: &CreateSessionParams,
            prompt: &str,
            emit: Arc<dyn Fn(&str, Value) + Send + Sync>,
            _approve: Arc<dyn Fn(&str, Value) -> (bool, Option<String>) + Send + Sync>,
        ) -> Result<String, String> {
            emit("delta", json!({ "text": format!("web:{prompt}") }));
            Ok(format!("web:{prompt}"))
        }
    }

    fn http_req(addr: SocketAddr, raw: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect");
        s.write_all(raw.as_bytes()).expect("write");
        let mut buf = String::new();
        let _ = s.read_to_string(&mut buf);
        buf
    }

    #[test]
    fn web_server_enforces_token_and_serves_sessions() {
        let dir = std::env::temp_dir().join(format!("makelar-web-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let hub = DaemonHub::new(dir.clone(), Arc::new(NoopExec)).expect("hub");
        let srv = WebServer::start("127.0.0.1:0", hub.clone()).expect("start web");

        // Unauthenticated request rejected with 401.
        let unauth = http_req(srv.addr, "GET /api/sessions HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(unauth.starts_with("HTTP/1.1 401"));

        // Authenticated GET / returns HTML Web UI.
        let tok = &hub.token;
        let html = http_req(
            srv.addr,
            &format!("GET /?token={tok} HTTP/1.1\r\nHost: localhost\r\n\r\n"),
        );
        assert!(html.starts_with("HTTP/1.1 200"));
        assert!(html.contains("Makelar Daemon"));

        // Authenticated POST /api/sessions creates session.
        let body = r#"{"workspace":".","engine":"api","prompt":"hi web"}"#;
        let created = http_req(
            srv.addr,
            &format!(
                "POST /api/sessions HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {tok}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert!(created.starts_with("HTTP/1.1 201"));
        assert!(created.contains("\"id\":\"ds-"));

        // The web client's live stream carries the deltas; Stop ends the session.
        let sid = created.split("\"id\":\"").nth(1).and_then(|r| r.split('"').next()).unwrap().to_owned();
        let mut live = TcpStream::connect(srv.addr).unwrap();
        live.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        live.write_all(format!("GET /api/sessions/{sid}/stream?token={tok} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).unwrap();
        let mut seen = String::new();
        let mut chunk = [0u8; 4096];
        while !seen.contains("web:hi web") {
            let n = live.read(&mut chunk).expect("stream data within 5 s");
            assert!(n > 0, "stream closed early: {seen}");
            seen.push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
        assert!(seen.starts_with("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream"));
        assert!(seen.contains("\"kind\":\"delta\""));
        drop(live);
        let stopped = http_req(srv.addr, &format!("POST /api/sessions/{sid}/stop HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {tok}\r\nContent-Length: 0\r\n\r\n"));
        assert!(stopped.starts_with("HTTP/1.1 200"), "{stopped}");
        let missing = http_req(srv.addr, &format!("GET /api/sessions/nope/stream?token={tok} HTTP/1.1\r\nHost: localhost\r\n\r\n"));
        assert!(missing.starts_with("HTTP/1.1 404"));

        srv.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
