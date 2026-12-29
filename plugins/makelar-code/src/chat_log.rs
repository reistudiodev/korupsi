//! The conversation's rows in a chat log the editor maps and reads
//! directly (`korupsi_plugin_sdk::chatlog`).
//!
//! Written before every render goes out, so an editor reading the log on
//! that render sees it:
//! - a render from the renderer while a turn runs (a new step, a new reply)
//!   rewrites only the last turn's rows: appending to a conversation can only
//!   change its last turn (the step before loses "last", "Done" joins the
//!   reply above it, the activity line moves), and rebuilding every row of a
//!   long chat for each new step cost tens of ms;
//! - any other render (your actions, the end of a turn, another tab, Focus
//!   View) rewrites every row, keeping the records of unchanged ones;
//! - a patch replaces the rows it touches.

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use korupsi_plugin_sdk::chatlog::{self, ChatLog, ChatRow};

use crate::state::{ItemKind, State};
use crate::view;

static LOG: Mutex<Option<Syncer>> = Mutex::new(None);
/// The editor said it reads the log (`chat_log_reader`): the panel then
/// sends no JSON window, and changes go out as `ui:chatLog`, not patches.
static READER: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Set by the renderer around its renders (`with_tail`).
    static PREFER_TAIL: Cell<bool> = const { Cell::new(false) };
}

pub fn set_reader(active: bool) {
    READER.store(active, Ordering::Relaxed);
}

/// The editor reads the rows from the log.
pub fn reader_active() -> bool {
    READER.load(Ordering::Relaxed) && log().is_some()
}

fn log() -> std::sync::MutexGuard<'static, Option<Syncer>> {
    LOG.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens this process's log (`chat/<pid>.kcl`) in the plugin's data
/// folder, and removes the logs of processes that are gone: one per editor
/// window, so others may be in use.
pub fn init(data_dir: &Path) {
    let dir = data_dir.join("chat");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if stale(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    match ChatLog::create(&dir.join(format!("{}.kcl", std::process::id()))) {
        Ok(created) => *log() = Some(Syncer::new(created)),
        Err(e) => eprintln!("[claude-code] chat log: {e}"),
    }
}

/// A log nobody writes: its process has ended and it's been untouched for
/// ten minutes (a process the sandbox won't let us ask about counts as
/// ended, so the age keeps a live but quiet window's log).
fn stale(path: &Path) -> bool {
    let quiet = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age > Duration::from_secs(600));
    if !quiet {
        return false;
    }
    let pid = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok());
    let alive = pid.is_some_and(|pid| {
        korupsi_plugin_sdk::sys::pid_alive(pid)
    });
    !alive
}

/// Where the editor finds the log, once it's open.
pub fn path() -> Option<String> {
    log().as_ref().map(|l| l.log.path().display().to_string())
}

/// Every row of the conversation, as the panel's chat list draws them.
pub fn rows_for(s: &State) -> Vec<ChatRow> {
    chatlog::rows(view::chat_blocks(s, 0..s.items.len()))
}

/// Runs `render` (the renderer's), letting the log write only the last
/// turn while a turn runs.
pub fn with_tail<T>(render: impl FnOnce() -> T) -> T {
    PREFER_TAIL.with(|tail| tail.set(true));
    let out = render();
    PREFER_TAIL.with(|tail| tail.set(false));
    out
}

/// Writes the rows for a render (see the module's doc).
pub fn sync(s: &State) {
    let mut guard = log();
    let Some(syncer) = guard.as_mut() else { return };
    let written = if PREFER_TAIL.with(Cell::get) && s.running { syncer.tail(s) } else { syncer.full(s) };
    if let Err(e) = written {
        eprintln!("[claude-code] chat log: {e}");
    }
}

/// Whether a write to the log failed and it waits for a whole one (the
/// renderer then tries again soon).
pub fn needs_repair() -> bool {
    log().as_ref().is_some_and(|l| l.log.is_broken())
}

/// Replaces the rows of items `ids`, and the activity line (a patch).
/// Returns the log's path and new `seq` when anything changed. A row the
/// log doesn't have yet (or a failed write) gets the rows written instead,
/// so no change is dropped.
pub fn sync_items<'a>(s: &State, ids: impl IntoIterator<Item = &'a String>, status: bool) -> Option<(String, u64)> {
    let mut guard = log();
    let syncer = guard.as_mut()?;
    syncer.items(s, ids, status).then(|| (syncer.log.path().display().to_string(), syncer.log.seq()))
}

/// Where the last turn began at the last write.
struct Synced {
    /// Which conversation (a tab's state) it was.
    state: usize,
    /// What every row's look depends on (Focus View, times, the workspace).
    looks: u64,
    /// The turn's first item (your message), its id, and its first row.
    turn_item: usize,
    turn_item_id: Option<String>,
    turn_row: usize,
}

/// Writes a conversation into its log, all of it or its last turn.
pub struct Syncer {
    pub log: ChatLog,
    synced: Option<Synced>,
    /// How many writes were of the last turn only, and the rows of the last.
    pub tail_writes: u32,
    pub last_tail_rows: usize,
}

impl Syncer {
    pub fn new(log: ChatLog) -> Syncer {
        Syncer { log, synced: None, tail_writes: 0, last_tail_rows: 0 }
    }

    /// `sync_items`'s work: whether the log changed.
    pub fn items<'a>(&mut self, s: &State, ids: impl IntoIterator<Item = &'a String>, status: bool) -> bool {
        let before = (self.log.seq(), self.log.generation());
        let mut rows: Vec<ChatRow> = ids
            .into_iter()
            .filter_map(|id| s.item(id).map(|i| ChatRow { id: format!("#{id}"), node: view::item(i, s), step: None }))
            .collect();
        if status && s.running {
            rows.push(ChatRow {
                id: format!("#{}", view::STATUS_ROW_ID),
                node: view::status(s).id(view::STATUS_ROW_ID),
                step: None,
            });
        }
        let mut whole = self.log.is_broken();
        for row in &rows {
            if whole {
                break;
            }
            match self.log.replace(row) {
                Ok(true) => {}
                Ok(false) => whole = true,
                Err(e) => {
                    eprintln!("[claude-code] chat log: {e}");
                    whole = true;
                }
            }
        }
        if whole {
            let written = if s.running { self.tail(s) } else { self.full(s) };
            if let Err(e) = written {
                eprintln!("[claude-code] chat log: {e}");
            }
        }
        (self.log.seq(), self.log.generation()) != before
    }

    /// Every row.
    pub fn full(&mut self, s: &State) -> io::Result<()> {
        let rows = rows_for(s);
        self.log.set_rows(&rows)?;
        self.remember(s, rows.len(), None);
        Ok(())
    }

    /// The rows from the last turn written on: what appending can change.
    /// Every row when anything before that turn may have changed.
    pub fn tail(&mut self, s: &State) -> io::Result<()> {
        let Some(synced) = self.synced.as_ref().filter(|x| x.still_holds(s) && !self.log.is_broken()) else { return self.full(s) };
        let (from_item, from_row) = (synced.turn_item, synced.turn_row);
        let rows = chatlog::rows_from(view::chat_blocks(s, from_item..s.items.len()), from_row);
        let total = from_row + rows.len();
        if let Err(e) = self.log.set_tail(from_row, &rows) {
            // The rows before the turn may be wrong too now: all of them.
            eprintln!("[claude-code] chat log: {e}");
            return self.full(s);
        }
        self.tail_writes += 1;
        self.last_tail_rows = rows.len();
        self.remember(s, total, Some((from_item, rows.len())));
        Ok(())
    }

    /// `written`: the item the rows just written began at, and how many:
    /// when the last turn still begins there, they are its rows.
    fn remember(&mut self, s: &State, total_rows: usize, written: Option<(usize, usize)>) {
        let turn_item = last_turn_start(s);
        let turn_rows = match written {
            Some((from, count)) if from == turn_item => count,
            _ => chatlog::rows_from(view::chat_blocks(s, turn_item..s.items.len()), 0).len(),
        };
        self.synced = Some(Synced {
            state: s as *const State as usize,
            looks: looks(s),
            turn_item,
            turn_item_id: s.items.get(turn_item).map(|i| i.id.clone()),
            turn_row: total_rows.saturating_sub(turn_rows),
        });
    }
}

impl Synced {
    /// Nothing before the last turn changed since: the same conversation
    /// with the same looks, and the turn still starts where it did (a
    /// rewind or a cleared chat moves or removes it).
    fn still_holds(&self, s: &State) -> bool {
        self.state == s as *const State as usize
            && self.looks == looks(s)
            && s.items.get(self.turn_item).map(|i| &i.id) == self.turn_item_id.as_ref()
    }
}

/// Your last message: where the last turn begins (0 before any).
fn last_turn_start(s: &State) -> usize {
    s.items.iter().rposition(|i| matches!(i.kind, ItemKind::User { .. })).unwrap_or(0)
}

/// What the look of every row depends on.
fn looks(s: &State) -> u64 {
    let mut hasher = DefaultHasher::new();
    (s.focus_view, s.host_chrome, s.ui.show_timestamps, &s.workspace).hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Event;
    use crate::state::ItemKind;
    use serde_json::json;

    fn turn() -> State {
        let mut s = State::new();
        s.workspace = Some("/private/tmp/ws".into());
        s.begin_turn("Why does the build fail?".into(), Vec::new(), None);
        s.apply(Event::Text("Let me check.".into()));
        s.apply(Event::ToolUse { id: "t1".into(), name: "Bash".into(), input: json!({ "command": "cargo build", "description": "Build" }) });
        s.apply(Event::ToolResult { tool_use_id: "t1".into(), output: "error[E0425]".into(), is_error: false });
        s.apply(Event::Text("Fixed: `x` wasn't defined.".into()));
        s.push(ItemKind::Notice { text: "Done · 2.0s · $0.0100".into(), is_error: false });
        s.running = false;
        s
    }

    /// The rows the editor reads from the log are the rows it draws from
    /// the JSON window when the window holds the whole conversation.
    #[test]
    fn the_log_holds_what_the_window_shows() {
        let s = turn();
        let window = view::chat_blocks(&s, s.chat_range());
        let from_window: Vec<_> = chatlog::rows(window).into_iter().map(|r| (r.id, r.node.to_json(), r.step)).collect();
        let from_log: Vec<_> = rows_for(&s).into_iter().map(|r| (r.id, r.node.to_json(), r.step)).collect();
        assert_eq!(from_log, from_window);
        assert!(from_log.len() >= 4, "{from_log:?}");
    }

    fn syncer(name: &str) -> (Syncer, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("claude-chat-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.kcl");
        (Syncer::new(ChatLog::create(&path).unwrap()), path)
    }

    /// A change to a row the log doesn't hold yet writes the rows, rather
    /// than being dropped (the editor would show the old chat).
    #[test]
    fn a_change_to_a_row_the_log_lacks_still_reaches_it() {
        let (mut syncer, path) = syncer("missing-row");
        let mut s = turn();
        syncer.full(&s).unwrap();
        let rows_before = chatlog::read(&path).unwrap().len();
        s.push(ItemKind::Notice { text: "A late note".into(), is_error: false });
        let id = s.items.last().unwrap().id.clone();
        assert!(syncer.items(&s, [&id], false));
        let read = chatlog::read(&path).unwrap();
        assert!(read.len() > rows_before);
        assert!(read.iter().any(|r| r.node.to_string().contains("A late note")));
    }

    /// How long a full write of a real transcript takes:
    /// `KORUPSI_TRANSCRIPT=<file.jsonl> cargo test --release chat_log_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn chat_log_timing() {
        let path = std::env::var("KORUPSI_TRANSCRIPT").expect("KORUPSI_TRANSCRIPT");
        let (items, _, _) = crate::history::load_session_items(Path::new(&path)).unwrap();
        let mut s = State::new();
        s.workspace = Some("/private/tmp/ws".into());
        s.items = items;
        let dir = std::env::temp_dir().join(format!("claude-chat-timing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = ChatLog::create(&dir.join("t.kcl")).unwrap();
        let start = std::time::Instant::now();
        let rows = rows_for(&s);
        let built = start.elapsed();
        log.set_rows(&rows).unwrap();
        let first = start.elapsed();
        let again = std::time::Instant::now();
        log.set_rows(&rows_for(&s)).unwrap();
        let second = again.elapsed();
        // A step arriving in a running turn: only the last turn is written.
        let mut syncer = Syncer::new(log);
        syncer.full(&s).unwrap();
        s.running = true;
        s.apply(crate::events::Event::ToolUse { id: "timing".into(), name: "Bash".into(), input: serde_json::json!({ "command": "ls" }) });
        let step = std::time::Instant::now();
        syncer.tail(&s).unwrap();
        let tail = step.elapsed();
        let syncer_rows = syncer.last_tail_rows;
        let log = syncer.log;
        let size = std::fs::metadata(dir.join("t.kcl")).unwrap().len();
        println!(
            "CHATLOG {} items, {} rows: build {:?}, first write {:?}, unchanged rewrite {:?}, new step (last turn: {} rows) {:?}, file {} KB",
            s.items.len(), rows.len(), built, first, second, syncer_rows, tail, size / 1024
        );
        drop(log);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The conversation of the macOS `ChatWindowTests` (items 0..n: a user
    /// message every 10th, steps between) as a chat log, before and after
    /// three more items arrive: `chat-300.kcl`, `chat-303.kcl` (the same
    /// file, written on). `KORUPSI_CHATLOG_FIXTURES=<dir> cargo test
    /// chat_log_scroll_fixtures -- --ignored`.
    #[test]
    #[ignore]
    fn chat_log_scroll_fixtures() {
        use korupsi_plugin_sdk::view::{text, timeline, Node};
        fn blocks(n: usize) -> Vec<Node> {
            let item = |i: usize| text(&vec![format!("Item {i}"); 1 + i % 7].join("\n")).id(format!("i{i}"));
            let mut out = Vec::new();
            let mut steps = Vec::new();
            for i in 0..n {
                if i % 10 == 0 {
                    if !steps.is_empty() {
                        out.push(timeline(std::mem::take(&mut steps)));
                    }
                    out.push(item(i));
                } else {
                    steps.push(item(i));
                }
            }
            if !steps.is_empty() {
                out.push(timeline(steps));
            }
            out
        }
        let dir = std::path::PathBuf::from(std::env::var("KORUPSI_CHATLOG_FIXTURES").expect("KORUPSI_CHATLOG_FIXTURES"));
        let path = dir.join("chat-300.kcl");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&chatlog::rows(blocks(300))).unwrap();
        std::fs::copy(&path, dir.join("chat-300.kcl.keep")).unwrap();
        log.set_rows(&chatlog::rows(blocks(303))).unwrap();
        std::fs::rename(&path, dir.join("chat-303.kcl")).unwrap();
        std::fs::rename(dir.join("chat-300.kcl.keep"), &path).unwrap();
    }

    #[test]
    fn once_the_editor_reads_the_log_the_window_isnt_sent() {
        let s = turn();
        let reading = view::chat_scroll(&s, Some("/tmp/x.kcl"), true).to_json();
        assert_eq!(reading["props"]["chatLog"], "/tmp/x.kcl");
        assert!(reading.get("children").is_none(), "no rows in the JSON");
        assert!(reading["props"].get("onReachTop").is_none());
        let not_yet = view::chat_scroll(&s, Some("/tmp/x.kcl"), false).to_json();
        assert_eq!(not_yet["props"]["chatLog"], "/tmp/x.kcl");
        assert!(!not_yet["children"].as_array().unwrap().is_empty(), "the window, for an editor that can't read it");
    }

    #[test]
    fn focus_view_hides_the_same_rows_in_the_log() {
        let mut s = turn();
        s.focus_view = true;
        let ids: Vec<String> = rows_for(&s).into_iter().map(|r| r.id).collect();
        let window: Vec<String> = chatlog::rows(view::chat_blocks(&s, s.chat_range())).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, window);
        assert!(!ids.iter().any(|id| id == "#i2"), "the tool step is folded: {ids:?}");
    }

    #[test]
    fn only_logs_of_ended_processes_are_stale() {
        let dir = std::env::temp_dir().join(format!("claude-chat-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let touch = |name: &str, stamp: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            assert!(std::process::Command::new("/usr/bin/touch").args(["-t", stamp]).arg(&path).status().unwrap().success());
            path
        };
        // No process has pid 3999999999; ours is running.
        assert!(stale(&touch("3999999999.kcl", "202001010000")), "ended long ago");
        assert!(!stale(&touch(&format!("{}.kcl", std::process::id()), "202001010000")), "this process");
        let fresh = dir.join("3999999998.kcl");
        std::fs::write(&fresh, b"x").unwrap();
        assert!(!stale(&fresh), "written in the last ten minutes");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// After every step of a conversation, writing only the last turn gives
    /// the same log as writing everything.
    #[test]
    fn writing_the_last_turn_equals_writing_everything() {
        let dir = std::env::temp_dir().join(format!("claude-chat-tail-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut full = Syncer::new(ChatLog::create(&dir.join("full.kcl")).unwrap());
        let mut tail = Syncer::new(ChatLog::create(&dir.join("tail.kcl")).unwrap());
        let mut s = State::new();
        s.workspace = Some("/private/tmp/ws".into());
        let mut steps = 0;
        let mut fell_back = Vec::new();
        let mut check = |s: &State, what: &str| {
            full.full(s).unwrap();
            let before = tail.tail_writes;
            tail.tail(s).unwrap();
            steps += 1;
            if tail.tail_writes == before {
                fell_back.push(what.to_string());
            }
            let a = chatlog::read(full.log.path()).unwrap();
            let b = chatlog::read(tail.log.path()).unwrap();
            assert_eq!(a, b, "after {what}");
        };
        for turn in 0..4 {
            s.begin_turn(format!("question {turn}"), Vec::new(), None);
            check(&s, "a question");
            s.apply(Event::Text(format!("Looking at {turn}.")));
            check(&s, "a reply");
            for n in 0..3 {
                let id = format!("t{turn}-{n}");
                s.apply(Event::ToolUse { id: id.clone(), name: "Bash".into(), input: json!({ "command": format!("ls {n}") }) });
                check(&s, "a tool");
                s.apply(Event::ToolResult { tool_use_id: id, output: format!("out {n}"), is_error: n == 2 });
                check(&s, "its result");
            }
            s.apply(Event::Text(format!("Done with {turn}.")));
            s.push(ItemKind::Notice { text: "Done · 1.0s · $0.0100".into(), is_error: false });
            s.running = false;
            check(&s, "the end of a turn");
            if turn == 1 {
                s.focus_view = true;
                check(&s, "Focus View on");
            }
            if turn == 2 {
                s.focus_view = false;
                let keep = s.items.len() - 4;
                s.items.truncate(keep);
                check(&s, "a rewind");
            }
        }
        let other = turn();
        check(&other, "another tab");
        // Only what can change rows before the last turn wrote everything.
        assert_eq!(fell_back, ["a question", "Focus View on", "a rewind", "another tab"], "of {steps} steps");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn written_rows_read_back_identical() {
        let dir = std::env::temp_dir().join(format!("claude-chat-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rows.kcl");
        let s = turn();
        let rows = rows_for(&s);
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows).unwrap();
        let read = chatlog::read(&path).unwrap();
        assert_eq!(read.len(), rows.len());
        for (row, back) in rows.iter().zip(read) {
            assert_eq!((back.id, back.node, back.step), (row.id.clone(), row.node.to_json(), row.step));
        }
    }
}
