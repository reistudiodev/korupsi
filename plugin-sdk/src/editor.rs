//! The editor API: open a file, read the active file and selection, let the
//! user choose files, or show a diff for the user to accept.
//!
//! Needs `"permissions": {"editor": "read"}` (or `"edit"` for diffs) in
//! plugin.json, and the user's consent; without it the editor answers every
//! request with an error. Positions are LSP-style: 0-based `line`, and
//! `character` in UTF-16 code units.
//!
//! | Method              | Access | Params                                           | Result |
//! |---------------------|--------|--------------------------------------------------|--------|
//! | `editor/openFile`   | read   | `{path, line?, character?}`                      | `null` |
//! | `editor/activeFile` | read   | `{includeText?}`                                 | `{path, relativePath, dirty, selection?, text?}` or `null` |
//! | `editor/chooseFiles`| read   | `{prompt?, multiple?, images?}`                  | `{paths: [...]}` (empty if cancelled) |
//! | `editor/showDiff`   | edit   | `{path, proposed, original?, title?, apply?}`    | `{accepted}` |
//!
//! Three ways to ask, by where the answer should go:
//! - [`request_tagged`]: to [`crate::Plugin::on_editor_reply`] /
//!   [`crate::app::App::on_editor_reply`], with your tag. The usual choice in a
//!   handler: an [`App`](crate::app::App) re-renders after it.
//! - [`request_with`]: to a closure, run on the message thread.
//! - [`request`]: blocks until the answer comes. Only from your own threads:
//!   the answer arrives through the message loop, so blocking the loop would
//!   wait forever (it returns an error instead).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use serde_json::{json, Value};

/// The editor's answer: its result, or why it refused.
pub type Reply = Result<Value, String>;

enum Waiter {
    Callback(Box<dyn FnOnce(Reply) + Send>),
    Tagged(String),
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PENDING: OnceLock<Mutex<HashMap<u64, Waiter>>> = OnceLock::new();
static LOOP_THREAD: OnceLock<ThreadId> = OnceLock::new();

fn pending() -> MutexGuard<'static, HashMap<u64, Waiter>> {
    PENDING.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn send(method: &str, params: Value, waiter: Waiter) -> u64 {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    pending().insert(id, waiter);
    crate::write_notification("editor:request", json!({ "id": id, "method": method, "params": params }));
    id
}

/// Asks the editor; the answer goes to `on_editor_reply` with `tag`.
pub fn request_tagged(tag: &str, method: &str, params: Value) {
    send(method, params, Waiter::Tagged(tag.to_string()));
}

/// Asks the editor; `on_reply` runs on the message thread with the answer.
pub fn request_with(method: &str, params: Value, on_reply: impl FnOnce(Reply) + Send + 'static) {
    send(method, params, Waiter::Callback(Box::new(on_reply)));
}

/// Asks the editor and waits up to `timeout` for the answer. Call it from
/// your own threads, never from a handler (see the module docs).
pub fn request(method: &str, params: Value, timeout: Duration) -> Reply {
    if LOOP_THREAD.get() == Some(&std::thread::current().id()) {
        return Err("editor::request would block the message loop; use request_tagged or request_with".into());
    }
    let (tx, rx) = mpsc::channel();
    let id = send(method, params, Waiter::Callback(Box::new(move |reply| drop(tx.send(reply)))));
    rx.recv_timeout(timeout).unwrap_or_else(|_| {
        pending().remove(&id);
        Err(format!("the editor didn't answer {method} within {}s", timeout.as_secs()))
    })
}

/// Opens `path` (absolute, or relative to the workspace) in a tab, at
/// `line` (0-based) if given. Fire-and-forget.
pub fn open_file(path: &str, line: Option<u32>) {
    let mut params = json!({ "path": path });
    if let Some(line) = line {
        params["line"] = line.into();
    }
    request_with("editor/openFile", params, |reply| {
        if let Err(e) = reply {
            eprintln!("editor/openFile: {e}");
        }
    });
}

/// Shows a native confirmation dialog (NSAlert) with customizable title, message, and buttons.
/// The callback receives the chosen button title, or None if dismissed.
pub fn confirm(title: &str, message: &str, buttons: &[&str], callback: impl FnOnce(Option<String>) + Send + 'static) {
    let params = json!({
        "title": title,
        "message": message,
        "buttons": buttons,
    });
    request_with("editor/confirm", params, move |reply| {
        let choice = reply.ok().and_then(|v| v["choice"].as_str().map(String::from));
        callback(choice);
    });
}

/// Puts `text` on the clipboard through the editor (`editor/setClipboard`),
/// for systems without a clipboard command line tool every plugin can rely
/// on (Windows, Linux). Fire-and-forget.
pub fn set_clipboard(text: &str) {
    request_with("editor/setClipboard", json!({ "text": text }), |reply| {
        if let Err(e) = reply {
            eprintln!("editor/setClipboard: {e}");
        }
    });
}

/// Called by the message loop once, on its own thread.
pub(crate) fn mark_loop_thread() {
    let _ = LOOP_THREAD.set(std::thread::current().id());
}

/// An `editor:response`: runs the closure waiting for it, or returns the tag
/// to hand to `on_editor_reply`. Unknown ids (timed out) are dropped.
pub(crate) fn take_response(params: &Value) -> Option<(String, Reply)> {
    let id = params["id"].as_u64()?;
    let waiter = pending().remove(&id)?;
    let reply = match &params["error"] {
        Value::Null => Ok(params["result"].clone()),
        Value::String(message) => Err(message.clone()),
        other => Err(other["message"].as_str().map_or_else(|| other.to_string(), str::to_string)),
    };
    match waiter {
        Waiter::Callback(callback) => {
            callback(reply);
            None
        }
        Waiter::Tagged(tag) => Some((tag, reply)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_replies_come_back_with_their_tag() {
        let id = send("editor/activeFile", json!({}), Waiter::Tagged("active".into()));
        let (tag, reply) = take_response(&json!({ "id": id, "result": { "path": "/w/a.rs" } })).expect("tagged");
        assert_eq!(tag, "active");
        assert_eq!(reply.unwrap()["path"], "/w/a.rs");
        assert!(take_response(&json!({ "id": id, "result": null })).is_none(), "answered once");
    }

    #[test]
    fn callbacks_get_errors() {
        let (tx, rx) = mpsc::channel();
        let id = send("editor/showDiff", json!({}), Waiter::Callback(Box::new(move |r| tx.send(r).unwrap())));
        assert!(take_response(&json!({ "id": id, "error": "needs editor access \"edit\"" })).is_none());
        assert_eq!(rx.recv().unwrap(), Err("needs editor access \"edit\"".to_string()));
    }

    #[test]
    fn blocking_on_the_loop_thread_is_refused() {
        let handle = std::thread::spawn(|| {
            mark_loop_thread();
            request("editor/activeFile", json!({}), Duration::from_secs(1))
        });
        assert!(handle.join().unwrap().unwrap_err().contains("block the message loop"));
    }
}
