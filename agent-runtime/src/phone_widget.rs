//! Home Screen widgets an agent makes for the paired phone.
//!
//! The `phone_widget` tool writes `~/.korupsi/phone/widgets.json`; the phone
//! bridge (`korupsi-phone`) watches that file and sends the list to every
//! connected phone, whose widget extension draws it. A widget is text, a
//! gauge or a checklist, with up to two buttons that send a message back to
//! the chat in `folder`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const TOOL: &str = "phone_widget";
/// The most widgets kept; the oldest go first.
pub const MAX_WIDGETS: usize = 8;
const MAX_ITEMS: usize = 8;
const MAX_BUTTONS: usize = 2;

/// `~/.korupsi/phone`: made by the phone bridge, so its presence means a
/// phone has been connected on this computer.
pub fn dir() -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
    home.join(".korupsi").join("phone")
}

pub fn store_path() -> PathBuf {
    dir().join("widgets.json")
}

/// Offered to API engines once a phone was set up here.
pub fn available() -> bool {
    dir().is_dir()
}

pub fn spec() -> Value {
    json!({
        "name": TOOL,
        "description": "Put a widget on the user's phone Home Screen (Korupsi app), or update/remove one. Use it when the user asks for a widget, or to show live progress they want to glance at (a build, a migration, a checklist). Keep text short: it shows in a small square. Reuse the same `id` to update a widget; buttons send their `send` text back to this chat when tapped.",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Short stable name, e.g. \"deploy\". The same id updates that widget." },
                "title": { "type": "string", "description": "Shown at the top (a few words)." },
                "kind": { "type": "string", "enum": ["text", "gauge", "checklist"] },
                "text": { "type": "string", "description": "text: the body (≤ 200 characters). gauge/checklist: an optional caption." },
                "value": { "type": "number", "description": "gauge: progress from 0 to 1." },
                "items": {
                    "type": "array",
                    "description": "checklist: up to 8 items.",
                    "items": { "type": "object", "properties": { "text": { "type": "string" }, "done": { "type": "boolean" } }, "required": ["text"] }
                },
                "buttons": {
                    "type": "array",
                    "description": "Up to 2 buttons; tapping one opens the app and sends `send` to this chat.",
                    "items": { "type": "object", "properties": { "label": { "type": "string" }, "send": { "type": "string" } }, "required": ["label", "send"] }
                },
                "remove": { "type": "boolean", "description": "Remove the widget with this id instead." }
            },
            "required": ["id"]
        }
    })
}

/// The widgets as saved (newest first); a missing or broken file is none.
pub fn load(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["widgets"].as_array().cloned())
        .unwrap_or_default()
}

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// A tool call's arguments as a widget, checked and trimmed to fit.
pub fn widget_from_args(args: &Value, folder: &Path, now: u64) -> Result<Value, String> {
    let id = clip(args["id"].as_str().unwrap_or(""), 40);
    if id.is_empty() {
        return Err("`id` is missing.".into());
    }
    let kind = args["kind"].as_str().unwrap_or("text");
    if !matches!(kind, "text" | "gauge" | "checklist") {
        return Err(format!("Unknown kind `{kind}`: use text, gauge or checklist."));
    }
    let items: Vec<Value> = args["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| {
            let text = clip(i["text"].as_str()?, 60);
            (!text.is_empty()).then(|| json!({ "text": text, "done": i["done"].as_bool().unwrap_or(false) }))
        })
        .take(MAX_ITEMS)
        .collect();
    if kind == "checklist" && items.is_empty() {
        return Err("A checklist needs `items`.".into());
    }
    let buttons: Vec<Value> = args["buttons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let label = clip(b["label"].as_str()?, 20);
            let send = clip(b["send"].as_str()?, 500);
            (!label.is_empty() && !send.is_empty()).then(|| json!({ "label": label, "send": send }))
        })
        .take(MAX_BUTTONS)
        .collect();
    let mut w = json!({
        "id": id,
        "title": clip(args["title"].as_str().unwrap_or(&id), 40),
        "kind": kind,
        "text": clip(args["text"].as_str().unwrap_or(""), 200),
        "items": items,
        "buttons": buttons,
        "folder": folder.to_string_lossy(),
        "updatedAt": now,
    });
    if kind == "gauge" {
        let value = args["value"].as_f64().ok_or("A gauge needs `value` (0 to 1).")?;
        w["value"] = json!(value.clamp(0.0, 1.0));
    }
    Ok(w)
}

/// `widgets` with `widget` put first in place of the one with its id.
pub fn upsert(widgets: &[Value], widget: Value) -> Vec<Value> {
    let id = widget["id"].clone();
    let mut out = vec![widget];
    out.extend(widgets.iter().filter(|w| w["id"] != id).cloned());
    out.truncate(MAX_WIDGETS);
    out
}

/// Runs the tool: saves the widget (or removes it) and says what happened.
pub fn call(args: &Value, folder: &Path) -> Result<String, String> {
    call_at(&store_path(), args, folder, crate::otel::now_unix_ns() / 1_000_000_000)
}

pub fn call_at(path: &Path, args: &Value, folder: &Path, now: u64) -> Result<String, String> {
    let widgets = load(path);
    let (next, said) = if args["remove"].as_bool() == Some(true) {
        let id = args["id"].as_str().unwrap_or("");
        let kept: Vec<Value> = widgets.iter().filter(|w| w["id"] != id).cloned().collect();
        if kept.len() == widgets.len() {
            return Err(format!("There is no phone widget `{id}`."));
        }
        (kept, format!("Removed the phone widget “{id}”."))
    } else {
        let w = widget_from_args(args, folder, now)?;
        let said = format!("The phone widget “{}” is updated; the phone shows it once it's connected. Add the Korupsi widget to the Home Screen if it isn't there.", w["title"].as_str().unwrap_or(""));
        (upsert(&widgets, w), said)
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't save the widget: {e}"))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json!({ "widgets": next }).to_string()).map_err(|e| format!("Couldn't save the widget: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("Couldn't save the widget: {e}"))?;
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_updates_and_removes_widgets() {
        let dir = std::env::temp_dir().join(format!("korupsi-widgets-{}", std::process::id()));
        let path = dir.join("widgets.json");
        let folder = Path::new("/work/app");
        call_at(&path, &json!({ "id": "deploy", "title": "Deploy", "kind": "gauge", "value": 1.7, "buttons": [{ "label": "Retry", "send": "retry the deploy" }, { "label": "x", "send": "" }] }), folder, 10).unwrap();
        call_at(&path, &json!({ "id": "todo", "kind": "checklist", "items": [{ "text": "tests", "done": true }, { "text": "docs" }] }), folder, 11).unwrap();
        let w = load(&path);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0]["id"], "todo");
        assert_eq!(w[1]["value"], 1.0, "clamped");
        assert_eq!(w[1]["buttons"].as_array().unwrap().len(), 1, "a button with nothing to send is dropped");
        assert_eq!(w[1]["folder"], "/work/app");

        call_at(&path, &json!({ "id": "deploy", "kind": "text", "text": "Done" }), folder, 12).unwrap();
        let w = load(&path);
        assert_eq!((w.len(), w[0]["id"].as_str(), w[0]["text"].as_str()), (2, Some("deploy"), Some("Done")));

        assert!(call_at(&path, &json!({ "id": "todo", "remove": true }), folder, 13).is_ok());
        assert!(call_at(&path, &json!({ "id": "todo", "remove": true }), folder, 14).is_err());
        assert!(call_at(&path, &json!({ "id": "c", "kind": "checklist" }), folder, 15).is_err());
        assert!(call_at(&path, &json!({ "id": "g", "kind": "gauge" }), folder, 15).is_err());
        assert_eq!(load(&path).len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
