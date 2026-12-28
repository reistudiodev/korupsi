//! Which engine a tab runs on.

use crate::agent::caps::Capabilities;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EngineKind {
    #[default]
    Claude,
    /// Google Antigravity's `agy`, signed in with a Google account.
    Antigravity,
    /// Makelar Code's own agent: Grok Build on the user's connection.
    Makelar,
    /// OpenAI's Codex CLI (`codex exec --json`).
    Codex,
    /// A model on the user's API connection (Makelar's connections: any
    /// OpenAI- or Anthropic-compatible endpoint, Ollama, LM Studio…),
    /// called directly with file and shell tools in the workspace.
    Api,
    /// An Agent Client Protocol CLI: `agent_runtime::acp::preset_at(i)`
    /// (OpenCode, Gemini CLI, Cursor, Copilot, Kimi, Qwen…, then agents
    /// installed from the ACP Registry).
    Acp(u8),
    /// Pi RPC agent (`agent_runtime::pi`, `pi` / `makelar` RPC binary).
    Pi,
    /// Bring-your-own CLI script/binary (`agent_runtime::custom`, via
    /// `KORUPSI_CUSTOM_CLI` or `~/.korupsi/custom-cli.json`).
    Custom,
}

impl EngineKind {
    /// The engines always offered, in the picker's order; installed ACP CLIs,
    /// Pi, and configured Custom CLI join them when ready (`State::offered_engines`).
    pub const CORE: [EngineKind; 5] = [EngineKind::Claude, EngineKind::Antigravity, EngineKind::Makelar, EngineKind::Codex, EngineKind::Api];

    /// Every engine there is: the core ones, Pi, Custom CLI, and each ACP preset.
    pub fn all() -> Vec<EngineKind> {
        let acp = (0..agent_runtime::acp::preset_count().min(u8::MAX as usize + 1)).filter(|i| !agent_runtime::acp::preset_removed(*i)).map(|i| EngineKind::Acp(i as u8));
        EngineKind::CORE
            .into_iter()
            .chain([EngineKind::Pi, EngineKind::Custom])
            .chain(acp)
            .collect()
    }

    /// The ACP preset behind an `Acp` engine.
    pub fn acp_preset(self) -> Option<&'static agent_runtime::acp::AcpPreset> {
        match self {
            EngineKind::Acp(i) => agent_runtime::acp::preset_at(i as usize),
            _ => None,
        }
    }

    /// The value saved for the default engine, and in `makelarCode.engine`.
    pub fn id(self) -> String {
        match self {
            EngineKind::Claude => "claude".into(),
            EngineKind::Antigravity => "antigravity".into(),
            EngineKind::Makelar => "makelar".into(),
            EngineKind::Codex => "codex".into(),
            EngineKind::Api => "api".into(),
            EngineKind::Pi => "pi".into(),
            EngineKind::Custom => "custom".into(),
            EngineKind::Acp(_) => format!("acp:{}", self.acp_preset().map_or("?", |p| p.id)),
        }
    }

    pub fn from_id(id: &str) -> Option<EngineKind> {
        let id = id.trim().to_lowercase();
        if let Some(preset) = id.strip_prefix("acp:") {
            let i = (0..agent_runtime::acp::preset_count()).find(|i| agent_runtime::acp::preset_at(*i).is_some_and(|p| p.id == preset) && !agent_runtime::acp::preset_removed(*i))?;
            return u8::try_from(i).ok().map(EngineKind::Acp);
        }
        match id.as_str() {
            // Makelar runs on Grok Build: its older name.
            "grok" => Some(EngineKind::Makelar),
            "pi" => Some(EngineKind::Pi),
            "custom" => Some(EngineKind::Custom),
            id => EngineKind::CORE.into_iter().find(|k| k.id() == id),
        }
    }

    /// Its name, as the panel shows it.
    pub fn label(self) -> &'static str {
        match self {
            EngineKind::Claude => "Claude Code",
            EngineKind::Antigravity => "Antigravity",
            EngineKind::Makelar => "Makelar",
            EngineKind::Codex => "Codex",
            EngineKind::Api => "API Model",
            EngineKind::Pi => "Pi Agent",
            EngineKind::Custom => "Custom CLI",
            EngineKind::Acp(_) => self.acp_preset().map_or("ACP Agent", |p| p.label),
        }
    }

    /// Who does the work, in a sentence: "Allow Claude to…", "Antigravity
    /// stopped…". Notices and prompts use it so a chat on another engine
    /// doesn't talk about Claude.
    pub fn agent_name(self) -> &'static str {
        match self {
            EngineKind::Claude => "Claude",
            EngineKind::Antigravity => "Antigravity",
            EngineKind::Makelar => "Makelar",
            EngineKind::Codex => "Codex",
            EngineKind::Api => "The model",
            EngineKind::Pi => "Pi",
            EngineKind::Custom => "Custom CLI",
            EngineKind::Acp(_) => self.label(),
        }
    }

    /// One line on what it is, for the picker.
    pub fn summary(self) -> &'static str {
        match self {
            EngineKind::Claude => "Anthropic's agent, with your Claude account.",
            EngineKind::Antigravity => "Google's agent, with your Google account.",
            EngineKind::Makelar => "Grok Build on your own API connection (DeepSeek, OpenAI, BytePlus…).",
            EngineKind::Codex => "OpenAI's Codex CLI, with your ChatGPT account or API key.",
            EngineKind::Api => "A model on your API connection (OpenAI, Anthropic, OpenRouter, Ollama, LM Studio…), with file and shell tools.",
            EngineKind::Pi => "Pi RPC coding agent on your configured API connection.",
            EngineKind::Custom => "Your own CLI binary or wrapper script (`KORUPSI_CUSTOM_CLI` or custom-cli.json).",
            EngineKind::Acp(_) => "An Agent Client Protocol CLI you have installed.",
        }
    }

    /// SF Symbol for the picker and the header.
    pub fn icon(self) -> &'static str {
        match self {
            EngineKind::Claude => "sparkles",
            EngineKind::Antigravity => "atom",
            EngineKind::Makelar => "bolt.horizontal",
            EngineKind::Codex => "terminal",
            EngineKind::Api => "cloud",
            EngineKind::Pi => "shippingbox",
            EngineKind::Custom => "wrench.and.screwdriver",
            EngineKind::Acp(_) => "cpu",
        }
    }

    /// The shared runtime's kind for the engines `agent_runtime` runs.
    pub fn runtime(self) -> Option<agent_runtime::RuntimeKind> {
        match self {
            EngineKind::Codex => Some(agent_runtime::RuntimeKind::Codex),
            EngineKind::Api | EngineKind::Pi => Some(agent_runtime::RuntimeKind::Api),
            EngineKind::Custom => Some(agent_runtime::RuntimeKind::Custom),
            EngineKind::Acp(_) => Some(agent_runtime::RuntimeKind::Acp),
            _ => None,
        }
    }

    pub fn caps(self) -> Capabilities {
        match self {
            EngineKind::Claude => Capabilities::claude(),
            // Approvals, ask_user, images, resume, on the user's connection.
            // Fork: a new conversation told what was said (`State::fork`).
            EngineKind::Makelar => Capabilities { resume: true, images: true, connections: true, fork: true, customize: true, slash_commands: true, ..Capabilities::none() },
            EngineKind::Antigravity => Capabilities { resume: true, modes: true, queue: true, slash_commands: true, rewind: true, fork: true, images: true, customize: true, ..Capabilities::none() },
            // Codex and ACP have their own runtime model picker.
            EngineKind::Codex | EngineKind::Acp(_) => {
                let caps = self.runtime().map(agent_runtime::RuntimeKind::caps).unwrap_or_else(Capabilities::none);
                Capabilities { models: true, fork: true, customize: true, slash_commands: true, ..caps }
            }
            EngineKind::Api | EngineKind::Pi => {
                let caps = self.runtime().map(agent_runtime::RuntimeKind::caps).unwrap_or_else(Capabilities::none);
                Capabilities { models: false, fork: true, customize: true, slash_commands: true, ..caps }
            }
            EngineKind::Custom => Capabilities { resume: false, fork: true, customize: true, slash_commands: true, ..Capabilities::none() },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        for kind in EngineKind::all() {
            assert_eq!(EngineKind::from_id(&kind.id()), Some(kind));
        }
        assert_eq!(EngineKind::from_id("acp:gemini").map(EngineKind::label), Some("Gemini CLI"));
        assert_eq!(EngineKind::from_id("acp:nope"), None);
        assert_eq!(EngineKind::from_id(" Grok "), Some(EngineKind::Makelar), "the older name");
        assert_eq!(EngineKind::from_id("pi"), Some(EngineKind::Pi));
        assert_eq!(EngineKind::from_id("custom"), Some(EngineKind::Custom));
        assert_eq!(EngineKind::from_id("unknown-engine"), None);
    }

    #[test]
    fn other_engines_offer_no_claude_account_features() {
        for kind in [EngineKind::Antigravity, EngineKind::Makelar, EngineKind::Codex, EngineKind::Api, EngineKind::Pi, EngineKind::Acp(0)] {
            let caps = kind.caps();
            assert!(caps.resume);
            assert!(caps.customize, "unified cross-engine customize");
            assert!(!caps.permission_rules && !caps.usage_limits && !caps.remote && !caps.login);
            if !matches!(kind, EngineKind::Api | EngineKind::Pi) {
                assert!(!caps.mcp_runtime);
            }
        }
        assert!(EngineKind::Api.caps().mcp_runtime && EngineKind::Api.caps().queue && EngineKind::Api.caps().tasks);
        assert!(EngineKind::Codex.caps().models && EngineKind::Acp(0).caps().models);
        assert!(EngineKind::Makelar.caps().connections && !EngineKind::Antigravity.caps().connections);
        assert!(EngineKind::Antigravity.caps().images, "agy accepts @path image attachments");
    }

    #[test]
    fn every_engine_has_an_icon_and_a_line() {
        for kind in EngineKind::all() {
            assert!(!kind.icon().is_empty() && kind.summary().ends_with('.'));
        }
    }
}
