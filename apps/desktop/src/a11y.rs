//! Accessibility announcements & live window-title status.
//!
//! - On macOS, posts `NSAccessibilityAnnouncementRequestedNotification` so
//!   VoiceOver announces turn completions, approval prompts, and errors.
//! - Formats the window title with live status (`Working… · Korupsi`, etc.).

use std::sync::Mutex;
use std::time::{Duration, Instant};

static LAST_ANNOUNCE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Formats the window title with an optional live status prefix.
#[cfg(test)]
pub fn format_window_title(base: &str, status: Option<&str>) -> String {
    let clean = status.map(str::trim).filter(|s| !s.is_empty());
    match clean {
        Some(st) => format!("{st} · {base}"),
        None => base.to_string(),
    }
}

/// Announces `message` to the platform screen reader (VoiceOver on macOS),
/// deduplicated within 800ms so rapid UI refreshes never spam speech.
pub fn announce(message: &str) {
    let msg = message.trim();
    if msg.is_empty() {
        return;
    }
    {
        let mut guard = LAST_ANNOUNCE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev, at)) = guard.as_ref() {
            if prev == msg && at.elapsed() < Duration::from_millis(800) {
                return;
            }
        }
        *guard = Some((msg.to_string(), Instant::now()));
    }
    #[cfg(target_os = "macos")]
    post_macos_announcement(msg);
}

#[cfg(target_os = "macos")]
fn post_macos_announcement(message: &str) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use std::ffi::CString;

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {
        fn NSAccessibilityPostNotificationWithUserInfo(
            element: *mut AnyObject,
            notification: *mut AnyObject,
            user_info: *mut AnyObject,
        );
    }

    let Ok(c_msg) = CString::new(message) else { return };
    let Ok(c_notif) = CString::new("AXAnnouncementRequested") else { return };
    let Ok(c_key) = CString::new("AXAnnouncementKey") else { return };
    // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let ns_msg: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c_msg.as_ptr()];
        let ns_notif: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c_notif.as_ptr()];
        let ns_key: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c_key.as_ptr()];
        if ns_msg.is_null() || ns_notif.is_null() || ns_key.is_null() {
            return;
        }
        let info: *mut AnyObject = msg_send![class!(NSDictionary), dictionaryWithObject: ns_msg, forKey: ns_key];
        if !info.is_null() {
            NSAccessibilityPostNotificationWithUserInfo(app, ns_notif, info);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_window_title_with_live_status() {
        assert_eq!(format_window_title("Korupsi", None), "Korupsi");
        assert_eq!(format_window_title("Korupsi", Some("")), "Korupsi");
        assert_eq!(format_window_title("Korupsi", Some("Working…")), "Working… · Korupsi");
        assert_eq!(format_window_title("my-repo — Korupsi", Some("Needs Approval")), "Needs Approval · my-repo — Korupsi");
    }
}
