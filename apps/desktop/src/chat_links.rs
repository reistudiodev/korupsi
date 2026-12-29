//! `korupsi://` links opened from outside the app (a browser bookmark, a
//! dashboard, a script): `korupsi://korupsi-bot/<bot>[/<thread>]` opens that
//! Korupsi Bot chat (Copy Chat Link writes it, plugins/korupsi-bot store/threads.rs).
//!
//! How a link arrives:
//! - macOS: Launch Services sends the running app (or the one it starts) a
//!   GetURL Apple Event; the scheme is declared in Info.plist
//!   (scripts/build-desktop-dmg.sh).
//! - Windows and Linux: the OS starts the program with the link as its
//!   argument (registered in HKCU at start, `register_scheme`; on Linux by the
//!   desktop entry of scripts/build-desktop-package.sh). When a copy is
//!   already running, the new one hands it the link over a loopback socket
//!   (`forward`) and exits, so there's one Korupsi Bot per user.
//!
//! Either way the link reaches `main::open_chat_link` on the UI thread.

pub const SCHEME: &str = "korupsi://";

/// Whether a program argument is a link rather than a folder.
pub fn is_link(arg: &str) -> bool {
    arg.starts_with(SCHEME)
}

/// `korupsi://browse/<url>` (the terminal's `BROWSER`): the
/// http(s) page to show in the browser preview.
pub fn browse_url(url: &str) -> Option<&str> {
    let page = url.strip_prefix(SCHEME)?.strip_prefix("browse/")?;
    (page.starts_with("http://") || page.starts_with("https://")).then_some(page)
}

/// What follows `korupsi://korupsi-bot/`: the plugin's `open_link:` argument.
pub fn korupsi_bot_rest(url: &str) -> Option<&str> {
    url.strip_prefix(SCHEME)?.strip_prefix("korupsi-bot/")
}

/// A `korupsi://makelar/…` link: Vibe in a folder, as
/// Claude Desktop's prompt links. A prompt only fills the
/// composer: it is never sent without the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MakelarLink {
    /// `new?folder=…&q=…&engine=…`: a new conversation, `q` in its composer.
    /// Also `repo=<path>` for the folder,
    /// `provider=` for the engine, `model=`, and `pr=<number or URL>` the
    /// prompt is about.
    New { folder: Option<std::path::PathBuf>, prompt: String, engine: Option<String>, stripped: bool, model: Option<String>, pr: Option<String> },
    /// `session/<id>?folder=…`: that conversation.
    Session { id: String, folder: Option<std::path::PathBuf> },
    /// `project/<path>`: the folder in Vibe.
    Project(std::path::PathBuf),
}

/// The link Copy Link writes for conversation `id` in `folder`:
/// `korupsi://makelar/session/<id>?folder=<folder>`.
pub fn session_link(id: &str, folder: &std::path::Path) -> String {
    format!("{SCHEME}makelar/session/{}?folder={}", encode(id), encode(&folder.to_string_lossy()))
}

/// `text` with everything but unreserved characters and `/` as `%xx`.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The longest prompt a link fills in.
pub const MAX_PROMPT: usize = 8000;

/// What a `korupsi://makelar/…` link asks for; None for any other link.
pub fn makelar(url: &str) -> Option<MakelarLink> {
    let rest = url.strip_prefix(SCHEME)?.strip_prefix("makelar/")?;
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let param = |key: &str| {
        query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| decode(v)).filter(|v| !v.is_empty())
    };
    // A repository given as a local folder (a clone URL isn't a folder here).
    let repo = param("repo").filter(|r| r.starts_with('/') || r.starts_with("~/") || r.chars().nth(1) == Some(':'));
    let folder = param("folder").or(repo).map(|f| match f.strip_prefix("~/").zip(korupsi_plugin_sdk::home_dir()) {
        Some((rest, home)) => home.join(rest),
        None => std::path::PathBuf::from(f),
    });
    match path.trim_end_matches('/') {
        "new" | "prompt" => {
            let raw = param("q").or_else(|| param("prompt")).or_else(|| param("text")).unwrap_or_default();
            let (prompt, stripped) = visible(&raw);
            let pr = param("pr").map(|p| visible(&p).0);
            Some(MakelarLink::New {
                folder,
                prompt: prompt.chars().take(MAX_PROMPT).collect(),
                engine: param("engine").or_else(|| param("provider")),
                stripped,
                model: param("model"),
                pr,
            })
        }
        p => {
            if let Some(id) = p.strip_prefix("session/").map(decode).filter(|id| !id.is_empty() && !id.contains('/')) {
                Some(MakelarLink::Session { id, folder })
            } else {
                p.strip_prefix("project/").map(decode).filter(|f| !f.is_empty()).map(|f| MakelarLink::Project(f.into()))
            }
        }
    }
}

/// A link's part with `%xx` and `+` (a space) decoded.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `text` without the characters a reader can't see (zero-width, bidi
/// overrides, tag characters) that could hide instructions in a prompt,
/// and whether there were any.
fn visible(text: &str) -> (String, bool) {
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}' | '\u{E0000}'..='\u{E007F}');
    let kept: String = text.chars().filter(|&c| !hidden(c)).collect();
    let stripped = kept.len() != text.len();
    (kept, stripped)
}

/// Starts taking links from the OS (and, off macOS, from later copies of
/// the program); each runs `open` on the UI thread.
pub fn listen(open: fn(String)) {
    #[cfg(target_os = "macos")]
    apple_event::install(open);
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(windows)]
        register_scheme();
        loopback::serve(open);
    }
}

/// Hands `url` to a copy of the program that is already running. True when
/// it took it (this copy then exits). Never on macOS: Launch Services
/// already sends links to the running app.
pub fn forward(url: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = url;
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        loopback::send(url)
    }
}

/// On the UI thread, now or once the event loop runs.
fn deliver(open: fn(String), url: String) {
    if let Err(e) = slint::invoke_from_event_loop(move || open(url)) {
        eprintln!("chat link: {e}");
    }
}

#[cfg(target_os = "macos")]
mod apple_event {
    use std::sync::OnceLock;

    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::{define_class, msg_send, sel, AllocAnyThread};
    use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager};

    static OPEN: OnceLock<fn(String)> = OnceLock::new();

    /// 'GURL', both the event class (kInternetEventClass) and id (kAEGetURL).
    const GURL: u32 = u32::from_be_bytes(*b"GURL");
    /// '----', the event's direct object: the URL.
    const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "KorupsiChatLinkHandler"]
        struct Handler;

        impl Handler {
            #[unsafe(method(handleGetURLEvent:withReplyEvent:))]
            fn handle(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
                let url = event.paramDescriptorForKeyword(DIRECT_OBJECT).and_then(|d| d.stringValue()).map(|s| s.to_string());
                if let (Some(url), Some(open)) = (url, OPEN.get()) {
                    super::deliver(*open, url);
                }
            }
        }
    );

    /// Before the event loop starts, so a link that launched the app is
    /// caught too (Launch Services sends it once the app has launched).
    pub fn install(open: fn(String)) {
        if OPEN.set(open).is_err() {
            return;
        }
        let this = Handler::alloc().set_ivars(());
        // SAFETY: `init` on a freshly allocated `Handler`, as `NSObject` subclasses require.
        let handler: Retained<Handler> = unsafe { msg_send![super(this), init] };
        // SAFETY: registers a live handler for GetURL events; the handler is kept for the app's lifetime.
        unsafe {
            NSAppleEventManager::sharedAppleEventManager().setEventHandler_andSelector_forEventClass_andEventID(
                &handler,
                sel!(handleGetURLEvent:withReplyEvent:),
                GURL,
                GURL,
            );
        }
        // The manager doesn't keep its handler: it lives as long as the app.
        std::mem::forget(handler);
    }
}

// Built for tests on macOS too, so its test runs here.
#[cfg(any(not(target_os = "macos"), test))]
#[cfg_attr(target_os = "macos", expect(dead_code, reason = "macOS gets links as Apple Events, not over the socket"))]
mod loopback {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::time::Duration;

    /// The first line a copy sends, and the running one's answer: a stale
    /// port file pointing at some other program reads neither.
    const HELLO: &str = "korupsi-chat-link 1";
    const TOOK: &str = "ok";

    fn port_file() -> Option<PathBuf> {
        crate::recent::settings_dir().map(|d| d.join("chat-link.port"))
    }

    pub fn serve(open: fn(String)) {
        if let Some(file) = port_file() {
            serve_at(file, open);
        }
    }

    fn serve_at(file: PathBuf, open: fn(String)) {
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else { return };
        let Ok(addr) = listener.local_addr() else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&file, addr.port().to_string()).is_err() {
            return;
        }
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if let Some(url) = take(stream) {
                    super::deliver(open, url);
                }
            }
        });
    }

    /// One link from a later copy: `HELLO`, then the link, each on a line.
    fn take(stream: TcpStream) -> Option<String> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line.trim_end() != HELLO {
            return None;
        }
        line.clear();
        reader.read_line(&mut line).ok()?;
        let url = line.trim_end().to_string();
        if !super::is_link(&url) {
            return None;
        }
        let _ = (&stream).write_all(format!("{TOOK}\n").as_bytes());
        Some(url)
    }

    pub fn send(url: &str) -> bool {
        port_file().is_some_and(|f| send_to(&f, url))
    }

    fn send_to(file: &std::path::Path, url: &str) -> bool {
        let Some(port) = std::fs::read_to_string(file).ok().and_then(|p| p.trim().parse::<u16>().ok()) else {
            return false;
        };
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else { return false };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        if stream.write_all(format!("{HELLO}\n{url}\n").as_bytes()).is_err() {
            return false;
        }
        let mut answer = String::new();
        BufReader::new(stream).read_line(&mut answer).is_ok() && answer.trim_end() == TOOK
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_later_copy_hands_its_link_to_the_running_one() {
            let dir = std::env::temp_dir().join(format!("korupsi-links-{}", std::process::id()));
            let file = dir.join("chat-link.port");
            // No event loop in tests: the running copy's answer is the check.
            super::serve_at(file.clone(), |_| {});
            assert!(super::send_to(&file, "korupsi://korupsi-bot/bolt/t1"));
            assert!(!super::send_to(&file, "/not/a/link"), "only links are taken");
            assert!(!super::send_to(&dir.join("missing.port"), "korupsi://korupsi-bot/bolt"));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// `korupsi://` opens this program (HKCU, no admin): written at each start
/// so a moved or updated copy stays the one links open.
#[cfg(windows)]
fn register_scheme() {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let command = format!("\"{}\" \"%1\"", exe.display());
    let values: [(&str, Option<&str>, &str); 3] = [
        (r"Software\Classes\korupsi", None, "URL:Korupsi Chat Link"),
        (r"Software\Classes\korupsi", Some("URL Protocol"), ""),
        (r"Software\Classes\korupsi\shell\open\command", None, &command),
    ];
    for (key, name, data) in values {
        let (key, data) = (wide(key), wide(data));
        let name = name.map(wide);
        let name_ptr = name.as_ref().map_or(std::ptr::null(), |n| n.as_ptr());
        // SAFETY: NUL-terminated UTF-16 strings that live across the call; `data.len() * 2` is its size in bytes.
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name_ptr, REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_korupsi_bot_links_name_a_chat() {
        assert!(is_link("korupsi://korupsi-bot/bolt/t1"));
        assert!(!is_link("/Users/me/project"));
        assert_eq!(korupsi_bot_rest("korupsi://korupsi-bot/bolt/t1"), Some("bolt/t1"));
        assert_eq!(korupsi_bot_rest("korupsi://pair?host=x"), None);
        assert_eq!(browse_url("korupsi://browse/http://localhost:5173/?a=1#x"), Some("http://localhost:5173/?a=1#x"));
        assert_eq!(browse_url("korupsi://browse/file:///etc/passwd"), None, "web pages only");
    }

    #[test]
    fn a_copied_session_link_opens_that_session() {
        let link = super::session_link("abc-123", std::path::Path::new("/Users/me/my app&co"));
        assert_eq!(link, "korupsi://makelar/session/abc-123?folder=/Users/me/my%20app%26co");
        assert_eq!(makelar(&link), Some(MakelarLink::Session { id: "abc-123".into(), folder: Some(std::path::PathBuf::from("/Users/me/my app&co")) }));
    }

    #[test]
    fn makelar_links_say_what_to_open() {
        use std::path::PathBuf;
        assert_eq!(
            makelar("korupsi://makelar/new?folder=%2FUsers%2Fme%2Fapp&q=Fix+the+build%21&engine=codex"),
            Some(MakelarLink::New { folder: Some(PathBuf::from("/Users/me/app")), prompt: "Fix the build!".into(), engine: Some("codex".into()), stripped: false, model: None, pr: None })
        );
        assert_eq!(makelar("korupsi://makelar/new"), Some(MakelarLink::New { folder: None, prompt: String::new(), engine: None, stripped: false, model: None, pr: None }));
        // The alternative parameter names.
        assert_eq!(
            makelar("korupsi://makelar/prompt?repo=%2Fcode%2Fapi&text=Review+it&provider=claude&model=opus&pr=42"),
            Some(MakelarLink::New { folder: Some(PathBuf::from("/code/api")), prompt: "Review it".into(), engine: Some("claude".into()), stripped: false, model: Some("opus".into()), pr: Some("42".into()) })
        );
        let Some(MakelarLink::New { folder, .. }) = makelar("korupsi://makelar/new?repo=https://github.com/me/app") else { panic!() };
        assert_eq!(folder, None, "a clone URL isn't a folder");
        assert_eq!(
            makelar("korupsi://makelar/session/abc-123?folder=/w"),
            Some(MakelarLink::Session { id: "abc-123".into(), folder: Some(PathBuf::from("/w")) })
        );
        assert_eq!(makelar("korupsi://makelar/project/%2Ftmp%2Fx%20y"), Some(MakelarLink::Project(PathBuf::from("/tmp/x y"))));
        assert_eq!(makelar("korupsi://makelar/session/"), None);
        assert_eq!(makelar("korupsi://korupsi-bot/b1"), None);
        assert_eq!(makelar("korupsi://makelar/delete-everything"), None);
    }

    #[test]
    fn a_links_prompt_loses_hidden_characters_and_stays_short() {
        let Some(MakelarLink::New { prompt, stripped, .. }) = makelar("korupsi://makelar/new?q=hi%E2%80%8B%20there%F3%A0%80%81") else { panic!() };
        assert_eq!((prompt.as_str(), stripped), ("hi there", true));
        let long = "a".repeat(MAX_PROMPT + 50);
        let Some(MakelarLink::New { prompt, .. }) = makelar(&format!("korupsi://makelar/new?q={long}")) else { panic!() };
        assert_eq!(prompt.chars().count(), MAX_PROMPT);
    }
}
