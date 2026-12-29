//! Hold ⌘Q to Quit: a stray ⌘Q (meant for ⌘W or
//! ⌘A) no longer closes every window. Settings ▸ General ▸ Quitting picks
//! "hold" (the default), "double" (press twice) or "direct".
//!
//! On macOS the hold is read from the keyboard itself (the Q key's state,
//! polled), and the app quits once Q is let go, so key repeat can't reach
//! the app behind. Elsewhere there's no such state to read: "hold" asks for
//! a second press. Quit picked with the mouse always quits at once.

use std::cell::RefCell;
use std::time::{Duration, Instant};

pub const HOLD: Duration = Duration::from_millis(1200);
pub const DOUBLE_PRESS: Duration = Duration::from_millis(500);
/// Elsewhere than macOS: how soon after Ctrl+Q reached the window the
/// menu's Quit counts as the shortcut (not a click).
#[cfg(not(target_os = "macos"))]
const KEY_TO_MENU: Duration = Duration::from_millis(250);
pub const POLL: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Direct,
    Hold,
    Double,
}

impl Mode {
    pub fn from_name(s: &str) -> Self {
        match s {
            "direct" => Self::Direct,
            "double" => Self::Double,
            _ => Self::Hold,
        }
    }
}

/// What the app does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Quit,
    /// Show this hint (and, for a hold, start polling the key).
    Hint(&'static str),
    /// Keep the hint up; nothing else.
    Wait,
    /// Hide the hint: the hold was let go too soon.
    Cancel,
}

#[derive(Default)]
pub struct QuitHold {
    held_since: Option<Instant>,
    /// Held long enough: quits when Q is let go.
    armed: bool,
    last_press: Option<Instant>,
}

pub const HOLD_HINT: &str = if cfg!(target_os = "macos") { "Hold ⌘Q to quit" } else { "Press Ctrl+Q again to quit" };
pub const RELEASE_HINT: &str = "Release to quit";
pub const AGAIN_HINT: &str = if cfg!(target_os = "macos") { "Press ⌘Q again to quit" } else { "Press Ctrl+Q again to quit" };

impl QuitHold {
    /// Quit was asked for. `from_key`: by the shortcut, not the menu.
    /// `can_poll`: the Q key's state can be read (macOS).
    pub fn press(&mut self, mode: Mode, now: Instant, from_key: bool, can_poll: bool) -> Step {
        if !from_key || mode == Mode::Direct {
            return Step::Quit;
        }
        if mode == Mode::Hold && can_poll {
            if self.held_since.is_some() {
                return Step::Wait; // key repeat while held
            }
            self.held_since = Some(now);
            self.armed = false;
            return Step::Hint(HOLD_HINT);
        }
        let window = if mode == Mode::Hold { HOLD } else { DOUBLE_PRESS };
        match self.last_press.replace(now) {
            Some(t) if now.duration_since(t) <= window => {
                self.last_press = None;
                Step::Quit
            }
            _ => Step::Hint(if mode == Mode::Hold { HOLD_HINT } else { AGAIN_HINT }),
        }
    }

    /// While a hold runs: is Q (with ⌘) still down?
    pub fn poll(&mut self, now: Instant, q_down: bool) -> Step {
        let Some(since) = self.held_since else { return Step::Cancel };
        if !q_down {
            let armed = std::mem::take(&mut self.armed);
            self.held_since = None;
            return if armed { Step::Quit } else { Step::Cancel };
        }
        if !self.armed && now.duration_since(since) >= HOLD {
            self.armed = true;
            return Step::Hint(RELEASE_HINT);
        }
        Step::Wait
    }

    /// A press-again hint that wasn't answered in time.
    pub fn expire(&mut self, now: Instant, window: Duration) -> bool {
        match self.last_press {
            Some(t) if now.duration_since(t) >= window => {
                self.last_press = None;
                true
            }
            _ => false,
        }
    }
}

thread_local! {
    pub static STATE: RefCell<QuitHold> = RefCell::new(QuitHold::default());
    static LAST_KEY: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// The window saw Ctrl+Q / ⌘Q itself (see [`from_key`]).
pub fn saw_key() {
    LAST_KEY.with(|k| k.set(Some(Instant::now())));
}

#[cfg(target_os = "macos")]
mod keys {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
        fn CGEventSourceFlagsState(state: i32) -> u64;
    }
    /// kCGEventSourceStateCombinedSessionState
    const SESSION: i32 = 0;
    /// kVK_ANSI_Q
    const Q: u16 = 0x0C;
    /// kCGEventFlagMaskCommand
    const COMMAND: u64 = 1 << 20;

    pub fn q_down() -> bool {
        // SAFETY: `CGEventSourceKeyState` takes only values.
        unsafe { CGEventSourceKeyState(SESSION, Q) }
    }

    pub fn cmd_q_down() -> bool {
        // SAFETY: `CGEventSourceFlagsState` takes only a value.
        q_down() && unsafe { CGEventSourceFlagsState(SESSION) } & COMMAND != 0
    }
}

/// Was this Quit the shortcut (rather than a click on the menu)?
pub fn from_key() -> bool {
    #[cfg(target_os = "macos")]
    {
        keys::q_down()
    }
    #[cfg(not(target_os = "macos"))]
    {
        LAST_KEY.with(|k| k.get()).is_some_and(|t| t.elapsed() <= KEY_TO_MENU)
    }
}

/// ⌘Q still held (macOS); `None` where it can't be read.
pub fn cmd_q_down() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        Some(keys::cmd_q_down())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, t0: Instant) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn menu_click_and_direct_quit_at_once() {
        let t0 = Instant::now();
        let mut q = QuitHold::default();
        assert_eq!(q.press(Mode::Hold, t0, false, true), Step::Quit);
        assert_eq!(q.press(Mode::Direct, t0, true, true), Step::Quit);
    }

    #[test]
    fn hold_quits_on_release_after_the_hold() {
        let t0 = Instant::now();
        let mut q = QuitHold::default();
        assert_eq!(q.press(Mode::Hold, t0, true, true), Step::Hint(HOLD_HINT));
        // Key repeat while held changes nothing.
        assert_eq!(q.press(Mode::Hold, at(500, t0), true, true), Step::Wait);
        assert_eq!(q.poll(at(600, t0), true), Step::Wait);
        assert_eq!(q.poll(at(1250, t0), true), Step::Hint(RELEASE_HINT));
        assert_eq!(q.poll(at(1300, t0), true), Step::Wait);
        assert_eq!(q.poll(at(1400, t0), false), Step::Quit);
    }

    #[test]
    fn letting_go_early_cancels() {
        let t0 = Instant::now();
        let mut q = QuitHold::default();
        q.press(Mode::Hold, t0, true, true);
        assert_eq!(q.poll(at(300, t0), false), Step::Cancel);
        // A fresh press starts over.
        assert_eq!(q.press(Mode::Hold, at(400, t0), true, true), Step::Hint(HOLD_HINT));
        assert_eq!(q.poll(at(1000, t0), true), Step::Wait);
    }

    #[test]
    fn double_press_needs_two_close_presses() {
        let t0 = Instant::now();
        let mut q = QuitHold::default();
        assert_eq!(q.press(Mode::Double, t0, true, true), Step::Hint(AGAIN_HINT));
        assert_eq!(q.press(Mode::Double, at(700, t0), true, true), Step::Hint(AGAIN_HINT));
        assert_eq!(q.press(Mode::Double, at(1000, t0), true, true), Step::Quit);
    }

    #[test]
    fn hold_without_key_state_asks_for_a_second_press() {
        let t0 = Instant::now();
        let mut q = QuitHold::default();
        assert_eq!(q.press(Mode::Hold, t0, true, false), Step::Hint(HOLD_HINT));
        assert!(!q.expire(at(500, t0), HOLD));
        assert_eq!(q.press(Mode::Hold, at(1100, t0), true, false), Step::Quit);
        assert_eq!(q.press(Mode::Hold, at(2000, t0), true, false), Step::Hint(HOLD_HINT));
        assert!(q.expire(at(3300, t0), HOLD));
    }

    #[test]
    fn modes_by_name() {
        assert_eq!(Mode::from_name("direct"), Mode::Direct);
        assert_eq!(Mode::from_name("double"), Mode::Double);
        assert_eq!(Mode::from_name(""), Mode::Hold);
    }
}
