//! What the panel asks of an engine. `State` and the action handlers only
//! make these; the engine turns them into its own messages
//! (`crate::engine`), so they never write an engine's protocol.

use serde_json::Value;

use crate::image::PreparedImage;

/// How the user answered a permission request or a question card.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Allowed. `input` is what runs: as asked, as edited in a review, or an
    /// AskUserQuestion's input with its answers.
    Allow { input: Value },
    /// Allowed, and the engine's suggested rules (the request's opaque
    /// `suggestions`) are kept, so it doesn't ask again.
    AllowAlways { input: Value, rules: Value },
    Deny { message: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// A user message. `uuid`: the engine reports its lifecycle (queued,
    /// started) and can withdraw it while it waits (`caps.queue`).
    Prompt { text: String, images: Vec<PreparedImage>, uuid: Option<String> },
    /// The answer to request `request_id`.
    Answer { request_id: String, reply: Reply },
    /// Stops the turn; `cancel_queued` also drops the messages waiting.
    Interrupt { cancel_queued: bool },
    /// Switches the running session's permission mode (one of `State::available_modes`).
    SetMode { mode: String },
    /// A request only some engines take: `request` is its payload, with a
    /// `subtype` naming it (Claude Code's control requests: `mcp_status`,
    /// `get_skills_dialog`…). The answer comes back as
    /// `Event::ControlResponse` with this `request_id`. The panel only makes
    /// one when the engine's capabilities offer what it's for.
    Control { request_id: String, request: Value },
}

impl Op {
    pub fn prompt(text: &str, images: &[PreparedImage]) -> Op {
        Op::Prompt { text: text.to_string(), images: images.to_vec(), uuid: None }
    }
}
