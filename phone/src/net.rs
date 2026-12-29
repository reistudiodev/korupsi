//! The computer's address and names, as the phone should use them.

use korupsi_sync::LockExt;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

/// The LAN address phones can reach: the one the OS would route outward
/// from (no packet is sent). 127.0.0.1 without a network.
pub fn lan_address() -> IpAddr {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("192.0.2.1:9")?; // TEST-NET-1: never routed anywhere real.
            s.local_addr()
        })
        .map(|a| a.ip())
        .ok()
        .filter(|ip| !ip.is_unspecified())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

/// The computer's name, as shown to the user ("Reizha's MacBook Pro").
pub fn host_name() -> String {
    if let Some(name) = std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty()) {
        return name;
    }
    if cfg!(target_os = "macos") {
        if let Some(name) = run("scutil", &["--get", "ComputerName"]) {
            return name;
        }
    }
    run("hostname", &[]).unwrap_or_else(|| "Computer".into())
}

/// The Bonjour/mDNS name ("name.local"), when the system has one.
pub fn local_host_name() -> Option<String> {
    if cfg!(target_os = "macos") {
        return run("scutil", &["--get", "LocalHostName"]).map(|n| format!("{n}.local"));
    }
    if cfg!(target_os = "linux") {
        // Avahi publishes the host name under .local.
        return run("hostname", &[]).map(|n| format!("{}.local", n.split('.').next().unwrap_or(&n)));
    }
    None
}

/// This computer on a Tailscale network (G3): phones in the same tailnet
/// reach the bridge there from anywhere, end-to-end encrypted by WireGuard,
/// with no port forwarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tailnet {
    /// The 100.x address.
    pub ip: String,
    /// The MagicDNS name ("macbook.tail1234.ts.net"), when it is on.
    pub dns_name: Option<String>,
}

impl Tailnet {
    /// The name when there is one (it survives a new address), else the IP.
    pub fn host(&self) -> String {
        self.dns_name.clone().unwrap_or_else(|| self.ip.clone())
    }
}

/// How long a `tailscale status` answer is used before asking again.
const TAILSCALE_FRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// The tailnet this computer is on, if Tailscale runs. Answers at once from
/// what it learned last; a stale answer is refreshed on another thread, so
/// callers on the UI thread (the pairing sheet, once a second) never wait.
pub fn tailscale() -> Option<Tailnet> {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, Option<Tailnet>)>> = Mutex::new(None);
    static ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let cached = CACHE.locked().clone();
    let stale = cached.as_ref().is_none_or(|(at, _)| at.elapsed() > TAILSCALE_FRESH);
    if stale && !ASKING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        std::thread::spawn(|| {
            let found = tailscale_status();
            *CACHE.locked() = Some((Instant::now(), found));
            ASKING.store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }
    cached.and_then(|(_, t)| t)
}

fn tailscale_status() -> Option<Tailnet> {
    // The Mac App Store build has no `tailscale` on PATH, only its app binary.
    let candidates = ["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale"];
    candidates.iter().find_map(|bin| run(bin, &["status", "--json", "--peers=false"])).and_then(|json| parse_tailscale(&json))
}

/// Reads `tailscale status --json`: only a running node with an IPv4.
fn parse_tailscale(json: &str) -> Option<Tailnet> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if v["BackendState"].as_str() != Some("Running") {
        return None;
    }
    let me = &v["Self"];
    let ip = me["TailscaleIPs"].as_array()?.iter().filter_map(|i| i.as_str()).find(|i| i.contains('.'))?.to_owned();
    let dns_name = me["DNSName"].as_str().map(|n| n.trim_end_matches('.').to_owned()).filter(|n| !n.is_empty());
    Some(Tailnet { ip, dns_name })
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = crate::session::no_console_window(&mut std::process::Command::new(program)).args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

/// How busy this computer is: the 1-minute load average
/// over the CPU count (1.0 = every core busy), or None where it can't be
/// read (Windows).
pub fn load() -> Option<f64> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    #[cfg(unix)]
    {
        let mut avg = [0f64; 3];
        // SAFETY: getloadavg writes at most `nelem` doubles into `avg`.
        let n = unsafe { libc::getloadavg(avg.as_mut_ptr(), 3) };
        (n >= 1).then(|| avg[0] / cores)
    }
    #[cfg(not(unix))]
    {
        let _ = cores;
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_tailscale_status() {
        let running = r#"{"BackendState":"Running","Self":{"DNSName":"mac.tail1234.ts.net.","TailscaleIPs":["fd7a:115c::1","100.101.102.103"]}}"#;
        let t = super::parse_tailscale(running).unwrap();
        assert_eq!(t.ip, "100.101.102.103");
        assert_eq!(t.host(), "mac.tail1234.ts.net");
        let no_dns = r#"{"BackendState":"Running","Self":{"DNSName":"","TailscaleIPs":["100.1.2.3"]}}"#;
        assert_eq!(super::parse_tailscale(no_dns).unwrap().host(), "100.1.2.3");
        assert!(super::parse_tailscale(r#"{"BackendState":"Stopped","Self":{"TailscaleIPs":["100.1.2.3"]}}"#).is_none());
        assert!(super::parse_tailscale("not json").is_none());
    }

    #[test]
    fn names_and_address() {
        assert!(!super::host_name().is_empty());
        let _ = super::lan_address();
    }
}
