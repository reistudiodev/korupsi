//! `app_settings`: a bot finds,
//! reads and, when the person asks, changes Korupsi Bot's own settings. Only the
//! safe ones are settable, each applied at once with Undo in the chat; keys,
//! the Bot API, safety rules and allowlists are never set by a bot: it says
//! where the person changes them (`places`).

use serde_json::{json, Value};

use crate::store::{GlobalConfig, Store};

#[derive(Clone, Copy)]
enum Kind {
    Bool,
    /// Inclusive range.
    Int(i64, i64),
    Choice(&'static [&'static str]),
}

struct Setting {
    key: &'static str,
    /// Its field in config.json.
    field: &'static str,
    label: &'static str,
    place: &'static str,
    kind: Kind,
}

const ENGINES: &[&str] = &["claude", "codex", "grok", "antigravity", "acp", "api", "custom"];

const SETTINGS: &[Setting] = &[
    Setting { key: "max_concurrent_bots", field: "maxConcurrentBots", label: "Max concurrent active bots", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Int(1, 12) },
    Setting { key: "max_delegation_depth", field: "maxDelegationDepth", label: "Max delegation depth", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Int(1, 8) },
    Setting { key: "skill_authoring", field: "skillAuthoring", label: "Bots may write their own skills", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Bool },
    Setting { key: "auto_learn_skills", field: "autoLearnSkills", label: "Learn skills automatically", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Bool },
    Setting { key: "suggest_replies", field: "suggestReplies", label: "Suggest my next message", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Bool },
    Setting { key: "department_skill_sharing", field: "departmentSkillSharing", label: "Share learned skills with the department", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Choice(&["off", "ask", "automatic"]) },
    Setting { key: "closed_thread_retention_days", field: "closedThreadRetentionDays", label: "Auto-delete closed threads after (days, 0 = never)", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Int(0, 365) },
    Setting { key: "webhooks_enabled", field: "webhooksEnabled", label: "Webhook receiver (127.0.0.1)", place: "Korupsi Bot Settings → Team & Delegation", kind: Kind::Bool },
    Setting { key: "interface_mode", field: "interfaceMode", label: "Interface mode (Simple hides threads and models)", place: "Inbox, Insights & Vault → Simple / Advanced", kind: Kind::Choice(&["simple", "advanced"]) },
    Setting { key: "default_engine", field: "defaultEngine", label: "Default AI engine for new bots", place: "Korupsi Bot Settings → Default engine", kind: Kind::Choice(ENGINES) },
    Setting { key: "all_paused", field: "allPaused", label: "Pause every bot", place: "Roster menu → Pause Every Bot", kind: Kind::Bool },
];

/// Settings a bot may only point to, never change.
const PLACES_ONLY: &[(&str, &str)] = &[
    ("API keys and model providers", "Korupsi Bot Settings → providers (keys live in the system Keychain)"),
    ("Bot API (127.0.0.1:8801)", "Inbox, Insights & Vault → Enable Local Bot API"),
    ("Safety floor rules", "Korupsi Bot Settings → Safety Floor"),
    ("Command allowlist", "Inbox, Insights & Vault → Command Allowlist"),
    ("Usage caps", "Inbox, Insights & Vault → Usage Caps"),
    ("Claude custom endpoints", "Korupsi Bot Settings → Claude Custom Endpoints"),
    ("CLI paths and updates", "Korupsi Bot Settings → Custom Executable Paths / CLI Engines"),
    ("About me", "Korupsi Bot Settings → About Me (bots add facts with the about_me tool)"),
    ("Backup & restore", "Inbox, Insights & Vault → Backup & Restore"),
];

fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key || s.field.eq_ignore_ascii_case(key))
}

fn current(cfg: &GlobalConfig, s: &Setting) -> Value {
    serde_json::to_value(cfg).ok().and_then(|v| v.get(s.field).cloned()).unwrap_or(Value::Null)
}

fn describe(cfg: &GlobalConfig, s: &Setting) -> Value {
    let allowed = match s.kind {
        Kind::Bool => json!("true or false"),
        Kind::Int(lo, hi) => json!(format!("{lo}–{hi}")),
        Kind::Choice(c) => json!(c),
    };
    json!({ "key": s.key, "label": s.label, "value": current(cfg, s), "allowed": allowed, "where": s.place })
}

/// `find`: every setting whose name or place matches `query` (all when empty).
pub fn find_settings(cfg: &GlobalConfig, query: &str) -> Value {
    let q = query.trim().to_lowercase();
    let hit = |text: &str| q.is_empty() || q.split_whitespace().all(|w| text.to_lowercase().contains(w));
    let settable: Vec<Value> = SETTINGS.iter().filter(|s| hit(&format!("{} {} {}", s.key, s.label, s.place))).map(|s| describe(cfg, s)).collect();
    let elsewhere: Vec<Value> = PLACES_ONLY
        .iter()
        .filter(|(name, place)| hit(&format!("{name} {place}")))
        .map(|(name, place)| json!({ "setting": name, "where": place, "note": "Only the person changes this." }))
        .collect();
    json!({ "settable": settable, "only_the_person": elsewhere })
}

/// Parses `raw` for setting `s`, or says what it takes.
fn parse(s: &Setting, raw: &Value) -> Result<Value, String> {
    let text = match raw {
        Value::String(t) => t.trim().to_lowercase(),
        other => other.to_string().to_lowercase(),
    };
    match s.kind {
        Kind::Bool => match text.as_str() {
            "true" | "on" | "yes" | "1" => Ok(json!(true)),
            "false" | "off" | "no" | "0" => Ok(json!(false)),
            _ => Err(format!("{} takes true or false.", s.key)),
        },
        Kind::Int(lo, hi) => text
            .parse::<i64>()
            .ok()
            .filter(|n| (lo..=hi).contains(n))
            .map(|n| json!(n))
            .ok_or_else(|| format!("{} takes a whole number from {lo} to {hi}.", s.key)),
        Kind::Choice(c) => c.iter().find(|o| **o == text).map(|o| json!(o)).ok_or_else(|| format!("{} takes one of: {}.", s.key, c.join(", "))),
    }
}

/// The config with `key` set to `value`: `(new config, label, before, after)`.
pub fn with_setting(cfg: &GlobalConfig, key: &str, value: &Value) -> Result<(GlobalConfig, &'static str, Value, Value), String> {
    let s = find(key).ok_or_else(|| match PLACES_ONLY.iter().find(|(n, _)| n.to_lowercase().contains(&key.to_lowercase().replace('_', " "))) {
        Some((n, place)) => format!("{n} is the person's to change, in {place}."),
        None => format!("No setting '{key}'. Use action=find to see the settable ones."),
    })?;
    let after = parse(s, value)?;
    let before = current(cfg, s);
    let mut v = serde_json::to_value(cfg).map_err(|e| e.to_string())?;
    v[s.field] = after.clone();
    let new_cfg: GlobalConfig = serde_json::from_value(v).map_err(|e| format!("Couldn't set {}: {e}", s.key))?;
    Ok((new_cfg, s.label, before, after))
}

/// Puts `field` back to `before`, when it still holds `after` (Undo).
pub fn undo(store: &Store, field: &str, before: &Value, after: &Value) -> Result<GlobalConfig, String> {
    let cfg = store.load_config();
    let mut v = serde_json::to_value(&cfg).map_err(|e| e.to_string())?;
    if v.get(field) != Some(after) {
        return Err("That setting changed again since then, so Undo changed nothing.".into());
    }
    v[field] = before.clone();
    let back: GlobalConfig = serde_json::from_value(v).map_err(|e| e.to_string())?;
    store.save_config(&back)?;
    Ok(back)
}

/// The config.json field of `key`.
pub fn field_of(key: &str) -> Option<&'static str> {
    find(key).map(|s| s.field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_settable_field_exists_in_the_config() {
        let cfg = GlobalConfig::default();
        let v = serde_json::to_value(&cfg).unwrap();
        for s in SETTINGS {
            assert!(v.get(s.field).is_some(), "{} isn't a config.json field", s.field);
        }
    }

    #[test]
    fn values_are_checked_and_applied() {
        let cfg = GlobalConfig::default();
        let (new, _, _, after) = with_setting(&cfg, "max_concurrent_bots", &json!("6")).unwrap();
        assert_eq!((new.max_concurrent_bots, after), (6, json!(6)));
        assert!(with_setting(&cfg, "max_concurrent_bots", &json!(50)).unwrap_err().contains("1 to 12"));
        let (new, ..) = with_setting(&cfg, "default_engine", &json!("Codex")).unwrap();
        assert_eq!(new.default_engine, agent_runtime::RuntimeKind::Codex);
        let (new, ..) = with_setting(&cfg, "interface_mode", &json!("advanced")).unwrap();
        assert!(new.interface_mode.is_advanced());
        let (new, ..) = with_setting(&cfg, "suggest_replies", &json!("on")).unwrap();
        assert!(new.suggest_replies);
        assert!(with_setting(&cfg, "bot_api", &json!(true)).unwrap_err().contains("person's to change"));
        assert!(find_settings(&cfg, "skills")["settable"].as_array().unwrap().len() >= 2);
    }

    #[test]
    fn undo_puts_it_back_only_if_unchanged() {
        let dir = std::env::temp_dir().join(format!("kbot-appset-{}-{}", std::process::id(), crate::store::now_secs()));
        let store = Store::new(dir.clone());
        let (new, _, before, after) = with_setting(&store.load_config(), "max_delegation_depth", &json!(5)).unwrap();
        store.save_config(&new).unwrap();
        let back = undo(&store, field_of("max_delegation_depth").unwrap(), &before, &after).unwrap();
        assert_eq!(back.max_delegation_depth, GlobalConfig::default().max_delegation_depth);
        assert!(undo(&store, "maxDelegationDepth", &before, &after).is_err(), "already undone");
        let _ = std::fs::remove_dir_all(dir);
    }
}
