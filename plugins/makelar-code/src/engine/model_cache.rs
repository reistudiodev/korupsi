//! The models Claude Code and Antigravity last offered (`models.json` in
//! the data folder): shown when the panel opens, before they're asked
//! again, and replaced by each fresh answer.

use std::path::{Path, PathBuf};

use antigravity::agy::ModelChoice;
use serde_json::{json, Value};

use crate::events::ModelOption;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelCache {
    pub claude: Vec<ModelOption>,
    pub antigravity: Vec<ModelChoice>,
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("models.json")
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

impl ModelCache {
    pub fn load(data_dir: &Path) -> ModelCache {
        let Some(v) = std::fs::read_to_string(file(data_dir)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return ModelCache::default();
        };
        let s = |m: &Value, k: &str| m[k].as_str().unwrap_or_default().to_string();
        ModelCache {
            claude: v["claude"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["value"].is_string())
                .map(|m| ModelOption { value: s(m, "value"), label: s(m, "label"), resolved: s(m, "resolved") })
                .collect(),
            antigravity: v["antigravity"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["id"].is_string())
                .map(|m| ModelChoice { id: s(m, "id"), label: s(m, "label"), efforts: strings(&m["efforts"]) })
                .collect(),
        }
    }

    fn save(&self, data_dir: &Path) {
        let v = json!({
            "claude": self.claude.iter().map(|m| json!({ "value": m.value, "label": m.label, "resolved": m.resolved })).collect::<Vec<_>>(),
            "antigravity": self.antigravity.iter().map(|m| json!({ "id": m.id, "label": m.label, "efforts": m.efforts })).collect::<Vec<_>>(),
        });
        let _ = std::fs::create_dir_all(data_dir);
        if let Err(e) = std::fs::write(file(data_dir), serde_json::to_string_pretty(&v).unwrap_or_default()) {
            eprintln!("makelar-code: can't save the models: {e}");
        }
    }

    /// Keeps Claude Code's fresh list (an empty answer keeps the last).
    pub fn store_claude(data_dir: &Path, models: &[ModelOption]) {
        let mut cache = ModelCache::load(data_dir);
        if models.is_empty() || cache.claude == models {
            return;
        }
        cache.claude = models.to_vec();
        cache.save(data_dir);
    }

    /// Keeps Antigravity's fresh list (an empty answer keeps the last).
    pub fn store_antigravity(data_dir: &Path, models: &[ModelChoice]) {
        let mut cache = ModelCache::load(data_dir);
        if models.is_empty() || cache.antigravity == models {
            return;
        }
        cache.antigravity = models.to_vec();
        cache.save(data_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_keeps_the_last_on_an_empty_answer() {
        let dir = std::env::temp_dir().join(format!("makelar-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(ModelCache::load(&dir), ModelCache::default());
        let claude = vec![ModelOption { value: "opus".into(), label: "Opus 5.5".into(), resolved: "claude-opus-5-5".into() }];
        let agy = vec![ModelChoice { id: "gemini-4-neon".into(), label: "Gemini 4 Neon".into(), efforts: vec!["low".into(), "high".into()] }];
        ModelCache::store_claude(&dir, &claude);
        ModelCache::store_antigravity(&dir, &agy);
        ModelCache::store_antigravity(&dir, &[]);
        assert_eq!(ModelCache::load(&dir), ModelCache { claude, antigravity: agy });
        let _ = std::fs::remove_dir_all(&dir);
    }
}
