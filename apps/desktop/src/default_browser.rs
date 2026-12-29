//! Korupsi as the default web browser (macOS only).
//!
//! Info.plist claims `http` and `https` (scripts/build-desktop-dmg.sh), so
//! the app can be picked in System Settings ▸ Desktop & Dock or from
//! Settings ▸ General ▸ Web Browser here. A page then arrives as a GetURL
//! Apple Event (chat_links.rs) and reaches `main::open_chat_link`: it
//! shows live in the chat window's browser panel (web_panel.rs), or with
//! no window past its welcome page goes on to the browser Korupsi took
//! over from. That one is written to
//! `~/.korupsi/browser-fallback` (`korupsi_plugin_sdk::sys`), so pages the
//! app opens itself go there too instead of coming back.

use korupsi_plugin_sdk::sys::{browser_fallback, browser_fallback_file};

/// Where a page goes when nothing names the browser to hand it to.
const SAFARI: &str = "com.apple.Safari";

/// What Settings shows: Korupsi is the default, and the other browser
/// (the one taken over from, else the default).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub ours: bool,
    pub other: String,
}

/// None where Korupsi can't be the default browser: not macOS, or not run
/// from the installed app (no bundle id to register).
pub fn status() -> Option<Status> {
    let me = imp::own_id()?;
    let current = imp::handler("http");
    let ours = current.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&me));
    let other = if ours { browser_fallback().unwrap_or_else(|| SAFARI.into()) } else { current.unwrap_or_else(|| SAFARI.into()) };
    Some(Status { ours, other: name(&other) })
}

/// Asks macOS to make Korupsi the default browser (it asks the user to
/// confirm), noting the current one to hand other pages to.
pub fn make_default() -> Result<(), String> {
    let me = imp::own_id().ok_or("Only the installed app can be the default browser.")?;
    let current = imp::handler("http").filter(|c| !c.eq_ignore_ascii_case(&me)).unwrap_or_else(|| SAFARI.into());
    write_fallback(Some(&current))?;
    for scheme in ["http", "https"] {
        imp::set_handler(scheme, &me)?;
    }
    Ok(())
}

/// Gives http and https back to the browser Korupsi took over from.
pub fn give_back() -> Result<(), String> {
    let other = browser_fallback().unwrap_or_else(|| SAFARI.into());
    for scheme in ["http", "https"] {
        imp::set_handler(scheme, &other)?;
    }
    write_fallback(None)
}

/// At start: forget the other browser once Korupsi isn't the default (the
/// user picked another in System Settings, or said no to macOS's
/// question); name Safari when Korupsi is and nothing is noted, so a page
/// never goes round in a loop.
pub fn tidy() {
    let Some(s) = status() else { return };
    match (s.ours, browser_fallback().is_some()) {
        (false, true) => drop(write_fallback(None)),
        (true, false) => drop(write_fallback(Some(SAFARI))),
        _ => {}
    }
}

/// A page another app opened: in a chat window's browser panel (`show`,
/// false when there's none), else in the other browser. Without the live
/// page (web_panel.rs) the panel only shows a capture: then only a local
/// dev server's page goes there.
pub fn route(url: &str, show: impl FnOnce(&str) -> bool) {
    if (crate::web_panel::available() || is_local(url)) && show(url) {
        return;
    }
    let other = browser_fallback().or_else(|| status().filter(|s| s.ours).map(|_| SAFARI.to_owned()));
    match other {
        // `open -b`: plain `open` would hand it straight back to Korupsi.
        Some(id) => drop(std::process::Command::new("open").args(["-b", &id, url]).spawn()),
        None => korupsi_plugin_sdk::sys::open_url(url),
    }
}

/// A page of this computer or the local network: a dev server's.
fn is_local(url: &str) -> bool {
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).unwrap_or_default();
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(v6) = host.strip_prefix('[') { v6.split(']').next().unwrap_or_default() } else { host.split(':').next().unwrap_or_default() };
    let host = host.to_ascii_lowercase();
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0" | "::1") || host.ends_with(".localhost") || host.ends_with(".local")
}

fn write_fallback(id: Option<&str>) -> Result<(), String> {
    let file = browser_fallback_file().ok_or("No home folder.")?;
    match id {
        Some(id) => {
            if let Some(dir) = file.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&file, id).map_err(|e| e.to_string())
        }
        None => match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        },
    }
}

/// A browser's name from its bundle id.
fn name(id: &str) -> String {
    let known = [
        ("com.apple.safari", "Safari"),
        ("com.apple.safaritechnologypreview", "Safari Technology Preview"),
        ("com.google.chrome", "Google Chrome"),
        ("com.google.chrome.canary", "Chrome Canary"),
        ("org.mozilla.firefox", "Firefox"),
        ("company.thebrowser.browser", "Arc"),
        ("com.microsoft.edgemac", "Microsoft Edge"),
        ("com.brave.browser", "Brave"),
        ("com.operasoftware.opera", "Opera"),
        ("com.vivaldi.vivaldi", "Vivaldi"),
        ("app.zen-browser.zen", "Zen"),
        ("org.chromium.chromium", "Chromium"),
    ];
    let lower = id.to_ascii_lowercase();
    known.iter().find(|(k, _)| *k == lower).map_or_else(|| id.to_owned(), |(_, n)| (*n).to_owned())
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyDefaultHandlerForURLScheme(scheme: *const c_void) -> *mut c_void;
        fn LSSetDefaultHandlerForURLScheme(scheme: *const c_void, bundle_id: *const c_void) -> i32;
    }

    /// This app's bundle id, when run from a `.app`.
    pub fn own_id() -> Option<String> {
        // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
        unsafe {
            let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
            if bundle.is_null() {
                return None;
            }
            let id: *mut NSString = msg_send![bundle, bundleIdentifier];
            let path: *mut NSString = msg_send![bundle, bundlePath];
            (!id.is_null() && !path.is_null() && (*path).to_string().ends_with(".app")).then(|| (*id).to_string())
        }
    }

    /// The bundle id of the app opening `scheme` links.
    pub fn handler(scheme: &str) -> Option<String> {
        let scheme = NSString::from_str(scheme);
        // SAFETY: `scheme` is a live CFString (toll-free bridged NSString); the returned copy is ours to release.
        unsafe {
            // NSString is toll-free bridged with CFString; the copy is ours.
            let id = LSCopyDefaultHandlerForURLScheme(Retained::as_ptr(&scheme).cast());
            Retained::from_raw(id.cast::<NSString>()).map(|id| id.to_string())
        }
    }

    pub fn set_handler(scheme: &str, bundle_id: &str) -> Result<(), String> {
        let (scheme_s, id) = (NSString::from_str(scheme), NSString::from_str(bundle_id));
        // SAFETY: both are live CFStrings (toll-free bridged NSStrings) for the call.
        let status = unsafe { LSSetDefaultHandlerForURLScheme(Retained::as_ptr(&scheme_s).cast(), Retained::as_ptr(&id).cast()) };
        if status == 0 { Ok(()) } else { Err(format!("macOS didn't change the {scheme} handler (error {status}).")) }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn own_id() -> Option<String> {
        None
    }

    pub fn handler(_scheme: &str) -> Option<String> {
        None
    }

    pub fn set_handler(_scheme: &str, _bundle_id: &str) -> Result<(), String> {
        Err("Only on macOS.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_server_pages_are_local() {
        for url in ["http://localhost:5173/", "http://127.0.0.1:8080/x", "https://app.localhost", "http://[::1]:3000/", "http://me@mac.local:80", "http://0.0.0.0:4000"] {
            assert!(is_local(url), "{url}");
        }
        for url in ["https://github.com/me/app", "https://localhost.evil.com/", "http://example.com/?u=http://localhost"] {
            assert!(!is_local(url), "{url}");
        }
    }

    #[test]
    fn browsers_have_names() {
        assert_eq!(name("com.google.Chrome"), "Google Chrome");
        assert_eq!(name("com.example.Unknown"), "com.example.Unknown");
    }
}
