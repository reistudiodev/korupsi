//! What the user picked in the panel, kept in the plugin's data folder
//! (`engines.json`): the engine new conversations start on, Claude Code's
//! model and effort, and Antigravity's model. No settings file to edit by
//! hand.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent::kind::EngineKind;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choice {
    /// None until picked: `makelarCode.engine`, else Claude Code.
    pub engine: Option<EngineKind>,
    pub antigravity_model: Option<String>,
    /// Antigravity's thinking effort ("low" … "xhigh").
    pub antigravity_effort: Option<String>,
    /// Claude Code's last picked model and effort ("default" or an id/level).
    pub claude_model: Option<String>,
    pub claude_effort: Option<String>,
    /// From what share of the context window (percent) to suggest a fresh
    /// start: None for the default, 0 for never.
    pub context_tip: Option<u8>,
    /// Antigravity's context window in tokens, which agy doesn't report.
    pub antigravity_window: Option<u64>,
    /// Settings ▸ General ▸ At a usage limit: an engine id, or "off"; None
    /// until picked (`makelarCode.failoverEngine` then).
    pub failover: Option<String>,
    /// Selected model for Codex CLI (`default` or model id).
    pub codex_model: Option<String>,
    /// Selected model per ACP preset id (e.g. `"gemini" -> "gemini-2.5-pro"`).
    pub acp_models: HashMap<String, String>,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("engines.json")
}

impl Choice {
    /// The failover engine picked, when one was: `Some(None)` = picked off.
    pub fn failover_engine(&self) -> Option<Option<EngineKind>> {
        self.failover.as_deref().map(EngineKind::from_id)
    }

    pub fn load(data_dir: &Path) -> Choice {
        let Some(v) = std::fs::read_to_string(file(data_dir)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return Choice::default();
        };
        Choice {
            engine: v["engine"].as_str().and_then(EngineKind::from_id),
            antigravity_model: v["antigravityModel"].as_str().filter(|m| !m.trim().is_empty()).map(str::to_string),
            antigravity_effort: v["antigravityEffort"].as_str().filter(|e| !e.trim().is_empty()).map(str::to_string),
            claude_model: v["claudeModel"].as_str().filter(|m| !m.trim().is_empty()).map(str::to_string),
            claude_effort: v["claudeEffort"].as_str().filter(|e| !e.trim().is_empty()).map(str::to_string),
            context_tip: v["contextTip"].as_u64().map(|p| p.min(100) as u8),
            antigravity_window: v["antigravityContextWindow"].as_u64().filter(|w| *w > 0),
            failover: v["failover"].as_str().filter(|f| !f.trim().is_empty()).map(str::to_string),
            codex_model: v["codexModel"].as_str().filter(|m| !m.trim().is_empty()).map(str::to_string),
            acp_models: v["acpModels"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.trim().to_string())))
                        .filter(|(_, v)| !v.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let v = json!({
            "engine": self.engine.map(EngineKind::id),
            "antigravityModel": self.antigravity_model,
            "antigravityEffort": self.antigravity_effort,
            "claudeModel": self.claude_model,
            "claudeEffort": self.claude_effort,
            "contextTip": self.context_tip,
            "antigravityContextWindow": self.antigravity_window,
            "failover": self.failover,
            "codexModel": self.codex_model,
            "acpModels": self.acp_models,
        });
        std::fs::write(file(data_dir), serde_json::to_string_pretty(&v).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("makelar-choice-{name}-{nanos}"))
    }

    #[test]
    fn a_pick_is_kept() {
        let d = dir("kept");
        assert_eq!(Choice::load(&d), Choice::default(), "nothing picked yet");
        let pick = Choice {
            engine: Some(EngineKind::Antigravity),
            antigravity_model: Some("gemini-4-argon".into()),
            antigravity_effort: Some("high".into()),
            claude_model: Some("claude-opus-5-5".into()),
            claude_effort: Some("high".into()),
            context_tip: Some(0),
            antigravity_window: Some(1_000_000),
            failover: Some("codex".into()),
            codex_model: Some("gpt-5.3-codex".into()),
            acp_models: HashMap::from([("gemini".into(), "gemini-2.5-pro".into())]),
        };
        pick.save(&d).unwrap();
        assert_eq!(Choice::load(&d), pick);
        assert_eq!(pick.failover_engine(), Some(Some(EngineKind::Codex)));
        assert_eq!(Choice { failover: Some("off".into()), ..Choice::default() }.failover_engine(), Some(None));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_broken_file_is_no_pick() {
        let d = dir("broken");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("engines.json"), "{nope").unwrap();
        assert_eq!(Choice::load(&d), Choice::default());
        std::fs::write(d.join("engines.json"), r#"{"engine":"unknown-engine"}"#).unwrap();
        assert_eq!(Choice::load(&d).engine, None, "an engine this build doesn't have");
        let _ = std::fs::remove_dir_all(d);
    }
}
