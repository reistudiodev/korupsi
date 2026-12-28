//! Coordination and team tools: what a delegation came to
//! (`assignment_status`), whom a bot can reach (`list_room_targets`), a note
//! to another of its own threads (`post_to_thread`), trying a failed turn
//! again (`retry_thread`), and the Chief of Staff's view of its team
//! (`list_team_setup`, `list_team_library`, `propose_bot_deletion`).

use std::sync::Arc;

use serde_json::{json, Value};

use super::{lock, Harness};
use crate::state::next_id;
use crate::store::roster::{self, BotConfig};
use crate::store::transcript::{self, EntryKind, TranscriptEntry};
use crate::store::{presets, rooms};

fn to_json(v: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(v).map_err(|e| e.to_string())
}

impl Harness {
    /// One assignment (as its caller or its target), or everything the bot
    /// still waits on: its unsettled delegations and its timers.
    pub(crate) fn assignment_status_tool(&self, caller: &str, args: &Value) -> Result<String, String> {
        let store = lock(&self.state).store.clone();
        let ledger = crate::runtime::load_ledger(&store);
        let mine = |a: &crate::runtime::Assignment| a.caller_bot_id.as_deref() == Some(caller) || a.target_bot_id == caller;
        let describe = |a: &crate::runtime::Assignment| {
            json!({
                "id": a.id,
                "from": a.caller_bot_id,
                "to": a.target_bot_id,
                "status": a.status,
                "prompt": a.prompt,
                "result": a.result_text,
                "error": a.error_text,
                "updatedSecs": a.updated_secs,
            })
        };
        if let Some(id) = args["id"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            let a = ledger
                .assignments
                .iter()
                .find(|a| a.id == id && mine(a))
                .ok_or_else(|| format!("No assignment `{id}` of yours."))?;
            return to_json(&describe(a));
        }
        let open: Vec<Value> = ledger
            .assignments
            .iter()
            .filter(|a| a.caller_bot_id.as_deref() == Some(caller) && !a.status.is_terminal())
            .map(describe)
            .collect();
        let waits: Vec<Value> = ledger
            .waits
            .iter()
            .filter(|w| w.bot_id == caller && !w.fired)
            .map(|w| json!({ "id": w.id, "threadId": w.thread_id, "wakeAtSecs": w.wake_at_secs, "reason": w.reason }))
            .collect();
        to_json(&json!({ "waitingOn": open, "timers": waits }))
    }

    /// Every teammate the bot may reach, in every department, and the rooms.
    pub(crate) fn list_room_targets_tool(&self, caller: &str) -> Result<String, String> {
        let s = lock(&self.state);
        let me = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
        let bots: Vec<Value> = s
            .bots
            .iter()
            .filter(|b| !b.archived && b.id != caller)
            .map(|b| {
                json!({
                    "id": b.id,
                    "name": b.name,
                    "title": b.title,
                    "department": b.department,
                    "role": b.role.label(),
                    "workingFolder": s.bot_cwd(&b.id),
                    "paused": b.paused,
                    "youMayAsk": crate::store::roster::may_reach(&me, b),
                })
            })
            .collect();
        let rooms: Vec<Value> = rooms::load_rooms(&s.store)
            .into_iter()
            .map(|r| json!({ "id": r.id, "name": r.name, "members": r.member_bot_ids, "youAreIn": r.member_bot_ids.iter().any(|m| m == caller) }))
            .collect();
        to_json(&json!({ "bots": bots, "rooms": rooms }))
    }

    /// A note from the bot to another of its own threads; that thread's
    /// engine reads it with its next message.
    pub(crate) fn post_to_thread_tool(&self, caller: &str, args: &Value) -> Result<String, String> {
        let tid = args["thread_id"].as_str().map(str::trim).unwrap_or_default();
        let text = args["text"].as_str().map(str::trim).unwrap_or_default();
        if tid.is_empty() || text.is_empty() {
            return Err("post_to_thread requires `thread_id` and `text`.".into());
        }
        let mut s = lock(&self.state);
        let bot = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
        // `existing_or_open` would quietly use the open thread for a wrong id.
        let thread = bot.threads.iter().find(|t| t.id == tid && !t.hidden).ok_or_else(|| format!("You have no thread `{tid}` (see list_threads)."))?;
        let title = thread.title.clone();
        let entry = TranscriptEntry::assistant(next_id("a"), bot.name.clone(), text, true);
        s.post_to_thread(caller, Some(tid), entry, Some(format!("[Note from your other conversation] {text}")))
            .ok_or("Couldn't write to that thread.")?;
        drop(s);
        self.render_now();
        Ok(format!("Posted to “{title}”."))
    }

    /// The last turn of a bot's open thread again, when it failed and the
    /// bot is idle: the bot itself, or a teammate of a Chief.
    pub(crate) fn retry_thread_tool(self: &Arc<Self>, caller: &str, args: &Value) -> Result<String, String> {
        let target = args["bot_id"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(caller).to_string();
        let (author, request) = {
            let s = lock(&self.state);
            let me = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
            let bot = s.bot(&target).cloned().ok_or_else(|| format!("No bot `{target}`."))?;
            if target != caller && !me.manages_department(&bot.department) {
                return Err(format!("Only a Chief of Staff in charge of {} may retry @{}'s work.", bot.department, bot.name));
            }
            if let Some(why) = s.paused_reason(&target) {
                return Err(why);
            }
            if s.live.get(&target).is_some_and(|l| l.busy) {
                return Err(format!("@{} is working now; nothing to retry.", bot.name));
            }
            let said = s.live.get(&target).map(|l| l.transcript.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| transcript::load_transcript(&s.store, &target));
            (format!("Retry by {}", me.name), last_failed_request(&said).ok_or("Its last turn didn't fail; nothing to retry.")?)
        };
        self.send_prompt(&target, &author, &request)?;
        Ok(format!("Retrying @{target}'s last request."))
    }

    /// Chief of Staff: the departments it manages, their bots and shared instructions.
    pub(crate) fn list_team_setup_tool(&self, caller: &str) -> Result<String, String> {
        let s = lock(&self.state);
        let me = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
        let mut departments: Vec<String> = s.bots.iter().filter(|b| !b.archived).map(|b| b.department.clone()).collect();
        departments.sort();
        departments.dedup();
        departments.retain(|d| me.manages_department(d));
        if departments.is_empty() {
            return Err("Only a Chief of Staff can list a team's setup.".into());
        }
        let instructions = roster::load_roster(&s.store).department_instructions;
        let teams: Vec<Value> = departments
            .iter()
            .map(|d| {
                let members: Vec<Value> = s
                    .bots
                    .iter()
                    .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(d))
                    .map(|b| json!({ "id": b.id, "name": b.name, "title": b.title, "role": b.role.label(), "engine": b.engine.id(), "model": b.model, "paused": b.paused }))
                    .collect();
                let shared = instructions.iter().find(|(k, _)| k.eq_ignore_ascii_case(d)).map(|(_, v)| v.clone()).unwrap_or_default();
                json!({ "department": d, "sharedInstructions": shared, "bots": members })
            })
            .collect();
        to_json(&json!({ "teams": teams }))
    }

    /// Chief of Staff: the ready-made bots and teams it can build from (with `create_bot`).
    pub(crate) fn list_team_library_tool(&self, caller: &str) -> Result<String, String> {
        let s = lock(&self.state);
        if !s.bot(caller).is_some_and(|b| b.role == roster::BotRole::ChiefOfStaff) {
            return Err("Only a Chief of Staff can browse the team library.".into());
        }
        let list: Vec<Value> = presets::list_all_presets(&s.store)
            .into_iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "category": p.category,
                    "name": p.name,
                    "summary": p.description,
                    "botName": p.bot_name,
                    "botTitle": p.bot_title,
                    "skills": p.skills.iter().map(|k| k.name.clone()).collect::<Vec<_>>(),
                })
            })
            .collect();
        to_json(&json!({ "library": list }))
    }

    /// Chief of Staff, when the person asked: a request card in its chat;
    /// the person deletes the bot from it, through the usual confirmation.
    pub(crate) fn propose_bot_deletion_tool(&self, caller: &str, args: &Value) -> Result<String, String> {
        let target_id = args["bot_id"].as_str().map(str::trim).unwrap_or_default();
        let reason = args["reason"].as_str().map(str::trim).unwrap_or_default();
        let mut s = lock(&self.state);
        let me = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
        let target: BotConfig = s.bot(target_id).cloned().ok_or_else(|| format!("No bot `{target_id}`."))?;
        if target.id == me.id {
            return Err("A bot can't ask for its own deletion.".into());
        }
        if !me.manages_department(&target.department) {
            return Err(format!("Only a Chief of Staff in charge of {} may ask to delete @{}.", target.department, target.name));
        }
        if target.is_builtin_helper {
            return Err(format!("@{} is the built-in helper; it can be hidden from the sidebar, not deleted.", target.name));
        }
        let why = if reason.is_empty() { String::new() } else { format!(" Reason: {reason}") };
        let mut entry = TranscriptEntry::notice(
            next_id("del"),
            format!("{} wants @{} removed. That permanently erases the bot together with its chats, memory, instructions, skills and automations.{why}", me.name, target.name),
            false,
        );
        entry.deletion_request = Some(target.id.clone());
        s.post_to_thread(caller, None, entry, None);
        drop(s);
        self.render_now();
        Ok(format!("Posted a deletion request for @{} in chat; nothing is deleted unless the person confirms it there.", target.name))
    }
}

impl Harness {
    /// A file from the bot's folders handed over in the conversation `lane`
    /// is in: a copy is kept, and a card offers to open or show it.
    pub(crate) fn attach_file_tool(&self, caller: &str, lane: &str, args: &Value) -> Result<String, String> {
        let path = args["path"].as_str().map(str::trim).unwrap_or_default();
        if path.is_empty() {
            return Err("attach_file requires `path`.".into());
        }
        let caption = args["caption"].as_str().map(str::trim).unwrap_or_default();
        let mut s = lock(&self.state);
        let bot = s.bot(caller).cloned().ok_or("Caller bot not found.")?;
        let lane_thread = s.thread_lanes.get(lane).cloned();
        // Where the conversation works (relative paths start there), and
        // every folder of this bot's a file may come from.
        let cwd = lane_thread.as_ref().and_then(|l| l.cwd.clone()).unwrap_or_else(|| s.bot_cwd(caller));
        let mut roots = vec![s.store.bot_dir(caller), std::path::PathBuf::from(&cwd)];
        roots.extend(bot.threads.iter().filter_map(|t| t.cwd.clone()).map(std::path::PathBuf::from));
        let id = next_id("file");
        let mark = crate::store::attachments::keep(&s.store, caller, &id, path, std::path::Path::new(&cwd), &roots)?;
        let name = mark.name.clone();
        let mut entry = TranscriptEntry::assistant(id, bot.name.clone(), caption, true);
        entry.file = Some(mark);
        let thread = lane_thread.map(|l| l.thread_id);
        s.post_to_thread(caller, thread.as_deref(), entry, None).ok_or("Couldn't post the file.")?;
        drop(s);
        self.render_now();
        Ok(format!("Handed over `{name}` in the chat (a copy is kept, so later edits to the original don't change it)."))
    }
}

/// The request of the last turn when that turn failed: no reply after it,
/// or an error notice as its last word.
pub fn last_failed_request(said: &[TranscriptEntry]) -> Option<String> {
    let at = said.iter().rposition(|e| e.kind == EntryKind::User)?;
    let after = &said[at + 1..];
    let replied = after.iter().any(|e| e.kind == EntryKind::Assistant && !e.text.trim().is_empty());
    let failed = after.iter().rev().find(|e| e.kind != EntryKind::Thinking).is_some_and(|e| e.kind == EntryKind::Notice && e.is_error);
    (!replied || failed).then(|| said[at].text.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_turn_that_failed_is_retried() {
        let user = TranscriptEntry::user("u", "You", "Build the report");
        let reply = TranscriptEntry::assistant("a", "Bot", "Done.", true);
        let error = TranscriptEntry::notice("n", "Engine crashed", true);
        assert_eq!(last_failed_request(&[user.clone(), error.clone()]).as_deref(), Some("Build the report"));
        assert_eq!(last_failed_request(std::slice::from_ref(&user)).as_deref(), Some("Build the report"));
        assert_eq!(last_failed_request(&[user.clone(), reply.clone()]), None);
        assert_eq!(last_failed_request(&[user.clone(), reply, error]).as_deref(), Some("Build the report"));
        assert_eq!(last_failed_request(&[]), None);
    }
}
