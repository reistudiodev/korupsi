//! Example plugin: a chat panel. Replies with an echo; a real plugin would
//! call an LLM API here (it runs in its own process, so it may use the
//! network without the editor ever touching it).

use korupsi_plugin_sdk::{run, send_ui_update, Plugin};
use serde_json::{json, Value};

struct ChatPlugin {
    sent: usize,
}

impl Plugin for ChatPlugin {
    fn on_ui_event(&mut self, params: Value) {
        match params["type"].as_str() {
            Some("chat:send") => {
                let text = params["text"].as_str().unwrap_or("").trim();
                if text.is_empty() {
                    return;
                }
                self.sent += 1;
                send_ui_update(json!({
                    "type": "chat:response",
                    "text": format!("Echo: {text}"),
                    "count": self.sent,
                }));
            }
            Some("ping") => send_ui_update(json!({ "type": "pong" })),
            other => eprintln!("chat-plugin: unknown ui event {other:?}"),
        }
    }
}

fn main() {
    run(ChatPlugin { sent: 0 });
}
