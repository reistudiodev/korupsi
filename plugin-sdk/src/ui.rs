//! Messages a plugin sends on its own, outside a request/response pair.

use serde_json::{json, Value};

use crate::protocol::Notification;

/// Sends structured data (`{type, ...}`) for the plugin's panel to render;
/// it arrives in the WebView as `window.onPluginMessage(payload)`.
pub fn send_ui_update(payload: Value) {
    crate::write_message(&Notification { jsonrpc: "2.0", method: "ui:update", params: payload });
}

/// Asks the editor to do something, ignoring the answer. Prefer the
/// [`crate::editor`] module, which gets answers back.
pub fn editor_request(action: &str, params: Value) {
    crate::write_message(&Notification {
        jsonrpc: "2.0",
        method: "editor:request",
        params: json!({ "action": action, "params": params }),
    });
}

/// Sends a desktop notification request to the host (OS notification, dock badge,
/// optional sound when the app is unfocused). `urgency` is `"normal"` or `"attention"`.
pub fn send_notify(title: &str, body: &str, urgency: &str, session_id: Option<&str>, sound: bool) {
    crate::write_message(&Notification {
        jsonrpc: "2.0",
        method: "ui:notify",
        params: json!({
            "title": title,
            "body": body,
            "urgency": urgency,
            "sessionId": session_id,
            "sound": sound,
        }),
    });
}
