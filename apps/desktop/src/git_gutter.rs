//! The editor gutter's change bars, as VS Code's quick diff: the open file
//! against its last commit (HEAD). Green: added lines; blue: changed
//! lines; a red notch: lines deleted there. The committed text is read off
//! the UI thread once per file (again after a git command or a commit
//! elsewhere); the diff itself runs when the text's version changes.
//!
//! Also the caret line's blame, as GitLens shows it after the line: who
//! last changed it, when, and the commit's summary.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use editor_core::diff::{Change, LineDiff};
use korupsi_git::Git;

/// What a gutter bar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mark {
    Added = 0,
    Modified = 1,
    /// Lines were deleted just above `start` (`start == end`).
    Deleted = 2,
}

/// A run of lines (0-based, `end` exclusive) and what changed there.
pub type Marks = Vec<(usize, usize, Mark)>;

/// HEAD's text of each file asked for: `None` while it's read, then
/// `Some(None)` for a file git doesn't track (no bars).
type Bases = HashMap<PathBuf, Option<Option<Arc<Vec<u8>>>>>;

fn bases() -> &'static Mutex<Bases> {
    static BASES: OnceLock<Mutex<Bases>> = OnceLock::new();
    BASES.get_or_init(Default::default)
}

/// The committed text of `path`, starting the read the first time. `None`
/// until it's in; `Some(None)` when git has no version of the file.
pub fn base(path: &Path) -> Option<Option<Arc<Vec<u8>>>> {
    let mut all = bases().lock().unwrap();
    match all.get(path) {
        Some(known) => known.clone(),
        None => {
            all.insert(path.to_path_buf(), None);
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let text = read_head(&path).map(Arc::new);
                bases().lock().unwrap().insert(path, Some(text));
            });
            None
        }
    }
}

/// Stages the change on `line` of the file as saved (its lines only, not
/// the rest of the file's changes).
pub fn stage_change_at(path: &Path, line: usize) -> Result<(), String> {
    let dir = path.parent().ok_or("The file has no folder.")?;
    let top = Git::new(dir).run(&["rev-parse", "--show-toplevel"]).map_err(|_| "The file isn't in a Git repository.".to_string())?;
    let root = korupsi_plugin_sdk::dirs::canonicalize(Path::new(top.trim())).unwrap_or_else(|_| PathBuf::from(top.trim()));
    let file = korupsi_plugin_sdk::dirs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let rel = file.strip_prefix(&root).map_err(|_| "The file isn't in its repository's folder.".to_string())?.to_string_lossy().replace('\\', "/");
    let git = Git::new(&root);
    let d = git.file_diff(&rel, false).map_err(|e| e.to_string())?;
    let at = line as u32;
    let c = d
        .diff
        .changes
        .iter()
        .find(|c| if c.after.is_empty() { at == c.after.start || at + 1 == c.after.start } else { c.after.contains(&at) })
        .ok_or("Nothing to stage here (save the file first, or it's staged already).")?;
    let mut ids = Vec::new();
    if !c.before.is_empty() {
        ids.push(c.before.start as u64..c.before.end as u64);
    }
    if !c.after.is_empty() {
        ids.push(d.diff.added_id(c.after.start)..d.diff.added_id(c.after.end));
    }
    git.stage_lines(&d, &ids).map_err(|e| e.to_string())
}

/// Forgets every committed text read: after a commit, checkout, stash…
pub fn forget_all() {
    bases().lock().unwrap().clear();
    blames().lock().unwrap().clear();
    file_blames().lock().unwrap().clear();
}

/// One committed line's last change, from `git blame --porcelain`.
#[derive(Clone, Debug, PartialEq)]
pub struct BlameLine {
    pub hash: String,
    pub author: String,
    /// Seconds since 1970.
    pub time: i64,
    pub summary: String,
}

type FileBlames = HashMap<PathBuf, Option<Option<Arc<Vec<BlameLine>>>>>;

fn file_blames() -> &'static Mutex<FileBlames> {
    static FILE_BLAMES: OnceLock<Mutex<FileBlames>> = OnceLock::new();
    FILE_BLAMES.get_or_init(Default::default)
}

/// The whole committed file's blame (one entry per HEAD line), read off the
/// UI thread the first time: `None` until it's in; `Some(None)` when git has
/// none (untracked, no repository).
pub fn file_blame(path: &Path) -> Option<Option<Arc<Vec<BlameLine>>>> {
    let mut all = file_blames().lock().unwrap();
    match all.get(path) {
        Some(known) => known.clone(),
        None => {
            all.insert(path.to_path_buf(), None);
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let lines = read_file_blame(&path).map(Arc::new);
                file_blames().lock().unwrap().insert(path, Some(lines));
            });
            None
        }
    }
}

fn read_file_blame(path: &Path) -> Option<Vec<BlameLine>> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let out = Git::new(dir).capture(&["blame", "--porcelain", "HEAD", "--", &name]);
    (out.status == 0).then(|| parse_porcelain(&out.stdout))
}

/// `git blame --porcelain`: a header per line ("<hash> <orig> <final>
/// [<count>]"), a commit's fields the first time it shows up, then the
/// line itself after a tab.
fn parse_porcelain(text: &str) -> Vec<BlameLine> {
    let mut commits: HashMap<String, BlameLine> = HashMap::new();
    let mut out: Vec<(usize, String)> = Vec::new();
    let mut current: Option<(String, usize)> = None;
    for line in text.lines() {
        if line.starts_with('\t') {
            if let Some((hash, at)) = current.take() {
                out.push((at, hash));
            }
            continue;
        }
        let mut parts = line.split(' ');
        let first = parts.next().unwrap_or_default();
        if first.len() == 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            let at: usize = parts.nth(1).and_then(|n| n.parse().ok()).unwrap_or(1);
            commits.entry(first.to_owned()).or_insert_with(|| BlameLine { hash: first.to_owned(), author: String::new(), time: 0, summary: String::new() });
            current = Some((first.to_owned(), at.saturating_sub(1)));
            continue;
        }
        let Some((hash, _)) = &current else { continue };
        let Some(c) = commits.get_mut(hash) else { continue };
        let rest = line.split_once(' ').map_or("", |(_, r)| r);
        match first {
            "author" => c.author = rest.to_owned(),
            "author-time" => c.time = rest.parse().unwrap_or(0),
            "summary" => c.summary = rest.to_owned(),
            _ => {}
        }
    }
    let len = out.iter().map(|(at, _)| at + 1).max().unwrap_or(0);
    let mut lines = vec![BlameLine { hash: String::new(), author: String::new(), time: 0, summary: String::new() }; len];
    for (at, hash) in out {
        if let Some(c) = commits.get(&hash) {
            lines[at] = c.clone();
        }
    }
    lines
}

/// The commit that last changed line `line` (0-based, the text now), or
/// `None` for a line changed since the last commit.
pub fn blame_of<'a>(blame: &'a [BlameLine], changes: &[Change], line: usize) -> Option<&'a BlameLine> {
    if change_at(changes, line).is_some_and(|c| !c.after.is_empty()) {
        return None;
    }
    blame.get(base_line(changes, line))
}

/// The gutter's blame text for line `line`: "a1b2c3d Name 3d" on the first
/// line of a run from one commit, "Uncommitted" on the first changed line,
/// else nothing; at most `cells` wide.
pub fn gutter_label(blame: &[BlameLine], changes: &[Change], line: usize, cells: usize) -> String {
    let this = blame_of(blame, changes, line).map(|b| b.hash.as_str());
    let above = line.checked_sub(1).map(|l| blame_of(blame, changes, l).map(|b| b.hash.as_str()));
    if above == Some(this) {
        return String::new();
    }
    let text = match blame_of(blame, changes, line) {
        None => "Uncommitted".to_owned(),
        Some(b) if b.hash.starts_with("0000000") => "Not committed yet".to_owned(),
        Some(b) => {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            format!("{} {} {}", &b.hash[..7.min(b.hash.len())], b.author, short_age(now - b.time))
        }
    };
    if text.chars().count() <= cells {
        return text;
    }
    // Squeeze the name, keep the age.
    let age_at = text.rfind(' ').unwrap_or(text.len());
    let (head, age) = text.split_at(age_at);
    let keep = cells.saturating_sub(age.chars().count() + 1);
    format!("{}…{age}", head.chars().take(keep).collect::<String>())
}

/// "now", "5m", "3h", "2d", "4w", "7mo", "2y".
fn short_age(s: i64) -> String {
    match s.max(0) {
        0..=59 => "now".into(),
        s @ 60..=3599 => format!("{}m", s / 60),
        s @ 3600..=86_399 => format!("{}h", s / 3600),
        s @ 86_400..=604_799 => format!("{}d", s / 86_400),
        s @ 604_800..=2_629_799 => format!("{}w", s / 604_800),
        s @ 2_629_800..=31_557_599 => format!("{}mo", s / 2_629_800),
        s => format!("{}y", s / 31_557_600),
    }
}

/// Blame of a committed line: `None` while it's read, then the text (empty
/// when git has none).
type Blames = HashMap<(PathBuf, usize), Option<String>>;

fn blames() -> &'static Mutex<Blames> {
    static BLAMES: OnceLock<Mutex<Blames>> = OnceLock::new();
    BLAMES.get_or_init(Default::default)
}

/// What to show after line `line` (0-based, in the text as it is now):
/// "You • Uncommitted changes" on a changed line, else the committed line's
/// "author, 3 days ago • summary" once it's read (`None` until then).
pub fn blame(path: &Path, base: &[u8], now: &[u8], line: usize) -> Option<String> {
    let cs = changes(base, now);
    if change_at(&cs, line).is_some_and(|c| !c.after.is_empty()) {
        return Some("You • Uncommitted changes".into());
    }
    let committed = base_line(&cs, line);
    let key = (path.to_path_buf(), committed);
    let mut all = blames().lock().unwrap();
    if let Some(known) = all.get(&key) {
        return known.clone();
    }
    all.insert(key.clone(), None);
    std::thread::spawn(move || {
        let text = read_blame(&key.0, key.1).unwrap_or_default();
        blames().lock().unwrap().insert(key, Some(text));
    });
    None
}

/// Line `line` of the text now, in the committed text (lines added or
/// removed above it shift it).
fn base_line(changes: &[Change], line: usize) -> usize {
    let line = line as i64;
    let mut shift = 0i64;
    for c in changes.iter().filter(|c| (c.after.end as i64) <= line) {
        shift += c.before.len() as i64 - c.after.len() as i64;
    }
    (line + shift).max(0) as usize
}

/// `git blame --porcelain -L n,n HEAD -- file`, as "author, when • summary".
fn read_blame(path: &Path, line: usize) -> Option<String> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let range = format!("{0},{0}", line + 1);
    let out = Git::new(dir).capture(&["blame", "--porcelain", "-L", &range, "HEAD", "--", &name]);
    if out.status != 0 {
        return None;
    }
    let field = |key: &str| out.stdout.lines().find_map(|l| l.strip_prefix(key)).map(str::trim).map(str::to_owned);
    let me = Git::new(dir).capture(&["config", "user.name"]).stdout.trim().to_owned();
    let author = field("author ")?;
    let author = if !me.is_empty() && author == me { "You".to_owned() } else { author };
    let when = field("author-time ").and_then(|t| t.parse::<i64>().ok()).map(|t| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        crate::sidebar::relative_time(now - t)
    });
    let summary = field("summary ").unwrap_or_default();
    Some(match when {
        Some(when) => format!("{author}, {when} • {summary}"),
        None => format!("{author} • {summary}"),
    })
}

/// `git show HEAD:./file`; an untracked file (not ignored) is all added.
fn read_head(path: &Path) -> Option<Vec<u8>> {
    let dir = path.parent()?;
    let name = path.file_name()?.to_string_lossy().into_owned();
    let git = Git::new(dir);
    let out = git.capture(&["show", &format!("HEAD:./{name}")]);
    if out.status == 0 {
        return Some(out.stdout.into_bytes());
    }
    let untracked = git.capture(&["ls-files", "--others", "--exclude-standard", "--", &name]);
    (untracked.status == 0 && !untracked.stdout.trim().is_empty()).then(Vec::new)
}

/// The bars for `now` against `base`.
pub fn marks(base: &[u8], now: &[u8]) -> Marks {
    changes(base, now).iter().map(mark).collect()
}

/// The line-level changes from `base` to `now`.
pub fn changes(base: &[u8], now: &[u8]) -> Vec<Change> {
    LineDiff::new(base.to_vec(), now.to_vec()).changes
}

fn mark(c: &Change) -> (usize, usize, Mark) {
    let (a, b) = (c.after.start as usize, c.after.end as usize);
    if c.before.is_empty() {
        (a, b, Mark::Added)
    } else if c.after.is_empty() {
        (a, a, Mark::Deleted)
    } else {
        (a, b, Mark::Modified)
    }
}

/// The change touching `line` (a deletion counts on the line below it and
/// the one above).
pub fn change_at(changes: &[Change], line: usize) -> Option<&Change> {
    let line = line as u32;
    changes.iter().find(|c| {
        if c.after.is_empty() {
            line == c.after.start || line + 1 == c.after.start
        } else {
            c.after.contains(&line)
        }
    })
}

/// What `marks` holds for `line`, for the painter: the bar's mark, and
/// whether lines were deleted right above it.
pub fn at_line(marks: &[(usize, usize, Mark)], line: usize) -> (Option<Mark>, bool) {
    let bar = marks.iter().find(|&&(a, b, m)| m != Mark::Deleted && (a..b).contains(&line)).map(|m| m.2);
    let deleted_above = marks.iter().any(|&(a, _, m)| m == Mark::Deleted && a == line);
    (bar, deleted_above)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_changed_and_deleted_lines() {
        let base = b"a\nb\nc\nd\ne\n";
        let now = b"a\nB\nc\nnew\nd\n";
        let m = marks(base, now);
        assert!(m.contains(&(1, 2, Mark::Modified)), "{m:?}");
        assert!(m.contains(&(3, 4, Mark::Added)), "{m:?}");
        assert!(m.contains(&(5, 5, Mark::Deleted)), "{m:?}");
        assert_eq!(at_line(&m, 1), (Some(Mark::Modified), false));
        assert_eq!(at_line(&m, 0), (None, false));
        assert_eq!(at_line(&m, 5), (None, true));
        let cs = changes(base, now);
        assert_eq!(change_at(&cs, 3).map(|c| c.after.clone()), Some(3..4));
        assert!(change_at(&cs, 4).is_some(), "the line above a deletion");
        assert!(change_at(&cs, 0).is_none());
    }

    #[test]
    fn blame_follows_lines_moved_by_edits() {
        let dir = crate::ui_tests::repo("blame", &[("f.txt", "one\ntwo\n")]);
        let path = dir.join("f.txt");
        let base = read_head(&path).unwrap();
        let now = b"new\none\ntwo\n";
        assert_eq!(blame(&path, &base, now, 0).as_deref(), Some("You • Uncommitted changes"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let text = loop {
            if let Some(t) = blame(&path, &base, now, 2) {
                break t;
            }
            assert!(std::time::Instant::now() < deadline, "blame read");
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(text.contains(" • "), "{text}");
        assert!(text.contains("ago") || text.contains("just now"), "{text}");
        assert_eq!(base_line(&changes(&base, now), 2), 1);
    }

    #[test]
    fn whole_file_blame_labels_runs() {
        let dir = crate::ui_tests::repo("file-blame", &[("f.txt", "one\ntwo\nthree\n")]);
        let path = dir.join("f.txt");
        let blame = read_file_blame(&path).unwrap();
        assert_eq!(blame.len(), 3);
        assert_eq!(blame[0].author, "Test");
        assert_eq!(blame[0].summary, "first");
        assert_eq!(blame[0].hash, blame[2].hash);
        let base = read_head(&path).unwrap();
        let cs = changes(&base, b"one\nTWO\nthree\n");
        let label = gutter_label(&blame, &cs, 0, 26);
        assert!(label.starts_with(&blame[0].hash[..7]) && label.contains("Test"), "{label}");
        assert_eq!(gutter_label(&blame, &cs, 1, 26), "Uncommitted");
        assert!(gutter_label(&blame, &cs, 2, 26).starts_with(&blame[0].hash[..7]), "a new run after the change");
        let none = changes(&base, &base);
        assert_eq!(gutter_label(&blame, &none, 1, 26), "", "same commit as the line above");
        assert_eq!(gutter_label(&blame, &none, 0, 12).chars().count(), 12, "squeezed");
    }

    #[test]
    fn reads_head_and_untracked_files() {
        let dir = crate::ui_tests::repo("gutter", &[("f.txt", "one\ntwo\n")]);
        assert_eq!(read_head(&dir.join("f.txt")).as_deref(), Some(&b"one\ntwo\n"[..]));
        std::fs::write(dir.join("new.txt"), "x\n").unwrap();
        assert_eq!(read_head(&dir.join("new.txt")).as_deref(), Some(&b""[..]), "untracked: all added");
        let outside = std::env::temp_dir().join(format!("korupsi-gutter-none-{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("g.txt"), "x\n").unwrap();
        assert_eq!(read_head(&outside.join("g.txt")), None);
    }
}
