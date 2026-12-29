//! Inlay hints (`textDocument/inlayHint`): the types the language server
//! infers ("x: Vec<String>"), drawn faintly after each line's end, as VS
//! Code's "inlay hints at end of line" style. Parameter-name hints are left
//! out there: away from their argument they read as noise. Asked for the
//! whole file once per text version, a beat after typing stops.

use korupsi_sync::LockExt;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor_core::manager::BufferId;
use ropey::Rope;
use serde_json::{json, Value};

use crate::window::window_local;
use crate::{lsp, refresh_editor, AppWindow, State};

#[derive(Default)]
struct Hints {
    /// The text version the hints are for (or were asked for).
    version: Option<u64>,
    pending: bool,
    /// Per line, its hints joined ("x: i32  y: String").
    lines: HashMap<usize, String>,
}

window_local! {
    static HINTS: RefCell<HashMap<PathBuf, Hints>> = RefCell::new(HashMap::new());
    /// View ▸ Toggle Inlay Hints.
    pub static ENABLED: Cell<bool> = const { Cell::new(true) };
}

/// Asks the server for the open file's hints when its text changed since
/// they were last asked for. `file`: (path, buffer, text).
pub fn update(app: &AppWindow, state: &Rc<RefCell<State>>, file: Option<(PathBuf, BufferId, Rope)>) {
    let Some((path, id, rope)) = file.filter(|_| ENABLED.get()) else { return };
    let version = editor_core::manager::global().locked().version(id);
    let ask = HINTS.with(|h| {
        let mut h = h.borrow_mut();
        let entry = h.entry(path.clone()).or_default();
        if entry.pending || (entry.version == version && version.is_some()) {
            return false;
        }
        entry.pending = true;
        entry.version = version;
        true
    });
    if !ask {
        return;
    }
    let last = rope.len_lines().saturating_sub(1);
    let params = json!({
        "textDocument": { "uri": korupsi_lsp::path_to_uri(&path) },
        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": last + 1, "character": 0 } },
    });
    let Some(rx) = lsp::request(&path, "textDocument/inlayHint", params) else {
        HINTS.with(|h| h.borrow_mut().remove(&path));
        return;
    };
    let (weak, state) = (app.as_weak(), state.clone());
    crate::assist::when_answered_result(rx, move |answer| {
        let lines = answer.ok().map(|v| by_line(&v, &rope)).unwrap_or_default();
        HINTS.with(|h| {
            if let Some(entry) = h.borrow_mut().get_mut(&path) {
                entry.pending = false;
                entry.lines = lines;
            }
        });
        if let (Some(app), Ok(s)) = (weak.upgrade(), state.try_borrow()) {
            refresh_editor(&app, &s);
        }
    });
}

/// The hints of `numbers` (lines on screen) in `path`.
pub fn for_lines(path: Option<&Path>, numbers: impl Iterator<Item = usize>) -> Vec<(usize, String)> {
    let Some(path) = path.filter(|_| ENABLED.get()) else { return Vec::new() };
    HINTS.with(|h| {
        let h = h.borrow();
        let Some(entry) = h.get(path) else { return Vec::new() };
        numbers.filter_map(|n| entry.lines.get(&n).map(|t| (n, t.clone()))).collect()
    })
}

/// Forgets every file's hints (turned off, or the servers restarted).
pub fn clear() {
    HINTS.with(|h| h.borrow_mut().clear());
}

/// The server's hints as text per line: a type hint (": T") gets the name
/// before it ("x: T"); parameter-name hints are dropped.
fn by_line(v: &Value, rope: &Rope) -> HashMap<usize, String> {
    let mut out: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
    for hint in v.as_array().into_iter().flatten() {
        if hint["kind"].as_u64() == Some(2) {
            continue;
        }
        let label = match &hint["label"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter_map(|p| p["value"].as_str()).collect(),
            _ => continue,
        };
        let label = label.trim().to_owned();
        let (Some(line), Some(character)) = (hint["position"]["line"].as_u64(), hint["position"]["character"].as_u64()) else { continue };
        let (line, character) = (line as usize, character as usize);
        if line >= rope.len_lines() || label.is_empty() {
            continue;
        }
        let text = if label.starts_with(':') { format!("{}{label}", word_before(rope, line, character)) } else { label };
        out.entry(line).or_default().push((character, text));
    }
    out.into_iter()
        .map(|(line, mut hints)| {
            hints.sort_by_key(|h| h.0);
            (line, hints.into_iter().map(|h| h.1).collect::<Vec<_>>().join("  "))
        })
        .collect()
}

/// The identifier ending at UTF-16 column `character` of `line`.
fn word_before(rope: &Rope, line: usize, character: usize) -> String {
    let text: String = rope.line(line).chars().collect();
    let mut utf16 = 0;
    let mut end = text.len();
    for (i, c) in text.char_indices() {
        if utf16 >= character {
            end = i;
            break;
        }
        utf16 += c.len_utf16();
    }
    let before = &text[..end];
    let start = before.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map_or(0, |i| i + 1);
    before[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_hints_get_their_names_and_parameter_hints_are_dropped() {
        let rope = Rope::from_str("let items = load();\nlet (a, b) = pair();\nf(1, 2);\n");
        let hints = json!([
            { "position": { "line": 0, "character": 9 }, "label": ": Vec<String>", "kind": 1 },
            { "position": { "line": 1, "character": 6 }, "label": [{ "value": ": " }, { "value": "i32" }], "kind": 1 },
            { "position": { "line": 1, "character": 9 }, "label": ": u8", "kind": 1 },
            { "position": { "line": 2, "character": 2 }, "label": "x:", "kind": 2 },
        ]);
        let got = by_line(&hints, &rope);
        assert_eq!(got.get(&0).map(String::as_str), Some("items: Vec<String>"));
        assert_eq!(got.get(&1).map(String::as_str), Some("a: i32  b: u8"));
        assert!(!got.contains_key(&2), "parameter names are left out");
    }
}
