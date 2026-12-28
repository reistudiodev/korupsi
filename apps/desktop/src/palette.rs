//! The command palette (Cmd/Ctrl+P, Cmd/Ctrl+Shift+P) and the app-wide
//! keybindings, matching the macOS app's `CommandPaletteView`: without ">"
//! the query finds files (ranked) and commands, with ">" commands only;
//! every typed word must appear, in any order.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    QuickOpen,
    ShowCommands,
    OpenFolder,
    OpenRecent(PathBuf),
    OpenFile(PathBuf),
    Save,
    CloseEditor,
    Undo,
    Redo,
    SelectAll,
    Find,
    FindNext,
    FindPrevious,
    FindInFiles,
    /// A sidebar view: 0 Explorer … 4 Plugins.
    ShowView(i32),
    NewTerminal,
    CloseTerminal,
    ToggleTerminal,
    FocusEditor,
    ToggleMarkdownPreview,
    ToggleMarkdownSplit,
    /// A place to open: file, 0-based line, UTF-16 column and length to select.
    OpenLocation(PathBuf, usize, usize, usize),
    /// Rename Symbol's new name (the palette asked for it).
    Rename(String),
    /// A Quick Fix offered (its index in `navigate`'s list).
    CodeAction(usize),
    /// Start a launch.json configuration (name, without debugging).
    Debug(String, bool),
    /// A Source Control command (`git_menu::COMMANDS` id).
    Git(String),
    /// A picker's choice for a Source Control command: (command id, value).
    GitPick(String, String),
    /// A Korupsi Bot action (its plugin's action string), run in Agent mode.
    Agent(String),
    /// Agent mode navigation that needs the roster as shown
    /// (`agent-next-bot`, `agent-bot-3`, … see [`AGENT_SHORTCUTS`]).
    AgentNav(String),
    /// The keyboard shortcuts sheet.
    ShowShortcuts,
    /// Go to Line: the palette, at ":".
    GoToLinePrompt,
    /// To a 1-based line and (optional) column of the open file.
    GoToLine(usize, Option<usize>),
    /// An editor command run by its menu id (`move-line-up`, …).
    Editor(&'static str),
    /// A Settings row: its category's id and the row's title,
    /// shown lit as if searched for.
    OpenSetting(usize, String),
}

/// The editor's line commands: (menu id, title, shortcut on macOS, elsewhere).
pub const EDITOR_COMMANDS: &[(&str, &str, &str, &str)] = &[
    ("move-line-up", "Move Line Up", "⌥↑", "Alt+Up"),
    ("move-line-down", "Move Line Down", "⌥↓", "Alt+Down"),
    ("copy-line-up", "Copy Line Up", "⇧⌥↑", "Shift+Alt+Up"),
    ("copy-line-down", "Copy Line Down", "⇧⌥↓", "Shift+Alt+Down"),
    ("delete-line", "Delete Line", "⇧⌘K", "Ctrl+Shift+K"),
    ("join-lines", "Join Lines", "⌃J", "Ctrl+J"),
    ("insert-line-below", "Insert Line Below", "⌘↩", "Ctrl+Enter"),
    ("insert-line-above", "Insert Line Above", "⇧⌘↩", "Ctrl+Shift+Enter"),
    ("indent-lines", "Indent Line", "⇥", "Tab"),
    ("outdent-lines", "Outdent Line", "⇧⇥", "Shift+Tab"),
    ("next-change", "Go to Next Change", "⌥F5", "Alt+F5"),
    ("previous-change", "Go to Previous Change", "⇧⌥F5", "Shift+Alt+F5"),
    ("revert-change", "Revert Change", "", ""),
    ("toggle-blame", "Toggle Inline Blame", "", ""),
    ("toggle-blame-gutter", "Toggle Blame Annotations", "", ""),
    ("toggle-inlay-hints", "Toggle Inlay Hints", "", ""),
    ("toggle-word-wrap", "Toggle Word Wrap", "⌥Z", "Alt+Z"),
    ("zoom-in", "Editor: Zoom In", "⌘=", "Ctrl+="),
    ("zoom-out", "Editor: Zoom Out", "⌘-", "Ctrl+-"),
    ("zoom-reset", "Editor: Reset Zoom", "⌘0", "Ctrl+0"),
    ("toggle-indent", "Change Indentation (Spaces / Tabs)", "", ""),
    ("toggle-eol", "Change End of Line Sequence (LF / CRLF)", "", ""),
    ("inline-edit", "AI: Inline Edit…", "⌘K", "Ctrl+K"),
    ("fix-with-ai", "AI: Fix Diagnostics with Makelar", "", ""),
    ("fix-terminal-with-ai", "AI: Fix Terminal Error with Makelar", "", ""),
    ("send-review-comments", "AI: Send Review Comments to Makelar", "", ""),
    ("quote-in-chat", "AI: Add Selection to Chat", "⌘L", "Ctrl+Alt+L"),
    ("browser-preview", "View: Browser", "⇧⌘B", "Ctrl+Shift+B"),
    ("dictate", "Voice: Start / Stop Dictation", "⌥⌘D", "Ctrl+Alt+D"),
    ("check-updates", "App: Check for Updates…", "", ""),
    ("import-vscode-theme", "Preferences: Import VS Code Theme…", "", ""),
    ("open-keybindings-json", "Preferences: Open Keyboard Shortcuts (JSON)", "", ""),
    ("format-document", "Format Document", "⇧⌥F", "Shift+Alt+F"),
    ("add-next-occurrence", "Add Selection to Next Find Match", "⌘D", "Ctrl+D"),
    ("skip-occurrence", "Move Last Selection to Next Find Match", "", ""),
    ("select-all-occurrences", "Select All Occurrences", "⇧⌘L", "Ctrl+Shift+L"),
    ("add-cursor-above", "Add Cursor Above", "⌥⌘↑", "Ctrl+Alt+Up"),
    ("add-cursor-below", "Add Cursor Below", "⌥⌘↓", "Ctrl+Alt+Down"),
    ("toggle-problems", "Toggle Problems Panel", "⇧⌘M", "Ctrl+Shift+M"),
    ("show-problems", "Go to Problem…", "", ""),
    ("next-problem", "Go to Next Problem", "F8", "F8"),
    ("previous-problem", "Go to Previous Problem", "⇧F8", "Shift+F8"),
    ("go-to-definition", "Go to Definition", "F12", "F12"),
    ("go-to-type-definition", "Go to Type Definition", "", ""),
    ("go-to-implementation", "Go to Implementations", "", ""),
    ("find-references", "Find All References", "⇧F12", "Shift+F12"),
    ("rename-symbol", "Rename Symbol", "F2", "F2"),
    ("quick-fix", "Quick Fix…", "⌘.", "Ctrl+."),
    ("document-symbols", "Go to Symbol in File…", "⇧⌘O", "Ctrl+Shift+O"),
    ("workspace-symbols", "Go to Symbol in Workspace…", "⌘T", "Ctrl+T"),
];

/// The split editor's commands (View menu): (menu action, title, macOS
/// shortcut, elsewhere).
pub const PANE_COMMANDS: [(&str, &str, &str, &str); 5] = [
    ("split-right", "Split Editor Right", "⌥⌘\\", "Ctrl+Alt+\\"),
    ("split-down", "Split Editor Down", "", ""),
    ("focus-other-pane", "Focus Other Pane", "", ""),
    ("move-to-other-pane", "Move Editor to Other Pane", "", ""),
    ("join-panes", "Join Panes", "", ""),
];

/// Agent mode's shortcuts, also the Agent menu in app.slint (keep both in
/// step): (menu action, title, modifiers, key). "cmd" is Command on macOS
/// and Ctrl elsewhere.
pub const AGENT_SHORTCUTS: &[(&str, &str, &str, &str)] = &[
    ("agent-new-bot", "New Bot…", "alt+cmd", "N"),
    ("agent-new-thread", "New Thread with This Bot", "cmd", "T"),
    ("agent-prev-bot", "Previous Bot", "alt+cmd", "↑"),
    ("agent-next-bot", "Next Bot", "alt+cmd", "↓"),
    ("agent-prev-thread", "Previous Thread", "shift+alt+cmd", "↑"),
    ("agent-next-thread", "Next Thread", "shift+alt+cmd", "↓"),
    ("agent-bot-1", "Jump to Bot 1–9 in the Roster", "alt+cmd", "1…9"),
    ("agent-shortcuts", "Keyboard Shortcuts", "alt+cmd", "/"),
];

/// "⇧⌥⌘↓" on macOS, "Ctrl+Shift+Alt+↓" elsewhere.
pub fn chord_label(mods: &str, key: &str) -> String {
    let has = |m: &str| mods.split('+').any(|x| x == m);
    if cfg!(target_os = "macos") {
        format!("{}{}{}{key}", if has("shift") { "⇧" } else { "" }, if has("alt") { "⌥" } else { "" }, if has("cmd") { "⌘" } else { "" })
    } else {
        let mut parts = Vec::new();
        if has("cmd") {
            parts.push("Ctrl");
        }
        if has("shift") {
            parts.push("Shift");
        }
        if has("alt") {
            parts.push("Alt");
        }
        parts.push(key);
        parts.join("+")
    }
}

/// The index `delta` away from `current` in a list of `len`, wrapping;
/// the first (or last, going back) when nothing is current.
pub fn step(len: usize, current: Option<usize>, delta: i32) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let n = len as i64;
    Some(match current {
        Some(i) => (i as i64 + delta as i64).rem_euclid(n) as usize,
        None if delta < 0 => len - 1,
        None => 0,
    })
}

/// Every command that has a shortcut, grouped, for the shortcuts sheet.
pub fn shortcut_sheet(recent: &[PathBuf], current: &Path) -> Vec<Command> {
    let mut out: Vec<Command> = AGENT_SHORTCUTS
        .iter()
        .map(|(id, title, mods, key)| Command {
            category: "Agent",
            title: (*title).to_owned(),
            shortcut: Some(chord_label(mods, key)),
            action: if *id == "agent-shortcuts" { Action::ShowShortcuts } else { Action::AgentNav((*id).to_owned()) },
        })
        .collect();
    out.extend(commands(recent, current).into_iter().filter(|c| c.shortcut.is_some()));
    for c in out.iter_mut() {
        c.title = format!("{}  —  {}", c.title, c.shortcut.clone().unwrap_or_default());
    }
    out
}

/// One keybinding, written once for every OS: "cmd" is Command on macOS
/// and Ctrl elsewhere.
pub struct Binding {
    pub key: char,
    pub shift: bool,
    pub action: Action,
}

/// Shortcuts that work wherever the focus is (editor or terminal). The
/// editing keys (save, undo, find…) belong to the editor and are listed in
/// `commands` only for their labels.
pub fn global_bindings() -> Vec<Binding> {
    let b = |key, shift, action| Binding { key, shift, action };
    vec![
        b('p', false, Action::QuickOpen),
        b('p', true, Action::ShowCommands),
        b('f', true, Action::FindInFiles),
        b('e', true, Action::ShowView(0)),
        b('d', true, Action::ShowView(3)),
        b('x', true, Action::ShowView(4)),
        b('`', false, Action::ToggleTerminal),
        b('`', true, Action::NewTerminal),
        b('1', false, Action::FocusEditor),
        b('v', true, Action::ToggleMarkdownPreview),
    ]
}

/// The global action for Cmd/Ctrl(+Shift)+`c`, if any.
pub fn global_action(c: char, shift: bool) -> Option<Action> {
    let c = c.to_ascii_lowercase();
    // Shift+` arrives as "~" on most layouts.
    let (c, shift) = if c == '~' { ('`', true) } else { (c, shift) };
    global_bindings().into_iter().find(|b| b.key == c && b.shift == shift).map(|b| b.action)
}

/// "⇧⌘P" on macOS, "Ctrl+Shift+P" elsewhere.
pub fn shortcut_label(key: char, shift: bool) -> String {
    let key = key.to_ascii_uppercase();
    if cfg!(target_os = "macos") {
        format!("{}⌘{key}", if shift { "⇧" } else { "" })
    } else {
        format!("Ctrl+{}{key}", if shift { "Shift+" } else { "" })
    }
}

pub struct Command {
    pub category: &'static str,
    pub title: String,
    /// Its shortcut, as shown ("⇧⌘P").
    pub shortcut: Option<String>,
    pub action: Action,
}

/// Every command, in the order the empty palette lists them.
pub fn commands(recent: &[PathBuf], current: &Path) -> Vec<Command> {
    let c = |category, title: &str, shortcut: Option<(char, bool)>, action| Command {
        category,
        title: title.to_owned(),
        shortcut: shortcut.map(|(k, s)| shortcut_label(k, s)),
        action,
    };
    let mut out = vec![
        c("File", "Go to File…", Some(('p', false)), Action::QuickOpen),
        Command {
            category: "Go",
            title: "Go to Line/Column…".into(),
            shortcut: Some(if cfg!(target_os = "macos") { "⌃G" } else { "Ctrl+L" }.into()),
            action: Action::GoToLinePrompt,
        },
        c("File", "Open Folder…", None, Action::OpenFolder),
        c("File", "Save", Some(('s', false)), Action::Save),
        c("File", "Close Editor", Some(('w', false)), Action::CloseEditor),
        c("Edit", "Undo", Some(('z', false)), Action::Undo),
        c("Edit", "Redo", Some(('z', true)), Action::Redo),
        c("Edit", "Select All", Some(('a', false)), Action::SelectAll),
        c("Edit", "Find in Current File…", Some(('f', false)), Action::Find),
        c("Edit", "Find Next Match", Some(('g', false)), Action::FindNext),
        c("Edit", "Find Previous Match", Some(('g', true)), Action::FindPrevious),
        c("Search", "Find in Files", Some(('f', true)), Action::FindInFiles),
        c("View", "Show Explorer", Some(('e', true)), Action::ShowView(0)),
        c("View", "Show Search", None, Action::ShowView(1)),
        c("View", "Show Source Control", None, Action::ShowView(2)),
        c("View", "Show Run and Debug", Some(('d', true)), Action::ShowView(3)),
        c("View", "Show Plugins", Some(('x', true)), Action::ShowView(4)),
        c("View", "Toggle Markdown Preview", Some(('v', true)), Action::ToggleMarkdownPreview),
        c("View", "Toggle Markdown Side-by-Side Split", None, Action::ToggleMarkdownSplit),
        c("View", "Focus Editor", Some(('1', false)), Action::FocusEditor),
        c("View", "Toggle Terminal", Some(('`', false)), Action::ToggleTerminal),
        c("Terminal", "New Terminal", Some(('`', true)), Action::NewTerminal),
        c("Terminal", "Close Terminal", None, Action::CloseTerminal),
    ];
    for &(id, title, mac, other) in EDITOR_COMMANDS {
        let key = if cfg!(target_os = "macos") { mac } else { other };
        out.push(Command { category: "Edit", title: title.into(), shortcut: (!key.is_empty()).then(|| key.into()), action: Action::Editor(id) });
    }
    for &(id, title, mac, other) in &PANE_COMMANDS {
        let key = if cfg!(target_os = "macos") { mac } else { other };
        out.push(Command { category: "View", title: title.into(), shortcut: (!key.is_empty()).then(|| key.into()), action: Action::Editor(id) });
    }
    for g in crate::git_menu::COMMANDS {
        out.push(Command { category: "Git", title: g.title.to_owned(), shortcut: None, action: Action::Git(g.id.to_owned()) });
    }
    for folder in recent.iter().filter(|f| f.as_path() != current) {
        let name = folder.file_name().map_or_else(|| folder.display().to_string(), |n| n.to_string_lossy().into_owned());
        out.push(Command {
            category: "Open Recent",
            title: format!("{name} — {}", folder.display()),
            shortcut: None,
            action: Action::OpenRecent(folder.clone()),
        });
    }
    out
}

/// Korupsi Bot's commands: the fixed ones, and from its `_bot_host`
/// snapshot (when this window has it) one per bot, open thread and group.
pub fn agent_commands(snapshot: Option<&serde_json::Value>) -> Vec<Command> {
    let c = |title: String, action: &str| Command { category: "Korupsi Bot", title, shortcut: None, action: Action::Agent(action.to_owned()) };
    let all_paused = snapshot.is_some_and(|v| v["allPaused"] == true);
    let mut out = vec![
        c("Open Agent Mode".into(), "open_roster"),
        Command { category: "Korupsi Bot", title: "Keyboard Shortcuts".into(), shortcut: Some(chord_label("alt+cmd", "/")), action: Action::ShowShortcuts },
        c("New Bot…".into(), "open_new_bot"),
        c(if all_paused { "Resume Every Bot" } else { "Pause Every Bot" }.into(), "toggle_pause_all"),
        c("Mark All Conversations as Read".into(), "mark_all_read"),
        c("Show Automations".into(), "open_automations"),
        c("Show Skills".into(), "open_skills"),
        c("Show Groups".into(), "open_rooms"),
        c("Show Team Map".into(), "open_team_map"),
        c("Show Today".into(), "open_today"),
        c("Show Templates".into(), "open_templates"),
        c("Show MCP Servers".into(), "open_mcp_servers"),
        c("Show Inbox, Insights & Vault".into(), "open_insights"),
        c("Show Korupsi Bot Settings".into(), "open_settings"),
    ];
    let Some(v) = snapshot else { return out };
    let str_of = |x: &serde_json::Value, k: &str| x[k].as_str().unwrap_or_default().to_owned();
    let active = str_of(v, "activeBotId");
    let bots = v["bots"].as_array().cloned().unwrap_or_default();
    if let Some(bot) = bots.iter().find(|b| b["id"].as_str() == Some(active.as_str())) {
        out.push(c(format!("New Thread with {}", str_of(bot, "name")), &format!("new_thread:{active}")));
        for t in v["activeThreads"].as_array().into_iter().flatten().filter(|t| t["open"] != true) {
            let title = str_of(t, "title");
            let title = if title.trim().is_empty() { "Untitled thread".to_owned() } else { title };
            out.push(c(format!("Open Thread: {title} ({})", str_of(bot, "name")), &format!("open_thread:{active}:{}", str_of(t, "id"))));
        }
    }
    for b in bots.iter().filter(|b| b["archived"] != true) {
        let title = str_of(b, "title");
        let name = if title.is_empty() { str_of(b, "name") } else { format!("{} — {title}", str_of(b, "name")) };
        out.push(c(format!("Go to Bot: {name}"), &format!("open_bot:{}", str_of(b, "id"))));
    }
    for r in v["rooms"].as_array().into_iter().flatten() {
        out.push(c(format!("Go to Group: {}", str_of(r, "name")), &format!("open_room:{}", str_of(r, "id"))));
    }
    out
}

/// A workspace file the palette can open.
pub struct FileEntry {
    pub name: String,
    pub rel: String,
    pub path: PathBuf,
}

/// The workspace's files, `.gitignore`-aware, capped (a palette over a
/// home folder must still open at once).
pub fn files(root: &Path) -> Vec<FileEntry> {
    const MAX: usize = 50_000;
    ignore::WalkBuilder::new(root)
        .hidden(true)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .take(MAX)
        .map(|e| {
            let path = e.into_path();
            FileEntry {
                name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                rel: path.strip_prefix(root).unwrap_or(&path).to_string_lossy().into_owned(),
                path,
            }
        })
        .collect()
}

/// What `kind` a row is drawn as.
pub const KIND_COMMAND: i32 = 0;
pub const KIND_FILE: i32 = 1;
pub const KIND_FOLDER: i32 = 2;

#[derive(Clone)]
pub struct Row {
    pub title: String,
    pub detail: String,
    pub shortcut: String,
    pub kind: i32,
    pub action: Action,
}

fn command_row(c: &Command) -> Row {
    Row {
        // A picker's rows (no category) are only their names.
        title: if c.category.is_empty() { c.title.clone() } else { format!("{}: {}", c.category, c.title) },
        detail: String::new(),
        shortcut: c.shortcut.clone().unwrap_or_default(),
        kind: if matches!(c.action, Action::OpenRecent(_)) { KIND_FOLDER } else { KIND_COMMAND },
        action: c.action.clone(),
    }
}

/// The palette's rows for `query`.
pub fn filter(query: &str, files: &[FileEntry], commands: &[Command]) -> Vec<Row> {
    let raw = query.trim();
    if let Some(rest) = raw.strip_prefix(':') {
        return go_to_line_row(rest).into_iter().collect();
    }
    let (only_commands, q) = match raw.strip_prefix('>') {
        Some(rest) => (true, rest.trim().to_lowercase()),
        None => (false, raw.to_lowercase()),
    };
    let words: Vec<&str> = q.split_whitespace().collect();
    let command_rows = commands
        .iter()
        .filter(|c| {
            let hay = format!("{} {}", c.category, c.title).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .map(command_row);
    if words.is_empty() || only_commands {
        return command_rows.collect();
    }

    // Files: name starts with the word, then name contains it, then the
    // path does (one word); with several, every word in the path.
    let (mut first, mut second, mut third) = (Vec::new(), Vec::new(), Vec::new());
    for f in files {
        let name = f.name.to_lowercase();
        let rel = f.rel.to_lowercase();
        if let [w] = words.as_slice() {
            if name.starts_with(w) {
                first.push(f);
            } else if name.contains(w) {
                second.push(f);
            } else if rel.contains(w) {
                third.push(f);
            }
        } else if words.iter().all(|w| rel.contains(w)) {
            if words.iter().all(|w| name.contains(w)) {
                second.push(f);
            } else {
                third.push(f);
            }
        }
    }
    let file_rows = first.into_iter().chain(second).chain(third).take(80).map(|f| Row {
        title: f.name.clone(),
        detail: Path::new(&f.rel).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        shortcut: String::new(),
        kind: KIND_FILE,
        action: Action::OpenFile(f.path.clone()),
    });
    file_rows.chain(command_rows).collect()
}

/// ":12" or ":12:5" (also "12,5"): the row that goes there.
fn go_to_line_row(rest: &str) -> Option<Row> {
    let mut parts = rest.trim().splitn(2, [':', ',']);
    let line = parts.next()?.trim();
    let title = |t: String| Row { title: t, detail: String::new(), shortcut: String::new(), kind: KIND_COMMAND, action: Action::GoToLinePrompt };
    if line.is_empty() {
        return Some(title("Type a line number, then a column after \":\" (12:5)".into()));
    }
    let line: usize = line.parse().ok().filter(|n| *n > 0)?;
    let col: Option<usize> = parts.next().and_then(|c| c.trim().parse().ok()).filter(|n| *n > 0);
    let label = match col {
        Some(c) => format!("Go to line {line}, column {c}"),
        None => format!("Go to line {line}"),
    };
    Some(Row { action: Action::GoToLine(line, col), ..title(label) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colon_goes_to_a_line() {
        let rows = filter(":12:5", &[], &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].action, Action::GoToLine(12, Some(5)));
        assert_eq!(filter(": 7", &[], &[])[0].action, Action::GoToLine(7, None));
        assert_eq!(filter(":", &[], &[])[0].action, Action::GoToLinePrompt);
        assert!(filter(":abc", &[], &[]).is_empty());
    }

    fn file(rel: &str) -> FileEntry {
        FileEntry { name: rel.rsplit('/').next().unwrap().into(), rel: rel.into(), path: PathBuf::from(rel) }
    }

    #[test]
    fn files_rank_by_name_then_path_and_commands_follow() {
        let files = [file("src/editor.rs"), file("docs/mainline.md"), file("src/main.rs"), file("main/notes.txt")];
        let cmds = commands(&[], Path::new("/"));
        let titles: Vec<String> = filter("main", &files, &cmds).into_iter().map(|r| r.title).collect();
        // Both names start with "main": they keep their order, like the macOS palette.
        assert_eq!(&titles[..3], ["mainline.md", "main.rs", "notes.txt"]);
        assert!(!titles.contains(&"editor.rs".to_owned()));

        let save = filter("file sav", &files, &cmds);
        assert_eq!(save.len(), 1);
        assert_eq!(save[0].action, Action::Save);
    }

    #[test]
    fn greater_than_means_commands_only() {
        let files = [file("save.rs")];
        let rows = filter("> save", &files, &commands(&[], Path::new("/")));
        assert!(rows.iter().all(|r| r.kind == KIND_COMMAND));
        assert_eq!(rows[0].action, Action::Save);
        // Empty: every command, no files.
        assert_eq!(filter("", &files, &commands(&[], Path::new("/"))).len(), commands(&[], Path::new("/")).len());
    }

    #[test]
    fn bindings_and_labels() {
        assert_eq!(global_action('P', true), Some(Action::ShowCommands));
        assert_eq!(global_action('~', false), Some(Action::NewTerminal));
        assert_eq!(global_action('s', false), None);
        let label = shortcut_label('p', true);
        assert!(label == "⇧⌘P" || label == "Ctrl+Shift+P");
    }

    #[test]
    fn agent_navigation_wraps_around_the_roster() {
        assert_eq!(step(3, Some(2), 1), Some(0));
        assert_eq!(step(3, Some(0), -1), Some(2));
        assert_eq!(step(3, None, 1), Some(0));
        assert_eq!(step(3, None, -1), Some(2));
        assert_eq!(step(0, None, 1), None);
        if cfg!(target_os = "macos") {
            assert_eq!(chord_label("shift+alt+cmd", "↓"), "⇧⌥⌘↓");
        } else {
            assert_eq!(chord_label("shift+alt+cmd", "↓"), "Ctrl+Shift+Alt+↓");
        }
        let sheet = shortcut_sheet(&[], Path::new("/"));
        assert!(sheet.iter().any(|c| c.category == "Agent" && c.title.starts_with("Next Bot")));
        assert!(sheet.iter().any(|c| c.title.starts_with("Go to File")), "the app's own shortcuts are listed too");
        assert!(sheet.iter().all(|c| c.shortcut.is_some()));
    }

    #[test]
    fn korupsi_bot_commands_name_its_bots_threads_and_groups() {
        let snap = serde_json::json!({
            "activeBotId": "ada",
            "allPaused": true,
            "bots": [{"id": "ada", "name": "Ada", "title": "Writer"}, {"id": "old", "name": "Old", "archived": true}],
            "activeThreads": [{"id": "t1", "title": "Launch plan", "open": true}, {"id": "t2", "title": "Draft", "open": false}],
            "rooms": [{"id": "r1", "name": "Launch"}],
        });
        let cmds = agent_commands(Some(&snap));
        let find = |t: &str| cmds.iter().find(|c| c.title == t).map(|c| c.action.clone());
        assert_eq!(find("Resume Every Bot"), Some(Action::Agent("toggle_pause_all".into())));
        assert_eq!(find("New Thread with Ada"), Some(Action::Agent("new_thread:ada".into())));
        assert_eq!(find("Open Thread: Draft (Ada)"), Some(Action::Agent("open_thread:ada:t2".into())));
        assert_eq!(find("Go to Bot: Ada — Writer"), Some(Action::Agent("open_bot:ada".into())));
        assert_eq!(find("Go to Group: Launch"), Some(Action::Agent("open_room:r1".into())));
        assert!(find("Open Thread: Launch plan (Ada)").is_none(), "the open thread isn't offered");
        assert!(!cmds.iter().any(|c| c.title.contains("Old")), "archived bots aren't offered");
        // Without the snapshot: only the fixed commands.
        assert!(agent_commands(None).iter().all(|c| !c.title.starts_with("Go to")));
        let rows = filter(">ada draft", &[], &cmds);
        assert_eq!(rows.first().map(|r| r.action.clone()), Some(Action::Agent("open_thread:ada:t2".into())));
    }

    #[test]
    fn recent_folders_skip_the_open_one() {
        let recent = [PathBuf::from("/a/one"), PathBuf::from("/b/two")];
        let cmds = commands(&recent, Path::new("/a/one"));
        let opens: Vec<_> = cmds.iter().filter(|c| matches!(c.action, Action::OpenRecent(_))).collect();
        assert_eq!(opens.len(), 1);
        assert!(opens[0].title.starts_with("two"));
    }
}
