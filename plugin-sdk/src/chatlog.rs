//! Chat log: a conversation's rows in a file the editor maps into memory
//! and reads directly, without JSON.
//!
//! A chat window sent as JSON had to be paged: the editor can't ask a
//! plugin process for rows while it draws, so the plugin pushed a window
//! of rows and swapped it whenever the user neared an end. With the log,
//! every row is in a file in the plugin's data folder; the editor maps it
//! read-only and reads any row synchronously, like the code editor reads
//! its rope.
//!
//! Layout (little-endian, offsets from the start of the file):
//!
//! ```text
//! header  64 bytes   magic "KCL1", version, flags, seq, generation, count,
//!                    index offset/capacity, data start/end
//! index   capacity × 32 bytes, one entry per row:
//!                    record offset u64, record length u32, flags u32
//!                    (step / first / last), size hint u32, reserved u32,
//!                    id hash u64
//! data    records, append-only: a row's id, then its node
//! ```
//!
//! Records are never overwritten, so a reader never sees half of one. The
//! index and the header change under a seqlock: `seq` is odd while they're
//! being written; a reader copies them and retries if `seq` changed. When
//! replaced records outweigh live ones, the log is rewritten into a new
//! file renamed over the old one, whose header gets `FLAG_SUPERSEDED` so a
//! reader knows to open the path again.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::view::Node;

pub const MAGIC: &[u8; 4] = b"KCL1";
pub const FORMAT_VERSION: u16 = 1;
pub const HEADER_LEN: u64 = 64;
pub const ENTRY_LEN: u64 = 32;

/// Header field offsets.
pub mod header {
    pub const MAGIC: u64 = 0;
    pub const VERSION: u64 = 4;
    pub const FLAGS: u64 = 6;
    pub const SEQ: u64 = 8;
    pub const GENERATION: u64 = 16;
    pub const COUNT: u64 = 20;
    pub const INDEX_OFFSET: u64 = 24;
    pub const INDEX_CAPACITY: u64 = 32;
    pub const DATA_START: u64 = 40;
    pub const DATA_END: u64 = 48;
}

/// The file was replaced by a newer one at the same path.
pub const FLAG_SUPERSEDED: u16 = 1;

/// Row flags in the index.
pub const ROW_STEP: u32 = 1;
pub const ROW_FIRST: u32 = 2;
pub const ROW_LAST: u32 = 4;

/// Value tags in a record.
mod tag {
    pub const NULL: u8 = 0;
    pub const FALSE: u8 = 1;
    pub const TRUE: u8 = 2;
    pub const NUMBER: u8 = 3;
    pub const STRING: u8 = 4;
    pub const ARRAY: u8 = 5;
    pub const OBJECT: u8 = 6;
    /// A whole number (JSON keeps 6 and 6.0 apart).
    pub const INTEGER: u8 = 7;
}

const INITIAL_CAPACITY: u32 = 4096;
/// Rewrite the file once it's this large and mostly replaced records.
const COMPACT_AFTER: u64 = 32 * 1024 * 1024;

/// A step of a timeline: its dot and its piece of the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub is_first: bool,
    pub is_last: bool,
}

/// One row of a chat, as the editor's chat list draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRow {
    /// Unique among the rows: `#<node id>`, as the editor names nodes.
    pub id: String,
    pub node: Node,
    pub step: Option<Step>,
}

/// The rows of a chat's blocks: a timeline's steps are rows of their own,
/// anything else is one row (as the editor's `ChatListController.flatten`).
/// A node without an id is named after its position; repeated ids are
/// dropped.
pub fn rows(blocks: Vec<Node>) -> Vec<ChatRow> {
    rows_from(blocks, 0)
}

/// `rows` for blocks that start at row `first` of the chat (`set_tail`):
/// rows without an id are named after their place in the whole chat.
pub fn rows_from(blocks: Vec<Node>, first: usize) -> Vec<ChatRow> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |node: Node, step: Option<Step>, out: &mut Vec<ChatRow>| {
        let id = match &node.id {
            Some(id) => format!("#{id}"),
            None => format!("_row{}", first + out.len()),
        };
        if seen.insert(id.clone()) {
            out.push(ChatRow { id, node, step });
        }
    };
    for block in blocks {
        if block.kind == "timeline" {
            let count = block.children.len();
            for (index, step) in block.children.into_iter().enumerate() {
                add(step, Some(Step { is_first: index == 0, is_last: index + 1 == count }), &mut out);
            }
        } else {
            add(block, None, &mut out);
        }
    }
    out
}

// ── Encoding ─────────────────────────────────────────────────────────────

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, value: &str) {
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value.as_bytes());
}

fn put_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(tag::NULL),
        Value::Bool(false) => out.push(tag::FALSE),
        Value::Bool(true) => out.push(tag::TRUE),
        Value::Number(n) => match n.as_i64() {
            Some(i) => {
                out.push(tag::INTEGER);
                out.extend_from_slice(&i.to_le_bytes());
            }
            None => {
                out.push(tag::NUMBER);
                out.extend_from_slice(&n.as_f64().unwrap_or(0.0).to_le_bytes());
            }
        },
        Value::String(s) => {
            out.push(tag::STRING);
            put_str(out, s);
        }
        Value::Array(items) => {
            out.push(tag::ARRAY);
            put_u32(out, items.len() as u32);
            items.iter().for_each(|v| put_value(out, v));
        }
        Value::Object(map) => {
            out.push(tag::OBJECT);
            put_map(out, map);
        }
    }
}

fn put_map(out: &mut Vec<u8>, map: &Map<String, Value>) {
    put_u32(out, map.len() as u32);
    for (key, value) in map {
        put_str(out, key);
        put_value(out, value);
    }
}

fn put_node(out: &mut Vec<u8>, node: &Node) {
    put_str(out, node.kind);
    match &node.id {
        Some(id) => {
            out.push(1);
            put_str(out, id);
        }
        None => out.push(0),
    }
    put_map(out, &node.props);
    put_u32(out, node.children.len() as u32);
    node.children.iter().for_each(|c| put_node(out, c));
}

/// A row's record: its id, then its node.
pub fn encode(row: &ChatRow) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    put_str(&mut out, &row.id);
    put_node(&mut out, &row.node);
    out
}

/// Characters of text in a node: lets the editor guess a row's height
/// before it reads the row.
fn size_hint(node: &Node) -> u32 {
    let own = node.props.get("text").and_then(Value::as_str).map_or(0, |t| t.chars().count());
    node.children.iter().fold(own as u32, |sum, c| sum.saturating_add(size_hint(c)))
}

fn hash_of(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn id_hash(id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

// ── Writing ──────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Entry {
    id: String,
    offset: u64,
    len: u32,
    flags: u32,
    hint: u32,
    content: u64,
}

impl Entry {
    fn bytes(&self) -> [u8; ENTRY_LEN as usize] {
        let mut b = [0u8; ENTRY_LEN as usize];
        b[0..8].copy_from_slice(&self.offset.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b[12..16].copy_from_slice(&self.flags.to_le_bytes());
        b[16..20].copy_from_slice(&self.hint.to_le_bytes());
        b[24..32].copy_from_slice(&id_hash(&self.id).to_le_bytes());
        b
    }
}

/// Writes a chat's rows for the editor to read.
pub struct ChatLog {
    path: PathBuf,
    file: File,
    generation: u32,
    seq: u64,
    capacity: u32,
    data_start: u64,
    data_end: u64,
    entries: Vec<Entry>,
    /// Records in the file by content hash: an unchanged row keeps its
    /// record, and identical rows share one.
    records: HashMap<u64, (u64, u32)>,
    compact_after: u64,
    /// A write failed (a full disk): what the file and this side hold may
    /// differ, so the next `set_rows` writes a new file from scratch.
    broken: bool,
}

/// Records queued for the next append, by content hash: they join
/// `ChatLog::records` only once they're in the file.
type Pending = HashMap<u64, (u64, u32)>;

impl ChatLog {
    /// A new, empty log at `path` (replacing any file there).
    pub fn create(path: &Path) -> io::Result<ChatLog> {
        let (file, data_start) = Self::new_file(path, INITIAL_CAPACITY, 1)?;
        Ok(ChatLog {
            path: path.to_path_buf(),
            file,
            generation: 1,
            seq: 0,
            capacity: INITIAL_CAPACITY,
            data_start,
            data_end: data_start,
            entries: Vec::new(),
            records: HashMap::new(),
            compact_after: COMPACT_AFTER,
            broken: false,
        })
    }

    /// How large the data may grow before replaced records are dropped
    /// (tests use a small one).
    pub fn set_compact_after(&mut self, bytes: u64) {
        self.compact_after = bytes;
    }

    fn new_file(path: &Path, capacity: u32, generation: u32) -> io::Result<(File, u64)> {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
        let data_start = HEADER_LEN + capacity as u64 * ENTRY_LEN;
        let mut head = [0u8; HEADER_LEN as usize];
        head[0..4].copy_from_slice(MAGIC);
        head[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        head[16..20].copy_from_slice(&generation.to_le_bytes());
        head[24..32].copy_from_slice(&HEADER_LEN.to_le_bytes());
        head[32..36].copy_from_slice(&capacity.to_le_bytes());
        head[40..48].copy_from_slice(&data_start.to_le_bytes());
        head[48..56].copy_from_slice(&data_start.to_le_bytes());
        file.write_all_at(&head, 0)?;
        file.set_len(data_start)?;
        Ok((file, data_start))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Bumped by every change; the editor compares it to see one.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Bumped by every new file (a rewrite or compaction).
    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Makes the log hold exactly `rows`, in order. Rows whose record is
    /// already in the file keep it; the rest are appended.
    pub fn set_rows(&mut self, rows: &[ChatRow]) -> io::Result<()> {
        if self.broken {
            return self.rewrite(rows);
        }
        let (mut appended, mut pending) = (Vec::new(), Pending::new());
        let entries: Vec<Entry> = rows.iter().map(|row| self.entry(row, &mut appended, &mut pending)).collect();
        if rows.len() as u64 > self.capacity as u64 || self.should_compact(&entries) {
            return self.rewrite(rows);
        }
        let written = self.append_records(&appended, pending).and_then(|()| {
            self.entries = entries;
            self.publish(0..self.entries.len())
        });
        self.checked(written)
    }

    /// Whether a write failed since the file was last written whole.
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// `result`, remembering a failure (see `broken`).
    fn checked<T>(&mut self, result: io::Result<T>) -> io::Result<T> {
        if result.is_err() {
            self.broken = true;
        }
        result
    }

    /// The error a partial write gets while the log needs a whole one.
    fn needs_rewrite() -> io::Error {
        io::Error::other("the chat log needs a full write after a failed one")
    }

    /// Keeps the first `from` rows and makes `rows` the rest: what changes
    /// when a conversation grows is its last turn, so only that is written.
    pub fn set_tail(&mut self, from: usize, rows: &[ChatRow]) -> io::Result<()> {
        if self.broken {
            return Err(Self::needs_rewrite());
        }
        let from = from.min(self.entries.len());
        let (mut appended, mut pending) = (Vec::new(), Pending::new());
        let tail: Vec<Entry> = rows.iter().map(|row| self.entry(row, &mut appended, &mut pending)).collect();
        let same = self.entries.len() == from + tail.len()
            && self.entries[from..].iter().zip(&tail).all(|(a, b)| a.offset == b.offset && a.flags == b.flags && a.id == b.id);
        if same {
            return Ok(());
        }
        let written = self.append_records(&appended, pending).and_then(|()| {
            self.entries.truncate(from);
            self.entries.extend(tail);
            if self.entries.len() as u64 > self.capacity as u64 {
                // Room for more rows: a new file (it copies the records).
                return self.compact();
            }
            self.publish(from..self.entries.len())?;
            if self.should_compact(&self.entries) {
                self.compact()?;
            }
            Ok(())
        });
        self.checked(written)
    }

    /// Replaces the row with `row.id`, keeping its place and step. False
    /// when no row has that id.
    pub fn replace(&mut self, row: &ChatRow) -> io::Result<bool> {
        if self.broken {
            return Err(Self::needs_rewrite());
        }
        let Some(index) = self.entries.iter().position(|e| e.id == row.id) else { return Ok(false) };
        let (mut appended, mut pending) = (Vec::new(), Pending::new());
        let mut entry = self.entry(row, &mut appended, &mut pending);
        entry.flags = self.entries[index].flags;
        if entry.offset == self.entries[index].offset {
            return Ok(true);
        }
        let written = self.append_records(&appended, pending).and_then(|()| {
            self.entries[index] = entry;
            self.publish(index..index + 1)?;
            // A streamed reply replaces its row many times: drop the old copies.
            if self.should_compact(&self.entries) {
                self.compact()?;
            }
            Ok(true)
        });
        self.checked(written)
    }

    /// The entry for `row`, its record reused or queued in `appended` (and
    /// `pending`, until it's written).
    fn entry(&self, row: &ChatRow, appended: &mut Vec<u8>, pending: &mut Pending) -> Entry {
        let bytes = encode(row);
        let content = hash_of(&bytes);
        let (offset, len) = match self.records.get(&content).or_else(|| pending.get(&content)) {
            Some(&found) => found,
            None => {
                let at = (self.data_end + appended.len() as u64, bytes.len() as u32);
                appended.extend_from_slice(&bytes);
                pending.insert(content, at);
                at
            }
        };
        let flags = match row.step {
            Some(step) => ROW_STEP | if step.is_first { ROW_FIRST } else { 0 } | if step.is_last { ROW_LAST } else { 0 },
            None => 0,
        };
        Entry { id: row.id.clone(), offset, len, flags, hint: size_hint(&row.node), content }
    }

    /// Writes new records past the end the readers know: they're invisible
    /// until `publish` moves `data_end`.
    fn append_records(&mut self, bytes: &[u8], pending: Pending) -> io::Result<()> {
        if !bytes.is_empty() {
            self.file.write_all_at(bytes, self.data_end)?;
            self.data_end += bytes.len() as u64;
        }
        self.records.extend(pending);
        Ok(())
    }

    /// Writes the index entries `changed` and the header under the seqlock.
    fn publish(&mut self, changed: std::ops::Range<usize>) -> io::Result<()> {
        // A publish that failed half way left `seq` odd: start from even
        // again, or every later one would look unfinished to readers.
        self.seq += self.seq % 2;
        self.seq += 1; // odd: being written
        self.file.write_all_at(&self.seq.to_le_bytes(), header::SEQ)?;
        if !changed.is_empty() {
            let mut index = Vec::with_capacity(changed.len() * ENTRY_LEN as usize);
            self.entries[changed.clone()].iter().for_each(|e| index.extend_from_slice(&e.bytes()));
            self.file.write_all_at(&index, HEADER_LEN + changed.start as u64 * ENTRY_LEN)?;
        }
        self.file.write_all_at(&(self.entries.len() as u32).to_le_bytes(), header::COUNT)?;
        self.file.write_all_at(&self.data_end.to_le_bytes(), header::DATA_END)?;
        self.seq += 1; // even: done
        self.file.write_all_at(&self.seq.to_le_bytes(), header::SEQ)?;
        Ok(())
    }

    fn should_compact(&self, entries: &[Entry]) -> bool {
        let used = self.data_end - self.data_start;
        if used < self.compact_after {
            return false;
        }
        let mut live = HashSet::new();
        let live_bytes: u64 = entries.iter().filter(|e| live.insert(e.offset)).map(|e| e.len as u64).sum();
        live_bytes * 2 < used
    }

    /// Copies the records in use into a new file, renamed over the old one
    /// (which tells its readers to open the path again).
    pub fn compact(&mut self) -> io::Result<()> {
        let capacity = (self.entries.len() as u32).saturating_mul(2).max(INITIAL_CAPACITY);
        let generation = self.generation + 1;
        let temp = self.path.with_extension("tmp");
        let (file, data_start) = Self::new_file(&temp, capacity, generation)?;
        let mut moved: HashMap<u64, u64> = HashMap::new();
        let mut data = Vec::new();
        let mut records = HashMap::new();
        let mut entries = self.entries.clone();
        for entry in &mut entries {
            let new = match moved.get(&entry.offset) {
                Some(&at) => at,
                None => {
                    let mut bytes = vec![0u8; entry.len as usize];
                    self.file.read_exact_at(&mut bytes, entry.offset)?;
                    let at = data_start + data.len() as u64;
                    data.extend_from_slice(&bytes);
                    moved.insert(entry.offset, at);
                    at
                }
            };
            entry.offset = new;
            records.insert(entry.content, (new, entry.len));
        }
        file.write_all_at(&data, data_start)?;
        let old = std::mem::replace(&mut self.file, file);
        self.generation = generation;
        self.capacity = capacity;
        self.data_start = data_start;
        self.data_end = data_start + data.len() as u64;
        self.records = records;
        self.entries = entries;
        self.seq = 0;
        self.publish(0..self.entries.len())?;
        replace_file(&temp, &self.path)?;
        let _ = old.write_all_at(&FLAG_SUPERSEDED.to_le_bytes(), header::FLAGS);
        Ok(())
    }

    /// Writes `rows` into a new file with room to grow, renamed over the
    /// old one, and tells readers of the old one to open the path again.
    fn rewrite(&mut self, rows: &[ChatRow]) -> io::Result<()> {
        let written = self.rewrite_into_new_file(rows);
        if written.is_ok() {
            self.broken = false;
        }
        self.checked(written)
    }

    /// `rewrite`'s work. This side switches to the new file only once it's
    /// complete, so a failure leaves it as it was (and `broken`).
    fn rewrite_into_new_file(&mut self, rows: &[ChatRow]) -> io::Result<()> {
        let capacity = (rows.len() as u32).saturating_mul(2).max(INITIAL_CAPACITY);
        let generation = self.generation + 1;
        let temp = self.path.with_extension("tmp");
        let (file, data_start) = Self::new_file(&temp, capacity, generation)?;
        let old = std::mem::replace(&mut self.file, file);
        let saved = (self.generation, self.capacity, self.data_start, self.data_end, std::mem::take(&mut self.records), self.seq);
        self.generation = generation;
        self.capacity = capacity;
        self.data_start = data_start;
        self.data_end = data_start;
        let (mut appended, mut pending) = (Vec::new(), Pending::new());
        let entries: Vec<Entry> = rows.iter().map(|row| self.entry(row, &mut appended, &mut pending)).collect();
        let old_entries = std::mem::take(&mut self.entries);
        self.seq = 0;
        let written = self.append_records(&appended, pending).and_then(|()| {
            self.entries = entries;
            self.publish(0..self.entries.len())?;
            replace_file(&temp, &self.path)
        });
        if let Err(e) = written {
            // Back to the old file: readers still have it.
            self.file = old;
            (self.generation, self.capacity, self.data_start, self.data_end, self.records, self.seq) = saved;
            self.entries = old_entries;
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        // Readers of the old file find this and open the path again (or
        // see the path now names another file, when this can't be written).
        let _ = old.write_all_at(&FLAG_SUPERSEDED.to_le_bytes(), header::FLAGS);
        Ok(())
    }
}

/// Renames `temp` over `path`. Windows refuses that while a reader has
/// `path` mapped, and the editor maps the log there only while it reads
/// it: so on Windows it's tried again for up to a second.
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(temp, path) {
            Err(_) if cfg!(windows) && tries < 50 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            done => return done,
        }
    }
}

// ── Reading (tests and tools; the editor has its own reader) ─────────────

/// A row read back from a log.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadRow {
    pub id: String,
    /// The node as `Node::to_json` writes it.
    pub node: Value,
    pub step: Option<Step>,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.bytes.len()).ok_or_else(|| bad("record ends early"))?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(array(self.take(4)?)))
    }
    fn str(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| bad("not UTF-8"))
    }
    fn value(&mut self, depth: usize) -> io::Result<Value> {
        if depth > 64 {
            return Err(bad("too deep"));
        }
        Ok(match self.u8()? {
            tag::NULL => Value::Null,
            tag::FALSE => Value::Bool(false),
            tag::TRUE => Value::Bool(true),
            tag::NUMBER => {
                let n = f64::from_le_bytes(array(self.take(8)?));
                serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
            }
            tag::INTEGER => Value::from(i64::from_le_bytes(array(self.take(8)?))),
            tag::STRING => Value::String(self.str()?),
            tag::ARRAY => {
                let count = self.u32()?;
                Value::Array((0..count).map(|_| self.value(depth + 1)).collect::<io::Result<_>>()?)
            }
            tag::OBJECT => Value::Object(self.map(depth + 1)?),
            _ => return Err(bad("unknown value tag")),
        })
    }
    fn map(&mut self, depth: usize) -> io::Result<Map<String, Value>> {
        let count = self.u32()?;
        let mut map = Map::new();
        for _ in 0..count {
            let key = self.str()?;
            map.insert(key, self.value(depth)?);
        }
        Ok(map)
    }
    fn node(&mut self, depth: usize) -> io::Result<Value> {
        if depth > 64 {
            return Err(bad("too deep"));
        }
        let mut node = Map::new();
        node.insert("type".into(), Value::String(self.str()?));
        if self.u8()? == 1 {
            node.insert("id".into(), Value::String(self.str()?));
        }
        let props = self.map(depth)?;
        if !props.is_empty() {
            node.insert("props".into(), Value::Object(props));
        }
        let count = self.u32()?;
        if count > 0 {
            let children = (0..count).map(|_| self.node(depth + 1)).collect::<io::Result<Vec<_>>>()?;
            node.insert("children".into(), Value::Array(children));
        }
        Ok(Value::Object(node))
    }
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.to_string())
}

/// The first `N` bytes of `b`, which is at least that long.
fn array<const N: usize>(b: &[u8]) -> [u8; N] {
    let mut out = [0; N];
    out.copy_from_slice(&b[..N]);
    out
}
fn le_u16(b: &[u8], at: u64) -> u16 {
    u16::from_le_bytes(array(&b[at as usize..]))
}
fn le_u32(b: &[u8], at: u64) -> u32 {
    u32::from_le_bytes(array(&b[at as usize..]))
}
fn le_u64(b: &[u8], at: u64) -> u64 {
    u64::from_le_bytes(array(&b[at as usize..]))
}

/// A log's index at one moment: where each row's record is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub seq: u64,
    pub generation: u32,
    /// The file was replaced at its path: open it again.
    pub superseded: bool,
    pub data_end: u64,
    pub entries: Vec<IndexEntry>,
}

/// One row's record in a snapshot. Records are never overwritten, so its
/// `offset` names its content within a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub offset: u64,
    pub len: u32,
    pub flags: u32,
}

impl IndexEntry {
    pub fn step(&self) -> Option<Step> {
        (self.flags & ROW_STEP != 0).then_some(Step { is_first: self.flags & ROW_FIRST != 0, is_last: self.flags & ROW_LAST != 0 })
    }
}

/// The index of the log in `bytes` (a mapping of the file, which the plugin
/// may be writing): checked as strictly as the editor does, and an error
/// while it's mid-write (`seq` odd or changed while copying: try again).
pub fn snapshot(bytes: &[u8]) -> io::Result<Snapshot> {
    if bytes.len() < HEADER_LEN as usize || &bytes[0..4] != MAGIC {
        return Err(bad("not a chat log"));
    }
    if le_u16(bytes, header::VERSION) != FORMAT_VERSION {
        return Err(bad("unknown version"));
    }
    let seq = le_u64(bytes, header::SEQ);
    if seq % 2 == 1 {
        return Err(bad("being written"));
    }
    let count = le_u32(bytes, header::COUNT) as u64;
    let index = le_u64(bytes, header::INDEX_OFFSET);
    let capacity = le_u32(bytes, header::INDEX_CAPACITY) as u64;
    let data_end = le_u64(bytes, header::DATA_END).min(bytes.len() as u64);
    if count > capacity || index.checked_add(capacity * ENTRY_LEN).is_none_or(|end| end > bytes.len() as u64) {
        return Err(bad("index out of the file"));
    }
    let entries = (0..count)
        .map(|n| {
            let at = index + n * ENTRY_LEN;
            IndexEntry { offset: le_u64(bytes, at), len: le_u32(bytes, at + 8), flags: le_u32(bytes, at + 12) }
        })
        .collect();
    let snapshot = Snapshot {
        seq,
        generation: le_u32(bytes, header::GENERATION),
        superseded: le_u16(bytes, header::FLAGS) & FLAG_SUPERSEDED != 0,
        data_end,
        entries,
    };
    if le_u64(bytes, header::SEQ) != seq {
        return Err(bad("being written"));
    }
    Ok(snapshot)
}

/// The row whose record `entry` points to in `bytes`.
pub fn decode(bytes: &[u8], data_end: u64, entry: &IndexEntry) -> io::Result<ReadRow> {
    let (offset, len) = (entry.offset, entry.len as u64);
    if offset.checked_add(len).is_none_or(|end| end > data_end.min(bytes.len() as u64)) {
        return Err(bad("record out of the file"));
    }
    let mut cursor = Cursor { bytes: &bytes[offset as usize..(offset + len) as usize], at: 0 };
    let id = cursor.str()?;
    let node = cursor.node(0)?;
    Ok(ReadRow { id, node, step: entry.step() })
}

/// Every row of the log at `path`, checked as strictly as the editor does.
pub fn read(path: &Path) -> io::Result<Vec<ReadRow>> {
    let bytes = std::fs::read(path)?;
    let snap = snapshot(&bytes)?;
    snap.entries.iter().map(|e| decode(&bytes, snap.data_end, e)).collect()
}


/// `FileExt::write_all_at`/`read_exact_at` on Windows. The log only does
/// positional I/O, so the cursor `seek_write`/`seek_read` move is unused.
#[cfg(windows)]
trait FileExt {
    fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()>;
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
}

#[cfg(windows)]
impl FileExt for File {
    fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
        use std::os::windows::fs::FileExt as _;
        while !buf.is_empty() {
            match self.seek_write(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
        use std::os::windows::fs::FileExt as _;
        while !buf.is_empty() {
            match self.seek_read(buf, offset) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    buf = &mut buf[n..];
                    offset += n as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kcl-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("chat.kcl")
    }

    fn chat(n: usize) -> Vec<Node> {
        let mut blocks = Vec::new();
        for turn in 0..n {
            blocks.push(text(&format!("question {turn}")).selectable().padding(10.0).id(format!("u{turn}")));
            blocks.push(timeline([
                text(&format!("thinking {turn}")).dot("gray").id(format!("t{turn}")),
                vstack([markdown(&format!("**reply** {turn} ✓ é")), button("Copy", &format!("copy:{turn}")).icon("doc.on.doc").icon_only()])
                    .dot("green")
                    .id(format!("r{turn}")),
            ]));
        }
        blocks
    }

    #[test]
    fn rows_round_trip_with_their_steps() {
        let path = temp("roundtrip");
        let rows = rows(chat(3));
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows).unwrap();
        let read = read(&path).unwrap();
        assert_eq!(read.len(), 9);
        for (row, back) in rows.iter().zip(&read) {
            assert_eq!(back.id, row.id);
            assert_eq!(back.node, row.node.to_json(), "{}", row.id);
            assert_eq!(back.step, row.step);
        }
        assert_eq!(read[1].step, Some(Step { is_first: true, is_last: false }));
        assert_eq!(read[2].step, Some(Step { is_first: false, is_last: true }));
        assert_eq!(read[0].step, None);
    }

    #[test]
    fn unchanged_rows_keep_their_records() {
        let path = temp("reuse");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(50))).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        log.set_rows(&rows(chat(50))).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), size, "nothing appended");
        log.set_rows(&rows(chat(51))).unwrap();
        let grown = std::fs::metadata(&path).unwrap().len();
        assert!(grown > size && grown < size + 1024, "only the new turn: {} bytes", grown - size);
        assert_eq!(read(&path).unwrap().len(), 153);
    }

    #[test]
    fn replacing_a_row_keeps_its_place_and_step() {
        let path = temp("replace");
        let mut log = ChatLog::create(&path).unwrap();
        let rows = rows(chat(2));
        log.set_rows(&rows).unwrap();
        let seq = log.seq();
        let new = ChatRow { id: "#r0".into(), node: markdown("streamed more").dot("gray").id("r0"), step: None };
        assert!(log.replace(&new).unwrap());
        assert!(log.seq() > seq && log.seq().is_multiple_of(2));
        let read = read(&path).unwrap();
        assert_eq!(read[2].node["props"]["text"], "streamed more");
        assert_eq!(read[2].step, Some(Step { is_first: false, is_last: true }), "the step stays the row's");
        assert!(!log.replace(&ChatRow { id: "#nope".into(), node: text("x"), step: None }).unwrap());
    }

    /// Writes fail from now on, as on a full disk (the file read-only).
    fn fail_writes(log: &mut ChatLog) {
        log.file = File::open(&log.path).unwrap();
    }

    #[test]
    fn after_a_failed_write_only_a_whole_write_is_taken() {
        let path = temp("failed");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(2))).unwrap();
        fail_writes(&mut log);
        assert!(log.set_rows(&rows(chat(3))).is_err());
        assert!(log.is_broken());
        let row = ChatRow { id: "#r0".into(), node: markdown("more").id("r0"), step: None };
        assert!(log.replace(&row).is_err(), "a partial write waits for a whole one");
        assert!(log.set_tail(0, &rows(chat(3))).is_err());
    }

    #[test]
    fn a_whole_write_after_a_failed_one_makes_the_file_right_again() {
        let path = temp("repaired");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(2))).unwrap();
        fail_writes(&mut log);
        let _ = log.set_rows(&rows(chat(3)));
        log.set_rows(&rows(chat(3))).unwrap();
        assert!(!log.is_broken());
        let read = read(&path).unwrap();
        assert_eq!(read.len(), 9);
        assert_eq!(read[8].node["children"][0]["props"]["text"], "**reply** 2 ✓ é");
    }

    #[test]
    fn a_publish_after_a_half_done_one_still_ends_even() {
        let path = temp("parity");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(2))).unwrap();
        log.seq += 1; // as a publish that stopped after marking "being written"
        let row = ChatRow { id: "#r0".into(), node: markdown("more").id("r0"), step: None };
        assert!(log.replace(&row).unwrap());
        assert!(log.seq().is_multiple_of(2));
        assert_eq!(read(&path).unwrap()[2].node["props"]["text"], "more", "readers take it");
    }

    #[test]
    fn more_rows_than_the_index_holds_rewrite_the_file() {
        let path = temp("grow");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(10))).unwrap();
        let old = File::open(&path).unwrap();
        let rows = rows(chat(1500)); // 4500 rows > 4096
        log.set_rows(&rows).unwrap();
        let read = read(&path).unwrap();
        assert_eq!(read.len(), 4500);
        assert_eq!(read[4499].id, rows[4499].id);
        let mut flags = [0u8; 2];
        old.read_exact_at(&mut flags, header::FLAGS).unwrap();
        assert_eq!(u16::from_le_bytes(flags), FLAG_SUPERSEDED, "the old file says it was replaced");
    }

    #[test]
    fn a_tail_replaces_the_rows_after_it() {
        let path = temp("tail");
        let mut log = ChatLog::create(&path).unwrap();
        let all = rows(chat(30));
        log.set_rows(&all[..60]).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        // The last turn grows and two more turns follow.
        log.set_tail(57, &all[57..]).unwrap();
        let back_rows = read(&path).unwrap();
        assert_eq!(back_rows.len(), 90);
        for (row, back) in all.iter().zip(&back_rows) {
            assert_eq!((&back.id, &back.node, back.step), (&row.id, &row.node.to_json(), row.step));
        }
        assert!(std::fs::metadata(&path).unwrap().len() - size < 4096, "the 30 new rows, not all of them again");
        let seq = log.seq();
        log.set_tail(57, &all[57..]).unwrap();
        assert_eq!(log.seq(), seq, "an unchanged tail writes nothing");
        // Past the index's room: a new file holds them all.
        let many = rows(chat(1400));
        log.set_tail(60, &many[60..]).unwrap();
        assert_eq!(read(&path).unwrap().len(), 4200);
    }

    #[test]
    fn rows_from_names_rows_by_their_place_in_the_chat() {
        let ids: Vec<String> = rows_from(vec![text("a"), text("b").id("x")], 40).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["_row40", "#x"]);
    }

    #[test]
    fn a_streamed_row_doesnt_grow_the_file_forever() {
        let path = temp("compact");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_compact_after(64 * 1024);
        log.set_rows(&rows(chat(20))).unwrap();
        let mut reply = String::new();
        for n in 0..2000 {
            reply.push_str(&format!("word {n} "));
            let row = ChatRow { id: "#r19".into(), node: markdown(&reply).dot("gray").id("r19"), step: None };
            assert!(log.replace(&row).unwrap());
        }
        let size = std::fs::metadata(&path).unwrap().len();
        // Without compaction the copies alone would be ~16 MB.
        assert!(size < 1024 * 1024, "{size} bytes");
        let read = read(&path).unwrap();
        assert_eq!(read.len(), 60);
        assert_eq!(read[59].node["props"]["text"], reply.as_str());
        assert_eq!(read[0].id, "#u0", "the other rows survive");
    }

    #[test]
    fn nodes_without_ids_and_repeats_get_unique_rows() {
        let blocks = vec![text("a"), text("b").id("x"), text("c").id("x"), timeline([text("s")])];
        let ids: Vec<String> = rows(blocks).into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["_row0", "#x", "_row2"]);
    }

    #[test]
    fn a_damaged_file_is_an_error_not_a_panic() {
        let path = temp("damaged");
        let mut log = ChatLog::create(&path).unwrap();
        log.set_rows(&rows(chat(5))).unwrap();
        let good = std::fs::read(&path).unwrap();
        let mut seed = 0x2545F4914F6CDD1Du64;
        for _ in 0..2000 {
            let mut bytes = good.clone();
            for _ in 0..4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let at = (seed % bytes.len() as u64) as usize;
                bytes[at] = (seed >> 32) as u8;
            }
            if seed.is_multiple_of(5) {
                bytes.truncate((seed % bytes.len() as u64) as usize);
            }
            std::fs::write(&path, &bytes).unwrap();
            let _ = read(&path); // must not panic
        }
    }
}
