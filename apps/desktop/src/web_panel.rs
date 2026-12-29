//! The browser panel's live pages: the system's web view
//! (WKWebView, through `wry`) laid over the Browser Preview's page area as
//! child views of the window.
//!
//! Features:
//! - **K1**: Multi-tab live browsing (click, scroll, type, login, back/forward,
//!   console error capture, Pick Element → composer, freehand Annotate overlay,
//!   and `takeSnapshot` to Makelar).
//! - **K2**: Browser profiles (`Default`, `Work`, `Personal`, `Incognito`) via
//!   isolated `WKWebsiteDataStore` identifiers, Netscape/JSON cookie import,
//!   Desktop / Tablet (768 px) / Mobile (390 px) viewport presets, and DOM
//!   interaction recording.
//! - **K6**: Live rendering of MCP Apps (`ui://`) HTML resources with a
//!   `postMessage` JSON-RPC bridge for `ui/initialize`, `ui/message`, and
//!   `ui/open-link`.
//!
//! macOS only for now. Elsewhere, and for `file://` artifacts (their
//! sandboxed preview stays a CDP screenshot), browser_preview.rs shows the
//! captured picture as before.

use std::path::PathBuf;

use crate::AppWindow;

/// Viewport presets.
pub const VIEWPORT_DESKTOP: i32 = 0;
pub const VIEWPORT_TABLET: i32 = 1;
pub const VIEWPORT_MOBILE: i32 = 2;

/// Whether pages can show live here.
pub fn available() -> bool {
    cfg!(target_os = "macos")
}

/// A page the live view shows: http(s) only.
pub fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Viewport widths for Tablet and Mobile presets.
const TABLET_WIDTH: f32 = 768.0;
const PHONE_WIDTH: f32 = 390.0;

/// Where the view goes inside the page area `rect` (x, y, width, height):
/// all of it, or a tablet/phone's width centered in it.
fn bounds(rect: [f32; 4], viewport: i32) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let target = match viewport {
        VIEWPORT_TABLET => Some(TABLET_WIDTH),
        VIEWPORT_MOBILE => Some(PHONE_WIDTH),
        _ => None,
    };
    if let Some(tw) = target {
        if w > tw {
            return [x + ((w - tw) / 2.0).floor(), y, tw, h.max(0.0)];
        }
    }
    [x, y, w.max(0.0), h.max(0.0)]
}

/// Deterministic 16-byte UUID (RFC 4122 v4-shaped) for a named profile's
/// isolated `WKWebsiteDataStore`. `"Default"` and `"Incognito"` return `None`.
pub fn profile_store_id(profile: &str) -> Option<[u8; 16]> {
    let name = profile.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("default") || name.eq_ignore_ascii_case("incognito") {
        return None;
    }
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for b in b"korupsi-browser-profile:".iter().chain(name.as_bytes()) {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_mul(0x100000001b3) ^ u64::from(*b);
    }
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&h1.to_be_bytes());
    bytes[8..].copy_from_slice(&h2.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // UUID v4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 variant
    Some(bytes)
}

/// A cookie parsed from a Netscape `cookies.txt` or JSON export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
}

/// Parses cookies from either a JSON array (`[{"name","value","domain",...}]`)
/// or Netscape `cookies.txt` (7 tab-separated columns).
pub fn parse_cookies(raw: &str) -> Vec<ImportedCookie> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            let list = v.as_array().or_else(|| v["cookies"].as_array());
            if let Some(arr) = list {
                return arr
                    .iter()
                    .filter_map(|item| {
                        let name = item["name"].as_str()?.trim();
                        if name.is_empty() {
                            return None;
                        }
                        let value = item["value"].as_str().unwrap_or_default().to_owned();
                        let domain = item["domain"].as_str().unwrap_or_default().trim().to_owned();
                        let path = item["path"].as_str().filter(|p| !p.is_empty()).unwrap_or("/").to_owned();
                        let secure = item["secure"].as_bool().unwrap_or(false);
                        let http_only = item["httpOnly"].as_bool().or_else(|| item["http_only"].as_bool()).unwrap_or(false);
                        Some(ImportedCookie { name: name.to_owned(), value, domain, path, secure, http_only })
                    })
                    .collect();
            }
        }
    }
    // Netscape cookies.txt: domain \t flag \t path \t secure \t expiry \t name \t value
    let mut out = Vec::new();
    for line in trimmed.lines() {
        let line = line.trim();
        let (http_only, body) = if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            (true, rest)
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else {
            (false, line)
        };
        let cols: Vec<&str> = body.split('\t').collect();
        if cols.len() < 7 {
            continue;
        }
        let name = cols[5].trim();
        if name.is_empty() {
            continue;
        }
        out.push(ImportedCookie {
            domain: cols[0].trim().to_owned(),
            path: if cols[2].trim().is_empty() { "/".into() } else { cols[2].trim().to_owned() },
            secure: cols[3].eq_ignore_ascii_case("true"),
            http_only,
            name: name.to_owned(),
            value: cols[6].to_owned(),
        });
    }
    out
}

/// Short label for a browser tab from its title or URL.
pub fn tab_label(title: &str, url: &str) -> String {
    let t = title.trim();
    if !t.is_empty() {
        return t.chars().take(28).collect();
    }
    let stripped = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let host = stripped.split('/').next().unwrap_or(stripped);
    if host.is_empty() { "New Tab".into() } else { host.chars().take(28).collect() }
}

/// What a page sends (`window.ipc.postMessage`): only these, cut short.
#[derive(Debug, PartialEq)]
enum Message {
    Error(String),
    Pick { selector: String, html: String, tag: String },
    PickEnded,
    AnnotateEnded,
    Record(String),
    RecordEnded,
    McpText(String),
    McpOpenLink(String),
}

fn parse(body: &str) -> Option<Message> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let text = |k: &str, max: usize| v[k].as_str().unwrap_or_default().chars().take(max).collect::<String>();
    match v["kind"].as_str()? {
        "error" => Some(Message::Error(text("text", 500))).filter(|m| !matches!(m, Message::Error(t) if t.trim().is_empty())),
        "pick" => Some(Message::Pick { selector: text("selector", 300), html: text("html", 2000), tag: text("tag", 40) }),
        "pick-ended" => Some(Message::PickEnded),
        "annotate-ended" => Some(Message::AnnotateEnded),
        "record" => Some(Message::Record(text("text", 300))).filter(|m| !matches!(m, Message::Record(t) if t.trim().is_empty())),
        "record-ended" => Some(Message::RecordEnded),
        "mcp-message" => Some(Message::McpText(text("text", 2000))).filter(|m| !matches!(m, Message::McpText(t) if t.trim().is_empty())),
        "mcp-open-link" => Some(Message::McpOpenLink(text("url", 1000))).filter(|m| matches!(m, Message::McpOpenLink(u) if is_web(u))),
        _ => None,
    }
}

/// What Pick Element quotes into the composer.
fn quote(url: &str, selector: &str, html: &str, tag: &str) -> String {
    let fence = if html.contains("```") { "````" } else { "```" };
    format!("`<{tag}>` on {url} — `{selector}`\n{fence}html\n{}\n{fence}", html.trim())
}

/// Sent with every page before its own scripts: console errors, uncaught
/// errors and rejected promises go to the panel.
const ERRORS_JS: &str = r##"(() => {
  if (window.__korupsiErrors) return; window.__korupsiErrors = true;
  const send = (t) => { try { window.ipc.postMessage(JSON.stringify({ kind: "error", text: String(t).slice(0, 500) })); } catch (_) {} };
  const show = (x) => x && x.stack ? x.stack : (typeof x === "object" ? (() => { try { return JSON.stringify(x); } catch (_) { return String(x); } })() : String(x));
  const error = console.error;
  console.error = function (...a) { send(a.map(show).join(" ")); return error.apply(this, a); };
  addEventListener("error", (e) => send(e.message + (e.filename ? " (" + e.filename + ":" + e.lineno + ")" : "")));
  addEventListener("unhandledrejection", (e) => send("Unhandled rejection: " + show(e.reason && e.reason.message || e.reason)));
})();"##;

/// Pick Element: a box follows the pointer; a click sends the element
/// instead of clicking it; Esc or a second Pick ends it.
const PICK_JS: &str = r##"(() => {
  if (window.__korupsiPick) { window.__korupsiPick(); return; }
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) {} };
  const box = document.createElement("div");
  box.style.cssText = "position:fixed;pointer-events:none;z-index:2147483647;border:2px solid #3b82f6;background:rgba(59,130,246,.15);border-radius:2px;transition:all 40ms";
  const tip = document.createElement("div");
  tip.style.cssText = "position:fixed;pointer-events:none;z-index:2147483647;font:11px ui-monospace,monospace;background:#1e293b;color:#fff;padding:2px 6px;border-radius:4px";
  document.documentElement.append(box, tip);
  const part = (el) => {
    if (el.id && /^[A-Za-z][\w-]*$/.test(el.id)) return "#" + el.id;
    let s = el.tagName.toLowerCase();
    const cls = [...el.classList].filter((c) => /^[A-Za-z_][\w-]*$/.test(c)).slice(0, 2);
    if (cls.length) s += "." + cls.join(".");
    const p = el.parentElement;
    if (p) { const same = [...p.children].filter((c) => c.tagName === el.tagName); if (same.length > 1) s += ":nth-of-type(" + (same.indexOf(el) + 1) + ")"; }
    return s;
  };
  const selector = (el) => { const out = []; for (let e = el; e && e.nodeType === 1 && out.length < 6; e = e.parentElement) { const p = part(e); out.unshift(p); if (p.startsWith("#")) break; } return out.join(" > "); };
  let at = null;
  const move = (e) => {
    at = e.target; if (!at || at === box) return;
    const r = at.getBoundingClientRect();
    Object.assign(box.style, { left: r.left + "px", top: r.top + "px", width: r.width + "px", height: r.height + "px" });
    tip.textContent = part(at) + "  " + Math.round(r.width) + "×" + Math.round(r.height);
    Object.assign(tip.style, { left: r.left + "px", top: Math.max(0, r.top - 20) + "px" });
  };
  const swallow = (e) => { e.preventDefault(); e.stopPropagation(); };
  const click = (e) => {
    swallow(e);
    const el = e.target;
    post({ kind: "pick", selector: selector(el), html: el.outerHTML.slice(0, 2000), tag: el.tagName.toLowerCase() });
    stop();
  };
  const key = (e) => { if (e.key === "Escape") { swallow(e); stop(); } };
  const stop = () => {
    removeEventListener("mousemove", move, true); removeEventListener("click", click, true);
    removeEventListener("mousedown", swallow, true); removeEventListener("mouseup", swallow, true);
    removeEventListener("keydown", key, true);
    box.remove(); tip.remove(); delete window.__korupsiPick;
    post({ kind: "pick-ended" });
  };
  addEventListener("mousemove", move, true); addEventListener("click", click, true);
  addEventListener("mousedown", swallow, true); addEventListener("mouseup", swallow, true);
  addEventListener("keydown", key, true);
  window.__korupsiPick = stop;
})();"##;

/// Freehand annotation canvas overlay: draw red highlights on the
/// page before sending a snapshot to Makelar; Esc or clicking Annotate again
/// removes the overlay.
const ANNOTATE_JS: &str = r##"(() => {
  if (window.__korupsiAnnotate) { window.__korupsiAnnotate(); return; }
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) {} };
  const canvas = document.createElement("canvas");
  canvas.style.cssText = "position:fixed;inset:0;width:100vw;height:100vh;z-index:2147483646;cursor:crosshair";
  const dpr = window.devicePixelRatio || 1;
  const resize = () => { canvas.width = innerWidth * dpr; canvas.height = innerHeight * dpr; const c = canvas.getContext("2d"); c.scale(dpr, dpr); c.strokeStyle = "#ef4444"; c.lineWidth = 3; c.lineCap = "round"; c.lineJoin = "round"; };
  resize();
  const bar = document.createElement("div");
  bar.style.cssText = "position:fixed;top:10px;right:10px;z-index:2147483647;display:flex;gap:6px;background:#1e293b;color:#fff;padding:4px 8px;border-radius:6px;font:12px system-ui,sans-serif;box-shadow:0 2px 8px rgba(0,0,0,.3)";
  const btn = (label, fn) => { const b = document.createElement("button"); b.textContent = label; b.style.cssText = "background:#334155;color:#fff;border:0;border-radius:4px;padding:2px 8px;cursor:pointer;font-size:11px"; b.onclick = fn; return b; };
  const ctx = canvas.getContext("2d");
  let drawing = false;
  canvas.onpointerdown = (e) => { drawing = true; ctx.beginPath(); ctx.moveTo(e.clientX, e.clientY); canvas.setPointerCapture(e.pointerId); };
  canvas.onpointermove = (e) => { if (!drawing) return; ctx.lineTo(e.clientX, e.clientY); ctx.stroke(); };
  canvas.onpointerup = () => { drawing = false; };
  const stop = () => {
    removeEventListener("keydown", key, true);
    canvas.remove(); bar.remove(); delete window.__korupsiAnnotate;
    post({ kind: "annotate-ended" });
  };
  const key = (e) => { if (e.key === "Escape") { e.preventDefault(); stop(); } };
  bar.append(btn("Clear", () => ctx.clearRect(0, 0, innerWidth, innerHeight)), btn("Done", stop));
  document.documentElement.append(canvas, bar);
  addEventListener("keydown", key, true);
  window.__korupsiAnnotate = stop;
})();"##;

/// DOM interaction recorder: captures clicks, input changes
/// (masking password fields), and form submits, posting each step to the panel.
const RECORD_JS: &str = r##"(() => {
  if (window.__korupsiRecord) { window.__korupsiRecord(); return; }
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) {} };
  const label = (el) => {
    if (!el || !el.tagName) return "element";
    let s = el.tagName.toLowerCase();
    if (el.id) s += "#" + el.id;
    else if (el.classList && el.classList.length) s += "." + [...el.classList].slice(0, 2).join(".");
    const txt = (el.innerText || el.getAttribute("aria-label") || el.placeholder || "").trim().replace(/\s+/g, " ").slice(0, 40);
    return txt ? `${s} ("${txt}")` : s;
  };
  const onClick = (e) => post({ kind: "record", text: "Click " + label(e.target) });
  const onChange = (e) => {
    const el = e.target; if (!el) return;
    const val = el.type === "password" ? "[redacted]" : String(el.value || "").slice(0, 80);
    post({ kind: "record", text: `Input ${label(el)} = "${val}"` });
  };
  const onSubmit = (e) => post({ kind: "record", text: "Submit " + label(e.target) });
  const stop = () => {
    removeEventListener("click", onClick, true);
    removeEventListener("change", onChange, true);
    removeEventListener("submit", onSubmit, true);
    delete window.__korupsiRecord;
    post({ kind: "record-ended" });
  };
  addEventListener("click", onClick, true);
  addEventListener("change", onChange, true);
  addEventListener("submit", onSubmit, true);
  window.__korupsiRecord = stop;
})();"##;

/// Host shim for MCP Apps `ui://` pages: handles `ui/initialize`,
/// forwards `ui/message` to Makelar chat, and `ui/open-link` to a browser tab.
const MCP_APP_SHIM_JS: &str = r##"(() => {
  if (window.__korupsiMcpApp) return; window.__korupsiMcpApp = true;
  const post = (m) => { try { window.ipc.postMessage(JSON.stringify(m)); } catch (_) {} };
  const origPost = window.postMessage.bind(window);
  window.parent = {
    postMessage(msg) {
      if (!msg || typeof msg !== "object") return;
      if (msg.method === "ui/initialize" && msg.id != null) {
        origPost({ jsonrpc: "2.0", id: msg.id, result: { hostInfo: { name: "Korupsi", version: "1.0" }, hostCapabilities: { openLinks: {}, message: {} } } }, "*");
      } else if (msg.method === "ui/message") {
        const p = msg.params || {};
        const text = typeof p.text === "string" ? p.text : (Array.isArray(p.content) ? p.content.map(c => c.text || "").join("\n") : JSON.stringify(p));
        post({ kind: "mcp-message", text });
        if (msg.id != null) origPost({ jsonrpc: "2.0", id: msg.id, result: {} }, "*");
      } else if (msg.method === "ui/open-link" && msg.params && msg.params.url) {
        post({ kind: "mcp-open-link", url: msg.params.url });
        if (msg.id != null) origPost({ jsonrpc: "2.0", id: msg.id, result: {} }, "*");
      }
    }
  };
})();"##;

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;

    use slint::{ModelRc, SharedString, VecModel};
    use wry::dpi::{LogicalPosition, LogicalSize};
    use wry::{NewWindowResponse, PageLoadEvent, Rect, WebView, WebViewBuilder, WebViewBuilderExtDarwin, WebViewExtMacOS};

    use super::{
        bounds, parse, parse_cookies, profile_store_id, quote, tab_label, Message, ANNOTATE_JS, ERRORS_JS,
        MCP_APP_SHIM_JS, PICK_JS, RECORD_JS, VIEWPORT_DESKTOP,
    };
    use crate::{AppWindow, BrowserTab};

    struct Tab {
        id: u64,
        view: WebView,
        url: String,
        title: String,
        errors: Vec<String>,
        picking: bool,
        annotating: bool,
        recording: bool,
        events: Vec<String>,
        is_mcp_app: bool,
    }

    struct Panel {
        tabs: Vec<Tab>,
        active: usize,
        viewport: i32,
        profile: String,
        shown: bool,
        next_id: u64,
    }

    impl Panel {
        fn new(viewport: i32, profile: String) -> Self {
            Self { tabs: Vec::new(), active: 0, viewport, profile, shown: true, next_id: 1 }
        }
        fn active_tab(&self) -> Option<&Tab> {
            self.tabs.get(self.active)
        }
        fn active_tab_mut(&mut self) -> Option<&mut Tab> {
            self.tabs.get_mut(self.active)
        }
        fn by_id_mut(&mut self, id: u64) -> Option<(usize, &mut Tab)> {
            self.tabs.iter_mut().enumerate().find(|(_, t)| t.id == id)
        }
    }

    crate::window::window_local! {
        static PANEL: RefCell<Option<Panel>> = RefCell::new(None);
        /// The page area (x, y, width, height), logical pixels: reported
        /// as soon as the panel shows, maybe before the view is made.
        static AREA: Cell<[f32; 4]> = const { Cell::new([0.0; 4]) };
        /// What wants the page's text (`text`).
        static TEXT_WANTED: RefCell<Option<Box<dyn FnOnce(&AppWindow, String)>>> = RefCell::new(None);
    }

    fn rect(b: [f32; 4]) -> Rect {
        Rect { position: LogicalPosition::new(b[0], b[1]).into(), size: LogicalSize::new(b[2], b[3]).into() }
    }

    fn place_all(p: &Panel) {
        let area = AREA.get();
        let has_area = area[2] > 0.0 && area[3] > 0.0;
        let b = rect(bounds(area, p.viewport));
        for (i, tab) in p.tabs.iter().enumerate() {
            let visible = p.shown && has_area && i == p.active;
            if visible {
                let _ = tab.view.set_bounds(b);
            }
            let _ = tab.view.set_visible(visible);
        }
    }

    fn build(app: &AppWindow, tab_id: u64, url: Option<&str>, html: Option<&str>, profile: &str, area: [f32; 4], is_mcp_app: bool) -> Result<WebView, String> {
        use slint::winit_030::WinitWindowAccessor;
        use slint::ComponentHandle;
        let weak = app.as_weak();
        let (on_ipc, on_load, on_title, on_new) = (weak.clone(), weak.clone(), weak.clone(), weak);
        let mut builder = WebViewBuilder::new()
            .with_bounds(rect(area))
            .with_initialization_script(ERRORS_JS)
            .with_accept_first_mouse(true)
            .with_devtools(true);
        if is_mcp_app {
            builder = builder.with_initialization_script(MCP_APP_SHIM_JS);
        }
        if profile.eq_ignore_ascii_case("incognito") {
            builder = builder.with_incognito(true);
        } else if let Some(store_id) = profile_store_id(profile) {
            builder = builder.with_data_store_identifier(store_id);
        }
        if let Some(u) = url {
            builder = builder.with_url(u);
        } else if let Some(h) = html {
            builder = builder.with_html(h);
        }
        builder = builder
            .with_ipc_handler(move |request: wry::http::Request<String>| {
                let body = request.into_body();
                let _ = on_ipc.upgrade_in_event_loop(move |app| message(&app, tab_id, &body));
            })
            .with_on_page_load_handler(move |event, url| {
                let started = matches!(event, PageLoadEvent::Started);
                let _ = on_load.upgrade_in_event_loop(move |app| loaded(&app, tab_id, started, url));
            })
            .with_document_title_changed_handler(move |title| {
                let _ = on_title.upgrade_in_event_loop(move |app| {
                    let is_active = with(|p| {
                        let active = p.active;
                        if let Some((idx, t)) = p.by_id_mut(tab_id) {
                            t.title = title;
                            return idx == active;
                        }
                        false
                    })
                    .unwrap_or(false);
                    sync_tabs(&app);
                    if is_active {
                        show_status(&app);
                    }
                });
            })
            // A link to a new window (target=_blank, window.open) opens in a new tab.
            .with_new_window_req_handler(move |url, _| {
                if super::is_web(&url) {
                    let _ = on_new.upgrade_in_event_loop(move |app| drop(new_tab(&app, &url)));
                }
                NewWindowResponse::Deny
            });
        app.window().with_winit_window(|w| builder.build_as_child(w).map_err(|e| e.to_string())).unwrap_or_else(|| Err("No window to show the page in.".into()))
    }

    fn with<R>(f: impl FnOnce(&mut Panel) -> R) -> Option<R> {
        PANEL.with(|p| p.borrow_mut().as_mut().map(f))
    }

    fn sync_tabs(app: &AppWindow) {
        let rows: Vec<BrowserTab> = with(|p| {
            p.tabs
                .iter()
                .enumerate()
                .map(|(i, t)| BrowserTab {
                    title: tab_label(&t.title, &t.url).into(),
                    url: t.url.as_str().into(),
                    active: i == p.active,
                })
                .collect()
        })
        .unwrap_or_default();
        app.set_bp_tabs(ModelRc::new(VecModel::from(rows)));
    }

    fn sync_active(app: &AppWindow) {
        let info = with(|p| {
            let t = p.active_tab()?;
            Some((
                t.url.clone(),
                t.errors.iter().map(|e| SharedString::from(e.as_str())).collect::<Vec<_>>(),
                t.picking,
                t.annotating,
                t.recording,
                p.profile.clone(),
            ))
        })
        .flatten();
        if let Some((url, errors, picking, annotating, recording, profile)) = info {
            app.set_bp_url(url.into());
            app.set_bp_errors(ModelRc::new(VecModel::from(errors)));
            app.set_bp_picking(picking);
            app.set_bp_annotating(annotating);
            app.set_bp_recording(recording);
            app.set_bp_profile(profile.into());
        }
        sync_tabs(app);
        show_status(app);
    }

    fn ensure_panel(app: &AppWindow) {
        PANEL.with(|slot| {
            if slot.borrow().is_none() {
                let vp = app.get_bp_viewport();
                let prof = app.get_bp_profile().to_string();
                let prof = if prof.is_empty() { "Default".into() } else { prof };
                *slot.borrow_mut() = Some(Panel::new(vp, prof));
            }
        });
    }

    pub fn show(app: &AppWindow, url: &str) -> Result<(), String> {
        ensure_panel(app);
        let has_active = with(|p| {
            p.shown = true;
            if let Some(t) = p.active_tab_mut() {
                t.errors.clear();
                t.picking = false;
                t.annotating = false;
                t.is_mcp_app = false;
                t.url = url.to_owned();
                let _ = t.view.load_url(url);
                place_all(p);
                return true;
            }
            false
        })
        .unwrap_or(false);
        if !has_active {
            return new_tab(app, url);
        }
        sync_active(app);
        Ok(())
    }

    pub fn new_tab(app: &AppWindow, url: &str) -> Result<(), String> {
        ensure_panel(app);
        let (tab_id, profile, viewport) = with(|p| {
            let id = p.next_id;
            p.next_id += 1;
            p.shown = true;
            (id, p.profile.clone(), p.viewport)
        })
        .ok_or("No panel")?;
        let view = build(app, tab_id, Some(url), None, &profile, bounds(AREA.get(), viewport), false)?;
        with(|p| {
            p.tabs.push(Tab {
                id: tab_id,
                view,
                url: url.to_owned(),
                title: String::new(),
                errors: Vec::new(),
                picking: false,
                annotating: false,
                recording: false,
                events: Vec::new(),
                is_mcp_app: false,
            });
            p.active = p.tabs.len() - 1;
            place_all(p);
        });
        sync_active(app);
        Ok(())
    }

    /// Shows an MCP App `ui://` HTML resource live in a browser tab.
    pub fn show_html(app: &AppWindow, title: &str, uri: &str, html: &str) -> Result<(), String> {
        ensure_panel(app);
        let (tab_id, profile, viewport) = with(|p| {
            let id = p.next_id;
            p.next_id += 1;
            p.shown = true;
            (id, p.profile.clone(), p.viewport)
        })
        .ok_or("No panel")?;
        let view = build(app, tab_id, None, Some(html), &profile, bounds(AREA.get(), viewport), true)?;
        with(|p| {
            p.tabs.push(Tab {
                id: tab_id,
                view,
                url: uri.to_owned(),
                title: title.to_owned(),
                errors: Vec::new(),
                picking: false,
                annotating: false,
                recording: false,
                events: Vec::new(),
                is_mcp_app: true,
            });
            p.active = p.tabs.len() - 1;
            place_all(p);
        });
        app.set_bp_live(true);
        app.set_bp_shown(true);
        sync_active(app);
        Ok(())
    }

    pub fn select_tab(app: &AppWindow, index: i32) {
        let idx = index.max(0) as usize;
        with(|p| {
            if idx < p.tabs.len() {
                p.active = idx;
                place_all(p);
            }
        });
        sync_active(app);
    }

    pub fn close_tab(app: &AppWindow, index: i32) {
        let idx = index.max(0) as usize;
        let empty = with(|p| {
            if idx >= p.tabs.len() {
                return p.tabs.is_empty();
            }
            p.tabs.remove(idx);
            if p.tabs.is_empty() {
                p.active = 0;
                return true;
            }
            if p.active >= p.tabs.len() {
                p.active = p.tabs.len() - 1;
            }
            place_all(p);
            false
        })
        .unwrap_or(true);
        if empty {
            app.set_bp_shown(false);
            app.set_bp_tabs(ModelRc::default());
        } else {
            sync_active(app);
        }
    }

    pub fn set_profile(app: &AppWindow, profile: &str) {
        let name = if profile.trim().is_empty() { "Default" } else { profile.trim() };
        ensure_panel(app);
        let url_to_reload = with(|p| {
            p.profile = name.to_owned();
            p.active_tab().map(|t| (t.url.clone(), t.is_mcp_app))
        })
        .flatten();
        app.set_bp_profile(name.into());
        if let Some((url, false)) = url_to_reload {
            if super::is_web(&url) {
                let (tab_id, viewport) = with(|p| {
                    let id = p.next_id;
                    p.next_id += 1;
                    (id, p.viewport)
                })
                .unwrap_or((1, VIEWPORT_DESKTOP));
                if let Ok(view) = build(app, tab_id, Some(&url), None, name, bounds(AREA.get(), viewport), false) {
                    with(|p| {
                        let active = p.active;
                        if let Some(t) = p.tabs.get_mut(active) {
                            t.id = tab_id;
                            t.view = view;
                            t.errors.clear();
                            t.picking = false;
                            t.annotating = false;
                            t.recording = false;
                        }
                        place_all(p);
                    });
                    sync_active(app);
                    app.set_bp_status(format!("Switched to profile “{name}”").into());
                }
            }
        }
    }

    pub fn import_cookies(app: &AppWindow, content: &str) -> usize {
        let parsed = parse_cookies(content);
        if parsed.is_empty() {
            app.set_bp_status("No cookies found in that file (expected Netscape cookies.txt or JSON).".into());
            return 0;
        }
        let mut count = 0usize;
        let profile = with(|p| {
            if let Some(t) = p.active_tab() {
                for c in &parsed {
                    let mut b = wry::cookie::Cookie::build((c.name.clone(), c.value.clone()))
                        .path(c.path.clone())
                        .secure(c.secure)
                        .http_only(c.http_only);
                    if !c.domain.is_empty() {
                        b = b.domain(c.domain.clone());
                    }
                    if t.view.set_cookie(&b.build()).is_ok() {
                        count += 1;
                    }
                }
            }
            p.profile.clone()
        })
        .unwrap_or_else(|| "Default".into());
        app.set_bp_status(format!("Imported {count} cookie(s) into profile “{profile}”").into());
        count
    }

    pub fn clear_browsing_data(app: &AppWindow) {
        let ok = with(|p| p.active_tab().is_some_and(|t| t.view.clear_all_browsing_data().is_ok())).unwrap_or(false);
        app.set_bp_status(if ok { "Cleared browsing data for this profile.".into() } else { "Couldn't clear browsing data.".into() });
    }

    pub fn hide() {
        with(|p| {
            p.shown = false;
            if let Some(t) = p.active_tab_mut() {
                if t.picking {
                    t.picking = false;
                    let _ = t.view.evaluate_script("window.__korupsiPick && window.__korupsiPick()");
                }
            }
            place_all(p);
        });
    }

    pub fn moved(x: f32, y: f32, w: f32, h: f32) {
        AREA.set([x, y, w, h]);
        with(|p| place_all(p));
    }

    pub fn set_viewport(viewport: i32) {
        with(|p| {
            p.viewport = viewport;
            place_all(p);
        });
    }

    pub fn nav(app: &AppWindow, what: &str) {
        let state = with(|p| {
            let t = p.active_tab_mut()?;
            let script = match what {
                "back" => "history.back()",
                "forward" => "history.forward()",
                "reload" => "location.reload()",
                "pick" => {
                    t.picking = !t.picking;
                    let _ = t.view.focus();
                    PICK_JS
                }
                "annotate" => {
                    t.annotating = !t.annotating;
                    let _ = t.view.focus();
                    ANNOTATE_JS
                }
                "record" => {
                    t.recording = !t.recording;
                    if t.recording {
                        t.events.clear();
                    }
                    RECORD_JS
                }
                "focus-app" => {
                    let _ = t.view.focus_parent();
                    ""
                }
                _ => "",
            };
            if !script.is_empty() {
                let _ = t.view.evaluate_script(script);
            }
            Some((t.picking, t.annotating, t.recording, t.events.len()))
        })
        .flatten();
        if let Some((picking, annotating, recording, recorded_len)) = state {
            app.set_bp_picking(picking);
            app.set_bp_annotating(annotating);
            app.set_bp_recording(recording);
            match what {
                "pick" if picking => app.set_bp_status("Click an element on the page to quote it in the message box (Esc: stop)".into()),
                "annotate" if annotating => app.set_bp_status("Draw on the page, then click Send Snapshot & Errors (Esc: stop)".into()),
                "record" if recording => app.set_bp_status("Recording clicks and inputs… click Stop when done".into()),
                "record" if !recording => app.set_bp_status(format!("Recorded {recorded_len} step(s) — click Send Snapshot & Errors to share with Makelar").into()),
                _ => {}
            }
        }
    }

    fn loaded(app: &AppWindow, tab_id: u64, started: bool, url: String) {
        let is_active = with(|p| {
            let active = p.active;
            let (idx, t) = p.by_id_mut(tab_id)?;
            if started {
                t.errors.clear();
                t.picking = false;
                t.annotating = false;
            }
            if !t.is_mcp_app {
                t.url = url.clone();
            }
            Some(idx == active)
        })
        .flatten()
        .unwrap_or(false);
        sync_tabs(app);
        if !is_active {
            return;
        }
        app.set_bp_url(url.into());
        app.set_bp_busy(started);
        if started {
            app.set_bp_errors(ModelRc::default());
            app.set_bp_picking(false);
            app.set_bp_annotating(false);
        }
        show_status(app);
    }

    fn show_status(app: &AppWindow) {
        let Some((url, title, errors, profile, recorded)) = with(|p| {
            let t = p.active_tab()?;
            Some((t.url.clone(), t.title.clone(), t.errors.len(), p.profile.clone(), t.events.len()))
        })
        .flatten() else {
            return;
        };
        let page = if title.is_empty() { url } else { format!("{title} — {url}") };
        let rec = if recorded > 0 { format!(" · {recorded} step(s)") } else { String::new() };
        let prof = if profile != "Default" { format!(" [{profile}]") } else { String::new() };
        app.set_bp_status(format!("{page}{prof} · {errors} console error(s){rec}").into());
    }

    fn message(app: &AppWindow, tab_id: u64, body: &str) {
        match parse(body) {
            Some(Message::Error(text)) => {
                let res = with(|p| {
                    let active = p.active;
                    let (idx, t) = p.by_id_mut(tab_id)?;
                    if t.errors.len() < 50 {
                        t.errors.push(text);
                    }
                    let rows = t.errors.iter().map(|e| SharedString::from(e.as_str())).collect::<Vec<_>>();
                    Some((idx == active, rows))
                })
                .flatten();
                if let Some((true, rows)) = res {
                    app.set_bp_errors(ModelRc::new(VecModel::from(rows)));
                    show_status(app);
                }
            }
            Some(Message::Pick { selector, html, tag }) => {
                let url = with(|p| {
                    let (_, t) = p.by_id_mut(tab_id)?;
                    std::mem::take(&mut t.picking).then(|| t.url.clone())
                })
                .flatten();
                let Some(url) = url else { return };
                app.set_bp_picking(false);
                let text = quote(&url, &selector, &html, &tag);
                let status = if crate::quote_chat_selection(app, &text) {
                    format!("Quoted <{tag}> in the message box: add what to change")
                } else if arboard::Clipboard::new().and_then(|mut c| c.set_text(text)).is_ok() {
                    format!("No chat open to quote into: copied <{tag}> to the clipboard")
                } else {
                    "No chat open to quote into".to_owned()
                };
                app.set_bp_status(status.into());
            }
            Some(Message::PickEnded) => {
                if with(|p| p.by_id_mut(tab_id).map(|(_, t)| std::mem::take(&mut t.picking))) == Some(Some(true)) {
                    app.set_bp_picking(false);
                    show_status(app);
                }
            }
            Some(Message::AnnotateEnded) => {
                if with(|p| p.by_id_mut(tab_id).map(|(_, t)| std::mem::take(&mut t.annotating))) == Some(Some(true)) {
                    app.set_bp_annotating(false);
                    show_status(app);
                }
            }
            Some(Message::Record(step)) => {
                let is_active = with(|p| {
                    let active = p.active;
                    let (idx, t) = p.by_id_mut(tab_id)?;
                    if t.recording && t.events.len() < 100 {
                        t.events.push(step);
                    }
                    Some(idx == active)
                })
                .flatten()
                .unwrap_or(false);
                if is_active {
                    show_status(app);
                }
            }
            Some(Message::RecordEnded) => {
                if with(|p| p.by_id_mut(tab_id).map(|(_, t)| std::mem::take(&mut t.recording))) == Some(Some(true)) {
                    app.set_bp_recording(false);
                    show_status(app);
                }
            }
            Some(Message::McpText(text)) => {
                let allowed = with(|p| p.by_id_mut(tab_id).is_some_and(|(_, t)| t.is_mcp_app)).unwrap_or(false);
                if allowed {
                    let _ = crate::quote_chat_selection(app, &text);
                    app.set_bp_status("MCP App sent a message to the composer.".into());
                }
            }
            Some(Message::McpOpenLink(url)) => {
                let allowed = with(|p| p.by_id_mut(tab_id).is_some_and(|(_, t)| t.is_mcp_app)).unwrap_or(false);
                if allowed {
                    let _ = new_tab(app, &url);
                }
            }
            None => {}
        }
    }

    /// A script run in the active page (bench.rs).
    pub fn eval(js: &str) {
        with(|p| {
            if let Some(t) = p.active_tab() {
                let _ = t.view.evaluate_script(js);
            }
        });
    }

    /// The area asked for, the active view's frame (x, y, w, h), and whether it shows.
    pub type Frame = ([f32; 4], (f64, f64, f64, f64), bool);

    /// The area asked for and the active view's frame in its parent (bench.rs).
    pub fn frame() -> Option<Frame> {
        with(|p| {
            let view = p.active_tab()?.view.webview();
            let f = view.frame();
            Some((AREA.get(), (f.origin.x, f.origin.y, f.size.width, f.size.height), view.isHidden()))
        })
        .flatten()
    }

    /// The active page's URL, console errors, and recorded steps.
    pub fn page() -> Option<(String, Vec<String>)> {
        with(|p| {
            let t = p.active_tab()?;
            Some((t.url.clone(), t.errors.clone()))
        })
        .flatten()
    }

    /// Recorded interaction steps on the active tab.
    pub fn recorded_events() -> Vec<String> {
        with(|p| p.active_tab().map(|t| t.events.clone()).unwrap_or_default()).unwrap_or_default()
    }

    /// The active page's visible text (first 1200 characters), then `done`.
    pub fn text(app: &AppWindow, done: impl FnOnce(&AppWindow, String) + 'static) {
        TEXT_WANTED.with(|t| *t.borrow_mut() = Some(Box::new(done)));
        let weak = app.as_weak();
        let asked = with(|p| {
            p.active_tab().map(|t| {
                t.view.evaluate_script_with_callback("(document.body && document.body.innerText || '').slice(0, 1200)", move |json| {
                    let text: String = serde_json::from_str(&json).unwrap_or_default();
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        if let Some(done) = TEXT_WANTED.with(|t| t.borrow_mut().take()) {
                            done(&app, text);
                        }
                    });
                })
            })
        })
        .flatten();
        if !matches!(asked, Some(Ok(()))) {
            if let Some(done) = TEXT_WANTED.with(|t| t.borrow_mut().take()) {
                done(app, String::new());
            }
        }
    }

    /// A PNG of what the active view shows, written to `to`, then `done(ok)`.
    pub fn snapshot(to: PathBuf, done: impl FnOnce(bool) + 'static) {
        use block2::RcBlock;
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let Some(view) = with(|p| p.active_tab().map(|t| t.view.webview())).flatten() else { return done(false) };
        let done = RefCell::new(Some(done));
        let handler = RcBlock::new(move |image: *mut AnyObject, _error: *mut AnyObject| {
            // SAFETY: `image` is the non-NULL NSImage WebKit hands the completion handler.
            let ok = !image.is_null() && unsafe { write_png(image, &to) };
            if let Some(done) = done.borrow_mut().take() {
                done(ok);
            }
        });
        let none: *mut AnyObject = std::ptr::null_mut();
        // SAFETY: a live WKWebView on the main thread; `handler` is retained by WebKit until it runs.
        unsafe {
            let _: () = msg_send![&*view, takeSnapshotWithConfiguration: none, completionHandler: &*handler];
        }

        /// An NSImage as a PNG file: TIFF → bitmap → PNG.
        ///
        /// # Safety
        ///
        /// `image` is a live NSImage.
        unsafe fn write_png(image: *mut AnyObject, to: &std::path::Path) -> bool {
            let tiff: *mut AnyObject = msg_send![image, TIFFRepresentation];
            if tiff.is_null() {
                return false;
            }
            let rep: *mut AnyObject = msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff];
            if rep.is_null() {
                return false;
            }
            let props: *mut AnyObject = msg_send![class!(NSDictionary), dictionary];
            // NSBitmapImageFileTypePNG.
            let png: *mut AnyObject = msg_send![rep, representationUsingType: 4usize, properties: props];
            if png.is_null() {
                return false;
            }
            let bytes: *const u8 = msg_send![png, bytes];
            let len: usize = msg_send![png, length];
            if bytes.is_null() {
                return false;
            }
            // SAFETY: NSData's `bytes` is `length` bytes, alive while `png` is.
            std::fs::write(to, unsafe { std::slice::from_raw_parts(bytes, len) }).is_ok()
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::path::PathBuf;

    use crate::AppWindow;

    pub fn show(_app: &AppWindow, _url: &str) -> Result<(), String> {
        Err("Live pages are macOS only for now.".into())
    }
    pub fn new_tab(_app: &AppWindow, _url: &str) -> Result<(), String> {
        Err("Live pages are macOS only for now.".into())
    }
    pub fn show_html(_app: &AppWindow, _title: &str, _uri: &str, _html: &str) -> Result<(), String> {
        Err("Live pages are macOS only for now.".into())
    }
    pub fn select_tab(_app: &AppWindow, _index: i32) {}
    pub fn close_tab(_app: &AppWindow, _index: i32) {}
    pub fn set_profile(_app: &AppWindow, _profile: &str) {}
    pub fn import_cookies(_app: &AppWindow, _content: &str) -> usize {
        0
    }
    pub fn clear_browsing_data(_app: &AppWindow) {}
    pub fn hide() {}
    pub fn moved(_x: f32, _y: f32, _w: f32, _h: f32) {}
    pub fn set_viewport(_viewport: i32) {}
    pub fn nav(_app: &AppWindow, _what: &str) {}
    pub fn page() -> Option<(String, Vec<String>)> {
        None
    }
    pub fn recorded_events() -> Vec<String> {
        Vec::new()
    }
    pub fn eval(_js: &str) {}
    pub fn frame() -> Option<([f32; 4], (f64, f64, f64, f64), bool)> {
        None
    }
    pub fn text(app: &AppWindow, done: impl FnOnce(&AppWindow, String) + 'static) {
        done(app, String::new())
    }
    pub fn snapshot(_to: PathBuf, done: impl FnOnce(bool) + 'static) {
        done(false)
    }
}

/// Shows `url` live in the panel; false (and the live view hidden) when it
/// can't: not macOS, not a web page, or the view failed.
pub fn show(app: &AppWindow, url: &str) -> bool {
    if !available() || !is_web(url) {
        hide();
        app.set_bp_live(false);
        return false;
    }
    match imp::show(app, url) {
        Ok(()) => {
            app.set_bp_live(true);
            true
        }
        Err(e) => {
            eprintln!("web panel: {e}");
            hide();
            app.set_bp_live(false);
            app.set_bp_status(format!("Live page failed ({e}); showing a capture").into());
            false
        }
    }
}

/// Shows an MCP App `ui://` HTML resource live in the panel.
pub fn show_mcp_app(app: &AppWindow, title: &str, uri: &str, html: &str) -> bool {
    if !available() {
        return false;
    }
    match imp::show_html(app, title, uri, html) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("mcp app: {e}");
            app.set_bp_status(format!("MCP App failed ({e})").into());
            false
        }
    }
}

pub use imp::{
    clear_browsing_data, close_tab, eval, frame, hide, import_cookies, moved, nav, new_tab, page,
    recorded_events, select_tab, set_profile, set_viewport, snapshot, text,
};

/// Where a live page's snapshot goes.
pub fn snapshot_path() -> PathBuf {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or_default();
    std::env::temp_dir().join(format!("korupsi-bp-live-{}-{stamp}.png", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_fills_the_page_area_or_tablet_or_phone_width() {
        assert_eq!(bounds([10.0, 50.0, 1000.0, 600.0], VIEWPORT_DESKTOP), [10.0, 50.0, 1000.0, 600.0]);
        assert_eq!(bounds([10.0, 50.0, 1000.0, 600.0], VIEWPORT_TABLET), [126.0, 50.0, 768.0, 600.0]);
        assert_eq!(bounds([10.0, 50.0, 800.0, 600.0], VIEWPORT_MOBILE), [215.0, 50.0, 390.0, 600.0]);
        assert_eq!(bounds([10.0, 50.0, 300.0, 600.0], VIEWPORT_MOBILE), [10.0, 50.0, 300.0, 600.0], "narrower than a phone: all of it");
    }

    #[test]
    fn a_page_sends_only_known_messages() {
        assert_eq!(parse(r#"{"kind":"error","text":"x is undefined"}"#), Some(Message::Error("x is undefined".into())));
        assert_eq!(parse(r#"{"kind":"error","text":"  "}"#), None);
        assert_eq!(parse(r#"{"kind":"record","text":"Click button#save"}"#), Some(Message::Record("Click button#save".into())));
        assert_eq!(parse(r#"{"kind":"annotate-ended"}"#), Some(Message::AnnotateEnded));
        assert_eq!(parse(r#"{"kind":"mcp-message","text":"Apply filter"}"#), Some(Message::McpText("Apply filter".into())));
        assert_eq!(parse(r#"{"kind":"mcp-open-link","url":"https://example.com"}"#), Some(Message::McpOpenLink("https://example.com".into())));
        assert_eq!(parse(r#"{"kind":"mcp-open-link","url":"file:///etc/passwd"}"#), None);
        assert_eq!(parse(r#"{"kind":"send","prompt":"rm -rf"}"#), None);
        assert_eq!(parse("not json"), None);
        let Some(Message::Pick { html, .. }) = parse(&format!(r#"{{"kind":"pick","selector":"a","tag":"a","html":"{}"}}"#, "x".repeat(5000))) else { panic!() };
        assert_eq!(html.len(), 2000, "cut short");
    }

    #[test]
    fn a_picked_element_is_quoted_with_where_it_is() {
        let q = quote("http://localhost:5173/", "main > button.save", "<button class=\"save\">Save</button>", "button");
        assert!(q.starts_with("`<button>` on http://localhost:5173/ — `main > button.save`\n```html\n<button"));
        assert!(quote("u", "s", "<pre>```</pre>", "pre").contains("````html"), "a fence inside gets a longer one");
    }

    #[test]
    fn named_profiles_get_stable_distinct_store_ids() {
        assert_eq!(profile_store_id("Default"), None);
        assert_eq!(profile_store_id("Incognito"), None);
        let work = profile_store_id("Work").unwrap();
        let personal = profile_store_id("Personal").unwrap();
        assert_eq!(work, profile_store_id("Work").unwrap());
        assert_ne!(work, personal);
        assert_eq!(work[6] >> 4, 4, "UUID v4 nibble");
        assert_eq!(work[8] >> 6, 2, "RFC 4122 variant");
    }

    #[test]
    fn imports_netscape_and_json_cookies() {
        let netscape = "# Netscape HTTP Cookie File\n.example.com\tTRUE\t/\tTRUE\t0\tsid\tabc123\n#HttpOnly_localhost\tFALSE\t/app\tFALSE\t0\ttoken\txyz\n";
        let cookies = parse_cookies(netscape);
        assert_eq!(cookies.len(), 2);
        assert_eq!((cookies[0].name.as_str(), cookies[0].domain.as_str(), cookies[0].secure, cookies[0].http_only), ("sid", ".example.com", true, false));
        assert_eq!((cookies[1].name.as_str(), cookies[1].domain.as_str(), cookies[1].path.as_str(), cookies[1].http_only), ("token", "localhost", "/app", true));

        let json = r#"[{"name":"auth","value":"v1","domain":"app.local","path":"/","secure":true,"httpOnly":true}]"#;
        let jcookies = parse_cookies(json);
        assert_eq!(jcookies.len(), 1);
        assert_eq!((jcookies[0].name.as_str(), jcookies[0].value.as_str(), jcookies[0].http_only), ("auth", "v1", true));
    }

    #[test]
    fn tab_label_uses_title_else_host() {
        assert_eq!(tab_label("Dashboard", "http://localhost:3000"), "Dashboard");
        assert_eq!(tab_label("", "https://github.com/org/repo"), "github.com");
        assert_eq!(tab_label("", ""), "New Tab");
    }
}
