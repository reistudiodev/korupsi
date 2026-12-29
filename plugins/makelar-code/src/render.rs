//! Sends UI updates from background threads, coalesced: at most one batch
//! every 33 ms, and only the items that changed (`ui:patch`) unless the
//! layout did. Streaming a long reply therefore costs one small patch per
//! frame, not the whole conversation per token. Always the active tab's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use korupsi_plugin_sdk::app;
use serde_json::Value;

use crate::state::Change;
use crate::tabs::Tabs;
use crate::view;

const FRAME: Duration = Duration::from_millis(33);
/// How soon a failed chat log write is tried again.
const REPAIR_RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Dirty {
    full: bool,
    items: BTreeSet<String>,
    status: bool,
}

impl Dirty {
    fn is_clean(&self) -> bool {
        !self.full && !self.status && self.items.is_empty()
    }
}

/// Sends the values for the host (`view::host_values`) that differ from
/// the last ones sent, together; all of them when `force` (the host asked:
/// it may have lost them). A streamed word changes none of them, so the
/// host's chrome doesn't redraw during a reply.
pub fn publish_values(values: Vec<(&'static str, Value)>, force: bool) {
    static SENT: Mutex<BTreeMap<&'static str, Value>> = Mutex::new(BTreeMap::new());
    let mut changed = app::Values::new();
    {
        let mut sent = SENT.lock().unwrap_or_else(|e| e.into_inner());
        for (key, value) in values {
            if !force && sent.get(key) == Some(&value) {
                continue;
            }
            sent.insert(key, value.clone());
            changed.insert(key.to_string(), value);
        }
    }
    if !changed.is_empty() {
        app::set_values(changed);
    }
}

#[derive(Clone)]
pub struct Renderer {
    dirty: Arc<(Mutex<Dirty>, Condvar)>,
}

impl Renderer {
    pub fn start(tabs: Tabs) -> Renderer {
        let dirty = Arc::new((Mutex::new(Dirty::default()), Condvar::new()));
        let shared = dirty.clone();
        std::thread::spawn(move || loop {
            let batch = {
                let (lock, ready) = &*shared;
                let mut d = lock.lock().unwrap_or_else(|e| e.into_inner());
                while d.is_clean() {
                    d = ready.wait(d).unwrap_or_else(|e| e.into_inner());
                }
                drop(d);
                std::thread::sleep(FRAME);
                std::mem::take(&mut *lock.lock().unwrap_or_else(|e| e.into_inner()))
            };
            // The strip first: it locks each tab's state in turn.
            let strip = batch.full.then(|| tabs.infos());
            let state = tabs.active().state;
            let mut log_changed = None;
            // Build under the lock, write after releasing it.
            let updates = {
                let s = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((infos, active)) = &strip {
                    // A step or a reply arriving: only the last turn's rows
                    // need writing to the chat log.
                    vec![(None, crate::chat_log::with_tail(|| view::root(&s, infos, *active)))]
                } else if crate::chat_log::reader_active() {
                    // The editor reads the rows from the log: write them
                    // there and say so, no patches.
                    log_changed = crate::chat_log::sync_items(&s, &batch.items, batch.status);
                    Vec::new()
                } else {
                    let mut updates: Vec<(Option<String>, _)> = batch
                        .items
                        .iter()
                        .filter_map(|id| s.item(id).map(|i| (Some(id.clone()), view::item(i, &s))))
                        .collect();
                    if batch.status && s.running {
                        updates.push((Some(view::STATUS_ID.to_string()), view::status(&s)));
                    }
                    // The log first: the editor reads it when the patch lands.
                    crate::chat_log::sync_items(&s, &batch.items, batch.status);
                    updates
                }
            };
            for (id, node) in updates {
                match id {
                    Some(id) => app::patch(&id, &node),
                    None => app::render(&node),
                }
            }
            if let Some((path, seq)) = log_changed {
                app::chat_log_changed(&path, seq);
            }
            if let Some((infos, _)) = &strip {
                let values = view::host_values(&state.lock().unwrap_or_else(|e| e.into_inner()), infos);
                publish_values(values, false);
                crate::phone_sync::publish(&tabs, false, false);
            } else {
                crate::phone_sync::publish(&tabs, false, true);
            }
            // A write to the chat log failed (a full disk): the editor
            // would keep showing what it last read. Write it whole again
            // every second until that works.
            if crate::chat_log::needs_repair() {
                std::thread::sleep(REPAIR_RETRY);
                let (lock, _) = &*shared;
                lock.lock().unwrap_or_else(|e| e.into_inner()).full = true;
            }
        });
        Renderer { dirty }
    }

    pub fn mark(&self, change: Change) {
        let (lock, ready) = &*self.dirty;
        let mut d = lock.lock().unwrap_or_else(|e| e.into_inner());
        match change {
            Change::Nothing => return,
            Change::Full => d.full = true,
            Change::Item(id) => {
                d.items.insert(id);
            }
            Change::Status => d.status = true,
        }
        ready.notify_one();
    }
}
