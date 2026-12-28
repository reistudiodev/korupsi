//! The host side of an isolated container's network.
//!
//! The container runs with `--network=none`. Its programs reach the outside
//! only through `korupsi-net-bridge` (`127.0.0.1:18081` inside it, through
//! `HTTPS_PROXY`), which relays each connection over `docker exec -i` stdio
//! to this gate. The gate reads the proxy request (`CONNECT host:port`, or an
//! absolute `http://` URL), decides by the network mode, the user's answers
//! and the always-forbidden hosts, and only then connects from this Mac.
//!
//! - Offline: every address is blocked, and still reported.
//! - Ask: each new address waits for [`NetGate::answer`]; no answer in
//!   [`ASK_TIMEOUT`] blocks it.
//! - Registry: package registries (ports 80/443) go through; others ask.
//! - Open: everything goes through, and is reported.
//!
//! Whatever the mode or the user's answers, the Mac itself, the LAN, cloud
//! metadata and raw IPs stay blocked, and a name resolving to one of them
//! (DNS rebinding) too. The engine's own API hosts ([`NetGate::allow_engine_host`])
//! always go through.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use korupsi_net_bridge::{read_frame, write_frame, CLOSE, DATA, MAX_PAYLOAD, OPEN};

use crate::egress_proxy::{forbidden_reason, normalize_host, resolve_public, EgressPolicy};
use crate::policy::{NetworkProfile, DEFAULT_REGISTRY_ALLOWLIST};
use crate::runtime::{ContainerId, ContainerRuntime};

/// How long an address waits for the user before it is blocked.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(60);

/// Where the bridge binary goes inside the container (a small exec tmpfs).
pub const BRIDGE_PATH: &str = "/opt/korupsi/korupsi-net-bridge";

/// The largest proxy request head the gate reads before refusing it.
const MAX_HEAD: usize = 16 * 1024;

/// What the gate did with a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetVerdict {
    Allowed,
    Blocked,
    /// Waiting for the user (Ask): a [`NetGate::answer`] settles it.
    Waiting,
}

/// Why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetReason {
    /// The chat engine's own API.
    Engine,
    /// A package registry, in Registry mode.
    Registry,
    /// The mode: Offline blocks, Open allows.
    Mode,
    /// The user's remembered answer.
    Rule,
    /// The user's answer just now.
    Answer,
    /// Nobody answered in time.
    NoAnswer,
    /// Never reachable: the Mac, the LAN, metadata, a raw IP.
    Forbidden,
    /// Allowed, but the address didn't answer.
    Unreachable,
    /// Waiting for an answer.
    Asking,
}

/// One connection's fate, for the Network panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetEvent {
    pub host: String,
    pub port: u16,
    pub verdict: NetVerdict,
    pub reason: NetReason,
    /// More about a block (the forbidden rule, the connect error).
    pub detail: String,
}

/// What the rules alone say, before anyone is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Decision {
    Allow(NetReason),
    Block(NetReason, String),
    Ask,
}

#[derive(Default)]
struct Waiting {
    answer: Option<bool>,
    waiters: usize,
}

struct State {
    mode: NetworkProfile,
    /// The user's remembered answers, by host.
    rules: HashMap<String, bool>,
    engine_hosts: Vec<String>,
    waiting: HashMap<String, Waiting>,
}

/// Decides, per connection, whether an isolated container may reach an address.
pub struct NetGate {
    state: Mutex<State>,
    answered: Condvar,
    registry: EgressPolicy,
    ask_timeout: Duration,
    on_event: Box<dyn Fn(NetEvent) + Send + Sync>,
}

impl NetGate {
    #[must_use]
    pub fn new(mode: NetworkProfile, on_event: impl Fn(NetEvent) + Send + Sync + 'static) -> Arc<Self> {
        let registry: Vec<String> = DEFAULT_REGISTRY_ALLOWLIST.iter().map(|s| (*s).to_owned()).collect();
        Arc::new(Self {
            state: Mutex::new(State { mode, rules: HashMap::new(), engine_hosts: Vec::new(), waiting: HashMap::new() }),
            answered: Condvar::new(),
            registry: EgressPolicy::new(&registry),
            ask_timeout: ASK_TIMEOUT,
            on_event: Box::new(on_event),
        })
    }

    #[must_use]
    pub fn mode(&self) -> NetworkProfile {
        self.lock().mode
    }

    /// Changes the mode for connections from now on.
    pub fn set_mode(&self, mode: NetworkProfile) {
        self.lock().mode = mode;
        self.answered.notify_all();
    }

    /// Lets the chat engine's API host (and names under it) through in every mode.
    pub fn allow_engine_host(&self, host: &str) {
        let clean = normalize_host(host);
        let mut st = self.lock();
        if !st.engine_hosts.contains(&clean) {
            st.engine_hosts.push(clean);
        }
    }

    /// The user's answer for `host`: the connections waiting for it go on or
    /// stop; `remember` keeps it for later ones (until the container goes).
    pub fn answer(&self, host: &str, allow: bool, remember: bool) {
        let clean = normalize_host(host);
        let mut st = self.lock();
        if remember {
            st.rules.insert(clean.clone(), allow);
        }
        if let Some(w) = st.waiting.get_mut(&clean) {
            w.answer = Some(allow);
        }
        drop(st);
        self.answered.notify_all();
    }

    /// Forgets a remembered answer: `host` asks again.
    pub fn forget(&self, host: &str) {
        self.lock().rules.remove(&normalize_host(host));
    }

    /// Decides `host:port`, waiting for the user in Ask mode, and reports it.
    /// `Ok` carries the addresses to connect to (checked against rebinding).
    pub fn decide(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, (NetReason, String)> {
        let clean = normalize_host(host);
        let decision = {
            let st = self.lock();
            decide_by_rules(&st, &self.registry, &clean, port)
        };
        let allowed = match decision {
            Decision::Allow(reason) => reason,
            Decision::Block(reason, detail) => return self.blocked(&clean, port, reason, detail),
            Decision::Ask => match self.ask(&clean, port) {
                Ok(reason) => reason,
                Err(reason) => return self.blocked(&clean, port, reason, String::new()),
            },
        };
        match resolve_public(&clean, port) {
            Ok(addrs) => {
                self.report(&clean, port, NetVerdict::Allowed, allowed, String::new());
                Ok(addrs)
            }
            Err(e) => self.blocked(&clean, port, NetReason::Forbidden, e.to_string()),
        }
    }

    /// Waits for the user's answer about `clean`, or for the timeout.
    fn ask(&self, clean: &str, port: u16) -> Result<NetReason, NetReason> {
        let first = {
            let mut st = self.lock();
            let w = st.waiting.entry(clean.to_owned()).or_default();
            w.waiters += 1;
            w.waiters == 1 && w.answer.is_none()
        };
        if first {
            self.report(clean, port, NetVerdict::Waiting, NetReason::Asking, String::new());
        }
        let deadline = Instant::now() + self.ask_timeout;
        let mut st = self.lock();
        let outcome = loop {
            // An answer, a rule made meanwhile, or a mode that settles it.
            if let Some(answer) = st.waiting.get(clean).and_then(|w| w.answer) {
                break if answer { Ok(NetReason::Answer) } else { Err(NetReason::Answer) };
            }
            match decide_by_rules(&st, &self.registry, clean, port) {
                Decision::Allow(reason) => break Ok(reason),
                Decision::Block(reason, _) => break Err(reason),
                Decision::Ask => {}
            }
            let now = Instant::now();
            if now >= deadline {
                // Nobody answered: blocked, and not asked again (the panel can flip it).
                st.rules.insert(clean.to_owned(), false);
                break Err(NetReason::NoAnswer);
            }
            st = self.answered.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        };
        if let Some(w) = st.waiting.get_mut(clean) {
            w.waiters -= 1;
            if w.waiters == 0 {
                st.waiting.remove(clean);
            }
        }
        drop(st);
        self.answered.notify_all();
        outcome
    }

    fn blocked<T>(&self, clean: &str, port: u16, reason: NetReason, detail: String) -> Result<T, (NetReason, String)> {
        self.report(clean, port, NetVerdict::Blocked, reason, detail.clone());
        Err((reason, detail))
    }

    fn report(&self, host: &str, port: u16, verdict: NetVerdict, reason: NetReason, detail: String) {
        (self.on_event)(NetEvent { host: host.to_owned(), port, verdict, reason, detail });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs the bridge in container `id` and serves its connections until the
    /// handle drops. When the container restarts (its `/opt/korupsi` tmpfs
    /// emptied), the bridge goes back in and runs again.
    pub fn serve(self: &Arc<Self>, runtime: Arc<dyn ContainerRuntime>, id: ContainerId, bridge: Vec<u8>) -> BridgeHandle {
        let stop = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::default();
        let (gate, stop_flag, child_slot) = (self.clone(), stop.clone(), child.clone());
        thread::Builder::new()
            .name("korupsi-net-gate".into())
            .spawn(move || {
                while !stop_flag.load(Ordering::Acquire) {
                    match runtime.state(&id) {
                        Ok(None) => break,
                        Ok(Some(st)) if st.running => {
                            if let Err(e) = gate.run_bridge_once(runtime.as_ref(), &id, &bridge, &child_slot) {
                                gate.report("", 0, NetVerdict::Blocked, NetReason::Unreachable, format!("network bridge: {e}"));
                            }
                        }
                        _ => {}
                    }
                    // Restarted, stopped or failed: look again shortly.
                    for _ in 0..20 {
                        if stop_flag.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .ok();
        BridgeHandle { stop, child }
    }

    fn run_bridge_once(
        self: &Arc<Self>,
        runtime: &dyn ContainerRuntime,
        id: &ContainerId,
        bridge: &[u8],
        child_slot: &Mutex<Option<Child>>,
    ) -> io::Result<()> {
        let install = format!("cat > {BRIDGE_PATH} && chmod 700 {BRIDGE_PATH}");
        let out = runtime
            .exec_with_stdin(id, &["sh", "-c", &install], Some("/tmp"), bridge)
            .map_err(|e| io::Error::other(e.to_string()))?;
        if !out.success() {
            return Err(io::Error::other(format!("install: {}", out.stderr_lossy().trim())));
        }
        let mut cmd = runtime
            .exec_command(id, &[BRIDGE_PATH], None, &[])
            .ok_or_else(|| io::Error::other("this runtime can't keep a process open"))?;
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| io::Error::other("no stdin"))?;
        let mut stdout = io::BufReader::new(child.stdout.take().ok_or_else(|| io::Error::other("no stdout"))?);
        *child_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);

        let to_bridge = Arc::new(Mutex::new(stdin));
        let mut conns: HashMap<u32, Arc<Conn>> = HashMap::new();
        while let Some((kind, cid, payload)) = read_frame(&mut stdout)? {
            match kind {
                OPEN => {
                    conns.insert(cid, Arc::new(Conn::default()));
                }
                DATA => {
                    let Some(conn) = conns.get(&cid).cloned() else { continue };
                    if let Some(head) = conn.feed(&payload) {
                        let (gate, to_bridge) = (self.clone(), to_bridge.clone());
                        thread::spawn(move || gate.open(cid, head, conn, to_bridge));
                    }
                }
                CLOSE => {
                    if let Some(conn) = conns.remove(&cid) {
                        conn.close();
                    }
                }
                _ => {}
            }
        }
        if let Some(mut child) = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        Ok(())
    }

    /// One proxied connection: its request head is in; decide, connect, relay.
    fn open(self: Arc<Self>, cid: u32, head: Vec<u8>, conn: Arc<Conn>, to_bridge: Arc<Mutex<ChildStdin>>) {
        let send = |kind: u8, payload: &[u8]| {
            let mut w = to_bridge.lock().unwrap_or_else(|e| e.into_inner());
            for chunk in payload.chunks(MAX_PAYLOAD).chain(payload.is_empty().then_some(&[][..])) {
                if write_frame(&mut *w, kind, cid, chunk).is_err() {
                    return;
                }
            }
        };
        let refuse = |status: &str, why: &str| {
            send(DATA, format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nKorupsi Isolation Mode: {why}\n").as_bytes());
            send(CLOSE, &[]);
        };
        let Some(req) = ProxyRequest::parse(&head) else {
            refuse("400 Bad Request", "not a proxy request");
            return;
        };
        let addrs = match self.decide(&req.host, req.port) {
            Ok(addrs) => addrs,
            Err((reason, detail)) => {
                let why = match reason {
                    NetReason::NoAnswer => format!("{} was blocked: nobody answered in time", req.host),
                    NetReason::Forbidden => format!("{} is never reachable: {detail}", req.host),
                    _ => format!("{} is blocked", req.host),
                };
                refuse("403 Forbidden", &why);
                return;
            }
        };
        let upstream = addrs.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(10)).ok());
        let Some(mut upstream) = upstream else {
            self.report(&normalize_host(&req.host), req.port, NetVerdict::Blocked, NetReason::Unreachable, "connect failed".into());
            refuse("502 Bad Gateway", "the address didn't answer");
            return;
        };
        if req.tunnel {
            send(DATA, b"HTTP/1.1 200 Connection Established\r\n\r\n");
        } else if upstream.write_all(&req.forward).is_err() {
            send(CLOSE, &[]);
            return;
        }
        let Ok(writer) = upstream.try_clone() else { return };
        // Bytes that came while deciding, then the rest as it comes.
        if !conn.attach(writer) {
            let _ = upstream.shutdown(Shutdown::Both);
            return;
        }
        let mut buf = vec![0u8; MAX_PAYLOAD];
        loop {
            match upstream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => send(DATA, &buf[..n]),
            }
        }
        send(CLOSE, &[]);
    }
}

/// Stops the bridge (and its connections) when dropped.
pub struct BridgeHandle {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl Drop for BridgeHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.kill();
        }
    }
}

/// One connection's bytes: the request head while it is read and decided,
/// then the upstream they go to.
#[derive(Default)]
struct Conn {
    inner: Mutex<ConnInner>,
}

#[derive(Default)]
struct ConnInner {
    head: Vec<u8>,
    /// The head is complete and handed to the gate.
    started: bool,
    /// Bytes after the head, before the upstream is there.
    early: Vec<u8>,
    upstream: Option<TcpStream>,
    closed: bool,
}

impl Conn {
    /// Takes bytes from the container; returns the request head once it is complete.
    fn feed(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let mut c = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(up) = c.upstream.as_mut() {
            if up.write_all(bytes).is_err() {
                let _ = up.shutdown(Shutdown::Both);
            }
            return None;
        }
        if c.started {
            c.early.extend_from_slice(bytes);
            return None;
        }
        c.head.extend_from_slice(bytes);
        let end = find(&c.head, b"\r\n\r\n").map(|i| i + 4).or_else(|| (c.head.len() > MAX_HEAD).then_some(MAX_HEAD))?;
        c.started = true;
        let rest = c.head.split_off(end);
        c.early = rest;
        Some(std::mem::take(&mut c.head))
    }

    /// The upstream is connected: sends the early bytes. False once closed.
    fn attach(&self, mut upstream: TcpStream) -> bool {
        let mut c = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if c.closed {
            return false;
        }
        let early = std::mem::take(&mut c.early);
        if !early.is_empty() && upstream.write_all(&early).is_err() {
            return false;
        }
        c.upstream = Some(upstream);
        true
    }

    fn close(&self) {
        let mut c = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        c.closed = true;
        if let Some(up) = c.upstream.take() {
            let _ = up.shutdown(Shutdown::Both);
        }
    }
}

/// A proxy request: `CONNECT host:port` (a tunnel), or a plain-HTTP request
/// with an absolute URL, forwarded with its path only.
#[derive(Debug, PartialEq, Eq)]
struct ProxyRequest {
    host: String,
    port: u16,
    tunnel: bool,
    /// What to send upstream first (plain HTTP): the head, origin-form.
    forward: Vec<u8>,
}

impl ProxyRequest {
    fn parse(head: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(head).ok()?;
        let (line, rest) = text.split_once("\r\n")?;
        let mut parts = line.split_whitespace();
        let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
        if method.eq_ignore_ascii_case("CONNECT") {
            let (host, port) = split_host_port(target, 443)?;
            return Some(Self { host, port, tunnel: true, forward: Vec::new() });
        }
        let after = target.strip_prefix("http://")?;
        let (authority, path) = match after.find('/') {
            Some(i) => (&after[..i], &after[i..]),
            None => (after, "/"),
        };
        let (host, port) = split_host_port(authority, 80)?;
        let forward = format!("{method} {path} {version}\r\n{rest}").into_bytes();
        Some(Self { host, port, tunnel: false, forward })
    }
}

fn split_host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    if let Some(v6) = authority.strip_prefix('[') {
        let (host, rest) = v6.split_once(']')?;
        let port = rest.strip_prefix(':').map_or(Some(default), |p| p.parse().ok())?;
        return Some((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_owned(), port.parse().ok()?)),
        None => Some((authority.to_owned(), default)),
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn decide_by_rules(st: &State, registry: &EgressPolicy, clean: &str, port: u16) -> Decision {
    if let Some(why) = forbidden_reason(clean) {
        return Decision::Block(NetReason::Forbidden, why);
    }
    if st.engine_hosts.iter().any(|h| clean == h || clean.ends_with(&format!(".{h}"))) {
        return Decision::Allow(NetReason::Engine);
    }
    if let Some(&allow) = st.rules.get(clean) {
        return if allow { Decision::Allow(NetReason::Rule) } else { Decision::Block(NetReason::Rule, String::new()) };
    }
    match st.mode {
        NetworkProfile::Offline => Decision::Block(NetReason::Mode, String::new()),
        NetworkProfile::Open => Decision::Allow(NetReason::Mode),
        NetworkProfile::RegistryOnly if registry.allows(clean) && matches!(port, 80 | 443) => Decision::Allow(NetReason::Registry),
        NetworkProfile::RegistryOnly | NetworkProfile::Ask => Decision::Ask,
    }
}

/// The bridge binary for a container architecture (`probe`'s `os_arch`, e.g.
/// `linux/aarch64`): `KORUPSI_NET_BRIDGE_DIR`, then the app bundle's
/// `Resources/net-bridge/korupsi-net-bridge-<arch>`, beside this executable, then a dev build
/// (`target/<arch>-unknown-linux-musl/release/korupsi-net-bridge`).
#[must_use]
pub fn find_bridge_binary(os_arch: &str) -> Option<std::path::PathBuf> {
    let arch = if os_arch.contains("aarch64") || os_arch.contains("arm64") { "aarch64" } else { "x86_64" };
    let name = format!("korupsi-net-bridge-{arch}");
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("KORUPSI_NET_BRIDGE_DIR").map(Into::into).into_iter().collect();
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(std::path::Path::to_path_buf));
    // The app bundle: Contents/MacOS/<exe> → Contents/Resources/net-bridge/.
    dirs.extend(exe_dir.as_ref().map(|d| d.join("../Resources/net-bridge")));
    dirs.extend(exe_dir.clone());
    if let Some(found) = dirs.iter().map(|d| d.join(&name)).find(|p| p.is_file()) {
        return Some(found);
    }
    let dev = format!("{arch}-unknown-linux-musl/release/korupsi-net-bridge");
    exe_dir?.ancestors().map(|d| d.join("target").join(&dev)).chain(std::iter::once(std::path::PathBuf::from("target").join(&dev))).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate(mode: NetworkProfile) -> (Arc<NetGate>, Arc<Mutex<Vec<NetEvent>>>) {
        let seen: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        let log = seen.clone();
        let g = NetGate::new(mode, move |e| log.lock().unwrap().push(e));
        (g, seen)
    }

    fn rules(g: &NetGate, host: &str, port: u16) -> Decision {
        decide_by_rules(&g.lock(), &g.registry, host, port)
    }

    #[test]
    fn each_mode_decides_as_the_panel_says() {
        let (off, _) = gate(NetworkProfile::Offline);
        assert_eq!(rules(&off, "registry.npmjs.org", 443), Decision::Block(NetReason::Mode, String::new()));
        let (open, _) = gate(NetworkProfile::Open);
        assert_eq!(rules(&open, "example.com", 8080), Decision::Allow(NetReason::Mode));
        let (reg, _) = gate(NetworkProfile::RegistryOnly);
        assert_eq!(rules(&reg, "registry.npmjs.org", 443), Decision::Allow(NetReason::Registry));
        assert_eq!(rules(&reg, "registry.npmjs.org", 22), Decision::Ask);
        assert_eq!(rules(&reg, "pastebin.com", 443), Decision::Ask);
        let (ask, _) = gate(NetworkProfile::Ask);
        assert_eq!(rules(&ask, "registry.npmjs.org", 443), Decision::Ask);
    }

    #[test]
    fn the_mac_the_lan_and_raw_ips_stay_blocked_even_when_allowed() {
        let (g, _) = gate(NetworkProfile::Open);
        for host in ["localhost", "host.kiri.internal", "host.docker.internal", "printer.local", "10.0.0.1", "169.254.169.254"] {
            g.answer(host, true, true);
            assert!(matches!(rules(&g, host, 443), Decision::Block(NetReason::Forbidden, _)), "{host}");
        }
    }

    #[test]
    fn engine_hosts_pass_and_remembered_answers_win_over_the_mode() {
        let (g, _) = gate(NetworkProfile::Offline);
        g.allow_engine_host("api.anthropic.com");
        assert_eq!(rules(&g, "api.anthropic.com", 443), Decision::Allow(NetReason::Engine));
        g.answer("github.com", true, true);
        assert_eq!(rules(&g, "github.com", 443), Decision::Allow(NetReason::Rule));
        g.forget("github.com");
        assert_eq!(rules(&g, "github.com", 443), Decision::Block(NetReason::Mode, String::new()));
    }

    #[test]
    fn asking_waits_for_the_answer_and_reports_once() {
        let (g, seen) = gate(NetworkProfile::Ask);
        let waiters: Vec<_> = (0..3)
            .map(|_| {
                let g = g.clone();
                thread::spawn(move || g.ask("pastebin.com", 443))
            })
            .collect();
        // All three are waiting before the answer.
        while g.lock().waiting.get("pastebin.com").map_or(0, |w| w.waiters) < 3 {
            thread::sleep(Duration::from_millis(5));
        }
        g.answer("pastebin.com", false, false);
        for w in waiters {
            assert_eq!(w.join().unwrap(), Err(NetReason::Answer));
        }
        let asked = seen.lock().unwrap().iter().filter(|e| e.verdict == NetVerdict::Waiting).count();
        assert_eq!(asked, 1, "one question for the three connections");
        // Not remembered: the next connection asks again.
        assert_eq!(rules(&g, "pastebin.com", 443), Decision::Ask);
        assert!(g.lock().waiting.is_empty());
    }

    #[test]
    fn no_answer_blocks_and_is_not_asked_again() {
        let seen: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        let log = seen.clone();
        let mut g = NetGate::new(NetworkProfile::Ask, move |e| log.lock().unwrap().push(e));
        Arc::get_mut(&mut g).unwrap().ask_timeout = Duration::from_millis(30);
        assert_eq!(g.ask("telemetry.example", 443), Err(NetReason::NoAnswer));
        assert_eq!(rules(&g, "telemetry.example", 443), Decision::Block(NetReason::Rule, String::new()));
    }

    #[test]
    fn proxy_requests_parse_as_tunnels_or_plain_http() {
        let tunnel = ProxyRequest::parse(b"CONNECT registry.npmjs.org:443 HTTP/1.1\r\nHost: registry.npmjs.org:443\r\n\r\n").unwrap();
        assert_eq!((tunnel.host.as_str(), tunnel.port, tunnel.tunnel), ("registry.npmjs.org", 443, true));

        let plain = ProxyRequest::parse(b"GET http://example.com:8080/a/b?c=1 HTTP/1.1\r\nHost: example.com:8080\r\n\r\n").unwrap();
        assert_eq!((plain.host.as_str(), plain.port, plain.tunnel), ("example.com", 8080, false));
        assert_eq!(plain.forward, b"GET /a/b?c=1 HTTP/1.1\r\nHost: example.com:8080\r\n\r\n");

        assert_eq!(ProxyRequest::parse(b"GET http://example.com HTTP/1.1\r\n\r\n").unwrap().port, 80);
        assert!(ProxyRequest::parse(b"GET /relative HTTP/1.1\r\n\r\n").is_none());
        assert_eq!(split_host_port("[2606:4700::1]:443", 80), Some(("2606:4700::1".into(), 443)));
        assert_eq!(split_host_port("user:pw@example.com", 80), Some(("example.com".into(), 80)));
    }

    #[test]
    fn a_connection_keeps_bytes_sent_while_it_is_decided() {
        let c = Conn::default();
        assert!(c.feed(b"CONNECT a.example:443 HTTP/1.1\r\n").is_none());
        let head = c.feed(b"\r\n\x16\x03\x01hello").unwrap();
        assert_eq!(head, b"CONNECT a.example:443 HTTP/1.1\r\n\r\n");
        assert!(c.feed(b" more").is_none());
        assert_eq!(c.inner.lock().unwrap().early, b"\x16\x03\x01hello more");
    }
}
