//! Questions and notices with a title, a text and named buttons, as the
//! macOS app asks with an alert ("Move to Trash" / "Cancel").
//!
//! macOS: a native alert (rfd → NSAlert), as before. Windows and Linux: an
//! alert drawn in the window (the `Alert` global in app.slint): Windows'
//! message box (what rfd falls back to) can't name its buttons, and
//! Linux's needs zenity, which many desktops don't have (rfd then answers
//! "Cancel" without showing anything).
//!
//! The answer comes later, to a callback: the index of the button chosen,
//! None when dismissed (Escape).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::{in_window, Alert, AppWindow};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Info,
    Warning,
    Error,
}

type Answer = Box<dyn FnOnce(Option<usize>)>;

struct Asked {
    level: Level,
    title: String,
    text: String,
    buttons: Vec<String>,
    answer: Answer,
}

crate::window::window_local! {
    /// The alert shown (its answer) and the ones waiting behind it.
    static SHOWN: RefCell<Option<Answer>> = const { RefCell::new(None) };
    static WAITING: RefCell<VecDeque<Asked>> = const { RefCell::new(VecDeque::new()) };
}

#[cfg(test)]
thread_local! {
    /// Tests draw alerts in the window on macOS too (no NSAlert headless).
    pub(crate) static IN_WINDOW_FOR_TESTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether alerts are drawn in the window (Windows, Linux).
fn in_window_alerts() -> bool {
    #[cfg(test)]
    if IN_WINDOW_FOR_TESTS.with(std::cell::Cell::get) {
        return true;
    }
    !cfg!(target_os = "macos")
}

/// Asks `title` (`text` under it) with `buttons`, the first being the one
/// that goes ahead, then calls `answer` with the index chosen.
pub fn ask(app: &AppWindow, level: Level, title: &str, text: &str, buttons: &[&str], answer: impl FnOnce(Option<usize>) + 'static) {
    let asked = Asked {
        level,
        title: title.to_owned(),
        text: text.to_owned(),
        buttons: if buttons.is_empty() { vec!["OK".to_owned()] } else { buttons.iter().map(|b| (*b).to_owned()).collect() },
        answer: Box::new(answer),
    };
    if in_window_alerts() {
        WAITING.with(|w| w.borrow_mut().push_back(asked));
        show_next(app);
    } else {
        // Its own turn of the event loop: the native alert runs a nested
        // loop, which must not find `State` borrowed.
        slint::Timer::single_shot(Duration::ZERO, in_window!(move || native(asked)));
    }
}

/// A notice with only OK (errors the user should see).
pub fn tell(app: &AppWindow, level: Level, title: &str, text: &str) {
    ask(app, level, title, text, &["OK"], |_| {});
}

/// The window in front for a notice that has none at hand.
pub fn tell_current(level: Level, title: &str, text: &str) {
    match crate::current_app() {
        Some(app) => tell(&app, level, title, text),
        None => eprintln!("{title}: {text}"),
    }
}

/// The macOS alert, mapped back to the button's index.
fn native(asked: Asked) {
    let b = &asked.buttons;
    let buttons = match b.as_slice() {
        [ok] if ok == "OK" => rfd::MessageButtons::Ok,
        [ok] => rfd::MessageButtons::OkCustom(ok.clone()),
        [ok, cancel] => rfd::MessageButtons::OkCancelCustom(ok.clone(), cancel.clone()),
        [yes, no, cancel, ..] => rfd::MessageButtons::YesNoCancelCustom(yes.clone(), no.clone(), cancel.clone()),
        [] => rfd::MessageButtons::Ok,
    };
    let level = match asked.level {
        Level::Info => rfd::MessageLevel::Info,
        Level::Warning => rfd::MessageLevel::Warning,
        Level::Error => rfd::MessageLevel::Error,
    };
    let result = rfd::MessageDialog::new().set_level(level).set_title(&asked.title).set_description(&asked.text).set_buttons(buttons).show();
    let index = match result {
        rfd::MessageDialogResult::Custom(label) => b.iter().position(|x| *x == label),
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => Some(0),
        rfd::MessageDialogResult::No => Some(1),
        rfd::MessageDialogResult::Cancel => None,
    };
    (asked.answer)(index);
}

/// Shows the next waiting alert, unless one is up.
fn show_next(app: &AppWindow) {
    if SHOWN.with(|s| s.borrow().is_some()) {
        return;
    }
    let Some(asked) = WAITING.with(|w| w.borrow_mut().pop_front()) else { return };
    let alert = app.global::<Alert>();
    alert.set_title(asked.title.into());
    alert.set_message(asked.text.into());
    alert.set_level(match asked.level {
        Level::Info => 0,
        Level::Warning => 1,
        Level::Error => 2,
    });
    let buttons: Vec<SharedString> = asked.buttons.iter().map(SharedString::from).collect();
    alert.set_buttons(ModelRc::new(VecModel::from(buttons)));
    SHOWN.with(|s| *s.borrow_mut() = Some(asked.answer));
    alert.set_open(true);
}

/// The window's alert answers to whoever asked (once per window).
pub fn wire(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<Alert>().on_chosen(in_window!(move |index| {
        let Some(app) = weak.upgrade() else { return };
        let alert = app.global::<Alert>();
        let count = alert.get_buttons().row_count();
        alert.set_open(false);
        let answer = SHOWN.with(|s| s.borrow_mut().take());
        let index = usize::try_from(index).ok().filter(|i| *i < count);
        // After this turn: the answer may ask again, or borrow `State`.
        let weak = weak.clone();
        slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
            if let Some(answer) = answer {
                answer(index);
            }
            if let Some(app) = weak.upgrade() {
                show_next(&app);
            }
        }));
    }));
}
