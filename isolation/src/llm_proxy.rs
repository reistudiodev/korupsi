//! Host-side Credential-Injecting LLM Proxy over Unix Domain Socket.
//!
//! Keeps real API keys strictly in host memory while a CLI agent running inside
//! an isolated container only sees a disposable `session_dummy_token` and a
//! local UDS bridge. Enforces:
//! - Session dummy-token authentication (`401` on mismatch).
//! - HTTP `POST` + explicit API path allowlist (`403` on non-allowlisted paths).
//! - Per-minute rate limiter (`429 Too Many Requests`).
//! - Hard session budget cap in USD (`402 Payment Required`) to defeat wallet drain.
//! - Real auth header injection + stripping of container-supplied auth/host headers.
//! - Full teardown removing the UDS socket file on [`Drop`].

use korupsi_sync::LockExt;
use std::collections::VecDeque;
#[cfg(unix)]
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(not(unix))]
use crate::error::IsolationError;
use crate::error::Result;

/// Default allowlisted LLM API endpoints (never allows admin/billing/key-listing APIs).
pub const DEFAULT_LLM_PATH_PREFIXES: &[&str] = &[
    "/v1/messages",
    "/v1/responses",
    "/v1/chat/completions",
];

/// Configuration for one per-session host LLM proxy.
#[derive(Debug, Clone)]
pub struct LlmProxyConfig {
    pub upstream_host: String,
    pub upstream_port: u16,
    /// Header injected upstream (e.g. `"x-api-key"` or `"authorization"`).
    pub auth_header_name: String,
    /// Real secret value held ONLY on the host (never enters container).
    pub real_auth_value: String,
    /// Disposable token given to the container process.
    pub session_dummy_token: String,
    pub allowed_path_prefixes: Vec<String>,
    pub max_requests_per_minute: u32,
    pub max_budget_usd: f64,
    pub estimated_cost_per_request_usd: f64,
}

impl LlmProxyConfig {
    /// Creates an Anthropic-compatible proxy config with safe defaults ($5.00 cap, 30 RPM).
    #[must_use]
    pub fn anthropic(real_api_key: String, session_dummy_token: String) -> Self {
        Self {
            upstream_host: "api.anthropic.com".into(),
            upstream_port: 443,
            auth_header_name: "x-api-key".into(),
            real_auth_value: real_api_key,
            session_dummy_token,
            allowed_path_prefixes: DEFAULT_LLM_PATH_PREFIXES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            max_requests_per_minute: 30,
            max_budget_usd: 5.0,
            estimated_cost_per_request_usd: 0.05,
        }
    }

    /// Creates an OpenAI-compatible proxy config with safe defaults ($5.00 cap, 30 RPM).
    #[must_use]
    pub fn openai(real_api_key: String, session_dummy_token: String) -> Self {
        Self {
            upstream_host: "api.openai.com".into(),
            upstream_port: 443,
            auth_header_name: "authorization".into(),
            real_auth_value: format!("Bearer {real_api_key}"),
            session_dummy_token,
            allowed_path_prefixes: DEFAULT_LLM_PATH_PREFIXES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            max_requests_per_minute: 30,
            max_budget_usd: 5.0,
            estimated_cost_per_request_usd: 0.05,
        }
    }
}

/// One audited request decision recorded by [`LlmProxyGuard`].
#[derive(Debug, Clone, PartialEq)]
pub struct LlmAuditEntry {
    pub method: String,
    pub path: String,
    pub status_code: u16,
    pub reason: String,
}

/// Decision returned by [`LlmProxyGuard::validate_and_rewrite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyDecision {
    Forward {
        rewritten_head: String,
        upstream_url: String,
        upstream_headers: Vec<(String, String)>,
    },
    Reject {
        status_code: u16,
        status_text: &'static str,
        reason: String,
    },
}

/// Thread-safe policy, rate-limiter, budget enforcer, and header rewriter.
pub struct LlmProxyGuard {
    config: LlmProxyConfig,
    state: Mutex<GuardState>,
}

struct GuardState {
    window: VecDeque<Instant>,
    spent_usd: f64,
    audit: Vec<LlmAuditEntry>,
}

impl LlmProxyGuard {
    #[must_use]
    pub fn new(config: LlmProxyConfig) -> Self {
        Self {
            config,
            state: Mutex::new(GuardState {
                window: VecDeque::new(),
                spent_usd: 0.0,
                audit: Vec::new(),
            }),
        }
    }

    /// Returns a snapshot of recorded audit entries.
    #[must_use]
    pub fn audit_log(&self) -> Vec<LlmAuditEntry> {
        self.state.locked().audit.clone()
    }

    /// Returns cumulative estimated spend for this session.
    #[must_use]
    pub fn spent_usd(&self) -> f64 {
        self.state.locked().spent_usd
    }

    /// Validates an incoming HTTP request from the container and rewrites its
    /// headers by stripping container auth/host headers and injecting the real
    /// host secret.
    pub fn validate_and_rewrite(
        &self,
        method: &str,
        path: &str,
        headers: &[(String, String)],
    ) -> ProxyDecision {
        let mut st = self.state.locked();
        let record = |st: &mut GuardState, code: u16, reason: &str| {
            st.audit.push(LlmAuditEntry {
                method: method.to_owned(),
                path: path.to_owned(),
                status_code: code,
                reason: reason.to_owned(),
            });
        };

        // 1. Verify container presented the disposable session token.
        let token_ok = headers.iter().any(|(k, v)| {
            (k.eq_ignore_ascii_case("x-api-key") && v.trim() == self.config.session_dummy_token)
                || (k.eq_ignore_ascii_case("authorization")
                    && v.trim() == format!("Bearer {}", self.config.session_dummy_token))
        });
        if !token_ok {
            record(&mut st, 401, "invalid or missing session dummy token");
            return ProxyDecision::Reject {
                status_code: 401,
                status_text: "Unauthorized",
                reason: "invalid session proxy token".into(),
            };
        }

        // 2. Method & path allowlist (prevent admin/billing/SSRF calls).
        if !method.eq_ignore_ascii_case("POST") {
            record(&mut st, 403, "non-POST method blocked");
            return ProxyDecision::Reject {
                status_code: 403,
                status_text: "Forbidden",
                reason: "only POST inference requests are permitted".into(),
            };
        }
        let clean_path = path.split('?').next().unwrap_or(path);
        let path_ok = clean_path.starts_with('/')
            && !clean_path.contains("..")
            && self
                .config
                .allowed_path_prefixes
                .iter()
                .any(|p| clean_path == p || clean_path.starts_with(&format!("{p}/")));
        if !path_ok {
            record(&mut st, 403, "path not in LLM allowlist");
            return ProxyDecision::Reject {
                status_code: 403,
                status_text: "Forbidden",
                reason: format!("endpoint `{clean_path}` is not allowlisted"),
            };
        }

        // 3. Sliding 60-second RPM rate limiter.
        let now = Instant::now();
        while st
            .window
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
        {
            st.window.pop_front();
        }
        if st.window.len() as u32 >= self.config.max_requests_per_minute {
            record(&mut st, 429, "RPM rate limit exceeded");
            return ProxyDecision::Reject {
                status_code: 429,
                status_text: "Too Many Requests",
                reason: "isolation proxy rate limit exceeded".into(),
            };
        }

        // 4. Hard USD session budget cap (anti wallet-drain).
        let next_spend = st.spent_usd + self.config.estimated_cost_per_request_usd;
        if next_spend > self.config.max_budget_usd + f64::EPSILON {
            record(&mut st, 402, "session USD budget cap exceeded");
            return ProxyDecision::Reject {
                status_code: 402,
                status_text: "Payment Required",
                reason: format!(
                    "isolation session budget cap (${:.2}) exceeded",
                    self.config.max_budget_usd
                ),
            };
        }

        st.window.push_back(now);
        st.spent_usd = next_spend;
        record(&mut st, 200, "allowed");

        // 5. Rewrite headers: strip container auth/host/hop-by-hop, inject real secret.
        let mut upstream_headers = vec![(
            self.config.auth_header_name.clone(),
            self.config.real_auth_value.clone(),
        )];
        let mut head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{}: {}\r\n",
            self.config.upstream_host, self.config.auth_header_name, self.config.real_auth_value
        );
        for (k, v) in headers {
            let lower = k.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "authorization"
                    | "x-api-key"
                    | "proxy-authorization"
                    | "proxy-connection"
                    | "connection"
                    | "content-length"
            ) {
                continue;
            }
            upstream_headers.push((k.clone(), v.clone()));
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        head.push_str("Connection: close\r\n\r\n");
        let upstream_url = if self.config.upstream_port == 443 {
            format!("https://{}{path}", self.config.upstream_host)
        } else {
            format!("https://{}:{}{path}", self.config.upstream_host, self.config.upstream_port)
        };
        ProxyDecision::Forward {
            rewritten_head: head,
            upstream_url,
            upstream_headers,
        }
    }
}

/// Running host-side UDS LLM proxy listener. Dropping tears down the thread
/// and deletes the socket file so credentials are never reachable after close.
pub struct LlmProxy {
    socket_path: PathBuf,
    guard: Arc<LlmProxyGuard>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LlmProxy {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn guard(&self) -> &Arc<LlmProxyGuard> {
        &self.guard
    }

    #[cfg(unix)]
    pub fn start(socket_path: PathBuf, config: LlmProxyConfig) -> Result<Self> {
        use std::os::unix::net::UnixListener;

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let guard = Arc::new(LlmProxyGuard::new(config));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let guard_bg = guard.clone();

        let handle = thread::Builder::new()
            .name("korupsi-llm-proxy".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let g = guard_bg.clone();
                            let _ = thread::Builder::new()
                                .name("korupsi-llm-conn".into())
                                .spawn(move || {
                                    let _ = handle_uds_llm_request(stream, &g);
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            socket_path,
            guard,
            stop,
            handle: Some(handle),
        })
    }

    #[cfg(not(unix))]
    pub fn start(socket_path: PathBuf, _config: LlmProxyConfig) -> Result<Self> {
        Err(IsolationError::Proxy(format!(
            "UDS LLM proxy is not supported on non-Unix hosts ({})",
            socket_path.display()
        )))
    }
}

impl Drop for LlmProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
fn handle_uds_llm_request(
    mut client: std::os::unix::net::UnixStream,
    guard: &LlmProxyGuard,
) -> io::Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(15)))?;

    let mut reader = BufReader::new(client.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    for _ in 0..64 {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.trim_end_matches(['\r', '\n']).split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().unwrap_or(0).min(16 * 1024 * 1024);
            }
            headers.push((key, val));
        }
    }

    match guard.validate_and_rewrite(&method, &path, &headers) {
        ProxyDecision::Reject {
            status_code,
            status_text,
            reason,
        } => {
            write!(
                client,
                "HTTP/1.1 {status_code} {status_text}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{{\"error\":\"{reason}\"}}\n"
            )?;
            Ok(())
        }
        ProxyDecision::Forward {
            upstream_url,
            upstream_headers,
            ..
        } => {
            let mut body = vec![0u8; content_length];
            if content_length > 0 {
                reader.read_exact(&mut body)?;
            }
            // Forward over HTTPS using `curl --proto =https -K -` so the real
            // API key is passed via stdin config and NEVER appears in `ps` argv.
            match forward_https_via_curl(&upstream_url, &upstream_headers, &body) {
                Ok(raw_http_response) => {
                    client.write_all(&raw_http_response)?;
                    client.flush()?;
                    Ok(())
                }
                Err(e) => {
                    write!(
                        client,
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{{\"error\":\"upstream TLS forward failed: {e}\"}}\n"
                    )?;
                    Ok(())
                }
            }
        }
    }
}

#[cfg(unix)]
fn forward_https_via_curl(
    upstream_url: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> io::Result<Vec<u8>> {
    use std::process::{Command, Stdio};

    let sid = crate::policy::generate_session_id();
    let body_path = std::env::temp_dir().join(format!("kiso-llm-body-{sid}.bin"));
    std::fs::write(&body_path, body)?;
    struct BodyGuard(PathBuf);
    impl Drop for BodyGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _body_guard = BodyGuard(body_path.clone());

    // Pass URL, headers (including real API key), and body path via stdin `-K -`
    // so zero secrets ever appear in process command-line arguments.
    let mut cfg_stdin = String::new();
    cfg_stdin.push_str(&format!("url = \"{}\"\n", escape_curl_cfg(upstream_url)));
    cfg_stdin.push_str("request = \"POST\"\n");
    for (k, v) in headers {
        cfg_stdin.push_str(&format!(
            "header = \"{}: {}\"\n",
            escape_curl_cfg(k),
            escape_curl_cfg(v)
        ));
    }
    cfg_stdin.push_str(&format!(
        "data-binary = \"@{}\"\n",
        escape_curl_cfg(&body_path.to_string_lossy())
    ));

    let mut child = Command::new("curl")
        .args([
            "--proto",
            "=https",
            "--http1.1",
            "--silent",
            "--show-error",
            "--include",
            "--max-time",
            "120",
            "--config",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(cfg_stdin.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    Ok(out.stdout)
}

#[cfg(unix)]
fn escape_curl_cfg(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_real_secret_strips_dummy_and_blocks_non_allowlisted_paths() {
        let cfg = LlmProxyConfig::anthropic(
            "sk-ant-REAL-SECRET-KEY".into(),
            "korupsi-session-dummy-123".into(),
        );
        let guard = LlmProxyGuard::new(cfg);

        // Wrong token -> 401
        let unauth = guard.validate_and_rewrite(
            "POST",
            "/v1/messages",
            &[("x-api-key".into(), "wrong".into())],
        );
        assert!(matches!(unauth, ProxyDecision::Reject { status_code: 401, .. }));

        // Non-allowlisted admin/billing path -> 403
        let admin = guard.validate_and_rewrite(
            "POST",
            "/v1/organization/api_keys",
            &[("x-api-key".into(), "korupsi-session-dummy-123".into())],
        );
        assert!(matches!(admin, ProxyDecision::Reject { status_code: 403, .. }));

        // Valid inference request -> Forward with real key injected and dummy stripped
        let ok = guard.validate_and_rewrite(
            "POST",
            "/v1/messages",
            &[
                ("Host".into(), "127.0.0.1:18080".into()),
                ("x-api-key".into(), "korupsi-session-dummy-123".into()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ],
        );
        match ok {
            ProxyDecision::Forward { rewritten_head, .. } => {
                assert!(rewritten_head.contains("Host: api.anthropic.com\r\n"));
                assert!(rewritten_head.contains("x-api-key: sk-ant-REAL-SECRET-KEY\r\n"));
                assert!(!rewritten_head.contains("korupsi-session-dummy-123"));
                assert!(rewritten_head.contains("anthropic-version: 2023-06-01\r\n"));
            }
            other => panic!("expected Forward, got {other:?}"),
        }
    }

    #[test]
    fn enforces_rate_limit_and_usd_budget_cap() {
        let mut cfg = LlmProxyConfig::anthropic("sk-ant-real".into(), "dummy".into());
        cfg.max_requests_per_minute = 10;
        cfg.max_budget_usd = 0.10;
        cfg.estimated_cost_per_request_usd = 0.05;
        let guard = LlmProxyGuard::new(cfg);
        let hdrs = vec![("x-api-key".into(), "dummy".into())];

        assert!(matches!(
            guard.validate_and_rewrite("POST", "/v1/messages", &hdrs),
            ProxyDecision::Forward { .. }
        ));
        assert!(matches!(
            guard.validate_and_rewrite("POST", "/v1/messages", &hdrs),
            ProxyDecision::Forward { .. }
        ));
        // 3rd request exceeds $0.10 cap -> 402 Payment Required
        assert!(matches!(
            guard.validate_and_rewrite("POST", "/v1/messages", &hdrs),
            ProxyDecision::Reject { status_code: 402, .. }
        ));

        // Rate limit check (RPM = 2)
        let mut rpm_cfg = LlmProxyConfig::anthropic("sk-ant-real".into(), "dummy".into());
        rpm_cfg.max_requests_per_minute = 2;
        rpm_cfg.max_budget_usd = 100.0;
        let rpm_guard = LlmProxyGuard::new(rpm_cfg);
        assert!(matches!(rpm_guard.validate_and_rewrite("POST", "/v1/messages", &hdrs), ProxyDecision::Forward { .. }));
        assert!(matches!(rpm_guard.validate_and_rewrite("POST", "/v1/messages", &hdrs), ProxyDecision::Forward { .. }));
        assert!(matches!(
            rpm_guard.validate_and_rewrite("POST", "/v1/messages", &hdrs),
            ProxyDecision::Reject { status_code: 429, .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn uds_llm_proxy_rejects_unauth_and_cleans_up_socket_on_drop() {
        use std::os::unix::net::UnixStream;

        let sock = PathBuf::from(format!("/tmp/kiso-llm-{}.sock", std::process::id()));
        let cfg = LlmProxyConfig::anthropic("sk-ant-real".into(), "dummy-tok".into());
        {
            let _proxy = LlmProxy::start(sock.clone(), cfg).unwrap();
            assert!(sock.exists());

            let mut s = UnixStream::connect(&sock).unwrap();
            write!(s, "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\nx-api-key: bad\r\n\r\n").unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 401"), "expected 401, got: {resp}");
        }
        assert!(!sock.exists(), "UDS socket must be removed on proxy teardown");
    }
}
