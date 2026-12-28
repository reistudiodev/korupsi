//! A managed policy: an administrator's JSON file that sets
//! defaults, locks settings, and limits which engines and permission modes
//! a machine offers. Read once at start from the first place that has one
//! (`KORUPSI_POLICY` overrides, for checking a policy before deploying it):
//!
//! | OS      | File (writable by administrators only)                |
//! |---------|--------------------------------------------------------|
//! | macOS   | `/Library/Application Support/Korupsi/policy.json`     |
//! | Linux   | `/etc/korupsi/policy.json`                             |
//! | Windows | `C:\Program Files\Korupsi\policy.json`                 |
//!
//! ```json
//! { "schemaVersion": 1, "organization": "Example Corp", "supportUrl": "https://it.example.com",
//!   "settings": { "makelarCode.keepAwake": { "value": false, "locked": true } },
//!   "limits": { "engines": ["claude", "codex"], "maxPermissionMode": "acceptEdits" } }
//! ```
//!
//! `settings` keys are the settings files' own (`makelarCode.…`,
//! `claudeCode.…`); unlocked values are defaults the user may change. A
//! policy that can't be read isn't applied, and Diagnostics says why.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Map, Value};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Policy {
    pub organization: String,
    pub support_url: Option<String>,
    pub path: PathBuf,
    /// Applied before the settings files (the user can change them).
    pub defaults: Map<String, Value>,
    /// Applied after them, and refused when written.
    pub locked: Map<String, Value>,
    /// Engine ids offered (`claude`, `codex`, `acp:gemini`…); None: all.
    pub engines: Option<Vec<String>>,
    /// The most permissive permission mode offered.
    pub max_mode: Option<String>,
}

/// From the most careful to the least: a mode is offered up to the limit.
const MODE_ORDER: &[&str] = &["plan", "manual", "default", "acceptEdits", "auto", "bypassPermissions"];

pub fn locations() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("KORUPSI_POLICY") {
        return vec![PathBuf::from(p)];
    }
    if cfg!(target_os = "macos") {
        vec![PathBuf::from("/Library/Application Support/Korupsi/policy.json")]
    } else if cfg!(windows) {
        vec![PathBuf::from(r"C:\Program Files\Korupsi\policy.json")]
    } else {
        vec![PathBuf::from("/etc/korupsi/policy.json")]
    }
}

pub fn parse(text: &str, path: PathBuf) -> Result<Policy, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    let obj = v.as_object().ok_or("not a JSON object")?;
    for key in obj.keys() {
        if !["schemaVersion", "organization", "supportUrl", "settings", "limits"].contains(&key.as_str()) {
            return Err(format!("unknown key `{key}` (from a newer Korupsi?)"));
        }
    }
    if v["schemaVersion"].as_u64() != Some(1) {
        return Err("`schemaVersion` must be 1".into());
    }
    let organization = v["organization"].as_str().map(str::trim).filter(|o| !o.is_empty()).ok_or("`organization` is required")?.to_owned();
    let mut policy = Policy { organization, support_url: v["supportUrl"].as_str().map(String::from), path, ..Policy::default() };
    for (key, entry) in v["settings"].as_object().into_iter().flatten() {
        let value = entry.get("value").cloned().ok_or_else(|| format!("setting `{key}` has no `value`"))?;
        if entry["locked"].as_bool().unwrap_or(false) {
            policy.locked.insert(key.clone(), value);
        } else {
            policy.defaults.insert(key.clone(), value);
        }
    }
    let limits = &v["limits"];
    if let Some(list) = limits["engines"].as_array() {
        policy.engines = Some(list.iter().filter_map(Value::as_str).map(String::from).collect());
    }
    if let Some(mode) = limits["maxPermissionMode"].as_str() {
        if !MODE_ORDER.contains(&mode) {
            return Err(format!("unknown `maxPermissionMode` `{mode}`"));
        }
        policy.max_mode = Some(mode.to_owned());
    }
    Ok(policy)
}

/// The machine's policy, read once: `Ok(None)` when there's none.
pub fn current() -> &'static Result<Option<Policy>, String> {
    static POLICY: OnceLock<Result<Option<Policy>, String>> = OnceLock::new();
    POLICY.get_or_init(|| {
        for path in locations() {
            match std::fs::read_to_string(&path) {
                Ok(text) => return parse(&text, path.clone()).map(Some).map_err(|e| format!("{}: {e}", path.display())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Ok(None)
    })
}

/// The policy in force (one that couldn't be read isn't).
pub fn active() -> Option<&'static Policy> {
    current().as_ref().ok().and_then(Option::as_ref)
}

impl Policy {
    pub fn is_locked(&self, key: &str) -> bool {
        self.locked.contains_key(key)
    }

    pub fn allows_engine(&self, id: &str) -> bool {
        self.engines.as_ref().is_none_or(|list| list.iter().any(|e| e == id))
    }

    pub fn allows_mode(&self, mode: &str) -> bool {
        let rank = |m: &str| MODE_ORDER.iter().position(|x| *x == m);
        match (self.max_mode.as_deref().and_then(rank), rank(mode)) {
            (Some(max), Some(m)) => m <= max,
            _ => true,
        }
    }

    /// Why a setting can't be changed here.
    pub fn locked_message(&self) -> String {
        match &self.support_url {
            Some(url) => format!("{} manages this setting ({url}).", self.organization),
            None => format!("{} manages this setting.", self.organization),
        }
    }
}

/// The policy's defaults and locks, as settings-file values to apply
/// before and after the user's files.
pub fn values() -> (Option<Value>, Option<Value>) {
    match active() {
        Some(p) => (Some(Value::Object(p.defaults.clone())), Some(Value::Object(p.locked.clone()))),
        None => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_policy_sets_defaults_locks_and_limits() {
        let p = parse(
            r#"{ "schemaVersion": 1, "organization": "Example Corp", "supportUrl": "https://it.example.com",
                 "settings": { "makelarCode.keepAwake": { "value": false, "locked": true }, "makelarCode.engine": { "value": "codex" } },
                 "limits": { "engines": ["claude", "codex"], "maxPermissionMode": "acceptEdits" } }"#,
            PathBuf::from("/p.json"),
        )
        .unwrap();
        assert!(p.is_locked("makelarCode.keepAwake") && !p.is_locked("makelarCode.engine"));
        assert_eq!(p.defaults["makelarCode.engine"], "codex");
        assert!(p.allows_engine("codex") && !p.allows_engine("acp:gemini"));
        assert!(p.allows_mode("plan") && p.allows_mode("acceptEdits") && !p.allows_mode("auto") && !p.allows_mode("bypassPermissions"));
        assert_eq!(p.locked_message(), "Example Corp manages this setting (https://it.example.com).");
    }

    #[test]
    fn a_bad_policy_says_why() {
        assert!(parse(r#"{ "schemaVersion": 1 }"#, PathBuf::new()).unwrap_err().contains("organization"));
        assert!(parse(r#"{ "schemaVersion": 2, "organization": "X" }"#, PathBuf::new()).unwrap_err().contains("schemaVersion"));
        assert!(parse(r#"{ "schemaVersion": 1, "organization": "X", "future": 1 }"#, PathBuf::new()).unwrap_err().contains("future"));
        assert!(parse(r#"{ "schemaVersion": 1, "organization": "X", "limits": { "maxPermissionMode": "yolo" } }"#, PathBuf::new()).is_err());
    }
}
