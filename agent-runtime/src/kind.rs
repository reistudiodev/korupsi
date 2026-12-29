//! Which runtime engine backs a bot or conversation.

use serde::{Deserialize, Serialize};

use crate::caps::Capabilities;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    #[default]
    Claude,
    Grok,
    Antigravity,
    Codex,
    /// Generic Agent Client Protocol CLI (15+ built-in presets + `customAcp`).
    Acp,
    /// Direct Cloud API / Local Ollama / LM Studio / Pi RPC provider.
    Api,
    Custom,
}

impl RuntimeKind {
    pub const ALL: [RuntimeKind; 7] = [
        RuntimeKind::Claude,
        RuntimeKind::Codex,
        RuntimeKind::Grok,
        RuntimeKind::Antigravity,
        RuntimeKind::Acp,
        RuntimeKind::Api,
        RuntimeKind::Custom,
    ];

    pub fn id(self) -> &'static str {
        match self {
            RuntimeKind::Claude => "claude",
            RuntimeKind::Grok => "grok",
            RuntimeKind::Antigravity => "antigravity",
            RuntimeKind::Codex => "codex",
            RuntimeKind::Acp => "acp",
            RuntimeKind::Api => "api",
            RuntimeKind::Custom => "custom",
        }
    }

    pub fn from_id(id: &str) -> Option<RuntimeKind> {
        let lower = id.trim().to_lowercase();
        match lower.as_str() {
            "claude" | "claude-code" | "claude_code" | "claudecode" => Some(RuntimeKind::Claude),
            "grok" | "makelar" => Some(RuntimeKind::Grok),
            "antigravity" | "agy" => Some(RuntimeKind::Antigravity),
            "codex" | "codex-cli" | "openai-codex" => Some(RuntimeKind::Codex),
            "acp" => Some(RuntimeKind::Acp),
            "api" | "pi" | "openai-compat" => Some(RuntimeKind::Api),
            "custom" => Some(RuntimeKind::Custom),
            other if crate::acp::find_preset(other).is_some() => Some(RuntimeKind::Acp),
            other if crate::openai_compat::find_api_provider(other).is_some() => Some(RuntimeKind::Api),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            RuntimeKind::Claude => "Claude Code",
            RuntimeKind::Grok => "Grok Build",
            RuntimeKind::Antigravity => "Antigravity",
            RuntimeKind::Codex => "Codex CLI",
            RuntimeKind::Acp => "ACP Agent CLI",
            RuntimeKind::Api => "API / Local Model",
            RuntimeKind::Custom => "Custom CLI",
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            RuntimeKind::Claude => "Anthropic's Claude Code CLI with your local login.",
            RuntimeKind::Codex => "OpenAI's Codex CLI with your local subscription or API key.",
            RuntimeKind::Grok => "Grok Build via ACP on your configured API connection.",
            RuntimeKind::Antigravity => "Google Antigravity's `agy` CLI with your Google account.",
            RuntimeKind::Acp => "15+ ACP coding CLIs (OpenCode, Gemini, Cursor, Copilot, Kimi, Qwen, Droid, Hermes, …) or customAcp.",
            RuntimeKind::Api => "Direct cloud APIs (OpenRouter, Anthropic, OpenAI, DeepSeek, Mistral, Groq) & local Ollama / LM Studio.",
            RuntimeKind::Custom => "Your own CLI binary or wrapper script.",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            RuntimeKind::Claude => "sparkles",
            RuntimeKind::Codex => "terminal",
            RuntimeKind::Grok => "bolt.horizontal",
            RuntimeKind::Antigravity => "atom",
            RuntimeKind::Acp => "cpu",
            RuntimeKind::Api => "cloud",
            RuntimeKind::Custom => "wrench.and.screwdriver",
        }
    }

    pub fn caps(self) -> Capabilities {
        match self {
            RuntimeKind::Claude => Capabilities::claude(),
            RuntimeKind::Grok => Capabilities { resume: true, images: true, connections: true, ..Capabilities::none() },
            RuntimeKind::Antigravity => Capabilities { resume: true, modes: true, queue: true, effort: true, models: true, ..Capabilities::none() },
            RuntimeKind::Codex => Capabilities { resume: true, models: true, ..Capabilities::none() },
            RuntimeKind::Acp => Capabilities { resume: true, images: true, models: true, ..Capabilities::none() },
            RuntimeKind::Api => Capabilities {
                resume: true,
                images: true,
                models: true,
                connections: true,
                queue: true,
                tasks: true,
                mcp_runtime: true,
                slash_commands: true,
                ..Capabilities::none()
            },
            RuntimeKind::Custom => Capabilities::none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_kind_ids_round_trip() {
        for kind in RuntimeKind::ALL {
            assert_eq!(RuntimeKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(RuntimeKind::from_id("makelar"), Some(RuntimeKind::Grok));
        assert_eq!(RuntimeKind::from_id("agy"), Some(RuntimeKind::Antigravity));
        assert_eq!(RuntimeKind::from_id("opencode"), Some(RuntimeKind::Acp));
        assert_eq!(RuntimeKind::from_id("ollama"), Some(RuntimeKind::Api));
    }
}
