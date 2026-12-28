//! A bot's profile history: every
//! version of its name, title, AI and standing instructions, append-only in
//! `bots/<id>/profile-versions.jsonl`, with vault secrets masked; any one can
//! be restored. Recorded wherever a profile changes (the Profile form, the
//! SOUL editor, `propose_profile` / `propose_model`, Undo), once before the
//! change, so the version it replaced is kept, and once after.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::roster::{self, BotConfig};
use super::{atomic_write, now_secs, Store};

/// Versions kept per bot: the oldest go first.
pub const MAX_VERSIONS: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileVersion {
    pub at: u64,
    /// Who made it: "You", a bot's name, "Undo", "Restore".
    pub by: String,
    pub name: String,
    pub title: String,
    pub engine: String,
    pub model: String,
    pub effort: String,
    pub soul: String,
}

impl ProfileVersion {
    fn same_profile(&self, other: &Self) -> bool {
        (&self.name, &self.title, &self.engine, &self.model, &self.effort, &self.soul)
            == (&other.name, &other.title, &other.engine, &other.model, &other.effort, &other.soul)
    }

    /// What differs from `earlier`, in words ("name, instructions").
    pub fn changes_from(&self, earlier: &Self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.name != earlier.name {
            out.push("name");
        }
        if self.title != earlier.title {
            out.push("title");
        }
        if (&self.engine, &self.model, &self.effort) != (&earlier.engine, &earlier.model, &earlier.effort) {
            out.push("AI");
        }
        if self.soul != earlier.soul {
            out.push("instructions");
        }
        out
    }
}

fn path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("profile-versions.jsonl")
}

/// Oldest first.
pub fn list(store: &Store, bot_id: &str) -> Vec<ProfileVersion> {
    fs::read_to_string(path(store, bot_id))
        .map(|t| t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
        .unwrap_or_default()
}

fn current(store: &Store, bot: &BotConfig, by: &str) -> ProfileVersion {
    let soul = roster::read_soul(store, &bot.id);
    ProfileVersion {
        at: now_secs(),
        by: by.to_string(),
        name: bot.name.clone(),
        title: bot.title.clone(),
        engine: bot.engine.id().to_string(),
        model: bot.model.clone(),
        effort: bot.effort.clone(),
        soul: super::vault::scrub_vault_secrets(store, &bot.id, &soul),
    }
}

/// Records the bot's profile as it is now, unless it is the same as the last
/// version. True when a version was added.
pub fn note(store: &Store, bot_id: &str, by: &str) -> bool {
    let Some(bot) = roster::load_bot(store, bot_id) else { return false };
    let now = current(store, &bot, by);
    let mut all = list(store, bot_id);
    if all.last().is_some_and(|last| last.same_profile(&now)) {
        return false;
    }
    all.push(now.clone());
    if all.len() > MAX_VERSIONS {
        let keep = &all[all.len() - MAX_VERSIONS..];
        let text: String = keep.iter().filter_map(|v| serde_json::to_string(v).ok()).map(|l| l + "\n").collect();
        return atomic_write(&path(store, bot_id), text.as_bytes()).is_ok();
    }
    let Ok(line) = serde_json::to_string(&now) else { return false };
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path(store, bot_id)) else { return false };
    writeln!(file, "{line}").is_ok()
}

/// Puts version `at` back (name, title, AI, instructions) and records it as
/// the newest version. Returns the bot as it is now.
pub fn restore(store: &Store, bot_id: &str, at: u64) -> Result<BotConfig, String> {
    let v = list(store, bot_id).into_iter().find(|v| v.at == at).ok_or("That version is gone.")?;
    note(store, bot_id, "Earlier");
    let mut bot = roster::load_bot(store, bot_id).ok_or("Bot not found.")?;
    bot.name = v.name.clone();
    bot.title = v.title.clone();
    if let Some(kind) = agent_runtime::RuntimeKind::from_id(&v.engine) {
        bot.engine = kind;
    }
    bot.model = v.model.clone();
    bot.effort = v.effort.clone();
    bot.session_id = None;
    roster::save_bot(store, &bot)?;
    roster::write_soul(store, bot_id, &v.soul)?;
    note(store, bot_id, "Restore");
    Ok(bot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::roster::NewBotInput;

    #[test]
    fn versions_are_kept_once_each_and_restored() {
        let dir = std::env::temp_dir().join(format!("kbot-versions-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let bot = roster::create_bot(
            &store,
            NewBotInput {
                name: "Ada".into(),
                title: "Writer".into(),
                department: "Eng".into(),
                icon: String::new(),
                role: crate::store::roster::BotRole::Member,
                engine: agent_runtime::RuntimeKind::Claude,
                soul_md: "Be brief.".into(),
                cwd: None,
                skill_ids: Vec::new(),
            },
        )
        .unwrap();
        assert!(note(&store, &bot.id, "Earlier"));
        assert!(!note(&store, &bot.id, "You"), "nothing changed, nothing recorded");
        let first = list(&store, &bot.id)[0].at;

        roster::write_soul(&store, &bot.id, "Be thorough.").unwrap();
        let mut b = roster::load_bot(&store, &bot.id).unwrap();
        b.name = "Ada Lovelace".into();
        roster::save_bot(&store, &b).unwrap();
        assert!(note(&store, &bot.id, "You"));
        let all = list(&store, &bot.id);
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].changes_from(&all[0]), ["name", "instructions"]);

        let back = restore(&store, &bot.id, first).unwrap();
        assert_eq!(back.name, "Ada");
        assert_eq!(roster::read_soul(&store, &bot.id).trim(), "Be brief.");
        let all = list(&store, &bot.id);
        assert_eq!(all.last().unwrap().by, "Restore", "a restore is a version too");
        let _ = fs::remove_dir_all(dir);
    }
}
