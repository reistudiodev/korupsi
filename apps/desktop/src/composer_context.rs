//! The composer's editor-context chip (`editorContext`), as the macOS app's
//! `EditorContextInfo`: the active file, or its selection, offered with the
//! message ("main.rs:10–20"); kept, it goes to the plugin as `<id>Context`
//! ("src/main.rs#L10-20", Claude Code's form).

/// A file in the workspace, and the 1-based lines of its selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorContext {
    pub relative_path: String,
    pub lines: Option<(usize, usize)>,
}

impl EditorContext {
    /// What goes into the message: "src/main.rs#L10-20".
    pub fn reference(&self) -> String {
        match self.lines {
            None => self.relative_path.clone(),
            Some((a, b)) if a == b => format!("{}#L{a}", self.relative_path),
            Some((a, b)) => format!("{}#L{a}-{b}", self.relative_path),
        }
    }

    /// What the chip says: "main.rs:10–20".
    pub fn title(&self) -> String {
        let name = self.relative_path.rsplit(['/', '\\']).next().unwrap_or(&self.relative_path);
        match self.lines {
            None => name.to_owned(),
            Some((a, b)) if a == b => format!("{name}:{a}"),
            Some((a, b)) => format!("{name}:{a}\u{2013}{b}"),
        }
    }

    fn whole_file(&self) -> Self {
        EditorContext { relative_path: self.relative_path.clone(), lines: None }
    }
}

/// The chip, as `contextFile` / `contextSelection` allow (both by default):
/// without the file, only a selection shows; without the selection, only
/// the file.
pub fn choose(found: Option<&EditorContext>, with_file: bool, with_selection: bool) -> Option<EditorContext> {
    let found = found?;
    match (found.lines.is_some(), with_file, with_selection) {
        (true, _, true) => Some(found.clone()),
        (true, true, false) | (false, true, _) => Some(found.whole_file()),
        _ => None,
    }
}

/// The 1-based lines a selection covers, from the (0-based) lines of its
/// start and end; an end at the start of a line leaves that line out.
pub fn selected_lines(start_line: usize, end_line: usize, end_at_line_start: bool) -> (usize, usize) {
    let end = if end_at_line_start && end_line > start_line { end_line - 1 } else { end_line };
    (start_line + 1, end + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(lines: Option<(usize, usize)>) -> EditorContext {
        EditorContext { relative_path: "src/main.rs".into(), lines }
    }

    #[test]
    fn reference_and_title_name_the_file_and_its_lines() {
        assert_eq!((ctx(None).reference(), ctx(None).title()), ("src/main.rs".into(), "main.rs".into()));
        assert_eq!((ctx(Some((4, 4))).reference(), ctx(Some((4, 4))).title()), ("src/main.rs#L4".into(), "main.rs:4".into()));
        assert_eq!((ctx(Some((10, 20))).reference(), ctx(Some((10, 20))).title()), ("src/main.rs#L10-20".into(), "main.rs:10–20".into()));
    }

    #[test]
    fn the_plugins_settings_pick_file_or_selection() {
        let sel = ctx(Some((10, 20)));
        assert_eq!(choose(Some(&sel), true, true), Some(sel.clone()));
        assert_eq!(choose(Some(&sel), true, false), Some(ctx(None)), "the file without its selection");
        assert_eq!(choose(Some(&sel), false, true), Some(sel.clone()));
        assert_eq!(choose(Some(&sel), false, false), None);
        assert_eq!(choose(Some(&ctx(None)), true, true), Some(ctx(None)));
        assert_eq!(choose(Some(&ctx(None)), false, true), None, "no selection, and not the file");
        assert_eq!(choose(None, true, true), None);
    }

    #[test]
    fn a_selection_ending_at_a_line_start_leaves_that_line_out() {
        assert_eq!(selected_lines(9, 19, false), (10, 20));
        assert_eq!(selected_lines(9, 20, true), (10, 20));
        assert_eq!(selected_lines(9, 9, true), (10, 10));
    }
}
