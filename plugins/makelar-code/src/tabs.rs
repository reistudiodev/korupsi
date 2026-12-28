//! Several conversations at once: each tab has its own state, `claude`
//! process and activity clock; the panel shows the active one.
//!
//! Locking: `list` and `active` are only held to copy what they hold, never
//! while a tab's state is locked, so they can't deadlock with the rest.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::engine::Engine;
use crate::state::{Decision, ItemKind, State};

/// Tabs open at once; each runs its own `claude` while in use.
pub const MAX_TABS: usize = 8;

/// How long a tab stays after it was opened or last active before it may be
/// closed for being idle.
const IDLE_GRACE: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One conversation.
#[derive(Clone)]
pub struct Conv {
    pub state: Arc<Mutex<State>>,
    pub session: Arc<Mutex<Option<Engine>>>,
    pub last_activity: Arc<Mutex<Instant>>,
}

impl Conv {
    pub fn new(state: State) -> Conv {
        Conv {
            state: Arc::new(Mutex::new(state)),
            session: Arc::new(Mutex::new(None)),
            last_activity: Arc::new(Mutex::new(Instant::now())),
        }
    }
}

/// What the tab strip shows of a tab.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct TabInfo {
    pub title: String,
    pub running: bool,
    /// Waiting for the user (a permission or a question).
    pub waiting: bool,
    /// Finished something while not shown.
    pub unread: bool,
    /// Its last turn ended in an error (wakes it from a snooze).
    pub failed: bool,
    /// Its turn ended with background work still going (a subagent or a
    /// shell).
    pub background: bool,
    /// Its saved conversation, and the worktree it works in.
    pub session: Option<String>,
    pub worktree: Option<String>,
}

#[derive(Clone)]
pub struct Tabs {
    list: Arc<Mutex<Vec<Conv>>>,
    active: Arc<Mutex<Conv>>,
}

impl Tabs {
    pub fn new(first: Conv) -> Tabs {
        Tabs { list: Arc::new(Mutex::new(vec![first.clone()])), active: Arc::new(Mutex::new(first)) }
    }

    pub fn active(&self) -> Conv {
        lock(&self.active).clone()
    }

    pub fn all(&self) -> Vec<Conv> {
        lock(&self.list).clone()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.list).len()
    }

    pub fn is_active(&self, state: &Arc<Mutex<State>>) -> bool {
        Arc::ptr_eq(&lock(&self.active).state, state)
    }

    pub fn active_index(&self) -> usize {
        let active = self.active();
        lock(&self.list).iter().position(|c| Arc::ptr_eq(&c.state, &active.state)).unwrap_or(0)
    }

    /// Whether `conv` can be closed without losing work: not shown, quiet for
    /// a moment (a tab opened for a task is idle until its turn starts),
    /// nothing running or queued, and not waiting for the user.
    fn is_idle(&self, conv: &Conv) -> bool {
        if self.is_active(&conv.state) || lock(&conv.last_activity).elapsed() < IDLE_GRACE {
            return false;
        }
        let s = lock(&conv.state);
        !s.running
            && s.background_running() == 0
            && s.queued.is_empty()
            && !s.items.iter().any(|i| matches!(&i.kind, ItemKind::Permission { decision: Decision::Pending, .. }))
    }

    /// Closes every idle tab but the shown one, so finished conversations
    /// don't keep their `claude` (and memory) around; whether any closed.
    pub fn close_idle(&self) -> bool {
        let mut closed = false;
        while let Some(n) = self.all().iter().position(|c| self.is_idle(c)) {
            if self.close(n).is_none() {
                break;
            }
            closed = true;
        }
        closed
    }

    /// When all tabs are in use, closes the idle one with the oldest
    /// activity (its conversation stays in history); false when every tab
    /// is working.
    fn make_room(&self) -> bool {
        let all = self.all();
        if all.len() < MAX_TABS {
            return true;
        }
        let oldest = all
            .iter()
            .enumerate()
            .filter(|(_, c)| self.is_idle(c))
            .min_by_key(|(_, c)| *lock(&c.last_activity))
            .map(|(n, _)| n);
        oldest.is_some_and(|n| self.close(n).is_some())
    }

    /// Adds `conv` after the active tab and shows it, closing an idle tab
    /// when full; false when every tab is working.
    pub fn open(&self, conv: Conv) -> bool {
        if !self.make_room() {
            return false;
        }
        let at = self.active_index() + 1;
        {
            let mut list = lock(&self.list);
            if list.len() >= MAX_TABS {
                return false;
            }
            let at = at.min(list.len());
            list.insert(at, conv.clone());
        }
        *lock(&self.active) = conv;
        true
    }

    /// Adds `conv` at the end of the tab strip without stealing focus from the
    /// active tab (used by background scheduled tasks), closing an idle tab
    /// when full; false when every tab is working.
    pub fn open_background(&self, conv: Conv) -> bool {
        if !self.make_room() {
            return false;
        }
        let mut list = lock(&self.list);
        if list.len() >= MAX_TABS {
            return false;
        }
        list.push(conv);
        true
    }

    /// Shows tab `index`; its conversation, or None if there's no such tab.
    pub fn select(&self, index: usize) -> Option<Conv> {
        let conv = lock(&self.list).get(index).cloned()?;
        *lock(&self.active) = conv.clone();
        Some(conv)
    }

    /// Closes tab `index` (its `claude` stops with it) and returns the tab
    /// shown afterwards. The last tab stays: None.
    pub fn close(&self, index: usize) -> Option<Conv> {
        let active = self.active_index();
        let shown = self.active();
        let (closed, next) = {
            let mut list = lock(&self.list);
            if list.len() <= 1 || index >= list.len() {
                return None;
            }
            let closed = list.remove(index);
            // The shown tab stays shown; closing it shows the one in its place.
            let next = if index == active { list[index.min(list.len() - 1)].clone() } else { shown };
            (closed, next)
        };
        lock(&closed.session).take();
        *lock(&self.active) = next.clone();
        Some(next)
    }

    /// The strip: each tab's title and state, and which is shown.
    pub fn infos(&self) -> (Vec<TabInfo>, usize) {
        let active = self.active_index();
        let infos = self
            .all()
            .iter()
            .map(|c| {
                let s = lock(&c.state);
                TabInfo {
                    title: s.conversation_title(),
                    running: s.running,
                    waiting: s.items.iter().any(|i| matches!(&i.kind, ItemKind::Permission { decision: Decision::Pending, .. })),
                    unread: s.unread,
                    failed: s.last_turn_failed,
                    background: !s.running && s.background_running() > 0,
                    session: s.session_id.clone(),
                    worktree: s.worktree_dir(),
                }
            })
            .collect();
        (infos, active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titled(title: &str) -> Conv {
        let mut s = State::new();
        s.custom_title = Some(title.into());
        Conv::new(s)
    }

    fn titles(tabs: &Tabs) -> Vec<String> {
        tabs.infos().0.into_iter().map(|i| i.title).collect()
    }

    #[test]
    fn tabs_open_next_to_the_active_one_and_close_to_a_neighbor() {
        let tabs = Tabs::new(titled("a"));
        assert!(tabs.open(titled("b")));
        tabs.select(0);
        assert!(tabs.open(titled("c")));
        assert_eq!(titles(&tabs), ["a", "c", "b"]);
        assert_eq!(tabs.active_index(), 1);

        // Closing the shown tab shows the one that took its place.
        let next = tabs.close(1).unwrap();
        assert_eq!(lock(&next.state).conversation_title(), "b");
        assert_eq!(titles(&tabs), ["a", "b"]);
        // Closing another keeps the shown one.
        tabs.close(0);
        assert_eq!(titles(&tabs), ["b"]);
        assert!(tabs.is_active(&tabs.active().state));
        assert!(tabs.close(0).is_none(), "the last tab stays");
    }

    #[test]
    fn closing_a_tab_before_the_shown_one_keeps_it_shown() {
        let tabs = Tabs::new(titled("a"));
        tabs.open(titled("b"));
        tabs.open(titled("c"));
        assert_eq!(tabs.active_index(), 2);
        let shown = tabs.close(0).unwrap();
        assert_eq!(lock(&shown.state).conversation_title(), "c");
        assert_eq!(tabs.active_index(), 1);
    }

    fn running(title: &str) -> Conv {
        let conv = titled(title);
        lock(&conv.state).running = true;
        conv
    }

    #[test]
    fn there_is_a_limit_while_every_tab_works() {
        let tabs = Tabs::new(running("0"));
        for n in 1..MAX_TABS {
            assert!(tabs.open(running(&n.to_string())));
        }
        assert!(!tabs.open(titled("x")));
        assert!(!tabs.open_background(titled("x")));
        assert_eq!(tabs.len(), MAX_TABS);
    }

    #[test]
    fn a_full_strip_closes_the_oldest_idle_tab() {
        let tabs = Tabs::new(running("0"));
        for n in 1..MAX_TABS {
            let conv = if n == 2 || n == 5 { titled(&n.to_string()) } else { running(&n.to_string()) };
            assert!(tabs.open(conv));
        }
        // "5" was active longer ago than "2": it goes first.
        let all = tabs.all();
        let at = |t: &str| all.iter().find(|c| lock(&c.state).conversation_title() == t).unwrap().clone();
        *lock(&at("5").last_activity) -= std::time::Duration::from_secs(60);
        assert!(tabs.open(titled("x")));
        assert_eq!(tabs.len(), MAX_TABS);
        let left = titles(&tabs);
        assert!(!left.contains(&"5".to_string()) && left.contains(&"2".to_string()));
        assert_eq!(lock(&tabs.active().state).conversation_title(), "x");
    }

    fn quiet(title: &str) -> Conv {
        let conv = titled(title);
        *lock(&conv.last_activity) -= Duration::from_secs(60);
        conv
    }

    #[test]
    fn close_idle_keeps_the_shown_working_and_just_opened_tabs() {
        let tabs = Tabs::new(quiet("done"));
        assert!(tabs.open(running("busy")));
        assert!(tabs.open(titled("fresh")));
        assert!(tabs.open(quiet("old")));
        assert!(tabs.open(quiet("shown")));
        assert!(tabs.close_idle());
        assert_eq!(titles(&tabs), ["busy", "fresh", "shown"]);
        assert_eq!(lock(&tabs.active().state).conversation_title(), "shown");
        assert!(!tabs.close_idle());
    }

    #[test]
    fn the_shown_tab_and_one_waiting_for_the_user_stay() {
        let tabs = Tabs::new(titled("shown"));
        let waiting = titled("waiting");
        lock(&waiting.state).push(ItemKind::Permission {
            request_id: "r".into(),
            tool_name: "Bash".into(),
            input: serde_json::Value::Null,
            suggestions: serde_json::Value::Null,
            decision: Decision::Pending,
        });
        assert!(tabs.open(waiting));
        for n in 2..MAX_TABS {
            assert!(tabs.open(running(&n.to_string())));
        }
        // Neither the idle tab on screen nor the one asking may go.
        tabs.select(0);
        assert!(!tabs.open(titled("x")));
        assert_eq!(titles(&tabs)[..2], ["shown", "waiting"]);
    }
}
