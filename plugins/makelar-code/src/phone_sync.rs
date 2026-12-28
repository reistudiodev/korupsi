//! Live conversation & progress snapshots for paired mobile phones (`_phone`).
//!
//! Only active while at least one phone is connected (`phone:sync` editor event
//! from the desktop host): when no phone is connected, nothing is serialized or
//! published so desktop streaming keeps zero extra overhead.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::state::{Decision, Item, ItemKind, State};
use crate::tabs::Tabs;

/// Host value key published via `ui:setValues` when phone sync is active.
pub const PHONE_VALUE: &str = "_phone";

/// Maximum chat items included per live tab snapshot (matches history replay).
const MAX_LIVE_ITEMS: usize = 400;
/// Maximum tool result characters sent in a live snapshot.
const MAX_TOOL_RESULT_CHARS: usize = 2000;
/// Coalescing interval for high-frequency token-streaming updates.
const STREAM_INTERVAL: Duration = Duration::from_millis(120);

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_DRAFT_ID: AtomicU64 = AtomicU64::new(1);
static LAST_STREAM_PUBLISH: Mutex<Option<Instant>> = Mutex::new(None);

/// Enables or disables live `_phone` publishing.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::SeqCst);
}

/// Whether at least one phone is connected and wants live snapshots.
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::SeqCst)
}

/// Allocates a fresh unique id for an unsaved conversation tab.
pub fn next_draft_id() -> u64 {
    NEXT_DRAFT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Current Unix timestamp in seconds.
pub fn now_secs() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Stable draft session identifier before an engine assigns a real session id.
pub fn draft_session_id(draft_id: u64) -> String {
    format!("draft:{draft_id}")
}

/// Effective session id for a tab: its real `session_id` once known, else `draft:<id>`.
pub fn effective_session_id(s: &State) -> String {
    s.session_id.clone().unwrap_or_else(|| draft_session_id(s.draft_id))
}

/// Publishes the current `_phone` snapshot if phone sync is enabled.
/// When `streaming` is true, rate-limits updates to avoid flooding WebSockets
/// during fast token streaming; structural updates (`streaming == false`) go out immediately.
pub fn publish(tabs: &Tabs, force: bool, streaming: bool) {
    if !is_enabled() {
        return;
    }
    if streaming && !force {
        let mut last = LAST_STREAM_PUBLISH.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if last.is_some_and(|t| now.duration_since(t) < STREAM_INTERVAL) {
            return;
        }
        *last = Some(now);
    } else {
        *LAST_STREAM_PUBLISH.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
    crate::render::publish_values(vec![(PHONE_VALUE, snapshot(tabs))], force);
}

/// Human-readable live progress label for a conversation tab.
pub fn status_text(s: &State) -> Option<String> {
    if let Some(tool) = s.items.iter().rev().find_map(|item| match &item.kind {
        ItemKind::Permission { tool_name, decision: Decision::Pending, .. } => Some(tool_name.as_str()),
        _ => None,
    }) {
        return Some(format!("Waiting for approval ({tool})"));
    }
    if !s.running {
        return None;
    }
    match s.items.last().map(|i| &i.kind) {
        Some(ItemKind::Tool { name, outcome: None, .. }) => Some(format!("Running {name}…")),
        Some(ItemKind::Assistant { text, streaming: true }) if !text.trim().is_empty() => Some("Streaming response…".into()),
        Some(ItemKind::Thought { secs: None }) => Some("Thinking…".into()),
        _ if s.is_thinking() => Some("Thinking…".into()),
        _ => Some("Waiting for response…".into()),
    }
}

/// Builds the full `_phone` snapshot covering every open tab and every saved session.
pub fn snapshot(tabs: &Tabs) -> Value {
    let convs = tabs.all();
    let active_idx = tabs.active_index();

    struct LiveTab {
        id: String,
        promoted_from: Option<String>,
        title: String,
        timestamp: f64,
        messages: usize,
        running: bool,
        waiting: bool,
        unread: bool,
        current: bool,
        engine: String,
        worktree: Option<String>,
        status: Option<String>,
        items: Vec<Value>,
    }

    let mut live_tabs = Vec::with_capacity(convs.len());
    let mut workspace: Option<String> = None;
    let mut saved_sessions = Vec::new();
    let mut archived_ids: HashSet<String> = HashSet::new();
    let mut unread_ids: HashSet<String> = HashSet::new();
    let mut pinned_ids: HashSet<String> = HashSet::new();

    for (idx, conv) in convs.iter().enumerate() {
        let s = conv.state.lock().unwrap_or_else(|e| e.into_inner());
        let is_active = idx == active_idx;
        if is_active {
            workspace = s.workspace.clone();
            saved_sessions = s.sessions.clone();
            archived_ids = s.meta.archived.keys().cloned().collect();
            unread_ids = s.meta.unread.iter().cloned().collect();
            if let Some(dir) = s.data_dir.as_deref() {
                pinned_ids = crate::projects::Projects::load(std::path::Path::new(dir)).pinned.into_iter().collect();
            }
        }
        let id = effective_session_id(&s);
        let promoted_from = s.session_id.as_ref().filter(|_| s.draft_id > 0).map(|_| draft_session_id(s.draft_id));
        let title = s
            .custom_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| s.conversation_title());
        let title = if title.trim().is_empty() { "New chat".to_owned() } else { title };
        let waiting = s
            .items
            .iter()
            .any(|i| matches!(&i.kind, ItemKind::Permission { decision: Decision::Pending, .. }));
        let messages = s
            .items
            .iter()
            .filter(|i| matches!(&i.kind, ItemKind::User { .. } | ItemKind::Assistant { .. }))
            .count();
        let last_user_at = s.items.iter().rev().find_map(|i| match &i.kind {
            ItemKind::User { at, .. } if *at > 0.0 => Some(*at),
            _ => None,
        });
        let saved_ts = s
            .session_id
            .as_deref()
            .and_then(|sid| s.sessions.iter().find(|x| x.id == sid).map(|x| x.timestamp as f64));
        let timestamp = last_user_at
            .into_iter()
            .chain(saved_ts)
            .chain(std::iter::once(s.draft_created_at))
            .fold(0.0_f64, f64::max);
        let timestamp = if timestamp > 0.0 { timestamp } else { now_secs() };

        live_tabs.push(LiveTab {
            id,
            promoted_from,
            title: truncate_chars(&title, 80),
            timestamp,
            messages,
            running: s.running,
            waiting,
            unread: s.unread,
            current: is_active,
            engine: s.engine.id(),
            worktree: s.worktree_dir(),
            status: status_text(&s),
            items: items_json(&s.items),
        });
    }

    let current = live_tabs.iter().find(|t| t.current).map(|t| t.id.clone());
    let any_running = live_tabs.iter().any(|t| t.running);

    let mut live_chats = Map::new();
    let mut sessions = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for tab in &live_tabs {
        seen.insert(tab.id.clone());
        let mut live_obj = json!({
            "id": tab.id,
            "title": tab.title,
            "running": tab.running,
            "waiting": tab.waiting,
            "engine": tab.engine,
            "items": tab.items,
        });
        if let Some(ref status) = tab.status {
            live_obj["status"] = json!(status);
        }
        if let Some(ref from) = tab.promoted_from {
            live_obj["promotedFrom"] = json!(from);
        }
        live_chats.insert(tab.id.clone(), live_obj);

        let mut row = json!({
            "id": tab.id,
            "title": tab.title,
            "timestamp": tab.timestamp,
            "messages": tab.messages,
            "running": tab.running,
            "waiting": tab.waiting,
            "unread": tab.unread || unread_ids.contains(&tab.id),
            "current": tab.current,
            "live": true,
            "pinned": pinned_ids.contains(&tab.id),
            "engine": tab.engine,
        });
        if let Some(ref status) = tab.status {
            row["status"] = json!(status);
        }
        if let Some(ref wt) = tab.worktree {
            row["worktree"] = json!(wt.rsplit('/').next().unwrap_or(wt));
        }
        sessions.push((tab.timestamp, row));
    }

    for sess in saved_sessions {
        if archived_ids.contains(&sess.id) || !seen.insert(sess.id.clone()) {
            continue;
        }
        let ts = sess.timestamp as f64;
        let title = if sess.title.trim().is_empty() {
            "Untitled conversation"
        } else {
            sess.title.as_str()
        };
        let mut row = json!({
            "id": sess.id,
            "title": truncate_chars(title, 80),
            "timestamp": ts,
            "messages": sess.message_count,
            "running": false,
            "waiting": false,
            "unread": unread_ids.contains(&sess.id),
            "current": false,
            "live": false,
            "pinned": pinned_ids.contains(&sess.id),
            "engine": sess.engine.id(),
        });
        if let Some(ref wt) = sess.worktree {
            row["worktree"] = json!(wt.rsplit('/').next().unwrap_or(wt));
        }
        sessions.push((ts, row));
    }

    sessions.sort_by(|a, b| b.0.total_cmp(&a.0));
    sessions.truncate(200);

    json!({
        "workspace": workspace,
        "current": current,
        "running": any_running,
        "sessions": sessions.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
        "liveChats": Value::Object(live_chats),
    })
}

fn items_json(items: &[Item]) -> Vec<Value> {
    let mut out = Vec::new();
    for item in items {
        match &item.kind {
            ItemKind::User { text, images, .. } => {
                let mut obj = json!({
                    "kind": "user",
                    "id": item.id,
                    "text": text,
                });
                if !images.is_empty() {
                    let names: Vec<String> = images
                        .iter()
                        .enumerate()
                        .map(|(idx, p)| {
                            std::path::Path::new(p)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .filter(|n| !n.is_empty())
                                .unwrap_or_else(|| format!("image-{}", idx + 1))
                        })
                        .collect();
                    obj["attachments"] = json!(names);
                }
                out.push(obj);
            }
            ItemKind::Assistant { text, streaming } => {
                if !text.trim().is_empty() {
                    out.push(json!({
                        "kind": "assistant",
                        "id": item.id,
                        "text": text,
                        "streaming": streaming,
                    }));
                }
            }
            ItemKind::Tool { tool_use_id, name, input, outcome } => {
                let mut obj = json!({
                    "kind": "tool",
                    "id": tool_use_id,
                    "name": name,
                    "summary": tool_summary(input),
                });
                if let Some((result, is_error)) = outcome {
                    obj["result"] = json!(truncate_chars(result, MAX_TOOL_RESULT_CHARS));
                    obj["isError"] = json!(is_error);
                }
                out.push(obj);
            }
            ItemKind::Permission { request_id, tool_name, input, decision, .. } => {
                let mut obj = json!({
                    "kind": "permission",
                    "id": request_id,
                    "tool": tool_name,
                    "input": input,
                });
                let answer = match decision {
                    Decision::Pending => None,
                    Decision::Allowed | Decision::AllowedAlways => Some("allowed"),
                    Decision::Denied => Some("denied"),
                    Decision::Expired => Some("cancelled"),
                };
                if let Some(ans) = answer {
                    obj["answer"] = json!(ans);
                }
                out.push(obj);
            }
            ItemKind::Notice { text, is_error } => {
                if !text.trim().is_empty() {
                    out.push(json!({
                        "kind": "notice",
                        "id": item.id,
                        "text": text,
                        "isError": is_error,
                    }));
                }
            }
            ItemKind::Aside { question, answer, failed } => {
                let text = match answer {
                    Some(a) => format!("Aside: {question}\n{a}"),
                    None => format!("Aside: {question}…"),
                };
                out.push(json!({
                    "kind": "notice",
                    "id": item.id,
                    "text": text,
                    "isError": failed,
                }));
            }
            ItemKind::Thought { .. } => {}
        }
    }
    let skip = out.len().saturating_sub(MAX_LIVE_ITEMS);
    if skip > 0 {
        out.drain(..skip);
    }
    out
}

fn tool_summary(input: &Value) -> String {
    let raw = input["command"]
        .as_str()
        .or_else(|| input["file_path"].as_str())
        .or_else(|| input["pattern"].as_str())
        .or_else(|| input["url"].as_str())
        .or_else(|| input["description"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if input.is_null() {
                String::new()
            } else {
                input.to_string()
            }
        });
    truncate_chars(&raw, 160)
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::event::Event;
    use crate::agent::kind::EngineKind;
    use crate::tabs::Conv;

    #[test]
    fn snapshot_includes_unsaved_new_chat_and_live_progress() {
        let mut s = State::new();
        s.workspace = Some("/tmp/project".into());
        s.set_engine(EngineKind::Codex);
        let draft = draft_session_id(s.draft_id);

        let tabs = Tabs::new(Conv::new(s));
        let snap = snapshot(&tabs);
        assert_eq!(snap["current"], draft);
        assert_eq!(snap["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(snap["sessions"][0]["id"], draft);
        assert_eq!(snap["sessions"][0]["live"], true);
        assert_eq!(snap["sessions"][0]["engine"], "codex");
        assert_eq!(snap["sessions"][0]["running"], false);

        // User sends a prompt -> immediately waiting for response.
        {
            let conv = tabs.active();
            let mut st = conv.state.lock().unwrap();
            st.begin_turn("Fix the sync bug".into(), Vec::new(), None);
        }
        let snap = snapshot(&tabs);
        assert_eq!(snap["running"], true);
        assert_eq!(snap["sessions"][0]["running"], true);
        assert_eq!(snap["sessions"][0]["status"], "Waiting for response…");
        assert_eq!(snap["liveChats"][&draft]["items"][0]["kind"], "user");

        // Engine streams text and assigns real session id -> promotedFrom bridges draft id.
        {
            let conv = tabs.active();
            let mut st = conv.state.lock().unwrap();
            st.session_id = Some("sess-42".into());
            st.apply(Event::TextDelta("Working on it".into()));
        }
        let snap = snapshot(&tabs);
        assert_eq!(snap["current"], "sess-42");
        assert_eq!(snap["liveChats"]["sess-42"]["promotedFrom"], draft);
        assert_eq!(snap["liveChats"]["sess-42"]["status"], "Streaming response…");
        assert_eq!(snap["liveChats"]["sess-42"]["items"][1]["kind"], "assistant");
        assert_eq!(snap["liveChats"]["sess-42"]["items"][1]["streaming"], true);
    }

    #[test]
    fn status_text_reflects_pending_permission() {
        let mut s = State::new();
        s.running = true;
        s.push(ItemKind::Permission {
            request_id: "req-1".into(),
            tool_name: "Bash".into(),
            input: json!({ "command": "cargo test" }),
            suggestions: Value::Null,
            decision: Decision::Pending,
        });
        assert_eq!(status_text(&s).as_deref(), Some("Waiting for approval (Bash)"));
        let tabs = Tabs::new(Conv::new(s));
        let snap = snapshot(&tabs);
        assert_eq!(snap["sessions"][0]["waiting"], true);
    }
}
