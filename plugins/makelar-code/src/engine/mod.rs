//! The agent behind a tab. The panel speaks in `Op`s and hears `Event`s
//! back; each engine turns those into its own protocol, so the panel never
//! knows which one runs.

pub mod agy_install;
pub mod agy_key;
pub mod antigravity;
pub mod choice;
pub mod claude_wire;
pub mod config;
pub mod makelar;
pub mod model_cache;
pub mod runtime;
pub mod makelar_setup;
#[cfg(test)]
mod makelar_live;
pub mod status;

use std::io;

use crate::agent::caps::Capabilities;
use crate::agent::op::Op;

/// A running engine. Dropping it stops the process.
pub enum Engine {
    Claude(crate::claude::Session),
    /// Makelar: Grok Build.
    Makelar(makelar::MakelarEngine),
    Antigravity(antigravity::AntigravityEngine),
    /// Codex, an ACP CLI or an API model (`agent_runtime`).
    Runtime(runtime::RuntimeHandle),
}

impl Engine {
    /// Which start of the process this is: an exit report from an older
    /// one is ignored.
    pub fn generation(&self) -> u64 {
        match self {
            Engine::Claude(session) => session.generation,
            Engine::Makelar(engine) => engine.generation,
            Engine::Antigravity(engine) => engine.generation,
            Engine::Runtime(engine) => engine.generation,
        }
    }

    pub fn send(&self, op: &Op) -> io::Result<()> {
        match self {
            Engine::Claude(session) => match op {
                Op::Interrupt { cancel_queued } => session.interrupt(*cancel_queued),
                Op::SetMode { mode } => session.set_permission_mode(mode),
                other => match claude_wire::message(other) {
                    Some(message) => session.send(&message),
                    None => Ok(()),
                },
            },
            Engine::Makelar(engine) => engine.send(op),
            Engine::Antigravity(engine) => engine.send(op),
            Engine::Runtime(engine) => engine.inner.send(op),
        }
    }

    pub fn caps(&self) -> Capabilities {
        match self {
            Engine::Claude(_) => Capabilities::claude(),
            Engine::Makelar(engine) => engine.kind.caps(),
            Engine::Antigravity(_) => crate::agent::kind::EngineKind::Antigravity.caps(),
            Engine::Runtime(engine) => engine.kind.caps(),
        }
    }
}

#[cfg(test)]
mod tests {
    /// A guard in a `match` scrutinee lives through every arm: starting an
    /// engine, or answering one, locks the same state again and hangs the
    /// panel (a Makelar tab sent nothing, 5 Nov 2026).
    #[test]
    fn no_lock_is_held_across_an_engine_call() {
        for (file, source) in [
            ("main.rs", include_str!("../main.rs")),
            ("engine/makelar.rs", include_str!("makelar.rs")),
            ("engine/antigravity.rs", include_str!("antigravity.rs")),
        ] {
            let code = source.split("#[cfg(test)]").next().unwrap();
            for held in ["match lock(&self.conv.state)", "match lock(&self.state)", "match lock(&self.translator)"] {
                assert!(!code.contains(held), "{file}: `{held}` keeps the lock through the arms");
            }
        }
    }

    /// The panel only makes `Op`s; writing Claude Code's messages is the
    /// engine's job (F2-T04 / F2-T05).
    #[test]
    fn the_panel_never_writes_an_engines_messages() {
        let wire = [
            "events::user_message",
            "events::permission_response",
            "events::control_request",
            "events::with_uuid",
            "events::interrupt(",
            "events::set_permission_mode",
            "events::initialize(",
            "claude_wire::",
        ];
        for (file, source) in [("main.rs", include_str!("../main.rs")), ("state.rs", include_str!("../state.rs")), ("view.rs", include_str!("../view.rs"))] {
            let code = source.split("#[cfg(test)]").next().unwrap();
            for call in wire {
                assert!(!code.contains(call), "{file} writes {call} itself");
            }
        }
    }
}
