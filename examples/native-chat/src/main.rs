//! Example plugin: a chat panel drawn natively by the editor. Same echo
//! as `chat-plugin`, but the UI is described in Rust and rendered with
//! SwiftUI — no WebView, no HTML.
//!
//! It also shows workspace access: plugin.json asks for `"workspace":
//! "read"`, the user allows it once, and then `/ls` and `/read <file>` use
//! plain `std::fs`. The sandbox lets reads inside the workspace through and
//! refuses everything else ("Operation not permitted").

use std::path::{Component, Path};

use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::protocol::InitializeParams;
use korupsi_plugin_sdk::view::*;

/// Longest file excerpt `/read` shows.
const READ_PREVIEW_BYTES: usize = 2_000;

struct Message {
    id: usize,
    mine: bool,
    text: String,
}

#[derive(Default)]
struct Chat {
    messages: Vec<Message>,
    /// The workspace, when the user allowed access (the plugin runs in it).
    workspace: Option<String>,
}

impl Chat {
    fn push(&mut self, mine: bool, text: String) {
        let id = self.messages.len();
        self.messages.push(Message { id, mine, text });
    }

    fn bubble(message: &Message) -> Node {
        let body = text(&message.text).selectable().padding(8.0).corner_radius(12.0);
        let body = if message.mine {
            body.background("accent").foreground("onAccent")
        } else {
            body.background("fill")
        };
        // Stable ids keep SwiftUI from redrawing old bubbles.
        hstack([body]).align(if message.mine { "trailing" } else { "leading" }).id(format!("m{}", message.id))
    }
}

impl Chat {
    fn reply(&self, text: &str) -> String {
        if text == "/ls" {
            return self.list_workspace();
        }
        if let Some(path) = text.strip_prefix("/read ") {
            return Self::read_file(path.trim());
        }
        // A real plugin would call an LLM here (on a thread) and stream the reply.
        format!("Echo: {text}\n\nTry /ls or /read <file>.")
    }

    fn list_workspace(&self) -> String {
        let Some(workspace) = &self.workspace else {
            return "No workspace access. Allow it with Review Permissions… in the ⋯ menu.".into();
        };
        match std::fs::read_dir(".") {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                format!("{} ({} items):\n{}", workspace, names.len(), names.join("\n"))
            }
            Err(e) => format!("Can't list the workspace: {e}"),
        }
    }

    /// Relative paths only: the plugin may also try `/etc/passwd` or `..`,
    /// and the sandbox would refuse, but a clear message is friendlier.
    fn read_file(path: &str) -> String {
        let p = Path::new(path);
        if p.is_absolute() || p.components().any(|c| c == Component::ParentDir) {
            return "Use a path inside the workspace, like src/main.rs.".into();
        }
        match std::fs::read(p) {
            Ok(bytes) => {
                let shown = &bytes[..bytes.len().min(READ_PREVIEW_BYTES)];
                let more = if bytes.len() > READ_PREVIEW_BYTES { "\n…" } else { "" };
                format!("{path} ({} bytes):\n{}{more}", bytes.len(), String::from_utf8_lossy(shown))
            }
            Err(e) => format!("Can't read {path}: {e}"),
        }
    }
}

impl App for Chat {
    fn on_initialize(&mut self, params: &InitializeParams) {
        self.workspace = params.workspace.clone();
    }

    fn view(&self) -> Node {
        let log = if self.messages.is_empty() {
            empty_state("No Messages", "bubble.left.and.bubble.right", "Messages you send appear here.")
        } else {
            scroll(self.messages.iter().map(Self::bubble)).stick_to_bottom().spacing(6.0).padding(12.0)
        };
        vstack([
            log,
            divider(),
            hstack([
                text_field("input", "Message").multiline(5).on_submit("send"),
                button("Send", "send").prominent().icon("arrow.up").help("Send (Return)"),
            ])
            .spacing(8.0)
            .padding(10.0),
        ])
        .spacing(0.0)
    }

    fn on_action(&mut self, action: &str, values: &Values, ui: &mut Ui) {
        if action != "send" {
            return ui.skip_render();
        }
        let text = values.get("input").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if text.is_empty() {
            return ui.skip_render();
        }
        let reply = self.reply(&text);
        self.push(true, text);
        self.push(false, reply);
        ui.set_value("input", "");
    }
}

fn main() {
    run_app(Chat::default());
}
