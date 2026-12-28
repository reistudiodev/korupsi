//! Live desktop workspace state shared with paired mobile phones.
//!
//! The Rust desktop app pushes snapshots produced by the Makelar Code plugin
//! (`_phone`) into `Bridge::update_desktop_state`, and receives remote actions
//! (`DesktopCommand`) when a phone sends a message, approves a permission, or
//! stops a turn running on the desktop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Normalizes a workspace path for reliable matching between desktop windows
/// and mobile `cwd` values (e.g. symlink resolution such as `/var` -> `/private/var`).
pub fn canonical_workspace(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Live state of an open conversation tab on the desktop.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopLiveChat {
    pub id: String,
    pub promoted_from: Option<String>,
    pub title: String,
    pub running: bool,
    pub waiting: bool,
    pub status: Option<String>,
    pub engine: Option<String>,
    pub items: Vec<Value>,
}

/// Snapshot of one open desktop workspace window.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopWorkspaceSnapshot {
    pub workspace: PathBuf,
    pub current: Option<String>,
    pub running: bool,
    pub sessions: Vec<Value>,
    pub live_chats: HashMap<String, DesktopLiveChat>,
}

impl DesktopWorkspaceSnapshot {
    /// Parses a `_phone` host value published by `makelar-code`.
    pub fn from_phone_value(workspace: PathBuf, value: &Value) -> Self {
        let workspace = canonical_workspace(&workspace);
        let current = value["current"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let running = value["running"].as_bool().unwrap_or(false);
        let sessions = value["sessions"].as_array().cloned().unwrap_or_default();
        let mut live_chats = HashMap::new();
        if let Some(map) = value["liveChats"].as_object() {
            for (key, obj) in map {
                let id = obj["id"].as_str().unwrap_or(key).to_owned();
                let chat = DesktopLiveChat {
                    id: id.clone(),
                    promoted_from: obj["promotedFrom"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                    title: obj["title"].as_str().unwrap_or("Chat").to_owned(),
                    running: obj["running"].as_bool().unwrap_or(false),
                    waiting: obj["waiting"].as_bool().unwrap_or(false),
                    status: obj["status"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                    engine: obj["engine"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                    items: obj["items"].as_array().cloned().unwrap_or_default(),
                };
                live_chats.insert(id, chat);
            }
        }
        Self { workspace, current, running, sessions, live_chats }
    }

    /// Finds a live chat by its current id or its previous draft id (`promoted_from`).
    pub fn find_live_chat(&self, id: &str) -> Option<&DesktopLiveChat> {
        self.live_chats
            .get(id)
            .or_else(|| self.live_chats.values().find(|c| c.promoted_from.as_deref() == Some(id)))
    }
}

/// Commands dispatched from paired phones to the Rust desktop host.
#[derive(Clone, Debug)]
pub enum DesktopCommand {
    /// Number of connected phones changed (0 -> N enables live `_phone` sync; N -> 0 disables it).
    PhoneCountChanged(usize),
    /// Phone sent a prompt (and optional saved attachment paths) for a workspace/session.
    SendChat {
        workspace: PathBuf,
        session_id: Option<String>,
        text: String,
        files: Vec<PathBuf>,
    },
    /// Phone requested stopping an active turn in a workspace/session.
    Interrupt {
        workspace: PathBuf,
        session_id: Option<String>,
    },
    /// Phone pinned or unpinned a chat from its title menu.
    SetPin {
        workspace: PathBuf,
        session_id: String,
        pinned: bool,
    },
    /// Phone answered a pending permission prompt running in desktop.
    AnswerPermission {
        workspace: PathBuf,
        session_id: Option<String>,
        request_id: String,
        allow: bool,
    },
}
