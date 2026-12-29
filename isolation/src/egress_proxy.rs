//! Host-side HTTP CONNECT egress proxy over a Unix Domain Socket.
//!
//! Used by [`crate::NetworkProfile::RegistryOnly`] while the container runs
//! with `--network=none`. Enforces:
//! - Strict domain allowlist (npm, crates.io, PyPI, Go proxy, GitHub).
//! - Hard blocklist for `host.kiri.internal`, `host.docker.internal`,
//!   `gateway.docker.internal`, `*.localhost`, and raw IP literals.
//! - Post-DNS-resolution IP filtering blocking RFC1918, loopback, link-local,
//!   CGNAT, multicast, and IPv4-mapped IPv6 (`::ffff:127.0.0.1`) to defeat
//!   DNS rebinding attacks.

#[cfg(unix)]
use std::io::{self, BufRead, BufReader, Write};
#[cfg(unix)]
use std::net::TcpStream;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(unix)]
use std::thread;
use std::thread::JoinHandle;
#[cfg(unix)]
use std::time::Duration;

use crate::error::{IsolationError, Result};

/// Allowed destination ports for registry HTTP/HTTPS CONNECT tunnels.
const ALLOWED_PORTS: &[u16] = &[80, 443];

/// Explicitly forbidden hostnames regardless of allowlist configuration.
const FORBIDDEN_HOSTS: &[&str] = &[
    "localhost",
    "localhost.localdomain",
    "host.kiri.internal",
    "host.docker.internal",
    "gateway.docker.internal",
    "metadata.google.internal",
    "metadata",
];

/// Domain & IP egress validation policy.
#[derive(Debug, Clone)]
pub struct EgressPolicy {
    allowlist: Vec<String>,
}

impl EgressPolicy {
    #[must_use]
    pub fn new(domains: &[String]) -> Self {
        let allowlist = domains
            .iter()
            .map(|d| d.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        Self { allowlist }
    }

    /// Validates `host` and `port` against the blocklist and domain allowlist.
    pub fn check_host_port(&self, host: &str, port: u16) -> Result<()> {
        if !ALLOWED_PORTS.contains(&port) {
            return Err(IsolationError::Proxy(format!(
                "port {port} is not allowed (only 80/443)"
            )));
        }
        let clean = normalize_host(host);
        if let Some(why) = forbidden_reason(&clean) {
            return Err(IsolationError::Proxy(why));
        }
        if !self.allows(&clean) {
            return Err(IsolationError::Proxy(format!(
                "host `{clean}` is not in registry allowlist"
            )));
        }
        Ok(())
    }

    /// Whether `clean` (see [`normalize_host`]) is a listed domain or under one.
    #[must_use]
    pub fn allows(&self, clean: &str) -> bool {
        self.allowlist
            .iter()
            .any(|rule| clean == rule || clean.ends_with(&format!(".{rule}")))
    }

    /// Resolves `(host, port)` and validates EVERY resolved IP address before
    /// returning safe public [`SocketAddr`] targets (defeats DNS rebinding).
    pub fn resolve_validated(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        self.check_host_port(host, port)?;
        resolve_public(host, port)
    }
}

/// `host` as rules compare it: lower case, no brackets or trailing dot.
#[must_use]
pub fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Why `clean` (see [`normalize_host`]) may never be reached, whatever the
/// user allows: empty, a raw IP (it would skip every domain rule), or the
/// host Mac, the LAN or cloud metadata by name.
#[must_use]
pub fn forbidden_reason(clean: &str) -> Option<String> {
    if clean.is_empty() {
        return Some("empty target host".into());
    }
    if clean.parse::<IpAddr>().is_ok() {
        return Some(format!("raw IP literal `{clean}` is forbidden"));
    }
    if FORBIDDEN_HOSTS.contains(&clean)
        || clean.ends_with(".localhost")
        || clean.ends_with(".local")
        || clean.ends_with(".internal")
    {
        return Some(format!("forbidden host `{clean}`"));
    }
    None
}

/// Resolves `(host, port)` and refuses it when ANY address is private,
/// loopback or link-local (DNS rebinding onto the Mac or the LAN).
pub fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| IsolationError::Proxy(format!("DNS resolve `{host}`: {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(IsolationError::Proxy(format!(
            "DNS returned zero addresses for `{host}`"
        )));
    }
    for addr in &addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err(IsolationError::Proxy(format!(
                "DNS rebinding blocked: `{host}` resolved to forbidden IP {}",
                addr.ip()
            )));
        }
    }
    Ok(addrs)
}

/// Returns `true` if `ip` is loopback, private (RFC1918/ULA), link-local
/// (including cloud metadata 169.254.169.254), CGNAT, unspecified, broadcast,
/// multicast, or an IPv4-mapped IPv6 address targeting any of the above.
#[must_use]
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64.0.0/10
        || o[0] == 0 // "this network" 0.0.0.0/8
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || o[0] >= 240 // reserved
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segs[0] & 0xfe00) == 0xfc00 // Unique Local fc00::/7
        || (segs[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfec0 // Deprecated site-local fec0::/10
}

/// Parses an HTTP `CONNECT host:port HTTP/1.1` request line.
pub fn parse_connect_target(request_line: &str) -> Result<(String, u16)> {
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    if !method.eq_ignore_ascii_case("CONNECT") || target.is_empty() {
        return Err(IsolationError::Proxy(
            "only HTTP CONNECT method is supported".into(),
        ));
    }
    let (host, port_str) = target
        .rsplit_once(':')
        .ok_or_else(|| IsolationError::Proxy(format!("missing port in `{target}`")))?;
    let port = port_str
        .parse::<u16>()
        .map_err(|_| IsolationError::Proxy(format!("invalid port `{port_str}`")))?;
    Ok((host.to_owned(), port))
}

/// Running host-side UDS HTTP CONNECT proxy. Stopping or dropping it tears
/// down the listener and removes the socket file.
pub struct EgressProxy {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EgressProxy {
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[cfg(unix)]
    pub fn start(socket_path: PathBuf, policy: EgressPolicy) -> Result<Self> {
        use std::os::unix::net::UnixListener;

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let policy = Arc::new(policy);

        let handle = thread::Builder::new()
            .name("korupsi-egress-proxy".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let pol = policy.clone();
                            let _ = thread::Builder::new()
                                .name("korupsi-egress-conn".into())
                                .spawn(move || {
                                    let _ = handle_unix_client(stream, &pol);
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
            stop,
            handle: Some(handle),
        })
    }

    #[cfg(not(unix))]
    pub fn start(socket_path: PathBuf, _policy: EgressPolicy) -> Result<Self> {
        Err(IsolationError::Proxy(format!(
            "UDS egress proxy is not yet supported on non-Unix hosts ({})",
            socket_path.display()
        )))
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
fn handle_unix_client(mut client: std::os::unix::net::UnixStream, policy: &EgressPolicy) -> io::Result<()> {
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(Duration::from_secs(15)))?;

    let mut reader = BufReader::new(client.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(());
    }
    // Drain remaining request headers up to empty line (bounded to 64 headers).
    for _ in 0..64 {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }

    let (host, port) = match parse_connect_target(request_line.trim()) {
        Ok(v) => v,
        Err(e) => {
            let _ = write!(
                client,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{e}\n"
            );
            return Ok(());
        }
    };

    let addrs = match policy.resolve_validated(&host, port) {
        Ok(a) => a,
        Err(e) => {
            let _ = write!(
                client,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n{e}\n"
            );
            return Ok(());
        }
    };

    let mut upstream = None;
    for addr in addrs {
        if let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(10)) {
            upstream = Some(s);
            break;
        }
    }
    let Some(mut upstream) = upstream else {
        let _ = write!(
            client,
            "HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\nupstream connect failed\n"
        );
        return Ok(());
    };

    client.set_read_timeout(None)?;
    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
    client.flush()?;

    let mut client_r = client.try_clone()?;
    let mut upstream_w = upstream.try_clone()?;
    let c2u = thread::spawn(move || {
        let _ = io::copy(&mut client_r, &mut upstream_w);
    });
    let _ = io::copy(&mut upstream, &mut client);
    let _ = c2u.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::DEFAULT_REGISTRY_ALLOWLIST;

    fn default_policy() -> EgressPolicy {
        let list: Vec<String> = DEFAULT_REGISTRY_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect();
        EgressPolicy::new(&list)
    }

    #[test]
    fn allows_known_registries_and_blocks_kiri_docker_host_and_unknown_domains() {
        let pol = default_policy();
        assert!(pol.check_host_port("registry.npmjs.org", 443).is_ok());
        assert!(pol.check_host_port("static.crates.io", 443).is_ok());
        assert!(pol.check_host_port("api.github.com", 443).is_ok());

        for bad in [
            "host.kiri.internal",
            "host.docker.internal",
            "gateway.docker.internal",
            "localhost",
            "web.kiri.localhost",
            "127.0.0.1",
            "192.168.1.1",
            "10.0.0.1",
            "::1",
            "evil.attacker.example",
        ] {
            assert!(pol.check_host_port(bad, 443).is_err(), "must block {bad}");
        }
        assert!(pol.check_host_port("registry.npmjs.org", 22).is_err());
    }

    #[test]
    fn blocks_rfc1918_loopback_link_local_and_ipv4_mapped_ipv6() {
        for raw in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.0.1",
            "192.168.0.10",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.1",
            "::ffff:169.254.169.254",
        ] {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(is_forbidden_ip(ip), "must classify {raw} as forbidden");
        }
        assert!(!is_forbidden_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_forbidden_ip("2606:4700:4700::1111".parse().unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn uds_proxy_rejects_host_kiri_internal_and_loopback_with_403() {
        use std::io::Read;
        use std::os::unix::net::UnixStream;

        let sock = PathBuf::from(format!("/tmp/kiso-egress-{}.sock", std::process::id()));
        let _proxy = EgressProxy::start(sock.clone(), default_policy()).unwrap();

        for target in ["host.kiri.internal:443", "host.docker.internal:443", "127.0.0.1:8080"] {
            let mut s = UnixStream::connect(&sock).unwrap();
            write!(s, "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").unwrap();
            let mut resp = String::new();
            s.read_to_string(&mut resp).unwrap();
            assert!(resp.starts_with("HTTP/1.1 403"), "expected 403 for {target}, got: {resp}");
        }
    }
}
