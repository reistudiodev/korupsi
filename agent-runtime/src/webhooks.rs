//! Dedicated local webhook-only HTTP receiver,
//! shared by Korupsi Bot (`127.0.0.1:8800`)
//! and Makelar Code's task triggers.
//!
//! Security boundaries:
//! - Binds strictly to `127.0.0.1` (never `0.0.0.0`).
//! - Exposes **only** `GET /health` and `POST /hooks/<hook_id>[/<capability_secret>]`.
//! - Recommends `Authorization: Bearer <secret>`; supports capability URL fallback
//!   for senders that cannot configure custom headers.
//! - Stores only a cryptographic hash/verifier of the secret on disk; the plaintext
//!   secret is shown once when created/rotated in the UI and never exposed to bots.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_BODY_BYTES: usize = 64 * 1024;

/// Callback invoked for each incoming `/hooks/<hook_id>` delivery:
/// `(hook_id, presented_secret, content_type, body) -> HttpOutcome`.
pub type WebhookDispatch = Arc<dyn Fn(&str, &str, &str, &str) -> WebhookReply + Send + Sync>;

/// One delivery with everything a receiver may check: its headers (names
/// lowercased; GitHub's `x-hub-signature-256`, `x-github-event`,
/// `x-github-delivery`) and the body's exact bytes, which an HMAC is over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookRequest {
    pub hook_id: String,
    /// The Bearer token, else the capability URL's secret; empty if none.
    pub presented_secret: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl WebhookRequest {
    /// The first header named `name` (any case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or_default()
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// As [`WebhookDispatch`], given the whole [`WebhookRequest`].
pub type WebhookRequestDispatch = Arc<dyn Fn(&WebhookRequest) -> WebhookReply + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookReply {
    pub status: u16,
    pub json_body: String,
}

impl WebhookReply {
    pub fn accepted(json_body: impl Into<String>) -> Self {
        Self { status: 202, json_body: json_body.into() }
    }
    pub fn unauthorized() -> Self {
        Self { status: 401, json_body: r#"{"ok":false,"error":"unauthorized"}"#.into() }
    }
    pub fn not_found() -> Self {
        Self { status: 404, json_body: r#"{"ok":false,"error":"not_found"}"#.into() }
    }
    /// Received and deliberately not acted on (filtered out, a duplicate).
    pub fn ignored(reason: &str) -> Self {
        Self { status: 200, json_body: serde_json::json!({ "ok": true, "ignored": reason }).to_string() }
    }
}

pub struct WebhookServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl Drop for WebhookServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

impl WebhookServer {
    /// Starts the loopback webhook receiver on `port` (`0` picks an ephemeral port for tests).
    pub fn start(port: u16, dispatch: WebhookDispatch) -> Result<Self, String> {
        Self::start_with_requests(
            port,
            Arc::new(move |req: &WebhookRequest| dispatch(&req.hook_id, &req.presented_secret, req.content_type(), &req.body_text())),
        )
    }

    /// As [`Self::start`], handing the dispatcher each whole request.
    pub fn start_with_requests(port: u16, dispatch: WebhookRequestDispatch) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|e| format!("Webhook port 127.0.0.1:{port} unavailable: {e}"))?;
        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if stop_flag.load(Ordering::Relaxed) {
                            break;
                        }
                        let dispatch = Arc::clone(&dispatch);
                        std::thread::spawn(move || {
                            let _ = handle_connection(stream, &dispatch);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            }
        });

        Ok(Self { port: actual_port, stop })
    }
}

/// The port environment variable `var` names, else `configured`.
pub fn port_from_env(var: &str, configured: u16) -> u16 {
    std::env::var(var).ok().and_then(|s| s.trim().parse::<u16>().ok()).unwrap_or(configured)
}

/// Generates `(hook_id, plaintext_secret, secret_verifier)`.
pub fn generate_credentials() -> (String, String, String) {
    let id = format!("wh_{}", random_hex(12));
    let secret = format!("whsec_{}", random_hex(24));
    let verifier = hash_secret(&secret);
    (id, secret, verifier)
}

/// Formats a one-time copyable snippet shown in the UI after creating/rotating a webhook.
pub fn format_secret_banner(port: u16, hook_id: &str, secret: &str) -> String {
    format!(
        "URL: http://127.0.0.1:{port}/hooks/{hook_id}\n\
         Authorization: Bearer {secret}\n\
         Capability URL (no header): http://127.0.0.1:{port}/hooks/{hook_id}/{secret}"
    )
}

/// Keyed multi-round SipHash/FNV-style 256-bit verifier + constant-time check
/// with zero external crate bloat.
pub fn hash_secret(secret: &str) -> String {
    const SEEDS: [u64; 4] = [
        0x736f_6d65_7073_6575,
        0x646f_7261_6e64_6f6d,
        0x6c79_6765_6e65_7261,
        0x7465_6462_7974_6573,
    ];
    let mut state = SEEDS;
    for (i, &b) in secret.as_bytes().iter().enumerate() {
        let lane = i & 3;
        state[lane] ^= u64::from(b).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for _ in 0..4 {
            state[0] = state[0].wrapping_add(state[1]).rotate_left(13);
            state[2] = state[2].wrapping_add(state[3]).rotate_left(16);
            state[1] ^= state[0];
            state[3] ^= state[2];
            state[0] = state[0].rotate_left(32);
        }
    }
    for _ in 0..8 {
        state[0] = state[0].wrapping_add(state[3]).rotate_left(17);
        state[2] = state[2].wrapping_add(state[1]).rotate_left(21);
        state[1] ^= state[2];
        state[3] ^= state[0];
    }
    format!("{:016x}{:016x}{:016x}{:016x}", state[0], state[1], state[2], state[3])
}

pub fn verify_secret(presented: &str, expected_hash: &str) -> bool {
    if presented.is_empty() || expected_hash.is_empty() {
        return false;
    }
    let actual = hash_secret(presented);
    if actual.len() != expected_hash.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in actual.as_bytes().iter().zip(expected_hash.as_bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn random_hex(byte_len: usize) -> String {
    let mut bytes = vec![0u8; byte_len];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut bytes).is_ok() {
            return bytes.iter().map(|b| format!("{b:02x}")).collect();
        }
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut s = nanos ^ ((std::process::id() as u128) << 48) ^ 0x517c_c1b7_2722_0a95;
    for b in &mut bytes {
        s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        *b = (s >> 56) as u8;
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// HMAC-SHA256 of `body` under `key`, lowercase hex (RFC 2104).
pub fn hmac_sha256_hex(key: &[u8], body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        k[..digest.len()].copy_from_slice(&digest);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.iter().map(|b| b ^ 0x36).collect::<Vec<u8>>());
    inner.update(body);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.iter().map(|b| b ^ 0x5c).collect::<Vec<u8>>());
    outer.update(&inner[..]);
    outer.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `signature` (GitHub's `X-Hub-Signature-256`: `sha256=<hex>`)
/// is `body` signed with `secret`. Constant time over the hex.
pub fn verify_github_signature(secret: &str, body: &[u8], signature: &str) -> bool {
    let Some(hex) = signature.trim().strip_prefix("sha256=") else { return false };
    if secret.is_empty() {
        return false;
    }
    let expected = hmac_sha256_hex(secret.as_bytes(), body);
    let hex = hex.to_ascii_lowercase();
    if hex.len() != expected.len() {
        return false;
    }
    hex.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn handle_connection(mut stream: TcpStream, dispatch: &WebhookRequestDispatch) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() > 16 * 1024 {
            return write_http(&mut stream, 431, r#"{"ok":false,"error":"headers_too_large"}"#);
        }
    };

    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or_default();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let raw_path = parts.next().unwrap_or_default();
    let path = raw_path.split('?').next().unwrap_or(raw_path);

    let mut content_len = 0usize;
    let mut bearer = String::new();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => content_len = val.parse::<usize>().unwrap_or(0).min(MAX_BODY_BYTES),
                "authorization" => {
                    if let Some(tok) = val.strip_prefix("Bearer ").or_else(|| val.strip_prefix("bearer ")) {
                        bearer = tok.trim().to_string();
                    }
                    // Never handed on: it is the secret.
                    continue;
                }
                _ => {}
            }
            if headers.len() < 64 {
                headers.push((key, val.to_string()));
            }
        }
    }

    if method == "GET" && path == "/health" {
        return write_http(&mut stream, 200, r#"{"ok":true}"#);
    }

    let Some(rest) = path.strip_prefix("/hooks/") else {
        return write_http(&mut stream, 404, r#"{"ok":false,"error":"not_found"}"#);
    };
    if method != "POST" {
        return write_http(&mut stream, 405, r#"{"ok":false,"error":"method_not_allowed"}"#);
    }

    let (hook_id, url_secret) = match rest.trim_matches('/').split_once('/') {
        Some((id, sec)) => (id.trim(), sec.trim()),
        None => (rest.trim_matches('/'), ""),
    };
    if hook_id.is_empty() {
        return write_http(&mut stream, 404, r#"{"ok":false,"error":"not_found"}"#);
    }

    let body_start = header_end + 4;
    while buf.len() < body_start + content_len && buf.len() < body_start + MAX_BODY_BYTES {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let end = (body_start + content_len).min(buf.len());
    let body = if body_start <= end { buf[body_start..end].to_vec() } else { Vec::new() };

    let presented = if !bearer.is_empty() { bearer } else { url_secret.to_string() };
    let request = WebhookRequest { hook_id: hook_id.to_string(), presented_secret: presented, headers, body };
    let reply = dispatch(&request);
    write_http(&mut stream, reply.status, &reply.json_body)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn write_http(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_call(port: u16, raw_req: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(raw_req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn exposes_only_health_and_authenticated_hooks() {
        let (hook_id, secret, verifier) = generate_credentials();
        let expected_id = hook_id.clone();
        let expected_verifier = verifier.clone();
        let srv = WebhookServer::start(
            0,
            Arc::new(move |id, sec, _ct, body| {
                if id != expected_id || !verify_secret(sec, &expected_verifier) {
                    return WebhookReply::unauthorized();
                }
                WebhookReply::accepted(format!(r#"{{"ok":true,"len":{}}}"#, body.len()))
            }),
        )
        .unwrap();

        let health = http_call(srv.port, "GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");

        // Arbitrary API paths are strictly 404.
        let other = http_call(srv.port, "GET /api/bots HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(other.starts_with("HTTP/1.1 404"), "{other}");

        // Wrong secret rejected.
        let bad = http_call(
            srv.port,
            &format!("POST /hooks/{hook_id} HTTP/1.1\r\nAuthorization: Bearer wrong\r\nContent-Length: 2\r\n\r\n{{}}"),
        );
        assert!(bad.starts_with("HTTP/1.1 401"), "{bad}");

        // Bearer auth accepted.
        let good = http_call(
            srv.port,
            &format!("POST /hooks/{hook_id} HTTP/1.1\r\nAuthorization: Bearer {secret}\r\nContent-Length: 11\r\n\r\n{{\"ev\":\"ok\"}}"),
        );
        assert!(good.starts_with("HTTP/1.1 202"), "{good}");
        assert!(good.contains(r#""len":11"#), "{good}");

        // Capability URL fallback accepted.
        let cap = http_call(
            srv.port,
            &format!("POST /hooks/{hook_id}/{secret} HTTP/1.1\r\nContent-Length: 4\r\n\r\nping"),
        );
        assert!(cap.starts_with("HTTP/1.1 202"), "{cap}");
    }

    #[test]
    fn hmac_matches_rfc_4231_and_github_signatures_verify() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // GitHub's documented example.
        let sig = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert!(verify_github_signature("It's a Secret to Everybody", b"Hello, World!", sig));
        assert!(!verify_github_signature("wrong", b"Hello, World!", sig));
        assert!(!verify_github_signature("It's a Secret to Everybody", b"Hello, World!", "sha1=abc"));
    }

    #[test]
    fn requests_carry_headers_and_raw_body_but_not_the_bearer() {
        let seen = Arc::new(std::sync::Mutex::new(None::<WebhookRequest>));
        let keep = Arc::clone(&seen);
        let srv = WebhookServer::start_with_requests(
            0,
            Arc::new(move |req: &WebhookRequest| {
                *keep.lock().unwrap() = Some(req.clone());
                WebhookReply::accepted("{}")
            }),
        )
        .unwrap();
        let resp = http_call(
            srv.port,
            "POST /hooks/wh_1 HTTP/1.1\r\nAuthorization: Bearer s3\r\nX-GitHub-Event: push\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}",
        );
        assert!(resp.starts_with("HTTP/1.1 202"), "{resp}");
        let req = seen.lock().unwrap().clone().unwrap();
        assert_eq!((req.hook_id.as_str(), req.presented_secret.as_str()), ("wh_1", "s3"));
        assert_eq!(req.header("X-GitHub-Event"), Some("push"));
        assert_eq!(req.content_type(), "application/json");
        assert!(req.header("authorization").is_none());
        assert_eq!(req.body, b"{}");
    }
}
