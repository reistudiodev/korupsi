//! Multi-Bot Room / Group execution, responder routing (`@mention`, `Lead`,
//! `Everyone`, `Auto` <500ms decider → `Lead`), hold/resume (`stop @Bot` /
//! `@everyone stop` / `resume`), collapsed `Worked for…` summaries, and Goal Run.

use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use crate::harness::{lock, Harness};
use crate::state::next_id;
use crate::store::rooms::{
    self, GoalRunSpec, Room, RoomChatCommand, RoomEntry, RoomRoutingMode,
};
use crate::store::roster::BotConfig;
use crate::store::now_secs;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingDecision {
    /// Active non-held bot IDs that should answer this message now.
    pub responders: Vec<String>,
    /// Bots that would have answered, but are currently held (`stop @Bot`).
    pub buffered_for_held: Vec<String>,
}

/// Resolves a member bot in `room` by ID or case-insensitive name.
pub fn find_room_member<'a>(room: &Room, bots: &'a [BotConfig], query: &str) -> Option<&'a BotConfig> {
    let q = query.trim().trim_start_matches('@');
    bots.iter().find(|b| {
        room.member_bot_ids.contains(&b.id)
            && (b.id.eq_ignore_ascii_case(q) || b.name.eq_ignore_ascii_case(q))
    })
}

/// Extracts explicit `@mention`s matching members of `room`.
pub fn extract_mentions(room: &Room, bots: &[BotConfig], text: &str) -> Vec<String> {
    let mut mentioned = Vec::new();
    let lc = text.to_lowercase();
    for member_id in &room.member_bot_ids {
        let Some(bot) = bots.iter().find(|b| &b.id == member_id) else {
            continue;
        };
        let id_tag = format!("@{}", bot.id.to_lowercase());
        let name_tag = format!("@{}", bot.name.to_lowercase());
        if lc.contains(&id_tag) || lc.contains(&name_tag) {
            mentioned.push(bot.id.clone());
        }
    }
    mentioned
}

/// Selects responders for `text` in `room`, honoring `@mention`, `Lead`, `Everyone`,
/// and `Auto` (<500ms fast decider when `decider_url` is configured, falling back to `Lead`).
/// Any selected bot currently in `room.held_bots` has `text` buffered into `room.held_messages`!
pub fn select_room_responders(
    room: &mut Room,
    bots: &[BotConfig],
    text: &str,
    decider_endpoint: Option<(&str, Option<&str>, &str)>,
) -> RoutingDecision {
    let explicit = extract_mentions(room, bots, text);
    let raw_targets: Vec<String> = if !explicit.is_empty() {
        explicit
    } else {
        match room.routing_mode {
            RoomRoutingMode::Mention => Vec::new(),
            RoomRoutingMode::Lead => fallback_lead(room).into_iter().collect(),
            RoomRoutingMode::Everyone => room.member_bot_ids.clone(),
            RoomRoutingMode::Auto => {
                let chosen = try_auto_decide(room, bots, text, decider_endpoint)
                    .or_else(|| fallback_lead(room));
                chosen.into_iter().collect()
            }
        }
    };

    let mut responders = Vec::new();
    let mut buffered_for_held = Vec::new();
    for bid in raw_targets {
        if room.held_bots.contains(&bid) {
            room.held_messages.entry(bid.clone()).or_default().push(text.to_string());
            buffered_for_held.push(bid);
        } else {
            responders.push(bid);
        }
    }
    RoutingDecision { responders, buffered_for_held }
}

fn fallback_lead(room: &Room) -> Option<String> {
    if let Some(lead) = &room.lead_bot_id {
        if !room.held_bots.contains(lead) && room.member_bot_ids.contains(lead) {
            return Some(lead.clone());
        }
    }
    room.member_bot_ids.iter().find(|id| !room.held_bots.contains(*id)).cloned()
}

fn try_auto_decide(
    room: &Room,
    bots: &[BotConfig],
    text: &str,
    decider_endpoint: Option<(&str, Option<&str>, &str)>,
) -> Option<String> {
    let active_members: Vec<&BotConfig> = room
        .member_bot_ids
        .iter()
        .filter(|id| !room.held_bots.contains(*id))
        .filter_map(|id| bots.iter().find(|b| &b.id == id))
        .collect();
    if active_members.len() <= 1 {
        return active_members.first().map(|b| b.id.clone());
    }

    // Fast <500ms LLM decider when an OpenAI-compatible provider is supplied.
    if let Some((base_url, api_key, model)) = decider_endpoint {
        let roster_lines: Vec<String> = active_members
            .iter()
            .map(|b| format!("- {}: {} ({})", b.id, b.name, b.title))
            .collect();
        let sys = "Pick the single best bot ID from the list to answer the user's message. Reply ONLY with the exact bot ID (or LEAD if unsure).";
        let usr = format!("Members:\n{}\n\nMessage:\n{text}", roster_lines.join("\n"));
        if let Ok(raw) = agent_runtime::openai_compat::fast_decide(base_url, api_key, model, sys, &usr, 480) {
            let clean = raw.trim().trim_matches('`').trim_matches('"');
            if let Some(matched) = active_members.iter().find(|b| b.id.eq_ignore_ascii_case(clean)) {
                return Some(matched.id.clone());
            }
        }
    }

    // Zero-latency local role/title keyword match; if ambiguous/none, return None → Lead!
    let lc = text.to_lowercase();
    let mut best: Option<(usize, String)> = None;
    let mut tied = false;
    for b in &active_members {
        let score = b
            .title
            .split(|c: char| !c.is_alphanumeric())
            .chain(b.department.split(|c: char| !c.is_alphanumeric()))
            .map(|w| w.to_lowercase())
            .filter(|w| w.len() >= 4 && lc.contains(w.as_str()))
            .count();
        if score > 0 {
            match &best {
                None => best = Some((score, b.id.clone())),
                Some((prev, _)) if score > *prev => {
                    best = Some((score, b.id.clone()));
                    tied = false;
                }
                Some((prev, _)) if score == *prev => tied = true,
                _ => {}
            }
        }
    }
    if tied {
        None
    } else {
        best.map(|(_, id)| id)
    }
}

pub type ResumedBatch = Vec<(String, Vec<String>)>;

/// Applies `stop @Bot` / `@everyone stop` / `resume` to `room` and returns
/// `(notice_text, Vec<(resumed_bot_id, buffered_messages)>)`.
pub fn apply_room_command(
    room: &mut Room,
    bots: &[BotConfig],
    cmd: RoomChatCommand,
) -> Result<(String, ResumedBatch), String> {
    match cmd {
        RoomChatCommand::HoldAll => {
            for id in &room.member_bot_ids {
                room.held_bots.insert(id.clone());
            }
            Ok(("Held every bot in this group (`resume` to wake them).".into(), Vec::new()))
        }
        RoomChatCommand::HoldBot(q) => {
            let bot = find_room_member(room, bots, &q)
                .ok_or_else(|| format!("No group member matching '@{q}'."))?;
            room.held_bots.insert(bot.id.clone());
            Ok((format!("Held @{} in this group (`resume @{}` to wake).", bot.name, bot.name), Vec::new()))
        }
        RoomChatCommand::ResumeAll => {
            room.held_bots.clear();
            let drained: Vec<(String, Vec<String>)> = std::mem::take(&mut room.held_messages).into_iter().collect();
            Ok(("Resumed all group members.".into(), drained))
        }
        RoomChatCommand::ResumeBot(q) => {
            let bot = find_room_member(room, bots, &q)
                .ok_or_else(|| format!("No group member matching '@{q}'."))?;
            room.held_bots.remove(&bot.id);
            let msgs = room.held_messages.remove(&bot.id).unwrap_or_default();
            let drained = if msgs.is_empty() { Vec::new() } else { vec![(bot.id.clone(), msgs)] };
            Ok((format!("Resumed @{}.", bot.name), drained))
        }
    }
}

impl Harness {
    /// Posts a message from `author` into `room_id`, handling `stop`/`resume`
    /// commands or dispatching responder bot turns with folded `Worked for…` summaries.
    pub fn post_room_message(self: &Arc<Self>, room_id: &str, author: &str, raw_text: &str) -> Result<String, String> {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let (store, bots) = {
            let s = lock(&self.state);
            (s.store.clone(), s.bots.clone())
        };
        let mut room = rooms::load_room(&store, room_id).ok_or_else(|| format!("Group '{room_id}' not found."))?;

        // 1. Check group hold/resume control commands first.
        if let Some(cmd) = rooms::parse_room_command(trimmed) {
            let (notice, resumed_batches) = apply_room_command(&mut room, &bots, cmd)?;
            rooms::append_room_entry(
                &store,
                &mut room,
                &RoomEntry {
                    id: next_id("rm"),
                    timestamp_secs: now_secs(),
                    author_bot_id: None,
                    author_name: author.to_string(),
                    text: trimmed.to_string(),
                    worked_summary: None,
                    is_notice: false,
                },
            )?;
            rooms::append_room_entry(
                &store,
                &mut room,
                &RoomEntry {
                    id: next_id("rmn"),
                    timestamp_secs: now_secs(),
                    author_bot_id: None,
                    author_name: String::new(),
                    text: notice.clone(),
                    worked_summary: None,
                    is_notice: true,
                },
            )?;
            lock(&self.state).reload_from_disk();
            self.render_now();

            // Deliver buffered messages to newly resumed bots!
            for (bid, msgs) in resumed_batches {
                let catch_up = format!(
                    "Messages posted in group '{}' while you were held:\n\n{}",
                    room.name,
                    msgs.join("\n---\n")
                );
                let _ = self.run_single_room_member_turn(&room.id, &bid, &catch_up);
            }
            return Ok(notice);
        }

        // 2. Append user/caller message to the room transcript.
        rooms::append_room_entry(
            &store,
            &mut room,
            &RoomEntry {
                id: next_id("rm"),
                timestamp_secs: now_secs(),
                author_bot_id: None,
                author_name: author.to_string(),
                text: trimmed.to_string(),
                worked_summary: None,
                is_notice: false,
            },
        )?;

        let fast = crate::harness::helper_tools::fast_model();
        let decider_ep = fast.as_ref().map(|(base, key, model)| (*base, Some(key.as_str()), *model));
        let decision = select_room_responders(&mut room, &bots, trimmed, decider_ep);
        if !decision.buffered_for_held.is_empty() {
            rooms::save_room(&store, &room)?;
            let held_names: Vec<String> = decision
                .buffered_for_held
                .iter()
                .filter_map(|id| bots.iter().find(|b| &b.id == id).map(|b| format!("@{}", b.name)))
                .collect();
            let _ = rooms::append_room_entry(
                &store,
                &mut room,
                &RoomEntry {
                    id: next_id("rmn"),
                    timestamp_secs: now_secs(),
                    author_bot_id: None,
                    author_name: String::new(),
                    text: format!("Held for {} until resumed.", held_names.join(", ")),
                    worked_summary: None,
                    is_notice: true,
                },
            );
        }
        lock(&self.state).reload_from_disk();
        self.render_now();

        let mut replies = Vec::new();
        for responder_id in decision.responders {
            if let Ok(rep) = self.run_single_room_member_turn(&room.id, &responder_id, trimmed) {
                replies.push(rep);
            }
        }
        Ok(replies.join("\n\n"))
    }

    pub(crate) fn run_single_room_member_turn(
        self: &Arc<Self>,
        room_id: &str,
        bot_id: &str,
        message: &str,
    ) -> Result<String, String> {
        let (store, bot_name) = {
            let s = lock(&self.state);
            let name = s.bot(bot_id).map(|b| b.name.clone()).ok_or("Member bot not found.")?;
            (s.store.clone(), name)
        };
        let room = rooms::load_room(&store, room_id).ok_or("Group not found.")?;
        // Peer context includes ONLY final replies (tool steps are folded into `worked_summary`).
        let history = rooms::load_room_entries(&store, &room.id, &room.open_thread_id);
        let mut recent_peer_lines: Vec<String> = history
            .iter()
            .filter(|e| !e.is_notice)
            .rev()
            .take(12)
            .map(|e| format!("{}: {}", e.author_name, e.text))
            .collect();
        recent_peer_lines.reverse();

        let mut composed = format!("[Group: {}]\n", room.name);
        if !room.shared_instructions.trim().is_empty() {
            composed.push_str(&format!("Shared group instructions:\n{}\n\n", room.shared_instructions.trim()));
        }
        if !recent_peer_lines.is_empty() {
            composed.push_str(&format!("Recent group conversation (final replies only):\n{}\n\n", recent_peer_lines.join("\n")));
        }
        composed.push_str(&format!("Respond to: {message}"));

        let started = Instant::now();
        // A thread of its own for this turn, kept out of the bot's list: the
        // group's history above is its context, and the reply goes to the group.
        let (_, reply) = self.run_parallel_thread_with(bot_id, &format!("Group · {}", room.name), &composed, None, None, true)?;
        let elapsed_secs = started.elapsed().as_secs().max(1);

        let mut fresh_room = rooms::load_room(&store, room_id).ok_or("Group removed during turn.")?;
        rooms::append_room_entry(
            &store,
            &mut fresh_room,
            &RoomEntry {
                id: next_id("rma"),
                timestamp_secs: now_secs(),
                author_bot_id: Some(bot_id.to_string()),
                author_name: bot_name,
                text: reply.clone(),
                worked_summary: Some(format!("Worked for {elapsed_secs}s")),
                is_notice: false,
            },
        )?;
        lock(&self.state).reload_from_disk();
        self.render_now();
        Ok(reply)
    }

    /// Runs a bounded **Goal Run** in `room_id` (`max_rounds`, `done_when`),
    /// rerouting automatically if a member is held, paused, or fails!
    pub fn run_room_goal(
        self: &Arc<Self>,
        room_id: &str,
        goal: &str,
        done_when: &str,
        max_rounds: u32,
    ) -> Result<String, String> {
        let store = lock(&self.state).store.clone();
        let mut room = rooms::load_room(&store, room_id).ok_or("Group not found.")?;
        let bounded_rounds = max_rounds.clamp(1, 12);
        room.goal_run = Some(GoalRunSpec {
            goal: goal.to_string(),
            done_when: done_when.to_string(),
            max_rounds: bounded_rounds,
            rounds_run: 0,
            completed: false,
        });
        rooms::save_room(&store, &room)?;

        let mut last_reply = String::new();
        for round in 1..=bounded_rounds {
            let current = rooms::load_room(&store, room_id).ok_or("Group deleted.")?;
            let candidates: Vec<String> = current
                .member_bot_ids
                .iter()
                .filter(|id| !current.held_bots.contains(*id) && lock(&self.state).paused_reason(id).is_none())
                .cloned()
                .collect();
            if candidates.is_empty() {
                return Err("All group members are held or paused — cannot continue Goal Run.".into());
            }
            let prompt = format!(
                "[Goal Run Round {round}/{bounded_rounds}]\nGoal: {goal}\nDone criteria: {done_when}\nWhen the goal is genuinely complete, include `GOAL_COMPLETE` in your reply."
            );
            let mut round_ok = false;
            // Reroute across active candidates if the primary candidate fails!
            let start_idx = ((round - 1) as usize) % candidates.len();
            for offset in 0..candidates.len() {
                let candidate = &candidates[(start_idx + offset) % candidates.len()];
                if let Ok(rep) = self.run_single_room_member_turn(room_id, candidate, &prompt) {
                    last_reply = rep;
                    round_ok = true;
                    break;
                }
            }
            let mut updated = rooms::load_room(&store, room_id).ok_or("Group deleted.")?;
            if let Some(gr) = updated.goal_run.as_mut() {
                gr.rounds_run = round;
                // Only the marker: the prompt itself quotes the done criteria,
                // so a reply repeating them ("not yet: tests pass") isn't done.
                if last_reply.contains("GOAL_COMPLETE") {
                    gr.completed = true;
                    rooms::save_room(&store, &updated)?;
                    lock(&self.state).reload_from_disk();
                    self.render_now();
                    return Ok(format!("Goal Run completed in {round} round(s):\n\n{last_reply}"));
                }
            }
            rooms::save_room(&store, &updated)?;
            if !round_ok {
                return Err("All group members failed during Goal Run round.".into());
            }
        }
        Ok(format!("Goal Run reached max {bounded_rounds} round(s).\n\n{last_reply}"))
    }

    pub(crate) fn list_rooms_tool(&self) -> Result<String, String> {
        let store = lock(&self.state).store.clone();
        let list = rooms::load_rooms(&store);
        serde_json::to_string_pretty(&list).map_err(|e| e.to_string())
    }

    pub(crate) fn post_to_room_tool(self: &Arc<Self>, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let room_id = args["room_id"].as_str().unwrap_or_default().trim();
        let text = args["message"].as_str().unwrap_or_default().trim();
        if room_id.is_empty() || text.is_empty() {
            return Err("post_to_room requires `room_id` and `message`.".into());
        }
        let author = lock(&self.state)
            .bot(caller_bot_id)
            .map_or_else(|| caller_bot_id.to_string(), |b| b.name.clone());
        self.post_room_message(room_id, &author, text)
    }

    pub(crate) fn manage_room_tool(&self, caller_bot_id: &str, args: &Value) -> Result<String, String> {
        let action = args["action"].as_str().unwrap_or_default();
        let store = lock(&self.state).store.clone();
        match action {
            "create" => {
                let name = args["name"].as_str().unwrap_or_default();
                let members: Vec<String> = args["members"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let lead = args["lead_bot_id"].as_str().map(str::to_string);
                let mode = args["mode"]
                    .as_str()
                    .and_then(RoomRoutingMode::from_id)
                    .unwrap_or(RoomRoutingMode::Auto);
                let inst = args["shared_instructions"].as_str().unwrap_or_default().to_string();
                let room = rooms::create_room(&store, name, members, lead, mode, inst, None)?;
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(format!("Created group '{}' (`{}`).", room.name, room.id))
            }
            "set_mode" => {
                let rid = args["room_id"].as_str().unwrap_or_default();
                let mode = args["mode"].as_str().and_then(RoomRoutingMode::from_id).ok_or("Invalid routing mode.")?;
                let mut room = rooms::load_room(&store, rid).ok_or("Group not found.")?;
                room.routing_mode = mode;
                rooms::save_room(&store, &room)?;
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(format!("Updated group '{}' mode to {}.", room.name, mode.label()))
            }
            "set_bulletin" => {
                let rid = args["room_id"].as_str().unwrap_or_default();
                let text = args["bulletin"].as_str().or_else(|| args["shared_instructions"].as_str()).unwrap_or_default();
                let who = lock(&self.state).bot(caller_bot_id).map_or_else(|| caller_bot_id.to_string(), |b| b.name.clone());
                let room = rooms::set_bulletin(&store, rid, text, &who)?;
                lock(&self.state).reload_from_disk();
                self.render_now();
                Ok(if room.shared_instructions.is_empty() {
                    format!("Cleared the bulletin of '{}'.", room.name)
                } else {
                    format!("Pinned the bulletin of '{}'; every member reads it with each turn.", room.name)
                })
            }
            other => Err(format!("Unsupported manage_room action '{other}'.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[cfg(unix)]
    use crate::harness::test_support::{add_bot, harness_with};
    #[cfg(unix)]
    use agent_runtime::custom::CustomProtocol;

    /// Who spoke in the room's open thread, in order (people and bots, not notices).
    #[cfg(unix)]
    fn speakers(harness: &Harness, room_id: &str) -> Vec<String> {
        let store = lock(&harness.state).store.clone();
        let room = rooms::load_room(&store, room_id).unwrap();
        rooms::load_room_entries(&store, room_id, &room.open_thread_id).into_iter().filter(|e| !e.is_notice).map(|e| e.author_name).collect()
    }

    #[cfg(unix)]
    #[test]
    fn a_group_routes_holds_resumes_and_leaves_no_threads_behind() {
        let (harness, _, dir) = harness_with("room-flow", "cat >/dev/null");
        let ana = add_bot(&harness, "Ana", "Eng", "cat >/dev/null; echo Ana here", CustomProtocol::PlainText);
        let ben = add_bot(&harness, "Ben", "Eng", "cat >/dev/null; echo Ben here", CustomProtocol::PlainText);
        let store = lock(&harness.state).store.clone();
        let room = rooms::create_room(&store, "Launch", vec![ana.clone(), ben.clone()], Some(ana.clone()), RoomRoutingMode::Everyone, String::new(), None).unwrap();
        let threads_of = |id: &str| crate::store::threads::ordered(&lock(&harness.state).bot(id).cloned().unwrap()).len();
        let (ana_threads, ben_threads) = (threads_of(&ana), threads_of(&ben));

        // Everyone answers.
        harness.post_room_message(&room.id, "You", "Status?").unwrap();
        assert_eq!(speakers(&harness, &room.id), ["You", "Ana", "Ben"]);
        // An @mention: only that member.
        harness.post_room_message(&room.id, "You", "@Ben your turn").unwrap();
        assert_eq!(speakers(&harness, &room.id)[3..], ["You", "Ben"]);

        // Held: Ben misses the message, gets it when resumed.
        harness.post_room_message(&room.id, "You", "stop @Ben").unwrap();
        harness.post_room_message(&room.id, "You", "Ship it?").unwrap();
        assert_eq!(speakers(&harness, &room.id)[5..], ["You", "You", "Ana"]);
        assert_eq!(rooms::load_room(&store, &room.id).unwrap().held_messages[&ben], vec!["Ship it?".to_string()]);
        harness.post_room_message(&room.id, "You", "resume @Ben").unwrap();
        assert_eq!(speakers(&harness, &room.id).last().map(String::as_str), Some("Ben"), "Ben caught up after resume");
        assert!(rooms::load_room(&store, &room.id).unwrap().held_messages.get(&ben).is_none_or(|m| m.is_empty()));

        // Auto with no decider and nothing to go on: the lead.
        let mut auto = rooms::load_room(&store, &room.id).unwrap();
        auto.routing_mode = RoomRoutingMode::Auto;
        rooms::save_room(&store, &auto).unwrap();
        harness.post_room_message(&room.id, "You", "Hello there").unwrap();
        assert_eq!(speakers(&harness, &room.id).last().map(String::as_str), Some("Ana"));

        // The members' own thread lists are as they were.
        assert_eq!((threads_of(&ana), threads_of(&ben)), (ana_threads, ben_threads), "group turns leave no threads in the bots' lists");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_goal_run_ends_on_its_marker_not_on_repeating_the_criteria() {
        let (harness, _, dir) = harness_with("room-goal", "cat >/dev/null");
        let count = dir.join("rounds");
        // Round 1 quotes the criteria without being done; round 2 is done.
        let script = format!(
            "cat >/dev/null; n=$(cat '{c}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{c}';              if [ $n -ge 2 ]; then echo 'Shipped. GOAL_COMPLETE'; else echo 'Not yet: all tests pass is the bar.'; fi",
            c = count.display()
        );
        let ana = add_bot(&harness, "Ana", "Eng", &script, CustomProtocol::PlainText);
        let store = lock(&harness.state).store.clone();
        let room = rooms::create_room(&store, "Goal", vec![ana.clone()], Some(ana.clone()), RoomRoutingMode::Lead, String::new(), None).unwrap();
        let out = harness.run_room_goal(&room.id, "Ship the release", "all tests pass", 5).unwrap();
        assert!(out.contains("completed in 2 round"), "{out}");
        let gr = rooms::load_room(&store, &room.id).unwrap().goal_run.unwrap();
        assert!(gr.completed && gr.rounds_run == 2);

        // Never done: stops at the round limit.
        let ben = add_bot(&harness, "Ben", "Eng", "cat >/dev/null; echo Still working", CustomProtocol::PlainText);
        let room2 = rooms::create_room(&store, "Goal 2", vec![ben.clone()], Some(ben), RoomRoutingMode::Lead, String::new(), None).unwrap();
        let out = harness.run_room_goal(&room2.id, "Ship", "done", 3).unwrap();
        assert!(out.contains("max 3 round"), "{out}");
        let gr = rooms::load_room(&store, &room2.id).unwrap().goal_run.unwrap();
        assert!(!gr.completed && gr.rounds_run == 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Lead and Mention modes, Auto through a decider (and past one that
    /// names nobody), and `@everyone stop` / `resume` holding and waking all.
    #[test]
    fn lead_mention_decider_and_everyone_stop() {
        let (store, dir) = crate::harness::test_support::store("room-modes");
        let bots = crate::store::roster::load_bots(&store);
        let (lead, other) = ("chief-of-staff".to_string(), "code-reviewer".to_string());
        let mut room = rooms::create_room(&store, "Modes", vec![lead.clone(), other.clone()], Some(lead.clone()), RoomRoutingMode::Lead, String::new(), None).unwrap();

        // Lead: only the lead; an @mention still wins.
        assert_eq!(select_room_responders(&mut room, &bots, "Status?", None).responders, std::slice::from_ref(&lead));
        assert_eq!(select_room_responders(&mut room, &bots, "@code-reviewer look", None).responders, std::slice::from_ref(&other));
        // Mention: nobody unless named.
        room.routing_mode = RoomRoutingMode::Mention;
        assert!(select_room_responders(&mut room, &bots, "Status?", None).responders.is_empty());

        // Auto: the decider's pick; a pick that is no member falls back to the lead.
        room.routing_mode = RoomRoutingMode::Auto;
        let picks_other = crate::harness::test_support::fake_completions("code-reviewer");
        assert_eq!(select_room_responders(&mut room, &bots, "Hello", Some((&picks_other, None, "fast"))).responders, std::slice::from_ref(&other));
        let picks_nobody = crate::harness::test_support::fake_completions("LEAD");
        assert_eq!(select_room_responders(&mut room, &bots, "Hello", Some((&picks_nobody, None, "fast"))).responders, std::slice::from_ref(&lead));

        // @everyone stop: nobody answers, each keeps the message; resume hands each theirs.
        room.routing_mode = RoomRoutingMode::Everyone;
        apply_room_command(&mut room, &bots, rooms::parse_room_command("@everyone stop").unwrap()).unwrap();
        let held = select_room_responders(&mut room, &bots, "Ship it?", None);
        assert!(held.responders.is_empty());
        assert_eq!(held.buffered_for_held.len(), 2);
        let (_, mut drained) = apply_room_command(&mut room, &bots, rooms::parse_room_command("resume").unwrap()).unwrap();
        drained.sort();
        assert_eq!(drained, vec![(lead.clone(), vec!["Ship it?".to_string()]), (other.clone(), vec!["Ship it?".to_string()])]);
        assert!(room.held_bots.is_empty() && room.held_messages.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn room_routing_mention_everyone_auto_lead_and_hold_resume() {
        let dir = std::env::temp_dir().join(format!("kbot-rooms-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let bots = crate::store::roster::load_bots(&store);
        let ids: Vec<String> = bots.iter().map(|b| b.id.clone()).collect();

        let mut room = rooms::create_room(
            &store,
            "Release War Room",
            ids.clone(),
            Some("chief-of-staff".into()),
            RoomRoutingMode::Auto,
            "Coordinate release".into(),
            None,
        )
        .unwrap();

        // 1. Ambiguous message in Auto mode falls back to Lead (`chief-of-staff`).
        let d_auto = select_room_responders(&mut room, &bots, "Hello team!", None);
        assert_eq!(d_auto.responders, vec!["chief-of-staff".to_string()]);

        // 2. Explicit `@code-reviewer` routes directly to `code-reviewer`.
        let d_mention = select_room_responders(&mut room, &bots, "Hey @code-reviewer check this diff", None);
        assert_eq!(d_mention.responders, vec!["code-reviewer".to_string()]);

        // 3. `stop @code-reviewer` holds that bot across reload and buffers messages for it!
        let cmd = rooms::parse_room_command("stop @code-reviewer").unwrap();
        let _ = apply_room_command(&mut room, &bots, cmd).unwrap();
        rooms::save_room(&store, &room).unwrap();

        let mut reloaded = rooms::load_room(&store, &room.id).unwrap();
        assert!(reloaded.held_bots.contains("code-reviewer"));

        reloaded.routing_mode = RoomRoutingMode::Everyone;
        let d_every = select_room_responders(&mut reloaded, &bots, "Status check please", None);
        assert!(!d_every.responders.contains(&"code-reviewer".to_string()), "held bot must not run");
        assert_eq!(d_every.buffered_for_held, vec!["code-reviewer".to_string()]);
        assert_eq!(reloaded.held_messages["code-reviewer"], vec!["Status check please".to_string()]);

        // 4. `resume @code-reviewer` unholds and returns buffered messages!
        let rcmd = rooms::parse_room_command("resume @code-reviewer").unwrap();
        let (_, drained) = apply_room_command(&mut reloaded, &bots, rcmd).unwrap();
        assert!(!reloaded.held_bots.contains("code-reviewer"));
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].0, "code-reviewer");
        assert_eq!(drained[0].1, vec!["Status check please".to_string()]);

        let _ = std::fs::remove_dir_all(dir);
    }
}
