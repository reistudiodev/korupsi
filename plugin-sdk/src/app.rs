//! The easy way to a native panel: implement [`App`] and call [`run_app`].
//! The SDK draws `view()` when the panel opens and again after every
//! action, so a plugin only keeps state and describes it.
//!
//! ```no_run
//! use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
//! use korupsi_plugin_sdk::view::*;
//!
//! #[derive(Default)]
//! struct Counter { clicks: u32 }
//!
//! impl App for Counter {
//!     fn view(&self) -> Node {
//!         vstack([text(&format!("{} clicks", self.clicks)), button("Click", "click").prominent()])
//!     }
//!     fn on_action(&mut self, action: &str, _values: &Values, _ui: &mut Ui) {
//!         if action == "click" { self.clicks += 1; }
//!     }
//! }
//!
//! fn main() { run_app(Counter::default()) }
//! ```

use serde_json::{json, Map, Value};

use crate::protocol::InitializeParams;
use crate::view::Node;
use crate::Plugin;

/// Current values of the panel's inputs, keyed by input id.
pub type Values = Map<String, Value>;

/// Requests that go out with the next render.
#[derive(Debug, Default)]
pub struct Ui {
    set: Map<String, Value>,
    skip_render: bool,
}

impl Ui {
    /// Changes an input's value (e.g. clear the message field after sending).
    pub fn set_value(&mut self, id: &str, value: impl Into<Value>) {
        self.set.insert(id.to_string(), value.into());
    }

    /// The action changed nothing visible; don't re-render.
    pub fn skip_render(&mut self) {
        self.skip_render = true;
    }
}

pub trait App {
    /// The whole panel, from the current state.
    fn view(&self) -> Node;

    /// A button, Return in a text field, or a changed toggle/picker.
    fn on_action(&mut self, action: &str, values: &Values, ui: &mut Ui);

    /// Called once, before the panel opens.
    fn on_initialize(&mut self, params: &InitializeParams) {
        let _ = params;
    }

    /// The editor opened the panel (or wants it drawn again, after a
    /// restart). `params` is the whole `panel:opened` event: what the host
    /// says about itself, e.g. `"hostChrome": 1` when it draws the panel's
    /// header natively. The panel is drawn afterwards.
    fn on_panel_opened(&mut self, params: &Value, ui: &mut Ui) {
        let _ = (params, ui);
    }

    /// The editor's answer to [`crate::editor::request_tagged`]; the panel
    /// is drawn again afterwards, like after an action.
    fn on_editor_reply(&mut self, tag: &str, reply: crate::editor::Reply, ui: &mut Ui) {
        let _ = (tag, reply, ui);
    }

    /// Something changed in the editor (see [`crate::Plugin::on_editor_event`]);
    /// the panel is drawn again afterwards.
    fn on_editor_event(&mut self, params: &Value, ui: &mut Ui) {
        let _ = (params, ui);
    }
}

/// Runs the message loop until the editor closes stdin.
pub fn run_app<A: App>(app: A) {
    crate::run(AppPlugin(app));
}

/// Sends the whole tree (the editor diffs it by node id).
pub fn render(root: &Node) {
    crate::write_notification("ui:render", json!({ "root": root.to_json() }));
}

/// The chat log at `path` (`chatlog`) changed, now at `seq`: the editor
/// reads its rows again. Instead of patches, once the editor reads the log.
pub fn chat_log_changed(path: &str, seq: u64) {
    crate::write_notification("ui:chatLog", json!({ "path": path, "seq": seq }));
}

/// Replaces the node with `id` (and its children) without resending the rest.
pub fn patch(id: &str, node: &Node) {
    crate::write_notification("ui:patch", json!({ "id": id, "node": node.to_json() }));
}

/// Sets input values in the panel.
pub fn set_values(values: Values) {
    crate::write_notification("ui:setValues", json!({ "values": values }));
}

struct AppPlugin<A>(A);

impl<A: App> Plugin for AppPlugin<A> {
    fn on_initialize(&mut self, params: &InitializeParams) {
        self.0.on_initialize(params);
    }

    fn on_ui_event(&mut self, params: Value) {
        let mut ui = Ui::default();
        match params["type"].as_str() {
            Some("panel:opened") => self.0.on_panel_opened(&params, &mut ui),
            Some("action") => {
                let action = params["action"].as_str().unwrap_or_default();
                let values = params["values"].as_object().cloned().unwrap_or_default();
                self.0.on_action(action, &values, &mut ui);
            }
            _ => return,
        }
        self.finish(ui);
    }

    fn on_editor_reply(&mut self, tag: &str, reply: crate::editor::Reply) {
        let mut ui = Ui::default();
        self.0.on_editor_reply(tag, reply, &mut ui);
        self.finish(ui);
    }

    fn on_editor_event(&mut self, params: Value) {
        let mut ui = Ui::default();
        self.0.on_editor_event(&params, &mut ui);
        self.finish(ui);
    }
}

impl<A: App> AppPlugin<A> {
    fn finish(&self, ui: Ui) {
        if !ui.skip_render {
            render(&self.0.view());
        }
        if !ui.set.is_empty() {
            set_values(ui.set);
        }
    }
}
