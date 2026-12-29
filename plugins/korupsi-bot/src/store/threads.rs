//! A bot's threads and thread folders:
//! - Separate conversations with one bot (session, working folder, transcript)
//! - Main thread (`main_thread_id`, default target for automation reports)
//! - Thread folders (pure organization; deleting a folder leaves threads intact)
//! - Per-thread model override ("Use <Bot>'s model" / "Switch them too")
//! - Per-thread approval mode override (`trust_override`)
//! - Close / reopen / delete closed conversations & deep chat links

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::roster::{BotConfig, TrustPolicy};
use super::transcript::transcript_path;
use super::{now_secs, sanitize_slug, Store};

/// The title of a thread nothing was said in yet.
pub const UNTITLED: &str = "New Thread";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadFolder {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMeta {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub created_secs: u64,
    #[serde(default)]
    pub updated_secs: u64,
    /// While the thread isn't open: its engine session, folder and preview.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub pinned: bool,
    /// Optional folder grouping under this bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Closed threads fold under "closed threads" and reopen on new activity.
    #[serde(default)]
    pub closed: bool,
    /// Optional thread-specific model override (`None` follows the bot's model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    /// Optional thread-specific permission policy override (`None` follows the bot's trust).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_override: Option<TrustPolicy>,
    /// A thread Korupsi Bot runs for itself (an automatic skill review): kept out
    /// of every list, and deleted when it's done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Automation reports posted here that its engine session hasn't read:
    /// they reach it with the next message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_context: Vec<String>,
    /// True once the user explicitly renamed this thread (AI auto-title must not overwrite it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_custom: bool,
    /// True once an AI-generated title has been attempted/applied for this thread.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_ai_generated: bool,
    /// Optional unix timestamp until which this thread is snoozed (folded out of the active list).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_secs: Option<u64>,
}

pub fn parked_path(store: &Store, bot_id: &str, thread_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("threads").join(format!("{thread_id}.jsonl"))
}

/// A bot from before threads gets its one conversation as the open thread.
pub fn ensure_threads(bot: &mut BotConfig) {
    if bot.thread_id.is_empty() {
        bot.thread_id = "main".into();
    }
    if !bot.threads.iter().any(|t| t.id == bot.thread_id) {
        let title = if bot.last_preview.trim().is_empty() {
            UNTITLED.to_string()
        } else {
            title_from(&bot.last_preview)
        };
        bot.threads.push(ThreadMeta {
            id: bot.thread_id.clone(),
            title,
            created_secs: bot.last_activity_secs,
            updated_secs: bot.last_activity_secs,
            session_id: None,
            cwd: None,
            preview: String::new(),
            pinned: false,
            folder_id: None,
            closed: false,
            model_override: None,
            trust_override: None,
            pending_context: Vec::new(),
            hidden: false,
            title_custom: false,
            title_ai_generated: false,
            snoozed_until_secs: None,
        });
    }
}

/// The bot's designated main thread: `bot.main_thread_id` when it still exists,
/// else `"main"` if present, else the oldest thread, else the open thread.
pub fn main_thread_id(bot: &BotConfig) -> &str {
    if let Some(mid) = bot.main_thread_id.as_deref() {
        if bot.threads.iter().any(|t| t.id == mid) {
            return mid;
        }
    }
    if bot.threads.iter().any(|t| t.id == "main") {
        return "main";
    }
    bot.threads
        .iter()
        .min_by_key(|t| t.created_secs)
        .map(|t| t.id.as_str())
        .unwrap_or(&bot.thread_id)
}

pub fn set_main_thread(bot: &mut BotConfig, thread_id: &str) -> Result<(), String> {
    ensure_threads(bot);
    if !bot.threads.iter().any(|t| t.id == thread_id) {
        return Err("No such thread.".into());
    }
    bot.main_thread_id = Some(thread_id.to_string());
    Ok(())
}

/// A thread's title from its first message: its first line, cut short.
pub fn title_from(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(UNTITLED);
    let mut title: String = line.chars().take(48).collect();
    if line.chars().count() > 48 {
        title = format!("{}…", title.trim_end());
    }
    title
}

pub fn rename_thread(bot: &mut BotConfig, thread_id: &str, new_title: &str) -> Result<(), String> {
    let clean = new_title.trim();
    if clean.is_empty() {
        return Err("Thread title cannot be empty.".into());
    }
    ensure_threads(bot);
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.title = clean.chars().take(80).collect();
    t.title_custom = true;
    t.updated_secs = now_secs();
    Ok(())
}

/// Cleans an AI-generated thread title to at most 6 words / 60 chars, stripping
/// surrounding quotes, markdown markers, and trailing punctuation.
pub fn sanitize_ai_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let stripped = line
        .trim_matches(['"', '\'', '`', '*', '_', '#', '“', '”'])
        .trim()
        .trim_end_matches(['.', '!', ':', ';'])
        .trim();
    if stripped.is_empty() {
        return None;
    }
    let words: Vec<&str> = stripped.split_whitespace().take(6).collect();
    let joined = words.join(" ");
    let clipped: String = joined.chars().take(60).collect();
    let clipped = clipped.trim().to_string();
    (!clipped.is_empty()).then_some(clipped)
}

/// Applies an AI-generated title to `thread_id` unless the user already renamed it.
/// Returns `true` when the title changed.
pub fn apply_ai_title(bot: &mut BotConfig, thread_id: &str, raw: &str) -> bool {
    let Some(clean) = sanitize_ai_title(raw) else {
        return false;
    };
    ensure_threads(bot);
    let Some(t) = bot.threads.iter_mut().find(|t| t.id == thread_id) else {
        return false;
    };
    if t.title_custom {
        return false;
    }
    t.title_ai_generated = true;
    if t.title == clean {
        return false;
    }
    t.title = clean;
    true
}

/// Names the open thread after `text` if it has no name yet, reopens it if it
/// was closed or snoozed, and marks it as just used.
pub fn touch_open_thread(bot: &mut BotConfig, text: &str) {
    ensure_threads(bot);
    let id = bot.thread_id.clone();
    if let Some(t) = bot.threads.iter_mut().find(|t| t.id == id) {
        if t.title == UNTITLED && !text.trim().is_empty() {
            t.title = title_from(text);
        }
        t.closed = false;
        t.snoozed_until_secs = None;
        t.updated_secs = now_secs();
    }
}

pub fn set_closed(bot: &mut BotConfig, thread_id: &str, closed: bool) -> Result<(), String> {
    ensure_threads(bot);
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.closed = closed;
    if closed {
        t.updated_secs = now_secs();
    }
    Ok(())
}

/// Snoozes a thread until `until_secs` (or unsnoozes it when `None`).
pub fn snooze_thread(bot: &mut BotConfig, thread_id: &str, until_secs: Option<u64>) -> Result<(), String> {
    ensure_threads(bot);
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.snoozed_until_secs = until_secs;
    Ok(())
}

/// True while `t` is snoozed past `now`.
pub fn is_snoozed(t: &ThreadMeta, now: u64) -> bool {
    t.snoozed_until_secs.is_some_and(|u| u > now)
}

/// Automatically removes closed non-open threads older than `retention_days`.
/// Never deletes the main thread or pinned threads.
pub fn purge_expired_closed_threads(store: &Store, bot: &mut BotConfig, retention_days: u32, now: u64) -> usize {
    if retention_days == 0 {
        return 0;
    }
    ensure_threads(bot);
    let max_age = u64::from(retention_days) * 86_400;
    let open = bot.thread_id.clone();
    let main = main_thread_id(bot).to_string();
    let mut removed = 0usize;
    let mut kept = Vec::with_capacity(bot.threads.len());
    for t in bot.threads.drain(..) {
        let expired = t.closed
            && !t.pinned
            && t.id != open
            && t.id != main
            && now.saturating_sub(t.updated_secs) >= max_age;
        if expired {
            let _ = fs::remove_file(parked_path(store, &bot.id, &t.id));
            let _ = fs::remove_dir_all(scratch_dir(store, &bot.id, &t.id));
            removed += 1;
        } else {
            kept.push(t);
        }
    }
    bot.threads = kept;
    removed
}

/// Deletes all closed non-open threads and their parked transcripts ("Delete closed conversations").
pub fn delete_closed_threads(store: &Store, bot: &mut BotConfig) -> usize {
    ensure_threads(bot);
    let open = bot.thread_id.clone();
    let main = main_thread_id(bot).to_string();
    let mut removed = 0usize;
    let mut kept = Vec::with_capacity(bot.threads.len());
    for t in bot.threads.drain(..) {
        if t.closed && t.id != open && t.id != main {
            let _ = fs::remove_file(parked_path(store, &bot.id, &t.id));
            removed += 1;
        } else {
            kept.push(t);
        }
    }
    bot.threads = kept;
    removed
}

pub fn create_folder(bot: &mut BotConfig, name: &str) -> Result<String, String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err("Folder name cannot be empty.".into());
    }
    if bot.thread_folders.iter().any(|f| f.name.eq_ignore_ascii_case(clean)) {
        return Err(format!("Folder “{clean}” already exists."));
    }
    let base = format!("fld-{}", sanitize_slug(clean));
    let mut id = base.clone();
    let mut n = 2usize;
    while bot.thread_folders.iter().any(|f| f.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    bot.thread_folders.push(ThreadFolder { id: id.clone(), name: clean.to_string() });
    Ok(id)
}

pub fn rename_folder(bot: &mut BotConfig, folder_id: &str, new_name: &str) -> Result<(), String> {
    let clean = new_name.trim();
    if clean.is_empty() {
        return Err("Folder name cannot be empty.".into());
    }
    let f = bot.thread_folders.iter_mut().find(|f| f.id == folder_id).ok_or("No such folder.")?;
    f.name = clean.to_string();
    Ok(())
}

/// Removes a thread folder while leaving all of its conversations intact and ungrouped.
pub fn delete_folder(bot: &mut BotConfig, folder_id: &str) {
    bot.thread_folders.retain(|f| f.id != folder_id);
    for t in &mut bot.threads {
        if t.folder_id.as_deref() == Some(folder_id) {
            t.folder_id = None;
        }
    }
}

pub fn move_to_folder(bot: &mut BotConfig, thread_id: &str, folder_id: Option<&str>) -> Result<(), String> {
    ensure_threads(bot);
    let clean_folder = folder_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some(fid) = clean_folder {
        if !bot.thread_folders.iter().any(|f| f.id == fid) {
            return Err("No such thread folder.".into());
        }
    }
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.folder_id = clean_folder.map(str::to_string);
    Ok(())
}

/// Sets or clears (`None` = "Use <Bot>'s model") a thread's model override.
pub fn set_thread_model(bot: &mut BotConfig, thread_id: &str, model: Option<&str>) -> Result<(), String> {
    ensure_threads(bot);
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.model_override = model.map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
    Ok(())
}

/// Resets every thread's custom model back onto the bot's model ("Switch them too").
pub fn reset_all_thread_models(bot: &mut BotConfig) -> usize {
    let mut count = 0usize;
    for t in &mut bot.threads {
        if t.model_override.take().is_some() {
            count += 1;
        }
    }
    count
}

pub fn count_custom_model_threads(bot: &BotConfig) -> usize {
    bot.threads.iter().filter(|t| t.model_override.is_some()).count()
}

pub fn effective_open_thread_model(bot: &BotConfig) -> &str {
    bot.threads
        .iter()
        .find(|t| t.id == bot.thread_id)
        .and_then(|t| t.model_override.as_deref())
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(&bot.model)
}

pub fn set_thread_trust(bot: &mut BotConfig, thread_id: &str, trust: Option<TrustPolicy>) -> Result<(), String> {
    ensure_threads(bot);
    let t = bot.threads.iter_mut().find(|t| t.id == thread_id).ok_or("No such thread.")?;
    t.trust_override = trust;
    Ok(())
}

pub fn effective_open_thread_trust(bot: &BotConfig) -> TrustPolicy {
    bot.threads
        .iter()
        .find(|t| t.id == bot.thread_id)
        .and_then(|t| t.trust_override)
        .unwrap_or(bot.trust)
}

/// The link that opens one chat from outside the app
/// (`korupsi://korupsi-bot/<bot>/<thread>`); the host hands what follows
/// `korupsi://korupsi-bot/` back as `open_link:<rest>` (`parse_chat_link`).
pub fn chat_link(bot_id: &str, thread_id: &str) -> String {
    format!("korupsi://korupsi-bot/{}/{}", link_escape(bot_id), link_escape(thread_id))
}

/// The bot and (when named) thread of a link's path, `<bot>[/<thread>]`;
/// a query or fragment is ignored. None when it names no bot.
pub fn parse_chat_link(rest: &str) -> Option<(String, Option<String>)> {
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = path.split('/').filter(|p| !p.is_empty()).map(link_unescape);
    let bot = parts.next()?;
    Some((bot, parts.next()))
}

/// Percent-encodes everything but the characters ids are made of.
fn link_escape(id: &str) -> String {
    id.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

fn link_unescape(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| part.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Saves the open thread's live fields into its entry and moves its
/// transcript aside.
fn park(store: &Store, bot: &mut BotConfig) -> Result<(), String> {
    ensure_threads(bot);
    let id = bot.thread_id.clone();
    if let Some(t) = bot.threads.iter_mut().find(|t| t.id == id) {
        t.session_id = bot.session_id.clone();
        t.cwd = bot.cwd.clone();
        t.preview = bot.last_preview.clone();
    }
    let live = transcript_path(store, &bot.id);
    if live.exists() {
        let parked = parked_path(store, &bot.id, &id);
        if let Some(dir) = parked.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::rename(&live, &parked).map_err(|e| format!("Couldn't put the thread away: {e}"))?;
    }
    Ok(())
}

/// Makes `thread_id` (an entry of `bot.threads`) the open thread.
fn unpark(store: &Store, bot: &mut BotConfig, thread_id: &str) -> Result<(), String> {
    let t = bot.threads.iter().find(|t| t.id == thread_id).cloned().ok_or("No such thread.")?;
    let parked = parked_path(store, &bot.id, thread_id);
    if parked.exists() {
        fs::rename(&parked, transcript_path(store, &bot.id)).map_err(|e| format!("Couldn't open the thread: {e}"))?;
    }
    bot.thread_id = t.id;
    bot.session_id = t.session_id;
    bot.cwd = t.cwd;
    bot.last_preview = t.preview;
    Ok(())
}

fn new_id(bot: &BotConfig) -> String {
    let base = format!("t{}", now_secs());
    let mut id = base.clone();
    let mut n = 2;
    while bot.threads.iter().any(|t| t.id == id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Opens a new, empty thread working in `cwd` (else where the open one
/// works); the open one is kept. Returns its id.
/// Where thread `thread_id` of bot `bot_id` works when nobody chose a folder
/// for it: threads working
/// at once then don't write over each other's files.
pub fn scratch_dir(store: &Store, bot_id: &str, thread_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("threads").join(thread_id).join("work")
}

/// Whether `cwd` is one of `bot_id`'s threads' own folders (not a folder
/// someone chose): a new thread doesn't inherit it.
pub fn is_scratch(store: &Store, bot_id: &str, cwd: &str) -> bool {
    Path::new(cwd).starts_with(store.bot_dir(bot_id).join("threads"))
}

/// The folder a new thread works in: `chosen`, else the bot's own working
/// folder, else a folder of its own (made now).
pub fn new_thread_cwd(store: &Store, bot: &BotConfig, thread_id: &str, chosen: Option<String>) -> Option<String> {
    let chosen = chosen
        .or_else(|| bot.cwd.clone().filter(|c| !is_scratch(store, &bot.id, c)))
        .filter(|c| !c.trim().is_empty());
    if chosen.is_some() {
        return chosen;
    }
    let dir = scratch_dir(store, &bot.id, thread_id);
    fs::create_dir_all(&dir).ok()?;
    Some(dir.to_string_lossy().into_owned())
}

pub fn new_thread(store: &Store, bot: &mut BotConfig, cwd: Option<String>) -> Result<String, String> {
    park(store, bot)?;
    let id = new_id(bot);
    let cwd = new_thread_cwd(store, bot, &id, cwd);
    let now = now_secs();
    bot.threads.push(ThreadMeta {
        id: id.clone(),
        title: UNTITLED.into(),
        created_secs: now,
        updated_secs: now,
        session_id: None,
        cwd,
        preview: String::new(),
        pinned: false,
        folder_id: None,
        closed: false,
        model_override: None,
        trust_override: None,
        pending_context: Vec::new(),
        hidden: false,
        title_custom: false,
        title_ai_generated: false,
        snoozed_until_secs: None,
    });
    unpark(store, bot, &id)?;
    Ok(id)
}

/// Opens `thread_id`, putting the open thread away.
pub fn switch_thread(store: &Store, bot: &mut BotConfig, thread_id: &str) -> Result<(), String> {
    if bot.thread_id == thread_id {
        return Ok(());
    }
    if !bot.threads.iter().any(|t| t.id == thread_id) {
        return Err("No such thread.".into());
    }
    park(store, bot)?;
    unpark(store, bot, thread_id)
}

/// Deletes a thread and its messages. Deleting the open thread opens the
/// most recent other one, or a new empty one when it was the last.
pub fn delete_thread(store: &Store, bot: &mut BotConfig, thread_id: &str) -> Result<(), String> {
    ensure_threads(bot);
    if bot.main_thread_id.as_deref() == Some(thread_id) {
        bot.main_thread_id = None;
    }
    // Its own folder goes with it (a folder someone chose stays). Only a
    // thread it has: the id names a folder.
    if bot.threads.iter().any(|t| t.id == thread_id) && !thread_id.contains(['/', '\\', '.']) {
        let _ = fs::remove_dir_all(store.bot_dir(&bot.id).join("threads").join(thread_id));
    }
    if bot.thread_id != thread_id {
        let _ = fs::remove_file(parked_path(store, &bot.id, thread_id));
        bot.threads.retain(|t| t.id != thread_id);
        return Ok(());
    }
    let _ = fs::remove_file(transcript_path(store, &bot.id));
    let cwd = bot.cwd.clone();
    bot.threads.retain(|t| t.id != thread_id);
    bot.session_id = None;
    bot.last_preview.clear();
    match newest(bot).map(|t| t.id.clone()) {
        Some(next) => unpark(store, bot, &next),
        None => {
            bot.thread_id = new_id(bot);
            bot.cwd = cwd;
            ensure_threads(bot);
            Ok(())
        }
    }
}

/// Deletes every thread; one new empty thread is left open.
pub fn delete_all_threads(store: &Store, bot: &mut BotConfig) -> Result<(), String> {
    let _ = fs::remove_dir_all(store.bot_dir(&bot.id).join("threads"));
    let _ = fs::remove_file(transcript_path(store, &bot.id));
    bot.threads.clear();
    bot.main_thread_id = None;
    bot.session_id = None;
    bot.last_preview.clear();
    bot.thread_id = new_id(bot);
    ensure_threads(bot);
    Ok(())
}

/// The file `thread_id` of `bot` keeps its messages in: the open thread's
/// `transcript.jsonl`, or its parked file.
pub fn thread_path(store: &Store, bot: &BotConfig, thread_id: &str) -> PathBuf {
    if bot.thread_id == thread_id {
        transcript_path(store, &bot.id)
    } else {
        parked_path(store, &bot.id, thread_id)
    }
}

/// `thread_id` when `bot` has it, else its main thread (`main_thread_id`):
/// where automation reports and messages without an explicit thread go.
pub fn existing_or_open(bot: &BotConfig, thread_id: Option<&str>) -> String {
    thread_id
        .filter(|id| bot.threads.iter().any(|t| t.id == *id))
        .unwrap_or_else(|| main_thread_id(bot))
        .to_string()
}

/// Takes the reports the open thread's session hasn't read.
pub fn take_pending_context(bot: &mut BotConfig) -> Vec<String> {
    let open = bot.thread_id.clone();
    bot.threads.iter_mut().find(|t| t.id == open).map(|t| std::mem::take(&mut t.pending_context)).unwrap_or_default()
}

pub fn toggle_pin(bot: &mut BotConfig, thread_id: &str) {
    if let Some(t) = bot.threads.iter_mut().find(|t| t.id == thread_id) {
        t.pinned = !t.pinned;
    }
}

fn newest(bot: &BotConfig) -> Option<&ThreadMeta> {
    bot.threads.iter().filter(|t| !t.hidden).max_by_key(|t| (t.updated_secs, t.created_secs))
}

/// The threads to list: non-closed first, pinned first, then most recently used.
pub fn ordered(bot: &BotConfig) -> Vec<&ThreadMeta> {
    let mut all: Vec<&ThreadMeta> = bot.threads.iter().filter(|t| !t.hidden).collect();
    all.sort_by(|a, b| {
        a.closed
            .cmp(&b.closed)
            .then(b.pinned.cmp(&a.pinned))
            .then(b.updated_secs.cmp(&a.updated_secs))
            .then(b.created_secs.cmp(&a.created_secs))
    });
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::transcript::{append_entry, load_transcript, TranscriptEntry};

    fn bot() -> BotConfig {
        serde_json::from_value(serde_json::json!({ "id": "b", "name": "B" })).unwrap()
    }

    #[test]
    fn chat_links_round_trip() {
        let link = chat_link("bolt", "t1700000000-2");
        assert_eq!(link, "korupsi://korupsi-bot/bolt/t1700000000-2");
        let rest = link.strip_prefix("korupsi://korupsi-bot/").unwrap();
        assert_eq!(parse_chat_link(rest), Some(("bolt".into(), Some("t1700000000-2".into()))));
        // Odd ids survive; a bot link names no thread; a query is ignored.
        let odd = chat_link("ada lovelace/1", "t%1");
        assert_eq!(parse_chat_link(odd.strip_prefix("korupsi://korupsi-bot/").unwrap()), Some(("ada lovelace/1".into(), Some("t%1".into()))));
        assert_eq!(parse_chat_link("bolt/?from=dash"), Some(("bolt".into(), None)));
        assert_eq!(parse_chat_link(""), None);
    }

    #[test]
    fn threads_keep_their_own_messages_session_and_folder() {
        let dir = std::env::temp_dir().join(format!("kbot-threads-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut b = bot();
        b.session_id = Some("s1".into());
        b.cwd = Some("/one".into());
        append_entry(&store, "b", &TranscriptEntry::user("1", "You", "first thread")).unwrap();
        touch_open_thread(&mut b, "Fix the login bug\nmore");
        assert_eq!(b.threads[0].title, "Fix the login bug");

        let second = new_thread(&store, &mut b, Some("/two".into())).unwrap();
        assert_eq!((b.session_id.as_deref(), b.cwd.as_deref()), (None, Some("/two")));
        assert!(load_transcript(&store, "b").is_empty(), "a new thread starts empty");
        append_entry(&store, "b", &TranscriptEntry::user("2", "You", "second thread")).unwrap();
        b.session_id = Some("s2".into());

        switch_thread(&store, &mut b, "main").unwrap();
        assert_eq!((b.session_id.as_deref(), b.cwd.as_deref()), (Some("s1"), Some("/one")));
        assert_eq!(load_transcript(&store, "b")[0].text, "first thread");

        switch_thread(&store, &mut b, &second).unwrap();
        assert_eq!(b.session_id.as_deref(), Some("s2"));
        assert_eq!(load_transcript(&store, "b")[0].text, "second thread");

        // Deleting the open thread opens the other one.
        delete_thread(&store, &mut b, &second).unwrap();
        assert_eq!(b.thread_id, "main");
        assert_eq!(load_transcript(&store, "b")[0].text, "first thread");
        assert_eq!(b.threads.len(), 1);

        delete_all_threads(&store, &mut b).unwrap();
        assert_eq!(b.threads.len(), 1);
        assert_eq!(b.threads[0].title, UNTITLED);
        assert!(b.session_id.is_none() && load_transcript(&store, "b").is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn folders_main_thread_close_and_model_overrides_behave_safely() {
        let dir = std::env::temp_dir().join(format!("kbot-tfld-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut b = bot();
        ensure_threads(&mut b);
        let t2 = new_thread(&store, &mut b, None).unwrap();

        let fid = create_folder(&mut b, "Email").unwrap();
        move_to_folder(&mut b, &t2, Some(&fid)).unwrap();
        assert_eq!(b.threads.iter().find(|t| t.id == t2).unwrap().folder_id.as_deref(), Some(fid.as_str()));

        // Deleting a folder leaves its conversations ungrouped (never deleted).
        delete_folder(&mut b, &fid);
        assert!(b.threads.iter().find(|t| t.id == t2).unwrap().folder_id.is_none());
        assert_eq!(b.threads.len(), 2);

        // Main thread & model overrides.
        set_main_thread(&mut b, &t2).unwrap();
        assert_eq!(main_thread_id(&b), t2);
        set_thread_model(&mut b, &t2, Some("claude-opus-4-6")).unwrap();
        assert_eq!(effective_open_thread_model(&b), "claude-opus-4-6");
        assert_eq!(reset_all_thread_models(&mut b), 1);
        assert_eq!(effective_open_thread_model(&b), "default");

        // Closing "main" (which is parked while t2 is open) allows delete_closed_threads to clean it.
        set_closed(&mut b, "main", true).unwrap();
        assert_eq!(delete_closed_threads(&store, &mut b), 1);
        assert_eq!(b.threads.len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_new_thread_without_a_chosen_folder_works_in_its_own() {
        let dir = std::env::temp_dir().join(format!("kbot-tscratch-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut b = bot();
        ensure_threads(&mut b);
        let t2 = new_thread(&store, &mut b, None).unwrap();
        let own2 = scratch_dir(&store, "b", &t2);
        assert_eq!(b.cwd.as_deref(), Some(own2.to_str().unwrap()));
        assert!(own2.is_dir());
        // The next one doesn't inherit t2's folder: it gets its own.
        let t3 = new_thread(&store, &mut b, None).unwrap();
        assert_eq!(b.cwd.as_deref(), Some(scratch_dir(&store, "b", &t3).to_str().unwrap()));
        // A chosen folder is kept, and new threads after it inherit it.
        let t4 = new_thread(&store, &mut b, Some("/chosen".into())).unwrap();
        assert_eq!(b.cwd.as_deref(), Some("/chosen"));
        new_thread(&store, &mut b, None).unwrap();
        assert_eq!(b.cwd.as_deref(), Some("/chosen"));
        assert!(!scratch_dir(&store, "b", &t4).exists());
        // Deleting a thread takes its own folder; a made-up id deletes nothing.
        delete_thread(&store, &mut b, &t2).unwrap();
        assert!(!own2.exists());
        assert!(scratch_dir(&store, "b", &t3).is_dir());
        let _ = delete_thread(&store, &mut b, "../../x");
        assert!(store.bot_dir("b").join("threads").is_dir());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn long_first_lines_make_short_titles() {
        assert_eq!(title_from(&"x".repeat(60)).chars().count(), 49);
        assert_eq!(title_from("\n\n  hi  \n"), "hi");
    }

    #[test]
    fn ai_title_sanitizes_and_respects_manual_rename() {
        assert_eq!(
            sanitize_ai_title("  \"Fix Rust build error in CI pipeline now\"  "),
            Some("Fix Rust build error in CI".into())
        );
        assert_eq!(sanitize_ai_title("**Release notes summary.**\nextra line"), Some("Release notes summary".into()));
        assert_eq!(sanitize_ai_title("   \"\"   "), None);

        let mut b = bot();
        ensure_threads(&mut b);
        let main_id = b.thread_id.clone();
        assert!(apply_ai_title(&mut b, &main_id, "Refactor auth middleware."));
        assert_eq!(b.threads[0].title, "Refactor auth middleware");
        assert!(b.threads[0].title_ai_generated);

        // User rename sets `title_custom` and blocks later AI overwrites.
        rename_thread(&mut b, &main_id, "My Custom Name").unwrap();
        assert!(b.threads[0].title_custom);
        assert!(!apply_ai_title(&mut b, &main_id, "Ignored AI Title"));
        assert_eq!(b.threads[0].title, "My Custom Name");
    }

    #[test]
    fn snooze_and_retention_never_delete_main_or_pinned_threads() {
        let dir = std::env::temp_dir().join(format!("kbot-tret-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let mut b = bot();
        ensure_threads(&mut b);
        let main_id = b.thread_id.clone();

        let t_old_closed = new_thread(&store, &mut b, None).unwrap();
        let t_pinned_closed = new_thread(&store, &mut b, None).unwrap();
        let t_recent_closed = new_thread(&store, &mut b, None).unwrap();
        let t_open = new_thread(&store, &mut b, None).unwrap();

        let now = 2_000_000u64;
        let old_ts = now - 10 * 86_400;
        let recent_ts = now - 2 * 86_400;

        // Snooze active thread and verify wake / touch clears snooze.
        snooze_thread(&mut b, &t_open, Some(now + 3_600)).unwrap();
        assert!(is_snoozed(b.threads.iter().find(|t| t.id == t_open).unwrap(), now));
        assert!(!is_snoozed(b.threads.iter().find(|t| t.id == t_open).unwrap(), now + 3_601));
        touch_open_thread(&mut b, "hello");
        assert!(!is_snoozed(b.threads.iter().find(|t| t.id == t_open).unwrap(), now));

        for t in &mut b.threads {
            if t.id == t_old_closed {
                t.closed = true;
                t.updated_secs = old_ts;
            } else if t.id == t_pinned_closed {
                t.closed = true;
                t.pinned = true;
                t.updated_secs = old_ts;
            } else if t.id == t_recent_closed {
                t.closed = true;
                t.updated_secs = recent_ts;
            } else if t.id == main_id {
                t.closed = true;
                t.updated_secs = old_ts;
            }
        }

        // Retention disabled (0) removes nothing.
        assert_eq!(purge_expired_closed_threads(&store, &mut b, 0, now), 0);
        // 7-day retention removes only `t_old_closed` — keeping main, pinned, recent, and open.
        assert_eq!(purge_expired_closed_threads(&store, &mut b, 7, now), 1);
        assert!(!b.threads.iter().any(|t| t.id == t_old_closed));
        assert!(b.threads.iter().any(|t| t.id == main_id));
        assert!(b.threads.iter().any(|t| t.id == t_pinned_closed));
        assert!(b.threads.iter().any(|t| t.id == t_recent_closed));
        assert!(b.threads.iter().any(|t| t.id == t_open));
        let _ = fs::remove_dir_all(dir);
    }
}
