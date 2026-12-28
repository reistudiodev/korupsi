//! The agent behind the panel. The panel speaks in operations ("send this
//! prompt", "answer that request") and hears `events::Event`s back, so the
//! agent program can change without the panel knowing: Pi over its own RPC,
//! or Grok Build over ACP.

use std::io;

use serde_json::{json, Value};

use crate::acp::AcpSession;
use crate::events;
use crate::pi::Session;

/// `agentBackend` values: what the Welcome screen offers.
pub const PI: &str = "pi";
pub const GROK: &str = "grok";

/// An answer to a request from the agent (approval, question, dialog).
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// The chosen option or typed text.
    Value(String),
    Confirm(bool),
    Cancel,
    /// An ask_user question: the ticked options and/or a typed answer.
    Ask { answers: Vec<String>, custom: Option<String> },
}

impl Reply {
    fn to_pi(&self, request_id: &str) -> Value {
        match self {
            Reply::Value(value) => events::ui_value(request_id, value),
            Reply::Confirm(confirmed) => events::ui_confirm(request_id, *confirmed),
            Reply::Cancel => events::ui_cancel(request_id),
            Reply::Ask { answers, custom } => events::ask_answer(request_id, answers, custom.as_deref()),
        }
    }
}

pub enum Backend {
    Pi(Session),
    Acp(AcpSession),
}

impl Backend {
    /// The `agentBackend` value this is.
    pub fn name(&self) -> &'static str {
        match self {
            Backend::Pi(_) => PI,
            Backend::Acp(_) => GROK,
        }
    }

    /// Asks for the session id and the model's thinking levels.
    pub fn refresh(&self) -> io::Result<()> {
        match self {
            Backend::Pi(session) => {
                session.send(&events::get_state(&session.next_id()))?;
                session.send(&events::get_thinking_levels(&session.next_id()))
            }
            // Comes by itself once the session exists.
            Backend::Acp(_) => Ok(()),
        }
    }

    /// `images`: path, media type and base64 data of each. Pi reads the
    /// files itself; Grok takes them in the prompt.
    pub fn prompt(&self, text: &str, images: &[(String, String, String)]) -> io::Result<()> {
        match self {
            Backend::Pi(session) => {
                let mut message = text.to_string();
                for (path, ..) in images {
                    message.push_str(&format!("\n@{path}"));
                }
                session.send(&events::prompt(&session.next_id(), &message))
            }
            Backend::Acp(session) => {
                let images: Vec<_> = images.iter().map(|(_, media_type, data)| (media_type.clone(), data.clone())).collect();
                session.prompt(text, &images)
            }
        }
    }

    pub fn abort(&self) -> io::Result<()> {
        match self {
            Backend::Pi(session) => session.send(&events::abort(&session.next_id())),
            Backend::Acp(session) => session.abort(),
        }
    }

    pub fn reply(&self, request_id: &str, reply: &Reply) -> io::Result<()> {
        match self {
            Backend::Pi(session) => session.send(&reply.to_pi(request_id)),
            Backend::Acp(session) => session.reply(request_id, reply),
        }
    }

    /// Switches model live. The answer brings the new model's levels.
    pub fn set_model(&self, provider: &str, model: &str) -> io::Result<()> {
        match self {
            Backend::Pi(session) => {
                session.send(&set_model_command(provider, model))?;
                session.send(&events::get_thinking_levels("levels"))
            }
            // Grok is set up for one model and level: the caller restarts it,
            // and the conversation continues.
            Backend::Acp(_) => Ok(()),
        }
    }

    pub fn set_thinking(&self, level: &str) -> io::Result<()> {
        match self {
            Backend::Pi(session) => session.send(&set_thinking_command(level)),
            // See `set_model`.
            Backend::Acp(_) => Ok(()),
        }
    }

    /// Stops the agent's process tree.
    pub fn kill(&self) {
        match self {
            Backend::Pi(session) => session.kill(),
            Backend::Acp(session) => session.kill(),
        }
    }
}

fn set_model_command(provider: &str, model: &str) -> Value {
    json!({ "type": "set_model", "provider": provider, "modelId": model })
}

fn set_thinking_command(level: &str) -> Value {
    json!({ "type": "set_thinking_level", "level": level })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pi must keep receiving exactly what it did before this layer.
    #[test]
    fn pi_gets_the_same_commands_as_before() {
        assert_eq!(Reply::Value("Allow".into()).to_pi("r1"), events::ui_value("r1", "Allow"));
        assert_eq!(Reply::Confirm(true).to_pi("r1"), events::ui_confirm("r1", true));
        assert_eq!(Reply::Confirm(false).to_pi("r1"), events::ui_confirm("r1", false));
        assert_eq!(Reply::Cancel.to_pi("r1"), events::ui_cancel("r1"));
        let answers = vec!["Email".to_string()];
        assert_eq!(
            Reply::Ask { answers: answers.clone(), custom: Some("typed".into()) }.to_pi("r1"),
            events::ask_answer("r1", &answers, Some("typed"))
        );
        assert_eq!(set_model_command("openai", "gpt-4o"), json!({ "type": "set_model", "provider": "openai", "modelId": "gpt-4o" }));
        assert_eq!(set_thinking_command("high"), json!({ "type": "set_thinking_level", "level": "high" }));
    }
}
