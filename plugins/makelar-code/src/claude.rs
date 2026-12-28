//! Claude Code runtime driver, backed by the shared `agent-runtime` crate.

use std::path::PathBuf;

pub use agent_runtime::claude::*;

/// Resolves Makelar Code's own plugin directory.
pub fn resolve_plugin_dir() -> PathBuf {
    agent_runtime::claude::resolve_plugin_dir_for(crate::PLUGIN_ID)
}
