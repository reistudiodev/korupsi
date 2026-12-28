//! Makelar: Grok Build, backed by `agent_runtime::grok`.

use std::io;
use std::path::{Path, PathBuf};

use agent_backends::settings::Settings;

pub use agent_runtime::grok::{canonical_tool, connection_label, Translator};

use crate::agent::event::Event;
use crate::agent::kind::EngineKind;
use crate::agent::op::Op;

/// Makelar Code's data folder (`plugin-data/makelar-code[-…]`).
pub fn data_dir(own: &Path) -> PathBuf {
    agent_runtime::grok::data_dir_for(own, crate::PLUGIN_ID)
}

/// A running Makelar (Grok Build) engine.
pub struct MakelarEngine {
    pub kind: EngineKind,
    pub generation: u64,
    inner: agent_runtime::grok::GrokEngine,
}

impl MakelarEngine {
    pub fn send(&self, op: &Op) -> io::Result<()> {
        self.inner.send(op)
    }
}

pub fn start(
    kind: EngineKind,
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<crate::engine::Engine, String> {
    if kind != EngineKind::Makelar {
        return Err(format!("{} isn't one of Makelar Code's backends.", kind.label()));
    }
    let inner = agent_runtime::grok::start(data_dir, workspace, resume, on_event, on_exit)?;
    Ok(crate::engine::Engine::Makelar(MakelarEngine { kind, generation: inner.generation, inner }))
}

#[allow(clippy::too_many_arguments)]
pub fn start_with(
    kind: EngineKind,
    settings: &Settings,
    api_key: Option<&str>,
    data_dir: &Path,
    workspace: Option<&str>,
    resume: Option<&str>,
    on_event: impl Fn(Event) + Send + 'static,
    on_exit: impl FnOnce(String, u64) + Send + 'static,
) -> Result<crate::engine::Engine, String> {
    if kind != EngineKind::Makelar {
        return Err(format!("{} isn't one of Makelar Code's backends.", kind.label()));
    }
    let inner = agent_runtime::grok::start_with(settings, api_key, data_dir, workspace, resume, on_event, on_exit)?;
    Ok(crate::engine::Engine::Makelar(MakelarEngine { kind, generation: inner.generation, inner }))
}
