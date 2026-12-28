//! Multi-Bot Groups / Rooms storage (`rooms/<id>/room.json` &
//! `rooms/<id>/threads/<tid>.jsonl`).

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{atomic_write, now_secs, sanitize_slug, Store};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoomRoutingMode {
    Mention,
    Lead,
    Everyone,
    #[default]
    Auto,
}

impl RoomRoutingMode {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Lead, Self::Mention, Self::Everyone];

    pub fn id(self) -> &'static str {
        match self {
            Self::Mention => "mention",
            Self::Lead => "lead",
            Self::Everyone => "everyone",
            Self::Auto => "auto",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "mention" | "@mention" => Some(Self::Mention),
            "lead" => Some(Self::Lead),
            "everyone" | "all" => Some(Self::Everyone),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mention => "@mention only",
            Self::Lead => "Lead bot",
            Self::Everyone => "Everyone",
            Self::Auto => "Auto (fast router → Lead)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalRunSpec {
    pub goal: String,
    pub done_when: String,
    pub max_rounds: u32,
    #[serde(default)]
    pub rounds_run: u32,
    #[serde(default)]
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomThreadMeta {
    pub id: String,
    pub title: String,
    pub updated_secs: u64,
    #[serde(default)]
    pub preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Room {
    pub id: String,
    pub name: String,
    pub member_bot_ids: Vec<String>,
    #[serde(default)]
    pub lead_bot_id: Option<String>,
    #[serde(default)]
    pub routing_mode: RoomRoutingMode,
    #[serde(default)]
    pub shared_instructions: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_turn_timeout")]
    pub turn_timeout_secs: u64,
    /// Bots currently held via `stop @Bot` or `@everyone stop` (survives restarts).
    #[serde(default)]
    pub held_bots: HashSet<String>,
    /// Messages buffered for held bots until `resume @Bot` or `resume`.
    #[serde(default)]
    pub held_messages: BTreeMap<String, Vec<String>>,
    /// Per-member engine session IDs isolated to this room.
    #[serde(default)]
    pub member_sessions: BTreeMap<String, String>,
    #[serde(default)]
    pub threads: Vec<RoomThreadMeta>,
    #[serde(default = "default_main_tid")]
    pub open_thread_id: String,
    #[serde(default)]
    pub goal_run: Option<GoalRunSpec>,
}

fn default_turn_timeout() -> u64 {
    180
}

fn default_main_tid() -> String {
    "main".into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomEntry {
    pub id: String,
    pub timestamp_secs: u64,
    #[serde(default)]
    pub author_bot_id: Option<String>,
    pub author_name: String,
    pub text: String,
    /// Collapsed `Worked for…` summary so peer bots only read final replies while
    /// the human can expand what happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_summary: Option<String>,
    #[serde(default)]
    pub is_notice: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomChatCommand {
    HoldAll,
    HoldBot(String),
    ResumeAll,
    ResumeBot(String),
}

/// Parses group control chat commands: `@everyone stop`, `stop @Bot`, `resume @Bot`, `resume`.
pub fn parse_room_command(text: &str) -> Option<RoomChatCommand> {
    let t = text.trim();
    let lc = t.to_ascii_lowercase();
    if lc == "@everyone stop" || lc == "stop @everyone" {
        return Some(RoomChatCommand::HoldAll);
    }
    if let Some(rest) = lc.strip_prefix("stop @") {
        let target = t[5 + 1..].trim();
        let _ = rest;
        if !target.is_empty() {
            return Some(RoomChatCommand::HoldBot(target.to_string()));
        }
    }
    if lc == "resume" || lc == "@everyone resume" || lc == "resume @everyone" {
        return Some(RoomChatCommand::ResumeAll);
    }
    if lc.starts_with("resume @") {
        let target = t["resume @".len()..].trim();
        if !target.is_empty() {
            return Some(RoomChatCommand::ResumeBot(target.to_string()));
        }
    }
    None
}

pub fn rooms_dir(store: &Store) -> PathBuf {
    store.root().join("rooms")
}

pub fn room_dir(store: &Store, room_id: &str) -> PathBuf {
    rooms_dir(store).join(sanitize_slug(room_id))
}

pub fn room_json_path(store: &Store, room_id: &str) -> PathBuf {
    room_dir(store, room_id).join("room.json")
}

pub fn room_thread_path(store: &Store, room_id: &str, thread_id: &str) -> PathBuf {
    room_dir(store, room_id).join("threads").join(format!("{}.jsonl", sanitize_slug(thread_id)))
}

pub fn load_rooms(store: &Store) -> Vec<Room> {
    let Ok(entries) = fs::read_dir(rooms_dir(store)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path().join("room.json");
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(room) = serde_json::from_str::<Room>(&raw) {
                out.push(room);
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn load_room(store: &Store, room_id: &str) -> Option<Room> {
    let raw = fs::read_to_string(room_json_path(store, room_id)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_room(store: &Store, room: &Room) -> Result<(), String> {
    let json = serde_json::to_string_pretty(room).map_err(|e| e.to_string())?;
    store.with_lock(|| atomic_write(&room_json_path(store, &room.id), json.as_bytes()))
}

pub fn create_room(
    store: &Store,
    name: &str,
    member_bot_ids: Vec<String>,
    lead_bot_id: Option<String>,
    routing_mode: RoomRoutingMode,
    shared_instructions: String,
    cwd: Option<String>,
) -> Result<Room, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Give the group a name.".into());
    }
    if member_bot_ids.is_empty() {
        return Err("Pick at least one bot member for the group.".into());
    }
    let base_slug = sanitize_slug(clean_name);
    let existing = load_rooms(store);
    let mut id = if base_slug.is_empty() { "group".into() } else { base_slug.clone() };
    let mut n = 2usize;
    while existing.iter().any(|r| r.id == id) {
        id = format!("{base_slug}-{n}");
        n += 1;
    }
    let lead = lead_bot_id
        .filter(|l| member_bot_ids.contains(l))
        .or_else(|| member_bot_ids.first().cloned());
    let now = now_secs();
    let room = Room {
        id,
        name: clean_name.to_string(),
        member_bot_ids,
        lead_bot_id: lead,
        routing_mode,
        shared_instructions,
        cwd,
        turn_timeout_secs: default_turn_timeout(),
        held_bots: HashSet::new(),
        held_messages: BTreeMap::new(),
        member_sessions: BTreeMap::new(),
        threads: vec![RoomThreadMeta {
            id: "main".into(),
            title: "General".into(),
            updated_secs: now,
            preview: String::new(),
        }],
        open_thread_id: "main".into(),
        goal_run: None,
    };
    save_room(store, &room)?;
    Ok(room)
}

pub fn delete_room(store: &Store, room_id: &str) -> Result<(), String> {
    let dir = room_dir(store, room_id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn new_room_thread(store: &Store, room: &mut Room, title: &str) -> Result<String, String> {
    let clean = if title.trim().is_empty() { "New Topic" } else { title.trim() };
    let tid = crate::state::next_id("rt");
    room.threads.push(RoomThreadMeta {
        id: tid.clone(),
        title: clean.to_string(),
        updated_secs: now_secs(),
        preview: String::new(),
    });
    room.open_thread_id = tid.clone();
    save_room(store, room)?;
    Ok(tid)
}

pub fn load_room_entries(store: &Store, room_id: &str, thread_id: &str) -> Vec<RoomEntry> {
    load_entries_from(&room_thread_path(store, room_id, thread_id))
}

fn load_entries_from(path: &Path) -> Vec<RoomEntry> {
    let Ok(f) = fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<RoomEntry>(&l).ok())
        .collect()
}

/// The bulletin: the group's goal and standing
/// instructions, pinned above its conversation and sent with every turn.
/// `who` changed it; the group's thread says so. Empty clears it.
pub fn set_bulletin(store: &Store, room_id: &str, text: &str, who: &str) -> Result<Room, String> {
    let mut room = load_room(store, room_id).ok_or("Group not found.")?;
    let clean = text.trim().to_string();
    if clean == room.shared_instructions.trim() {
        return Ok(room);
    }
    room.shared_instructions = clean.clone();
    let note = if clean.is_empty() { format!("{who} cleared the bulletin.") } else { format!("{who} updated the bulletin.") };
    let entry = RoomEntry {
        id: crate::state::next_id("bul"),
        timestamp_secs: crate::store::now_secs(),
        author_bot_id: None,
        author_name: who.to_string(),
        text: note,
        worked_summary: None,
        is_notice: true,
    };
    append_room_entry(store, &mut room, &entry)?;
    Ok(room)
}

pub fn append_room_entry(store: &Store, room: &mut Room, entry: &RoomEntry) -> Result<(), String> {
    let path = room_thread_path(store, &room.id, &room.open_thread_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| e.to_string())?;
    if let Some(tm) = room.threads.iter_mut().find(|t| t.id == room.open_thread_id) {
        tm.updated_secs = entry.timestamp_secs;
        if !entry.is_notice {
            tm.preview = crate::state::preview_line(&entry.text);
        }
    }
    save_room(store, room)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bulletin_is_pinned_and_its_change_is_told() {
        let dir = std::env::temp_dir().join(format!("kbot-bulletin-{}-{}", std::process::id(), crate::store::now_secs()));
        let store = Store::new(dir.clone());
        let room = create_room(&store, "Launch", vec!["ada".into()], None, RoomRoutingMode::Auto, String::new(), None).unwrap();
        let room = set_bulletin(&store, &room.id, "  Ship by Friday. Ada writes, Bo checks.  ", "Ada").unwrap();
        assert_eq!(room.shared_instructions, "Ship by Friday. Ada writes, Bo checks.");
        let told = |room: &Room| -> Vec<String> {
            load_room_entries(&store, &room.id, &room.open_thread_id).into_iter().filter(|e| e.is_notice).map(|e| e.text).collect()
        };
        assert_eq!(told(&room), ["Ada updated the bulletin."]);
        // The same text again changes nothing; empty clears it.
        set_bulletin(&store, &room.id, "Ship by Friday. Ada writes, Bo checks.", "Bo").unwrap();
        let room = set_bulletin(&store, &room.id, "", "You").unwrap();
        assert!(room.shared_instructions.is_empty());
        assert_eq!(told(&room), ["Ada updated the bulletin.", "You cleared the bulletin."]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
