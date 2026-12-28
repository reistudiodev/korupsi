//! Loopback-only container port forwarding & anti-CSRF browser preview filter.
//!
//! 1. [`LoopbackForwarder`] binds strictly to `127.0.0.1:0` (never `0.0.0.0`) and
//!    relays TCP streams into a container's `127.0.0.1:<container_port>` over
//!    `kiri/docker exec -i` — works even when the container runs with `--network=none`
//!    and never publishes ports to `.kiri.localhost` or LAN!
//! 2. [`PreviewProxyFilter`] runs an HTTP/CONNECT proxy on `127.0.0.1:0` for the
//!    ephemeral isolated Chromium instance (`--proxy-bypass-list=<-loopback>`),
//!    allowing ONLY the forwarded preview port and hard-blocking every other
//!    `127.0.0.1:<other_port>` / `localhost` / LAN / `host.kiri.internal` target.

use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::{IsolationError, Result};
use crate::runtime::{ContainerId, RuntimeProvider};

/// Loopback-only TCP forwarder (`127.0.0.1:<local_port>` → container `127.0.0.1:<container_port>`).
pub struct LoopbackForwarder {
    local_addr: SocketAddr,
    container_port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackForwarder {
    /// Starts forwarding `127.0.0.1:<ephemeral>` into `container_id`'s `container_port`.
    pub fn start(
        provider: RuntimeProvider,
        container_id: ContainerId,
        container_port: u16,
    ) -> Result<Self> {
        // Strictly bind 127.0.0.1 — NEVER 0.0.0.0 or LAN interfaces.
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();

        let handle = thread::Builder::new()
            .name("korupsi-iso-portfwd".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let prov = provider.clone();
                            let cid = container_id.clone();
                            let _ = thread::Builder::new()
                                .name("korupsi-iso-portfwd-conn".into())
                                .spawn(move || {
                                    let _ = relay_to_container(stream, &prov, &cid, container_port);
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            local_addr,
            container_port,
            stop,
            handle: Some(handle),
        })
    }

    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[must_use]
    pub fn local_port(&self) -> u16 {
        self.local_addr.port()
    }

    #[must_use]
    pub fn container_port(&self) -> u16 {
        self.container_port
    }

    #[must_use]
    pub fn preview_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_addr.port())
    }
}

impl Drop for LoopbackForwarder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn relay_to_container(
    mut stream: TcpStream,
    provider: &RuntimeProvider,
    container_id: &ContainerId,
    container_port: u16,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let cmd_script = format!(
        "if command -v socat >/dev/null 2>&1; then exec socat STDIO TCP:127.0.0.1:{container_port}; \
         else exec nc 127.0.0.1 {container_port}; fi"
    );
    let mut child = Command::new(&provider.cli_path)
        .env("DOCKER_HOST", provider.docker_host_uri())
        .args([
            "exec",
            "-i",
            container_id.as_str(),
            "sh",
            "-c",
            &cmd_script,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let mut child_in = child.stdin.take().ok_or_else(|| io::Error::other("missing stdin"))?;
    let mut child_out = child.stdout.take().ok_or_else(|| io::Error::other("missing stdout"))?;
    let mut stream_r = stream.try_clone()?;

    let t = thread::spawn(move || {
        let _ = io::copy(&mut stream_r, &mut child_in);
        let _ = child_in.flush();
        drop(child_in);
    });
    let _ = io::copy(&mut child_out, &mut stream);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = child.kill();
    let _ = child.wait();
    drop(t);
    Ok(())
}

/// Policy enforced by [`PreviewProxyFilter`] for an isolated browser preview.
#[derive(Debug, Clone)]
pub struct PreviewFilterPolicy {
    pub allowed_loopback_ports: Vec<u16>,
    pub allow_public_internet: bool,
}

impl PreviewFilterPolicy {
    /// Strictest default: allow ONLY the single forwarded preview port on loopback.
    #[must_use]
    pub fn single_port(port: u16) -> Self {
        Self {
            allowed_loopback_ports: vec![port],
            allow_public_internet: false,
        }
    }

    /// Returns `Ok(())` only if `(host, port)` is permitted for the isolated browser.
    pub fn check_target(&self, host: &str, port: u16) -> Result<()> {
        let clean = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();

        let is_loopback_name = matches!(clean.as_str(), "127.0.0.1" | "localhost" | "::1");
        if is_loopback_name {
            if self.allowed_loopback_ports.contains(&port) {
                return Ok(());
            }
            return Err(IsolationError::Proxy(format!(
                "blocked cross-port localhost access to `{clean}:{port}` (anti-CSRF)"
            )));
        }

        if clean.ends_with(".localhost")
            || clean.ends_with(".internal")
            || clean.ends_with(".local")
        {
            return Err(IsolationError::Proxy(format!(
                "blocked internal host `{clean}:{port}`"
            )));
        }

        if let Ok(ip) = clean.parse::<IpAddr>() {
            if crate::egress_proxy::is_forbidden_ip(ip) {
                return Err(IsolationError::Proxy(format!(
                    "blocked private/local IP `{ip}:{port}`"
                )));
            }
        }

        if !self.allow_public_internet {
            return Err(IsolationError::Proxy(format!(
                "blocked external preview request to `{clean}:{port}`"
            )));
        }
        Ok(())
    }
}

/// Loopback HTTP proxy passed to isolated Chromium via `--proxy-server` +
/// `--proxy-bypass-list=<-loopback>` to prevent a malicious web app on
/// `127.0.0.1:<preview>` from making CSRF/SSRF requests to other host ports.
pub struct PreviewProxyFilter {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PreviewProxyFilter {
    pub fn start(policy: PreviewFilterPolicy) -> Result<Self> {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let policy = Arc::new(policy);

        let handle = thread::Builder::new()
            .name("korupsi-preview-filter".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let pol = policy.clone();
                            let _ = thread::Builder::new()
                                .name("korupsi-preview-filter-conn".into())
                                .spawn(move || {
                                    let _ = handle_preview_proxy(stream, &pol);
                                });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    #[must_use]
    pub fn proxy_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }
}

impl Drop for PreviewProxyFilter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_preview_proxy(mut client: TcpStream, policy: &PreviewFilterPolicy) -> io::Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(10)))?;

    let mut reader = BufReader::new(client.try_clone()?);
    let mut first_line = String::new();
    if reader.read_line(&mut first_line)? == 0 {
        return Ok(());
    }
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let raw_target = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or("HTTP/1.1").to_owned();

    let mut headers = Vec::new();
    for _ in 0..64 {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        headers.push(line);
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let Ok((host, port)) = crate::egress_proxy::parse_connect_target(first_line.trim()) else {
            let _ = write!(client, "HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n");
            return Ok(());
        };
        if let Err(e) = policy.check_target(&host, port) {
            let _ = write!(
                client,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{e}\n"
            );
            return Ok(());
        }
        let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)) else {
            let _ = write!(client, "HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n");
            return Ok(());
        };
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        client.set_read_timeout(None)?;
        let mut c_r = client.try_clone()?;
        let mut u_w = upstream.try_clone()?;
        let t = thread::spawn(move || {
            let _ = io::copy(&mut c_r, &mut u_w);
        });
        let _ = io::copy(&mut upstream, &mut client);
        let _ = t.join();
        return Ok(());
    }

    // Standard HTTP proxy request: `GET http://127.0.0.1:PORT/path HTTP/1.1`
    let Some((host, port, path)) = parse_http_proxy_url(&raw_target) else {
        let _ = write!(client, "HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n");
        return Ok(());
    };
    if let Err(e) = policy.check_target(&host, port) {
        let _ = write!(
            client,
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{e}\n"
        );
        return Ok(());
    }

    let Ok(mut upstream) = TcpStream::connect((host.as_str(), port)) else {
        let _ = write!(client, "HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n");
        return Ok(());
    };
    write!(upstream, "{method} {path} {version}\r\n")?;
    for h in headers {
        if !h.to_ascii_lowercase().starts_with("proxy-connection:") {
            upstream.write_all(h.as_bytes())?;
        }
    }
    upstream.write_all(b"Connection: close\r\n\r\n")?;
    upstream.flush()?;
    let _ = upstream.shutdown(std::net::Shutdown::Write);
    let _ = io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(std::net::Shutdown::Both);
    Ok(())
}

fn parse_http_proxy_url(raw: &str) -> Option<(String, u16, String)> {
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_owned()),
        None => (rest, "/".to_owned()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h.to_owned(), p.parse::<u16>().ok()?),
        None => (authority.to_owned(), 80),
    };
    Some((host, port, path))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn preview_filter_policy_allows_only_forwarded_port_and_blocks_cross_port_csrf() {
        let pol = PreviewFilterPolicy::single_port(41234);
        assert!(pol.check_target("127.0.0.1", 41234).is_ok());
        assert!(pol.check_target("localhost", 41234).is_ok());

        // Cross-port localhost CSRF / SSRF must be blocked!
        assert!(pol.check_target("127.0.0.1", 5432).is_err());
        assert!(pol.check_target("localhost", 6379).is_err());
        assert!(pol.check_target("::1", 11434).is_err());
        assert!(pol.check_target("host.kiri.internal", 41234).is_err());
        assert!(pol.check_target("web.kiri.localhost", 80).is_err());
        assert!(pol.check_target("192.168.1.10", 80).is_err());
        assert!(pol.check_target("evil.example.com", 443).is_err());
    }

    #[test]
    fn preview_proxy_filter_live_blocks_other_host_port_and_forwards_allowed_port() {
        // Allowed dummy preview server
        let allowed_srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let allowed_port = allowed_srv.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut s, _)) = allowed_srv.accept() {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK");
            }
        });

        // Forbidden secret host service on another localhost port
        let secret_srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let secret_port = secret_srv.local_addr().unwrap().port();
        let secret_hit = Arc::new(AtomicBool::new(false));
        let hit_bg = secret_hit.clone();
        secret_srv.set_nonblocking(true).unwrap();
        thread::spawn(move || {
            for _ in 0..20 {
                if secret_srv.accept().is_ok() {
                    hit_bg.store(true, Ordering::Release);
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        });

        let filter = PreviewProxyFilter::start(PreviewFilterPolicy::single_port(allowed_port)).unwrap();

        // 1. Request to allowed preview port succeeds (200 OK)
        let mut ok_conn = TcpStream::connect(filter.addr()).unwrap();
        write!(
            ok_conn,
            "GET http://127.0.0.1:{allowed_port}/ HTTP/1.1\r\nHost: 127.0.0.1:{allowed_port}\r\n\r\n"
        )
        .unwrap();
        let mut ok_resp = String::new();
        ok_conn.read_to_string(&mut ok_resp).unwrap();
        assert!(ok_resp.starts_with("HTTP/1.1 200"), "got: {ok_resp}");

        // 2. Request to secret host port is blocked with 403 and NEVER touches secret_srv
        let mut bad_conn = TcpStream::connect(filter.addr()).unwrap();
        write!(
            bad_conn,
            "GET http://127.0.0.1:{secret_port}/secret HTTP/1.1\r\nHost: 127.0.0.1:{secret_port}\r\n\r\n"
        )
        .unwrap();
        let mut bad_resp = String::new();
        bad_conn.read_to_string(&mut bad_resp).unwrap();
        assert!(bad_resp.starts_with("HTTP/1.1 403"), "expected 403, got: {bad_resp}");
        assert!(!secret_hit.load(Ordering::Acquire), "secret host service must receive 0 requests");
    }
}
