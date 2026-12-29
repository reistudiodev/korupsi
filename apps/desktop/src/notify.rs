//! A plugin's `ui:notify` (Makelar Code: a long turn finished, a question
//! or approval is waiting) while the window isn't in front: a system
//! notification, a count on the Dock icon, and for `attention` the Dock
//! icon bounces once. Nothing while the window has focus: the user sees it.
//! The count clears when the window gets focus back.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static FOCUSED: AtomicBool = AtomicBool::new(true);
static UNSEEN: AtomicUsize = AtomicUsize::new(0);

/// The window gained or lost focus (winit's `Focused`).
pub fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
    if focused && UNSEEN.swap(0, Ordering::Relaxed) > 0 {
        platform::badge(None);
    }
}

/// Posts one notification, unless the window has focus.
pub fn post(title: &str, body: &str, attention: bool, sound: bool) {
    if FOCUSED.load(Ordering::Relaxed) {
        return;
    }
    let unseen = UNSEEN.fetch_add(1, Ordering::Relaxed) + 1;
    platform::banner(title, body, attention, sound);
    platform::badge(Some(unseen));
    if attention {
        platform::bounce();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use block2::RcBlock;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    #[link(name = "UserNotifications", kind = "framework")]
    extern "C" {}

    static ASKED: AtomicBool = AtomicBool::new(false);

    /// In the app bundle, the app's own notification (its icon and name);
    /// unbundled (`cargo run`) through `osascript`, as there is no bundle
    /// identifier to post under (Script Editor's icon then).
    pub fn banner(title: &str, body: &str, _attention: bool, sound: bool) {
        if !bundled() {
            let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
            let mut script = format!("display notification {} with title {}", quote(body), quote(title));
            if sound {
                script.push_str(" sound name \"Glass\"");
            }
            let _ = std::process::Command::new("osascript").arg("-e").arg(script).spawn();
            return;
        }
        // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
        unsafe {
            let center: *mut AnyObject = msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
            if center.is_null() {
                return;
            }
            // Asked once per run; macOS only shows the prompt the first time.
            if !ASKED.swap(true, Ordering::Relaxed) {
                let done = RcBlock::new(|_granted: Bool, _error: *mut AnyObject| {});
                // UNAuthorizationOptionBadge | Sound | Alert.
                let _: () = msg_send![center, requestAuthorizationWithOptions: 7usize, completionHandler: &*done];
            }
            let content: *mut AnyObject = msg_send![class!(UNMutableNotificationContent), new];
            let _: () = msg_send![content, setTitle: &*NSString::from_str(title)];
            let _: () = msg_send![content, setBody: &*NSString::from_str(body)];
            if sound {
                let tone: *mut AnyObject = msg_send![class!(UNNotificationSound), defaultSound];
                let _: () = msg_send![content, setSound: tone];
            }
            let id = NSString::from_str(&format!("korupsi.notify.{}", NEXT_ID.fetch_add(1, Ordering::Relaxed)));
            let none: *mut AnyObject = std::ptr::null_mut();
            let request: *mut AnyObject = msg_send![
                class!(UNNotificationRequest),
                requestWithIdentifier: &*id,
                content: content,
                trigger: none
            ];
            let _: () = msg_send![center, addNotificationRequest: request, withCompletionHandler: none];
            let _: () = msg_send![content, release];
        }
    }

    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

    /// Run from a `.app` with a bundle identifier (not `cargo run`):
    /// UNUserNotificationCenter raises without one.
    fn bundled() -> bool {
        // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
        unsafe {
            let bundle: *mut AnyObject = msg_send![class!(NSBundle), mainBundle];
            if bundle.is_null() {
                return false;
            }
            let id: *mut AnyObject = msg_send![bundle, bundleIdentifier];
            let path: *mut NSString = msg_send![bundle, bundlePath];
            !id.is_null() && !path.is_null() && (*path).to_string().ends_with(".app")
        }
    }

    fn app() -> *mut AnyObject {
        // SAFETY: `sharedApplication` takes no arguments; callers NULL-check the result.
        unsafe { msg_send![class!(NSApplication), sharedApplication] }
    }

    pub fn badge(count: Option<usize>) {
        let app = app();
        if app.is_null() {
            return;
        }
        let label = count.map(|n| NSString::from_str(&n.to_string()));
        // SAFETY: Objective-C messages to AppKit objects on the main thread; every returned pointer is NULL-checked before use.
        unsafe {
            let tile: *mut AnyObject = msg_send![app, dockTile];
            if tile.is_null() {
                return;
            }
            let label: *const NSString = label.as_deref().map_or(std::ptr::null(), |l| l as *const NSString);
            let _: () = msg_send![tile, setBadgeLabel: label];
        }
    }

    /// `NSInformationalRequest`: one bounce, not until the app is opened.
    pub fn bounce() {
        let app = app();
        if !app.is_null() {
            // SAFETY: `app` is the non-NULL shared NSApplication.
            let _: isize = unsafe { msg_send![app, requestUserAttention: 10isize] };
        }
    }
}

/// The app icon as a PNG on disk (written once, beside the settings), for
/// Linux and Windows notifications, which take an icon by path.
#[cfg(not(target_os = "macos"))]
fn icon_file() -> Option<&'static std::path::Path> {
    static ICON: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        const PNG: &[u8] = include_bytes!("../../../assets/brand/app-icon-256.png");
        let path = crate::recent::settings_dir()?.join("notification-icon.png");
        if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(PNG.len() as u64) {
            std::fs::create_dir_all(path.parent()?).ok()?;
            std::fs::write(&path, PNG).ok()?;
        }
        Some(path)
    })
    .as_deref()
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    /// `desktop-entry` ties it to korupsi-editor.desktop (installed by
    /// build-desktop-package.sh) where the notification server groups by app.
    pub fn banner(title: &str, body: &str, attention: bool, _sound: bool) {
        let urgency = if attention { "critical" } else { "normal" };
        let mut cmd = std::process::Command::new("notify-send");
        cmd.args(["-a", "Korupsi Editor", "-u", urgency, "-h", "string:desktop-entry:korupsi-editor"]);
        if let Some(icon) = super::icon_file() {
            cmd.arg("-i").arg(icon);
        }
        let _ = cmd.arg(title).arg(body).spawn();
    }

    pub fn badge(_count: Option<usize>) {}

    pub fn bounce() {}
}

#[cfg(windows)]
mod platform {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    /// The toast's sender: registered under HKCU with the app's name and
    /// icon, so it shows as Korupsi Editor (not PowerShell) with no Start
    /// menu shortcut needed.
    const AUMID: &str = "Korupsi.Editor";

    /// A WinRT toast through PowerShell, posted under [`AUMID`].
    pub fn banner(title: &str, body: &str, _attention: bool, sound: bool) {
        let t = xml_escape(title).replace('\'', "''");
        let b = xml_escape(body).replace('\'', "''");
        let audio = if sound { "" } else { "<audio silent=\"true\"/>" };
        let icon = super::icon_file().map(|p| p.display().to_string().replace('\'', "''")).unwrap_or_default();
        let script = format!(
            "$k = 'HKCU:\\Software\\Classes\\AppUserModelId\\{AUMID}'; \
             if (-not (Test-Path $k)) {{ New-Item -Path $k -Force > $null }}; \
             Set-ItemProperty -Path $k -Name DisplayName -Value 'Korupsi Editor'; \
             if ('{icon}' -ne '') {{ Set-ItemProperty -Path $k -Name IconUri -Value '{icon}' }}; \
             [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null; \
             [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] > $null; \
             $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
             $xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">{t}</text><text id=\"2\">{b}</text></binding></visual>{audio}</toast>'); \
             $toast = New-Object Windows.UI.Notifications.ToastNotification $xml; \
             [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{AUMID}').Show($toast)"
        );
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    pub fn badge(_count: Option<usize>) {}

    pub fn bounce() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_while_focused_and_focus_clears_the_count() {
        set_focused(true);
        post("t", "b", false, false);
        assert_eq!(UNSEEN.load(Ordering::Relaxed), 0);
        FOCUSED.store(false, Ordering::Relaxed);
        UNSEEN.store(2, Ordering::Relaxed);
        FOCUSED.store(true, Ordering::Relaxed);
        set_focused(true);
        assert_eq!(UNSEEN.load(Ordering::Relaxed), 0);
    }
}
