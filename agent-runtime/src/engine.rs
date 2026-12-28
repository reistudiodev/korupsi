//! Unified running engine handle across all BYOA local & API runtimes.

use std::io;

use crate::acp::AcpGenericEngine;
use crate::antigravity::AntigravityEngine;
use crate::caps::Capabilities;
use crate::claude::Session as ClaudeSession;
use crate::claude_wire;
use crate::codex::CodexEngine;
use crate::custom::CustomEngine;
use crate::grok::GrokEngine;
use crate::kind::RuntimeKind;
use crate::op::Op;
use crate::openai_compat::OpenAiCompatEngine;
use crate::pi::PiEngine;

/// A running local agent process or streaming API session. Dropping it stops
/// the underlying subprocess / stream.
pub enum RuntimeEngine {
    Claude(ClaudeSession),
    Grok(GrokEngine),
    Antigravity(AntigravityEngine),
    Codex(CodexEngine),
    Acp(AcpGenericEngine),
    Pi(PiEngine),
    Api(OpenAiCompatEngine),
    Custom(CustomEngine),
}

impl RuntimeEngine {
    pub fn kind(&self) -> RuntimeKind {
        match self {
            RuntimeEngine::Claude(_) => RuntimeKind::Claude,
            RuntimeEngine::Grok(_) => RuntimeKind::Grok,
            RuntimeEngine::Antigravity(_) => RuntimeKind::Antigravity,
            RuntimeEngine::Codex(_) => RuntimeKind::Codex,
            RuntimeEngine::Acp(_) => RuntimeKind::Acp,
            RuntimeEngine::Pi(_) | RuntimeEngine::Api(_) => RuntimeKind::Api,
            RuntimeEngine::Custom(_) => RuntimeKind::Custom,
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            RuntimeEngine::Claude(s) => s.generation,
            RuntimeEngine::Grok(e) => e.generation,
            RuntimeEngine::Antigravity(e) => e.generation,
            RuntimeEngine::Codex(e) => e.generation,
            RuntimeEngine::Acp(e) => e.generation,
            RuntimeEngine::Pi(e) => e.generation,
            RuntimeEngine::Api(e) => e.generation,
            RuntimeEngine::Custom(e) => e.generation,
        }
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        match self {
            RuntimeEngine::Claude(session) => match op {
                Op::Interrupt { cancel_queued } => session.interrupt(*cancel_queued),
                Op::SetMode { mode } => session.set_permission_mode(mode),
                other => match claude_wire::message(other) {
                    Some(message) => session.send(&message),
                    None => Ok(()),
                },
            },
            RuntimeEngine::Grok(engine) => engine.send(op),
            RuntimeEngine::Antigravity(engine) => engine.send(op),
            RuntimeEngine::Codex(engine) => engine.send(op),
            RuntimeEngine::Acp(engine) => engine.send(op),
            RuntimeEngine::Pi(engine) => engine.send(op),
            RuntimeEngine::Api(engine) => engine.send(op),
            RuntimeEngine::Custom(engine) => engine.send(op),
        }
    }

    pub fn caps(&self) -> Capabilities {
        match self {
            // As an app server Codex takes images and goes back in its own
            // memory.
            RuntimeEngine::Codex(e) if e.app_server() => Capabilities { images: true, rewind: true, ..self.kind().caps() },
            _ => self.kind().caps(),
        }
    }
}
