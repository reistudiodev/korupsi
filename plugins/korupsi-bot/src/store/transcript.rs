//! Per-bot append-only transcript (`transcript.jsonl`) and Korupsi
//! shared-memory `ChatLog` (`chat.kcl`) bridge for fast native scrolling.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use korupsi_plugin_sdk::chatlog::{self, ChatLog};
use korupsi_plugin_sdk::view::Node;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{atomic_write, now_secs, Store};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EntryKind {
    User,
    Assistant,
    Thinking,
    ToolCall,
    Delegation,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DelegationStatus {
    PendingApproval,
    Running,
    Completed,
    Failed,
    Denied,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    pub id: String,
    pub timestamp_secs: u64,
    pub kind: EntryKind,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub tool_input: Option<Value>,
    #[serde(default)]
    pub tool_output: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub delegation_bot_id: Option<String>,
    #[serde(default)]
    pub delegation_bot_name: Option<String>,
    #[serde(default)]
    pub delegation_status: Option<DelegationStatus>,
    /// A message an automation's run posted here (its report, or why it
    /// couldn't finish or was missed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<AutomationMark>,
    /// A change the bot made to its automations, with Undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<ChangeMark>,
    /// The first-reply rescue: the AI said nothing yet (`waiting`), or the
    /// turn ended without a word from it (`over`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rescue: Option<RescueMark>,
    /// Message reactions (`👍`, `👎`, `❤️`, `😂`, `🎉`, `👀`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<String>,
    /// Pinned to the top strip of this thread.
    #[serde(default)]
    pub pinned: bool,
    /// Interactive bot card (`create_options_card`, `show_widget`, `show_html`, `view_data_table`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<InteractiveCard>,
    /// Per-turn token & cost breakdown (`uncached_input`, `cached_input`, `output`, `cost_usd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TurnUsageSummary>,
    /// A Chief of Staff's request to delete this bot (`propose_bot_deletion`):
    /// the person deletes it from the card, through the usual confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_request: Option<String>,
    /// A file the bot handed over (`attach_file`), kept under its folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<super::attachments::FileMark>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum InteractiveCard {
    Options {
        prompt: String,
        options: Vec<String>,
        #[serde(default)]
        chosen: Option<String>,
    },
    Widget {
        title: String,
        fields: Vec<(String, String)>,
    },
    Html {
        title: String,
        body: String,
    },
    DataTable {
        title: String,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        csv_raw: String,
        /// The SQL that made it, when it came from a query.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsageSummary {
    pub uncached_input: u64,
    pub cached_input: u64,
    pub output: u64,
    pub cost_usd: f64,
}

/// Which automation's run a message comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationMark {
    pub routine_id: String,
    pub routine_name: String,
    pub run_id: String,
    pub ran_at: u64,
    /// It ends on a question the person answers in this chat.
    #[serde(default)]
    pub needs_you: bool,
}

/// What the first-reply rescue notice says and offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RescueMark {
    /// The AI the bot waits on ("Claude Code").
    pub ai: String,
    /// While waiting it offers Switch AI and Check AI Setup; once over it is history.
    #[serde(default)]
    pub over: bool,
}

/// A bot's change to its automations: one line with Details and Undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeMark {
    pub change_id: String,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub undone: bool,
}

impl TranscriptEntry {
    pub fn user(id: impl Into<String>, author: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            timestamp_secs: now_secs(),
            kind: EntryKind::User,
            author: author.into(),
            text: text.into(),
            tool_name: None,
            tool_use_id: None,
            tool_input: None,
            tool_output: None,
            is_error: false,
            done: true,
            delegation_bot_id: None,
            delegation_bot_name: None,
            delegation_status: None,
            automation: None,
            change: None,
            reactions: Vec::new(),
            pinned: false,
            card: None,
            usage: None,
            deletion_request: None,
            file: None,
            rescue: None,
        }
    }

    pub fn assistant(id: impl Into<String>, author: impl Into<String>, text: impl Into<String>, done: bool) -> Self {
        Self {
            id: id.into(),
            timestamp_secs: now_secs(),
            kind: EntryKind::Assistant,
            author: author.into(),
            text: text.into(),
            tool_name: None,
            tool_use_id: None,
            tool_input: None,
            tool_output: None,
            is_error: false,
            done,
            delegation_bot_id: None,
            delegation_bot_name: None,
            delegation_status: None,
            automation: None,
            change: None,
            reactions: Vec::new(),
            pinned: false,
            card: None,
            usage: None,
            deletion_request: None,
            file: None,
            rescue: None,
        }
    }

    pub fn notice(id: impl Into<String>, text: impl Into<String>, is_error: bool) -> Self {
        Self {
            id: id.into(),
            timestamp_secs: now_secs(),
            kind: EntryKind::Notice,
            author: String::new(),
            text: text.into(),
            tool_name: None,
            tool_use_id: None,
            tool_input: None,
            tool_output: None,
            is_error,
            done: true,
            delegation_bot_id: None,
            delegation_bot_name: None,
            delegation_status: None,
            automation: None,
            change: None,
            reactions: Vec::new(),
            pinned: false,
            card: None,
            usage: None,
            deletion_request: None,
            file: None,
            rescue: None,
        }
    }
}

pub fn transcript_path(store: &Store, bot_id: &str) -> PathBuf {
    store.bot_dir(bot_id).join("transcript.jsonl")
}

pub fn load_transcript(store: &Store, bot_id: &str) -> Vec<TranscriptEntry> {
    load_from(&transcript_path(store, bot_id))
}

/// The transcript file at `path` (a parked thread's, a run's).
pub fn load_from(path: &Path) -> Vec<TranscriptEntry> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<TranscriptEntry>(&l).ok())
        .collect()
}

pub fn append_entry(store: &Store, bot_id: &str, entry: &TranscriptEntry) -> Result<(), String> {
    append_to(&transcript_path(store, bot_id), entry)
}

/// Appends `entry` to the transcript file at `path` (a parked thread's, a run's).
pub fn append_to(path: &Path, entry: &TranscriptEntry) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let line = serde_json::to_string(entry).map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
    writeln!(file, "{line}").map_err(|e| e.to_string())
}

pub fn rewrite_transcript(store: &Store, bot_id: &str, entries: &[TranscriptEntry]) -> Result<(), String> {
    rewrite_to(&transcript_path(store, bot_id), entries)
}

/// Replaces the transcript file at `path` with `entries`.
pub fn rewrite_to(path: &Path, entries: &[TranscriptEntry]) -> Result<(), String> {
    let mut buf = String::new();
    for entry in entries {
        if let Ok(line) = serde_json::to_string(entry) {
            buf.push_str(&line);
            buf.push('\n');
        }
    }
    atomic_write(path, buf.as_bytes())
}

/// Parses CSV or TSV text into `(headers, rows)`, optionally filtering rows by `query`.
pub fn parse_delimited_table(raw: &str, query: Option<&str>) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = raw.lines().filter(|l| !l.trim().is_empty());
    let Some(first) = lines.next() else {
        return (Vec::new(), Vec::new());
    };
    let delim = if first.contains('\t') && !first.contains(',') { '\t' } else { ',' };
    let split_row = |line: &str| -> Vec<String> {
        line.split(delim).map(|c| c.trim().trim_matches('"').to_string()).collect()
    };
    let headers = split_row(first);
    let q = query.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let rows: Vec<Vec<String>> = lines
        .take(200)
        .map(split_row)
        .filter(|row| match &q {
            Some(term) => row.iter().any(|cell| cell.to_ascii_lowercase().contains(term)),
            None => true,
        })
        .collect();
    (headers, rows)
}

/// Formats a conversation transcript into portable Markdown for export/sharing.
pub fn export_transcript_markdown(bot_name: &str, thread_title: &str, entries: &[TranscriptEntry]) -> String {
    let mut out = format!("# {bot_name} — {thread_title}\n\n");
    for e in entries {
        match e.kind {
            EntryKind::User => out.push_str(&format!("### {}\n\n{}\n\n", if e.author.is_empty() { "You" } else { &e.author }, e.text.trim())),
            EntryKind::Assistant => out.push_str(&format!("### {bot_name}\n\n{}\n\n", e.text.trim())),
            EntryKind::ToolCall => out.push_str(&format!("> Tool `{}`: {}\n\n", e.tool_name.as_deref().unwrap_or("tool"), e.text.trim())),
            EntryKind::Delegation => out.push_str(&format!("> {}\n\n", e.author)),
            EntryKind::Notice => out.push_str(&format!("_Notice: {}_\n\n", e.text.trim())),
            EntryKind::Thinking => {}
        }
        if let Some(f) = &e.file {
            out.push_str(&format!("Attachment: [{}](file://{})\n\n", f.name, f.path));
        }
    }
    out
}

/// Manages the shared-memory `.kcl` chat log file inside the plugin's
/// `dataDirectory` (where Korupsi's host is authorized to mmap read-only).
pub struct BotChatLog {
    log: ChatLog,
    pub path: String,
}

impl BotChatLog {
    pub fn create(plugin_data_dir: &Path) -> Option<Self> {
        let dir = plugin_data_dir.join("chat");
        let _ = fs::create_dir_all(&dir);
        let file = dir.join(format!("kbot-{}.kcl", std::process::id()));
        let log = ChatLog::create(&file).ok()?;
        let path = log.path().to_string_lossy().into_owned();
        Some(Self { log, path })
    }

    pub fn sync_blocks(&mut self, blocks: Vec<Node>) -> Option<u64> {
        let rows = chatlog::rows(blocks);
        self.log.set_rows(&rows).ok()?;
        Some(self.log.seq())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_append_and_reload() {
        let dir = std::env::temp_dir().join(format!("kbot-tx-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let e1 = TranscriptEntry::user("u1", "You", "Hello Chief");
        let e2 = TranscriptEntry::assistant("a1", "Chief of Staff", "Ready to help.", true);
        append_entry(&store, "chief-of-staff", &e1).unwrap();
        append_entry(&store, "chief-of-staff", &e2).unwrap();
        let loaded = load_transcript(&store, "chief-of-staff");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].text, "Hello Chief");
        assert_eq!(loaded[1].text, "Ready to help.");
        let _ = fs::remove_dir_all(dir);
    }
}
