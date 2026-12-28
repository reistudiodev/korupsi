//! Shared Chrome DevTools Protocol (CDP) client & headless browser
//! verification engine for Korupsi (`apps/desktop`, `makelar-code`, `korupsi-bot`).
//!
//! Uses a lightweight blocking RFC 6455 WebSocket client (`korupsi-phone::codec`)
//! with automatic headless Chrome/Chromium lifecycle management (`Drop` cleans
//! up ephemeral instances so idle RAM stays 0 MB).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use korupsi_phone::codec::{self, Frame};
use serde_json::{json, Value};

const MAX_MESSAGE: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportPreset {
    Desktop,
    Mobile,
}

impl ViewportPreset {
    pub fn dimensions(self) -> (u32, u32, bool) {
        match self {
            Self::Desktop => (1280, 800, false),
            Self::Mobile => (390, 844, true),
        }
    }
}

/// Captured snapshot of a rendered page: PNG screenshot, metadata, DOM text
/// summary, and captured JavaScript console/runtime errors.
#[derive(Debug, Clone)]
pub struct PageCapture {
    pub url: String,
    pub title: String,
    pub png_bytes: Vec<u8>,
    pub dom_summary: String,
    pub console_errors: Vec<String>,
}

/// Validates that a preview URL uses an allowed scheme (`http://`, `https://`,
/// or `file://` for local sandboxed artifacts).
pub fn normalize_preview_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a URL (e.g. http://localhost:3000)".into());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with("file://") {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("localhost") || trimmed.starts_with("127.0.0.1") {
        return Ok(format!("http://{trimmed}"));
    }
    Err("URL must start with http://, https://, file://, or localhost".into())
}

/// Locates Chrome, Chromium, Brave, or Edge on macOS, Linux, or Windows.
pub fn find_chrome_binary() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("KORUPSI_CHROME_BIN") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Arc.app/Contents/MacOS/Arc",
        ]
    } else if cfg!(windows) {
        &[
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ]
    } else {
        &[
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
        ]
    };
    for c in candidates {
        let p = Path::new(c);
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    None
}

/// Blocking Chrome DevTools Protocol client over RFC 6455 WebSocket.
pub struct CdpClient {
    stream: TcpStream,
    buffer: Vec<u8>,
    next_id: u64,
    timeout: Duration,
}

impl CdpClient {
    pub fn connect(port: u16, path: &str, handshake_timeout: Duration) -> Result<Self, String> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| format!("CDP connect port {port}: {e}"))?;
        stream.set_nodelay(true).ok();
        let mut key = [0u8; 16];
        getrandom::fill(&mut key).map_err(|e| format!("RNG error: {e}"))?;
        let key_b64 = base64::engine::general_purpose::STANDARD.encode(key);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key_b64}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).map_err(|e| format!("CDP write handshake: {e}"))?;
        stream.set_read_timeout(Some(handshake_timeout)).ok();
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            let n = stream.read(&mut chunk).map_err(|e| format!("CDP handshake read: {e}"))?;
            if n == 0 {
                return Err("Chrome closed CDP connection during handshake".into());
            }
            buffer.extend_from_slice(&chunk[..n]);
            if buffer.len() > 16 * 1024 {
                return Err("Unexpected CDP handshake response".into());
            }
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]);
        if !head.starts_with("HTTP/1.1 101") {
            return Err(format!("CDP upgrade rejected: {}", head.lines().next().unwrap_or_default()));
        }
        buffer.drain(..head_end);
        Ok(Self {
            stream,
            buffer,
            next_id: 0,
            timeout: Duration::from_secs(20),
        })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({ "id": id, "method": method, "params": params });
        let frame = masked_frame(codec::TEXT, msg.to_string().as_bytes())?;
        self.stream.write_all(&frame).map_err(|e| format!("CDP send {method}: {e}"))?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let left = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| format!("CDP timeout waiting for {method}"))?;
            let text = self.read_message(left)?;
            let Ok(reply) = serde_json::from_str::<Value>(&text) else { continue };
            if reply["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(err) = reply.get("error") {
                return Err(format!("{method}: {}", err["message"].as_str().unwrap_or("failed")));
            }
            return Ok(reply["result"].clone());
        }
    }

    fn read_message(&mut self, wait: Duration) -> Result<String, String> {
        let mut message = Vec::new();
        let deadline = Instant::now() + wait;
        loop {
            match codec::take_frame(&mut self.buffer, MAX_MESSAGE) {
                Err(_) => return Err("CDP message too large".into()),
                Ok(Some(Frame { fin, opcode, payload })) => match opcode {
                    codec::PING => {
                        let pong = masked_frame(codec::PONG, &payload)?;
                        self.stream.write_all(&pong).map_err(|e| e.to_string())?;
                    }
                    codec::CLOSE => return Err("Chrome closed the CDP socket".into()),
                    codec::PONG => {}
                    _ => {
                        message.extend_from_slice(&payload);
                        if fin {
                            return String::from_utf8(message).map_err(|e| e.to_string());
                        }
                    }
                },
                Ok(None) => {
                    let left = deadline
                        .checked_duration_since(Instant::now())
                        .ok_or_else(|| "CDP read timeout".to_string())?;
                    self.stream.set_read_timeout(Some(left)).ok();
                    let mut chunk = [0u8; 8192];
                    let n = self.stream.read(&mut chunk).map_err(|e| format!("CDP read: {e}"))?;
                    if n == 0 {
                        return Err("Chrome closed connection".into());
                    }
                    self.buffer.extend_from_slice(&chunk[..n]);
                }
            }
        }
    }
}

fn masked_frame(opcode: u8, payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut mask = [0u8; 4];
    getrandom::fill(&mut mask).map_err(|e| format!("RNG error: {e}"))?;
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | opcode);
    let len = payload.len();
    if len < 126 {
        out.push(0x80 | (len as u8));
    } else if len <= u16::MAX as usize {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        out.push(b ^ mask[i & 3]);
    }
    Ok(out)
}

struct EphemeralChrome {
    child: Child,
    profile_dir: PathBuf,
}

impl Drop for EphemeralChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile_dir);
    }
}

fn pick_free_port() -> Result<u16, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("bind port: {e}"))?;
    Ok(listener.local_addr().map_err(|e| e.to_string())?.port())
}

fn fetch_first_page_ws_path(port: u16) -> Result<String, String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    let req = format!("GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).map_err(|e| e.to_string())?;
    let (_, body) = raw.split_once("\r\n\r\n").ok_or("Invalid /json/list HTTP response")?;
    let list: Value = serde_json::from_str(body).map_err(|e| format!("parse /json/list: {e}"))?;
    let ws_url = list
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|t| t["type"].as_str() == Some("page"))
                .or_else(|| arr.first())
                .and_then(|t| t["webSocketDebuggerUrl"].as_str())
        })
        .ok_or("No debuggable Chrome page target found")?;
    let path = ws_url
        .split_once(&format!(":{port}"))
        .map(|(_, p)| p.to_string())
        .ok_or("Invalid webSocketDebuggerUrl")?;
    Ok(path)
}

/// Builds hardened Chrome/Chromium launch arguments for Isolation Mode previews:
/// ephemeral profile, zero extensions (no MetaMask/Phantom/Rabby),
/// incognito, and forced proxy routing including `<-loopback>` so cross-port
/// `127.0.0.1` CSRF/SSRF is blocked by `PreviewProxyFilter`.
#[must_use]
pub fn isolated_chrome_args(
    cdp_port: u16,
    profile_dir: &Path,
    width: u32,
    height: u32,
    proxy_server_url: &str,
) -> Vec<String> {
    vec![
        "--headless=new".into(),
        "--disable-gpu".into(),
        "--disable-extensions".into(),
        "--disable-default-apps".into(),
        "--disable-sync".into(),
        "--disable-background-networking".into(),
        "--incognito".into(),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        format!("--proxy-server={proxy_server_url}"),
        // Force 127.0.0.1 / localhost traffic through the filter proxy too!
        "--proxy-bypass-list=<-loopback>".into(),
        format!("--remote-debugging-port={cdp_port}"),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--window-size={width},{height}"),
        "about:blank".into(),
    ]
}

/// Captures a live screenshot, DOM summary, and JS console errors inside an
/// **isolated ephemeral Chromium instance** (no extensions, no main cookies,
/// all loopback traffic filtered through `proxy_server_url`).
pub fn capture_page_isolated(
    url: &str,
    viewport: ViewportPreset,
    proxy_server_url: &str,
) -> Result<PageCapture, String> {
    capture_page_inner(url, viewport, Some(proxy_server_url))
}

/// Captures a live screenshot, DOM summary, and JavaScript console errors for
/// `url` at `viewport` using a clean ephemeral headless Chrome/Chromium instance.
pub fn capture_page(url: &str, viewport: ViewportPreset) -> Result<PageCapture, String> {
    capture_page_inner(url, viewport, None)
}

fn capture_page_inner(
    url: &str,
    viewport: ViewportPreset,
    isolated_proxy: Option<&str>,
) -> Result<PageCapture, String> {
    let url = normalize_preview_url(url)?;
    let chrome = find_chrome_binary().ok_or(
        "Chrome/Chromium/Edge not found. Install Chrome or set KORUPSI_CHROME_BIN to use Browser Preview.",
    )?;
    let port = pick_free_port()?;
    let profile_dir = std::env::temp_dir().join(format!("korupsi-cdp-{}-{port}", std::process::id()));
    let _ = std::fs::create_dir_all(&profile_dir);
    let (w, h, mobile) = viewport.dimensions();
    let launch_args: Vec<String> = match isolated_proxy {
        Some(proxy_url) => isolated_chrome_args(port, &profile_dir, w, h, proxy_url),
        None => vec![
            "--headless=new".into(),
            "--disable-gpu".into(),
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            format!("--remote-debugging-port={port}"),
            format!("--user-data-dir={}", profile_dir.display()),
            format!("--window-size={w},{h}"),
            "about:blank".into(),
        ],
    };
    let child = Command::new(&chrome)
        .args(&launch_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch headless Chrome: {e}"))?;
    let _guard = EphemeralChrome { child, profile_dir };

    let deadline = Instant::now() + Duration::from_secs(8);
    let ws_path = loop {
        match fetch_first_page_ws_path(port) {
            Ok(p) => break p,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => return Err(format!("Headless Chrome did not become ready: {e}")),
        }
    };

    let mut cdp = CdpClient::connect(port, &ws_path, Duration::from_secs(5))?;
    let _ = cdp.call("Page.enable", json!({}));
    let _ = cdp.call("Runtime.enable", json!({}));
    let _ = cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": w,
            "height": h,
            "deviceScaleFactor": 1,
            "mobile": mobile,
        }),
    );
    // Inject console/runtime error collector before page scripts run.
    let hook_js = r#"
        window.__korupsiErrors = [];
        const _origErr = console.error;
        console.error = function(...args) {
            window.__korupsiErrors.push(args.map(a => String(a)).join(' '));
            return _origErr.apply(console, args);
        };
        window.addEventListener('error', e => {
            window.__korupsiErrors.push((e.message || 'Error') + (e.filename ? ' (' + e.filename + ':' + e.lineno + ')' : ''));
        });
        window.addEventListener('unhandledrejection', e => {
            window.__korupsiErrors.push('UnhandledRejection: ' + String(e.reason));
        });
    "#;
    let _ = cdp.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": hook_js }));
    cdp.call("Page.navigate", json!({ "url": url }))?;
    // Allow initial render & async scripts to settle briefly.
    std::thread::sleep(Duration::from_millis(900));

    let shot = cdp.call("Page.captureScreenshot", json!({ "format": "png" }))?;
    let png_b64 = shot["data"].as_str().ok_or("Missing screenshot data")?;
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(png_b64)
        .map_err(|e| format!("Decode screenshot PNG: {e}"))?;

    let inspect_js = r#"JSON.stringify({
        title: document.title || '',
        url: location.href || '',
        text: (document.body ? document.body.innerText : '').slice(0, 4000),
        errors: Array.isArray(window.__korupsiErrors) ? window.__korupsiErrors.slice(0, 40) : []
    })"#;
    let eval = cdp.call(
        "Runtime.evaluate",
        json!({ "expression": inspect_js, "returnByValue": true }),
    );
    let parsed: Value = eval
        .ok()
        .and_then(|v| v["result"]["value"].as_str().map(str::to_owned))
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let title = parsed["title"].as_str().unwrap_or_default().to_string();
    let final_url = parsed["url"].as_str().filter(|s| !s.is_empty()).unwrap_or(&url).to_string();
    let dom_summary = parsed["text"].as_str().unwrap_or_default().trim().to_string();
    let console_errors = parsed["errors"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|e| e.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();

    Ok(PageCapture {
        url: final_url,
        title,
        png_bytes,
        dom_summary,
        console_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_preview_urls() {
        assert_eq!(normalize_preview_url("localhost:3000").unwrap(), "http://localhost:3000");
        assert_eq!(normalize_preview_url("127.0.0.1:5173/app").unwrap(), "http://127.0.0.1:5173/app");
        assert_eq!(normalize_preview_url("https://example.com").unwrap(), "https://example.com");
        assert_eq!(normalize_preview_url("file:///tmp/a.html").unwrap(), "file:///tmp/a.html");
        assert!(normalize_preview_url("").is_err());
        assert!(normalize_preview_url("javascript:alert(1)").is_err());
    }

    #[test]
    fn masks_rfc6455_client_frame_correctly() {
        let frame = masked_frame(codec::TEXT, b"hello").unwrap();
        assert_eq!(frame[0], 0x80 | codec::TEXT);
        assert_eq!(frame[1], 0x80 | 5);
        assert_eq!(frame.len(), 2 + 4 + 5);
        let mask = &frame[2..6];
        let decoded: Vec<u8> = frame[6..].iter().enumerate().map(|(i, b)| b ^ mask[i & 3]).collect();
        assert_eq!(decoded, b"hello");
    }

    #[test]
    fn viewport_presets_have_desktop_and_mobile_dimensions() {
        assert_eq!(ViewportPreset::Desktop.dimensions(), (1280, 800, false));
        assert_eq!(ViewportPreset::Mobile.dimensions(), (390, 844, true));
    }

    #[test]
    fn isolated_chrome_args_disable_extensions_and_force_loopback_through_filter_proxy() {
        let args = isolated_chrome_args(
            9222,
            Path::new("/tmp/ephemeral-prof"),
            1280,
            800,
            "http://127.0.0.1:41000",
        );
        assert!(args.iter().any(|a| a == "--disable-extensions"));
        assert!(args.iter().any(|a| a == "--incognito"));
        assert!(args.iter().any(|a| a == "--proxy-server=http://127.0.0.1:41000"));
        assert!(args.iter().any(|a| a == "--proxy-bypass-list=<-loopback>"));
        assert!(args.iter().any(|a| a == "--user-data-dir=/tmp/ephemeral-prof"));
    }
}
