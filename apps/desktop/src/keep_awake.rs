//! Keep-awake while an agent works: the computer doesn't
//! go to idle sleep while a plugin says a turn is running. Makelar Code
//! says it in its `_sessions` value (`keepAwake`: any tab running, and
//! `makelarCode.keepAwake` not off). The display may still sleep.
//!
//! - macOS: a `caffeinate -i -w <our pid>` child, killed when work ends
//!   (and gone with the app should it crash).
//! - Linux: `systemd-inhibit --what=idle:sleep` holding a shell that
//!   lives as long as the app.
//! - Windows: `SetThreadExecutionState` on the UI thread.

use std::cell::RefCell;

thread_local! {
    static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) };
}

/// What keeps the computer awake while it's held.
struct Hold {
    #[cfg(not(windows))]
    child: Option<std::process::Child>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        // SAFETY: `SetThreadExecutionState` takes only flags.
        unsafe {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

/// Holds the computer awake while `on`, lets it sleep again when not.
/// Cheap to call on every refresh: it only acts when `on` changes.
pub fn set(on: bool) {
    HOLD.with(|hold| {
        let mut hold = hold.borrow_mut();
        match (on, hold.is_some()) {
            (true, false) => *hold = Some(acquire()),
            (false, true) => *hold = None,
            _ => {}
        }
    });
}

#[cfg(target_os = "macos")]
fn acquire() -> Hold {
    let pid = std::process::id().to_string();
    let child = std::process::Command::new("/usr/bin/caffeinate")
        .args(["-i", "-w", &pid])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| eprintln!("korupsi: keep-awake: {e}"))
        .ok();
    Hold { child }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn acquire() -> Hold {
    let pid = std::process::id();
    let child = std::process::Command::new("systemd-inhibit")
        .args(["--what=idle:sleep", "--who=Korupsi", "--why=An agent is working", "--mode=block", "sh", "-c"])
        .arg(format!("while kill -0 {pid} 2>/dev/null; do sleep 20; done"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        // No systemd (or no logind): nothing holds it, as before.
        .ok();
    Hold { child }
}

#[cfg(windows)]
fn acquire() -> Hold {
    // SAFETY: `SetThreadExecutionState` takes only flags.
    unsafe {
        use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
    }
    Hold {}
}

#[cfg(not(any(unix, windows)))]
fn acquire() -> Hold {
    Hold { child: None }
}
