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
    Api(Box<OpenAiCompatEngine>),
    Custom(CustomEngine),
}

/// What every running engine does. A new engine implements this and gets a
/// [`RuntimeEngine`] variant (and an arm in `as_engine`); callers don't change.
pub trait Engine {
    /// Which runtime it is.
    fn kind(&self) -> RuntimeKind;
    /// Which start of the process this is: an exit report from an older one
    /// is ignored.
    fn generation(&self) -> u64;
    /// Sends an operation (a prompt, an interrupt, an answer…) to it.
    fn send(&self, op: &Op) -> io::Result<()>;
    /// What it supports, when that differs from its kind's defaults.
    fn caps(&self) -> Capabilities {
        self.kind().caps()
    }
}

impl Engine for ClaudeSession {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Claude
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    fn send(&self, op: &Op) -> io::Result<()> {
        match op {
            Op::Interrupt { cancel_queued } => self.interrupt(*cancel_queued),
            Op::SetMode { mode } => self.set_permission_mode(mode),
            other => match claude_wire::message(other) {
                Some(message) => ClaudeSession::send(self, &message),
                None => Ok(()),
            },
        }
    }
}

impl Engine for CodexEngine {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Codex
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    fn send(&self, op: &Op) -> io::Result<()> {
        CodexEngine::send(self, op)
    }
    fn caps(&self) -> Capabilities {
        // As an app server Codex takes images and goes back in its own memory.
        let caps = self.kind().caps();
        if self.app_server() {
            Capabilities { images: true, rewind: true, ..caps }
        } else {
            caps
        }
    }
}

/// `Engine` for an engine type with a `generation` field and its own `send`.
macro_rules! engine {
    ($ty:ty, $kind:expr) => {
        impl Engine for $ty {
            fn kind(&self) -> RuntimeKind {
                $kind
            }
            fn generation(&self) -> u64 {
                self.generation
            }
            fn send(&self, op: &Op) -> io::Result<()> {
                <$ty>::send(self, op)
            }
        }
    };
}

engine!(GrokEngine, RuntimeKind::Grok);
engine!(AntigravityEngine, RuntimeKind::Antigravity);
engine!(AcpGenericEngine, RuntimeKind::Acp);
engine!(PiEngine, RuntimeKind::Api);
engine!(OpenAiCompatEngine, RuntimeKind::Api);
engine!(CustomEngine, RuntimeKind::Custom);

impl RuntimeEngine {
    /// The running engine behind the variant.
    pub fn as_engine(&self) -> &dyn Engine {
        match self {
            RuntimeEngine::Claude(e) => e,
            RuntimeEngine::Grok(e) => e,
            RuntimeEngine::Antigravity(e) => e,
            RuntimeEngine::Codex(e) => e,
            RuntimeEngine::Acp(e) => e,
            RuntimeEngine::Pi(e) => e,
            RuntimeEngine::Api(e) => e.as_ref(),
            RuntimeEngine::Custom(e) => e,
        }
    }

    pub fn kind(&self) -> RuntimeKind {
        self.as_engine().kind()
    }

    pub fn generation(&self) -> u64 {
        self.as_engine().generation()
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        self.as_engine().send(op)
    }

    pub fn caps(&self) -> Capabilities {
        self.as_engine().caps()
    }
}
