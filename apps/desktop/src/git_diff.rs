//! Source Control's diff view, as the macOS app's `GitDiffView`: a changed
//! file's working tree against the index (Changes) or the index against
//! HEAD (Staged), over the editor. Each hunk can be staged (or unstaged)
//! on its own, and any lines can be picked — click a changed line,
//! ⇧-click to extend, ⌘-click (Ctrl-click) to add or remove one — then
//! staged, unstaged or discarded. The diff lives in Rust (`LineDiff`); the
//! list asks for the rows on screen only, so a huge diff opens at once.
//! Unified (one column) or Split (before | after side by side); the choice
//! stays for the next diff opened.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor_core::diff::{Layout, RowKind};
use korupsi_git::staging::FileDiff;
use korupsi_git::Git;
use slint::{Model, ModelNotify, ModelRc, SharedString};

use crate::GitDiffRow;

pub struct DiffView {
    pub root: PathBuf,
    /// Repository-relative.
    pub path: String,
    /// The index against HEAD (Staged), else the working tree against the index.
    pub staged: bool,
    pub file: FileDiff,
    /// Picked lines, as change ids (see `editor_core::diff`).
    pub selected: BTreeSet<u64>,
    /// The row a ⇧-click extends from.
    anchor: Option<u64>,
}

crate::window::window_local! {
    static VIEW: RefCell<Option<DiffView>> = const { RefCell::new(None) };
    static SPLIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MODEL: Rc<Rows> = Rc::new(Rows { notify: ModelNotify::default() });
}

/// Reads `path`'s diff and shows it (replacing any shown).
pub fn open(root: &Path, path: &str, staged: bool) -> Result<(), String> {
    let file = Git::new(root).file_diff(path, staged).map_err(|e| e.to_string())?;
    VIEW.with(|v| *v.borrow_mut() = Some(DiffView { root: root.to_path_buf(), path: path.into(), staged, file, selected: BTreeSet::new(), anchor: None }));
    changed();
    Ok(())
}

/// Reads the shown file's diff again (after staging, or a change on disk);
/// picked lines that are still there stay picked.
pub fn reload() -> Result<(), String> {
    let Some((root, path, staged)) = with(|v| (v.root.clone(), v.path.clone(), v.staged)) else { return Ok(()) };
    let file = Git::new(&root).file_diff(&path, staged).map_err(|e| e.to_string())?;
    VIEW.with(|v| {
        if let Some(v) = v.borrow_mut().as_mut() {
            let ids: Vec<u64> = file.diff.all_ids().into_iter().flatten().collect();
            v.selected.retain(|id| ids.contains(id));
            v.file = file;
            v.anchor = None;
        }
    });
    changed();
    Ok(())
}

pub fn close() {
    VIEW.with(|v| *v.borrow_mut() = None);
    changed();
}

pub fn with<T>(f: impl FnOnce(&DiffView) -> T) -> Option<T> {
    VIEW.with(|v| v.borrow().as_ref().map(f))
}

fn with_mut<T>(f: impl FnOnce(&mut DiffView) -> T) -> Option<T> {
    VIEW.with(|v| v.borrow_mut().as_mut().map(f))
}

/// Split (true) or Unified layout.
pub fn split() -> bool {
    SPLIT.with(|s| s.get())
}

pub fn set_split(on: bool) {
    SPLIT.with(|s| s.set(on));
    with_mut(|v| v.anchor = None);
    changed();
}

fn layout() -> Layout {
    if split() { Layout::Split } else { Layout::Unified }
}

/// The rows, for the window (the same model every time).
pub fn rows() -> ModelRc<GitDiffRow> {
    MODEL.with(|m| ModelRc::from(m.clone() as Rc<dyn Model<Data = GitDiffRow>>))
}

fn changed() {
    MODEL.with(|m| m.notify.reset());
}

/// The change id a cell shows, if it's a changed line.
fn cell_id(v: &DiffView, cell: editor_core::diff::Cell) -> Option<u64> {
    match cell.kind {
        RowKind::Removed => Some(cell.line as u64),
        RowKind::Added => Some(v.file.diff.added_id(cell.line)),
        _ => None,
    }
}

/// The change id a row shows: in the split layout its `right` (after)
/// side, or its left one.
fn row_id(v: &DiffView, row: u64, right: bool) -> Option<u64> {
    let r = v.file.diff.rows(layout(), row, 1).pop()?;
    if right && split() { cell_id(v, r.right) } else { cell_id(v, r.left) }
}

/// Every change id rows `a..=b` show (both sides when split).
fn ids_between(v: &DiffView, a: u64, b: u64) -> Vec<u64> {
    let rows = v.file.diff.rows(layout(), a, b - a + 1);
    rows.iter().flat_map(|r| [cell_id(v, r.left), if split() { cell_id(v, r.right) } else { None }]).flatten().collect()
}

/// A click on a row: picks that line alone (or none, when it was the only
/// one); `extend` (⇧) picks every changed line from the last click to it;
/// `toggle` (⌘/Ctrl) adds or removes it.
pub fn click(row: u64, right: bool, extend: bool, toggle: bool) {
    with_mut(|v| {
        let Some(id) = row_id(v, row, right) else { return };
        match (extend, v.anchor) {
            (true, Some(from)) => {
                let (a, b) = (from.min(row), from.max(row));
                let ids = ids_between(v, a, b);
                v.selected.extend(ids);
            }
            _ if toggle => {
                if !v.selected.remove(&id) {
                    v.selected.insert(id);
                }
                v.anchor = Some(row);
            }
            _ => {
                let only = v.selected.len() == 1 && v.selected.contains(&id);
                v.selected.clear();
                if !only {
                    v.selected.insert(id);
                }
                v.anchor = Some(row);
            }
        }
    });
    changed();
}

/// The picked lines as ranges of change ids.
fn ranges(ids: &BTreeSet<u64>) -> Vec<Range<u64>> {
    let mut out: Vec<Range<u64>> = Vec::new();
    for &id in ids {
        match out.last_mut() {
            Some(r) if r.end == id => r.end += 1,
            _ => out.push(id..id + 1),
        }
    }
    out
}

/// What the buttons do. `what`: "selected", or "hunk" with the hunk of
/// `row`. `action`: "stage" (or unstage, on the Staged side) or "discard".
pub fn apply(action: &str, what: &str, row: u64) -> Result<String, String> {
    let done = with(|v| {
        let lines = match what {
            "hunk" => {
                let hunk = v.file.diff.rows(layout(), row, 1).pop().map_or(0, |r| r.hunk as usize);
                v.file.diff.hunk_ids(hunk)
            }
            _ => ranges(&v.selected),
        };
        if lines.is_empty() {
            return Err("Pick the lines first: click a changed line (⇧-click for more).".to_owned());
        }
        let git = Git::new(&v.root);
        let count: u64 = lines.iter().map(|r| r.end - r.start).sum();
        let n = if count == 1 { "1 line".to_owned() } else { format!("{count} lines") };
        match (action, v.staged) {
            ("stage", false) => git.stage_lines(&v.file, &lines).map(|()| format!("Staged {n}")),
            ("stage", true) => git.unstage_lines(&v.file, &lines).map(|()| format!("Unstaged {n}")),
            ("discard", false) => git.discard_lines(&v.file, &lines).map(|()| format!("Discarded {n}")),
            _ => return Err("Staged lines can't be discarded: unstage them first.".to_owned()),
        }
        .map_err(|e| e.to_string())
    })
    .unwrap_or_else(|| Err("No diff is open".into()))?;
    with_mut(|v| v.selected.clear());
    reload()?;
    Ok(done)
}

/// The header: "main.rs (Working Tree)", "+3 −1", and why lines can't be
/// picked (binary, conflict), if so.
pub fn header() -> Option<(String, String, String)> {
    with(|v| {
        let name = Path::new(&v.path).file_name().map_or_else(|| v.path.clone(), |n| n.to_string_lossy().into_owned());
        let title = format!("{name} ({})", if v.staged { "Index" } else { "Working Tree" });
        let d = &v.file.diff;
        let stats = if d.binary { "binary".into() } else { format!("+{} −{}", d.added, d.removed) };
        (title, stats, v.file.line_actions_unavailable.clone().unwrap_or_default())
    })
}

struct Rows {
    notify: ModelNotify,
}

impl Model for Rows {
    type Data = GitDiffRow;

    fn row_count(&self) -> usize {
        with(|v| v.file.diff.row_count(layout()) as usize).unwrap_or(0)
    }

    fn row_data(&self, row: usize) -> Option<GitDiffRow> {
        with(|v| {
            let d = &v.file.diff;
            let r = d.rows(layout(), row as u64, 1).pop()?;
            let text = |bytes: &[u8]| -> SharedString {
                let s = String::from_utf8_lossy(&bytes[..bytes.len().min(4000)]);
                s.replace('\t', "    ").into()
            };
            let num = |n: u32| SharedString::from((n + 1).to_string());
            let mut out = GitDiffRow { hunk: r.hunk as i32, id: -1, rid: -1, rkind: 4, ..Default::default() };
            match r.left.kind {
                RowKind::Header => {
                    let h = &d.hunks[r.left.line as usize];
                    out.kind = 0;
                    out.text = format!("@@ -{},{} +{},{} @@", h.before.start + 1, h.before.len(), h.after.start + 1, h.after.len()).into();
                }
                RowKind::Context => {
                    out.kind = 1;
                    out.old = num(r.left.line);
                    out.new = num(r.right.line);
                    out.text = text(d.before.line_content(r.left.line));
                }
                RowKind::Added => {
                    out.kind = 2;
                    out.new = num(r.left.line);
                    out.text = text(d.after.line_content(r.left.line));
                    out.id = d.added_id(r.left.line) as i32;
                }
                RowKind::Removed => {
                    out.kind = 3;
                    out.old = num(r.left.line);
                    out.text = text(d.before.line_content(r.left.line));
                    out.id = r.left.line as i32;
                }
                RowKind::Empty => out.kind = 4,
            }
            // Split: the after side, beside the before side on the left.
            if split() && r.left.kind != RowKind::Header {
                out.new = SharedString::new();
                match r.right.kind {
                    RowKind::Context => {
                        out.rkind = 1;
                        out.new = num(r.right.line);
                        out.rtext = text(d.after.line_content(r.right.line));
                    }
                    RowKind::Added => {
                        out.rkind = 2;
                        out.new = num(r.right.line);
                        out.rtext = text(d.after.line_content(r.right.line));
                        out.rid = d.added_id(r.right.line) as i32;
                    }
                    _ => out.rkind = 4,
                }
                out.rselected = out.rid >= 0 && v.selected.contains(&(out.rid as u64));
            }
            out.selected = out.id >= 0 && v.selected.contains(&(out.id as u64));
            Some(out)
        })
        .flatten()
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_tests::{git_out, repo};

    #[test]
    fn stages_a_hunk_then_single_lines() {
        let before: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let dir = repo("diff", &[("f.txt", &before)]);
        // Two hunks: line 2 and line 25 changed.
        let after = before.replace("line 2\n", "line two\n").replace("line 25\n", "line twenty-five\nextra\n");
        std::fs::write(dir.join("f.txt"), &after).unwrap();

        open(&dir, "f.txt", false).unwrap();
        let rows = MODEL.with(|m| m.clone());
        let all: Vec<GitDiffRow> = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).collect();
        assert_eq!(all.iter().filter(|r| r.kind == 0).count(), 2);
        assert_eq!(header().unwrap().1, "+3 −2");

        // Split: removed on the left, added beside it on the right.
        set_split(true);
        let split_rows: Vec<GitDiffRow> = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).collect();
        let pair = split_rows.iter().position(|r| r.kind == 3 && r.rkind == 2).expect("a changed pair");
        assert_eq!(split_rows[pair].text, "line 2");
        assert_eq!(split_rows[pair].rtext, "line two");
        click(pair as u64, true, false, false);
        assert!(rows.row_data(pair).unwrap().rselected && !rows.row_data(pair).unwrap().selected, "the right side's line");
        with_mut(|v| v.selected.clear());
        set_split(false);

        // Stage the first hunk only.
        let first_header = all.iter().position(|r| r.kind == 0).unwrap();
        assert_eq!(apply("stage", "hunk", first_header as u64).unwrap(), "Staged 2 lines");
        let staged = git_out(&dir, &["diff", "--cached"]);
        assert!(staged.contains("+line two") && !staged.contains("twenty-five"));

        // Pick one added line of what's left and stage it.
        let rows_now: Vec<GitDiffRow> = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).collect();
        let extra = rows_now.iter().position(|r| r.text == "extra").unwrap();
        click(extra as u64, false, false, false);
        assert!(rows.row_data(extra).unwrap().selected);
        assert_eq!(apply("stage", "selected", 0).unwrap(), "Staged 1 line");
        let staged = git_out(&dir, &["diff", "--cached"]);
        assert!(staged.contains("+extra") && !staged.contains("+line twenty-five"));

        // Discard the rest: the file then matches the index.
        let rows_now: Vec<GitDiffRow> = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).collect();
        let h = rows_now.iter().position(|r| r.kind == 0).unwrap();
        apply("discard", "hunk", h as u64).unwrap();
        assert!(git_out(&dir, &["diff"]).is_empty());
        assert_eq!(rows.row_count(), 0);

        // The Staged side: unstage the "extra" line again.
        open(&dir, "f.txt", true).unwrap();
        let staged_rows: Vec<GitDiffRow> = (0..rows.row_count()).filter_map(|i| rows.row_data(i)).collect();
        let extra = staged_rows.iter().position(|r| r.text == "extra").unwrap();
        click(extra as u64, false, false, true);
        assert_eq!(apply("stage", "selected", 0).unwrap(), "Unstaged 1 line");
        assert!(!git_out(&dir, &["diff", "--cached"]).contains("+extra"));
        assert!(apply("discard", "hunk", 0).is_err());
        close();
        assert_eq!(rows.row_count(), 0);
    }

    #[test]
    fn shift_click_picks_a_run_of_lines() {
        let dir = repo("diff-shift", &[("f.txt", "a\nb\nc\n")]);
        std::fs::write(dir.join("f.txt"), "A\nB\nC\n").unwrap();
        open(&dir, "f.txt", false).unwrap();
        // Rows: header, -a, -b, -c, +A, +B, +C.
        click(1, false, false, false);
        click(5, false, true, false);
        assert_eq!(with(|v| v.selected.len()), Some(5));
        click(5, false, false, true);
        assert_eq!(with(|v| v.selected.len()), Some(4));
        assert_eq!(ranges(&[1, 2, 3, 5].into_iter().collect()), vec![1..4, 5..6]);
        close();
    }
}
