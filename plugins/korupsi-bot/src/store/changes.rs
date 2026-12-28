//! Unified bot & team self-edit records with one-click Undo (`bots/<id>/changes.json`),
//! applied at once, with Undo.

use std::fs;
use std::path::PathBuf;

use agent_runtime::RuntimeKind;
use serde::{Deserialize, Serialize};

use super::roster;
use super::skills::{self, SkillEntryMeta};
use super::transcript;
use super::{atomic_write, now_secs, Store};

const MAX_CHANGES_KEPT: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ChangeKind {
    #[serde(rename_all = "camelCase")]
    Profile {
        target_bot_id: String,
        before_name: String,
        before_title: String,
        before_cwd: Option<String>,
        before_soul: String,
        after_name: String,
        after_title: String,
        after_cwd: Option<String>,
        after_soul: String,
    },
    #[serde(rename_all = "camelCase")]
    Model {
        target_bot_id: String,
        before_engine: RuntimeKind,
        before_model: String,
        before_effort: String,
        after_engine: RuntimeKind,
        after_model: String,
        after_effort: String,
    },
    #[serde(rename_all = "camelCase")]
    Skill {
        target_bot_id: String,
        skill_id: String,
        skill_name: String,
        before_raw: Option<String>,
        before_meta: Option<SkillEntryMeta>,
        before_bot_had_skill: bool,
        after_raw: Option<String>,
        after_meta: Option<SkillEntryMeta>,
    },
    #[serde(rename_all = "camelCase")]
    BotCreated {
        created_bot_id: String,
        created_bot_name: String,
    },
    #[serde(rename_all = "camelCase")]
    TeamMemory {
        before: String,
        after: String,
    },
    /// A bot's own `MEMORY.md`, edited with `memory_update`.
    #[serde(rename_all = "camelCase")]
    Memory {
        target_bot_id: String,
        before: String,
        after: String,
    },
    /// One of Korupsi Bot's settings, set with `app_settings`.
    #[serde(rename_all = "camelCase")]
    AppSetting {
        field: String,
        label: String,
        before: serde_json::Value,
        after: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotChange {
    pub id: String,
    pub summary: String,
    pub payload: ChangeKind,
    #[serde(default)]
    pub undone: bool,
    pub at: u64,
}

fn changes_path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("changes.json")
}

pub fn load_changes(store: &Store, bot_id: &str) -> Vec<BotChange> {
    fs::read_to_string(changes_path(store, bot_id))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_changes(store: &Store, bot_id: &str, list: &mut Vec<BotChange>) -> Result<(), String> {
    let excess = list.len().saturating_sub(MAX_CHANGES_KEPT);
    if excess > 0 {
        list.drain(..excess);
    }
    let json = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&changes_path(store, bot_id), json.as_bytes()))
}

pub fn record_change(store: &Store, caller_bot_id: &str, summary: impl Into<String>, payload: ChangeKind) -> Result<String, String> {
    let mut list = load_changes(store, caller_bot_id);
    let id = crate::state::next_id("chg");
    list.push(BotChange {
        id: id.clone(),
        summary: summary.into(),
        payload,
        undone: false,
        at: now_secs(),
    });
    save_changes(store, caller_bot_id, &mut list)?;
    Ok(id)
}

/// Reverts `change_id` recorded under `caller_bot_id`. Returns `(toast_message, affected_bot_id_to_restart)`.
pub fn undo_change(store: &Store, caller_bot_id: &str, change_id: &str) -> Result<(String, Option<String>), String> {
    let mut list = load_changes(store, caller_bot_id);
    let idx = list
        .iter()
        .position(|c| c.id == change_id)
        .ok_or_else(|| "That Undo record is no longer available.".to_string())?;
    if list[idx].undone {
        return Err("Already undone.".into());
    }
    let payload = list[idx].payload.clone();
    let outcome = match payload {
        ChangeKind::Profile {
            target_bot_id,
            before_name,
            before_title,
            before_cwd,
            before_soul,
            after_name,
            after_title,
            after_cwd,
            after_soul,
        } => {
            let mut bot = roster::load_bot(store, &target_bot_id).ok_or("That bot no longer exists.")?;
            let current_soul = roster::read_soul(store, &target_bot_id);
            if bot.name != after_name || bot.title != after_title || bot.cwd != after_cwd || current_soul != after_soul {
                return Err(format!("{}'s profile changed again since then, so Undo changed nothing.", bot.name));
            }
            bot.name = before_name;
            bot.title = before_title;
            bot.cwd = before_cwd;
            roster::write_soul(store, &target_bot_id, &before_soul)?;
            roster::save_bot(store, &bot)?;
            (format!("Undone: restored {}'s profile.", bot.name), Some(target_bot_id))
        }
        ChangeKind::Model {
            target_bot_id,
            before_engine,
            before_model,
            before_effort,
            after_engine,
            after_model,
            after_effort,
        } => {
            let mut bot = roster::load_bot(store, &target_bot_id).ok_or("That bot no longer exists.")?;
            if bot.engine != after_engine || bot.model != after_model || bot.effort != after_effort {
                return Err(format!("{}'s model changed again since then, so Undo changed nothing.", bot.name));
            }
            bot.engine = before_engine;
            bot.model = before_model;
            bot.effort = before_effort;
            bot.session_id = None;
            roster::save_bot(store, &bot)?;
            (format!("Undone: restored {}'s AI model.", bot.name), Some(target_bot_id))
        }
        ChangeKind::Skill {
            target_bot_id,
            skill_id,
            skill_name,
            before_raw,
            before_meta,
            before_bot_had_skill,
            after_raw,
            after_meta,
        } => {
            let skill_file = store.skills_library_dir().join(&skill_id).join("SKILL.md");
            let current_raw = fs::read_to_string(&skill_file).ok();
            let current_meta = skills::load_skill_meta(store, &skill_id);
            if current_raw != after_raw || (after_meta.is_some() && Some(&current_meta) != after_meta.as_ref()) {
                return Err(format!("Skill “{skill_name}” changed again since then, so Undo changed nothing."));
            }
            match before_raw {
                Some(raw) => {
                    atomic_write(&skill_file, raw.as_bytes())?;
                    if let Some(meta) = before_meta {
                        skills::save_skill_meta(store, &skill_id, &meta)?;
                    }
                }
                None => {
                    skills::delete_skill(store, &skill_id)?;
                }
            }
            if let Some(mut bot) = roster::load_bot(store, &target_bot_id) {
                if before_bot_had_skill {
                    if !bot.skill_ids.iter().any(|s| s == &skill_id) {
                        bot.skill_ids.push(skill_id.clone());
                    }
                } else {
                    bot.skill_ids.retain(|s| s != &skill_id);
                }
                roster::save_bot(store, &bot)?;
            }
            (format!("Undone: reverted skill “{skill_name}”."), Some(target_bot_id))
        }
        ChangeKind::BotCreated { created_bot_id, created_bot_name } => {
            let Some(bot) = roster::load_bot(store, &created_bot_id) else {
                return Err(format!("@{created_bot_name} was already deleted."));
            };
            let used = !bot.last_preview.trim().is_empty()
                || bot.threads.len() > 1
                || !transcript::load_transcript(store, &created_bot_id).is_empty();
            if used {
                return Err(format!("@{created_bot_name} has already been used, so Undo changed nothing."));
            }
            roster::delete_bot(store, &created_bot_id)?;
            (format!("Undone: removed @{created_bot_name}."), None)
        }
        ChangeKind::TeamMemory { before, after } => {
            let current = crate::harness::memory_upkeep::read_team_memory(store);
            if current.trim() != after.trim() {
                return Err("team-memory.md changed again since then, so Undo changed nothing.".into());
            }
            let _ = crate::harness::memory_upkeep::write_team_memory(store, &before)?;
            ("Undone: restored shared team-memory.md.".into(), None)
        }
        ChangeKind::Memory { target_bot_id, before, after } => {
            if roster::read_memory(store, &target_bot_id) != after {
                return Err("MEMORY.md changed again since then, so Undo changed nothing.".into());
            }
            roster::write_memory(store, &target_bot_id, &before)?;
            ("Undone: restored MEMORY.md.".into(), None)
        }
        ChangeKind::AppSetting { field, label, before, after } => {
            crate::harness::app_settings::undo(store, &field, &before, &after)?;
            (format!("Undone: {label} is {before} again."), None)
        }
    };
    list[idx].undone = true;
    save_changes(store, caller_bot_id, &mut list)?;
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::roster::{BotRole, NewBotInput};

    #[test]
    fn profile_and_created_bot_undo_enforce_conflict_guards() {
        let dir = std::env::temp_dir().join(format!("kbot-changes-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let mut bot = roster::load_bot(&store, "chief-of-staff").unwrap();
        let before_soul = roster::read_soul(&store, &bot.id);
        let after_soul = format!("{before_soul}\nAlways reply in Indonesian.\n");
        let before_title = bot.title.clone();
        bot.title = "Lead Coordinator".into();
        roster::write_soul(&store, &bot.id, &after_soul).unwrap();
        roster::save_bot(&store, &bot).unwrap();

        let cid = record_change(
            &store,
            &bot.id,
            "Updated profile",
            ChangeKind::Profile {
                target_bot_id: bot.id.clone(),
                before_name: bot.name.clone(),
                before_title: before_title.clone(),
                before_cwd: bot.cwd.clone(),
                before_soul: before_soul.clone(),
                after_name: bot.name.clone(),
                after_title: bot.title.clone(),
                after_cwd: bot.cwd.clone(),
                after_soul,
            },
        )
        .unwrap();

        let (msg, restarted) = undo_change(&store, &bot.id, &cid).unwrap();
        assert!(msg.contains("Undone"));
        assert_eq!(restarted.as_deref(), Some("chief-of-staff"));
        assert_eq!(roster::load_bot(&store, &bot.id).unwrap().title, before_title);

        // Created bot Undo refuses once the bot has messages.
        let created = roster::create_bot(
            &store,
            NewBotInput {
                name: "Scout".into(),
                title: "Research".into(),
                department: "General".into(),
                icon: String::new(),
                role: BotRole::Member,
                engine: RuntimeKind::Claude,
                soul_md: "# Scout".into(),
                cwd: None,
                skill_ids: Vec::new(),
            },
        )
        .unwrap();
        let bc_id = record_change(
            &store,
            &bot.id,
            "Created @Scout",
            ChangeKind::BotCreated { created_bot_id: created.id.clone(), created_bot_name: created.name.clone() },
        )
        .unwrap();
        transcript::append_entry(&store, &created.id, &transcript::TranscriptEntry::user("u1", "You", "Hi")).unwrap();
        let err = undo_change(&store, &bot.id, &bc_id).unwrap_err();
        assert!(err.contains("already been used"), "got: {err}");

        let _ = fs::remove_dir_all(dir);
    }
}
