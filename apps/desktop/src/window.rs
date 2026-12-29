//! Several windows in one process, as the macOS app: each window keeps
//! what used to be its process's state (the plugin host, terminals, Source
//! Control's views, the chat…) in its own slots.
//!
//! The UI runs on one thread, so "which window" is a marker set when the
//! event loop calls into a window: its callbacks and timers (`enter`, see
//! `wrap!`) and its `WeakApp` upgrades. `window_local!` statics then read
//! and write the marked window's value, made fresh for each window as a
//! `thread_local!` was for each process; `forget` drops a closed window's.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::thread::LocalKey;

/// Drops one window's value of a `window_local!` static.
type Forget = Box<dyn Fn(u32)>;

thread_local! {
    static CURRENT: Cell<u32> = const { Cell::new(0) };
    static NEXT: Cell<u32> = const { Cell::new(1) };
    /// Each `window_local!` static's way to drop a window's value.
    static FORGETS: RefCell<Vec<Forget>> = const { RefCell::new(Vec::new()) };
}

/// The window the event loop is in now (0 in tests: one window).
pub fn current() -> u32 {
    CURRENT.with(Cell::get)
}

/// A fresh window's id.
pub fn new_id() -> u32 {
    NEXT.with(|n| n.replace(n.get() + 1))
}

/// Marks `id` as the window being handled until the guard drops (then the
/// one before again, for a callback run inside another's, e.g. a timer
/// firing during a modal dialog).
#[must_use]
pub fn enter(id: u32) -> Entered {
    Entered(CURRENT.with(|c| c.replace(id)))
}

pub struct Entered(u32);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.0));
    }
}

/// Marks `id` without a guard: a window's handle was upgraded inside a
/// callback, which `enter`ed already and restores on its way out.
pub fn set(id: u32) {
    CURRENT.with(|c| c.set(id));
}

/// Drops every `window_local!` value of a closed window.
pub fn forget(id: u32) {
    let _w = enter(id);
    // Taken out while they run: a value's drop may register another static.
    let forgets = FORGETS.with(|f| std::mem::take(&mut *f.borrow_mut()));
    for f in &forgets {
        f(id);
    }
    FORGETS.with(|f| {
        let mut f = f.borrow_mut();
        let added = std::mem::replace(&mut *f, forgets);
        f.extend(added);
    });
}

/// One static's values, by window.
pub struct Slots<T: 'static> {
    values: RefCell<HashMap<u32, Rc<T>>>,
    registered: Cell<bool>,
}

impl<T: 'static> Slots<T> {
    pub fn new() -> Self {
        Self { values: RefCell::new(HashMap::new()), registered: Cell::new(false) }
    }
}

impl<T: 'static> Default for Slots<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// A `window_local!` static: `.with(|value| …)` as a `thread_local!`'s.
pub struct Local<T: 'static> {
    slots: &'static LocalKey<Slots<T>>,
    init: fn() -> T,
}

impl<T: 'static> Local<T> {
    pub const fn new(slots: &'static LocalKey<Slots<T>>, init: fn() -> T) -> Self {
        Self { slots, init }
    }

    fn value(&'static self) -> Rc<T> {
        let id = current();
        if let Some(v) = self.slots.with(|s| s.values.borrow().get(&id).cloned()) {
            return v;
        }
        // Made outside the borrow: making it may read other statics.
        let made = Rc::new((self.init)());
        let slots = self.slots;
        self.slots.with(|s| {
            if !s.registered.replace(true) {
                FORGETS.with(|f| {
                    f.borrow_mut().push(Box::new(move |id| {
                        let gone = slots.with(|s| s.values.borrow_mut().remove(&id));
                        drop(gone);
                    }));
                });
            }
            s.values.borrow_mut().entry(id).or_insert(made).clone()
        })
    }

    pub fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.value())
    }
}

impl<T: Copy + 'static> Local<Cell<T>> {
    pub fn get(&'static self) -> T {
        self.with(Cell::get)
    }

    pub fn set(&'static self, value: T) {
        self.with(|c| c.set(value));
    }
}

/// A callback or timer closure that runs in the window it was made in:
/// `app.on_x(in_window!(move |a| …))`.
macro_rules! in_window {
    (move || $body:expr) => {{
        let window = $crate::window::current();
        move || {
            let _w = $crate::window::enter(window);
            $body
        }
    }};
    (move |$($p:pat_param),*| $body:expr) => {{
        let window = $crate::window::current();
        move |$($p),*| {
            let _w = $crate::window::enter(window);
            $body
        }
    }};
}
pub(crate) use in_window;

/// `thread_local!`'s syntax, a value per window (see the module's notes).
macro_rules! window_local {
    () => {};
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = const { $init:expr }; $($rest:tt)*) => {
        $crate::window::window_local!($(#[$attr])* $vis static $name: $t = $init; $($rest)*);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = const $init:block; $($rest:tt)*) => {
        $crate::window::window_local!($(#[$attr])* $vis static $name: $t = $init; $($rest)*);
    };
    ($(#[$attr:meta])* $vis:vis static $name:ident: $t:ty = $init:expr; $($rest:tt)*) => {
        $(#[$attr])* $vis static $name: $crate::window::Local<$t> = $crate::window::Local::new(
            {
                thread_local! { static SLOTS: $crate::window::Slots<$t> = $crate::window::Slots::new(); }
                &SLOTS
            },
            || $init,
        );
        $crate::window::window_local!($($rest)*);
    };
}
pub(crate) use window_local;

/// A window's weak handle (`app.as_weak()`): upgraded, it marks its
/// window as the one being handled.
#[derive(Clone)]
pub struct WeakApp(slint::Weak<crate::AppWindow>);

impl crate::AppWindow {
    /// Shadows `ComponentHandle::as_weak` (an inherent method wins), so
    /// every handle the app keeps marks its window.
    pub fn as_weak(&self) -> WeakApp {
        WeakApp(slint::ComponentHandle::as_weak(self))
    }
}

impl WeakApp {
    pub fn upgrade(&self) -> Option<crate::AppWindow> {
        let app = self.0.upgrade()?;
        set(app.get_window_id() as u32);
        Some(app)
    }

    /// The window; its callbacks only run while it is open.
    pub fn unwrap(&self) -> crate::AppWindow {
        self.upgrade().expect("a window's callback ran after the window closed")
    }

    /// From another thread: `f` runs on the UI thread in the window.
    pub fn upgrade_in_event_loop(&self, f: impl FnOnce(crate::AppWindow) + Send + 'static) -> Result<(), slint::EventLoopError> {
        self.0.upgrade_in_event_loop(move |app| {
            let _w = enter(app.get_window_id() as u32);
            f(app);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    window_local! {
        static COUNT: Cell<u32> = const { Cell::new(0) };
        static NAMES: RefCell<Vec<String>> = RefCell::new(Vec::new());
    }

    #[test]
    fn each_window_has_its_own_values() {
        let (a, b) = (new_id(), new_id());
        {
            let _w = enter(a);
            COUNT.set(5);
            NAMES.with(|n| n.borrow_mut().push("a".into()));
            {
                let _w = enter(b);
                assert_eq!(COUNT.get(), 0);
                COUNT.set(7);
            }
            // Back in `a` after `b`'s callback.
            assert_eq!(COUNT.get(), 5);
        }
        let _w = enter(b);
        assert_eq!(COUNT.get(), 7);
        assert!(NAMES.with(|n| n.borrow().is_empty()));
        forget(b);
        assert_eq!(COUNT.get(), 0, "a closed window's value is made fresh");
        let _w = enter(a);
        assert_eq!(NAMES.with(|n| n.borrow().clone()), vec!["a".to_string()]);
    }
}
