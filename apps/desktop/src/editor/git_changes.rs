//! The open file's changes against its last commit: the gutter's bars
//! (`git_gutter`), and the commands on the change at the caret (go to the
//! next or previous one, revert it).

use korupsi_sync::LockExt;
use std::sync::Arc;

use editor_core::manager;

use super::Editor;
use crate::git_gutter;

/// Files bigger than this get no bars (a diff per edit would cost typing).
const MAX_BYTES: usize = 4 * 1024 * 1024;

impl Editor {
    /// Brings the bars up to date with the text; true when they changed.
    pub fn update_git_marks(&mut self) -> bool {
        let (Some(id), Some(path)) = (self.id, self.path.clone()) else { return false };
        let Some(base) = git_gutter::base(&path) else { return false };
        let Some(base) = base else {
            self.git_marks_at = None;
            return !std::mem::take(&mut self.git_marks).is_empty();
        };
        let version = manager::global().locked().version(id);
        // The text's version and which committed text: either changing
        // (an edit, a commit) redoes the diff.
        let key = version.map(|v| (v, Arc::as_ptr(&base) as usize));
        if key.is_some() && self.git_marks_at == key {
            return false;
        }
        self.git_marks_at = key;
        let now = self.rope();
        if now.len_bytes() > MAX_BYTES {
            return !std::mem::take(&mut self.git_marks).is_empty();
        }
        let marks = git_gutter::marks(&base, now.to_string().as_bytes());
        let changed = marks != self.git_marks;
        self.git_marks = marks;
        changed
    }

    /// Brings the caret line's blame up to date; true when it changed.
    pub fn update_blame(&mut self) -> bool {
        let (Some(id), Some(path)) = (self.id, self.path.clone()) else { return false };
        let (line, _) = self.caret();
        let version = manager::global().locked().version(id);
        if self.blame_for == Some((line, version)) {
            return false;
        }
        let Some(base) = self.git_base() else { return false };
        let now = self.rope();
        if now.len_bytes() > MAX_BYTES {
            return false;
        }
        let Some(text) = git_gutter::blame(&path, &base, now.to_string().as_bytes(), line) else {
            // Being read: asked again on the next tick.
            return false;
        };
        self.blame_for = Some((line, version));
        let blame = (!text.is_empty()).then_some((line, text));
        let changed = blame != self.blame;
        self.blame = blame;
        changed
    }

    fn git_base(&self) -> Option<Arc<Vec<u8>>> {
        git_gutter::base(self.path.as_deref()?).flatten()
    }

    /// Puts the committed lines back in place of the change at the caret.
    /// One undo step. False when the caret isn't on a change.
    pub fn revert_change(&mut self) -> bool {
        let Some(base) = self.git_base() else { return false };
        let rope = self.rope();
        let now = rope.to_string();
        let changes = git_gutter::changes(&base, now.as_bytes());
        let (line, _) = self.caret();
        let Some(c) = git_gutter::change_at(&changes, line).cloned() else { return false };
        let old = editor_core::diff::Text::new(base.to_vec());
        let old_lines: String = (c.before.start..c.before.end).map(|i| String::from_utf8_lossy(old.line(i)).into_owned()).collect();
        let total = rope.len_lines();
        let (a, b) = (c.after.start as usize, c.after.end as usize);
        let start = if a < total { rope.line_to_char(a) } else { rope.len_chars() };
        let end = if b < total { rope.line_to_char(b) } else { rope.len_chars() };
        // The last line without a line break: the committed lines' last
        // break goes too, unless the file ends after them.
        let text = if end == rope.len_chars() && b >= total && !now.ends_with('\n') {
            old_lines.strip_suffix('\n').map(str::to_owned).unwrap_or(old_lines)
        } else {
            old_lines
        };
        self.anchor = None;
        self.cursor = start;
        self.replace(start, end, &text);
        let rope = self.rope();
        self.cursor = rope.line_to_char(a.min(rope.len_lines().saturating_sub(1)));
        true
    }

    /// The change on `line` against the last commit, for its popover: the
    /// line it starts on, the committed lines it replaced and the lines now.
    pub fn change_on(&self, line: usize) -> Option<(usize, Vec<String>, Vec<String>)> {
        let base = self.git_base()?;
        let rope = self.rope();
        let now = rope.to_string();
        let changes = git_gutter::changes(&base, now.as_bytes());
        let c = git_gutter::change_at(&changes, line)?.clone();
        let old = editor_core::diff::Text::new(base.to_vec());
        let removed = (c.before.start..c.before.end).map(|i| String::from_utf8_lossy(old.line(i)).trim_end_matches(['\n', '\r']).to_owned()).collect();
        let added = (c.after.start as usize..(c.after.end as usize).min(rope.len_lines()))
            .map(|i| rope.line(i).to_string().trim_end_matches(['\n', '\r']).to_owned())
            .collect();
        Some((c.after.start as usize, removed, added))
    }

    /// Moves the caret to the next (or previous) change, wrapping around.
    pub fn go_to_change(&mut self, back: bool) -> bool {
        let starts: Vec<usize> = self.git_marks.iter().map(|m| m.0).collect();
        if starts.is_empty() {
            return false;
        }
        let (line, _) = self.caret();
        let target = if back {
            starts.iter().rev().find(|&&s| s < line).or(starts.last())
        } else {
            starts.iter().find(|&&s| s > line).or(starts.first())
        };
        let Some(&target) = target else { return false };
        let last = self.rope().len_lines().saturating_sub(1);
        self.go_to_line(target.min(last));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_follow_edits_and_a_change_reverts() {
        let dir = crate::ui_tests::repo("git-changes", &[("f.txt", "a\nb\nc\n")]);
        let path = dir.join("f.txt");
        std::fs::write(&path, "a\nB\nc\nd\n").unwrap();
        let mut e = Editor::new();
        e.open(&path, None).unwrap();
        // The committed text is read on another thread.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while git_gutter::base(&path).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(e.update_git_marks());
        assert_eq!(e.git_marks, vec![(1, 2, git_gutter::Mark::Modified), (3, 4, git_gutter::Mark::Added)]);
        assert!(!e.update_git_marks(), "same text, same bars");

        e.go_to_change(false);
        assert_eq!(e.caret().0, 1);
        e.go_to_change(false);
        assert_eq!(e.caret().0, 3);
        e.go_to_change(false);
        assert_eq!(e.caret().0, 1, "wraps");

        assert!(e.revert_change());
        assert_eq!(e.rope().to_string(), "a\nb\nc\nd\n");
        e.update_git_marks();
        assert_eq!(e.git_marks, vec![(3, 4, git_gutter::Mark::Added)]);
        e.go_to_line(3);
        assert!(e.revert_change());
        assert_eq!(e.rope().to_string(), "a\nb\nc\n", "an added line goes");
        e.update_git_marks();
        assert!(e.git_marks.is_empty());
        e.undo(false);
        assert_eq!(e.rope().to_string(), "a\nb\nc\nd\n", "one undo step");
    }
}
