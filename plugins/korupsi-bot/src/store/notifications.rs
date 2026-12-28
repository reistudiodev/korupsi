//! What the person was told (`notifications.jsonl`): approvals, credential
//! requests, automation reports and failures. Kept so a bot can answer
//! "what did I miss?" (`list_unread_notifications`) and tidy them
//! (`mark_notifications_read`).

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{atomic_write, now_secs, Store};

/// The newest this many are kept.
pub const KEEP: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: String,
    pub at_secs: u64,
    pub bot_id: String,
    /// `approval`, `credential`, `question`, `report`, `failure`.
    pub kind: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub read: bool,
}

fn path(store: &Store) -> PathBuf {
    store.root().join("notifications.jsonl")
}

pub fn load(store: &Store) -> Vec<Notification> {
    fs::read_to_string(path(store))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn save(store: &Store, list: &[Notification]) -> Result<(), String> {
    let from = list.len().saturating_sub(KEEP);
    let text: String = list[from..].iter().filter_map(|n| serde_json::to_string(n).ok()).map(|l| l + "\n").collect();
    store.with_lock(|| atomic_write(&path(store), text.as_bytes()))
}

/// Keeps a notification; secrets the bot's vault knows are masked first.
pub fn record(store: &Store, bot_id: &str, kind: &str, title: &str, body: &str) -> Result<Notification, String> {
    let mut list = load(store);
    let n = Notification {
        id: crate::state::next_id("ntf"),
        at_secs: now_secs(),
        bot_id: bot_id.to_string(),
        kind: kind.to_string(),
        title: title.to_string(),
        body: super::vault::scrub_vault_secrets(store, bot_id, body).chars().take(1_000).collect(),
        read: false,
    };
    list.push(n.clone());
    save(store, &list)?;
    Ok(n)
}

/// Unread ones, newest first.
pub fn unread(store: &Store, limit: usize) -> Vec<Notification> {
    load(store).into_iter().rev().filter(|n| !n.read).take(limit).collect()
}

/// Marks `ids` read (every one when `ids` is empty); how many changed.
pub fn mark_read(store: &Store, ids: &[String]) -> Result<usize, String> {
    let mut list = load(store);
    let mut changed = 0;
    for n in list.iter_mut().filter(|n| !n.read && (ids.is_empty() || ids.contains(&n.id))) {
        n.read = true;
        changed += 1;
    }
    if changed > 0 {
        save(store, &list)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(tag: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kbot-ntf-{tag}-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        (store, dir)
    }

    #[test]
    fn kept_newest_first_marked_read_and_bounded() {
        let (store, dir) = store("basic");
        let a = record(&store, "b", "approval", "Bot needs you", "Run rm -rf build/").unwrap();
        let b = record(&store, "b", "failure", "Daily report failed", "Timed out").unwrap();
        let u = unread(&store, 10);
        assert_eq!(u.iter().map(|n| n.id.clone()).collect::<Vec<_>>(), vec![b.id.clone(), a.id.clone()]);
        assert_eq!(mark_read(&store, std::slice::from_ref(&a.id)).unwrap(), 1);
        assert_eq!(unread(&store, 10).len(), 1);
        assert_eq!(mark_read(&store, &[]).unwrap(), 1);
        assert!(unread(&store, 10).is_empty());
        for i in 0..KEEP + 5 {
            record(&store, "b", "report", &format!("n{i}"), "").unwrap();
        }
        assert_eq!(load(&store).len(), KEEP);
        let _ = fs::remove_dir_all(dir);
    }
}
