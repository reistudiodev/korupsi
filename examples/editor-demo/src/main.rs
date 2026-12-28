//! Example plugin: one button per editor API method, with the editor's
//! answer shown underneath. Asks for `"editor": "edit"` in plugin.json.

use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::editor::{self, Reply};
use korupsi_plugin_sdk::protocol::InitializeParams;
use korupsi_plugin_sdk::view::*;
use serde_json::{json, Value};

#[derive(Default)]
struct Demo {
    /// What the editor granted ("none", "read", "edit").
    access: String,
    /// The active file, as last reported by an `editor:event`.
    active: Option<String>,
    /// The last call and its answer.
    last: Option<(String, Reply)>,
}

impl App for Demo {
    fn on_initialize(&mut self, params: &InitializeParams) {
        self.access = params.permissions.editor.clone();
    }

    fn view(&self) -> Node {
        let calls = vec![
            text_field("path", "File to open, e.g. src/main.rs").on_submit("open"),
            hstack([
                button("Open File", "open"),
                button("Active File", "active"),
                button("Choose Files…", "choose"),
                button("Show Diff…", "diff"),
            ])
            .spacing(8.0),
        ];
        let answer = match &self.last {
            None => vec![text("Press a button.").font("caption").foreground("secondary")],
            Some((call, Ok(result))) => vec![text(call).font("caption"), code(&pretty(result))],
            Some((call, Err(e))) => vec![text(call).font("caption"), text(e).foreground("red")],
        };
        let status = format!(
            "Editor access: {}. Active file: {}.",
            self.access,
            self.active.as_deref().unwrap_or("none")
        );
        form([
            section("Calls", calls),
            section("Answer", answer),
            section("Status", [
                text(&status).font("caption").foreground("secondary"),
                // Links can run actions too, e.g. file links in a reply.
                markdown(&format!("Or click: [Active File]({})", korupsi_plugin_sdk::markdown::action_url("active"))),
            ]),
        ])
    }

    fn on_action(&mut self, action: &str, values: &Values, _ui: &mut Ui) {
        let path = values.get("path").and_then(Value::as_str).unwrap_or("").trim().to_string();
        match action {
            "open" if !path.is_empty() => editor::request_tagged(action, "editor/openFile", json!({ "path": path, "line": 0 })),
            "open" => self.last = Some(("editor/openFile".into(), Err("Type a path first.".into()))),
            "active" => editor::request_tagged(action, "editor/activeFile", json!({})),
            "choose" => editor::request_tagged(action, "editor/chooseFiles", json!({ "prompt": "Choose", "multiple": true })),
            // Proposes a header comment on the active file (or the typed path).
            "diff" => {
                editor::request_with("editor/activeFile", json!({ "includeText": true }), move |reply| {
                    let file = reply.ok().filter(|f| !f.is_null());
                    let target = if path.is_empty() { file.as_ref().and_then(|f| f["path"].as_str()).map(str::to_string) } else { Some(path) };
                    let Some(target) = target else { return };
                    // The typed path may be relative; the editor reports both forms.
                    let same = |f: &&Value| f["path"] == target.as_str() || f["relativePath"] == target.as_str();
                    let original = file.as_ref().filter(same).and_then(|f| f["text"].as_str()).unwrap_or("");
                    let proposed = format!("// Reviewed with the Korupsi editor API demo.\n{original}");
                    editor::request_tagged("diff", "editor/showDiff", json!({
                        "path": target, "proposed": proposed, "title": "Add a header comment", "apply": true,
                    }));
                });
            }
            _ => {}
        }
    }

    fn on_editor_reply(&mut self, tag: &str, reply: Reply, _ui: &mut Ui) {
        let call = match tag {
            "open" => "editor/openFile",
            "active" => "editor/activeFile",
            "choose" => "editor/chooseFiles",
            "diff" => "editor/showDiff",
            other => other,
        };
        self.last = Some((call.to_string(), reply));
    }

    fn on_editor_event(&mut self, params: &Value, _ui: &mut Ui) {
        if params["type"] == "activeFile" {
            self.active = params["path"].as_str().map(str::to_string);
        }
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

fn main() {
    run_app(Demo::default());
}
