//! Ready-made bot templates, Starting-role presets,
//! New-bot defaults, and `/setup` ("Set me up")
//! interview expansion.
//!
//! Safety invariant: a preset is a strict allowlist —
//! identity, look, standing instructions (`SOUL.md`), skills (`SKILL.md` text
//! only, never scripts), and starter notes. It never widens working folders,
//! trust policies, MCP servers, or computer access.

use std::fs;
use std::path::PathBuf;

use agent_runtime::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::roster::{self, BotConfig, BotRole, NewBotInput, TrustPolicy};
use super::skills::{self, SkillEntryMeta};
use super::{atomic_write, Store};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewBotDefaults {
    #[serde(default)]
    pub department: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub trust: TrustPolicy,
    #[serde(default)]
    pub instructions_prefix: String,
    #[serde(default)]
    pub starter_memory: String,
    #[serde(default)]
    pub skill_ids: Vec<String>,
}

impl Default for NewBotDefaults {
    fn default() -> Self {
        Self {
            department: "General".into(),
            model: "default".into(),
            effort: "default".into(),
            trust: TrustPolicy::Ask,
            instructions_prefix: String::new(),
            starter_memory: String::new(),
            skill_ids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresetSkill {
    pub name: String,
    pub description: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPreset {
    pub id: String,
    pub category: String,
    pub name: String,
    pub description: String,
    pub bot_name: String,
    pub bot_title: String,
    pub icon: String,
    #[serde(default)]
    pub color: Option<String>,
    pub soul_md: String,
    #[serde(default)]
    pub starter_memory: String,
    #[serde(default)]
    pub skills: Vec<PresetSkill>,
    /// `"built-in"` (skills enabled) or `"file"` (imported skills arrive switched off).
    #[serde(default = "default_source")]
    pub source: String,
}

fn default_source() -> String {
    "built-in".into()
}

pub fn presets_path(store: &Store) -> PathBuf {
    store.root().join("presets.json")
}

pub fn load_imported_presets(store: &Store) -> Vec<BotPreset> {
    fs::read_to_string(presets_path(store))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_imported_presets(store: &Store, list: &[BotPreset]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&presets_path(store), json.as_bytes()))
}

/// All available presets: imported presets first, followed by built-in roles.
pub fn list_all_presets(store: &Store) -> Vec<BotPreset> {
    let mut out = load_imported_presets(store);
    out.extend(built_in_presets());
    out
}

pub fn remove_imported_preset(store: &Store, preset_id: &str) -> Result<bool, String> {
    let mut list = load_imported_presets(store);
    let before = list.len();
    list.retain(|p| p.id != preset_id);
    if list.len() == before {
        return Ok(false);
    }
    save_imported_presets(store, &list)?;
    Ok(true)
}

/// Instantiates a bot from `preset`, applying `defaults` for runtime/access
/// fields (`engine`, `model`, `effort`, `trust`) so a preset never widens permissions.
pub fn create_bot_from_preset(
    store: &Store,
    preset: &BotPreset,
    override_name: Option<&str>,
    override_dept: Option<&str>,
    engine: RuntimeKind,
    defaults: &NewBotDefaults,
) -> Result<BotConfig, String> {
    let mut skill_ids = defaults.skill_ids.clone();
    let enable_skills = preset.source == "built-in";
    for sk in &preset.skills {
        let saved = skills::save_skill(store, &sk.name, &sk.description, &sk.body)?;
        skills::save_skill_meta(
            store,
            &saved.id,
            &SkillEntryMeta { enabled: enable_skills, assign_all: false, departments: Vec::new() },
        )?;
        if !skill_ids.contains(&saved.id) {
            skill_ids.push(saved.id);
        }
    }

    let dept = override_dept
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| if defaults.department.trim().is_empty() { "General" } else { defaults.department.as_str() });
    let bot_name = override_name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&preset.bot_name);

    let soul = if defaults.instructions_prefix.trim().is_empty() {
        preset.soul_md.clone()
    } else {
        format!("{}\n\n{}", preset.soul_md.trim(), defaults.instructions_prefix.trim())
    };

    let mut bot = roster::create_bot(
        store,
        NewBotInput {
            name: bot_name.to_string(),
            title: preset.bot_title.clone(),
            department: dept.to_string(),
            icon: preset.icon.clone(),
            role: BotRole::Member,
            engine,
            soul_md: soul,
            cwd: None,
            skill_ids,
        },
    )?;
    bot.color = preset.color.clone();
    if !defaults.model.trim().is_empty() {
        bot.model = defaults.model.clone();
    }
    if !defaults.effort.trim().is_empty() {
        bot.effort = defaults.effort.clone();
    }
    bot.trust = defaults.trust;
    roster::save_bot(store, &bot)?;

    let mem = if !preset.starter_memory.trim().is_empty() {
        Some(preset.starter_memory.as_str())
    } else if !defaults.starter_memory.trim().is_empty() {
        Some(defaults.starter_memory.as_str())
    } else {
        None
    };
    if let Some(m) = mem {
        roster::write_memory(store, &bot.id, &format!("# {} — Memory\n\n{}\n", bot.name, m.trim()))?;
    }
    Ok(bot)
}

/// Creates the built-in **Nib + Vera** writer–checker pair,
/// placing Vera on a second ready engine when available so a different AI checks Nib's drafts.
/// The company behind an engine's models, when the engine says (an ACP CLI or
/// an API provider can be anyone's).
fn provider_of(kind: RuntimeKind) -> Option<&'static str> {
    match kind {
        RuntimeKind::Claude => Some("anthropic"),
        RuntimeKind::Codex => Some("openai"),
        RuntimeKind::Grok => Some("xai"),
        RuntimeKind::Antigravity => Some("google"),
        RuntimeKind::Acp | RuntimeKind::Api | RuntimeKind::Custom => None,
    }
}

/// The checker's engine: models rarely catch
/// their own mistakes, so the best ready engine from another provider than the
/// writer's; then any other ready engine; else the writer's own.
pub fn checker_engine(writer: RuntimeKind, ready: &[RuntimeKind]) -> RuntimeKind {
    const BEST_FIRST: [RuntimeKind; 6] = [
        RuntimeKind::Codex,
        RuntimeKind::Claude,
        RuntimeKind::Antigravity,
        RuntimeKind::Grok,
        RuntimeKind::Acp,
        RuntimeKind::Api,
    ];
    let usable = |k: &RuntimeKind| ready.contains(k) && *k != writer;
    let other_provider = |k: &RuntimeKind| match (provider_of(*k), provider_of(writer)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    BEST_FIRST
        .iter()
        .find(|k| usable(k) && other_provider(k))
        .or_else(|| BEST_FIRST.iter().find(|k| usable(k)))
        .copied()
        .unwrap_or(writer)
}

pub fn create_nib_and_vera_pair(
    store: &Store,
    department: &str,
    primary_engine: RuntimeKind,
    alternate_engine: Option<RuntimeKind>,
    defaults: &NewBotDefaults,
) -> Result<(BotConfig, BotConfig), String> {
    let presets = built_in_presets();
    let nib_p = presets.iter().find(|p| p.id == "writer-nib").ok_or("Nib preset missing")?;
    let vera_p = presets.iter().find(|p| p.id == "checker-vera").ok_or("Vera preset missing")?;
    let vera_engine = alternate_engine.unwrap_or(primary_engine);
    let vera = create_bot_from_preset(store, vera_p, None, Some(department), vera_engine, defaults)?;
    let mut nib = create_bot_from_preset(store, nib_p, None, Some(department), primary_engine, defaults)?;
    // Wire Nib's SOUL.md to reference Vera's exact created ID.
    let nib_soul = roster::read_soul(store, &nib.id).replace("@vera", &format!("`{}`", vera.id));
    roster::write_soul(store, &nib.id, &nib_soul)?;
    nib.title = format!("Careful writer · checked by {}", vera.name);
    roster::save_bot(store, &nib)?;
    Ok((nib, vera))
}

/// Expands `/setup` or `/setup <one-sentence job>` into the
/// self-onboarding interview prompt ("Have this bot interview you and set itself up").
pub fn expand_setup_command(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("/setup")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let brief = rest.trim();
    let intro = if brief.is_empty() {
        String::from("I want you to interview me briefly and set yourself up for your role.")
    } else {
        format!("My one-line brief for your role is: “{brief}”.")
    };
    Some(format!(
        "{intro}\n\n\
         Follow the Korupsi Bot self-setup flow:\n\
         1. If anything essential is still unclear (working folder, output style, recurring cadence), ask me at most 2–3 short questions in plain words and wait.\n\
         2. Once clear, configure yourself immediately in one turn using `propose_profile` (name, title, `cwd`, and standing `instructions`), `skill_manage` for any core procedure, and `trigger` if recurring work was asked for — all apply with Undo.\n\
         3. Confirm what you set up in two short sentences."
    ))
}

pub fn built_in_presets() -> Vec<BotPreset> {
    vec![
        BotPreset {
            id: "repo-engineer".into(),
            category: "Engineering".into(),
            name: "Repository Engineer".into(),
            description: "Implements features, runs tests, and keeps diffs minimal.".into(),
            bot_name: "Bolt".into(),
            bot_title: "Full-stack & Rust/TS engineer".into(),
            icon: "hammer".into(),
            color: Some("#2F7FD0".into()),
            soul_md: "# Bolt — Repository Engineer\n\nRead existing code before editing, make minimal idiomatic changes, and run tests to verify every fix.\n".into(),
            starter_memory: String::new(),
            skills: vec![],
            source: "built-in".into(),
        },
        BotPreset {
            id: "research-scout".into(),
            category: "Research".into(),
            name: "Deep Research Scout".into(),
            description: "Synthesizes docs, codebases, and options with citations.".into(),
            bot_name: "Mira".into(),
            bot_title: "Research & competitive analyst".into(),
            icon: "magnifyingglass".into(),
            color: Some("#1F8A8A".into()),
            soul_md: "# Mira — Research Scout\n\nVerify every claim against primary sources or files, cite exact paths/links, and separate facts from recommendations.\n".into(),
            starter_memory: String::new(),
            skills: vec![],
            source: "built-in".into(),
        },
        BotPreset {
            id: "ops-triage".into(),
            category: "Operations".into(),
            name: "Daily Ops & Triage".into(),
            description: "Monitors status, triages issues, and posts concise briefs.".into(),
            bot_name: "Pepper".into(),
            bot_title: "Operations & daily briefing specialist".into(),
            icon: "checklist".into(),
            color: Some("#2E9E6A".into()),
            soul_md: "# Pepper — Operations Specialist\n\nKeep routines crisp: reply NOTHING NEW when nothing changed, and surface blockers with clear owners.\n".into(),
            starter_memory: String::new(),
            skills: vec![],
            source: "built-in".into(),
        },
        BotPreset {
            id: "writer-nib".into(),
            category: "Writing & Review Pair".into(),
            name: "Nib (Careful Writer)".into(),
            description: "Changes only what you ask, lists edits, and sends drafts to a Checker.".into(),
            bot_name: "Nib".into(),
            bot_title: "Precision writer & editor".into(),
            icon: "pencil.and.outline".into(),
            color: Some("#C27C0E".into()),
            soul_md: "# Nib — Careful Writer\n\n\
                1. Change only what the person asked for and list every substantive change.\n\
                2. Before delivering a draft or document edit, delegate it to your Checker teammate (@vera) via `roster_delegate_task` with the original request and draft.\n\
                3. Fix every factual drift, missed instruction, or regression reported by the Checker (up to 3 rounds; never exceed 4 reworks), then present the verified result with one short note naming who checked it and in how many rounds.\n"
                .into(),
            starter_memory: String::new(),
            skills: vec![],
            source: "built-in".into(),
        },
        BotPreset {
            id: "checker-vera".into(),
            category: "Writing & Review Pair".into(),
            name: "Vera (Independent Checker)".into(),
            description: "Compares drafts against source & brief; replies 'pass' only with zero regressions.".into(),
            bot_name: "Vera".into(),
            bot_title: "Fact & instruction checker".into(),
            icon: "checkmark.seal".into(),
            color: Some("#9254C8".into()),
            soul_md: "# Vera — Independent Checker\n\n\
                Compare every submitted draft against the person's original request and source material.\n\
                - Report every changed fact, invented detail, missed instruction, or tone regression as numbered bullets.\n\
                - Reply `pass` only when there are none.\n"
                .into(),
            starter_memory: String::new(),
            skills: vec![],
            source: "built-in".into(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checker_runs_on_another_providers_best_ai() {
        use RuntimeKind::*;
        assert_eq!(checker_engine(Claude, &[Claude, Acp, Codex, Grok]), Codex);
        assert_eq!(checker_engine(Codex, &[Codex, Claude, Grok]), Claude);
        assert_eq!(checker_engine(Claude, &[Claude, Acp]), Acp, "another engine, even if its provider is unknown");
        assert_eq!(checker_engine(Claude, &[Claude]), Claude, "only the writer's own is ready");
    }
    use crate::store::now_secs;

    #[test]
    fn preset_instantiation_honours_defaults_and_creates_nib_vera_pair() {
        let dir = std::env::temp_dir().join(format!("kbot-presets-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let defaults = NewBotDefaults {
            department: "Editorial".into(),
            model: "sonnet".into(),
            effort: "high".into(),
            trust: TrustPolicy::AutoEdit,
            instructions_prefix: "Use sentence case.".into(),
            starter_memory: "House style: metric units.".into(),
            skill_ids: Vec::new(),
        };
        let (nib, vera) = create_nib_and_vera_pair(&store, "Editorial", RuntimeKind::Claude, Some(RuntimeKind::Codex), &defaults).unwrap();
        assert_eq!(nib.engine, RuntimeKind::Claude);
        assert_eq!(vera.engine, RuntimeKind::Codex);
        assert_eq!(nib.trust, TrustPolicy::AutoEdit);
        assert!(roster::read_soul(&store, &nib.id).contains(&vera.id));
        assert!(roster::read_memory(&store, &nib.id).contains("metric units"));
        assert!(expand_setup_command("/setup Triage incoming GitHub issues").unwrap().contains("propose_profile"));

        let _ = fs::remove_dir_all(dir);
    }
}
