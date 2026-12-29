//! Reads a plugin's chat log (`korupsi_plugin_sdk::chatlog`):
//! every row of the conversation is in a file the plugin writes and this
//! maps read-only, so the chat needs no JSON window, no pages, and only
//! the rows that changed are decoded and laid out again.
//!
//! Nothing in the file is trusted: the shared reader checks every offset
//! and length, a row that doesn't decode is skipped, and only files under
//! the plugins' data folders are opened.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use korupsi_plugin_sdk::chatlog::{self, Snapshot};
use memmap2::Mmap;
use serde_json::{Map, Value};

use crate::plugin_view::{self, Row};

/// Where plugins' data folders are (plugin-host's `paths::data_root`).
fn data_root() -> PathBuf {
    korupsi_plugin_sdk::dirs::data_root().unwrap_or_default().join("plugin-data")
}

/// An open log: its file mapped read-only.
struct Reader {
    path: PathBuf,
    file: File,
    /// The file mapped. Windows lets nothing rename over a mapped file,
    /// which the plugin does when it rewrites the log: there it's mapped
    /// only while being read (`release`), elsewhere all along.
    map: Option<Mmap>,
    generation: u32,
    seq: u64,
    /// Each record's rows as drawn, by record offset: a record is never
    /// overwritten, so its offset names its content (within a generation).
    /// Stored behind `Rc` so returning the body doesn't deep-clone every
    /// unchanged row's strings/items on every streaming tick.
    rows: HashMap<u64, Vec<Rc<Row>>>,
    /// What the cached rows were laid out with: open disclosures and "Show
    /// all"s change how a row looks.
    expanded: HashSet<String>,
    /// Cached last returned body when `seq` and `expanded` didn't change.
    cached_rows: Option<Vec<Rc<Row>>>,
}

impl Reader {
    /// Nil when `path` isn't a file under the plugins' data folders
    /// (resolved, so a link can't point out of them) or can't be mapped.
    fn open(path: &Path, root: &Path) -> Option<Reader> {
        let resolved = korupsi_plugin_sdk::dirs::canonicalize(path).ok()?;
        let root = korupsi_plugin_sdk::dirs::canonicalize(root).ok()?;
        if !resolved.starts_with(&root) || resolved == root {
            return None;
        }
        let file = File::open(&resolved).ok()?;
        let mut reader = Reader { path: resolved, file, map: None, generation: 0, seq: u64::MAX, rows: HashMap::new(), expanded: HashSet::new(), cached_rows: None };
        reader.mapped()?;
        Some(reader)
    }

    /// The file mapped, again when it grew or was let go.
    fn mapped(&mut self) -> Option<&Mmap> {
        let len = self.file.metadata().ok()?.len() as usize;
        if self.map.as_ref().is_none_or(|m| m.len() != len) {
            // SAFETY: mapped read-only; the plugin only appends records and
            // swaps the index under a seqlock, and every read is bounds-checked.
            self.map = Some(unsafe { Mmap::map(&self.file) }.ok()?);
        }
        self.map.as_ref()
    }

    /// Done reading for now: on Windows the mapping goes (see `map`).
    fn release(&mut self) {
        if cfg!(windows) {
            self.map = None;
        }
    }

    /// The path names another file than the one open: the plugin replaced
    /// the log but couldn't mark the old one (`superseded`), e.g. on a full
    /// disk.
    fn replaced(&self) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match (std::fs::metadata(&self.path), self.file.metadata()) {
                (Ok(at_path), Ok(open)) => (at_path.dev(), at_path.ino()) != (open.dev(), open.ino()),
                _ => false,
            }
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// The index now: the file mapped again when it grew, opened again
    /// when the plugin replaced it, retried while it's being written.
    fn snapshot(&mut self) -> Option<Snapshot> {
        for _ in 0..8 {
            match chatlog::snapshot(self.mapped()?) {
                Ok(s) if s.superseded || self.replaced() => {
                    self.file = File::open(&self.path).ok()?;
                    self.map = None;
                    self.rows.clear();
                    self.cached_rows = None;
                }
                Ok(s) => {
                    if s.generation != self.generation {
                        self.generation = s.generation;
                        self.rows.clear();
                        self.cached_rows = None;
                    }
                    return Some(s);
                }
                Err(_) => std::thread::yield_now(),
            }
        }
        None
    }
}

/// The body's rows from the log, and an open drop-down's rows.
pub struct Body {
    pub rows: Vec<Rc<Row>>,
    pub menu: Vec<Row>,
}

#[derive(Default)]
struct State {
    reader: Option<Reader>,
    /// The log the plugin was told this app reads, or couldn't.
    announced: Option<(PathBuf, bool)>,
    /// Last opened chat-log path string, for fast-path `ui:chatLog` refreshes.
    last_path: Option<String>,
}

crate::window::window_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// The chat at `path` as rows, or None when it can't be read (the plugin
/// is then told, and sends its JSON window). `announce` gets the action to
/// tell the plugin, once per log: `chat_log_reader` or `chat_log_failed`.
pub fn body(path: &str, values: &Map<String, Value>, expanded: &HashSet<String>, hide_conversations: bool, announce: impl FnOnce(&'static str)) -> Option<Body> {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let path_buf = PathBuf::from(path);
        if state.reader.as_ref().is_none_or(|r| r.path != korupsi_plugin_sdk::dirs::canonicalize(&path_buf).unwrap_or_default()) {
            state.reader = Reader::open(&path_buf, &data_root());
        }
        let body = state.reader.as_mut().and_then(|r| {
            let body = read(r, values, expanded, hide_conversations);
            r.release();
            body
        });
        let ok = body.is_some();
        if state.announced.as_ref() != Some(&(path_buf.clone(), ok)) {
            state.announced = Some((path_buf, ok));
            announce(if ok { "chat_log_reader" } else { "chat_log_failed" });
        }
        if ok {
            state.last_path = Some(path.to_owned());
        } else {
            state.reader = None;
            state.last_path = None;
        }
        body
    })
}

/// Re-reads the currently open chat log without re-walking the panel's JSON
/// tree (`ui:chatLog` fast path). Returns `None` if no log is open yet.
pub fn reread_active(values: &Map<String, Value>, expanded: &HashSet<String>, hide_conversations: bool) -> Option<Body> {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let r = state.reader.as_mut()?;
        let body = read(r, values, expanded, hide_conversations);
        r.release();
        body
    })
}

fn read(r: &mut Reader, values: &Map<String, Value>, expanded: &HashSet<String>, hide: bool) -> Option<Body> {
    let snap = r.snapshot()?;
    let expanded_same = r.expanded == *expanded;
    if snap.seq == r.seq && expanded_same {
        if let Some(cached) = &r.cached_rows {
            return Some(Body { rows: cached.clone(), menu: Vec::new() });
        }
    }
    r.seq = snap.seq;
    if !expanded_same {
        r.expanded = expanded.clone();
        r.rows.clear();
        r.cached_rows = None;
    }
    let mut menu = Vec::new();
    let mut live = HashSet::with_capacity(snap.entries.len());
    for e in &snap.entries {
        live.insert(e.offset);
        if r.rows.contains_key(&e.offset) {
            continue;
        }
        // A row that doesn't decode is left out, not the whole chat.
        let map = r.map.as_ref()?;
        let rows: Vec<Rc<Row>> = match chatlog::decode(map, snap.data_end, e) {
            Ok(row) => {
                let (rows, mut open) = plugin_view::log_row(&row.node, &row.id, values, expanded, hide);
                menu.append(&mut open);
                rows.into_iter().map(Rc::new).collect()
            }
            Err(_) => Vec::new(),
        };
        r.rows.insert(e.offset, rows);
    }
    // Rows replaced since: their records are garbage now.
    if r.rows.len() > live.len() * 2 {
        r.rows.retain(|k, _| live.contains(k));
    }
    let rows: Vec<Rc<Row>> = snap.entries.iter().flat_map(|e| r.rows[&e.offset].iter().cloned()).collect();
    if menu.is_empty() {
        r.cached_rows = Some(rows.clone());
    } else {
        r.cached_rows = None;
    }
    Some(Body { rows, menu })
}

/// Every row of the log at `path` (KORUPSI_BENCH=chatlog), as Vibe shows it.
pub fn rows_of(path: &Path) -> Option<Vec<Row>> {
    let mut r = Reader::open(path, path.parent()?.parent()?)?;
    read(&mut r, &Map::new(), &HashSet::new(), true).map(|b| b.rows.into_iter().map(|rc| (*rc).clone()).collect())
}

/// The log changed since it was last read (polled: a change the plugin
/// didn't announce, or an announcement lost).
pub fn changed() -> bool {
    STATE.with(|state| state.borrow_mut().reader.as_mut().is_some_and(changed_in))
}

/// Whether the log `r` reads changed since its last read.
fn changed_in(r: &mut Reader) -> bool {
    let kept = r.map.as_ref().map(|m| m.len());
    let grew = kept.is_some_and(|len| r.file.metadata().is_ok_and(|m| m.len() as usize != len));
    let Some(map) = r.mapped() else { return false };
    let seq = map.get(8..16).and_then(|b| <[u8; 8]>::try_from(b).ok()).map(u64::from_le_bytes);
    let changed = seq.is_some_and(|seq| seq != r.seq) || grew || r.replaced();
    r.release();
    changed
}

/// The panel closed: the log is let go.
pub fn close() {
    STATE.with(|state| *state.borrow_mut() = State::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use korupsi_plugin_sdk::chatlog::{ChatLog, ChatRow};
    use korupsi_plugin_sdk::view::text;

    fn row(id: &str, t: &str) -> ChatRow {
        ChatRow { id: id.into(), node: text(t).id(id), step: None }
    }

    #[test]
    fn reads_the_rows_and_only_new_ones_again() {
        let dir = std::env::temp_dir().join(format!("korupsi-chatlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.kcl");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&[row("a", "one"), row("b", "two")]).unwrap();

        let mut r = Reader::open(&path, &dir).unwrap();
        let (values, expanded) = (Map::new(), HashSet::new());
        let body = read(&mut r, &values, &expanded, false).unwrap();
        assert_eq!(body.rows.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(r.rows.len(), 2);

        // A streamed reply: its row is replaced, the other kept.
        log.replace(&row("b", "two, more")).unwrap();
        let body = read(&mut r, &values, &expanded, false).unwrap();
        assert_eq!(body.rows[1].text, "two, more");
        assert_eq!(r.rows.len(), 3, "only the new record was decoded");

        // Outside the data folder: not opened.
        assert!(Reader::open(&path, &dir.join("elsewhere")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A new file at the log's path that the old one doesn't point to (its
    /// "replaced" mark couldn't be written): read anyway.
    #[cfg(unix)]
    #[test]
    fn a_log_replaced_without_its_mark_is_read_again() {
        let dir = std::env::temp_dir().join(format!("korupsi-chatlog-replaced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.kcl");
        ChatLog::create(&path).unwrap().set_rows(&[row("a", "old")]).unwrap();
        let mut r = Reader::open(&path, &dir).unwrap();
        let (values, expanded) = (Map::new(), HashSet::new());
        assert_eq!(read(&mut r, &values, &expanded, false).unwrap().rows[0].text, "old");

        let temp = dir.join("t.tmp");
        ChatLog::create(&temp).unwrap().set_rows(&[row("a", "new")]).unwrap();
        std::fs::rename(&temp, &path).unwrap();
        assert!(changed_in(&mut r), "the poll sees it");
        assert_eq!(read(&mut r, &values, &expanded, false).unwrap().rows[0].text, "new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real log (`KORUPSI_CHATLOG_FILE`): how long the first read and a
    /// read with nothing new take.
    #[test]
    #[ignore]
    fn time_a_real_log() {
        let path = PathBuf::from(std::env::var("KORUPSI_CHATLOG_FILE").unwrap());
        let mut r = Reader::open(&path, &data_root()).unwrap();
        let (values, expanded) = (Map::new(), HashSet::new());
        let t = std::time::Instant::now();
        let body = read(&mut r, &values, &expanded, true).unwrap();
        let first = t.elapsed();
        let t = std::time::Instant::now();
        read(&mut r, &values, &expanded, true).unwrap();
        println!("{} log rows → {} rows; first read {first:?}, again {:?}", r.rows.len(), body.rows.len(), t.elapsed());
    }
}
