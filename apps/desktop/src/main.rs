// Windows: a windowed app, with no console window beside it (debug builds
// keep theirs, for the logs).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! Korupsi's desktop app: a Slint window over `editor_core`, with the
//! explorer, editor, terminal and the plugins' panels.
//!
//! `korupsi-desktop [folder] [file]` opens `folder` (default: the current
//! directory) and optionally `file`. `KORUPSI_BENCH=scroll|type` drives the
//! editor every frame and reports frame times.

mod editor;
mod files;
mod find;
mod notify;
mod lsp;
mod assist;
mod navigate;
mod git_gutter;
mod format;
mod problems_view;
mod inlay;
mod inline_edit;
mod browser_preview;
mod highlight;
mod icon_map;
mod markdown;
mod palette;
mod perf;
mod plugin_editor;
mod plugin_view;
mod plugins;
mod recent;
mod render;
mod settings;
mod sidebar;
mod terminal;
mod theme;
mod vibe;
mod vibe_sheets;
mod bench;
mod chat_list;
mod scroll_memory;
mod chat_select;
mod chat_log;
mod composer_complete;
mod composer_context;
mod open_in;
mod watch;
mod workspace_fs;
mod iso_accounts;
mod git_menu;
mod git_diff;
mod git_conflict;
mod debug;
mod dictation;
mod dialog;
mod window;
mod chat_links;
mod default_browser;
mod web_panel;
mod picture;
mod composer_edit;
mod keep_awake;
mod snapshot;
mod a11y;
mod keybindings;
mod updater;
mod voice_rec;
mod quit_hold;
#[cfg(test)]
mod ui_tests;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::Key;
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

use editor::{Editor, Move};
use highlight::Languages;
use window::{in_window, window_local};

slint::include_modules!();

pub(crate) struct State {
    root: PathBuf,
    tree: files::Tree,
    languages: Languages,
    /// Open files, one tab each, and the one shown.
    editors: Vec<Editor>,
    active: usize,
    /// Shown (and typed into, to no effect) when no file is open.
    blank: Editor,
    /// A tab with unsaved changes asked to close once: closes on the second ask.
    pending_close: Option<(bool, usize)>,
    clipboard: Option<arboard::Clipboard>,
    /// The editor asked for the find bar (Cmd/Ctrl+F) / the Open Folder dialog (Cmd/Ctrl+O).
    want_find: bool,
    /// Go to Line (Ctrl+G on macOS, Ctrl+L elsewhere): the palette, at ":".
    want_goto: bool,
    /// The caret line's blame after it (Edit ▸ Line ▸ Toggle Inline Blame).
    inline_blame: bool,
    /// Blame annotations in the gutter for every line.
    blame_gutter: bool,

    want_open: bool,
    /// Save was asked for a file that changed on disk: ask which to keep.
    want_save_conflict: bool,
    recent: recent::Recent,
    /// The last mouse-down (when, line, col, click count): double and triple clicks.
    last_press: Option<(Instant, usize, usize, u8)>,
    pub(crate) status: String,
    /// What the explorer's name field is for.
    prompt: Option<Prompt>,
    /// The palette's files (read when it opens) and what each row does.
    palette_files: Vec<palette::FileEntry>,
    palette_actions: Vec<palette::Action>,
    /// The palette is a picker (a branch, a stash…): only these rows.
    palette_picker: Option<Vec<palette::Command>>,
    /// Navigate ▸ Go Back / Go Forward: earlier and later (file, line) places.
    back: Vec<(PathBuf, usize)>,
    forward: Vec<(PathBuf, usize)>,
    /// Split Editor: the other group of tabs (the focused one is
    /// `editors`/`active`), whether the focused group is the second pane
    /// (right, or bottom), and whether the panes are stacked.
    side: Option<Group>,
    focus_second: bool,
    split_down: bool,
    /// What the palette's text is for (a new name, a symbol to find).
    palette_prompt: Option<navigate::Prompt>,
}

/// A group of tabs in a pane of the split editor.
struct Group {
    editors: Vec<Editor>,
    active: usize,
}

/// A closed window's files leave the buffer manager (every window's).
impl Drop for State {
    fn drop(&mut self) {
        for e in &mut self.editors {
            e.close();
        }
        for e in self.side.iter_mut().flat_map(|g| g.editors.iter_mut()) {
            e.close();
        }
        self.blank.close();
    }
}

impl State {
    fn new(root: PathBuf, recent: recent::Recent) -> Self {
        Self {
    tree: files::Tree::new(root.clone()),
    languages: Languages::from_plugins(&sidebar::plugins().0.iter().map(|p| p.info.folder.clone()).collect::<Vec<_>>()),
    editors: Vec::new(),
    active: 0,
    blank: Editor::new(),
    pending_close: None,
    clipboard: arboard::Clipboard::new().ok(),
    back: Vec::new(),
    forward: Vec::new(),
    side: None,
    focus_second: false,
    split_down: false,
    palette_prompt: None,
    want_find: false,
    want_goto: false,
    inline_blame: true,
    blame_gutter: false,
    want_open: false,
    want_save_conflict: false,
    prompt: None,
    palette_files: Vec::new(),
    palette_actions: Vec::new(),
    palette_picker: None,
    recent,
    last_press: None,
    status: format!("{}", root.display()),
    root,
        }
    }

    pub(crate) fn editor(&self) -> &Editor {
        self.editors.get(self.active).unwrap_or(&self.blank)
    }

    pub(crate) fn editor_mut(&mut self) -> &mut Editor {
        match self.editors.get_mut(self.active) {
            Some(e) => e,
            None => &mut self.blank,
        }
    }

    /// Shows `path` in its tab, opening one if needed.
    /// Where the caret is now, for Go Back.
    fn place(&self) -> Option<(PathBuf, usize)> {
        let e = self.editor();
        Some((e.path.clone()?, e.caret().0))
    }

    /// Opens `path` as a new step in the Back/Forward history.
    fn open_file(&mut self, path: &std::path::Path) {
        if let Some(here) = self.place().filter(|(p, _)| p != path) {
            self.back.push(here);
            self.forward.clear();
        }
        self.show_file(path);
    }

    /// Goes one step back (or forward) in the history.
    fn go(&mut self, back: bool) {
        let popped = if back { self.back.pop() } else { self.forward.pop() };
        let Some((path, line)) = popped else { return };
        if let Some(here) = self.place() {
            if back { self.forward.push(here) } else { self.back.push(here) }
        }
        self.show_file(&path);
        if self.editor().path.as_deref() == Some(path.as_path()) {
            self.editor_mut().go_to_line(line);
        }
    }

    fn show_file(&mut self, path: &std::path::Path) {
        // A file shown in its tab takes the place of Source Control's diff.
        git_diff::close();
        git_conflict::close();
        if let Some(i) = self.editors.iter().position(|e| e.path.as_deref() == Some(path)) {
            self.active = i;
            return;
        }
        // A file a plugin shows in its own editor (images, SVG) opens
        // there; pictures don't open as text at all.
        if plugins::custom_editor_for(path).is_some() {
            CUSTOM_FILE.with(|c| *c.borrow_mut() = Some(path.to_owned()));
            if !custom_file_is_text(path) {
                self.status = format!("Opened {} in its viewer", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
                return;
            }
        }
        // Open in the other pane: the same buffer, so edits show in both.
        if let Some(other) = self.side.iter().flat_map(|g| g.editors.iter()).find(|e| e.path.as_deref() == Some(path)) {
            let mut editor = other.share();
            editor.visible = self.editor().visible;
            self.editors.push(editor);
            self.active = self.editors.len() - 1;
            return;
        }
        let grammar = self.languages.for_path(path);
        let mut editor = Editor::new();
        editor.visible = self.editor().visible;
        let started = Instant::now();
        self.status = match editor.open(path, grammar) {
            Ok(()) => {
                let lines = editor.total_lines();
                self.editors.push(editor);
                self.active = self.editors.len() - 1;
                format!("Opened {lines} lines in {} ms", started.elapsed().as_millis())
            }
            Err(e) => format!("Can't open {}: {e}", path.display()),
        };
    }

    /// Closes a tab; one with unsaved changes needs a second close.
    fn close_tab(&mut self, index: usize) {
        let Some(editor) = self.editors.get(index) else { return };
        // Asked for in this pane (the first or the second).
        let key = (self.focus_second, index);
        if editor.is_dirty() && self.pending_close != Some(key) {
            self.pending_close = Some(key);
            self.status = "Unsaved changes: save, or close again to discard them".into();
            return;
        }
        self.pending_close = None;
        let mut editor = self.editors.remove(index);
        editor.close();
        if self.active > index || self.active >= self.editors.len() {
            self.active = self.active.saturating_sub(1);
        }
        // The pane's last tab: the other pane takes the whole area.
        if self.editors.is_empty() {
            self.unsplit_to_side();
        }
    }

    /// Every open editor, in both panes.
    fn all_editors_mut(&mut self) -> impl Iterator<Item = &mut Editor> {
        self.editors.iter_mut().chain(self.side.iter_mut().flat_map(|g| g.editors.iter_mut()))
    }

    fn all_editors(&self) -> impl Iterator<Item = &Editor> {
        self.editors.iter().chain(self.side.iter().flat_map(|g| g.editors.iter()))
    }

    /// Split Right (or Down): a second pane with the file shown here, and
    /// the focus there. Split already: the focus goes to the other pane.
    fn split(&mut self, down: bool) {
        if self.side.is_some() {
            self.split_down = down;
            self.focus_other();
            return;
        }
        if self.editor().id.is_none() {
            self.status = "Open a file to split the editor".into();
            return;
        }
        let copy = self.editor().share();
        let first = Group { editors: std::mem::replace(&mut self.editors, vec![copy]), active: self.active };
        self.side = Some(first);
        self.active = 0;
        self.focus_second = true;
        self.split_down = down;
        self.pending_close = None;
    }

    /// The other pane takes the keyboard (and its tab the editor's place).
    fn focus_other(&mut self) -> bool {
        let Some(side) = self.side.as_mut() else { return false };
        std::mem::swap(&mut self.editors, &mut side.editors);
        std::mem::swap(&mut self.active, &mut side.active);
        self.focus_second = !self.focus_second;
        for e in &mut self.editors {
            e.clamp();
        }
        true
    }

    /// Moves the tab shown to the other pane (splitting first when there's
    /// one pane), and the focus with it.
    fn move_to_other(&mut self) {
        if self.editor().id.is_none() {
            return;
        }
        if self.side.is_none() {
            if self.editors.len() < 2 {
                return self.split(false);
            }
            let moved = self.editors.remove(self.active);
            self.active = self.active.min(self.editors.len() - 1);
            let first = Group { editors: std::mem::replace(&mut self.editors, vec![moved]), active: self.active };
            self.side = Some(first);
            self.active = 0;
            self.focus_second = true;
            return;
        }
        let moved = self.editors.remove(self.active);
        self.active = self.active.min(self.editors.len().saturating_sub(1));
        let side = self.side.as_mut().expect("split");
        // The other pane may show it already: that tab is the one kept.
        match side.editors.iter().position(|e| e.path.is_some() && e.path == moved.path) {
            Some(i) => {
                let mut moved = moved;
                moved.close();
                side.active = i;
            }
            None => {
                side.editors.push(moved);
                side.active = side.editors.len() - 1;
            }
        }
        if self.editors.is_empty() {
            self.unsplit_to_side();
        } else {
            self.focus_other();
        }
    }

    /// Back to one pane: the other pane's tabs join this one's (a file
    /// open in both keeps one tab).
    fn join_panes(&mut self) {
        let Some(side) = self.side.take() else { return };
        for mut e in side.editors {
            if e.path.is_some() && self.editors.iter().any(|x| x.path == e.path) {
                e.close();
            } else {
                self.editors.push(e);
            }
        }
        self.focus_second = false;
    }

    /// The focused pane is empty: the other one becomes the only one.
    fn unsplit_to_side(&mut self) {
        let Some(side) = self.side.take() else { return };
        self.editors = side.editors;
        self.active = side.active.min(self.editors.len().saturating_sub(1));
        self.focus_second = false;
        for e in &mut self.editors {
            e.clamp();
        }
    }

    /// Switches the workspace to `folder`. Refused while a tab has unsaved changes.
    fn open_folder(&mut self, folder: PathBuf) -> bool {
        if self.all_editors().any(Editor::is_dirty) {
            self.status = "Save or close the tabs with unsaved changes first".into();
            return false;
        }
        let folder = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
        self.join_panes();
        for mut e in self.editors.drain(..) {
            e.close();
        }
        self.active = 0;
        self.pending_close = None;
        self.tree = files::Tree::new(folder.clone());
        self.recent.add(&folder);
        self.status = format!("{}", folder.display());
        self.root = folder;
        true
    }

    /// How many clicks this mouse-down makes (1, 2 or 3) at the same spot.
    fn count_click(&mut self, line: usize, col: usize) -> u8 {
        let now = Instant::now();
        let clicks = match self.last_press {
            Some((at, l, c, n)) if now - at < Duration::from_millis(450) && l == line && c.abs_diff(col) <= 1 => n % 3 + 1,
            _ => 1,
        };
        self.last_press = Some((now, line, col, clicks));
        clicks
    }

    fn copy(&mut self, cut: bool) {
        // Several carets: their selections, one line each.
        let texts = self.editor().selected_texts();
        if texts.is_empty() {
            return;
        }
        if let Some(cb) = self.clipboard.as_mut() {
            let _ = cb.set_text(texts.join("\n"));
        }
        if cut {
            self.editor_mut().each(true, |e, _| {
                if e.selection().is_some() {
                    e.backspace();
                }
            });
        }
    }

    fn paste(&mut self) {
        let text = self.clipboard.as_mut().and_then(|cb| cb.get_text().ok());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            self.editor_mut().paste_text(&text.replace("\r\n", "\n"));
        }
    }
}

/// The explorer's name field: a new file or folder in `parent`, or a rename.
enum Prompt {
    New { parent: PathBuf, is_dir: bool },
    Rename(PathBuf),
    /// History's right-click menu: a branch or tag name for this commit
    /// (Create Branch… uses "HEAD", Create Branch From… the ref picked).
    Branch(String),
    Tag(String),
    /// Source Control: a new name for the current branch.
    RenameBranch,
    /// Create Tag…: its name, then an optional message.
    NewTag,
    TagMessage(String),
    /// Add Remote…: its name, then its URL.
    RemoteName,
    RemoteUrl(String),
}

window_local! {
    /// Opens a chat link's `<bot>[/<thread>]` in this window (open_window).
    static LINK_OPENER: RefCell<Option<Box<dyn Fn(&str)>>> = const { RefCell::new(None) };
    /// Opens a `korupsi://makelar/…` link in this window (open_window).
    static MAKELAR_OPENER: RefCell<Option<Box<dyn Fn(chat_links::MakelarLink, Option<PathBuf>)>>> = const { RefCell::new(None) };
    /// Draws the editor (glyph cache and fonts live here, across frames).
    static PAINTER: RefCell<Option<render::Painter>> = const { RefCell::new(None) };
    /// The terminal tabs (session ids) and which one shows.
    static TERMINALS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_TERMINAL: Cell<usize> = const { Cell::new(0) };
    /// The last mouse-down in the terminal (when, row, col, clicks).
    static TERM_PRESS: Cell<Option<(Instant, i32, i32, u8)>> = const { Cell::new(None) };
}

/// Inline `code` in chat text: Slint draws it in the generic monospace
/// font, Courier on macOS; SF Mono (then Menlo) as the macOS app shows it.
fn code_font() {
    use slint::fontique_012::fontique;
    let mut fonts = slint::fontique_012::shared_collection();
    let sf_mono = std::fs::read("/System/Library/Fonts/SFNSMono.ttf")
        .map(|data| fonts.register_fonts(fontique::Blob::new(std::sync::Arc::new(data)), None).into_iter().map(|(id, _)| id).collect::<Vec<_>>())
        .unwrap_or_default();
    let ids: Vec<_> = sf_mono.into_iter().chain(["Menlo", "SF Mono"].iter().filter_map(|name| fonts.family_id(name))).collect();
    if !ids.is_empty() {
        fonts.set_generic_families(fontique::GenericFamily::Monospace, ids.into_iter());
    }
}

fn main() -> Result<(), slint::PlatformError> {
    // A korupsi:// link as the argument (Windows, Linux): a copy already
    // running takes it; else this one opens it once its window is up.
    let link = std::env::args().nth(1).filter(|a| chat_links::is_link(a));
    if link.as_deref().is_some_and(chat_links::forward) {
        return Ok(());
    }
    code_font();
    chat_links::listen(open_chat_link);
    std::thread::spawn(default_browser::tidy);
    // Reap any orphaned isolated containers left behind by a crashed host PID.
    std::thread::spawn(|| {
        if let Ok(rt) = korupsi_isolation::detect_best_runtime() {
            let _ = korupsi_isolation::Reaper::reap_orphans(rt.as_ref());
        }
    });
    let (given, file) = match link {
        Some(_) => (None, None),
        // Linux launchers (`%u`) may hand a folder over as a file:// URI.
        None => {
            let path = |a: String| PathBuf::from(a.strip_prefix("file://").map(percent_decode).unwrap_or(a));
            (std::env::args().nth(1).map(path), std::env::args().nth(2).map(path))
        }
    };
    open_window(given, file)?;
    if let Some(link) = link {
        slint::Timer::single_shot(Duration::ZERO, move || open_chat_link(link));
    }
    // Until the last window closes (or Quit).
    let result = slint::run_event_loop();
    for id in open_windows() {
        drop(end_window(id));
    }
    lsp::stop_all();
    result
}

thread_local! {
    /// The open windows (all in this process, as the macOS app's), by id.
    static WINDOWS: RefCell<Vec<(u32, AppWindow)>> = const { RefCell::new(Vec::new()) };
}

/// Opens a window on `given`, and `file` in it. Without a folder it opens
/// on the welcome page (Lock In or Vibe, Open Folder, Recent) with no
/// workspace, as the macOS app does; until a folder is chosen the root is
/// the home folder. Its state is its own (window.rs).
thread_local! {
    /// The mode the next window opens in, instead of the saved one.
    static NEXT_WINDOW_MODE: std::cell::Cell<Option<WorkspaceMode>> = const { std::cell::Cell::new(None) };
    /// A conversation to pop out into the next window:
    /// focused single-thread Vibe window with its own files, diff and terminal.
    static NEXT_POPOUT: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Prompts put aside, at most this many.
const STASH_MAX: usize = 100;

fn stash_file() -> Option<PathBuf> {
    recent::settings_dir().map(|d| d.join("prompt-stash.json"))
}

fn load_stash() -> Vec<String> {
    stash_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_stash(list: &[String]) {
    if let Some(f) = stash_file() {
        let _ = std::fs::write(f, serde_json::to_string(list).unwrap_or_default());
    }
}

/// `text` first in `list` (once), the oldest dropped past [`STASH_MAX`].
fn stash_push(mut list: Vec<String>, text: &str) -> Vec<String> {
    list.retain(|p| p != text);
    list.insert(0, text.to_owned());
    list.truncate(STASH_MAX);
    list
}

/// A stashed prompt in a menu: its first line, shortened.
fn stash_title(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim();
    if line.chars().count() > 60 { format!("{}…", line.chars().take(60).collect::<String>()) } else { line.to_owned() }
}

fn refresh_stash(app: &AppWindow) {
    let titles: Vec<SharedString> = load_stash().iter().take(30).map(|p| stash_title(p).into()).collect();
    app.set_prompt_stash(ModelRc::new(VecModel::from(titles)));
}

/// The chat's draft, put aside and the box emptied.
fn stash_prompt(app: &AppWindow) {
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    let draft = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get(&id)).and_then(|v| v.as_str()).unwrap_or_default().to_owned());
    if id.is_empty() || draft.trim().is_empty() {
        return app.set_status("Nothing in the message box to stash".into());
    }
    save_stash(&stash_push(load_stash(), &draft));
    plugins::with(|p| p.set_value(&id, serde_json::Value::String(String::new())));
    refresh_plugin_panel(app);
    refresh_stash(app);
    app.set_status("Prompt stashed: Edit ▸ Restore Prompt brings it back".into());
}

/// Stashed prompt `n` back in the box (after what's there), out of the stash.
fn restore_prompt(app: &AppWindow, n: usize) {
    let mut list = load_stash();
    if n >= list.len() {
        return;
    }
    let text = list.remove(n);
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    if id.is_empty() {
        return app.set_status("There's no message box to restore into".into());
    }
    plugins::with(|p| {
        let draft = p.panel.as_ref().and_then(|x| x.values.get(&id)).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        let joined = if draft.trim().is_empty() { text.clone() } else { format!("{}\n\n{text}", draft.trim_end()) };
        p.set_value(&id, serde_json::Value::String(joined));
    });
    save_stash(&list);
    refresh_plugin_panel(app);
    refresh_stash(app);
}

/// Where scratch chats keep their folders.
fn scratch_root() -> Option<PathBuf> {
    korupsi_plugin_sdk::home_dir().map(|h| h.join(".korupsi").join("scratch"))
}

/// Whether `dir` is a scratch chat's folder.
fn is_scratch(dir: &std::path::Path) -> bool {
    scratch_root().and_then(|r| korupsi_plugin_sdk::dirs::canonicalize(&r).ok()).is_some_and(|r| dir.starts_with(&r) && dir != r)
}

/// File ▸ New Scratch Chat: a Vibe window on a new empty folder, for a
/// question or a try-out that belongs to no project.
fn new_scratch_chat() -> Result<(), String> {
    let root = scratch_root().ok_or("No home folder")?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let dir = root.join(format!("scratch-{stamp}"));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    NEXT_WINDOW_MODE.with(|m| m.set(Some(WorkspaceMode::Vibe)));
    open_window(Some(dir), None).map_err(|e| e.to_string())
}

/// Claude Code's name for a folder's transcripts (as `history.rs`).
fn claude_project_slug(path: &std::path::Path) -> String {
    path.to_string_lossy().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// File ▸ Turn Into Project…: moves a scratch chat's folder to `parent/name`,
/// makes it a git repository, and takes its conversations along.
fn turn_into_project(scratch: &std::path::Path, parent: &std::path::Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err("Give the project a folder name.".into());
    }
    let to = parent.join(name);
    if to.exists() {
        return Err(format!("{} already exists.", to.display()));
    }
    if std::fs::rename(scratch, &to).is_err() {
        // Another disk: copy, then remove.
        let ok = std::process::Command::new("cp").arg("-R").arg(scratch).arg(&to).status().is_ok_and(|s| s.success());
        if !ok {
            return Err("Couldn't move the folder there.".into());
        }
        let _ = std::fs::remove_dir_all(scratch);
    }
    let to = korupsi_plugin_sdk::dirs::canonicalize(&to).unwrap_or(to);
    if !to.join(".git").exists() {
        let _ = std::process::Command::new("git").arg("init").arg("-q").current_dir(&to).status();
    }
    // Its conversations go with it.
    if let Some(projects) = korupsi_plugin_sdk::home_dir().map(|h| h.join(".claude").join("projects")) {
        let (old, new) = (projects.join(claude_project_slug(scratch)), projects.join(claude_project_slug(&to)));
        if old.is_dir() && !new.exists() {
            let _ = std::fs::rename(&old, &new);
            // Each transcript names the folder it worked in.
            for f in std::fs::read_dir(&new).into_iter().flatten().flatten() {
                if f.path().extension().is_some_and(|e| e == "jsonl") {
                    if let Ok(text) = std::fs::read_to_string(f.path()) {
                        let _ = std::fs::write(f.path(), text.replace(&*scratch.to_string_lossy(), &to.to_string_lossy()));
                    }
                }
            }
        }
    }
    Ok(to)
}

fn open_window(given: Option<PathBuf>, file: Option<PathBuf>) -> Result<(), slint::PlatformError> {
    let id = window::new_id();
    let _w = window::enter(id);
    let mut recent = recent::Recent::load();
    let root = given.clone().unwrap_or_else(|| {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap())
    });
    let root = korupsi_plugin_sdk::dirs::canonicalize(&root).unwrap_or(root);
    if given.is_some() {
        recent.add(&root);
        WORKSPACE.with(|w| *w.borrow_mut() = Some(root.clone()));
        HAS_PROJECT_FOLDER.with(|h| h.set(true));
    }
    let app = AppWindow::new()?;
    app.set_window_id(id as i32);
    app.set_welcome(given.is_none());
    app.set_mono_font(mono_font().into());
    app.global::<Theme>().set_mono_font(mono_font().into());
    let ed_prefs = format::reload_prefs(given.is_some().then_some(root.as_path()));
    app.global::<Theme>().set_line_height(ed_prefs.line_height());
    app.set_shortcut_label(if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" }.into());

    let state = Rc::new(RefCell::new(State::new(root, recent)));
    {
        // Language servers reported (problems, progress): redrawn.
        let (weak, state_in) = (app.as_weak(), state.clone());
        lsp::REFRESH.with(|r| {
            *r.borrow_mut() = Some(Rc::new(move |message: Option<String>| {
                let Some(app) = weak.upgrade() else { return };
                let Ok(mut s) = state_in.try_borrow_mut() else { return };
                if let Some(m) = message {
                    s.status = m;
                }
                refresh_editor(&app, &s);
                refresh_problems(&app, &s.root);
            }));
        });
        let (weak, state) = (app.as_weak(), state.clone());
        lsp::APPLY.with(|a| {
            *a.borrow_mut() = Some(Rc::new(move |edit: &serde_json::Value| {
                let Some(app) = weak.upgrade() else { return false };
                let applied = navigate::apply_workspace_edit(&state, edit).is_ok();
                if let Ok(s) = state.try_borrow() {
                    refresh_editor(&app, &s);
                }
                applied
            }));
        });
    }
    if let Some(file) = file {
        let file = korupsi_plugin_sdk::dirs::canonicalize(&file).unwrap_or(file);
        state.borrow_mut().open_file(&file);
        app.set_selected_path(file.to_string_lossy().as_ref().into());
    }
    refresh_files(&app, &state.borrow());
    refresh_editor(&app, &state.borrow());
    if let Some(bench) = bench::start(&app, state.clone()) {
        keep_timer(bench);
    }
    let perf_timer = Rc::new(RefCell::new(perf::start(&app)));
    load_themes(&app);
    let initial_mode = NEXT_WINDOW_MODE.with(|m| m.take()).unwrap_or_else(saved_mode);
    let popout_session = NEXT_POPOUT.with(|p| p.borrow_mut().take());
    if let Some(ref sid) = popout_session {
        POPPED_OUT_SESSION.with(|p| *p.borrow_mut() = Some(sid.clone()));
        app.set_vibe_popped_out(true);
        app.set_vibe_list_shown(false);
        app.set_vibe_inspector_shown(true);
    }
    // A scratch chat's window offers to become a project.
    app.set_scratch(given.as_deref().is_some_and(is_scratch));
    refresh_stash(&app);
    if initial_mode != WorkspaceMode::LockIn {
        // After the window shows: the plugin's first screen follows.
        let (weak, state) = (app.as_weak(), state.clone());
        let popout_folder = given.clone();
        slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
            if let Some(app) = weak.upgrade() {
                set_mode(&app, &state, initial_mode);
                if let Some(sid) = popout_session {
                    apply_makelar_link(&app, chat_links::MakelarLink::Session { id: sid, folder: popout_folder });
                }
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        LINK_OPENER.with(|o| {
            *o.borrow_mut() = Some(Box::new(move |rest: &str| {
                let Some(app) = weak.upgrade() else { return };
                if app.get_welcome() || current_mode(&app) != WorkspaceMode::Agent {
                    launch_agent_workspace(&app, &state);
                }
                plugins::with(|p| p.action(&format!("open_link:{rest}")));
                refresh_plugin_panel(&app);
                bring_to_front(&app);
            }))
        });
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        MAKELAR_OPENER.with(|o| {
            *o.borrow_mut() = Some(Box::new(move |link, folder| {
                let Some(app) = weak.upgrade() else { return };
                if let Some(folder) = folder {
                    let here = WORKSPACE.with(|w| w.borrow().as_deref() == Some(folder.as_path()));
                    if app.get_welcome() || !here {
                        switch_folder(&app, &state, folder);
                    }
                }
                bring_to_front(&app);
                // Vibe needs a folder: from the welcome page, the link waits for one.
                if app.get_welcome() {
                    app.set_status("Open a folder for this link".into());
                    return;
                }
                if current_mode(&app) != WorkspaceMode::Vibe {
                    set_mode(&app, &state, WorkspaceMode::Vibe);
                }
                apply_makelar_link(&app, link);
            }))
        });
    }
    apply_theme(&app, theme::saved().as_deref());
    apply_text_size(&app, &theme::saved_text_size());
    // The native window exists once the event loop runs: its title bar
    // takes the theme's color then.
    {
        // Tried until the window is there (a release build gets here
        // before it is), for at most two seconds.
        let weak = app.as_weak();
        let tries = Rc::new(Cell::new(0));
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), in_window!(move || {
            tries.set(tries.get() + 1);
            let done = weak.upgrade().is_none_or(|app| tint_title_bar(&app, theme::current().canvas));
            if done || tries.get() > 40 {
                TITLE_TIMER.with(|t| t.borrow_mut().take());
            }
        }));
        TITLE_TIMER.with(|t| *t.borrow_mut() = Some(timer));
    }
    refresh_editor(&app, &state.borrow());
    app.set_is_mac(cfg!(target_os = "macos"));

    // ── Plugin panel ─────────────────────────────────────────────────────
    {
        // Its width, as last dragged (settings folder, panel.json).
        let panel_file = recent::settings_dir().map(|d| d.join("panel.json"));
        if let Some(w) = panel_file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["width"].as_f64())
        {
            app.set_plugin_width(w.clamp(300.0, 700.0) as f32);
        }
        app.on_plugin_width_changed(in_window!(move |w| {
            if let Some(f) = panel_file.as_ref() {
                let _ = f.parent().map(std::fs::create_dir_all);
                let _ = std::fs::write(f, serde_json::json!({ "width": w }).to_string());
            }
        }));
        let weak = app.as_weak();
        // Redrawn once for any number of plugin messages in a frame (a
        // streamed reply sends 30 a second); while the chat is being
        // scrolled, at most every 100 ms, as the macOS chat list.
        // `ui:chatLog`-only batches take the fast path without disk I/O or
        // rebuilding sidebar/inspector models.
        let pending = Rc::new(Cell::new(false));
        let pending_full = Rc::new(Cell::new(false));
        plugins::on_change(move |full| {
            if full {
                pending_full.set(true);
            }
            if pending.replace(true) {
                return;
            }
            let scrolling = CHAT.with(|c| c.borrow().scrolling());
            let wait = std::time::Duration::from_millis(if scrolling { 100 } else { 8 });
            let (weak, pending, pending_full) = (weak.clone(), pending.clone(), pending_full.clone());
            slint::Timer::single_shot(wait, in_window!(move || {
                pending.set(false);
                let full = pending_full.replace(false);
                if let Some(app) = weak.upgrade() {
                    if !full && refresh_chat_log_only(&app) {
                        return;
                    }
                    refresh_plugin_panel(&app);
                    refresh_settings(&app);
                }
            }));
        });
        // A log change the plugin didn't announce (or one lost).
        let poll = slint::Timer::default();
        let weak_poll = app.as_weak();
        poll.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), in_window!(move || {
            // A snoozed conversation's time came: listed again.
            let wake = VIBE_NEXT_WAKE.with(Cell::get);
            if wake > 0.0 && vibe::now() >= wake {
                if let Some(app) = weak_poll.upgrade() {
                    LAST_VIBE_CHATS_KEY.with(|k| *k.borrow_mut() = None);
                    refresh_plugin_panel(&app);
                }
            }
            if chat_log::changed() {
                if let Some(app) = weak_poll.upgrade() {
                    if !refresh_chat_log_only(&app) {
                        refresh_plugin_panel(&app);
                    }
                }
            }
        }));
        keep_timer(poll);
        // The gutter's change bars, a beat after typing stops.
        let gutter_timer = slint::Timer::default();
        let (weak, gutter_state) = (app.as_weak(), state.clone());
        let blame_seen: RefCell<Option<(PathBuf, bool)>> = RefCell::new(None);
        gutter_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), in_window!(move || {
            let Some(app) = weak.upgrade() else { return };
            // No editor is visible in Vibe or Agent mode.
            if current_mode(&app) != WorkspaceMode::LockIn {
                return;
            }
            let Ok(mut s) = gutter_state.try_borrow_mut() else { return };
            if s.editor().id.is_none() {
                return;
            }
            let bars = s.editor_mut().update_git_marks();
            let blame = s.inline_blame && s.editor_mut().update_blame();
            // Blame annotations: redrawn once the file's blame is read.
            let annotated: Option<(PathBuf, bool)> = if s.blame_gutter { s.editor().path.clone() } else { None }.map(|p| {
                let ready = matches!(git_gutter::file_blame(&p), Some(Some(_)));
                (p, ready)
            });
            let annotations = annotated != blame_seen.replace(annotated.clone());
            if bars || blame || annotations {
                refresh_editor(&app, &s);
            }
            // Inlay hints, asked for once the text settles (the request is
            // sent with `State` free: its answer redraws).
            let e = s.editor();
            let file = e.path.clone().zip(e.id).map(|(p, id)| (p, id, e.rope()));
            drop(s);
            inlay::update(&app, &gutter_state, file);
        }));
        keep_timer(gutter_timer);
        // Files changed outside the app (an agent, git, a build).
        let watch_timer = slint::Timer::default();
        let (weak, watch_state) = (app.as_weak(), state.clone());
        watch_timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), in_window!(move || {
            if let Some(app) = weak.upgrade() {
                watch_workspace(&app, &watch_state);
            }
        }));
        keep_timer(watch_timer);
        let (weak, open_state) = (app.as_weak(), state.clone());
        app.on_plugin_open(in_window!(move |name| open_plugin(&weak.unwrap(), &open_state, name.as_str())));
        let (weak, filter_state) = (app.as_weak(), state.clone());
        app.on_plugin_filter_edited(in_window!(move || refresh_plugins(&weak.unwrap(), &mut filter_state.borrow_mut())));
        let (weak, menu_state) = (app.as_weak(), state.clone());
        app.on_plugin_menu_act(in_window!(move |act, name| plugin_menu_act(&weak.unwrap(), &menu_state, act.as_str(), name.as_str())));
        let weak = app.as_weak();
        app.on_plugin_close(in_window!(move || {
            plugins::with(|p| p.close());
            weak.unwrap().set_plugin_shown(false);
        }));
        let (weak, decide_state) = (app.as_weak(), state.clone());
        app.on_plugin_decide(in_window!(move |allow| {
            let root = decide_state.borrow().root.clone();
            plugins::with(|p| p.decide(allow, &root));
            refresh_plugin_panel(&weak.unwrap());
        }));
        let (weak, link_state) = (app.as_weak(), state.clone());
        app.on_plugin_action(in_window!(move |action| {
            let action = action.as_str();
            if action == plugin_view::CLOSE_MENUS {
                plugins::with(|p| p.close_menus());
            } else if action == plugin_view::DICTATE {
                // After the click gave the composer focus.
                slint::Timer::single_shot(Duration::from_millis(60), dictation::start);
                return;
            } else if action == plugin_view::DICTATE_DOWN || action == plugin_view::DICTATE_UP {
                return microphone(&weak.unwrap(), action == plugin_view::DICTATE_DOWN);
            } else if let Some(rest) = action.strip_prefix(plugin_view::OPEN_IN) {
                // Open in ▸ from a plugin's menu: its path (from the
                // workspace, "#L12" for a line) in the editor picked.
                let Some((target, editor)) = rest.rsplit_once('\n') else { return };
                let (file, line) = match target.rsplit_once("#L") {
                    Some((f, n)) if n.parse::<usize>().is_ok() => (f, n.parse().ok()),
                    _ => (target, None),
                };
                let full = link_state.borrow().root.join(file);
                return open_in_editor(&weak.unwrap(), editor, &full, line);
            } else if let Some(url) = action.strip_prefix(plugin_view::LINK) {
                return follow_link(&weak.unwrap(), &link_state, url);
            } else if let Some(text) = action.strip_prefix(plugin_view::COPY) {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text.to_owned());
                }
                return;
            } else if let Some(text) = action.strip_prefix("\u{1}code-insert:") {
                let app = weak.unwrap();
                let mut s = link_state.borrow_mut();
                if s.editor().id.is_some() {
                    s.editor_mut().insert(text);
                    s.status = "Inserted code block at cursor".into();
                    refresh_editor(&app, &s);
                } else {
                    app.set_status("Open a file first to insert code".into());
                }
                return;
            } else if let Some(text) = action.strip_prefix("\u{1}code-apply:") {
                let app = weak.unwrap();
                let (root, path, original, proposed) = {
                    let s = link_state.borrow();
                    let e = s.editor();
                    let Some(path) = e.path.clone() else {
                        app.set_status("Open a file first to apply code".into());
                        return;
                    };
                    let full = e.rope().to_string();
                    let proposed = if let Some((a, b)) = e.selection() {
                        let rope = e.rope();
                        let len = rope.len_chars();
                        let (a, b) = (a.min(len), b.min(len));
                        format!("{}{}{}", rope.slice(..a), text, rope.slice(b..))
                    } else {
                        text.to_string()
                    };
                    (s.root.clone(), path, full, proposed)
                };
                let title = format!(
                    "Apply Code to {}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
                );
                plugin_editor::open_local_diff(&app, &root, path, title, original, proposed);
                return;
            } else if action == "open_host_settings" {
                // The chat's gear: the window's Settings on its Engine page,
                // for the chat's own engine, not a second settings screen.
                plugins::with(|p| p.close_menus());
                return open_engine_settings(&weak.unwrap(), settings::Cat::Engine);
            } else if let Some(engine) = action.strip_prefix("engine_settings:") {
                // The chat's engine menu, on one that can't run yet:
                // Settings ▸ Engine for it, where it's installed or set up.
                plugins::with(|p| p.close_menus());
                let app = weak.unwrap();
                open_engine_settings(&app, settings::Cat::Engine);
                SETTINGS.with(|p| p.borrow_mut().engine = engine.to_owned());
                return refresh_settings(&app);
            } else if action == "open_host_customize" {
                // Its Customize button: the window's Settings ▸ Customize.
                plugins::with(|p| p.close_menus());
                return open_engine_settings(&weak.unwrap(), settings::Cat::Plugins);
            } else if action == "open_host_usage" {
                // Its Plan & Usage button: in an isolated window, open
                // isolated Plan & Usage in Settings; otherwise the host sheet.
                plugins::with(|p| p.close_menus());
                if workspace_fs::is_active() {
                    return open_engine_settings(&weak.unwrap(), settings::Cat::IsoUsage);
                }
                return open_sheet(&weak.unwrap(), "usage");
            } else if matches!(action, "auth_login_claudeai" | "auth_login_console") && workspace_fs::is_active() {
                // In an isolated window, never open host Terminal for Claude login:
                // sign in inside Settings → Account & Plan (container-only).
                plugins::with(|p| p.close_menus());
                let app = weak.unwrap();
                open_engine_settings(&app, settings::Cat::Account);
                SETTINGS.with(|p| p.borrow_mut().engine = "claude".to_owned());
                return refresh_settings(&app);
            } else if let Some(path) = action.strip_prefix(plugin_view::TOGGLE) {
                plugins::with(|p| p.toggle_expanded(path));
            } else if let Some(rest) = action.strip_prefix(plugin_view::FLIP) {
                // A toggle: its new value, then its onChange.
                let mut parts = rest.split('\0');
                let (id, on_change, on) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                plugins::with(|p| {
                    p.set_value(id, serde_json::Value::Bool(on == "1"));
                    if !on_change.is_empty() {
                        p.action(on_change);
                    }
                });
            } else if let Some(rest) = action.strip_prefix(plugin_view::PICK) {
                let mut parts = rest.split('\0');
                let (id, value, on_change) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                plugins::with(|p| {
                    p.set_value(id, serde_json::Value::String(value.into()));
                    p.close_menus();
                    if !on_change.is_empty() {
                        p.action(on_change);
                    }
                });
            } else if !action.is_empty() {
                // A menu's item: the menu closes, as a pop-up does.
                plugins::with(|p| {
                    p.close_menus();
                    p.action(action);
                });
            }
            refresh_plugin_panel(&weak.unwrap());
        }));
        // The chat body scrolled or resized: only touch Slint models when the
        // visible window actually crosses a row boundary or `following` flips.
        let weak = app.as_weak();
        let viewport_sync_pending = Rc::new(Cell::new(false));
        app.on_plugin_viewport(in_window!(move |y, h, w, user| {
            let Some(app) = weak.upgrade() else { return };
            let (user, ask, following, window_changed, view_y) = CHAT.with(|c| {
                let mut c = c.borrow_mut();
                let user = c.viewport(y, h, w, user);
                let (top, bottom) = REACH.with(|r| r.borrow().clone());
                let mut ask = None;
                if user && !top.is_empty() && !c.asked_older && c.y < c.h && c.total() > c.h {
                    c.asked_older = true;
                    ask = Some(top);
                } else if user && c.following && !bottom.is_empty() && !c.asked_newer {
                    c.asked_newer = true;
                    ask = Some(bottom);
                }
                let window_changed = c.next_window() != c.window;
                (user, ask, c.following, window_changed, c.y)
            });
            if app.get_plugin_following() != following {
                app.set_plugin_following(following);
            }
            if app.get_plugin_view_y() != view_y {
                app.set_plugin_view_y(view_y);
            }
            if user {
                if window_changed {
                    sync_body(&app, &[], false);
                } else {
                    ensure_prewarm(&app);
                }
            } else if window_changed && !viewport_sync_pending.replace(true) {
                // Our own scroll (a row's height held the view): rows are
                // built next turn. Built now, they'd report their heights,
                // scroll again and build more within the same frame, until
                // Slint gives up and draws it half laid out (rows on top of
                // each other, the view jumping for a frame).
                let (weak, pending) = (weak.clone(), viewport_sync_pending.clone());
                slint::Timer::single_shot(std::time::Duration::ZERO, in_window!(move || {
                    pending.set(false);
                    if let Some(app) = weak.upgrade() {
                        sync_body(&app, &[], false);
                    }
                }));
            }
            if let Some(action) = ask {
                plugins::with(|p| p.action(&action));
            }
        }));
        // Where the chat body is, for selecting its rows by a drag, and
        // the composer's inset (where the Quote bar ends).
        app.on_plugin_body_rect(in_window!(move |x, y, w, h, side| {
            CHAT_SELECT.with(|s| {
                let mut s = s.borrow_mut();
                s.body = (x, y, w, h);
                s.quote_right = side;
            });
        }));
        // A built row's height: coalesced per frame so K rows measuring in one
        // layout pass update `BODY_TOPS` and `scroll_delta` once instead of K times.
        let weak = app.as_weak();
        let height_flush_pending = Rc::new(Cell::new(false));
        app.on_plugin_row_height(in_window!(move |i, h| {
            let moved = CHAT.with(|c| {
                let mut c = c.borrow_mut();
                let stick = c.stick;
                c.measured(i.max(0) as usize, h, stick)
            });
            if !moved {
                return;
            }
            if !height_flush_pending.replace(true) {
                let (weak, pending) = (weak.clone(), height_flush_pending.clone());
                slint::Timer::single_shot(std::time::Duration::ZERO, in_window!(move || {
                    pending.set(false);
                    if let Some(app) = weak.upgrade() {
                        place_body(&app);
                        sync_body(&app, &[], false);
                    }
                }));
            }
        }));
        let (weak, input_state) = (app.as_weak(), state.clone());
        app.on_plugin_input(in_window!(move |id, value| {
            let root = input_state.borrow().root.clone();
            let picks = composer_complete::update(id.as_str(), value.as_str(), &root);
            if let Some(app) = weak.upgrade() {
                show_suggestions(&app, &picks);
            }
            let v = match value.as_str() {
                "true" => serde_json::Value::Bool(true),
                "false" => serde_json::Value::Bool(false),
                other => serde_json::Value::String(other.into()),
            };
            plugins::with(|p| p.set_value(id.as_str(), v));
        }));
        // Open in ▸: the code editors installed here (found once).
        let apps: Vec<SharedString> = open_in::editors().iter().map(|e| e.name.into()).collect();
        app.global::<OpenIn>().set_apps(ModelRc::new(VecModel::from(apps)));
        // Markdown help while typing.
        let weak = app.as_weak();
        app.global::<ComposerEdit>().on_newline(in_window!(move |text, cursor| {
            let Some(edit) = composer_edit::newline(text.as_str(), cursor.max(0) as usize) else { return false };
            if let Some(app) = weak.upgrade() {
                let g = app.global::<ComposerEdit>();
                g.set_text(edit.text.into());
                g.set_cursor(edit.cursor as i32);
            }
            true
        }));
        let weak = app.as_weak();
        app.global::<ComposerEdit>().on_indent(in_window!(move |text, cursor, out| {
            let Some(edit) = composer_edit::indent(text.as_str(), cursor.max(0) as usize, out) else { return false };
            if let Some(app) = weak.upgrade() {
                let g = app.global::<ComposerEdit>();
                g.set_text(edit.text.into());
                g.set_cursor(edit.cursor as i32);
            }
            true
        }));
        let suggest = app.global::<ComposerSuggest>();
        let weak = app.as_weak();
        suggest.on_pick(in_window!(move |text, index| {
            let expand = composer_complete::expand_action(index.max(0) as usize);
            let text = composer_complete::pick(text.as_str(), index.max(0) as usize);
            // `:skill`: the plugin puts the skill's text in its place.
            if let Some((id, action)) = expand {
                plugins::with(|p| {
                    p.set_value(&id, serde_json::Value::String(text.clone()));
                    p.action(&action);
                });
            }
            if let Some(app) = weak.upgrade() {
                app.global::<ComposerSuggest>().set_cursor(text.len() as i32);
            }
            text.into()
        }));
        let weak = app.as_weak();
        suggest.on_dismiss(in_window!(move || {
            composer_complete::clear();
            if let Some(app) = weak.upgrade() {
                show_suggestions(&app, &[]);
            }
        }));
        let weak = app.as_weak();
        let submit_state = state.clone();
        let weak_quote = app.as_weak();
        app.on_plugin_quote(in_window!(move || act_on_chat_selection(&weak_quote.unwrap(), SelAction::Quote)));
        let weak_quotes = app.as_weak();
        app.global::<ComposerQuotes>().on_remove(in_window!(move |n| {
            QUOTE_ATTACH.with(|q| {
                let mut q = q.borrow_mut();
                if let Ok(n) = usize::try_from(n) {
                    if n < q.1.len() {
                        q.1.remove(n);
                    }
                }
            });
            if let Some(app) = weak_quotes.upgrade() {
                show_quote_chips(&app);
            }
        }));
        app.on_plugin_submit(in_window!(move |id, action| {
            let root = submit_state.borrow().root.clone();
            let context_app = weak.upgrade();
            // Long quotes attached above the box go first, the comment under them.
            let quotes = QUOTE_ATTACH.with(|q| {
                let mut q = q.borrow_mut();
                if q.0 == id.as_str() { std::mem::take(&mut q.1) } else { Vec::new() }
            });
            plugins::with(|p| {
                if !quotes.is_empty() {
                    let typed = p.panel.as_ref().and_then(|panel| panel.values.get(id.as_str())).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
                    p.set_value(id.as_str(), serde_json::Value::String(chat_select::with_quotes(&quotes, &typed)));
                }
                if action.as_str() == "send" {
                    let typed = p
                        .panel
                        .as_ref()
                        .and_then(|panel| panel.values.get(id.as_str()))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let ctx = resolve_host_mentions(&typed, &root);
                    if !ctx.is_empty() {
                        p.set_value("mentionContext", serde_json::Value::String(ctx));
                    }
                }
                // The chip's file / selection, unless clicked away.
                let context_key = format!("{id}Context");
                let reference = CONTEXT_REFERENCE.with(|r| r.borrow().clone());
                let with_context = action.as_str() == "send" && !reference.is_empty() && context_app.as_ref().is_some_and(|a| a.global::<ComposerCtx>().get_included());
                if with_context {
                    p.set_value(&context_key, serde_json::Value::String(reference));
                }
                p.action(action.as_str());
                // Cleared here as the plugin would with ui:setValues.
                p.set_value(id.as_str(), serde_json::Value::String(String::new()));
                p.set_value("mentionContext", serde_json::Value::String(String::new()));
                if with_context {
                    p.set_value(&context_key, serde_json::Value::String(String::new()));
                }
            });
            if let Some(app) = context_app.as_ref() {
                app.global::<ComposerCtx>().set_included(true);
            }
            // Sending from the chat's composer shows the chat's end, where
            // the message goes (unless the plugin's setting says not).
            let to_end = COMPOSER_SCROLL.with(|c| {
                let c = c.borrow();
                c.1 && !c.0.is_empty() && c.0 == id.as_str()
            });
            if to_end {
                CHAT.with(|c| {
                    let mut c = c.borrow_mut();
                    if c.stick {
                        c.go_to(None);
                    }
                });
            }
            let app = weak.unwrap();
            refresh_plugin_panel(&app);
            if !quotes.is_empty() {
                show_quote_chips(&app);
            }
            if to_end {
                place_body(&app);
            }
        }));
    }

    // ── Plugins asking the editor (open, read, review a change) ──────────
    {
        let (weak, request_state) = (app.as_weak(), state.clone());
        plugins::on_editor_request(move |instance, params| {
            if let Some(app) = weak.upgrade() {
                plugin_editor::handle(&app, &request_state, instance, params);
            }
        });
        let (weak, decide_state) = (app.as_weak(), state.clone());
        app.on_diff_decide(in_window!(move |choice| plugin_editor::decide(&weak.unwrap(), &decide_state, choice)));
        let weak = app.as_weak();
        app.on_diff_toggle_hunk(in_window!(move |hunk| plugin_editor::toggle_hunk(&weak.unwrap(), hunk)));
        // Inline Edit (⌘K) callbacks.
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_submit(in_window!(move |text| inline_edit::submit(&weak.unwrap(), &s_ie, text.as_str())));
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_accept(in_window!(move || inline_edit::accept(&weak.unwrap(), &s_ie)));
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_reject(in_window!(move || inline_edit::reject(&weak.unwrap(), &s_ie)));
        let weak = app.as_weak();
        app.on_ie_retry(in_window!(move || inline_edit::retry(&weak.unwrap())));
        // Per-line review comments callbacks.
        let weak = app.as_weak();
        app.on_review_add_comment(in_window!(move |path, line, snippet, body| {
            let ln = line.max(1) as usize;
            inline_edit::add_comment(&weak.unwrap(), path.to_string(), ln, ln, snippet.to_string(), body.to_string());
        }));
        let (weak, s_rc) = (app.as_weak(), state.clone());
        app.on_review_send_comments(in_window!(move || {
            inline_edit::send_comments_to_makelar(&weak.unwrap(), &s_rc);
        }));
        // Fix with AI callbacks.
        let (weak, s_fix) = (app.as_weak(), state.clone());
        app.on_fix_problem_with_ai(in_window!(move |idx| fix_problem_with_ai(&weak.unwrap(), &s_fix, idx)));
        let (weak, s_tfix) = (app.as_weak(), state.clone());
        app.on_fix_terminal_with_ai(in_window!(move || fix_terminal_with_ai(&weak.unwrap(), &s_tfix)));
        // Browser Preview (CDP) callbacks.
        let weak = app.as_weak();
        app.on_bp_reload(in_window!(move |url| browser_preview::reload(&weak.unwrap(), url.as_str())));
        let weak = app.as_weak();
        app.on_bp_set_mobile(in_window!(move |m| browser_preview::set_mobile(&weak.unwrap(), m)));
        let weak = app.as_weak();
        app.on_bp_set_viewport(in_window!(move |v| browser_preview::set_viewport(&weak.unwrap(), v)));
        let (weak, s_srv) = (app.as_weak(), state.clone());
        app.on_bp_server_action(in_window!(move |action, name| {
            let root = s_srv.borrow().root.clone();
            browser_preview::server_action(&weak.unwrap(), &root, action.as_str(), name.as_str());
        }));
        let weak = app.as_weak();
        app.on_bp_open_interactive(in_window!(move || browser_preview::open_interactive(&weak.unwrap())));
        let (weak, s_bp) = (app.as_weak(), state.clone());
        app.on_bp_send_to_makelar(in_window!(move || browser_preview::send_to_makelar(&weak.unwrap(), &s_bp)));
        // The live page.
        app.on_bp_view_moved(in_window!(move |x, y, w, h| web_panel::moved(x, y, w, h)));
        let weak = app.as_weak();
        app.on_bp_nav(in_window!(move |what| web_panel::nav(&weak.unwrap(), what.as_str())));
        let weak = app.as_weak();
        app.on_bp_tab_action(in_window!(move |action, idx| browser_preview::tab_action(&weak.unwrap(), action.as_str(), idx)));
        let weak = app.as_weak();
        app.on_bp_profile_action(in_window!(move |action| browser_preview::profile_action(&weak.unwrap(), action.as_str())));
        app.on_bp_closed(in_window!(move || browser_preview::closed()));
        // Isolation Mode callbacks (Lock In & Vibe).
        let weak = app.as_weak();
        app.on_iso_browse(in_window!(move |kind| workspace_fs::browse_source(&weak.unwrap(), kind)));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_launch(in_window!(move |kind, src, net, img, custom| {
            let st = state_iso.clone();
            workspace_fs::launch(&weak.unwrap(), kind, src.as_str(), net, img, custom.as_str(), move |app, first_file| {
                // The window and its plugins work in an empty folder of the
                // session's, never the untrusted one: its `.mcp.json`, hooks
                // and files are read by nothing on this Mac. Its marker names
                // the container, for engines to run in.
                enter_isolated_folder(app, &st);
                show_isolated_workspace(app, &st, first_file);
                // The open plugin (Makelar Code) again, so it starts with the
                // container's environment: its engines check it (an engine
                // running on this Mac is refused) and its API engine's tools
                // run in the container.
                let root = st.borrow().root.clone();
                plugins::with(|p| p.restart(&root));
                // Activate the selected mode (Lock In or Vibe) so Makelar Code
                // opens immediately in Vibe mode with the isolated container.
                set_mode(app, &st, current_mode(app));
            });
        }));
        // The Network panel (workspace_fs.rs).
        let weak = app.as_weak();
        app.on_iso_net_answer(in_window!(move |host, allow, remember| workspace_fs::answer_network(&weak.unwrap(), &host, allow, remember)));
        let weak = app.as_weak();
        app.on_iso_net_flip(in_window!(move |host, allow| workspace_fs::flip_network(&weak.unwrap(), &host, allow)));
        let weak = app.as_weak();
        app.on_iso_net_mode(in_window!(move |mode| workspace_fs::set_network_mode(&weak.unwrap(), mode)));
        let weak = app.as_weak();
        app.on_iso_net_refresh(in_window!(move || workspace_fs::refresh_net_panel(&weak.unwrap())));
        let weak = app.as_weak();
        app.on_iso_net_clear(in_window!(move || workspace_fs::clear_network(&weak.unwrap())));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_copy_again(in_window!(move || {
            let st = state_iso.clone();
            workspace_fs::copy_again(&weak.unwrap(), move |app, first_file| show_isolated_workspace(app, &st, first_file));
        }));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_destroy(in_window!(move || {
            let app = weak.unwrap();
            let isolated_local = workspace_fs::destroy(&app);
            let restored_project = leave_isolated_folder(&app, &state_iso, isolated_local.as_deref());
            // Only restart plugins on the host workspace when returning to a
            // separate trusted project — never on the untrusted folder that
            // was just isolated and destroyed.
            if restored_project {
                let root = state_iso.borrow().root.clone();
                plugins::with(|p| p.restart(&root));
                refresh_plugin_panel(&app);
            } else {
                plugins::with(|p| p.close());
                refresh_plugin_panel(&app);
            }
        }));
    }

    // ── Menu bar ─────────────────────────────────────────────────────────
    {
        let (weak, state, perf_timer) = (app.as_weak(), state.clone(), perf_timer.clone());
        app.on_menu_action(in_window!(move |action| {
            let app = weak.unwrap();
            // Let the menu close (and the native one return) first.
            let (state, perf_timer, action) = (state.clone(), perf_timer.clone(), action.to_string());
            slint::Timer::single_shot(Duration::ZERO, in_window!(move || menu_action(&app, &state, &perf_timer, &action)));
        }));
    }

    // ── Explorer ─────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_file_clicked(in_window!(move |item| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let path = PathBuf::from(item.path.as_str());
            if item.is_dir {
                if let Some(rel) = workspace_fs::parse_iso_virtual_path(&path) {
                    workspace_fs::toggle_iso_dir(&rel);
                } else {
                    s.tree.toggle(&path);
                }
                refresh_files(&app, &s);
                return;
            }
            s.open_file(&path);
            app.set_selected_path(item.path.clone());
            refresh_editor(&app, &s);
        }));
    }

    // ── Editor ───────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_key(in_window!(move |text, ctrl, meta, shift, _alt| {
            if std::env::var_os("KORUPSI_DEBUG_KEYS").is_some() {
                eprintln!("key {:?} ctrl={ctrl} meta={meta} shift={shift} alt={_alt}", text.as_str());
            }
            let app = weak.unwrap();
            // The completion list takes ↑↓ ↩ ⇥ Esc while it's open.
            if assist::key(&app, &state, text.as_str(), ctrl || meta || _alt || shift) {
                return true;
            }
            // ⌃Space (Ctrl+Space): completions here.
            let control = if cfg!(target_os = "macos") { meta } else { ctrl };
            if control && text.as_str() == " " {
                assist::trigger(&app, &state, true);
                return true;
            }
            if let Some(action) = global_key(text.as_str(), command(ctrl, meta), meta, _alt, shift, true) {
                run_action(&app, &state, action);
                return true;
            }
            if command(ctrl, meta) && !shift && !_alt && text.eq_ignore_ascii_case("s") && format_before_save(&state) {
                format_document(&app, &state, true);
                return true;
            }
            if command(ctrl, meta) && !_alt {
                match text.as_str() {
                    "=" | "+" => {
                        editor_command(&app, &state, "zoom-in");
                        return true;
                    }
                    "-" | "_" => {
                        editor_command(&app, &state, "zoom-out");
                        return true;
                    }
                    "0" if !shift => {
                        editor_command(&app, &state, "zoom-reset");
                        return true;
                    }
                    "k" | "K" if !shift => {
                        inline_edit::open(&app, &state);
                        return true;
                    }
                    "l" | "L" if !shift && cfg!(target_os = "macos") => {
                        quote_editor_selection(&app, &state);
                        return true;
                    }
                    _ => {}
                }
            }
            if command(ctrl, meta) && _alt && !shift && !cfg!(target_os = "macos") && text.eq_ignore_ascii_case("l") {
                quote_editor_selection(&app, &state);
                return true;
            }
            let backspace = text.as_str() == SharedString::from(slint::platform::Key::Backspace).as_str();
            let mut s = state.borrow_mut();
            if s.editor().is_markdown() && s.editor().md_mode == 1 {
                return false;
            }
            let started = Instant::now();
            // The Control key itself: `meta` on macOS (where `ctrl` is Command).
            let ctl = if cfg!(target_os = "macos") { meta } else { ctrl };
            let handled = editor_key(&mut s, text.as_str(), command(ctrl, meta), ctl, shift, _alt);
            after_editor_key(&app, &state, &mut s);
            if handled {
                refresh_editor(&app, &s);
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                app.set_status(format!("{}   ·   key → model {ms:.2} ms", s.status).into());
                drop(s);
                // Backspace narrows the list; other keys (moves) close it.
                if backspace {
                    assist::deleted(&app, &state);
                } else {
                    assist::hide_all(&app);
                }
            }
            handled
        }));
    }
    {
        let state = state.clone();
        app.on_md_copy_raw(in_window!(move || {
            let mut s = state.borrow_mut();
            let text = s.editor().rope().to_string();
            if let Some(cb) = s.clipboard.as_mut() {
                let _ = cb.set_text(text);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_md_mode_set(in_window!(move |mode| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().md_mode = mode;
            refresh_editor(&app, &s);
            drop(s);
            app.invoke_focus_editor();
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_text(in_window!(move |text| {
            let mut s = state.borrow_mut();
            if s.editor().id.is_none() || text.is_empty() {
                return;
            }
            let text = text.replace("\r\n", "\n");
            s.editor_mut().each(true, |e, _| e.type_text(&text));
            let app = weak.unwrap();
            refresh_editor(&app, &s);
            drop(s);
            assist::typed(&app, &state, &text);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll_to(in_window!(move |line| {
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_to(line.max(0) as usize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll(in_window!(move |px| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_by_px(px, format::line_height());
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll_cols(in_window!(move |cols| {
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_cols(cols as isize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_press(in_window!(move |row, col, shift, alt| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
            if alt && !shift {
                s.editor_mut().toggle_caret_at(line, col);
                return refresh_editor(&weak.unwrap(), &s);
            }
            s.editor_mut().single_caret();
            match if shift { 1 } else { s.count_click(line, col) } {
                2 => s.editor_mut().select_word_at(line, col),
                3 => s.editor_mut().select_line(line),
                _ => s.editor_mut().press(line, col, shift),
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_drag(in_window!(move |row, col| {
            let mut s = state.borrow_mut();
            let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
            s.editor_mut().drag(line, col);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_gutter(in_window!(move |row, col| {
            let app = weak.unwrap();
            let line = state.borrow().editor().line_at_row(row.max(0) as usize);
            // The first cell holds the fold markers; then blame annotations
            // (when shown); the numbers toggle a breakpoint.
            let blame = app.get_blame_cells();
            if blame > 0 && col >= 1 && col <= blame {
                return show_commit_of_line(&app, &state, line);
            }
            if col <= 0 {
                let mut s = state.borrow_mut();
                s.editor_mut().toggle_fold_at(line);
                refresh_editor(&app, &s);
            } else {
                toggle_breakpoint(&app, &state, line);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_jump(in_window!(move |row, col| {
            let app = weak.unwrap();
            {
                let mut s = state.borrow_mut();
                let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
                s.editor_mut().press(line, col, false);
                refresh_editor(&app, &s);
            }
            jump_to_definition(&app, &state);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_resized(in_window!(move |visible| {
            let mut s = state.borrow_mut();
            let visible = visible.max(1) as usize;
            s.blank.visible = visible;
            for e in s.all_editors_mut() {
                e.visible = visible;
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }

    // ── Problems panel ───────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_problems_filter_changed(in_window!(move || refresh_problems(&weak.unwrap(), &state.borrow().root)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_problems_open(in_window!(move |i| {
            let Some(row) = PROBLEM_ROWS.with(|p| p.borrow().get(i.max(0) as usize).cloned()) else { return };
            let app = weak.unwrap();
            // A file's header opens the file at its first problem.
            let (line, col, len) = if row.severity == 0 {
                PROBLEM_ROWS.with(|p| p.borrow().get(i as usize + 1).map_or((0, 0, 0), |r| (r.line, r.col, r.len)))
            } else {
                (row.line, row.col, row.len)
            };
            open_location(&app, &state, &row.path, line, col, len);
        }));
    }

    // ── Tabs and find ────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_tab_clicked(in_window!(move |i| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            s.active = i.max(0) as usize;
            s.pending_close = None;
            git_diff::close();
            git_conflict::close();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_tab_close(in_window!(move |i| {
            let mut s = state.borrow_mut();
            s.close_tab(i.max(0) as usize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    // Language servers: a completion clicked, the mouse resting on a name.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_completion_pick(in_window!(move |row| assist::pick(&weak.unwrap(), &state, row.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_hover(in_window!(move |row, col| assist::mouse_at(&weak.unwrap(), &state, row, col)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_popover_action(in_window!(move |i| assist::pop_action(&weak.unwrap(), &state, i.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_change_bar(in_window!(move |row| assist::change_bar(&weak.unwrap(), &state, row.max(0) as usize)));
    }
    // The other pane of the split editor: a click there focuses it.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_focus(in_window!(move || {
            let mut s = state.borrow_mut();
            s.focus_other();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_tab_clicked(in_window!(move |i| {
            let mut s = state.borrow_mut();
            if s.focus_other() {
                s.active = (i.max(0) as usize).min(s.editors.len().saturating_sub(1));
            }
            git_diff::close();
            git_conflict::close();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_tab_close(in_window!(move |i| {
            let mut s = state.borrow_mut();
            if s.focus_other() {
                s.close_tab(i.max(0) as usize);
                // Still two panes: the focus goes back where it was.
                if s.side.is_some() {
                    s.focus_other();
                }
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_scroll(in_window!(move |px| {
            let mut s = state.borrow_mut();
            let Some(side) = s.side.as_mut() else { return };
            if let Some(e) = side.editors.get_mut(side.active) {
                e.scroll_by_px(px, format::line_height());
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_changed(in_window!(move |text| {
            let mut s = state.borrow_mut();
            let app = weak.unwrap();
            let opts = find::FindOptions { regex: app.get_find_regex(), match_case: app.get_find_case() };
            s.editor_mut().set_find(text.as_str(), opts);
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_next(in_window!(move |back| {
            let mut s = state.borrow_mut();
            s.editor_mut().find_next(back);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_replace(in_window!(move |with, all| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().preserve_case = app.get_replace_preserve_case();
            if all {
                let n = s.editor_mut().replace_all(with.as_str());
                s.status = format!("Replaced {n}");
            } else {
                s.editor_mut().replace_current(with.as_str());
            }
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_close(in_window!(move || {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().clear_find();
            app.set_find_open(false);
            app.invoke_focus_editor();
            refresh_editor(&app, &s);
        }));
    }

    wire_settings(&app, &state);
    wire_phone(&app);
    wire_vibe_chat_menu(&app);
    wire_vibe_chat_drag(&app);
    wire_undo_toast(&app);
    wire_chat_find(&app);
    wire_vibe_sheets(&app);
    wire_file_drop(&app);
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.global::<ComposerDrop>().on_paste(in_window!(move || weak.upgrade().is_some_and(|app| paste_attachments(&app, &state))));
    }
    wire_text_prompt(&app);
    dialog::wire(&app);
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_search_replace_all(in_window!(move || confirm_replace_in_files(&weak.unwrap(), &state)));
    }

    // ── Sidebar views: search, source control, run and debug, plugins ─────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_sidebar_mode_changed(in_window!(move |mode| refresh_view(&weak.unwrap(), &state, mode)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_search(in_window!(move |query| {
            let app = weak.unwrap();
            let root = state.borrow().root.clone();
            let started = Instant::now();
            // Containing / Matching Word / Regular Expression, as the macOS app.
            let opts = search_options(&app);
            let (include, exclude) = (app.get_search_include(), app.get_search_exclude());
            let (rows, capped) = match sidebar::search(&root, query.as_str(), opts, include.as_str(), exclude.as_str()) {
                Ok(found) => found,
                Err(e) => {
                    app.set_search_summary(e.into());
                    app.set_search_results(ModelRc::default());
                    return;
                }
            };
            let lines = rows.iter().filter(|r| r.line.is_some()).count();
            let files = rows.len() - lines;
            app.set_search_summary(match (query.is_empty(), lines) {
                (true, _) => SharedString::new(),
                (false, 0) => "No results".into(),
                _ => format!(
                    "{lines}{} results in {files} files · {} ms",
                    if capped { "+" } else { "" },
                    started.elapsed().as_millis()
                )
                .into(),
            });
            let items: Vec<SearchItem> = rows
                .into_iter()
                .map(|r| SearchItem {
                    path: r.path.to_string_lossy().as_ref().into(),
                    rel: r.rel.into(),
                    line: r.line.map_or(-1, |l| l as i32),
                    text: r.text.into(),
                })
                .collect();
            app.set_search_results(ModelRc::new(VecModel::from(items)));
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_open_at(in_window!(move |path, line| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let path = PathBuf::from(path.as_str());
            let path = if path.is_relative() { s.root.join(path) } else { path };
            s.open_file(&path);
            if line >= 0 && s.editor().path.as_deref() == Some(path.as_path()) {
                s.editor_mut().go_to_line(line as usize);
            }
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            app.invoke_focus_editor();
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_stage(in_window!(move |path, stage| {
            let app = weak.unwrap();
            let root = git_root(&state.borrow().root);
            if let Err(e) = sidebar::git_stage(&root, path.as_str(), stage) {
                app.set_status(format!("Git: {e}").into());
            }
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_stage_all(in_window!(move |stage| {
            let app = weak.unwrap();
            let root = git_root(&state.borrow().root);
            if let Err(e) = sidebar::git_stage_all(&root, stage) {
                app.set_status(format!("Git: {e}").into());
            }
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_commit(in_window!(move |message| commit(&weak.unwrap(), &git_root(&state.borrow().root), message.as_str())));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_commit_action(in_window!(move |action, hash, branch| {
            git_commit_action(&weak.unwrap(), &state, action.as_str(), hash.as_str(), branch.as_str());
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_prompt_done(in_window!(move |text, ok| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let prompt = s.prompt.take();
            let is_git = matches!(
                prompt,
                Some(Prompt::Branch(_) | Prompt::Tag(_) | Prompt::RenameBranch | Prompt::NewTag | Prompt::TagMessage(_) | Prompt::RemoteName | Prompt::RemoteUrl(_))
            );
            if !(is_git && ok) {
                app.set_git_prompt(SharedString::new());
                return;
            }
            let name = text.trim().to_owned();
            let git = korupsi_git::Git::new(git_root(&s.root));
            let title = match &prompt {
                Some(Prompt::Branch(_)) => "Create Branch",
                Some(Prompt::Tag(_) | Prompt::NewTag | Prompt::TagMessage(_)) => "Create Tag",
                Some(Prompt::RenameBranch) => "Rename Branch",
                _ => "Add Remote",
            };
            let done = match &prompt {
                Some(Prompt::Branch(hash)) => git.create_branch_at(&name, hash).map(|()| format!("Switched to new branch {name}")),
                Some(Prompt::Tag(hash)) => git.tag_commit(&name, hash).map(|()| format!("Tagged {} as {name}", &hash[..hash.len().min(8)])),
                Some(Prompt::RenameBranch) => git.rename_current_branch(&name).map(|()| format!("Renamed the branch to {name}")),
                // A name first, then (optionally) a message.
                Some(Prompt::NewTag) if !name.is_empty() => {
                    s.prompt = Some(Prompt::TagMessage(name.clone()));
                    app.set_git_prompt(format!("Message for tag {name} (optional: Enter for none)").into());
                    app.set_git_prompt_text(SharedString::new());
                    app.invoke_focus_git_prompt();
                    return;
                }
                Some(Prompt::TagMessage(tag)) => git.create_tag(tag, Some(&name)).map(|()| format!("Tagged HEAD as {tag}")),
                Some(Prompt::RemoteName) if !name.is_empty() => {
                    s.prompt = Some(Prompt::RemoteUrl(name.clone()));
                    app.set_git_prompt(format!("URL of remote {name}").into());
                    app.set_git_prompt_text(SharedString::new());
                    app.invoke_focus_git_prompt();
                    return;
                }
                Some(Prompt::RemoteUrl(remote)) => git.add_remote(remote, &name).map(|()| format!("Added remote {remote}")),
                _ => Err(korupsi_git::Error::Failed("A name is needed".into())),
            };
            GIT_LOG.with(|l| l.borrow_mut().add(title, &done.as_ref().map(Clone::clone).map_err(ToString::to_string)));
            match done {
                Ok(message) => {
                    app.set_git_prompt(SharedString::new());
                    app.set_status(message.into());
                }
                // The field stays open with the problem shown, to fix the name.
                Err(e) => {
                    let label = app.get_git_prompt();
                    let label = label.split("  —  ").next().unwrap_or_default().to_owned();
                    app.set_git_prompt(format!("{label}  —  {e}").into());
                    s.prompt = prompt;
                }
            }
            let root = s.root.clone();
            drop(s);
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_refresh(in_window!(move || refresh_git(&weak.unwrap(), &state.borrow().root)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_pick_repo(in_window!(move |index| pick_repo(&weak.unwrap(), &state, index.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_change_action(in_window!(move |action, path, staged| git_change_action(&weak.unwrap(), &state, action.as_str(), path.as_str(), staged)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_gd_action(in_window!(move |action, row, shift, cmd| git_diff_action(&weak.unwrap(), &state, action.as_str(), row, shift, cmd)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_cf_action(in_window!(move |action, i| conflict_action(&weak.unwrap(), &state, action.as_str(), i)));
    }
    {
        let (weak, action_state) = (app.as_weak(), state.clone());
        app.on_dbg_action(in_window!(move |action, arg| debug_action(&weak.unwrap(), &action_state, action.as_str(), arg.as_str())));
        // A session's news (a stop, output, the end) shows when it comes.
        let (weak, state) = (app.as_weak(), state.clone());
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), in_window!(move || {
            if let Some(app) = weak.upgrade() {
                debug_tick(&app, &state);
            }
        }));
        keep_timer(timer);
    }

    // ── Folders ──────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_open_folder(in_window!(move || pick_folder(&weak.unwrap(), &state)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_recent_clicked(in_window!(move |path| switch_folder(&weak.unwrap(), &state, PathBuf::from(path.as_str()))));
    }
    {
        let weak = app.as_weak();
        app.on_recent_query_edited(move |query| {
            let app = weak.unwrap();
            app.set_recent_query(query);
            refresh_recent_matches(&app);
        });
    }
    refresh_recent(&app, &state.borrow());

    // ── Explorer: right-click menu, header buttons, name field ───────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_explorer_action(in_window!(move |action, path, is_dir| {
            explorer_action(&weak.unwrap(), &state, action.as_str(), path.as_str(), is_dir);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_explorer_prompt_done(in_window!(move |text, ok| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let Some(prompt) = s.prompt.take().filter(|_| ok) else {
                app.set_explorer_prompt(SharedString::new());
                app.invoke_focus_editor();
                return;
            };
            let done = match &prompt {
                Prompt::New { parent, is_dir } => files::create(parent, text.as_str(), *is_dir).map(|made| {
                    s.tree.reveal(made.parent().unwrap_or(parent));
                    if !*is_dir {
                        s.open_file(&made);
                    }
                    made
                }),
                Prompt::Rename(from) => files::rename(from, text.as_str()).map(|to| {
                    s.tree.renamed(from, &to);
                    for e in s.all_editors_mut() {
                        e.moved(from, &to);
                    }
                    to
                }),
                // Source Control's prompts: not the explorer's field.
                _ => return,
            };
            match done {
                Ok(path) => {
                    s.status = sidebar::relative(&s.root, &path);
                    app.set_selected_path(path.to_string_lossy().as_ref().into());
                    app.set_explorer_prompt(SharedString::new());
                    app.invoke_focus_editor();
                }
                // The field stays open with the problem shown, to fix the name.
                Err(e) => {
                    s.status = e.clone();
                    let label = app.get_explorer_prompt();
                    let label = label.split("  —  ").next().unwrap_or_default().to_owned();
                    app.set_explorer_prompt(format!("{label}  —  {e}").into());
                    s.prompt = Some(prompt);
                }
            }
            refresh_files(&app, &s);
            refresh_editor(&app, &s);
        }));
    }

    // ── Command palette ──────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_palette_changed(in_window!(move |query| {
            let prompt = if state.borrow().palette_picker.is_none() { navigate::prompt_rows(&weak.unwrap(), &state, query.as_str()) } else { None };
            let mut s = state.borrow_mut();
            let rows = match &s.palette_picker {
                None if prompt.is_some() => prompt.unwrap_or_default(),
                Some(picks) => palette::filter(&format!(">{query}"), &[], picks),
                None => {
                    let mut commands = palette::commands(&s.recent.folders, &s.root);
                    let snapshot = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_bot_host").cloned()));
                    commands.extend(palette::agent_commands(snapshot.as_ref()));
                    if !query.trim().is_empty() {
                        commands.extend(settings_commands());
                    }
                    palette::filter(query.as_str(), &s.palette_files, &commands)
                }
            };
            let items: Vec<PaletteItem> = rows
                .iter()
                .map(|r| PaletteItem {
                    title: r.title.as_str().into(),
                    detail: r.detail.as_str().into(),
                    shortcut: r.shortcut.as_str().into(),
                    kind: r.kind,
                })
                .collect();
            s.palette_actions = rows.into_iter().map(|r| r.action).collect();
            weak.unwrap().set_palette_items(ModelRc::new(VecModel::from(items)));
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_palette_run(in_window!(move |i| {
            let action = state.borrow().palette_actions.get(i.max(0) as usize).cloned();
            if let Some(action) = action {
                run_action(&weak.unwrap(), &state, action);
            }
        }));
    }

    // ── Terminal ─────────────────────────────────────────────────────────
    // No shell until the panel is first shown: nothing runs for nothing.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_toggle(in_window!(move || {
            let app = weak.unwrap();
            let root = state.borrow().root.clone();
            toggle_terminal(&app, root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_key(in_window!(move |text, ctrl, meta, shift, alt| {
        // Elsewhere than macOS Ctrl+Shift+V is also Toggle Markdown Preview:
        // the terminal's paste comes first there.
        if !cfg!(target_os = "macos") {
            if let Some(taken) = active_terminal().and_then(|id| terminal_clipboard_key(&state, id, text.as_str(), ctrl, shift)) {
                return taken;
            }
        }
        // ⌘L (Ctrl+Alt+L elsewhere, Ctrl+L is the shell's): the selected
        // output into the chat as a chip.
        if text.eq_ignore_ascii_case("l") && !shift && if cfg!(target_os = "macos") { ctrl && !alt } else { ctrl && alt } {
            quote_terminal_selection(&weak.unwrap(), &state);
            return true;
        }
        // In the terminal, Ctrl+letter belongs to the shell (Ctrl+P is
        // history): elsewhere than macOS only Shift or non-letter shortcuts.
        if let Some(action) = global_key(text.as_str(), command(ctrl, meta), meta, alt, shift, cfg!(target_os = "macos")) {
            run_action(&weak.unwrap(), &state, action);
            return true;
        }
        let Some(id) = active_terminal() else { return false };
        if cfg!(target_os = "macos") {
            if let Some(taken) = terminal_clipboard_key(&state, id, text.as_str(), ctrl, shift) {
                return taken;
            }
        }
        // The physical Control key: Slint reports it as `meta` on macOS,
        // where `control` is Command (its shortcuts stay with the app).
        let control = if cfg!(target_os = "macos") { meta } else { ctrl };
        if cfg!(target_os = "macos") && ctrl {
            return false;
        }
        let app_cursor = editor_core::terminal::snapshot(id).is_some_and(|s| s.mode & 0x2 != 0);
        match terminal::key_bytes(text.as_str(), control, alt, app_cursor) {
            Some(bytes) => editor_core::terminal::write(id, &bytes),
            None => false,
        }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_new(in_window!(move || {
            let app = weak.unwrap();
            let root = if current_mode(&app) == WorkspaceMode::Vibe {
                chat_folder(&state.borrow().root)
            } else {
                state.borrow().root.clone()
            };
            new_terminal(&app, root);
        }));
    }
    {
        let weak = app.as_weak();
        app.on_term_tab_clicked(in_window!(move |i| {
            let count = TERMINALS.with(|t| t.borrow().len());
            if (i as usize) < count {
                ACTIVE_TERMINAL.with(|a| a.set(i as usize));
                let app = weak.unwrap();
                resize_active(&app);
                refresh_terminal(&app);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_tab_close(in_window!(move |i| {
            let app = weak.unwrap();
            let Some(id) = TERMINALS.with(|t| {
                let mut t = t.borrow_mut();
                ((i as usize) < t.len()).then(|| t.remove(i as usize))
            }) else { return };
            editor_core::terminal::close(id);
            let count = TERMINALS.with(|t| t.borrow().len());
            ACTIVE_TERMINAL.with(|a| {
                if a.get() > i as usize || a.get() >= count {
                    a.set(a.get().saturating_sub(1));
                }
            });
            // Closing the last tab hides the panel, as the macOS app does.
            if count == 0 {
                let _ = &state;
                app.set_term_visible(false);
                app.set_term_tabs(ModelRc::default());
                app.invoke_focus_editor();
            } else {
                resize_active(&app);
                refresh_terminal(&app);
            }
        }));
    }
    app.on_term_press(in_window!(move |row, col, right, shift| {
        let Some(id) = active_terminal() else { return };
        let (row, col) = (row.max(0) as u32, col.max(0) as u32);
        if shift {
            editor_core::terminal::select_update(id, row, col, right);
            return;
        }
        let now = Instant::now();
        let clicks = match TERM_PRESS.with(Cell::get) {
            Some((at, r, c, n)) if now - at < Duration::from_millis(450) && r == row as i32 && c.abs_diff(col as i32) <= 1 => n % 3 + 1,
            _ => 1,
        };
        TERM_PRESS.with(|p| p.set(Some((now, row as i32, col as i32, clicks))));
        match clicks {
            // A plain click only places the start: no selection until a drag.
            1 => editor_core::terminal::select_clear(id),
            2 => editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Word, row, col, right),
            _ => editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Line, row, col, right),
        };
    }));
    app.on_term_drag(in_window!(move |row, col, right| {
        let Some(id) = active_terminal() else { return };
        let (row, col) = (row.max(0) as u32, col.max(0) as u32);
        let Some((_, r, c, clicks)) = TERM_PRESS.with(Cell::get) else { return };
        if clicks == 1 && editor_core::terminal::selection_text(id).is_none() {
            editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Simple, r.max(0) as u32, c.max(0) as u32, false);
        }
        editor_core::terminal::select_update(id, row, col, right);
    }));
    let w = app.as_weak();
    app.on_term_resized(in_window!(move |cols, rows| {
        let Some(id) = active_terminal() else { return };
        let size = editor_core::terminal::Size {
            cols: cols.clamp(2, 1000) as u16,
            rows: rows.clamp(1, 500) as u16,
            ..Default::default()
        };
        editor_core::terminal::resize(id, size);
        if let Some(a) = w.upgrade() {
            refresh_terminal(&a);
        }
    }));
    let w = app.as_weak();
    app.on_term_scroll(in_window!(move |lines| {
        if lines == 0 {
            return;
        }
        if let Some(id) = active_terminal() {
            editor_core::terminal::scroll(id, lines);
            if let Some(a) = w.upgrade() {
                refresh_terminal(&a);
            }
        }
    }));

    // The close button: this window goes, the others stay.
    app.window().on_close_requested(in_window!(move || {
        close_window(id);
        slint::CloseRequestResponse::HideWindow
    }));
    app.show()?;
    WINDOWS.with(|w| w.borrow_mut().push((id, app)));
    Ok(())
}

window_local! {
    /// A window's repeating timers: they stop when it closes.
    static TIMERS: RefCell<Vec<slint::Timer>> = const { RefCell::new(Vec::new()) };
    /// The folder a window has open (none on the welcome page).
    static WORKSPACE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// True when the window has a real user project folder open (false for
    /// folder-free Agent launches using `agent-home`).
    static HAS_PROJECT_FOLDER: Cell<bool> = const { Cell::new(false) };
    /// Session id when this window is a popped-out single-thread window (A15/R10).
    static POPPED_OUT_SESSION: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The inspector's Files tab, by folder: read again when the tab is
    /// picked, not on every panel update while a chat streams.
    static INSPECTOR_FILES: RefCell<Option<(PathBuf, Vec<vibe::InspectorRow>)>> = const { RefCell::new(None) };
}

fn keep_timer(timer: slint::Timer) {
    TIMERS.with(|t| t.borrow_mut().push(timer));
}

/// The open windows' ids, oldest first.
fn open_windows() -> Vec<u32> {
    WINDOWS.with(|w| w.borrow().iter().map(|(id, _)| *id).collect())
}

/// Ends what a window started, as quitting the app did when each window
/// was its own process; hands back its handle to drop.
fn end_window(id: u32) -> Option<AppWindow> {
    let _w = window::enter(id);
    // A debug session ends with its window (and the program it started).
    if let Some(session) = DEBUGGER.with(|d| d.borrow_mut().session.take()) {
        session.stop();
    }
    // Plugins go with the window (the host stops them all).
    plugins::with(|p| p.shutdown());
    phone().remove_desktop_window(id);
    for id in TERMINALS.with(|t| t.take()) {
        editor_core::terminal::close(id);
    }
    WINDOWS.with(|w| {
        let mut w = w.borrow_mut();
        let i = w.iter().position(|(i, _)| *i == id)?;
        Some(w.remove(i).1)
    })
}

/// Closes a window (its close button, File ▸ Close Window): the app quits
/// with the last one.
fn close_window(id: u32) {
    let Some(app) = end_window(id) else { return };
    let _ = app.hide();
    // Dropped after the callback that closed it has returned.
    slint::Timer::single_shot(Duration::ZERO, move || {
        drop(app);
        window::forget(id);
    });
}

/// The app-wide shortcut for a key, if any. `letters` = Cmd/Ctrl+letter
/// may be taken (not in a terminal on Windows/Linux, see `on_term_key`).
/// The terminal's copy, paste and select-all keys: ⌘C/⌘V/⌘A on macOS,
/// Ctrl+Shift+C/V elsewhere (Ctrl+C stays the interrupt). Some when taken.
fn terminal_clipboard_key(state: &Rc<RefCell<State>>, id: u64, text: &str, ctrl: bool, shift: bool) -> Option<bool> {
    let shortcut = if cfg!(target_os = "macos") { ctrl } else { ctrl && shift };
    if !shortcut {
        return None;
    }
    let mut s = state.borrow_mut();
    match text.to_lowercase().as_str() {
        "c" => {
            terminal_copy(&mut s, id);
            Some(true)
        }
        "v" => Some(terminal_paste(&mut s, id)),
        "a" if cfg!(target_os = "macos") => Some(editor_core::terminal::select_all(id)),
        _ => None,
    }
}

/// The terminal's selection onto the clipboard.
fn terminal_copy(s: &mut State, id: u64) {
    if let (Some(text), Some(cb)) = (editor_core::terminal::selection_text(id), s.clipboard.as_mut()) {
        let _ = cb.set_text(text);
    }
}

/// The clipboard's text typed into the shell (bracketed when it asks).
fn terminal_paste(s: &mut State, id: u64) -> bool {
    let text = s.clipboard.as_mut().and_then(|cb| cb.get_text().ok()).unwrap_or_default();
    let mode = editor_core::terminal::snapshot(id).map_or(0, |snap| snap.mode);
    text.is_empty() || editor_core::terminal::write(id, &terminal::paste_bytes(&text, mode))
}

/// `mac_ctrl`: the Control key on macOS (Slint's `meta` there; ⌘ comes
/// as `ctrl`). `alt`: Option/Alt.
fn global_key(text: &str, cmd: bool, mac_ctrl: bool, alt: bool, shift: bool, letters: bool) -> Option<palette::Action> {
    let mut chars = text.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    if cmd && c.eq_ignore_ascii_case(&'q') {
        quit_hold::saw_key();
    }
    // User overrides from `<settings_dir>/keybindings.json` with `when` clauses.
    let user_bindings = keybindings::load_cached();
    if !user_bindings.is_empty() {
        let chord = keybindings::Chord { cmd, ctrl: mac_ctrl && cfg!(target_os = "macos"), shift, alt, key: c.to_ascii_lowercase() };
        let ctx = keybindings::KeyContext { editor_focus: letters, terminal_focus: !letters, ..Default::default() };
        if let Some(command) = keybindings::resolve(&user_bindings, chord, &ctx) {
            if command.is_empty() {
                return None; // explicitly unbound (`-command`)
            }
            return user_command_to_action(&command);
        }
    }
    if !cmd || (!letters && !shift && c.is_ascii_alphabetic()) {
        return None;
    }
    palette::global_action(c, shift)
}

fn user_command_to_action(command: &str) -> Option<palette::Action> {
    match command {
        "quick-open" => Some(palette::Action::QuickOpen),
        "show-commands" => Some(palette::Action::ShowCommands),
        "find-in-files" => Some(palette::Action::FindInFiles),
        "toggle-terminal" => Some(palette::Action::ToggleTerminal),
        "new-terminal" => Some(palette::Action::NewTerminal),
        "focus-editor" => Some(palette::Action::FocusEditor),
        "save" => Some(palette::Action::Save),
        "dictate" => Some(palette::Action::Editor("dictate")),
        "browser-preview" => Some(palette::Action::Editor("browser-preview")),
        "check-updates" => Some(palette::Action::Editor("check-updates")),
        "import-vscode-theme" => Some(palette::Action::Editor("import-vscode-theme")),
        "open-keybindings-json" => Some(palette::Action::Editor("open-keybindings-json")),
        other => palette::EDITOR_COMMANDS
            .iter()
            .find(|(id, _, _, _)| *id == other)
            .map(|(id, _, _, _)| palette::Action::Editor(id)),
    }
}

/// What the editor asked for while handling a key: the Open Folder dialog
/// or the find bar.
fn after_editor_key(app: &AppWindow, state: &Rc<RefCell<State>>, s: &mut State) {
    if std::mem::take(&mut s.want_open) {
        pick_folder(app, state);
    }
    if std::mem::take(&mut s.want_save_conflict) {
        if let Some(path) = s.editor().path.clone() {
            ask_save_conflict(app, state, path);
        }
    }
    if std::mem::take(&mut s.want_find) {
        if let Some(selected) = s.editor().selected_text().filter(|t| !t.contains('\n')) {
            app.set_find_text(selected.into());
        }
        app.set_find_open(true);
        app.invoke_focus_find();
    }
    if std::mem::take(&mut s.want_goto) {
        s.palette_picker = None;
        app.set_palette_placeholder(SharedString::new());
        app.invoke_open_palette(":".into());
    }
}

/// Opens the palette over the current folder's files.
fn open_palette(app: &AppWindow, state: &Rc<RefCell<State>>, prefix: &str) {
    {
        let mut s = state.borrow_mut();
        let root = s.root.clone();
        // Not the whole home folder when no project is open.
        s.palette_files = if HAS_PROJECT_FOLDER.with(|h| h.get()) { palette::files(&root) } else { Vec::new() };
        s.palette_picker = None;
        s.palette_prompt = None;
    }
    app.set_palette_placeholder(SharedString::new());
    app.invoke_open_palette(prefix.into());
}

/// Fills a sidebar view when it's shown.
fn refresh_view(app: &AppWindow, state: &Rc<RefCell<State>>, mode: i32) {
    match mode {
        2 => refresh_git(app, &state.borrow().root),
        3 => refresh_debug(app, &state.borrow().root),
        4 => {
            refresh_plugins(app, &mut state.borrow_mut());
            refresh_editor(app, &state.borrow());
        }
        _ => {}
    }
}

window_local! {
    /// Each Format Document gets a number; an older one's result is dropped.
    static FORMAT: Cell<u64> = const { Cell::new(0) };
}

/// Format Document: the formatter runs off the UI thread; its output goes
/// in if the text hasn't changed meanwhile. `then_save`: Save after (format
/// on save), also when there's no formatter.
fn format_document(app: &AppWindow, state: &Rc<RefCell<State>>, then_save: bool) {
    let (path, text, version, root) = {
        let s = state.borrow();
        let e = s.editor();
        let (Some(id), Some(path)) = (e.id, e.path.clone()) else { return };
        (path, e.rope().to_string(), editor_core::manager::global().lock().unwrap().version(id), s.root.clone())
    };
    if let Some(rel) = workspace_fs::parse_iso_virtual_path(&path) {
        if let Some(res) = workspace_fs::format_in_active_container(&rel, &text) {
            let mut s = state.borrow_mut();
            s.status = match res {
                Ok(formatted) => {
                    if s.editor_mut().apply_formatted(&formatted) {
                        "Formatted in isolated container".into()
                    } else {
                        "Already formatted".into()
                    }
                }
                Err(e) => format!("Container formatter: {e}"),
            };
            drop(s);
            if then_save {
                save_active(app, state);
            } else {
                refresh_editor(app, &state.borrow());
            }
            return;
        }
    }
    let Some(formatter) = format::for_file(&path, &root) else {
        if then_save {
            save_active(app, state);
        } else {
            app.set_status("No formatter for this file (rustfmt, Prettier, Ruff, Black, gofmt, swift-format)".into());
        }
        return;
    };
    let token = FORMAT.get() + 1;
    FORMAT.set(token);
    app.set_status(format!("Formatting with {}…", formatter.name).into());
    let (tx, rx) = std::sync::mpsc::channel();
    let file = path.clone();
    std::thread::spawn(move || {
        let _ = tx.send(formatter.run(&file, &text));
    });
    let (weak, state) = (app.as_weak(), state.clone());
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), in_window!(move || {
        let Ok(result) = rx.try_recv() else { return };
        keep.stop();
        let Some(app) = weak.upgrade() else { return };
        if FORMAT.get() != token {
            return;
        }
        {
            let mut s = state.borrow_mut();
            let same = s.editor().path.as_deref() == Some(path.as_path())
                && s.editor().id.is_some_and(|id| editor_core::manager::global().lock().unwrap().version(id) == version);
            s.status = match result {
                Ok(_) if !same => "Not formatted: the file changed while it was being formatted".into(),
                Ok(formatted) => {
                    if s.editor_mut().apply_formatted(&formatted) { "Formatted".into() } else { "Already formatted".into() }
                }
                Err(e) => e,
            };
            app.set_status(s.status.as_str().into());
            refresh_editor(&app, &s);
        }
        if then_save {
            save_active(&app, &state);
        }
    }));
}

/// Ensures Makelar Code is started in the panel so editor AI actions (`⌘K`,
/// Fix with AI, Review Comments) can dispatch to it immediately.
pub(crate) fn ensure_makelar_running(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let running = plugins::with(|p| p.panel.is_some());
    if !running {
        open_plugin(app, state, VIBE_PLUGIN);
    }
}

/// AI: Add Selection to Chat: the editor's
/// selection — or current cursor line if nothing is selected — into Makelar's
/// composer as a quote under its source ("`src/main.rs:10-12`"), with room
/// for a comment. Never sent.
fn quote_editor_selection(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (text, source) = {
        let s = state.borrow();
        let e = s.editor();
        let rope = e.rope();
        let (a, b) = match e.selection() {
            Some((a, b)) if a < b => (a, b),
            _ => {
                let line = rope.char_to_line(e.cursor.min(rope.len_chars())).min(rope.len_lines().saturating_sub(1));
                let start = rope.line_to_char(line);
                let mut end = if line + 1 < rope.len_lines() { rope.line_to_char(line + 1) } else { rope.len_chars() };
                while end > start && matches!(rope.char(end - 1), '\n' | '\r') {
                    end -= 1;
                }
                if start >= end {
                    return app.set_status("Select some text to quote".into());
                }
                (start, end)
            }
        };
        let (first, last) = (rope.char_to_line(a) + 1, rope.char_to_line(b.saturating_sub(1).max(a)) + 1);
        let name = e.path.as_deref().map_or_else(|| "untitled".to_owned(), |p| sidebar::relative(&s.root, p));
        (rope.slice(a..b).to_string(), chat_select::quote_source(&name, first, last))
    };
    ensure_makelar_running(app, state);
    app.set_plugin_shown(true);
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    let id = if id.is_empty() { "input".to_owned() } else { id };
    if !quote_into_composer(app, &id, &format!("{source}\n{text}")) {
        app.set_status("Makelar Code is starting: quote again in a moment".into());
    }
}

/// The terminal's selected output into the chat composer, always as an
/// attached chip, sent as a console block.
fn quote_terminal_selection(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let Some(text) = active_terminal().and_then(editor_core::terminal::selection_text).filter(|t| !t.trim().is_empty()) else {
        return app.set_status("Select terminal output to add it to the chat".into());
    };
    ensure_makelar_running(app, state);
    app.set_plugin_shown(true);
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    let id = if id.is_empty() { "input".to_owned() } else { id };
    if !attach_to_composer(app, &id, &chat_select::terminal_block(&text), true) {
        app.set_status("Makelar Code is starting: add it again in a moment".into());
    }
}

/// Sends one LSP diagnostic (row `idx`) or up to 10 active errors/warnings
/// (`idx < 0`) with surrounding source context straight to Makelar Code.
fn fix_problem_with_ai(app: &AppWindow, state: &Rc<RefCell<State>>, idx: i32) {
    let root = state.borrow().root.clone();
    let active_path = state.borrow().editor().path.clone();
    let mut selected: Vec<(std::path::PathBuf, usize, String, String)> = Vec::new();
    if idx >= 0 {
        if let Some(row) = PROBLEM_ROWS.with(|p| p.borrow().get(idx as usize).cloned()) {
            if row.severity > 0 {
                selected.push((row.path, row.line, row.text, row.detail));
            } else {
                for p in lsp::problems() {
                    if p.0 == row.path && selected.len() < 10 {
                        selected.push((p.0, p.1, p.5, p.6));
                    }
                }
            }
        }
    } else {
        let mut all = lsp::problems();
        // Prioritize active file diagnostics, errors first.
        all.sort_by_key(|p| (active_path.as_deref() != Some(p.0.as_path()), p.4));
        for p in all.into_iter().take(10) {
            selected.push((p.0, p.1, p.5, p.6));
        }
    }
    if selected.is_empty() {
        app.set_status("No LSP diagnostics to fix".into());
        return;
    }
    let mut prompt = String::from("Please fix the following diagnostic(s):\n\n");
    for (path, line, msg, src) in &selected {
        let rel = sidebar::relative(&root, path);
        let src_tag = if src.is_empty() { String::new() } else { format!(" ({src})") };
        prompt.push_str(&format!("- `{rel}:{}`: {msg}{src_tag}\n", line + 1));
    }
    if selected.len() == 1 {
        let (path, line, _, _) = &selected[0];
        let text = state
            .borrow()
            .editors
            .iter()
            .find(|e| e.path.as_deref() == Some(path.as_path()))
            .map(|e| e.rope().to_string())
            .or_else(|| std::fs::read_to_string(path).ok());
        if let Some(text) = text {
            let lines: Vec<&str> = text.lines().collect();
            let lo = line.saturating_sub(8);
            let hi = (*line + 9).min(lines.len());
            if lo < hi {
                prompt.push_str("\nSurrounding code:\n```\n");
                for (i, l) in lines[lo..hi].iter().enumerate() {
                    prompt.push_str(&format!("{:>4} | {l}\n", lo + i + 1));
                }
                prompt.push_str("```\n");
            }
        }
    }
    inline_edit::send_prompt_to_makelar(app, state, &prompt, true);
}

/// Captures the last 45 non-empty lines of the active integrated terminal and
/// sends them to Makelar Code for diagnosis & fix.
fn fix_terminal_with_ai(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let text = active_terminal().and_then(editor_core::terminal::snapshot).map(|snap| {
        let lines: Vec<String> = terminal::rows(&snap)
            .iter()
            .map(|runs| {
                let mut out = String::new();
                for r in runs {
                    let at = out.chars().count();
                    out.extend(std::iter::repeat_n(' ', r.col.saturating_sub(at)));
                    out.push_str(&r.text);
                }
                out.trim_end().to_owned()
            })
            .filter(|l| !l.trim().is_empty())
            .collect();
        let start = lines.len().saturating_sub(45);
        lines[start..].join("\n")
    });
    let Some(output) = text.filter(|t| !t.trim().is_empty()) else {
        app.set_status("Terminal has no output to diagnose".into());
        return;
    };
    let prompt = format!("Please diagnose and fix the error from my terminal output:\n\n```\n{output}\n```");
    inline_edit::send_prompt_to_makelar(app, state, &prompt, true);
}

/// Resolves host-local rich `@` mentions (`@problems`, `@terminal`) in 0 ms
/// before submitting a composer message to Makelar Code.
fn resolve_host_mentions(text: &str, root: &std::path::Path) -> String {
    let tokens: Vec<&str> = text
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ')' | ']' | '"' | '\'')))
        .collect();
    let mut blocks = Vec::new();
    if tokens.contains(&"@problems") {
        let mut probs = lsp::problems();
        probs.sort_by_key(|p| p.4);
        let lines: Vec<String> = probs
            .into_iter()
            .take(25)
            .map(|p| {
                let rel = sidebar::relative(root, &p.0);
                let sev = match p.4 {
                    korupsi_lsp::Severity::Error => "error",
                    korupsi_lsp::Severity::Warning => "warning",
                    korupsi_lsp::Severity::Information => "info",
                    korupsi_lsp::Severity::Hint => "hint",
                };
                format!("- [{sev}] {rel}:{}: {} ({})", p.1 + 1, p.5, p.6)
            })
            .collect();
        if !lines.is_empty() {
            blocks.push(format!("<mention-problems>\n{}\n</mention-problems>", lines.join("\n")));
        }
    }
    if tokens.contains(&"@terminal") {
        if let Some(snap) = active_terminal().and_then(editor_core::terminal::snapshot) {
            let lines: Vec<String> = terminal::rows(&snap)
                .iter()
                .map(|runs| {
                    let mut out = String::new();
                    for r in runs {
                        let at = out.chars().count();
                        out.extend(std::iter::repeat_n(' ', r.col.saturating_sub(at)));
                        out.push_str(&r.text);
                    }
                    out.trim_end().to_owned()
                })
                .filter(|l| !l.trim().is_empty())
                .collect();
            let start = lines.len().saturating_sub(45);
            if start < lines.len() {
                blocks.push(format!("<mention-terminal>\n{}\n</mention-terminal>", lines[start..].join("\n")));
            }
        }
    }
    blocks.join("\n\n")
}

/// Save formats first: Format on Save is on and the open file has a path.
fn format_before_save(state: &Rc<RefCell<State>>) -> bool {
    let s = state.borrow();
    s.editor().id.is_some() && s.editor().path.is_some() && format::on_save()
}

/// Saves the open file, as Cmd/Ctrl+S does.
fn save_active(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let mut s = state.borrow_mut();
    if s.editor().id.is_some() {
        editor_key_rest(&mut s, 's', true, true, false);
        after_editor_key(app, state, &mut s);
    }
    refresh_editor(app, &s);
}

window_local! {
    /// The Problems panel's rows as shown (a click opens row i's place).
    static PROBLEM_ROWS: RefCell<Vec<problems_view::Row>> = const { RefCell::new(Vec::new()) };
}

/// Fills the Problems panel (when it's shown) from the language servers'
/// problems and the panel's toggles and filter.
fn refresh_problems(app: &AppWindow, root: &std::path::Path) {
    if !app.get_problems_shown() {
        return;
    }
    let filter = problems_view::Filter {
        errors: app.get_problems_errors(),
        warnings: app.get_problems_warnings(),
        infos: app.get_problems_infos(),
        text: app.get_problems_filter().to_string(),
    };
    let (rows, counts) = problems_view::rows(root, &lsp::problems(), &filter);
    let items: Vec<ProblemRow> = rows
        .iter()
        .map(|r| ProblemRow { severity: r.severity, text: r.text.as_str().into(), detail: r.detail.as_str().into(), place: r.place.as_str().into() })
        .collect();
    app.set_problems_rows(ModelRc::new(VecModel::from(items)));
    app.set_problems_counts(ModelRc::new(VecModel::from(counts.iter().map(|&n| n as i32).collect::<Vec<_>>())));
    PROBLEM_ROWS.with(|p| *p.borrow_mut() = rows);
}

/// View ▸ Problems: every problem the language servers report, in the
/// palette; picking one opens it.
fn show_problems(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let problems = lsp::all_problems();
    if problems.is_empty() {
        app.set_status("No problems".into());
        return;
    }
    let root = state.borrow().root.clone();
    let picks: Vec<palette::Command> = problems
        .into_iter()
        .map(|(path, line, col, len, severity, message)| {
            let mark = match severity {
                korupsi_lsp::Severity::Error => "⊗",
                korupsi_lsp::Severity::Warning => "⚠",
                _ => "ⓘ",
            };
            palette::Command {
                category: "",
                title: format!("{mark} {message}  —  {}:{}", sidebar::relative(&root, &path), line + 1),
                shortcut: None,
                action: palette::Action::OpenLocation(path, line, col, len),
            }
        })
        .collect();
    let n = picks.len();
    state.borrow_mut().palette_picker = Some(picks);
    app.set_palette_placeholder(format!("{n} problems: pick one to go there").into());
    app.invoke_open_palette(SharedString::new());
}

/// Split Editor's commands (`palette::PANE_COMMANDS`).
fn pane_command(app: &AppWindow, state: &Rc<RefCell<State>>, id: &str) {
    let mut s = state.borrow_mut();
    match id {
        "split-right" => s.split(false),
        "split-down" => s.split(true),
        "focus-other-pane" => {
            if !s.focus_other() {
                s.status = "The editor isn't split".into();
            }
        }
        "move-to-other-pane" => s.move_to_other(),
        _ => s.join_panes(),
    }
    git_diff::close();
    git_conflict::close();
    app.set_status(s.status.as_str().into());
    refresh_editor(app, &s);
    app.invoke_focus_editor();
}

/// A line command (`palette::EDITOR_COMMANDS`) on the open file.
fn editor_command(app: &AppWindow, state: &Rc<RefCell<State>>, id: &str) {
    if id == "format-document" {
        return format_document(app, state, false);
    }
    if id == "show-problems" {
        return show_problems(app, state);
    }
    if id == "toggle-problems" {
        app.set_problems_shown(!app.get_problems_shown());
        return refresh_problems(app, &state.borrow().root);
    }
    match id {
        "go-to-definition" => return navigate::definition(app, state, "textDocument/definition"),
        "go-to-type-definition" => return navigate::definition(app, state, "textDocument/typeDefinition"),
        "go-to-implementation" => return navigate::definition(app, state, "textDocument/implementation"),
        "find-references" => return navigate::references(app, state),
        "rename-symbol" => {
            if current_mode(app) == WorkspaceMode::Vibe {
                let title = app.get_vibe_chat().title.to_string();
                ask_text(app, "Rename Chat", "Chat title", "Rename", &title, |_, t| {
                    plugins::with(|p| {
                        p.set_value("rename_title", serde_json::Value::String(t));
                        p.action("rename_save");
                    });
                });
                return;
            }
            return navigate::rename(app, state);
        }
        "quick-fix" => return navigate::code_actions(app, state),
        "document-symbols" => return navigate::document_symbols(app, state),
        "workspace-symbols" => return navigate::open_workspace_symbols(app, state),
        // Where the keyboard is: the terminal's selection as a chip.
        "quote-in-chat" if app.get_term_has_focus() => return quote_terminal_selection(app, state),
        "quote-in-chat" => return quote_editor_selection(app, state),
        "browser-preview" => return browser_preview::open(app, None),
        "dictate" => return dictate_anywhere(app),
        "check-updates" => return check_for_updates(app),
        "import-vscode-theme" => return import_vscode_theme_dialog(app),
        "open-keybindings-json" => {
            if let Some(path) = keybindings::ensure_starter_file() {
                state.borrow_mut().open_file(&path);
                refresh_editor(app, &state.borrow());
                app.set_status("Opened keybindings.json (changes apply automatically on save)".into());
            }
            return;
        }
        _ => {}
    }
    let mut s = state.borrow_mut();
    if s.editor().id.is_none() {
        return;
    }
    let e = s.editor_mut();
    match id {
        "next-problem" | "previous-problem" => {
            let caret = e.lsp_position(e.cursor);
            match e.path.as_deref().and_then(|p| lsp::next_problem(p, caret, id == "previous-problem")) {
                Some((line, col, len)) => e.select_at(line, col, len),
                None => s.status = "No problems in this file".into(),
            }
        }
        "move-line-up" => e.move_lines(true),
        "move-line-down" => e.move_lines(false),
        "copy-line-up" => e.copy_lines(true),
        "copy-line-down" => e.copy_lines(false),
        "delete-line" => e.delete_lines(),
        "join-lines" => e.join_lines(),
        "insert-line-below" => e.open_line(false),
        "insert-line-above" => e.open_line(true),
        "indent-lines" => e.each(true, |e, _| e.tab(false)),
        "outdent-lines" => e.each(true, |e, _| e.tab(true)),
        "add-next-occurrence" | "skip-occurrence" => {
            if !e.add_next_occurrence(id == "skip-occurrence") {
                s.status = "No other occurrence".into();
            }
        }
        "select-all-occurrences" => {
            e.select_all_occurrences();
        }
        "add-cursor-above" => e.add_caret_vertical(true),
        "add-cursor-below" => e.add_caret_vertical(false),
        "next-change" | "previous-change" => {
            if !e.go_to_change(id == "previous-change") {
                s.status = "No changes since the last commit".into();
            }
        }
        "toggle-inlay-hints" => {
            inlay::ENABLED.set(!inlay::ENABLED.get());
            inlay::clear();
            s.status = if inlay::ENABLED.get() { "Inlay hints on" } else { "Inlay hints off" }.into();
        }
        "toggle-word-wrap" => {
            let next = !e.word_wrap;
            e.set_word_wrap(next);
            format::update_prefs(|p| p.word_wrap = next);
            s.status = if next { "Word wrap on" } else { "Word wrap off" }.into();
        }
        "zoom-in" | "zoom-out" | "zoom-reset" => {
            drop(s);
            let cur = format::prefs().font_size;
            let next = match id {
                "zoom-in" => (cur + 1.0).min(28.0),
                "zoom-out" => (cur - 1.0).max(9.0),
                _ => 13.0,
            };
            apply_editor_font_size(app, state, next);
            return;
        }
        "toggle-indent" => {
            let label = e.cycle_indent();
            s.status = format!("Indentation: {label}");
        }
        "toggle-eol" => {
            let eol = e.toggle_eol();
            s.status = format!("End of line: {eol}");
        }
        "inline-edit" => {
            drop(s);
            inline_edit::open(app, state);
            return;
        }
        "fix-with-ai" => {
            drop(s);
            fix_problem_with_ai(app, state, -1);
            return;
        }
        "fix-terminal-with-ai" => {
            drop(s);
            fix_terminal_with_ai(app, state);
            return;
        }
        "send-review-comments" => {
            drop(s);
            if !inline_edit::send_comments_to_makelar(app, state) {
                app.set_status("No review comments queued".into());
            }
            return;
        }
        "toggle-blame-gutter" => {
            s.blame_gutter = !s.blame_gutter;
            s.status = if s.blame_gutter { "Blame annotations on: click one to see its commit" } else { "Blame annotations off" }.into();
        }
        "toggle-blame" => {
            s.inline_blame = !s.inline_blame;
            s.status = if s.inline_blame { "Inline blame on" } else { "Inline blame off" }.into();
        }
        "revert-change" => {
            if !e.revert_change() {
                s.status = "The caret isn't on a change".into();
            }
        }
        _ => {}
    }
    app.set_status(s.status.as_str().into());
    refresh_editor(app, &s);
}

/// Does what a palette row or a global shortcut asks.
fn run_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: palette::Action) {
    use palette::Action as A;
    // The editor's own keys, run as if typed (same code, same status line).
    let editor_key_for = |c: char, shift: bool| {
        let mut s = state.borrow_mut();
        if s.editor().id.is_some() {
            editor_key_rest(&mut s, c, true, true, shift);
            after_editor_key(app, state, &mut s);
        }
        refresh_editor(app, &s);
        app.invoke_focus_editor();
    };
    match action {
        A::QuickOpen => open_palette(app, state, ""),
        A::GoToLinePrompt => {
            state.borrow_mut().palette_picker = None;
            app.set_palette_placeholder(SharedString::new());
            app.invoke_open_palette(":".into());
        }
        A::GoToLine(line, col) => {
            let mut s = state.borrow_mut();
            if s.editor().id.is_some() {
                s.editor_mut().go_to(line, col);
            }
            refresh_editor(app, &s);
            app.invoke_focus_editor();
        }
        A::Editor(id) if palette::PANE_COMMANDS.iter().any(|(c, ..)| *c == id) => pane_command(app, state, id),
        A::Rename(name) => navigate::rename_to(app, state, &name),
        A::CodeAction(i) => navigate::run_code_action(app, state, i),
        A::Editor(id) => {
            editor_command(app, state, id);
            app.invoke_focus_editor();
        }
        A::Git(id) => git_command(app, state, &id),
        A::AgentNav(what) => agent_nav(app, state, &what),
        A::OpenSetting(cat, title) => open_setting(app, cat, &title),
        A::ShowShortcuts => {
            let sheet = {
                let s = state.borrow();
                palette::shortcut_sheet(&s.recent.folders, &s.root)
            };
            state.borrow_mut().palette_picker = Some(sheet);
            app.set_palette_placeholder("Keyboard shortcuts: search, or pick one to run it".into());
            app.invoke_open_palette(SharedString::new());
        }
        A::Agent(action) => {
            if app.get_welcome() || current_mode(app) != WorkspaceMode::Agent {
                launch_agent_workspace(app, state);
            }
            plugins::with(|p| p.action(&action));
            refresh_plugin_panel(app);
        }
        A::OpenLocation(path, line, col, len) => open_location(app, state, &path, line, col, len),
        A::Debug(name, no_debug) => start_debugging(app, state, &name, no_debug),
        A::GitPick(id, value) => git_picked(app, state, &id, &value),
        A::ShowCommands => open_palette(app, state, ">"),
        A::OpenFolder => pick_folder(app, state),
        A::OpenRecent(folder) => switch_folder(app, state, folder),
        A::OpenFile(path) => {
            let mut s = state.borrow_mut();
            s.open_file(&path);
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            app.invoke_focus_editor();
            refresh_editor(app, &s);
        }
        A::Save if format_before_save(state) => {
            format_document(app, state, true);
            app.invoke_focus_editor();
        }
        A::Save => editor_key_for('s', false),
        A::CloseEditor => editor_key_for('w', false),
        // For the few seconds the Undo toast shows, ⌘Z undoes what it
        // offers (an archive, settle, snooze).
        A::Undo if app.global::<UndoToast>().get_shown() => app.global::<UndoToast>().invoke_undo(),
        A::Undo => editor_key_for('z', false),
        A::Redo => editor_key_for('z', true),
        A::SelectAll => editor_key_for('a', false),
        A::Find => editor_key_for('f', false),
        A::FindNext => editor_key_for('g', false),
        A::FindPrevious => editor_key_for('g', true),
        A::FindInFiles => {
            app.set_sidebar_mode(1);
            app.invoke_focus_search();
        }
        A::ShowView(mode) => {
            app.set_sidebar_mode(mode);
            refresh_view(app, state, mode);
        }
        A::NewTerminal => {
            let root = state.borrow().root.clone();
            new_terminal(app, root);
            app.invoke_focus_terminal();
        }
        A::CloseTerminal => app.invoke_term_tab_close(ACTIVE_TERMINAL.with(Cell::get) as i32),
        A::ToggleTerminal => {
            let root = if current_mode(app) == WorkspaceMode::Vibe {
                chat_folder(&state.borrow().root)
            } else {
                state.borrow().root.clone()
            };
            toggle_terminal(app, root);
        }
        A::FocusEditor => app.invoke_focus_editor(),
        A::ToggleMarkdownPreview | A::ToggleMarkdownSplit => {
            let target = if action == A::ToggleMarkdownSplit { 2 } else { 1 };
            let mut s = state.borrow_mut();
            if s.editor().is_markdown() {
                let mode = if s.editor().md_mode == target { 0 } else { target };
                s.editor_mut().md_mode = mode;
                refresh_editor(app, &s);
            } else {
                s.status = "Markdown preview is for .md files".into();
                app.set_status(s.status.as_str().into());
            }
            drop(s);
            app.invoke_focus_editor();
        }
    }
}

/// One menu bar item (see `MenuBar` in app.slint).
fn menu_action(app: &AppWindow, state: &Rc<RefCell<State>>, perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) {
    use palette::Action as A;
    let status = |s: &mut State, text: String| {
        s.status = text;
        app.set_status(s.status.as_str().into());
    };
    match action {
        "new-text-file" => {
            let mut s = state.borrow_mut();
            let mut e = Editor::new();
            e.visible = s.editor().visible;
            e.untitled();
            if let Some(here) = s.place() {
                s.back.push(here);
            }
            s.editors.push(e);
            s.active = s.editors.len() - 1;
            refresh_editor(app, &s);
            drop(s);
            app.invoke_focus_editor();
        }
        // The Plan & Usage sheet, as the chat's button, once Makelar Code
        // runs (it fills the sheet); else Vibe starts it, on its own screen.
        "usage" if plugins::with(|p| p.panel.as_ref().is_some_and(|x| x.plugin.name == VIBE_PLUGIN)) => open_sheet(app, "usage"),
        "usage" | "diagnostics" => {
            if current_mode(app) != WorkspaceMode::Vibe {
                set_mode(app, state, WorkspaceMode::Vibe);
            }
            plugins::with(|p| p.action(if action == "usage" { "toggle_usage" } else { "diagnostics_open" }));
            refresh_plugin_panel(app);
        }
        "new-scratch" => {
            if let Err(e) = new_scratch_chat() {
                app.set_status(format!("Couldn't start a scratch chat: {e}").into());
            }
        }
        "turn-into-project" => {
            let scratch = state.borrow().root.clone();
            let Some(parent) = rfd::FileDialog::new().set_title("Where should the project go?").set_directory(korupsi_plugin_sdk::home_dir().unwrap_or_default()).pick_folder() else { return };
            let window = app.get_window_id() as u32;
            ask_text(app, "Turn Into Project", "Project folder name", "Create", "", move |app, name| match turn_into_project(&scratch, &parent, &name) {
                Ok(to) => {
                    NEXT_WINDOW_MODE.with(|m| m.set(Some(WorkspaceMode::Vibe)));
                    if open_window(Some(to), None).is_ok() {
                        close_window(window);
                    }
                }
                Err(e) => dialog::tell(app, dialog::Level::Warning, "Turn Into Project", &e),
            });
        }
        "new-window" => {
            // In this process, as the macOS app: one app however many windows.
            // It starts on the welcome page (Lock In or Vibe, a folder).
            if let Err(e) = open_window(None, None) {
                app.set_status(format!("Couldn't open a window: {e}").into());
            }
        }
        "open-file" => {
            let (weak, state) = (app.as_weak(), state.clone());
            let start = state.borrow().root.clone();
            if let Some(path) = rfd::FileDialog::new().set_title("Open").set_directory(start).pick_file() {
                if let Some(app) = weak.upgrade() {
                    run_action(&app, &state, A::OpenFile(path));
                }
            }
        }
        "open-folder" => run_action(app, state, A::OpenFolder),
        "open-isolated" => workspace_fs::open_dialog(app),
        // The same as the Destroy button.
        "destroy-isolated" => app.invoke_iso_destroy(),
        "clear-recent" => {
            let mut s = state.borrow_mut();
            s.recent.clear();
            refresh_recent(app, &s);
        }
        // A new file has nowhere to go yet: ask where, as Save As.
        // ⌘S in a chat puts its draft aside.
        "save" if current_mode(app) == WorkspaceMode::Vibe && state.borrow().editor().id.is_none() => stash_prompt(app),
        "stash-prompt" => stash_prompt(app),
        // ⌘⌥1…9: the project's actions.
        _ if action.starts_with("run-action:") => {
            let n: usize = action["run-action:".len()..].parse().unwrap_or(0);
            let index = app.get_vibe_chat().script_keys.row_data(n.saturating_sub(1)).unwrap_or(-1);
            if index >= 0 {
                plugins::with(|p| p.action(&format!("run_script:{index}")));
            }
        }
        "stash-clear" => {
            save_stash(&[]);
            refresh_stash(app);
        }
        _ if action.starts_with("stash-restore:") => {
            if let Ok(n) = action["stash-restore:".len()..].parse::<usize>() {
                restore_prompt(app, n);
            }
        }
        "save" if state.borrow().editor().id.is_some() && state.borrow().editor().path.is_none() => save_as(app, state),
        "save" => run_action(app, state, A::Save),
        "save-as" => save_as(app, state),
        "save-all" => {
            let mut s = state.borrow_mut();
            let mut failed = Vec::new();
            let mut saved = 0;
            let mut conflict = None;
            for e in s.all_editors_mut().filter(|e| e.is_dirty() && e.path.is_some()) {
                // Changed on disk too: asked about (one at a time), not overwritten.
                if e.disk_state() == editor_core::buffer::BufferStaleness::ModifiedExternally {
                    conflict = conflict.or_else(|| e.path.clone());
                    continue;
                }
                match e.save() {
                    Ok(()) => saved += 1,
                    Err(err) => failed.push(err),
                }
            }
            let text = if failed.is_empty() { format!("Saved {saved} files") } else { format!("Save failed: {}", failed.join("; ")) };
            status(&mut s, text);
            refresh_editor(app, &s);
            if let Some(path) = conflict {
                ask_save_conflict(app, state, path);
            }
        }
        "rename" => {
            let path = state.borrow().editor().path.clone();
            if let Some(path) = path {
                explorer_action(app, state, "rename", &path.to_string_lossy(), false);
            }
        }
        a if a.starts_with(open_in::ACTION) => {
            let open = {
                let s = state.borrow();
                let e = s.editor();
                e.path.clone().map(|p| (p, e.caret().0 + 1))
            };
            match open {
                Some((path, line)) => open_in_editor(app, &a[open_in::ACTION.len()..], &path, Some(line)),
                None => app.set_status("Open a file first".into()),
            }
        }
        "reveal" => {
            if let Some(path) = state.borrow().editor().path.clone() {
                reveal(&path);
            }
        }
        "revert" => {
            let mut s = state.borrow_mut();
            let text = match s.editor_mut().revert() {
                Ok(()) => "Reverted to the saved file".into(),
                Err(e) => format!("Can't revert: {e}"),
            };
            status(&mut s, text);
            refresh_editor(app, &s);
        }
        "close-editor" => run_action(app, state, A::CloseEditor),
        id if palette::PANE_COMMANDS.iter().any(|(c, ..)| *c == id) => pane_command(app, state, id),
        "close-folder" => {
            let mut s = state.borrow_mut();
            s.join_panes();
            for mut e in s.editors.drain(..) {
                e.close();
            }
            s.active = 0;
            refresh_editor(app, &s);
        }
        "close-window" => close_window(app.get_window_id() as u32),
        "quit" => quit_pressed(app),
        "undo" => run_action(app, state, A::Undo),
        "redo" => run_action(app, state, A::Redo),
        // Edit ▸ Copy/Paste/Select All act where the keyboard is: the
        // terminal when it has it.
        "cut" | "copy" | "paste" | "select-all" if app.get_term_has_focus() => {
            let Some(id) = active_terminal() else { return };
            let mut s = state.borrow_mut();
            match action {
                "paste" => {
                    terminal_paste(&mut s, id);
                }
                "select-all" => {
                    editor_core::terminal::select_all(id);
                }
                _ => terminal_copy(&mut s, id),
            }
            drop(s);
            refresh_terminal(app);
        }
        "cut" | "copy" => {
            let mut s = state.borrow_mut();
            s.copy(action == "cut");
            refresh_editor(app, &s);
        }
        "paste" => {
            let mut s = state.borrow_mut();
            s.paste();
            refresh_editor(app, &s);
        }
        "select-all" => run_action(app, state, A::SelectAll),
        // In Vibe (no file under review) ⌘F finds in the chat.
        "find" if current_mode(app) == WorkspaceMode::Vibe && !app.get_review_open() => open_chat_find(app),
        "find-next" if app.global::<ChatFind>().get_shown() && !app.get_review_open() => chat_find_step(app, false),
        "find-previous" if app.global::<ChatFind>().get_shown() && !app.get_review_open() => chat_find_step(app, true),
        "find" => run_action(app, state, A::Find),
        "replace" => {
            app.set_replace_shown(true);
            run_action(app, state, A::Find);
        }
        "find-next" => run_action(app, state, A::FindNext),
        "find-previous" => run_action(app, state, A::FindPrevious),
        "go-to-line" => run_action(app, state, A::GoToLinePrompt),
        id if palette::EDITOR_COMMANDS.iter().any(|(c, ..)| *c == id) => editor_command(app, state, id),
        "toggle-comment" => {
            let mut s = state.borrow_mut();
            if s.editor().id.is_some() && !s.editor_mut().toggle_comment() {
                status(&mut s, "This language has no line comment".into());
            }
            refresh_editor(app, &s);
        }
        "find-in-files" => run_action(app, state, A::FindInFiles),
        "go-to-file" => run_action(app, state, A::QuickOpen),
        "command-palette" => run_action(app, state, A::ShowCommands),
        "toggle-sidebar" => app.set_sidebar_shown(!app.get_sidebar_shown()),
        "show-explorer" | "show-source-control" | "show-debug" | "show-plugins" => {
            let mode = match action {
                "show-explorer" => 0,
                "show-source-control" => 2,
                "show-debug" => 3,
                _ => 4,
            };
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(mode));
        }
        "next-sidebar" | "previous-sidebar" => {
            let step = if action == "next-sidebar" { 1 } else { 4 };
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView((app.get_sidebar_mode() + step) % 5));
        }
        "git-refresh" => {
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(2));
        }
        "toggle-terminal" => run_action(app, state, A::ToggleTerminal),
        "new-terminal" => run_action(app, state, A::NewTerminal),
        // ⌘. outside the terminal: Quick Fix.
        "interrupt-terminal" if !app.get_term_has_focus() => navigate::code_actions(app, state),
        "clear-terminal" | "interrupt-terminal" | "kill-terminal" => {
            if let Some(id) = active_terminal() {
                match action {
                    "clear-terminal" => {
                        // Ctrl+L redraws the prompt at the top; then drop the scrollback.
                        editor_core::terminal::write(id, b"\x0c");
                        editor_core::terminal::clear_scrollback(id);
                    }
                    "interrupt-terminal" => {
                        editor_core::terminal::write(id, b"\x03");
                    }
                    _ => {
                        editor_core::terminal::kill_foreground(id);
                    }
                }
                refresh_terminal(app);
            }
        }
        "toggle-plugin-panel" => {
            if app.get_plugin_shown() {
                app.set_plugin_shown(false);
            } else {
                let first = plugins::with(|p| p.panel.as_ref().map(|x| x.plugin.name.clone()));
                let name = first.or_else(|| plugins::panel_plugins().first().map(|p| p.name.clone()));
                match name {
                    Some(name) => open_plugin(app, state, &name),
                    None => {
                        let mut s = state.borrow_mut();
                        status(&mut s, "No plugin with a panel is installed".into());
                    }
                }
            }
        }
        "mode-lock-in" => set_mode(app, state, WorkspaceMode::LockIn),
        "mode-vibe" => set_mode(app, state, WorkspaceMode::Vibe),
        "mode-agent" => set_mode(app, state, WorkspaceMode::Agent),
        "mode-cycle" => set_mode(app, state, current_mode(app).next()),
        "launch-agent" => launch_agent_workspace(app, state),
        "agent-shortcuts" => run_action(app, state, A::ShowShortcuts),
        // ⌘T outside Agent mode: Go to Symbol in Workspace.
        "agent-new-thread" if current_mode(app) != WorkspaceMode::Agent => navigate::open_workspace_symbols(app, state),
        // The same keys add a caret above or below outside Agent mode.
        "agent-prev-bot" | "agent-next-bot" if current_mode(app) != WorkspaceMode::Agent => {
            editor_command(app, state, if action == "agent-prev-bot" { "add-cursor-above" } else { "add-cursor-below" })
        }
        "agent-new-bot" | "agent-prev-bot" | "agent-next-bot" | "agent-prev-thread" | "agent-next-thread" => agent_nav(app, state, action),
        a if a.strip_prefix("agent-bot-").is_some_and(|d| d.parse::<u8>().is_ok()) => agent_nav(app, state, a),
        "toggle-agent-roster" => app.set_agent_roster_shown(!app.get_agent_roster_shown()),
        "toggle-agent-inspector" => app.set_agent_inspector_shown(!app.get_agent_inspector_shown()),
        "agent-search" => refresh_plugin_panel(app),
        "agent-back-welcome" => {
            app.set_welcome(true);
        }
        "agent-new-thread" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                plugins::with(|p| p.action(&format!("reset_thread:{bot_id}")));
                refresh_plugin_panel(app);
            }
        }
        "agent-pick-cwd" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                let current_cwd = app.get_agent_active().cwd.to_string();
                let weak = app.as_weak();
                slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
                    let mut dialog = rfd::FileDialog::new().set_title("Attach Working Folder to Bot");
                    if !current_cwd.is_empty() {
                        let p = PathBuf::from(&current_cwd);
                        if p.is_dir() {
                            dialog = dialog.set_directory(&p);
                        }
                    }
                    let Some(folder) = dialog.pick_folder() else { return };
                    let Some(app) = weak.upgrade() else { return };
                    let path = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
                    plugins::with(|p| {
                        p.set_value("cwd", serde_json::Value::String(path.to_string_lossy().into_owned()));
                        p.action(&format!("set_bot_cwd:{bot_id}"));
                    });
                    refresh_plugin_panel(&app);
                }));
            }
        }
        "agent-clear-cwd" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                plugins::with(|p| {
                    p.set_value("cwd", serde_json::Value::String(String::new()));
                    p.action(&format!("set_bot_cwd:{bot_id}"));
                });
                refresh_plugin_panel(app);
            }
        }
        "agent-open-cwd-lock-in" => {
            let cwd = app.get_agent_active().cwd.to_string();
            if !cwd.is_empty() {
                let path = PathBuf::from(&cwd);
                if path.is_dir() {
                    app.set_workspace_mode(WorkspaceMode::LockIn as i32);
                    switch_folder(app, state, path);
                    set_mode(app, state, WorkspaceMode::LockIn);
                }
            }
        }
        _ if action.starts_with("agent-trust:") => {
            let rest = &action["agent-trust:".len()..];
            if !rest.is_empty() {
                plugins::with(|p| p.action(&format!("set_bot_trust:{rest}")));
                refresh_plugin_panel(app);
            }
        }
        _ if action.starts_with("agent-cmd:") => {
            let cmd = &action["agent-cmd:".len()..];
            if !cmd.is_empty() {
                plugins::with(|p| p.action(cmd));
                refresh_plugin_panel(app);
            }
        }
        "agent-restart" => {
            let root = state.borrow().root.clone();
            let restarted = plugins::with(|p| {
                if p.is_open(AGENT_PLUGIN) {
                    p.restart(&root);
                    true
                } else {
                    false
                }
            });
            if !restarted {
                set_mode(app, state, WorkspaceMode::Agent);
            } else {
                refresh_plugin_panel(app);
            }
        }
        "agent-open-plugins" => {
            if HAS_PROJECT_FOLDER.with(|h| h.get()) {
                set_mode(app, state, WorkspaceMode::LockIn);
            } else {
                app.set_workspace_mode(WorkspaceMode::LockIn as i32);
                app.set_welcome(false);
                plugins::with(|p| p.set_host_chrome(false));
            }
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(4));
        }
        "toggle-vibe-list" => app.set_vibe_list_shown(!app.get_vibe_list_shown()),
        "vibe-chat-search" => refresh_plugin_panel(app),
        // The Settled heading folds or unfolds its conversations.
        "vibe-toggle-settled" => {
            VIBE_SETTLED_OPEN.with(|o| o.set(!o.get()));
            LAST_VIBE_CHATS_KEY.with(|k| *k.borrow_mut() = None);
            refresh_plugin_panel(app);
        }
        "toggle-inspector" => {
            app.set_vibe_inspector_shown(!app.get_vibe_inspector_shown());
            // Files may have changed outside the chat: measured again.
            if app.get_vibe_inspector_shown() {
                plugins::with(|p| p.action("changes_refresh"));
            }
            refresh_inspector(app);
        }
        _ if action.starts_with("inspector-tab:") => {
            app.set_vibe_inspector_tab(action["inspector-tab:".len()..].parse().unwrap_or(0));
            INSPECTOR_FILES.with(|c| c.borrow_mut().take());
            if app.get_vibe_inspector_tab() == 0 {
                plugins::with(|p| p.action("changes_refresh"));
            }
            refresh_inspector(app);
        }
        // A row of the inspector: Open in Editor (Lock In, the file open),
        // or the plugin's action (a file's diff).
        _ if action.starts_with("inspector-row:") => {
            let a = &action["inspector-row:".len()..];
            if let Some(path) = a.strip_prefix("review:") {
                let root = if current_mode(app) == WorkspaceMode::Vibe {
                    chat_folder(&state.borrow().root)
                } else {
                    state.borrow().root.clone()
                };
                open_review(app, &root, path);
            } else if let Some(url) = a.strip_prefix("open-url:") {
                open_url(url);
            } else if let Some(path) = a.strip_prefix("open-tab:open-editor:") {
                // In a tab of the editor, the chat staying in front.
                let path = PathBuf::from(path);
                let mut s = state.borrow_mut();
                s.open_file(&path);
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                app.set_status(format!("Opened {name} in a new editor tab (Lock In shows it)").into());
            } else if let Some(path) = a.strip_prefix("copy-path:open-editor:") {
                let copied = arboard::Clipboard::new().and_then(|mut cb| cb.set_text(path.to_owned())).is_ok();
                app.set_status(if copied { "Copied the path".into() } else { "Couldn't copy the path".into() });
            } else if let Some(path) = a.strip_prefix("reveal:open-editor:") {
                reveal(std::path::Path::new(path));
            } else if let Some(path) = a.strip_prefix("open-editor:") {
                set_mode(app, state, WorkspaceMode::LockIn);
                let path = PathBuf::from(path);
                let mut s = state.borrow_mut();
                s.open_file(&path);
                app.set_selected_path(path.to_string_lossy().as_ref().into());
                refresh_editor(app, &s);
                drop(s);
                app.invoke_focus_editor();
            } else if !a.is_empty() {
                plugins::with(|p| p.action(a));
            }
        }
        // Vibe's title menu: the plugin's actions, a name asked where needed.
        "chat-copy-link" => {
            let id = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions")?["current"].as_str().map(str::to_owned)));
            match id.filter(|id| !id.is_empty()) {
                Some(id) => copy_chat_link(app, &id, &state.borrow().root),
                None => app.set_status("This chat isn't saved yet".into()),
            }
        }
        "chat-pop-out" => {
            let id = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions")?["current"].as_str().map(str::to_owned)));
            match id.filter(|id| !id.is_empty()) {
                Some(id) => pop_out_chat(id, state.borrow().root.clone()),
                None => app.set_status("Send a message first before popping out this chat".into()),
            }
        }
        "chat-dock" => dock_popout_to_main(app, state),
        "focus-next-area" => {
            // Cycle keyboard focus between main window areas (F6).
            static FOCUS_AREA: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let step = FOCUS_AREA.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match current_mode(app) {
                WorkspaceMode::Vibe => {
                    let areas = if app.get_term_visible() { 3 } else { 2 };
                    match step % areas {
                        0 => {
                            app.set_sidebar_shown(true);
                            app.invoke_focus_vibe_sidebar();
                            app.set_status("Focus: Sidebar (↑↓ to move, Enter to open, F2 to rename)".into());
                        }
                        1 => {
                            let cd = app.global::<ComposerDrop>();
                            cd.set_focus_tick(cd.get_focus_tick() + 1);
                            app.set_status("Focus: Composer".into());
                        }
                        _ => {
                            app.invoke_focus_terminal();
                            app.set_status("Focus: Terminal".into());
                        }
                    }
                }
                _ => {
                    let areas = 1 + usize::from(app.get_term_visible()) + usize::from(app.get_plugin_shown());
                    match step % areas.max(1) {
                        0 => {
                            app.invoke_focus_editor();
                            app.set_status("Focus: Editor".into());
                        }
                        1 if app.get_term_visible() => {
                            app.invoke_focus_terminal();
                            app.set_status("Focus: Terminal".into());
                        }
                        _ => {
                            let cd = app.global::<ComposerDrop>();
                            cd.set_focus_tick(cd.get_focus_tick() + 1);
                            app.set_status("Focus: Chat".into());
                        }
                    }
                }
            }
        }
        "vibe-nav:up" | "vibe-nav:down" | "vibe-nav:open" | "vibe-nav:rename" => {
            vibe_sidebar_nav(app, &action["vibe-nav:".len()..]);
        }
        "chat-rename" => {
            let title = app.get_vibe_chat().title.to_string();
            ask_text(app, "Rename Chat", "Chat title", "Rename", &title, |_, t| {
                plugins::with(|p| {
                    p.set_value("rename_title", serde_json::Value::String(t));
                    p.action("rename_save");
                });
            });
        }
        // Left empty, the plugin names it from the first message.
        "chat-worktree" => ask_text_or_empty(app, "New Worktree Chat", "Name, e.g. fix-parser · empty: named from your first message", "Create", |_, name| {
            plugins::with(|p| {
                p.set_value("worktree_name", serde_json::Value::String(name));
                p.action("worktree_create");
            });
        }),
        "chat-group-new" => {
            let session = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default().session;
            ask_text(app, "New Group", "Group name", "Create", "", move |_, name| {
                plugins::with(|p| p.action(&format!("group_set:{session}:{name}")));
            });
        }
        _ if action.starts_with("chat-group:") || action == "chat-group-clear" || action == "chat-archive" => {
            let session = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default().session;
            let a = match action {
                "chat-group-clear" => format!("group_clear:{session}"),
                "chat-archive" => format!("archive:{session}"),
                _ => format!("group_set:{session}:{}", &action["chat-group:".len()..]),
            };
            plugins::with(|p| p.action(&a));
        }
        // Vibe's sheets: All History…, Agent Map, Plan & Usage…, Send Feedback….
        _ if action.starts_with("sheet:") => open_sheet(app, &action["sheet:".len()..]),
        // Vibe's picker shortcuts: the composer opens its menu,
        // the sidebar footer its branch menu.
        _ if action.starts_with("composer-key:") => composer_key(app, &action["composer-key:".len()..]),
        "vibe-recent" | "vibe-recent-back" => switch_to_recent(app, action == "vibe-recent"),
        "composer-paste-text" => {
            let keys = app.global::<ComposerKeys>();
            keys.set_paste_tick(keys.get_paste_tick() + 1);
        }
        "snapshot-last" | "snapshot-pick" => take_snapshot(app, action == "snapshot-pick"),
        _ if action.starts_with("chat-plugin:") => {
            let a = action["chat-plugin:".len()..].to_owned();
            plugins::with(|p| p.action(&a));
        }
        // The review sheet: a file picked in its tree, Open File, close.
        _ if action.starts_with("review-pick:") => {
            let root = state.borrow().root.clone();
            show_review_file(app, &root, &action["review-pick:".len()..]);
        }
        "review-open-file" => {
            let root = state.borrow().root.clone();
            let path = root.join(app.get_review_path().as_str());
            app.set_review_open(false);
            set_mode(app, state, WorkspaceMode::LockIn);
            let mut s = state.borrow_mut();
            s.open_file(&path);
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            refresh_editor(app, &s);
        }
        // The reviewed file, or the chat's folder, in another editor.
        _ if action.starts_with("review-open-in:") => {
            let path = state.borrow().root.join(app.get_review_path().as_str());
            open_in_editor(app, &action["review-open-in:".len()..], &path, None);
        }
        _ if action.starts_with("chat-open-in:") => {
            let folder = chat_folder(&state.borrow().root);
            open_in_editor(app, &action["chat-open-in:".len()..], &folder, None);
        }
        "chat-reveal-folder" => reveal(&chat_folder(&state.borrow().root)),
        // Vibe ▸ Add Project Folder…: its conversations join
        // the sidebar. Deferred: the dialog runs a nested event loop.
        "vibe-add-project" => {
            let start = state.borrow().root.clone();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(folder) = rfd::FileDialog::new().set_title("Add Project Folder").set_directory(&start).pick_folder() {
                    let folder = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
                    plugins::with(|p| p.action(&format!("project_add:{}", folder.display())));
                }
            });
        }
        // Vibe ▸ Clone Repository…: the address, then the
        // folder it goes in; the plugin clones in the background and adds
        // it as a project.
        "vibe-clone-repo" => {
            let start = state.borrow().root.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| state.borrow().root.clone());
            ask_text(app, "Clone Repository", "https://github.com/org/repo.git", "Choose Folder…", "", move |_, url| {
                let url = url.trim().to_owned();
                if url.is_empty() {
                    return;
                }
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(parent) = rfd::FileDialog::new().set_title("Clone Into Folder").set_directory(&start).pick_folder() {
                        plugins::with(|p| {
                            p.set_value("clone_url", serde_json::json!(url));
                            p.set_value("clone_parent", serde_json::json!(parent.display().to_string()));
                            p.action("project_clone");
                        });
                    }
                });
            });
        }
        // Previous / Next Prompt: your messages in the chat on screen.
        "chat-prompt-prev" | "chat-prompt-next" => {
            let forward = action == "chat-prompt-next";
            let target = BODY_ROWS.with(|rows| CHAT.with(|c| {
                let c = c.borrow();
                chat_list::ChatList::prompt_target(&rows.borrow(), c.tops(), c.y, forward)
            }));
            match target {
                Some(row) => {
                    CHAT.with(|c| {
                        let mut c = c.borrow_mut();
                        let top = c.tops().get(row).copied().unwrap_or(0.0);
                        let room = (c.total() - c.h).max(0.0);
                        c.following = false;
                        c.scroll_request = Some((top - chat_list::ChatList::PROMPT_MARGIN).clamp(0.0, room));
                    });
                    place_body(app);
                }
                None => app.set_status(if forward { "No later prompt".into() } else { "No earlier prompt in what's loaded".into() }),
            }
        }
        "review-close" => app.set_review_open(false),
        "review-find" => {
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-ws" => {
            let next = !format::prefs().diff_hide_ws;
            format::update_prefs(|p| p.diff_hide_ws = next);
            app.set_review_hide_ws(next);
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-collapsed" => {
            let next = !format::prefs().diff_collapsed;
            format::update_prefs(|p| p.diff_collapsed = next);
            app.set_review_collapsed(next);
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-colorblind" => {
            let next = !format::prefs().diff_colorblind;
            format::update_prefs(|p| p.diff_colorblind = next);
            app.set_review_colorblind(next);
        }
        // Mention in Chat: the file goes with the next message (as `@file`).
        // The review sheet's source (remembered across opens).
        "review-source-uncommitted" => {
            format::update_prefs(|p| p.review_scope = "uncommitted".into());
            let root = state.borrow().root.clone();
            open_review(app, &root, "");
        }
        "review-source-chat" => {
            format::update_prefs(|p| p.review_scope = "chat".into());
            plugins::with(|p| p.action("review_all"));
        }
        "review-source-branch" | "review-source-commit" => {
            let scope = if action == "review-source-commit" { "commit" } else { "branch" };
            format::update_prefs(|p| p.review_scope = scope.into());
            let root = git_root(&state.borrow().root);
            let source = if scope == "commit" {
                Some(ReviewSource::LastCommit)
            } else {
                review_base(&root).map(ReviewSource::Branch)
            };
            match source.ok_or_else(|| "No main or master branch to compare with.".to_owned()).and_then(|s| review_source_texts(&root, &s)) {
                Ok((title, texts)) if texts.is_empty() => app.set_status(format!("{title}: no changes").into()),
                Ok((title, texts)) => open_review_texts(app, &root, &title, texts),
                Err(e) => app.set_status(e.into()),
            }
        }
        "review-cite" => {
            let rel = app.get_review_path().to_string();
            if rel.is_empty() {
                return;
            }
            let root = git_root(&state.borrow().root);
            let lines = REVIEW_TEXTS
                .with(|r| r.borrow().iter().find(|(p, _, _)| p == &rel).map(|(_, b, a)| sidebar::text_diff(b, a).0))
                .unwrap_or_else(|| sidebar::review_diff(&root, &rel));
            let changed: Vec<_> = lines.iter().filter(|l| l.kind == 1 || l.kind == 2).take(30).collect();
            let (first, last) = changed
                .iter()
                .filter_map(|l| (l.new > 0).then_some(l.new).or_else(|| (l.old > 0).then_some(l.old)))
                .fold((usize::MAX, 0usize), |(lo, hi), n| (lo.min(n), hi.max(n)));
            let source = if first <= last {
                chat_select::quote_source(&rel, first, last)
            } else {
                format!("`{rel}`")
            };
            let snippet = if changed.is_empty() {
                String::new()
            } else {
                changed
                    .iter()
                    .map(|l| format!("{}{}", if l.kind == 1 { "+" } else { "-" }, l.text))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let body = if snippet.is_empty() { source } else { format!("{source}\n{snippet}") };
            app.set_review_open(false);
            let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
            let id = if id.is_empty() { "input".to_owned() } else { id };
            if quote_into_composer(app, &id, &body) {
                app.set_status("Cited diff in chat: add your comment under it".into());
            }
        }
        "review-mention" => {
            let path = state.borrow().root.join(app.get_review_path().as_str());
            app.set_review_open(false);
            plugins::with(|p| {
                p.set_value("path", serde_json::Value::String(path.to_string_lossy().into_owned()));
                p.action("attach_file");
            });
        }
        // The chat's changes (or last-used Compare scope).
        "chat-review-all" => match format::prefs().review_scope.as_str() {
            "uncommitted" => {
                let root = state.borrow().root.clone();
                open_review(app, &root, "");
            }
            "branch" => {
                let root = git_root(&state.borrow().root);
                match review_base(&root)
                    .map(ReviewSource::Branch)
                    .ok_or_else(|| "No main or master branch to compare with.".to_owned())
                    .and_then(|s| review_source_texts(&root, &s))
                {
                    Ok((title, texts)) if !texts.is_empty() => open_review_texts(app, &root, &title, texts),
                    _ => plugins::with(|p| p.action("review_all")),
                }
            }
            "commit" => {
                let root = git_root(&state.borrow().root);
                match review_source_texts(&root, &ReviewSource::LastCommit) {
                    Ok((title, texts)) if !texts.is_empty() => open_review_texts(app, &root, &title, texts),
                    _ => plugins::with(|p| p.action("review_all")),
                }
            }
            _ => plugins::with(|p| p.action("review_all")),
        },
        // The toolbar's changes chip: the inspector's Changes.
        "chat-changes" => {
            app.set_vibe_inspector_shown(true);
            app.set_vibe_inspector_tab(0);
            plugins::with(|p| p.action("changes_refresh"));
            refresh_inspector(app);
        }
        "git-cancel" => plugins::with(|p| p.action("git_cancel")),
        "commit-generate" | "commit-do" | "commit-push" => {
            let root = app.get_vibe_commit_root().to_string();
            let message = app.get_vibe_commit_message().trim().to_owned();
            plugins::with(|p| {
                p.set_value("commit_root", serde_json::Value::String(root));
                if action != "commit-generate" {
                    p.set_value("commit_message", serde_json::Value::String(message));
                    p.action(if action == "commit-push" { "commit_push" } else { "commit_do" });
                } else {
                    p.action("commit_generate");
                }
            });
        }
        "phone" => app.invoke_phone_action("open".into()),
        "fold" | "unfold" | "fold-all" | "unfold-all" => {
            let mut s = state.borrow_mut();
            let e = s.editor_mut();
            let done = match action {
                "fold" => e.fold(),
                "unfold" => e.unfold(),
                "fold-all" => {
                    e.fold_all();
                    true
                }
                _ => {
                    e.unfold_all();
                    true
                }
            };
            if !done {
                s.status = if action == "fold" { "Nothing to fold here".into() } else { "Nothing folded here".into() };
            }
            refresh_editor(app, &s);
        }
        "jump-to-definition" => jump_to_definition(app, state),
        "debug-start" | "debug-run" => start_debugging_default(app, state, action == "debug-run"),
        "toggle-breakpoint" => {
            let line = state.borrow().editor().caret().0;
            toggle_breakpoint(app, state, line);
        }
        "open-launch-json" | "open-tasks-json" => open_debug_json(app, state, action == "open-launch-json"),
        _ if action.starts_with("git:") => git_command(app, state, &action["git:".len()..]),
        // Source Control's "⋯": the Git commands, in the palette.
        "git-more" => open_palette(app, state, ">git "),
        // Vibe's sidebar footer.
        "vibe-reveal" => reveal(&state.borrow().root),
        "vibe-new-branch" => {
            state.borrow_mut().prompt = Some(Prompt::Branch("HEAD".into()));
            app.set_git_prompt("New branch from the current one".into());
            app.set_git_prompt_text(SharedString::new());
            app.invoke_focus_git_prompt();
        }
        _ if action.starts_with("vibe-checkout:") => {
            let root = git_root(&state.borrow().root);
            let branch = &action["vibe-checkout:".len()..];
            let message = korupsi_git::Git::new(&root)
                .checkout(branch)
                .map_or_else(|e| format!("Git: {}", e.to_string().trim()), |()| format!("Switched to {branch}"));
            app.set_status(message.into());
            refresh_git(app, &root);
        }
        "markdown-preview" => run_action(app, state, A::ToggleMarkdownPreview),
        "markdown-split" => run_action(app, state, A::ToggleMarkdownSplit),
        "settings" => open_settings(app),
        "toggle-screen-share" => {
            let on = !plugin_view::SCREEN_SHARE.load(std::sync::atomic::Ordering::Relaxed);
            plugin_view::SCREEN_SHARE.store(on, std::sync::atomic::Ordering::Relaxed);
            app.set_screen_share(on);
            app.set_status(if on { "Screen Sharing Mode: keys, emails and your home folder are hidden in chats".into() } else { "Screen Sharing Mode is off".into() });
            refresh_plugin_panel(app);
        }
        "toggle-fps" => {
            let mut timer = perf_timer.borrow_mut();
            if timer.take().is_some() {
                app.set_perf_shown(false);
            } else {
                *timer = Some(perf::start_now(app));
            }
        }
        "go-back" | "go-forward" => {
            let mut s = state.borrow_mut();
            s.go(action == "go-back");
            if let Some(p) = s.editor().path.clone() {
                app.set_selected_path(p.to_string_lossy().as_ref().into());
            }
            refresh_editor(app, &s);
        }
        _ if action.starts_with("theme:") => {
            let index: usize = action["theme:".len()..].parse().unwrap_or(0);
            let id = THEMES.with(|t| t.borrow().get(index).map(|t| t.id.clone()));
            if let Some(id) = id {
                theme::save(&id);
                apply_theme(app, Some(&id));
                refresh_editor(app, &state.borrow());
            }
        }
        "minimize" => app.window().set_minimized(true),
        "zoom" => app.window().set_maximized(!app.window().is_maximized()),
        "fullscreen" => app.window().set_fullscreen(!app.window().is_fullscreen()),
        "help-docs" => open_url("https://github.com/reistudiodev/korupsi"),
        "about" => {
            let mut s = state.borrow_mut();
            status(&mut s, format!("Korupsi {} (Slint)", env!("CARGO_PKG_VERSION")));
        }
        _ => {}
    }
}

/// The Makelar Code plugin's name in its plugin.json (as the macOS app's
/// `VibeWorkspaceView.pluginName`).
const VIBE_PLUGIN: &str = "makelar-code";
/// The Korupsi Bot plugin's name in its plugin.json (as the macOS app's
/// `AgentWorkspaceView.pluginName`).
const AGENT_PLUGIN: &str = "korupsi-bot";

/// How a window works on its folder, matching the macOS app's `WorkspaceMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceMode {
    LockIn = 0,
    Vibe = 1,
    Agent = 2,
}

impl WorkspaceMode {
    fn from_int(v: i32) -> Self {
        match v {
            1 => Self::Vibe,
            2 => Self::Agent,
            _ => Self::LockIn,
        }
    }

    fn from_name(s: &str) -> Self {
        match s {
            "vibe" => Self::Vibe,
            "agent" => Self::Agent,
            _ => Self::LockIn,
        }
    }

    fn as_saved(self) -> &'static str {
        match self {
            Self::LockIn => "lockIn",
            Self::Vibe => "vibe",
            Self::Agent => "agent",
        }
    }

    fn as_settings(self) -> &'static str {
        match self {
            Self::LockIn => "lock-in",
            Self::Vibe => "vibe",
            Self::Agent => "agent",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::LockIn => "Lock In",
            Self::Vibe => "Vibe",
            Self::Agent => "Agent",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::LockIn => Self::Vibe,
            Self::Vibe => Self::Agent,
            Self::Agent => Self::LockIn,
        }
    }
}

fn current_mode(app: &AppWindow) -> WorkspaceMode {
    WorkspaceMode::from_int(app.get_workspace_mode())
}

/// Dedicated folder-free home directory for Korupsi Bot Agent mode so launching
/// Agent never requires picking a project folder and never pollutes Recent.
fn agent_home_dir() -> PathBuf {
    let base = recent::settings_dir().unwrap_or_else(|| {
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    });
    let dir = base.join("agent-home");
    let _ = std::fs::create_dir_all(&dir);
    korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap_or(dir)
}

/// The team map's columns: every department (the roster's order, then any
/// only a bot names), each with its bots, Chiefs first.
fn team_departments<B: Clone>(names: &[String], bots: &[B]) -> Vec<(String, Vec<B>)>
where
    B: TeamMember,
{
    let mut order: Vec<String> = Vec::new();
    for d in names.iter().map(String::as_str).chain(bots.iter().map(TeamMember::dept)) {
        let d = if d.trim().is_empty() { "General" } else { d };
        if !order.iter().any(|o| o.eq_ignore_ascii_case(d)) {
            order.push(d.to_owned());
        }
    }
    order
        .into_iter()
        .map(|d| {
            let mut members: Vec<B> = bots.iter().filter(|b| {
                let bd = if b.dept().trim().is_empty() { "General" } else { b.dept() };
                bd.eq_ignore_ascii_case(&d)
            }).cloned().collect();
            members.sort_by_key(|b| !b.is_chief());
            (d, members)
        })
        .collect()
}

trait TeamMember {
    fn dept(&self) -> &str;
    fn is_chief(&self) -> bool;
}

impl TeamMember for AgentBot {
    fn dept(&self) -> &str {
        self.department.as_str()
    }
    fn is_chief(&self) -> bool {
        self.role == "cos"
    }
}

/// Agent mode's own shortcuts (palette::AGENT_SHORTCUTS): new bot or
/// thread, the previous or next bot or thread, the roster's Nth bot, in the
/// order the roster shows them (Chiefs first, then the rest).
fn agent_nav(app: &AppWindow, state: &Rc<RefCell<State>>, what: &str) {
    use palette::Action as A;
    if app.get_welcome() || current_mode(app) != WorkspaceMode::Agent {
        launch_agent_workspace(app, state);
    }
    let bots: Vec<String> = app
        .get_agent_chiefs()
        .iter()
        .chain(app.get_agent_bots().iter())
        .filter(|b| !b.header && !b.id.is_empty())
        .map(|b| b.id.to_string())
        .collect();
    let active = app.get_agent_active().id.to_string();
    let current = bots.iter().position(|b| *b == active);
    let plugin_action = match what {
        "agent-new-bot" => Some("open_new_bot".to_owned()),
        "agent-new-thread" => (!active.is_empty()).then(|| format!("new_thread:{active}")),
        "agent-prev-bot" | "agent-next-bot" => {
            let delta = if what == "agent-next-bot" { 1 } else { -1 };
            palette::step(bots.len(), current, delta).map(|i| format!("open_bot:{}", bots[i]))
        }
        "agent-prev-thread" | "agent-next-thread" => {
            let threads: Vec<(String, bool)> = app.get_agent_threads().iter().map(|t| (t.id.to_string(), t.open)).collect();
            let open = threads.iter().position(|t| t.1);
            let delta = if what == "agent-next-thread" { 1 } else { -1 };
            palette::step(threads.len(), open, delta).filter(|i| Some(*i) != open).map(|i| format!("open_thread:{active}:{}", threads[i].0))
        }
        n => n.strip_prefix("agent-bot-").and_then(|d| d.parse::<usize>().ok()).and_then(|i| bots.get(i.wrapping_sub(1))).map(|id| format!("open_bot:{id}")),
    };
    match plugin_action {
        Some(a) => run_action(app, state, A::Agent(a)),
        None => app.set_status("Nothing to go to in the roster".into()),
    }
}

/// Opens a `korupsi://korupsi-bot/<bot>[/<thread>]` link (chat_links.rs) in
/// the window showing Korupsi Bot, else one still on its welcome page, else a
/// new window; it comes to the front. Only shows the chat: Korupsi Bot says
/// so in the chat when the bot or thread is gone.
fn open_chat_link(url: String) {
    if let Some(link) = chat_links::makelar(&url) {
        return open_makelar_link(link);
    }
    // A page a terminal command opened: the front window's
    // browser preview.
    if let Some(page) = chat_links::browse_url(&url) {
        if !show_in_preview(page) {
            open_url(page);
        }
        return;
    }
    // A page another app opened, Korupsi being the default browser:
    // a dev server's in the preview, others go on.
    if url.starts_with("http://") || url.starts_with("https://") {
        return default_browser::route(&url, show_in_preview);
    }
    let Some(rest) = chat_links::korupsi_bot_rest(&url) else {
        eprintln!("chat link: nothing opens {url}");
        return;
    };
    let home = agent_home_dir();
    let windows: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, app)| (*id, app.clone_strong())).collect());
    let agent = windows.iter().find(|(id, app)| {
        let _w = window::enter(*id);
        !app.get_welcome() && current_mode(app) == WorkspaceMode::Agent && WORKSPACE.with(|r| r.borrow().as_deref() == Some(home.as_path()))
    });
    let id = match agent.or_else(|| windows.iter().find(|(_, app)| app.get_welcome())) {
        Some((id, _)) => *id,
        None => {
            if open_window(None, None).is_err() {
                return;
            }
            let Some(id) = open_windows().last().copied() else { return };
            id
        }
    };
    let _w = window::enter(id);
    LINK_OPENER.with(|o| {
        if let Some(open) = o.borrow().as_ref() {
            open(rest);
        }
    });
}

/// Opens a `korupsi://makelar/…` link (chat_links.rs) in the
/// window on its folder, else (no folder) one in Vibe, else one on the
/// welcome page, else a new window; it comes to the front in Vibe.
fn open_makelar_link(link: chat_links::MakelarLink) {
    use chat_links::MakelarLink as L;
    let folder = match &link {
        L::New { folder, .. } | L::Session { folder, .. } => folder.clone(),
        L::Project(f) => Some(f.clone()),
    };
    let folder = folder.filter(|f| f.is_dir()).map(|f| korupsi_plugin_sdk::dirs::canonicalize(&f).unwrap_or(f));
    let windows: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, app)| (*id, app.clone_strong())).collect());
    // If a popped-out window already owns this exact session, bring it to front.
    if let L::Session { id: ref target_sid, .. } = link {
        if let Some((_, existing)) = windows.iter().find(|(wid, app)| {
            let _w = window::enter(*wid);
            app.get_vibe_popped_out() && POPPED_OUT_SESSION.with(|p| p.borrow().as_deref() == Some(target_sid.as_str()))
        }) {
            bring_to_front(existing);
            return;
        }
    }
    let open_on = |id: u32, app: &AppWindow| {
        let _w = window::enter(id);
        !app.get_welcome() && !app.get_vibe_popped_out() && WORKSPACE.with(|r| r.borrow().clone()) == folder
    };
    let in_vibe = |id: u32, app: &AppWindow| {
        let _w = window::enter(id);
        !app.get_welcome() && !app.get_vibe_popped_out() && current_mode(app) == WorkspaceMode::Vibe
    };
    let pick = match folder {
        Some(_) => windows.iter().find(|(id, app)| open_on(*id, app)),
        None => windows
            .iter()
            .find(|(id, app)| in_vibe(*id, app))
            .or_else(|| windows.iter().find(|(_, app)| !app.get_welcome() && !app.get_vibe_popped_out())),
    }
    .or_else(|| windows.iter().find(|(_, app)| app.get_welcome()));
    let id = match pick {
        Some((id, _)) => *id,
        None => {
            if open_window(folder.clone(), None).is_err() {
                return;
            }
            let Some(id) = open_windows().last().copied() else { return };
            id
        }
    };
    let _w = window::enter(id);
    MAKELAR_OPENER.with(|o| {
        if let Some(open) = o.borrow().as_ref() {
            open(link, folder);
        }
    });
}

/// Pops a single conversation out into its own dedicated Vibe window,
/// with its own files, diff, and terminal. If a
/// popped-out window already exists for `session_id`, brings it to front.
fn pop_out_chat(session_id: String, folder: PathBuf) {
    let folder = if folder.is_dir() {
        korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder)
    } else {
        folder
    };
    let windows: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, app)| (*id, app.clone_strong())).collect());
    if let Some((_, existing)) = windows.iter().find(|(wid, app)| {
        let _w = window::enter(*wid);
        app.get_vibe_popped_out()
            && POPPED_OUT_SESSION.with(|p| p.borrow().as_deref() == Some(session_id.as_str()))
            && WORKSPACE.with(|r| r.borrow().as_deref() == Some(folder.as_path()))
    }) {
        bring_to_front(existing);
        return;
    }
    NEXT_WINDOW_MODE.with(|m| m.set(Some(WorkspaceMode::Vibe)));
    NEXT_POPOUT.with(|p| *p.borrow_mut() = Some(session_id));
    let _ = open_window(Some(folder), None);
}

/// Split View: the chat in a window of its own
/// on the right half of this window's screen, this window on the left
/// half. Each has its own composer and scroll; Dock to Main Window (⌃⌘W)
/// ends it.
fn split_view_chat(app: &AppWindow, session_id: String, folder: PathBuf) {
    use slint::winit_030::winit::dpi::{PhysicalPosition, PhysicalSize};
    use slint::winit_030::WinitWindowAccessor;
    let screen = app.window().with_winit_window(|w| w.current_monitor().map(|m| (m.position(), m.size()))).flatten();
    let Some((at, size)) = screen else { return pop_out_chat(session_id, folder) };
    let half = PhysicalSize::new(size.width / 2, size.height);
    let place = move |a: &AppWindow, x: i32| {
        a.window().with_winit_window(|w| {
            w.set_maximized(false);
            w.set_outer_position(PhysicalPosition::new(x, at.y));
            let _ = w.request_inner_size(half);
        });
    };
    place(app, at.x);
    let before: Vec<u32> = WINDOWS.with(|w| w.borrow().iter().map(|(id, _)| *id).collect());
    pop_out_chat(session_id, folder);
    // The new window (or the chat's pop-out already open) goes right once shown.
    slint::Timer::single_shot(Duration::from_millis(250), move || {
        let popped: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, a)| (*id, a.clone_strong())).collect());
        let target = popped.iter().find(|(id, _)| !before.contains(id)).or_else(|| popped.iter().find(|(id, a)| {
            let _w = window::enter(*id);
            a.get_vibe_popped_out()
        }));
        if let Some((id, a)) = target {
            let _w = window::enter(*id);
            place(a, at.x + half.width as i32);
        }
    });
}

/// `page` in the browser preview of the first window past its welcome
/// page, which comes to the front; false when there's none.
fn show_in_preview(page: &str) -> bool {
    let windows: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, app)| (*id, app.clone_strong())).collect());
    let Some((id, app)) = windows.iter().find(|(id, a)| {
        let _w = window::enter(*id);
        !a.get_welcome()
    }) else {
        return false;
    };
    let _w = window::enter(*id);
    browser_preview::open(app, Some(page));
    bring_to_front(app);
    true
}

/// Docks a popped-out thread window back into an existing main window on the
/// same folder (closing this pop-out window), or turns this window back into
/// a full Vibe window with its sidebar if no other main window is open.
fn dock_popout_to_main(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let this_id = window::current();
    let folder = WORKSPACE.with(|w| w.borrow().clone()).unwrap_or_else(|| state.borrow().root.clone());
    let session_id = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions")?["current"].as_str().map(str::to_owned)))
        .filter(|s| !s.is_empty())
        .or_else(|| POPPED_OUT_SESSION.with(|p| p.borrow().clone()));
    let windows: Vec<(u32, AppWindow)> = WINDOWS.with(|w| w.borrow().iter().map(|(id, a)| (*id, a.clone_strong())).collect());
    let target = windows
        .iter()
        .find(|(wid, a)| {
            if *wid == this_id {
                return false;
            }
            let _w = window::enter(*wid);
            !a.get_welcome() && !a.get_vibe_popped_out() && WORKSPACE.with(|r| r.borrow().as_deref() == Some(folder.as_path()))
        })
        .or_else(|| {
            windows.iter().find(|(wid, a)| {
                if *wid == this_id {
                    return false;
                }
                let _w = window::enter(*wid);
                !a.get_welcome() && !a.get_vibe_popped_out() && current_mode(a) == WorkspaceMode::Vibe
            })
        })
        .map(|(wid, _)| *wid);
    match target {
        Some(main_id) => {
            if let Some(sid) = session_id {
                let _w = window::enter(main_id);
                MAKELAR_OPENER.with(|o| {
                    if let Some(open) = o.borrow().as_ref() {
                        open(chat_links::MakelarLink::Session { id: sid, folder: Some(folder.clone()) }, Some(folder.clone()));
                    }
                });
            } else if let Some((_, main_app)) = windows.iter().find(|(wid, _)| *wid == main_id) {
                bring_to_front(main_app);
            }
            close_window(this_id);
        }
        None => {
            POPPED_OUT_SESSION.with(|p| *p.borrow_mut() = None);
            app.set_vibe_popped_out(false);
            app.set_vibe_list_shown(true);
        }
    }
}

/// Does what a Makelar link asks once Makelar Code has drawn its panel
/// (it starts with the window or the mode): opens the conversation, or
/// starts one with the link's prompt in the composer. Never sends it.
fn apply_makelar_link(app: &AppWindow, link: chat_links::MakelarLink) {
    use chat_links::MakelarLink as L;
    if matches!(link, L::Project(_)) {
        return;
    }
    let weak = app.as_weak();
    // Phase 1 once the panel is there: the plugin's actions; phase 2 after
    // it answered them (its new conversation clears the field): the prompt.
    let phase = Rc::new(Cell::new(0u8));
    let generation = Rc::new(Cell::new(0u64));
    let tries = Rc::new(Cell::new(0u32));
    // The try phase 1 ran at.
    let asked_at = Rc::new(Cell::new(0u32));
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), in_window!(move || {
        let _keep = &keep;
        tries.set(tries.get() + 1);
        let Some(app) = weak.upgrade() else { return keep.stop() };
        // Twenty seconds for the plugin to start (it may ask for access).
        if tries.get() > 130 {
            app.set_status("Makelar Code didn't open in time for the link".into());
            return keep.stop();
        }
        let ready = plugins::try_with(|p| p.panel.as_ref().is_some_and(|x| x.root.is_some() && !x.asking)).unwrap_or(false);
        if !ready {
            return;
        }
        match (&link, phase.get()) {
            (L::Session { id, .. }, _) => {
                plugins::with(|p| p.action(&format!("open_session:{id}")));
                refresh_plugin_panel(&app);
                keep.stop();
            }
            (L::New { engine, model, .. }, 0) => {
                generation.set(plugins::with(|p| {
                    p.action("new");
                    if let Some(engine) = engine {
                        p.action(&format!("engine:{engine}"));
                    }
                    if let Some(model) = model {
                        p.action(&format!("model:{model}"));
                    }
                    p.generation
                }));
                asked_at.set(tries.get());
                phase.set(1);
            }
            (L::New { prompt, stripped, pr, .. }, _) => {
                // What it's about first: `#42` or the PR's URL.
                let prompt = match pr {
                    Some(pr) if pr.chars().all(|c| c.is_ascii_digit()) => format!("About pull request #{pr} (`gh pr view {pr}`):\n\n{prompt}"),
                    Some(pr) => format!("About pull request {pr}:\n\n{prompt}"),
                    None => prompt.clone(),
                };
                let answered = plugins::with(|p| p.generation) > generation.get();
                // Answered, or a second gone by without a new screen.
                if !answered && tries.get() < asked_at.get() + 7 {
                    return;
                }
                let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
                let id = if id.is_empty() { "input".to_owned() } else { id };
                plugins::with(|p| p.set_value(&id, serde_json::Value::String(prompt.clone())));
                refresh_plugin_panel(&app);
                let note = if *stripped { "Prompt from a link (hidden characters removed): read it, then send" } else { "Prompt from a link: read it, then send" };
                if !prompt.is_empty() {
                    app.set_status(note.into());
                }
                keep.stop();
            }
            (L::Project(_), _) => keep.stop(),
        }
    }));
}

/// Launches the 3-pane Agent workspace directly without requiring
/// the user to choose a project folder first.
fn launch_agent_workspace(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let home = agent_home_dir();
    if let Some(other) = window_on(&home, WorkspaceMode::Agent) {
        app.set_status("Korupsi Bot Agent workspace is already open in another window".into());
        bring_to_front(&other);
        return;
    }
    HAS_PROJECT_FOLDER.with(|h| h.set(false));
    WORKSPACE.with(|w| *w.borrow_mut() = Some(home.clone()));
    state.borrow_mut().root = home;
    app.set_folder_name(SharedString::new());
    app.set_folder_path(SharedString::new());
    app.set_welcome(false);
    set_mode(app, state, WorkspaceMode::Agent);
}

/// Lock In (the editor), Vibe (Makelar Code chat), or Agent (Korupsi Bot),
/// as the macOS app's `WorkspaceMode`; remembered for the next start.
fn set_mode(app: &AppWindow, state: &Rc<RefCell<State>>, mode: WorkspaceMode) {
    app.set_workspace_mode(mode as i32);
    // Both Vibe and Agent draw their own native 3-pane host chrome.
    plugins::with(|p| p.set_host_chrome(mode != WorkspaceMode::LockIn));
    if let Some(dir) = recent::settings_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("mode.json"), serde_json::json!({ "mode": mode.as_saved() }).to_string());
    }
    // On the welcome page it's only the choice; the workspace starts on launch or folder pick.
    if app.get_welcome() {
        return;
    }
    // Leaving a folder-free Agent workspace into Lock In or Vibe: open the active
    // bot's attached folder if present, else return cleanly to Welcome to choose a repo.
    if mode != WorkspaceMode::Agent && !HAS_PROJECT_FOLDER.with(|h| h.get()) && !workspace_fs::is_active() {
        let bot_cwd = app.get_agent_active().cwd.to_string();
        if !bot_cwd.is_empty() {
            let path = PathBuf::from(&bot_cwd);
            if path.is_dir() {
                switch_folder(app, state, path);
                return;
            }
        }
        WORKSPACE.with(|w| *w.borrow_mut() = None);
        app.set_welcome(true);
        return;
    }
    refresh_plugin_panel(app);
    match mode {
        WorkspaceMode::Vibe => {
            refresh_branches(app, &state.borrow().root);
            if plugins::panel_plugins().iter().any(|p| p.name == VIBE_PLUGIN) {
                app.set_vibe_missing(SharedString::new());
                // The right-hand panel isn't drawn in Vibe; the chat is.
                let was_shown = app.get_plugin_shown();
                open_plugin(app, state, VIBE_PLUGIN);
                app.set_plugin_shown(was_shown);
            } else {
                app.set_vibe_missing("Vibe needs the Makelar Code plugin. Install it from the Plugins view (makelar-code), then switch again.".into());
            }
        }
        WorkspaceMode::Agent => {
            if plugins::panel_plugins().iter().any(|p| p.name == AGENT_PLUGIN) {
                app.set_agent_missing(SharedString::new());
                let (name, initials) = agent_user();
                app.set_agent_user_name(name.into());
                app.set_agent_user_initials(initials.into());
                // The right-hand panel isn't drawn in Agent; Korupsi Bot fills the 3-pane workspace.
                let was_shown = app.get_plugin_shown();
                open_plugin(app, state, AGENT_PLUGIN);
                app.set_plugin_shown(was_shown);
            } else {
                app.set_agent_missing("Agent mode runs on the Korupsi Bot plugin (korupsi-bot). Install it from the Plugins view, then switch again.".into());
            }
        }
        WorkspaceMode::LockIn => {
            app.invoke_focus_editor();
        }
    }
}

fn saved_mode() -> WorkspaceMode {
    recent::settings_dir()
        .and_then(|d| std::fs::read_to_string(d.join("mode.json")).ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["mode"].as_str().map(WorkspaceMode::from_name))
        .unwrap_or(WorkspaceMode::LockIn)
}

/// Applies Korupsi Bot's `_bot_host` snapshot into the native Slint 3-pane Agent
/// workspace (Left Bot Roster, Top Bar, and Right Bot Inspector).
fn apply_agent_host_snapshot(app: &AppWindow, v: &serde_json::Value) {
    let screen = v["screen"].as_str().unwrap_or("chat");
    app.set_agent_screen(screen.into());
    app.set_agent_skill_drafts(v["skillDrafts"].as_i64().unwrap_or(0) as i32);
    app.set_agent_automation_problems(v["automationProblems"].as_i64().unwrap_or(0) as i32);
    app.set_agent_skills_count(v["skillsCount"].as_i64().unwrap_or(0) as i32);
    app.set_agent_active_count(v["activeCount"].as_i64().unwrap_or(0) as i32);
    app.set_agent_max_concurrent(v["maxConcurrent"].as_i64().unwrap_or(4).max(1) as i32);
    let bp = &v["browserPreview"];
    let bp_open = bp["open"].as_bool().unwrap_or_else(|| v["browserPreviewOpen"].as_bool().unwrap_or(false));
    app.set_agent_browser_shown(bp_open);
    app.set_agent_browser_fullscreen(bp["fullscreen"].as_bool().unwrap_or(false));
    app.set_agent_browser_held(bp["held"].as_bool().unwrap_or(false));
    app.set_agent_browser_bot_id(bp["botId"].as_str().unwrap_or_default().into());
    app.set_agent_browser_title(bp["title"].as_str().unwrap_or_default().into());
    let bp_url = bp["url"].as_str().unwrap_or_default();
    if !bp_url.is_empty() && app.get_agent_browser_url().as_str() != bp_url {
        app.set_agent_browser_url(bp_url.into());
    }
    let bp_tabs: Vec<AgentBrowserTab> = bp["tabs"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|t| AgentBrowserTab {
                    id: t["id"].as_str().unwrap_or_default().into(),
                    title: t["title"].as_str().unwrap_or("New Tab").into(),
                    url: t["url"].as_str().unwrap_or_default().into(),
                    active: t["active"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default();
    app.set_agent_browser_tabs(ModelRc::new(VecModel::from(bp_tabs)));
    let frame_path = bp["framePath"].as_str().unwrap_or_default();
    if !frame_path.is_empty() {
        if let Ok(img) = slint::Image::load_from_path(std::path::Path::new(frame_path)) {
            app.set_agent_browser_image(img);
            app.set_agent_browser_has_image(true);
        }
    } else {
        app.set_agent_browser_has_image(false);
    }

    let query = app.get_agent_search().trim().to_lowercase();
    let all_bots = v["bots"].as_array().cloned().unwrap_or_default();
    app.set_agent_bot_count(all_bots.iter().filter(|b| b["archived"] != true).count() as i32);

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let to_bot = |b: &serde_json::Value| -> AgentBot {
        let cwd = b["cwd"].as_str().unwrap_or_default();
        let cwd_name = if cwd.is_empty() {
            String::new()
        } else {
            std::path::Path::new(cwd)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.to_owned())
        };
        AgentBot {
            header: false,
            id: b["id"].as_str().unwrap_or_default().into(),
            name: b["name"].as_str().unwrap_or_default().into(),
            title: b["title"].as_str().unwrap_or_default().into(),
            department: b["department"].as_str().unwrap_or_default().into(),
            role: b["role"].as_str().unwrap_or("member").into(),
            engine: b["engine"].as_str().unwrap_or_default().into(),
            engine_label: b["engineLabel"].as_str().unwrap_or_default().into(),
            pinned: b["pinned"].as_bool().unwrap_or(false),
            paused: b["paused"].as_bool().unwrap_or(false),
            archived: b["archived"].as_bool().unwrap_or(false),
            has_session: b["hasSession"].as_bool().unwrap_or(false),
            thread_count: b["threadCount"].as_i64().unwrap_or(1) as i32,
            busy: b["busy"].as_bool().unwrap_or(false),
            activity: b["activity"].as_str().unwrap_or_default().into(),
            pending_approvals: b["pendingApprovals"].as_i64().unwrap_or(0) as i32,
            unread: b["unread"].as_i64().unwrap_or(0) as i32,
            preview: b["preview"].as_str().unwrap_or_default().into(),
            cwd: cwd.into(),
            cwd_name: cwd_name.into(),
            has_own_cwd: b["hasOwnCwd"].as_bool().unwrap_or(false),
            trust: b["trust"].as_str().unwrap_or("ask").into(),
            trust_label: b["trustLabel"].as_str().unwrap_or("Ask").into(),
            skills_count: b["skillsCount"].as_i64().unwrap_or(0) as i32,
            messages_count: b["messagesCount"].as_i64().unwrap_or(0) as i32,
            active: b["active"].as_bool().unwrap_or(false),
            tint: b["color"].as_str().and_then(hex_color).unwrap_or_else(|| agent_bot_tint(b["id"].as_str().unwrap_or_default())),
            own_tint: b["color"].as_str().and_then(hex_color).is_some(),
            initial: b["name"].as_str().and_then(|n| n.trim().chars().next()).map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
            last_time: agent_time_ago(b["lastActivity"].as_u64().unwrap_or(0), now).into(),
            model: b["model"].as_str().unwrap_or_default().into(),
        }
    };

    let mut active_bot = AgentBot::default();
    // The Chief of Staff sits above the "Bots" list.
    let mut chiefs: Vec<AgentBot> = Vec::new();
    let mut rows: Vec<AgentBot> = Vec::new();
    let mut archived: Vec<AgentBot> = Vec::new();

    for raw in &all_bots {
        let bot = to_bot(raw);
        if bot.active {
            active_bot = bot.clone();
        }
        let matches = query.is_empty()
            || bot.name.to_lowercase().contains(&query)
            || bot.title.to_lowercase().contains(&query)
            || bot.department.to_lowercase().contains(&query)
            || bot.engine_label.to_lowercase().contains(&query);
        if !matches {
            continue;
        }
        if bot.archived {
            archived.push(bot);
        } else if bot.role == "cos" {
            chiefs.push(bot);
        } else {
            rows.push(bot);
        }
    }

    if active_bot.id.is_empty() {
        if let Some(first) = all_bots.first() {
            active_bot = to_bot(first);
        }
    }

    app.set_agent_active(active_bot);
    app.set_agent_chiefs(ModelRc::new(VecModel::from(chiefs)));
    app.set_agent_bots(ModelRc::new(VecModel::from(rows)));
    app.set_agent_archived(ModelRc::new(VecModel::from(archived)));
    // The team map: only while it shows (its edges come only then).
    if screen == "team_map" {
        let live: Vec<AgentBot> = all_bots.iter().map(to_bot).filter(|b| !b.archived).collect();
        let names: Vec<String> = v["departments"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(str::to_owned).collect();
        let depts: Vec<TeamDept> = team_departments(&names, &live)
            .into_iter()
            .map(|(name, bots)| TeamDept { name: name.into(), bots: ModelRc::new(VecModel::from(bots)) })
            .collect();
        app.set_agent_team_depts(ModelRc::new(VecModel::from(depts)));
        let name_of = |id: &str| live.iter().find(|b| b.id == id).map_or_else(|| id.to_owned(), |b| b.name.to_string());
        let edges: Vec<TeamEdge> = v["teamEdges"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| {
                let (from, to) = (e["from"].as_str().unwrap_or_default(), e["to"].as_str().unwrap_or_default());
                TeamEdge {
                    from_id: from.into(),
                    from_name: name_of(from).into(),
                    to_id: to.into(),
                    to_name: name_of(to).into(),
                    state: e["state"].as_str().unwrap_or("connected").into(),
                    reason: e["reason"].as_str().unwrap_or_default().into(),
                    time: agent_time_ago(e["at"].as_u64().unwrap_or(0), now).into(),
                }
            })
            .collect();
        app.set_agent_team_edges(ModelRc::new(VecModel::from(edges)));
    }
    let threads: Vec<AgentThread> = v["activeThreads"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| AgentThread {
            id: t["id"].as_str().unwrap_or_default().into(),
            title: t["title"].as_str().unwrap_or_default().into(),
            pinned: t["pinned"].as_bool().unwrap_or(false),
            open: t["open"].as_bool().unwrap_or(false),
            time: agent_time_ago(t["updated"].as_u64().unwrap_or(0), now).into(),
        })
        .collect();
    app.set_agent_threads(ModelRc::new(VecModel::from(threads)));
    let departments: Vec<slint::SharedString> =
        v["departments"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(Into::into).collect();
    app.set_agent_departments(ModelRc::new(VecModel::from(departments)));
    app.set_agent_all_paused(v["allPaused"].as_bool().unwrap_or(false));
    app.set_agent_any_unread(v["anyUnread"].as_bool().unwrap_or(false));

    let approvals: Vec<AgentApproval> = v["approvals"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| AgentApproval {
            id: a["id"].as_str().unwrap_or_default().into(),
            bot_id: a["botId"].as_str().unwrap_or_default().into(),
            bot_name: a["botName"].as_str().unwrap_or_default().into(),
            summary: a["summary"].as_str().unwrap_or_default().into(),
        })
        .collect();
    app.set_agent_approvals(ModelRc::new(VecModel::from(approvals)));

    let engines: Vec<AgentEngine> = v["engines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| AgentEngine {
            id: e["id"].as_str().unwrap_or_default().into(),
            label: e["label"].as_str().unwrap_or_default().into(),
            ready: e["ready"].as_bool().unwrap_or(false),
            detail: e["detail"].as_str().unwrap_or_default().into(),
        })
        .collect();
    app.set_agent_engines(ModelRc::new(VecModel::from(engines)));
}

/// A bot's avatar color, steady per bot id: hues dark enough for a white
/// initial (3:1 or better) on both light and dark themes.
fn agent_bot_tint(id: &str) -> slint::Color {
    const TINTS: [u32; 8] = [0xD9534F, 0xC27C0E, 0x2E9E6A, 0x1F8A8A, 0x2F7FD0, 0x5B5FD6, 0x9254C8, 0xC94F8C];
    let hash = id.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    slint::Color::from_argb_encoded(0xFF00_0000 | TINTS[hash as usize % TINTS.len()])
}

/// The person at the keyboard for the roster's footer: git's `user.name`,
/// else the login name; and their initials ("Reizha Fajrian" → "RF").
fn agent_user() -> (String, String) {
    static USER: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    USER.get_or_init(|| {
        let git = std::process::Command::new("git")
            .args(["config", "--global", "user.name"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let name = git
            .filter(|n| !n.is_empty())
            .or_else(|| std::env::var("USER").ok())
            .or_else(|| std::env::var("USERNAME").ok())
            .unwrap_or_else(|| "You".into());
        let initials: String = name.split_whitespace().filter_map(|w| w.chars().next()).take(2).flat_map(char::to_uppercase).collect();
        (name, initials)
    })
    .clone()
}

/// "now", "5m ago", "4h ago", "6d ago", "3w ago"; empty when never active.
fn agent_time_ago(at: u64, now: u64) -> String {
    if at == 0 {
        return String::new();
    }
    match now.saturating_sub(at) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3600),
        s if s < 14 * 86_400 => format!("{}d ago", s / 86_400),
        s => format!("{}w ago", s / (7 * 86_400)),
    }
}

/// Shows plugin `name`'s panel for the open folder.
fn open_plugin(app: &AppWindow, state: &Rc<RefCell<State>>, name: &str) {
    let Some(plugin) = plugins::panel_plugins().into_iter().find(|p| p.name == name) else { return };
    let root = state.borrow().root.clone();
    plugins::with(|p| p.open(plugin, &root));
    app.set_plugin_shown(true);
    refresh_plugin_panel(app);
}

/// A pick from a plugin's menu in the Plugins sidebar, or its + (install).
fn plugin_menu_act(app: &AppWindow, state: &Rc<RefCell<State>>, act: &str, name: &str) {
    let root = state.borrow().root.clone();
    let (list, dir) = sidebar::plugins();
    let found = list.into_iter().find(|p| p.info.name == name);
    // The open panel changed: its tab, its dot in the list.
    let refresh = |app: &AppWindow| {
        app.set_plugin_shown(plugins::with(|p| p.panel.is_some()));
        refresh_plugin_panel(app);
        refresh_plugins(app, &mut state.borrow_mut());
    };
    match act {
        "install" => install_plugin(app, state, dir),
        "open" => {
            open_plugin(app, state, name);
            refresh(app);
        }
        "stop" => {
            plugins::with(|p| if p.is_open(name) { p.close() });
            refresh(app);
        }
        "restart" => {
            plugins::with(|p| if p.is_open(name) { p.restart(&root) });
            refresh(app);
        }
        "permissions" => {
            plugins::with(|p| if p.is_open(name) { p.review_permissions(&root) });
            refresh(app);
        }
        // As the plugins' own: .korupsi/settings.json (or .vscode's) in
        // the folder, made when there's none; the user's in the app's.
        "settings" | "settings-user" => {
            let path = if act == "settings" {
                let own = root.join(".korupsi").join("settings.json");
                let vscode = root.join(".vscode").join("settings.json");
                if !own.exists() && vscode.exists() { vscode } else { own }
            } else {
                match user_settings_json() {
                    Some(p) => p,
                    None => return,
                }
            };
            if !path.exists() {
                if let Err(e) = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, "{\n}\n")) {
                    app.set_status(format!("Can't make {}: {e}", path.display()).into());
                    return;
                }
            }
            open_location(app, state, &path, 0, 0, 0);
        }
        "reveal" => {
            if let Some(p) = found {
                reveal(&p.info.folder);
            }
        }
        "uninstall" => {
            let Some(p) = found.filter(|p| !p.bundled) else { return };
            let text = format!("“{}” is moved to the Trash, and what it was allowed in each folder is forgotten.", p.title);
            let title = format!("Uninstall “{}”?", p.title);
            confirm_then(app, state, (&title, &text, "Uninstall"), move |app, state| {
                plugins::with(|x| {
                    if x.is_open(&p.info.name) {
                        x.close();
                    }
                    x.forget_everywhere(&p.info.name);
                });
                let host = korupsi_plugin_client::locate_host();
                if let Err(e) = korupsi_plugin_client::installer::uninstall(&p.info, host.as_deref()) {
                    show_error("Couldn't uninstall the plugin", &e.to_string());
                }
                app.set_plugin_shown(plugins::with(|x| x.panel.is_some()));
                refresh_plugin_panel(app);
                refresh_plugins(app, &mut state.borrow_mut());
            });
        }
        _ => {}
    }
}

/// `~/Library/Application Support/Korupsi/settings.json` (the plugins'
/// user settings; `%APPDATA%\Korupsi` or `~/.config/korupsi` elsewhere):
/// the file the plugins read, from the SDK they share.
fn user_settings_json() -> Option<PathBuf> {
    korupsi_plugin_sdk::dirs::user_settings_file()
}

/// The + in the Plugins sidebar: picks a `.korupsiplugin` package, checks
/// it and installs it, replacing (after asking) one of the same name.
fn install_plugin(app: &AppWindow, state: &Rc<RefCell<State>>, dir: Option<PathBuf>) {
    use korupsi_plugin_client::installer;
    let Some(dir) = dir else {
        show_error("Couldn't install the plugin", "There's no plugins folder on this system.");
        return;
    };
    let (weak, state) = (app.as_weak(), state.clone());
    // The dialogs run nested loops: not inside the click's callback.
    slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
        let Some(source) = rfd::FileDialog::new()
            .set_title("Install Plugin")
            .add_filter("Korupsi plugin", &[installer::FILE_EXTENSION])
            .pick_file()
        else {
            return;
        };
        let package = match installer::prepare(&source) {
            Ok(p) => p,
            Err(e) => return show_error("Couldn't install the plugin", &e.to_string()),
        };
        let existing = korupsi_plugin_client::discover(&dir).into_iter().find(|p| p.name == package.plugin.name);
        let Some(app) = weak.upgrade() else { return };
        let question = existing.as_ref().map(|old| {
            (format!("Replace “{}”?", package.plugin.name), format!("Version {} is installed. It's moved to the Trash and version {} takes its place.", old.version, package.plugin.version))
        });
        let (weak, state) = (weak.clone(), state.clone());
        let install = move || {
            let name = package.plugin.name.clone();
            let Some(app) = weak.upgrade() else { return };
            // A running copy stops before its folder is replaced.
            plugins::with(|x| if x.is_open(&name) { x.close() });
            app.set_plugin_shown(plugins::with(|x| x.panel.is_some()));
            refresh_plugin_panel(&app);
            if let Err(e) = installer::install(package, &dir, existing.as_ref()) {
                show_error("Couldn't install the plugin", &e.to_string());
            }
            app.set_plugin_filter(SharedString::new());
            refresh_plugins(&app, &mut state.borrow_mut());
        };
        match question {
            Some((title, text)) => dialog::ask(&app, dialog::Level::Warning, &title, &text, &["Replace", "Cancel"], move |choice| {
                if choice == Some(0) {
                    install();
                }
            }),
            None => install(),
        }
    }));
}

fn show_error(title: &str, text: &str) {
    dialog::tell_current(dialog::Level::Error, title, text);
}

/// The window being worked in (window.rs), for what has none at hand.
fn current_app() -> Option<AppWindow> {
    let here = window::current();
    WINDOWS.with(|w| w.borrow().iter().find(|(id, _)| *id == here).map(|(_, app)| app.clone_strong()))
}

mod plugin_icons {
    include!(concat!(env!("OUT_DIR"), "/plugin_icons.rs"));
}

/// The Lucide icon for an SF Symbol a plugin names (none = empty).
fn plugin_icon(symbol: &str) -> (Icon, bool) {
    let paths = icon_map::SF_TO_LUCIDE.iter().find(|(sf, _)| *sf == symbol).and_then(|(_, name)| plugin_icons::lucide_paths(name));
    match paths {
        Some(paths) => {
            // A toggle's "on" symbol (a bookmarked reply, a rating) is the
            // outline icon filled in; Lucide has no solid variants.
            let solid = icon_map::SOLID_WHEN_ON.contains(&symbol);
            let elems: Vec<PathElem> = paths.iter().map(|(command, fill)| PathElem { command: (*command).into(), has_fill: *fill || solid }).collect();
            (Icon { paths: ModelRc::new(VecModel::from(elems)) }, true)
        }
        None => (Icon::default(), false),
    }
}

window_local! {
    /// The rows last handed to each part of the panel: unchanged rows are
    /// left alone, so the composer keeps its focus and text while the
    /// plugin streams.
    static PANEL_ROWS: RefCell<[Vec<plugin_view::Row>; 5]> = RefCell::new(Default::default());
    static PANEL_MODELS: [Rc<VecModel<PRow>>; 5] = std::array::from_fn(|_| Rc::new(VecModel::default()));
}

fn prow(r: &plugin_view::Row) -> PRow {
    use plugin_view::{ItemKind as I, RowKind as K};
    let kind = match r.kind {
        K::Text => 0,
        K::Code => 1,
        K::Divider => 2,
        K::Row => 3,
        K::TextField => 4,
        K::Composer => 5,
        K::Button => 6,
        K::Empty => 7,
        K::Activity => 8,
        K::Heading => 9,
        K::Toggle => 10,
        K::Table => 11,
        K::Image => 12,
    };
    let items: Vec<PItem> = r
        .items
        .iter()
        .map(|i| PItem {
            kind: match i.kind {
                I::Text => 0,
                I::Button => 1,
                I::Menu => 2,
                I::Spacer => 3,
                I::Toggle => 4,
                I::Activity => 5,
                I::TextField => 6,
            },
            text: i.text.as_str().into(),
            // Table cells read as Markdown (bold, code…), the header bold.
            styled: if kind == 11 {
                markdown::styled(&if i.font == "headline" { format!("**{}**", i.text) } else { i.text.clone() })
            } else {
                slint::StyledText::default()
            },
            action: i.action.as_str().into(),
            id: i.id.as_str().into(),
            value: i.value.as_str().into(),
            font: i.font.as_str().into(),
            fg: i.fg.as_str().into(),
            style: i.style.as_str().into(),
            disabled: i.disabled,
            checked: i.checked,
            grow: i.grow,
            single_line: i.max_lines == 1,
            icon: plugin_icon(&i.icon).0,
            has_icon: plugin_icon(&i.icon).1,
            // A swatch's or an avatar's color ("#8B7CF6"); else none.
            tint: hex_color(&i.fg).unwrap_or_default(),
            has_tint: hex_color(&i.fg).is_some(),
            secure: i.secure,
        })
        .collect();
    PRow {
        at: -1,
        kind,
        depth: r.depth as i32,
        text: if r.markdown { markdown::styled_cached(&r.text) } else { slint::StyledText::from_plain_text(&r.text) },
        plain: r.text.as_str().into(),
        image_w: r.image_w,
        image_h: r.image_h,
        copy: if r.copy.is_empty() { r.text.as_str().into() } else { r.copy.as_str().into() },
        label: r.label.as_str().into(),
        sub: r.sub.as_str().into(),
        font: r.font.as_str().into(),
        fg: r.fg.as_str().into(),
        align: r.align.as_str().into(),
        action: r.action.as_str().into(),
        id: r.id.as_str().into(),
        value: r.value.as_str().into(),
        placeholder: r.placeholder.as_str().into(),
        lines: r.lines.max(1) as i32,
        style: r.style.as_str().into(),
        dot: r.dot.as_str().into(),
        disabled: r.disabled,
        busy: r.busy,
        checked: r.checked,
        stop_action: r.stop_action.as_str().into(),
        dictation: r.dictation,
        dictation_record: !r.dictation_record.is_empty(),
        queue: r.queue,
        scroll_x: r.scroll_x,
        images: ModelRc::new(VecModel::from(
            r.images
                .iter()
                .enumerate()
                .map(|(i, path)| PImage {
                    // A composer's thumbnails have no box size: 48 points.
                    image: picture::plugin_image(path, if r.image_w > 0.0 { r.image_w.max(r.image_h) } else { 48.0 }),
                    name: std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
                    remove: format!("remove_image:{i}").into(),
                })
                .collect::<Vec<_>>(),
        )),
        items: ModelRc::new(VecModel::from(items)),
        card: r.card as i32,
        card_bg: r.card_bg.as_str().into(),
        card_align: r.card_align.as_str().into(),
        boxed: r.boxed as i32,
        box_depth: r.box_depth as i32,
        box_style: r.box_style.as_str().into(),
        sep: r.sep,
        card_border: r.card_border,
        card_radius: r.card_radius,
        card_pad: r.card_pad,
        icon: plugin_icon(&r.icon).0,
        has_icon: plugin_icon(&r.icon).1,
        menu: if r.menu.is_empty() {
            ModelRc::default()
        } else {
            ModelRc::new(VecModel::from(
                r.menu.iter().map(|m| PMenuEntry { text: m.text.as_str().into(), action: m.action.as_str().into(), destructive: m.destructive }).collect::<Vec<_>>(),
            ))
        },
        group: r.group.as_str().into(),
        open_in: if r.open_in.is_empty() { SharedString::new() } else { format!("{}{}\n", plugin_view::OPEN_IN, r.open_in).into() },
        hover_only: r.hover_only,
        pulse: r.pulse,
        secure: r.secure,
        send_cmd_return: r.send_cmd_return,
        empty_return: r.empty_return.as_str().into(),
        empty_escape: r.empty_escape.as_str().into(),
        suggestion: r.suggestion.as_str().into(),
        history: if r.history.is_empty() {
            ModelRc::default()
        } else {
            ModelRc::new(VecModel::from(r.history.iter().map(|h| SharedString::from(h.as_str())).collect::<Vec<_>>()))
        },
        submit_next: r.submit_next.as_str().into(),
        edit_last: r.edit_last.as_str().into(),
    }
}

window_local! {
    /// Last published Vibe/tab snapshots so unchanged sidebar lists aren't
    /// rebuilt into fresh `VecModel`s on every plugin event.
    static LAST_TAB: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    static LAST_VIBE_CHATS_KEY: RefCell<Option<(Option<serde_json::Value>, String)>> = const { RefCell::new(None) };
    static LAST_VIBE_WORKTREES_KEY: RefCell<Option<(serde_json::Value, serde_json::Value)>> = const { RefCell::new(None) };
    static LAST_VIBE_CHAT_GROUPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// The sidebar's Settled section unfolded, and when the next snoozed
    /// conversation wakes (seconds since 1970, 0: none).
    static VIBE_SETTLED_OPEN: Cell<bool> = const { Cell::new(false) };
    static VIBE_NEXT_WAKE: Cell<f64> = const { Cell::new(0.0) };
    /// The sidebar's rows as last shown (what a drop lands on), the ones
    /// picked with ⌘/⇧-click in the order picked, and the last one picked
    /// (⇧-click's start).
    static VIBE_ENTRIES: RefCell<Vec<vibe::Entry>> = const { RefCell::new(Vec::new()) };
    static VIBE_PICKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static VIBE_PICK_ANCHOR: RefCell<String> = const { RefCell::new(String::new()) };
    /// The conversations used last, most recent first, and ⌃Tab's presses
    /// in a row: the list as they began, how far back, and when the last
    /// was.
    static VIBE_RECENT: RefCell<(Vec<String>, Vec<String>, usize, Option<Instant>)> = const { RefCell::new((Vec::new(), Vec::new(), 0, None)) };
    static MODELS_BOUND: Cell<bool> = const { Cell::new(false) };
}

fn ensure_panel_models_bound(app: &AppWindow) {
    if MODELS_BOUND.with(|b| b.replace(true)) {
        return;
    }
    PANEL_MODELS.with(|models| {
        app.set_plugin_header(ModelRc::from(models[0].clone()));
        app.set_plugin_body(ModelRc::from(models[1].clone()));
        app.set_plugin_body_tops(ModelRc::from(BODY_TOPS.with(Rc::clone)));
        app.set_plugin_footer(ModelRc::from(models[2].clone()));
        app.set_plugin_menu(ModelRc::from(models[3].clone()));
        app.set_plugin_flyout(ModelRc::from(models[4].clone()));
    });
}

/// Fast path for `ui:chatLog` updates: re-reads only the mmap'd chat log and
/// updates changed body slots without disk I/O, JSON tree walks, or sidebar /
/// inspector model rebuilds. Returns `false` if a full refresh is needed.
fn refresh_chat_log_only(app: &AppWindow) -> bool {
    if bench::HOLDS_CHAT.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    let vibe = current_mode(app) == WorkspaceMode::Vibe;
    let body = plugins::with(|p| {
        let x = p.panel.as_ref()?;
        chat_log::reread_active(&x.values, &x.expanded, vibe)
    });
    let Some(body) = body else { return false };
    if !body.menu.is_empty() {
        return false;
    }
    ensure_panel_models_bound(app);
    let rows = body.rows;
    let (changed, moved) = BODY_ROWS.with(|shown| {
        let mut old = shown.borrow_mut();
        let anchor = top_anchor(&old, &rows);
        let changed = CHAT.with(|c| {
            let mut c = c.borrow_mut();
            let stick = c.stick;
            c.set_rows(&old, &rows, anchor, stick)
        });
        CHAT_SELECT.with(|s| {
            let mut s = s.borrow_mut();
            match anchor {
                Some((a, k)) => s.shift(k as isize - a as isize, rows.len()),
                None if old.first() != rows.first() => *s = chat_select::ChatSelect { body: s.body, cursor: s.cursor, ..Default::default() },
                None => s.shift(0, rows.len()),
            }
        });
        *old = rows;
        (changed, anchor.is_some())
    });
    sync_body(app, &changed, moved);
    show_chat_selection(app);
    true
}

/// Redraws the plugin panel from `plugins::with`'s state.
fn refresh_plugin_panel(app: &AppWindow) {
    if bench::HOLDS_CHAT.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // Use the active panel's already-loaded name and title instead of scanning
    // plugin directories and reading `plugin.json` from disk on every update.
    let active_tab = plugins::with(|p| p.panel.as_ref().map(|x| (x.plugin.name.clone(), x.title.clone())));
    if LAST_TAB.with(|last| *last.borrow() != active_tab) {
        LAST_TAB.with(|last| *last.borrow_mut() = active_tab.clone());
        let tabs: Vec<PluginTab> = active_tab
            .map(|(name, title)| PluginTab { name: name.into(), title: title.into(), active: true })
            .into_iter()
            .collect();
        app.set_plugin_tabs(ModelRc::new(VecModel::from(tabs)));
    }
    let vibe = current_mode(app) == WorkspaceMode::Vibe;
    let (title, asking, problem, panes) = plugins::with(|p| match p.panel.as_ref() {
        Some(panel) => (
            panel.title.clone(),
            panel.asking,
            panel.problem.clone().unwrap_or_default(),
            panel.root.as_ref().map(|root| plugin_view::panes(root, &panel.values, &panel.expanded, vibe)),
        ),
        None => (String::new(), false, String::new(), None),
    });
    if app.get_plugin_title().as_str() != title {
        app.set_plugin_title(title.into());
    }
    // Vibe's conversation list (Makelar Code's `_sessions`).
    let sessions = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions").cloned()));
    if let Some(current) = sessions.as_ref().and_then(|v| v["current"].as_str()) {
        VIBE_RECENT.with(|r| vibe::used(&mut r.borrow_mut().0, current));
    }
    // The computer stays awake while a chat works.
    keep_awake::set(sessions.as_ref().is_some_and(|v| v["keepAwake"].as_bool() == Some(true)));
    // The shown conversation (Makelar Code's), whose scroll place is kept
    // while another is shown (scroll_memory.rs).
    // Korupsi Bot's: the open bot's open thread (its chat screen only; its
    // other screens are pages, not chats).
    let chat_key = sessions.as_ref().and_then(|v| v["current"].as_str()).filter(|k| !k.is_empty()).map(str::to_owned).or_else(|| {
        // Read in place: the snapshot (every bot) is large to copy.
        plugins::with(|p| {
            let host = p.panel.as_ref()?.values.get("_bot_host")?;
            if host["screen"].as_str().unwrap_or("chat") != "chat" {
                return None;
            }
            let bot = host["activeBotId"].as_str().filter(|b| !b.is_empty())?;
            let thread = host["activeThreads"].as_array()?.iter().find(|t| t["open"] == true).and_then(|t| t["id"].as_str()).unwrap_or_default();
            Some(format!("korupsi-bot:{bot}:{thread}"))
        })
    });
    if current_mode(app) == WorkspaceMode::Agent {
        if let Some(bot_host) = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_bot_host").cloned())) {
            apply_agent_host_snapshot(app, &bot_host);
        }
    }
    refresh_inspector(app);
    // The chat's title and its menu (Makelar Code's `_toolbar`).
    let bar = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default();
    let has = |a: &str| bar.actions.iter().any(|x| x == a);
    app.set_vibe_chat(VibeChatBar {
        title: bar.title.as_str().into(),
        saved: !bar.session.is_empty(),
        running: bar.running,
        focus_view: bar.focus_view,
        transcript: bar.transcript,
        remote: bar.remote,
        remote_available: bar.remote_available || bar.remote,
        reopen_tab: bar.reopen_tab,
        merge_back: bar.merge_back.as_str().into(),
        can_fork: has("fork"),
        can_export: has("export"),
        can_terminal: has("open_terminal"),
        scripts: ModelRc::new(VecModel::from(bar.scripts.iter().map(|x| SharedString::from(x.as_str())).collect::<Vec<_>>())),
        script_keys: ModelRc::new(VecModel::from(bar.script_keys.clone())),
        group: bar.group.as_str().into(),
        worktree: bar.worktree.as_str().into(),
        worktree_branch: bar.worktree_branch.as_str().into(),
        pushing: bar.pushing,
        files: bar.files,
        added: bar.added,
        removed: bar.removed,
    });
    if LAST_VIBE_CHAT_GROUPS.with(|prev| *prev.borrow() != bar.groups) {
        LAST_VIBE_CHAT_GROUPS.with(|prev| *prev.borrow_mut() = bar.groups.clone());
        app.set_vibe_chat_groups(ModelRc::new(VecModel::from(bar.groups.iter().map(|g| SharedString::from(g.as_str())).collect::<Vec<_>>())));
    }
    let search = app.get_vibe_chat_search();
    let chats_key = (sessions.clone(), search.to_string());
    if LAST_VIBE_CHATS_KEY.with(|prev| prev.borrow().as_ref() != Some(&chats_key)) {
        LAST_VIBE_CHATS_KEY.with(|prev| *prev.borrow_mut() = Some(chats_key));
        let groups: Vec<SharedString> = sessions.as_ref().map(vibe::groups).unwrap_or_default().into_iter().map(SharedString::from).collect();
        app.set_vibe_groups(ModelRc::new(VecModel::from(groups)));
        let now = vibe::now();
        let mut matched = vibe::matching(sessions.as_ref().map(|v| vibe::entries(v, now)).unwrap_or_default(), search.as_str());
        if !search.trim().is_empty() {
            if let Some(v) = sessions.as_ref() {
                matched.extend(vibe::archived_matching(v, search.as_str()));
            }
        }
        // Settled folds away unless opened, or searched.
        let open = VIBE_SETTLED_OPEN.with(Cell::get) || !search.trim().is_empty();
        VIBE_NEXT_WAKE.with(|w| w.set(sessions.as_ref().and_then(|v| vibe::next_wake(v, now)).unwrap_or(0.0)));
        show_vibe_chats(&app, vibe::fold_settled(matched, open), now);
        let projects: Vec<SharedString> = sessions.as_ref().map(vibe::projects).unwrap_or_default().into_iter().map(SharedString::from).collect();
        app.set_vibe_projects(ModelRc::new(VecModel::from(projects)));
        app.set_vibe_grouping(sessions.as_ref().map(vibe::grouping).unwrap_or_else(|| "date".into()).into());
    }
    // The plan's limit under the list (Makelar Code's `_usage`; absent for
    // another engine or when signed out).
    let usage = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_usage").cloned()));
    match usage.as_ref().and_then(|u| Some((u, u["percent"].as_f64()?))) {
        Some((u, percent)) => {
            app.set_vibe_usage_percent(percent.clamp(0.0, 100.0) as i32);
            app.set_vibe_usage_label(u["label"].as_str().unwrap_or("Usage").into());
            app.set_vibe_usage_detail(u["detail"].as_str().unwrap_or_default().into());
        }
        None => app.set_vibe_usage_percent(-1),
    }
    app.set_plugin_asking(asking);
    app.set_plugin_loading(plugins::with(|p| p.panel.as_ref().is_some_and(|x| x.root.is_none())));
    app.set_plugin_problem(problem.into());
    // Live window-title status and screen-reader announcements.
    let running = plugins::with(|p| {
        p.panel
            .as_ref()
            .and_then(|x| x.values.get("_sessions"))
            .and_then(|s| s["running"].as_bool())
            .unwrap_or(false)
    });
    let live_title_status = if asking {
        "Needs Approval"
    } else if running {
        "Working…"
    } else {
        ""
    };
    let prev_status = app.get_a11y_title_status().to_string();
    if prev_status != live_title_status {
        app.set_a11y_title_status(live_title_status.into());
        if live_title_status == "Needs Approval" {
            let msg = "Agent needs your approval";
            app.set_a11y_announcement(msg.into());
            a11y::announce(msg);
        } else if prev_status == "Working…" && live_title_status.is_empty() {
            let msg = "Agent finished responding";
            app.set_a11y_announcement(msg.into());
            a11y::announce(msg);
        }
    }
    if asking {
        let (reason, summary) = plugins::with(|p| p.request_summary());
        app.set_plugin_reason(reason.into());
        app.set_plugin_summary(ModelRc::new(VecModel::from(summary.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    }
    let mut panes = panes.unwrap_or_default();
    let mut body_rc: Option<Vec<Rc<plugin_view::Row>>> = None;
    // The chat's rows from its log (as the macOS app's ChatListController):
    // only rows whose records changed are decoded and laid out again, and
    // there are no pages to ask for.
    if !panes.chat_log.is_empty() {
        let mut announce = None;
        let body = plugins::with(|p| {
            let x = p.panel.as_ref()?;
            chat_log::body(&panes.chat_log, &x.values, &x.expanded, vibe, |a| announce = Some(a))
        });
        if let Some(body) = body {
            body_rc = Some(body.rows);
            panes.body.clear();
            panes.menu.extend(body.menu);
            panes.reach_top.clear();
            panes.reach_bottom.clear();
        }
        if let Some(action) = announce {
            plugins::with(|p| p.action(action));
        }
    }
    let body_rows: Vec<Rc<plugin_view::Row>> = body_rc.unwrap_or_else(|| panes.body.into_iter().map(Rc::new).collect());
    app.set_plugin_stick(panes.stick_to_bottom);
    app.set_plugin_reach_top(panes.reach_top.as_str().into());
    app.set_plugin_reach_bottom(panes.reach_bottom.as_str().into());
    let composer = panes
        .footer
        .iter()
        .find(|r| r.kind == plugin_view::RowKind::Composer)
        .or_else(|| body_rows.iter().map(|r| r.as_ref()).find(|r| r.kind == plugin_view::RowKind::Composer));
    COMPOSER_DROP.with(|c| *c.borrow_mut() = composer.map(|r| (r.attach_image.clone(), r.attach_file.clone())));
    COMPOSER_PASTE_KEYS.with(|c| *c.borrow_mut() = composer.map(|r| r.paste_keys.clone()).unwrap_or_default());
    COMPOSER_RECORD.with(|c| *c.borrow_mut() = composer.map(|r| r.dictation_record.clone()).unwrap_or_default());
    take_voice(app);
    // Its toolbar menus the picker shortcuts open.
    COMPOSER_KEYS.with(|c| {
        *c.borrow_mut() = composer
            .map(|r| r.items.iter().filter(|i| !i.shortcut.is_empty()).map(|i| (i.shortcut.clone(), i.action.clone())).collect())
            .unwrap_or_default()
    });
    COMPOSER_SCROLL.with(|c| *c.borrow_mut() = composer.map_or((String::new(), true), |r| (r.id.clone(), !r.keep_scroll)));
    COMPOSER_CONTEXT.with(|c| c.set(composer.map_or((false, true, true), |r| (r.editor_context, !r.context_no_file, !r.context_no_selection))));
    show_context_chip(app);
    show_quote_chips(app);
    composer_complete::set_composer(composer);
    let stick = panes.stick_to_bottom;
    REACH.with(|r| *r.borrow_mut() = (panes.reach_top.clone(), panes.reach_bottom.clone()));
    // A submenu's entries fly out beside the menu.
    let (flyout, menu): (Vec<_>, Vec<_>) = panes.menu.into_iter().partition(|r| r.style == "flyout");
    let parts = [(0usize, panes.header), (2, panes.footer), (3, menu), (4, flyout)];
    PANEL_MODELS.with(|models| {
        PANEL_ROWS.with(|shown| {
            let mut shown = shown.borrow_mut();
            for (i, rows) in parts {
                let model = &models[i];
                let old = &mut shown[i];
                for (j, row) in rows.iter().enumerate() {
                    if j < old.len() {
                        if old[j] != *row {
                            model.set_row_data(j, prow(row));
                        }
                    } else {
                        model.push(prow(row));
                    }
                }
                while model.row_count() > rows.len() {
                    model.remove(model.row_count() - 1);
                }
                *old = rows;
            }
        });
    });
    ensure_panel_models_bound(app);
    // The body: only the rows around the viewport are in its recycled slot
    // pool (chat_list.rs); older rows that came in above keep the view put.
    let (changed, moved) = BODY_ROWS.with(|shown| {
        let mut old = shown.borrow_mut();
        let switched = CHAT_KEY.with(|k| {
            let mut k = k.borrow_mut();
            (*k != chat_key).then(|| std::mem::replace(&mut *k, chat_key.clone()))
        });
        if let Some(left) = switched {
            let now = std::time::Instant::now();
            SCROLL_MEMORY.with(|m| {
                let mut m = m.borrow_mut();
                if let Some(left) = left {
                    m.leave(&left, CHAT.with(|c| c.borrow().place()), now);
                }
                // Not a chat now (a page): it keeps its own place.
                let pending = chat_key.as_deref().map(|key| (m.enter(key, now), now));
                PENDING_PLACE.with(|p| *p.borrow_mut() = pending);
            });
        }
        let anchor = top_anchor(&old, &body_rows);
        // Its rows can come a moment after it's named the shown one.
        let place = PENDING_PLACE.with(|p| {
            let mut p = p.borrow_mut();
            let due = p.is_some_and(|(_, since)| *old != body_rows || since.elapsed() > std::time::Duration::from_secs(1));
            if due { p.take().map(|(place, _)| place) } else { None }
        });
        let changed = CHAT.with(|c| {
            let mut c = c.borrow_mut();
            c.stick = stick;
            let changed = c.set_rows(&old, &body_rows, anchor, stick);
            if let Some(place) = place {
                let target = if place.is_none() && format::prefs().open_at_last_user {
                    chat_list::ChatList::last_user_row(&body_rows).map(|k| (k, 0.0))
                } else {
                    place
                };
                c.go_to(target);
            }
            changed
        });
        // The selection stays on its rows; another chat drops it.
        CHAT_SELECT.with(|s| {
            let mut s = s.borrow_mut();
            match anchor {
                Some((a, k)) => s.shift(k as isize - a as isize, body_rows.len()),
                None if old.first() != body_rows.first() => *s = chat_select::ChatSelect { body: s.body, cursor: s.cursor, ..Default::default() },
                None => s.shift(0, body_rows.len()),
            }
        });
        let switched_chat = old.first() != body_rows.first() && anchor.is_none();
        *old = body_rows;
        (changed, anchor.is_some() || switched_chat)
    });
    sync_body(app, &changed, moved);
    show_chat_selection(app);
    refresh_sheet(app);
    // Vibe's Worktrees section (Makelar Code's `_worktrees`).
    let (raw_worktrees, branches) = plugins::with(|p| {
        let values = p.panel.as_ref().map(|x| &x.values);
        let get = |k: &str| values.and_then(|v| v.get(k)).cloned().unwrap_or_default();
        (get("_worktrees"), get("_toolbar")["branches"].clone())
    });
    let wt_key = (raw_worktrees.clone(), branches.clone());
    if LAST_VIBE_WORKTREES_KEY.with(|prev| prev.borrow().as_ref() != Some(&wt_key)) {
        LAST_VIBE_WORKTREES_KEY.with(|prev| *prev.borrow_mut() = Some(wt_key));
        let worktrees: Vec<VibeWorktree> = vibe_sheets::worktrees(&raw_worktrees)
            .into_iter()
            .map(|w| VibeWorktree {
                name: w.name.into(),
                dir: w.dir.into(),
                detail: w.detail.into(),
                running: w.running,
                merged: w.merged,
                session: w.session.into(),
            })
            .collect();
        app.set_vibe_worktrees(ModelRc::new(VecModel::from(worktrees)));
        let targets: Vec<SharedString> = branches.as_array().into_iter().flatten().filter_map(|b| b.as_str().map(SharedString::from)).collect();
        app.set_vibe_worktree_targets(ModelRc::new(VecModel::from(targets)));
    }
}

window_local! {
    /// The shown composer's actions for a dropped image and another
    /// dropped file ("" = it takes none); None without a composer.
    static COMPOSER_DROP: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
    /// The composer's `onPasteKeys` action ("" none).
    static COMPOSER_PASTE_KEYS: RefCell<String> = const { RefCell::new(String::new()) };
    /// The composer's `dictationRecord` action ("" = system dictation), the
    /// recording under way and when its press began, and the last `_voice`
    /// taken.
    static COMPOSER_RECORD: RefCell<String> = const { RefCell::new(String::new()) };
    static VOICE: RefCell<Option<voice_rec::Recording>> = const { RefCell::new(None) };
    static VOICE_SEQ: Cell<u64> = const { Cell::new(0) };
    /// The composer's picker menus: (shortcut name, the menu's toggle action).
    static COMPOSER_KEYS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// The shown composer's id and whether sending it shows the chat's end
    /// (`scrollOnSend`, on unless the plugin says not).
    static COMPOSER_SCROLL: RefCell<(String, bool)> = const { RefCell::new((String::new(), true)) };
    /// Long quotes attached above a composer (its id, the quotes), sent
    /// before what's typed (chat_select.rs `with_quotes`).
    static QUOTE_ATTACH: RefCell<(String, Vec<String>)> = const { RefCell::new((String::new(), Vec::new())) };
    /// The active file and its selection, as the editor last showed them.
    static EDITOR_CONTEXT: RefCell<Option<composer_context::EditorContext>> = const { RefCell::new(None) };
    /// What the shown composer offers: `editorContext`, with the file, with
    /// the selection (plugin_view.rs).
    static COMPOSER_CONTEXT: Cell<(bool, bool, bool)> = const { Cell::new((false, true, true)) };
    /// The chip's reference while it shows ("src/main.rs#L10-20"), else "".
    static CONTEXT_REFERENCE: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The editor's active file and selection, for the composer's chip.
fn note_editor_context(app: &AppWindow, s: &State) {
    let e = s.editor();
    let found = e.path.as_deref().map(|path| {
        let lines = e.selection().map(|(a, b)| {
            let rope = e.rope();
            let end_line = rope.char_to_line(b);
            composer_context::selected_lines(rope.char_to_line(a), end_line, rope.line_to_char(end_line) == b)
        });
        composer_context::EditorContext { relative_path: sidebar::relative(&s.root, path), lines }
    });
    let changed = EDITOR_CONTEXT.with(|c| {
        let mut c = c.borrow_mut();
        (*c != found).then(|| *c = found).is_some()
    });
    if changed {
        show_context_chip(app);
    }
}

/// The composer's chip (`editorContext`): only with the editor on screen
/// (Lock In) and the plugin allowed to read it, as the macOS app.
fn show_context_chip(app: &AppWindow) {
    let (on, with_file, with_selection) = COMPOSER_CONTEXT.with(Cell::get);
    let allowed = on
        && current_mode(app) == WorkspaceMode::LockIn
        && plugins::try_with(|p| p.panel.as_ref().is_some_and(|x| x.grants.editor != korupsi_plugin_client::EditorAccess::None)).unwrap_or(false);
    let chosen = if allowed { EDITOR_CONTEXT.with(|c| composer_context::choose(c.borrow().as_ref(), with_file, with_selection)) } else { None };
    let (title, reference) = chosen.map(|c| (c.title(), c.reference())).unwrap_or_default();
    let chip = app.global::<ComposerCtx>();
    if chip.get_title().as_str() != title {
        chip.set_title(title.into());
    }
    CONTEXT_REFERENCE.with(|r| *r.borrow_mut() = reference);
}

/// The composer's completion list (empty closes it), the first row picked.
fn show_suggestions(app: &AppWindow, picks: &[composer_complete::Pick]) {
    let items: Vec<Suggestion> = picks
        .iter()
        .map(|p| Suggestion { title: p.title.as_str().into(), hint: p.hint.as_str().into(), detail: p.detail.as_str().into() })
        .collect();
    let suggest = app.global::<ComposerSuggest>();
    suggest.set_items(ModelRc::new(VecModel::from(items)));
    suggest.set_selected(0);
}

/// Image files the composer attaches (as the macOS app's).
fn is_image(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "tiff" | "bmp" | "heic")
}

/// Files dragged onto the window go to the plugin's composer: images as
/// attachments, other files and folders to its `onAttachFile` (a mention).
/// The composer is lit while they hover.
fn wire_file_drop(app: &AppWindow) {
    use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
    let weak = app.as_weak();
    let scroller = Rc::new(slint::Timer::default());
    app.window().on_winit_window_event(in_window!(move |_, event| {
        let Some(app) = weak.upgrade() else { return EventResult::Propagate };
        let takes = app.get_plugin_shown() || current_mode(&app) != WorkspaceMode::LockIn;
        if takes && chat_select_event(&app, event, &scroller) {
            return EventResult::PreventDefault;
        }
        match event {
            WindowEvent::Focused(focused) => notify::set_focused(*focused),
            WindowEvent::HoveredFile(_) if takes && COMPOSER_DROP.with(|c| c.borrow().is_some()) => app.global::<ComposerDrop>().set_active(true),
            WindowEvent::HoveredFileCancelled => app.global::<ComposerDrop>().set_active(false),
            WindowEvent::DroppedFile(path) => {
                app.global::<ComposerDrop>().set_active(false);
                let Some((image, file)) = COMPOSER_DROP.with(|c| c.borrow().clone()).filter(|_| takes) else { return EventResult::Propagate };
                let action = if is_image(path) { image } else { file };
                if action.is_empty() {
                    return EventResult::Propagate;
                }
                let p = serde_json::Value::String(path.to_string_lossy().into_owned());
                plugins::with(|x| {
                    x.set_value("path", p.clone());
                    x.set_value("paths", serde_json::Value::Array(vec![p]));
                    x.action(&action);
                    // Not sent again with later actions.
                    x.set_value("path", serde_json::Value::Null);
                    x.set_value("paths", serde_json::Value::Null);
                });
                refresh_plugin_panel(&app);
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        EventResult::Propagate
    }));
}

window_local! {
    /// Chat rows selected by a drag across them (chat_select.rs).
    static CHAT_SELECT: RefCell<chat_select::ChatSelect> = RefCell::default();
    static CHAT_MODIFIERS: Cell<slint::winit_030::winit::keyboard::ModifiersState> = Cell::default();
}

/// What the selection bar's buttons do.
#[derive(Clone, Copy)]
enum SelAction {
    Quote,
    AskSide,
    Cite,
}

window_local! {
    /// A bar button pressed while words in one row are selected: it runs
    /// once the row has copied them (`ChatFind.copied`), with the
    /// clipboard's text from before, to put back.
    static PENDING_SEL: RefCell<Option<(SelAction, Option<String>)>> = const { RefCell::new(None) };
}

/// A selection bar button: on the rows selected by a drag, at once; on
/// words selected inside one row, once the row has copied them (Slint
/// can't hand the selected text over otherwise).
fn act_on_chat_selection(app: &AppWindow, act: SelAction) {
    if let Some((first, last)) = CHAT_SELECT.with(|s| s.borrow().range) {
        let text = BODY_ROWS.with(|shown| {
            let rows = shown.borrow();
            chat_select::text(&rows[first.min(rows.len())..(last + 1).min(rows.len())])
        });
        if run_sel_action(app, act, &text, first) {
            CHAT_SELECT.with(|s| s.borrow_mut().range = None);
            show_chat_selection(app);
            clear_chat_words(app);
        }
        return;
    }
    let find = app.global::<ChatFind>();
    if !find.get_text_sel() {
        return;
    }
    let saved = arboard::Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok());
    PENDING_SEL.with(|p| *p.borrow_mut() = Some((act, saved)));
    find.set_copy_tick(find.get_copy_tick() + 1);
}

/// The row with the selected words copied them: the pending button runs
/// on them, and the clipboard gets its text back.
fn chat_words_copied(app: &AppWindow) {
    let Some((act, saved)) = PENDING_SEL.with(|p| p.borrow_mut().take()) else { return };
    let Ok(mut cb) = arboard::Clipboard::new() else { return };
    let text = cb.get_text().unwrap_or_default();
    if let Some(saved) = saved {
        let _ = cb.set_text(saved);
    }
    let find = app.global::<ChatFind>();
    let row = usize::try_from(find.get_text_sel_row()).unwrap_or(0);
    if run_sel_action(app, act, &text, row) {
        clear_chat_words(app);
    }
}

/// Drops the words selected inside a chat row (and, with them, the bar):
/// a drag across rows leaves them in the row it started in, hidden.
fn clear_chat_words(app: &AppWindow) {
    let find = app.global::<ChatFind>();
    find.set_clear_tick(find.get_clear_tick() + 1);
    find.set_text_sel(false);
}

/// Runs a bar button on `text`, from row `first` on. Whether the
/// selection should go (Go to Source keeps it).
fn run_sel_action(app: &AppWindow, act: SelAction, text: &str, first: usize) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    match act {
        SelAction::Quote => quote_chat_selection(app, text),
        SelAction::AskSide => ask_selection_in_side_chat(app, text),
        SelAction::Cite => {
            go_to_cited(app, text, first);
            false
        }
    }
}

/// Quote: the selected chat text into the composer as a
/// Markdown quote, a comment to follow. Whether it was quoted.
pub(crate) fn quote_chat_selection(app: &AppWindow, text: &str) -> bool {
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    if id.is_empty() {
        app.set_status("There's no message box to quote into".into());
        return false;
    }
    quote_into_composer(app, &id, text);
    true
}

/// `text` quoted in composer `id`: a short quote in the draft, a long one
/// attached above it (the draft stays the comment). The caret goes to the
/// draft's end, in sight, to type the comment. False without a panel.
fn quote_into_composer(app: &AppWindow, id: &str, text: &str) -> bool {
    attach_to_composer(app, id, text, false)
}

/// As [`quote_into_composer`]; `chip`: attached whatever its length.
fn attach_to_composer(app: &AppWindow, id: &str, text: &str, chip: bool) -> bool {
    let long = chip || chat_select::is_long_quote(text);
    let ok = plugins::with(|p| {
        let draft = p.panel.as_ref()?.values.get(id).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        if !long {
            p.set_value(id, serde_json::Value::String(chat_select::quote_into(&draft, text)));
        }
        Some(())
    })
    .is_some();
    if !ok {
        return false;
    }
    if long {
        QUOTE_ATTACH.with(|q| {
            let mut q = q.borrow_mut();
            if q.0 != id {
                *q = (id.to_owned(), Vec::new());
            }
            q.1.push(text.to_owned());
        });
        show_quote_chips(app);
    } else {
        refresh_plugin_panel(app);
    }
    let quotes = app.global::<ComposerQuotes>();
    quotes.set_tick(quotes.get_tick() + 1);
    app.set_status(if chip { "Terminal output attached: add your comment".into() } else if long { "Quote attached: add your comment".into() } else { "Quoted: add your comment under it".into() });
    true
}

/// The attached quotes' chips, shown while their composer is.
fn show_quote_chips(app: &AppWindow) {
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    let titles: Vec<SharedString> = QUOTE_ATTACH.with(|q| {
        let q = q.borrow();
        if q.0 == id { q.1.iter().map(|t| chat_select::quote_title(t).into()).collect() } else { Vec::new() }
    });
    let quotes = app.global::<ComposerQuotes>();
    if quotes.get_titles().iter().ne(titles.iter().cloned()) {
        quotes.set_titles(ModelRc::new(VecModel::from(titles)));
    }
}

/// The selected chat rows, drawn.
fn show_chat_selection(app: &AppWindow) {
    let (first, last) = CHAT_SELECT.with(|s| s.borrow().range).map_or((-1, -1), |(f, l)| (f as i32, l as i32));
    app.set_plugin_sel_first(first);
    app.set_plugin_sel_last(last);
}

/// The drag at the pointer: the rows from the press's to the one under it.
fn chat_drag_update(app: &AppWindow) {
    let row = CHAT.with(|c| {
        let c = c.borrow();
        CHAT_SELECT.with(|s| {
            let s = s.borrow();
            s.row_at(s.cursor.1, c.y, c.tops())
        })
    });
    if let Some(row) = row {
        if CHAT_SELECT.with(|s| s.borrow_mut().drag_to(row)) {
            show_chat_selection(app);
        }
    }
}

/// Selecting chat rows: a press in the body, moves (scrolling it while
/// past its top or bottom), the release; ⌘C / Ctrl+C copies the rows and
/// Escape drops them. True when the event is taken.
fn chat_select_event(app: &AppWindow, event: &slint::winit_030::winit::event::WindowEvent, scroller: &Rc<slint::Timer>) -> bool {
    use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
    use slint::winit_030::winit::keyboard::{Key, NamedKey};
    match event {
        WindowEvent::ModifiersChanged(m) => CHAT_MODIFIERS.with(|c| c.set(m.state())),
        WindowEvent::CursorMoved { position, .. } => {
            let scale = app.window().scale_factor() as f64;
            let (x, y) = ((position.x / scale) as f32, (position.y / scale) as f32);
            let (dragging, outside) = CHAT_SELECT.with(|s| {
                let mut s = s.borrow_mut();
                s.cursor = (x, y);
                (s.anchor.is_some(), y < s.body.1 || y > s.body.1 + s.body.3)
            });
            if dragging {
                chat_drag_update(app);
                if outside && !scroller.running() {
                    let weak = app.as_weak();
                    let timer = Rc::downgrade(scroller);
                    scroller.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), in_window!(move || {
                        let Some(app) = weak.upgrade() else { return };
                        // Further past the edge, faster.
                        let by = CHAT_SELECT.with(|s| {
                            let s = s.borrow();
                            let (y, top, bottom) = (s.cursor.1, s.body.1, s.body.1 + s.body.3);
                            s.anchor.and(if y < top { Some(-(top - y)) } else if y > bottom { Some(y - bottom) } else { None })
                        });
                        let Some(by) = by else {
                            if let Some(t) = timer.upgrade() {
                                t.stop();
                            }
                            return;
                        };
                        CHAT.with(|c| c.borrow_mut().drag_scroll((by * 0.5).clamp(-40.0, 40.0)));
                        place_body(&app);
                        chat_drag_update(&app);
                    }));
                }
            }
        }
        WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => match state {
            ElementState::Pressed => {
                // On the selection bar: its buttons act on what is selected.
                // …and on the find bar: it takes its own clicks.
                let find_shown = app.global::<ChatFind>().get_shown();
                let bar_w = app.global::<ChatFind>().get_sel_bar_width();
                let words = app.global::<ChatFind>().get_text_sel();
                if CHAT_SELECT.with(|s| {
                    let s = s.borrow();
                    s.on_quote_button(s.cursor, bar_w, words) || (find_shown && s.on_find_bar(s.cursor))
                }) {
                    return false;
                }
                let busy = app.get_plugin_menu().row_count() > 0 || app.global::<Alert>().get_open();
                let shift = CHAT_MODIFIERS.with(|m| m.get().shift_key());
                let row = CHAT.with(|c| {
                    let c = c.borrow();
                    CHAT_SELECT.with(|s| {
                        let s = s.borrow();
                        if busy || !s.in_body(s.cursor) { None } else { s.row_at(s.cursor.1, c.y, c.tops()) }
                    })
                });
                CHAT_SELECT.with(|s| {
                    let mut s = s.borrow_mut();
                    match (row, s.range) {
                        // Shift-click: the selection grows to the row.
                        (Some(r), Some((f, l))) if shift => {
                            let a = if r < f { l } else { f };
                            s.anchor = Some(a);
                            s.range = Some((a.min(r), a.max(r)));
                        }
                        (Some(r), _) => {
                            s.anchor = Some(r);
                            s.range = None;
                        }
                        (None, _) => {
                            s.anchor = None;
                            s.range = None;
                        }
                    }
                });
                app.set_plugin_drag_select(row.is_some());
                show_chat_selection(app);
            }
            ElementState::Released => {
                CHAT_SELECT.with(|s| s.borrow_mut().anchor = None);
                app.set_plugin_drag_select(false);
                scroller.stop();
            }
        },
        WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
            let Some((first, last)) = CHAT_SELECT.with(|s| s.borrow().range) else { return false };
            let m = CHAT_MODIFIERS.with(Cell::get);
            let command = if cfg!(target_os = "macos") { m.super_key() } else { m.control_key() };
            match &event.logical_key {
                Key::Character(c) if command && c.eq_ignore_ascii_case("c") => {
                    let text = BODY_ROWS.with(|shown| {
                        let rows = shown.borrow();
                        chat_select::text(&rows[first.min(rows.len())..(last + 1).min(rows.len())])
                    });
                    if let Ok(mut cb) = arboard::Clipboard::new() {
                        let _ = cb.set_text(text);
                    }
                    return true;
                }
                Key::Named(NamedKey::Escape) => {
                    CHAT_SELECT.with(|s| s.borrow_mut().range = None);
                    show_chat_selection(app);
                }
                _ => {}
            }
        }
        _ => {}
    }
    false
}

/// ⌘V / Ctrl+V in a plugin's composer: images on the clipboard are
/// attached instead of pasted, as the macOS app's composer does: copied
/// image files first, then a picture with no text beside it (an app that
/// copies both means the text). It is also how a screenshot gets in on
/// Wayland, where nothing can be dropped on the window (winit). True when
/// it took them.
/// API keys on the clipboard: they go to the plugin as chips
/// to check and secure, not into the draft. ⌘⇧V (Paste as Text) skips this.
fn paste_keys(state: &Rc<RefCell<State>>) -> bool {
    let action = COMPOSER_PASTE_KEYS.with(|c| c.borrow().clone());
    if action.is_empty() {
        return false;
    }
    let text = state.borrow_mut().clipboard.as_mut().and_then(|cb| cb.get_text().ok()).unwrap_or_default();
    let Some((keys, rest)) = korupsi_plugin_sdk::keys::split(&text) else { return false };
    let keys: Vec<serde_json::Value> = keys.into_iter().map(|k| serde_json::json!({ "name": k.name, "value": k.value })).collect();
    plugins::with(|p| {
        p.set_value("pasted_keys", serde_json::Value::Array(keys));
        p.set_value("pasted_rest", serde_json::Value::String(rest));
        p.action(&action);
        p.remove_value("pasted_keys");
        p.remove_value("pasted_rest");
    });
    true
}

fn paste_attachments(app: &AppWindow, state: &Rc<RefCell<State>>) -> bool {
    if paste_keys(state) {
        return true;
    }
    let Some((image_action, file_action)) = COMPOSER_DROP.with(|c| c.borrow().clone()) else { return false };
    if image_action.is_empty() && file_action.is_empty() {
        return false;
    }
    let (paths, action): (Vec<String>, String) = {
        let mut s = state.borrow_mut();
        let Some(cb) = s.clipboard.as_mut() else { return false };
        let files: Vec<PathBuf> = cb.get().file_list().unwrap_or_default().into_iter().filter(|p| is_image(p)).collect();
        let text = cb.get_text().unwrap_or_default();
        if !files.is_empty() && !image_action.is_empty() {
            (files.iter().map(|p| p.to_string_lossy().into_owned()).collect(), image_action)
        } else if text.is_empty() && !image_action.is_empty() {
            match cb.get_image().ok().and_then(|image| pasted_png(&image)) {
                Some(path) => (vec![path], image_action),
                None => return false,
            }
        } else if text.len() >= LONG_PASTE && !file_action.is_empty() {
            // A long text (a log, a file's worth) goes as an attachment.
            match pasted_text(&text) {
                Some(path) => (vec![path], file_action),
                None => return false,
            }
        } else {
            return false;
        }
    };
    let paths: Vec<serde_json::Value> = paths.into_iter().map(serde_json::Value::String).collect();
    plugins::with(|x| {
        x.set_value("path", paths[0].clone());
        x.set_value("paths", serde_json::Value::Array(paths));
        x.action(&action);
        // Not sent again with later actions.
        x.set_value("path", serde_json::Value::Null);
        x.set_value("paths", serde_json::Value::Null);
    });
    refresh_plugin_panel(app);
    true
}

/// The recording microphone: a press starts recording, or
/// stops the one a tap started; letting go after a hold stops it too.
fn microphone(app: &AppWindow, down: bool) {
    let recording = VOICE.with(|v| v.borrow().as_ref().map(|r| r.started.elapsed()));
    match (down, recording) {
        (true, None) => {
            if app.global::<VoiceRec>().get_working() {
                return app.set_status("Still working out the last recording…".into());
            }
            match voice_rec::start() {
                Ok(rec) => {
                    let started = rec.started;
                    VOICE.with(|v| *v.borrow_mut() = Some(rec));
                    app.global::<VoiceRec>().set_recording(true);
                    app.set_status("Listening… tap the microphone again, or let go, to finish (5 minutes at most)".into());
                    // Live streaming preview every 3 seconds while recording.
                    schedule_voice_stream_tick(app.as_weak(), started);
                    // Five minutes: finished as if tapped.
                    let weak = app.as_weak();
                    slint::Timer::single_shot(voice_rec::MAX, move || {
                        let same = VOICE.with(|v| v.borrow().as_ref().is_some_and(|r| r.started == started));
                        if let (true, Some(app)) = (same, weak.upgrade()) {
                            finish_recording(&app);
                        }
                    });
                }
                Err(e) => dialog::tell(app, dialog::Level::Warning, "Microphone", &e),
            }
        }
        // A press while recording: the tap that ends it.
        (true, Some(_)) => finish_recording(app),
        // Let go after holding: push-to-talk ends.
        (false, Some(held)) if held >= voice_rec::HOLD => finish_recording(app),
        _ => {}
    }
}

/// Stops recording; the plugin's `dictationRecord` action gets the file,
/// and its text comes back as `_voice` (`take_voice`).
fn finish_recording(app: &AppWindow) {
    let Some(rec) = VOICE.with(|v| v.borrow_mut().take()) else { return };
    let voice = app.global::<VoiceRec>();
    voice.set_recording(false);
    let action = COMPOSER_RECORD.with(|c| c.borrow().clone());
    if action.is_empty() {
        return rec.cancel();
    }
    voice.set_working(true);
    app.set_status("Working out what you said…".into());
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let result = rec.stop();
        let _ = weak.upgrade_in_event_loop(move |app| match result {
            Ok(path) => {
                let p = serde_json::Value::String(path.to_string_lossy().into_owned());
                plugins::with(|x| {
                    x.set_value("path", p);
                    x.action(&action);
                    x.set_value("path", serde_json::Value::Null);
                });
            }
            Err(e) => {
                app.global::<VoiceRec>().set_working(false);
                app.set_status(e.into());
            }
        });
    });
}

/// Schedules periodic live streaming preview snapshots while recording.
fn schedule_voice_stream_tick(weak: window::WeakApp, started: std::time::Instant) {
    slint::Timer::single_shot(Duration::from_secs(3), move || {
        let snap = VOICE.with(|v| {
            let r = v.borrow();
            let rec = r.as_ref()?;
            (rec.started == started).then(|| rec.snapshot_wav()).flatten()
        });
        let Some(path) = snap else {
            // If still the same recording (just too short yet), reschedule.
            let still = VOICE.with(|v| v.borrow().as_ref().is_some_and(|r| r.started == started));
            if still {
                schedule_voice_stream_tick(weak, started);
            }
            return;
        };
        if weak.upgrade().is_some() {
            let p = serde_json::Value::String(path.to_string_lossy().into_owned());
            plugins::with(|x| {
                x.set_value("path", p);
                x.action("voice_transcribe_partial");
                x.set_value("path", serde_json::Value::Null);
            });
            schedule_voice_stream_tick(weak, started);
        } else {
            let _ = std::fs::remove_file(path);
        }
    });
}

/// Checks for a newer Korupsi release, pre-downloads the platform installer in
/// the background before restart, and offers to open it when ready.
fn check_for_updates(app: &AppWindow) {
    app.set_status(format!("Checking for updates (current v{})…", updater::CURRENT_VERSION).into());
    let weak = app.as_weak();
    std::thread::spawn(move || match updater::check_latest() {
        Ok(None) => {
            let _ = weak.upgrade_in_event_loop(|app| {
                let msg = format!("Korupsi v{} is up to date.", updater::CURRENT_VERSION);
                app.set_status(msg.clone().into());
                a11y::announce(&msg);
            });
        }
        Ok(Some(rel)) => {
            let ver = rel.version.clone();
            let _ = weak.upgrade_in_event_loop(move |app| {
                app.set_status(format!("Downloading Korupsi v{ver} in the background…").into());
            });
            match updater::download_release(&rel) {
                Ok(path) => {
                    let ver = rel.version.clone();
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        let msg = format!("Korupsi v{ver} downloaded and ready to install.");
                        app.set_status(msg.clone().into());
                        a11y::announce(&msg);
                        let install_path = path.clone();
                        let weak_err = app.as_weak();
                        dialog::ask(
                            &app,
                            dialog::Level::Info,
                            "Update Ready",
                            &format!("Korupsi v{ver} has been downloaded to {}. Open the installer now?", path.display()),
                            &["Open Installer", "Later"],
                            move |choice| {
                                if choice == Some(0) {
                                    if let Err(e) = updater::open_downloaded(&install_path) {
                                        if let Some(app) = weak_err.upgrade() {
                                            dialog::tell(&app, dialog::Level::Warning, "Update", &e);
                                        }
                                    }
                                }
                            },
                        );
                    });
                }
                Err(e) => {
                    let url = rel.html_url.clone();
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        dialog::tell(&app, dialog::Level::Info, "Update Available", &format!("Korupsi v{} is available ({url}).\n\n{e}", rel.version));
                    });
                }
            }
        }
        Err(e) => {
            let _ = weak.upgrade_in_event_loop(move |app| {
                app.set_status(format!("Update check failed: {e}").into());
            });
        }
    });
}

/// Imports a VS Code `.json` color theme file and activates it immediately.
fn import_vscode_theme_dialog(app: &AppWindow) {
    let Some(path) = rfd::FileDialog::new()
        .set_title("Import VS Code Color Theme (.json)")
        .add_filter("VS Code Theme", &["json"])
        .pick_file()
    else {
        return;
    };
    match theme::import_vscode_file(&path) {
        Ok(info) => {
            theme::save(&info.id);
            apply_theme(app, Some(&info.id));
            let msg = format!("Imported and applied VS Code theme “{}”.", info.label);
            app.set_status(msg.clone().into());
            a11y::announce(&msg);
        }
        Err(e) => dialog::tell(app, dialog::Level::Warning, "Import VS Code Theme", &e),
    }
}

/// Global dictation trigger for ANY focused text field:
/// uses OS dictation when System engine is chosen, or toggles recording
/// (inserting into the focused field / clipboard if not in the composer).
fn dictate_anywhere(app: &AppWindow) {
    let record_action = COMPOSER_RECORD.with(|c| c.borrow().clone());
    if record_action.is_empty() {
        if dictation::SUPPORTED {
            dictation::start();
            app.set_status("System dictation started in the focused field".into());
        } else {
            app.set_status("Pick Local or Cloud voice in Settings ▸ General ▸ Voice".into());
        }
        return;
    }
    microphone(app, true);
}

/// A recording's text from the plugin (`_voice`, new `seq`): added to the
/// end of the draft, or shown live for streaming partial previews.
fn take_voice(app: &AppWindow) {
    let voice = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_voice").cloned()));
    let Some(voice) = voice else { return };
    let partial = voice["partial"].as_bool().unwrap_or(false);
    let seq = voice["seq"].as_u64().unwrap_or(0);
    if seq == 0 {
        return;
    }
    if partial {
        if app.global::<VoiceRec>().get_recording() {
            let preview = voice["text"].as_str().unwrap_or_default().trim();
            if !preview.is_empty() {
                let tail: String = preview.chars().rev().take(90).collect::<String>().chars().rev().collect();
                app.set_status(format!("Listening: {tail}…").into());
            }
        }
        return;
    }
    if VOICE_SEQ.with(|s| s.replace(seq)) == seq {
        return;
    }
    app.global::<VoiceRec>().set_working(false);
    if let Some(e) = voice["error"].as_str() {
        return dialog::tell(app, dialog::Level::Warning, "Voice", e);
    }
    let text = voice["text"].as_str().unwrap_or_default().trim().to_owned();
    if text.is_empty() {
        return app.set_status("Didn't hear anything".into());
    }
    // L4: If a non-composer field (Find bar, Settings, or Palette) is open,
    // insert into that field (and copy to clipboard) instead of the composer.
    let copy_to_clip = |s: &str| {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            let _ = cb.set_text(s.to_string());
        }
    };
    if app.get_find_open() {
        let cur = app.get_find_text().to_string();
        let sep = if cur.is_empty() || cur.ends_with(char::is_whitespace) { "" } else { " " };
        app.set_find_text(format!("{cur}{sep}{text}").into());
        copy_to_clip(&text);
        app.set_status("Dictated into Find box".into());
        a11y::announce("Dictated into Find box");
        return;
    }
    if app.get_settings_open() || app.get_palette_open() {
        copy_to_clip(&text);
        app.set_status(format!("Dictated (copied — press ⌘V to paste): {text}").into());
        a11y::announce("Dictation copied to clipboard");
        return;
    }
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    if id.is_empty() {
        copy_to_clip(&text);
        app.set_status(format!("Dictated (copied to clipboard): {text}").into());
        a11y::announce("Dictation copied to clipboard");
        return;
    }
    plugins::with(|p| {
        let draft = p.panel.as_ref().and_then(|x| x.values.get(&id)).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
        let sep = if draft.is_empty() || draft.ends_with(char::is_whitespace) { "" } else { " " };
        p.set_value(&id, serde_json::Value::String(format!("{draft}{sep}{text}")));
    });
    app.set_status("".into());
    slint::Timer::single_shot(Duration::ZERO, {
        let weak = app.as_weak();
        move || {
            if let Some(app) = weak.upgrade() {
                refresh_plugin_panel(&app);
            }
        }
    });
}

/// SnapShots: the window behind Korupsi (or one clicked), as
/// a picture and its text, attached to the message box. Taken on another
/// thread: reading a window's text can take seconds.
fn take_snapshot(app: &AppWindow, pick: bool) {
    let Some((image_action, file_action)) = COMPOSER_DROP.with(|c| c.borrow().clone()) else {
        return app.set_status("Open a chat to attach a SnapShot to".into());
    };
    app.set_status(if pick { "Click a window to take…".into() } else { "Taking a SnapShot of the last window…".into() });
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let result = if pick { snapshot::pick_window() } else { snapshot::last_window().map(Some) };
        let _ = weak.upgrade_in_event_loop(move |app| {
            let snap = match result {
                Ok(Some(snap)) => snap,
                Ok(None) => return app.set_status("".into()),
                Err(e) => return dialog::tell(&app, dialog::Level::Warning, "SnapShot", &e),
            };
            let mut sent = 0;
            for (path, action) in [(snap.image, &image_action), (snap.text, &file_action)] {
                let Some(path) = path.filter(|_| !action.is_empty()) else { continue };
                let p = serde_json::Value::String(path.to_string_lossy().into_owned());
                plugins::with(|x| {
                    x.set_value("path", p.clone());
                    x.set_value("paths", serde_json::Value::Array(vec![p]));
                    x.action(action);
                    x.set_value("path", serde_json::Value::Null);
                    x.set_value("paths", serde_json::Value::Null);
                });
                sent += 1;
            }
            refresh_plugin_panel(&app);
            let what = if sent == 2 { "picture and text" } else { "picture" };
            let status = match snap.note {
                Some(note) => format!("Attached a SnapShot of {} ({what}; {note})", snap.label),
                None => format!("Attached a SnapShot of {} ({what})", snap.label),
            };
            app.set_status(status.into());
        });
    });
}

/// A picker shortcut from the menu bar: "branch" opens the Vibe footer's
/// branch menu, the others the composer menu marked with that `shortcut`.
fn composer_key(app: &AppWindow, picker: &str) {
    let keys = app.global::<ComposerKeys>();
    if picker == "branch" {
        if app.get_vibe_branch().is_empty() {
            return app.set_status("This folder isn't on a git branch".into());
        }
        return keys.set_branch_tick(keys.get_branch_tick() + 1);
    }
    let Some(toggle) = COMPOSER_KEYS.with(|c| c.borrow().iter().find(|(k, _)| k.split_whitespace().any(|k| k == picker)).map(|(_, a)| a.clone())) else {
        return app.set_status(format!("This chat has no {picker} picker").into());
    };
    keys.set_menu_action(toggle.as_str().into());
    keys.set_menu_tick(keys.get_menu_tick() + 1);
}

/// ⌃Tab (`back`): the conversation used before this one; pressed again
/// soon after, the one before that, and so on (⌃⇧Tab: the other way).
fn switch_to_recent(app: &AppWindow, back: bool) {
    /// Presses this close together go further back.
    const IN_A_ROW: Duration = Duration::from_millis(1500);
    let Some(value) = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions").cloned())) else { return };
    let target = VIBE_RECENT.with(|r| {
        let mut r = r.borrow_mut();
        let (recent, start, depth, last) = &mut *r;
        if last.is_none_or(|t| t.elapsed() > IN_A_ROW) {
            *start = recent.clone();
            *depth = 0;
        }
        *last = Some(Instant::now());
        let n = start.len().max(1);
        *depth = if back { *depth + 1 } else { (*depth + n - 1) % n };
        vibe::recent_target(start, &value, *depth)
    });
    match target {
        Some(id) => plugins::with(|p| p.action(&format!("open_session:{id}"))),
        None => app.set_status("No other conversation used lately".into()),
    }
}

/// A text pasted into the composer this long goes as a file instead;
/// ⇧⌘V (Paste as Text) keeps it inline.
const LONG_PASTE: usize = 32 * 1024;

/// A long pasted text saved where the plugin reads it (the system's temp
/// folder, `korupsi-pasted`).
fn pasted_text(text: &str) -> Option<String> {
    let dir = std::env::temp_dir().join("korupsi-pasted");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("Pasted Text {stamp}.txt"));
    std::fs::write(&path, text).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// A pasted picture saved as a PNG the plugin reads (the system's temp
/// folder, `korupsi-pasted`).
fn pasted_png(image: &arboard::ImageData) -> Option<String> {
    let mut data = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut data, image.width as u32, image.height as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.write_header().ok()?.write_image_data(&image.bytes).ok()?;
    }
    let dir = std::env::temp_dir().join("korupsi-pasted");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("Pasted Image {stamp}.png"));
    std::fs::write(&path, data).ok()?;
    Some(path.to_string_lossy().into_owned())
}

window_local! {
    /// Where the chat body's rows sit and which are built (chat_list.rs).
    static CHAT: RefCell<chat_list::ChatList> = RefCell::new(chat_list::ChatList::new());
    /// Refcounted body rows (shared with `chat_log`'s cache so streaming
    /// updates don't deep-clone thousands of rows).
    static BODY_ROWS: RefCell<Vec<Rc<plugin_view::Row>>> = const { RefCell::new(Vec::new()) };
    /// The minimap ticks last set.
    static PROMPT_MARKS: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
    /// Fixed/recycled slot pool mapping logical rows to stable Slint model slots.
    static SLOT_POOL: RefCell<chat_list::SlotPool> = RefCell::new(chat_list::SlotPool::new());
    /// On-demand prewarm timer: runs only while rows around the viewport need
    /// warming, then stops completely (0% CPU idle).
    static PREWARM_TIMER: slint::Timer = slint::Timer::default();
    /// Each recycled slot's `y` top, beside the body's model.
    static BODY_TOPS: Rc<VecModel<f32>> = Rc::new(VecModel::default());
    /// The body's `onReachTop` / `onReachBottom` (a JSON window's pages).
    static REACH: RefCell<(String, String)> = RefCell::default();
    /// The shown conversation, and where the others were left.
    static CHAT_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
    static SCROLL_MEMORY: RefCell<scroll_memory::ScrollMemory> = RefCell::default();
    /// A conversation just shown: its place, once its rows are in.
    static PENDING_PLACE: RefCell<Option<(Option<scroll_memory::Place>, std::time::Instant)>> = const { RefCell::new(None) };
}

/// Starts the idle prewarm timer if more rows around the viewport remain to be
/// warmed; stops itself automatically once `prewarm_done()` is true.
fn ensure_prewarm(app: &AppWindow) {
    let need = CHAT.with(|c| !c.borrow().prewarm_done());
    if !need {
        PREWARM_TIMER.with(|t| t.stop());
        return;
    }
    let already_running = PREWARM_TIMER.with(|t| t.running());
    if already_running {
        return;
    }
    let weak = app.as_weak();
    PREWARM_TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), in_window!(move || {
            let (done, due) = CHAT.with(|c| {
                let c = c.borrow();
                (c.prewarm_done(), !c.scrolling() && c.len() > 0 && c.next_window() != c.window)
            });
            if done {
                PREWARM_TIMER.with(|t| t.stop());
                return;
            }
            if due {
                if let Some(app) = weak.upgrade() {
                    sync_body(&app, &[], false);
                }
            }
        }));
    });
}

/// The panel with `rows` as its chat (KORUPSI_BENCH=chat).
pub(crate) fn show_test_chat(app: &AppWindow, rows: Vec<plugin_view::Row>) {
    app.set_plugin_shown(true);
    let rows: Vec<Rc<plugin_view::Row>> = rows.into_iter().map(Rc::new).collect();
    let changed = CHAT.with(|c| c.borrow_mut().set_rows(&[], &rows, None, false));
    BODY_ROWS.with(|shown| *shown.borrow_mut() = rows);
    ensure_panel_models_bound(app);
    sync_body(app, &changed, true);
}

/// Vibe with a header like Makelar Code's (a row of chips, then its
/// divider) over the test chat (bench.rs, `KORUPSI_BENCH_VIBE`).
pub(crate) fn show_test_header(app: &AppWindow) {
    app.set_workspace_mode(1);
    let root = serde_json::json!({ "type": "vstack", "children": [
        { "type": "hstack", "props": { "spacing": 8.0, "padding": 8.0 }, "children": [
            { "type": "button", "props": { "title": "Claude Code", "action": "a", "chip": true } },
            { "type": "spacer" },
            { "type": "button", "props": { "title": "main", "action": "b", "chip": true } },
            { "type": "button", "props": { "title": "Settings", "action": "c", "chip": true } },
        ] },
        { "type": "divider" },
        { "type": "scroll", "children": [] },
    ] });
    let panes = plugin_view::panes(&root, &serde_json::Map::new(), &std::collections::HashSet::new(), true);
    eprintln!("test header: {} rows: {:?}", panes.header.len(), panes.header.iter().map(|r| r.kind).collect::<Vec<_>>());
    let rows: Vec<PRow> = panes.header.iter().map(prow).collect();
    app.set_plugin_header(ModelRc::new(VecModel::from(rows)));
}

/// The test chat's rows set again as they are, as a plugin update that
/// leaves the chat alone does (bench.rs).
pub(crate) fn refresh_test_chat(app: &AppWindow) {
    let rows = BODY_ROWS.with(|shown| shown.borrow().clone());
    let anchor = top_anchor(&rows, &rows);
    let changed = CHAT.with(|c| c.borrow_mut().set_rows(&rows, &rows, anchor, true));
    sync_body(app, &changed, anchor.is_some());
}

/// The test chat as `rows` now, as a live chat log update does
/// (`refresh_chat_log_only`): bench.rs's `KORUPSI_BENCH_GROW`.
pub(crate) fn update_test_chat(app: &AppWindow, rows: Vec<plugin_view::Row>) {
    app.set_plugin_shown(true);
    ensure_panel_models_bound(app);
    let rows: Vec<Rc<plugin_view::Row>> = rows.into_iter().map(Rc::new).collect();
    let (changed, moved) = BODY_ROWS.with(|shown| {
        let mut old = shown.borrow_mut();
        let anchor = top_anchor(&old, &rows);
        let changed = CHAT.with(|c| c.borrow_mut().set_rows(&old, &rows, anchor, true));
        *old = rows;
        (changed, anchor.is_some())
    });
    sync_body(app, &changed, moved);
}

/// The test chat's rows built and where it's scrolled.
pub(crate) fn test_chat_state() -> String {
    CHAT.with(|c| {
        let c = c.borrow();
        let slots = SLOT_POOL.with(|p| p.borrow().slot_count());
        format!("{} rows, built {:?} ({} / {} slots), y {:.0} of {:.0}, following {}", c.len(), c.window, c.window.len(), slots, c.y, c.total(), c.following)
    })
}

/// Where the chat body is in the window (bench.rs).
pub(crate) fn chat_body_rect() -> (f32, f32, f32, f32) {
    CHAT_SELECT.with(|s| s.borrow().body)
}

/// The scroll position, a row (`watch`, or the first one starting on
/// screen), and that row's top on screen (bench.rs).
pub(crate) fn test_chat_probe(watch: Option<usize>) -> (f32, usize, f32) {
    CHAT.with(|c| {
        let c = c.borrow();
        let tops = c.tops();
        let k = watch.unwrap_or_else(|| tops[..c.len()].partition_point(|&t| t < c.y));
        (c.y, k, tops[k] - c.y)
    })
}

/// How far the panel's body is scrolled (bench.rs).
pub(crate) fn test_chat_y() -> f32 {
    CHAT.with(|c| c.borrow().y)
}

thread_local! {
    static TEST_SCROLLER: Rc<slint::Timer> = Rc::new(slint::Timer::default());
}

/// The pointer at window `(x, y)` in a drag over the test chat (bench.rs,
/// `KORUPSI_BENCH_DRAG`): `press` true goes down there, false lets go,
/// None only moves it.
pub(crate) fn drag_test_chat(app: &AppWindow, (x, y): (f32, f32), press: Option<bool>) {
    use slint::winit_030::winit::{
        dpi::PhysicalPosition,
        event::{DeviceId, ElementState, MouseButton, WindowEvent},
    };
    let scale = app.window().scale_factor() as f64;
    let device_id = DeviceId::dummy();
    // Like Makelar's chat: it keeps to its end as rows come in.
    CHAT.with(|c| c.borrow_mut().stick = true);
    TEST_SCROLLER.with(|scroller| {
        chat_select_event(app, &WindowEvent::CursorMoved { device_id, position: PhysicalPosition::new(x as f64 * scale, y as f64 * scale) }, scroller);
        if let Some(down) = press {
            let state = if down { ElementState::Pressed } else { ElementState::Released };
            chat_select_event(app, &WindowEvent::MouseInput { device_id, state, button: MouseButton::Left }, scroller);
        }
    });
}

/// `text` quoted in the shown composer as the Quote button would (bench.rs).
pub(crate) fn quote_test(app: &AppWindow, text: &str) -> bool {
    let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
    !id.is_empty() && quote_into_composer(app, &id, text)
}

/// The selected rows (bench.rs).
pub(crate) fn test_chat_selection() -> (Option<(usize, usize)>, bool) {
    (CHAT_SELECT.with(|s| s.borrow().range), CHAT.with(|c| c.borrow().following))
}

/// Scrolls the test chat by `dy` as the user would; false at an end.
pub(crate) fn scroll_test_chat(app: &AppWindow, dy: f32) -> bool {
    let (y, end) = CHAT.with(|c| {
        let c = c.borrow();
        (c.y, (c.total() - c.h).max(0.0))
    });
    let to = (y + dy).clamp(0.0, end);
    app.set_plugin_scroll_to(to);
    app.set_plugin_scroll_rev(app.get_plugin_scroll_rev().wrapping_add(1));
    to != y && to > 0.0 && to < end
}

/// Body row `j`: knows its place, to report its height under it.
fn body_prow(row: &plugin_view::Row, j: usize) -> PRow {
    PRow { at: j as i32, ..prow(row) }
}

/// Empty parked slot (`at = -1`, hidden, releases text/items memory).
fn parked_prow() -> PRow {
    PRow { at: -1, ..Default::default() }
}

/// Reconciles the recycled slot pool with `next_window`: offscreen slots are
/// reused via `set_row_data` instead of `insert(0)` / `remove(0)` so visible
/// rows are never dirtied in Slint's repeater.
fn sync_body(app: &AppWindow, changed: &[bool], reset: bool) {
    let mut touched = false;
    BODY_ROWS.with(|shown| {
        PANEL_MODELS.with(|models| {
            CHAT.with(|chat| {
                SLOT_POOL.with(|pool| {
                    let rows = shown.borrow();
                    let model = &models[1];
                    let mut chat = chat.borrow_mut();
                    let mut pool = pool.borrow_mut();
                    let new = chat.next_window();
                    let has_changes = changed.iter().any(|&c| c);
                    if reset || new != chat.window || has_changes || model.row_count() != pool.slot_count() {
                        let diff = pool.sync(new.clone(), changed, reset);
                        if let Some(keep) = diff.truncate_to {
                            while model.row_count() > keep {
                                model.remove(model.row_count() - 1);
                            }
                            BODY_TOPS.with(|tops| {
                                while tops.row_count() > keep {
                                    tops.remove(tops.row_count() - 1);
                                }
                            });
                            touched = true;
                        }
                        let tops = chat.tops();
                        let n = chat.len();
                        for (slot, j) in diff.writes {
                            let row = body_prow(&rows[j], j);
                            let t = if j < n { tops[j] } else { 0.0 };
                            if slot < model.row_count() {
                                BODY_TOPS.with(|bt| {
                                    if slot < bt.row_count() && pool.update_top(slot, t) {
                                        bt.set_row_data(slot, t);
                                    }
                                });
                                model.set_row_data(slot, row);
                            } else {
                                debug_assert_eq!(slot, model.row_count());
                                BODY_TOPS.with(|bt| {
                                    while bt.row_count() < slot {
                                        bt.push(-10000.0);
                                    }
                                    bt.push(t);
                                });
                                pool.update_top(slot, t);
                                model.push(row);
                            }
                            touched = true;
                        }
                        for slot in diff.parks {
                            if slot < model.row_count() {
                                model.set_row_data(slot, parked_prow());
                                touched = true;
                            }
                        }
                        chat.window = new;
                    }
                })
            })
        })
    });
    if touched || reset || CHAT.with(|c| { let c = c.borrow(); c.scroll_request.is_some() || c.scroll_delta_dirty }) {
        place_body(app);
    }
    if touched || reset {
        remeasure_body(app);
    }
    ensure_prewarm(app);
}

window_local! {
    /// A re-measure of the built rows is on its way.
    static REMEASURE: Cell<bool> = const { Cell::new(false) };
}

/// Asks every built row for its height again, now and once its lazily
/// built parts (wrapped text, pictures) have settled. A row whose
/// `changed height` went unseen otherwise kept a stale height, and the
/// rows below drew over it until it was built again (scrolled away and
/// back). A burst of updates asks once; an unchanged height costs nothing.
fn remeasure_body(app: &AppWindow) {
    if REMEASURE.with(|r| r.replace(true)) {
        return;
    }
    let weak = app.as_weak();
    slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
        let Some(app) = weak.upgrade() else { return };
        app.set_plugin_measure_rev(app.get_plugin_measure_rev().wrapping_add(1));
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(200), in_window!(move || {
            REMEASURE.with(|r| r.set(false));
            if let Some(app) = weak.upgrade() {
                app.set_plugin_measure_rev(app.get_plugin_measure_rev().wrapping_add(1));
            }
        }));
    }));
}

/// Updates each active slot's `y` top (only slots whose top changed), the
/// content's height, and any pending scroll request.
fn place_body(app: &AppWindow) {
    CHAT.with(|chat| {
        SLOT_POOL.with(|pool| {
            let mut chat = chat.borrow_mut();
            let mut pool = pool.borrow_mut();
            let n = chat.len();
            let tops = chat.tops();
            let slot_count = pool.slot_count();
            BODY_TOPS.with(|model| {
                while model.row_count() < slot_count {
                    model.push(-10000.0);
                }
                while model.row_count() > slot_count {
                    model.remove(model.row_count() - 1);
                }
                let updates: Vec<(usize, f32)> = pool
                    .active_slots()
                    .filter(|&(_, j)| j < n)
                    .map(|(slot, j)| (slot, tops[j]))
                    .collect();
                for (slot, t) in updates {
                    if pool.update_top(slot, t) {
                        model.set_row_data(slot, t);
                    }
                }
            });
            let first = chat.window.start as i32;
            if app.get_plugin_body_first() != first {
                app.set_plugin_body_first(first);
            }
            let count = n as i32;
            if app.get_plugin_body_count() != count {
                app.set_plugin_body_count(count);
            }
            let total = chat.total();
            if (app.get_plugin_body_height() - total).abs() > 0.25 {
                app.set_plugin_body_height(total);
            }
            // The minimap's ticks: each prompt's place, 0–1.
            let marks: Vec<f32> = BODY_ROWS.with(|rows| {
                chat_list::ChatList::prompt_starts(&rows.borrow()).into_iter().filter_map(|k| tops.get(k).map(|t| (t / total.max(1.0)).clamp(0.0, 1.0))).collect()
            });
            PROMPT_MARKS.with(|last| {
                let mut last = last.borrow_mut();
                if *last != marks {
                    app.set_plugin_prompt_marks(ModelRc::new(VecModel::from(marks.clone())));
                    *last = marks;
                }
            });
            if app.get_plugin_following() != chat.following {
                app.set_plugin_following(chat.following);
            }
            if let Some(y) = chat.scroll_request.take() {
                chat.scroll_delta_dirty = false;
                app.set_plugin_scroll_to(y);
                app.set_plugin_scroll_delta(chat.scroll_delta_total);
                app.set_plugin_scroll_rev(app.get_plugin_scroll_rev().wrapping_add(1));
            } else if chat.scroll_delta_dirty {
                chat.scroll_delta_dirty = false;
                app.set_plugin_scroll_delta(chat.scroll_delta_total);
            }
            if app.get_plugin_view_y() != chat.y {
                app.set_plugin_view_y(chat.y);
            }
        })
    });
}

/// Older rows put above the old ones: `(a, k)`, old row `a` is now row
/// `k > a`, and the rows after it line up. `a` is the first old row that
/// came back as it was: the rows above it can change as more of their turn
/// loads ("Loading earlier messages…", a turn's steps folding together).
fn top_anchor(old: &[Rc<plugin_view::Row>], new: &[Rc<plugin_view::Row>]) -> Option<(usize, usize)> {
    let eq = |a: &Rc<plugin_view::Row>, b: &Rc<plugin_view::Row>| Rc::ptr_eq(a, b) || a == b;
    // Most updates (a reply streaming in) leave the top as it was.
    let same = old.len().min(new.len()).min(8);
    if same > 0 && old[..same].iter().zip(&new[..same]).all(|(a, b)| eq(a, b)) {
        return None;
    }
    (0..old.len().min(80)).find_map(|a| {
        let check = (old.len() - a).min(8);
        (a + 1..new.len())
            .find(|&k| new.len() - k >= check && new[k..k + check].iter().zip(&old[a..a + check]).all(|(x, y)| eq(x, y)))
            .map(|k| (a, k))
    })
}

window_local! {
    /// Every theme (built-ins, then plugins'), as View ▸ Color Theme lists them.
    static THEMES: RefCell<Vec<theme::ThemeInfo>> = const { RefCell::new(Vec::new()) };
    static THEME_ID: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Reads the themes of the installed and bundled plugins.
fn load_themes(app: &AppWindow) {
    let folders: Vec<PathBuf> = sidebar::plugins().0.iter().map(|p| p.info.folder.clone()).collect();
    let themes = theme::all(&folders);
    app.set_theme_labels(ModelRc::new(VecModel::from(themes.iter().map(|t| SharedString::from(t.label.as_str())).collect::<Vec<_>>())));
    THEMES.with(|t| *t.borrow_mut() = themes);
    let current = THEME_ID.with(|c| c.borrow().clone());
    apply_theme(app, Some(current.as_str()).filter(|c| !c.is_empty()));
}

/// The saved theme id that follows the system's light or dark setting.
const SYSTEM_THEME: &str = "system";

/// Uses theme `id` (Default Dark when it's unknown or gone; System: Default
/// Light or Dark, as the system is).
fn apply_theme(app: &AppWindow, id: Option<&str>) {
    let id = match id {
        Some(SYSTEM_THEME) => Some(if app.get_system_dark() { "default-dark" } else { "default-light" }),
        other => other,
    };
    let (index, p, theme_id, theme_label) = THEMES.with(|t| {
        let t = t.borrow();
        let index = id.and_then(|id| t.iter().position(|x| x.id == id)).unwrap_or(0);
        let info = t.get(index);
        (
            index,
            info.map_or(theme::DEFAULT_DARK, |x| x.palette.clone()),
            info.map_or_else(|| "default-dark".into(), |x| x.id.clone()),
            info.map_or_else(|| "Default Dark".into(), |x| x.label.clone()),
        )
    });
    THEME_ID.with(|c| *c.borrow_mut() = theme_id.clone());
    let c = |r: render::Rgba| Color::from_argb_u8(r.3, r.0, r.1, r.2);
    let g = app.global::<Theme>();
    g.set_canvas(c(p.canvas));
    g.set_sidebar(c(p.sidebar));
    g.set_border(c(p.border));
    g.set_text(c(p.text));
    g.set_dim(c(p.secondary));
    g.set_accent(c(p.accent));
    g.set_selection(c(render::Rgba(p.accent.0, p.accent.1, p.accent.2, 0x33)));
    g.set_input(c(p.input));
    g.set_success(c(p.success));
    g.set_ink(c(p.ink(0xff)));
    let s = p.shape;
    g.set_round(s.radius);
    g.set_line(s.border_width);
    g.set_outline(s.button_border);
    g.set_shadow_x(s.shadow_x);
    g.set_shadow_y(s.shadow_y);
    g.set_shadow_color(c(s.shadow_color));
    g.set_button_weight(s.button_weight);
    app.set_theme_index(index as i32);
    set_menu_icons(app, p.accent);
    let _ = tint_title_bar(app, p.canvas);
    phone().set_theme(p.to_phone_theme_json(&theme_id, &theme_label));
    theme::set_current(p);
    // The terminal's colors come from the theme too.
    refresh_terminal(app);
}

/// macOS: the title bar in the theme's canvas color (transparent over the
/// window's background, set to it), light or dark text as the theme is, so
/// a light theme has no dark bar on top (as the macOS app).
#[cfg(target_os = "macos")]
fn tint_title_bar(app: &AppWindow, canvas: render::Rgba) -> bool {
    use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSView};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    let dark = (canvas.0 as u32 * 299 + canvas.1 as u32 * 587 + canvas.2 as u32 * 114) / 1000 < 128;
    app.window().with_winit_window(|w| {
        let Ok(handle) = w.window_handle() else { return false };
        let RawWindowHandle::AppKit(h) = handle.as_raw() else { return false };
        // SAFETY: winit's handle is the window's content NSView, alive while
        // the winit window is (this runs on the main thread, inside it).
        let view: &NSView = unsafe { h.ns_view.cast().as_ref() };
        let Some(window) = view.window() else { return false };
        let f = |c: u8| c as f64 / 255.0;
        unsafe {
            window.setTitlebarAppearsTransparent(true);
            window.setBackgroundColor(Some(&NSColor::colorWithSRGBRed_green_blue_alpha(f(canvas.0), f(canvas.1), f(canvas.2), 1.0)));
            let name = if dark { NSAppearanceNameDarkAqua } else { NSAppearanceNameAqua };
            window.setAppearance(NSAppearance::appearanceNamed(name).as_deref());
        }
        true
    })
    .unwrap_or(false)
}

/// Windows and Linux: the title bar light or dark as the theme is (winit's
/// theme: Windows' dark title bar, the decorations winit draws on Wayland,
/// GTK's variant on X11), and on Windows 11 in the theme's canvas color, as
/// on macOS. The System theme leaves light or dark to the system, so the
/// system's changes keep coming.
#[cfg(not(target_os = "macos"))]
fn tint_title_bar(app: &AppWindow, canvas: render::Rgba) -> bool {
    use slint::winit_030::{winit::window::Theme as WinitTheme, WinitWindowAccessor};
    let dark = (canvas.0 as u32 * 299 + canvas.1 as u32 * 587 + canvas.2 as u32 * 114) / 1000 < 128;
    let follows_system = theme::saved().as_deref() == Some(SYSTEM_THEME);
    app.window()
        .with_winit_window(|w| {
            w.set_theme(if follows_system { None } else { Some(if dark { WinitTheme::Dark } else { WinitTheme::Light }) });
            #[cfg(windows)]
            caption_color(w, canvas, dark);
            true
        })
        .unwrap_or(false)
}

/// Windows 11's title bar in `canvas` (DWMWA_CAPTION_COLOR), its text
/// white or black; older Windows says no and keeps its own.
#[cfg(windows)]
fn caption_color(w: &slint::winit_030::winit::window::Window, canvas: render::Rgba, dark: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR};
    let Ok(handle) = w.window_handle() else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // COLORREF is 0x00BBGGRR.
    let caption: u32 = canvas.0 as u32 | (canvas.1 as u32) << 8 | (canvas.2 as u32) << 16;
    let text: u32 = if dark { 0x00ff_ffff } else { 0 };
    // SAFETY: the window's own handle, alive while winit's window is; each
    // attribute is a 4-byte COLORREF.
    unsafe {
        DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR as u32, (&caption as *const u32).cast(), 4);
        DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR as u32, (&text as *const u32).cast(), 4);
    }
}

/// Redraws the right-click menus' icons in the theme's accent.
fn set_menu_icons(app: &AppWindow, accent: render::Rgba) {
    let color = format!("#{:02x}{:02x}{:02x}", accent.0, accent.1, accent.2);
    let icons = app.global::<MenuIcons>();
    let icon = |svg: &str| slint::Image::load_from_svg_data(svg.replace("#6fdc5c", &color).as_bytes()).unwrap_or_default();
    icons.set_hash(icon(include_str!("../ui/icons/menu/hash.svg")));
    icons.set_copy(icon(include_str!("../ui/icons/menu/copy.svg")));
    icons.set_reset(icon(include_str!("../ui/icons/menu/reset.svg")));
    icons.set_branch(icon(include_str!("../ui/icons/menu/branch.svg")));
    icons.set_tag(icon(include_str!("../ui/icons/menu/tag.svg")));
    icons.set_checkout(icon(include_str!("../ui/icons/menu/checkout.svg")));
    icons.set_cherry_pick(icon(include_str!("../ui/icons/menu/cherry-pick.svg")));
    icons.set_revert(icon(include_str!("../ui/icons/menu/revert.svg")));
    icons.set_merge(icon(include_str!("../ui/icons/menu/merge.svg")));
    icons.set_square_pen(icon(include_str!("../ui/icons/menu/square-pen.svg")));
    icons.set_folder_open(icon(include_str!("../ui/icons/menu/folder-open.svg")));
    icons.set_folder_plus(icon(include_str!("../ui/icons/menu/folder-plus.svg")));
    icons.set_trash(icon(include_str!("../ui/icons/menu/trash.svg")));
    icons.set_pin(icon(include_str!("../ui/icons/menu/pin.svg")));
    icons.set_pin_off(icon(include_str!("../ui/icons/menu/pin-off.svg")));
    icons.set_crown(icon(include_str!("../ui/icons/menu/crown.svg")));
    icons.set_bell_dot(icon(include_str!("../ui/icons/menu/bell-dot.svg")));
    icons.set_check_check(icon(include_str!("../ui/icons/menu/check-check.svg")));
    icons.set_pencil(icon(include_str!("../ui/icons/menu/pencil.svg")));
    icons.set_pause(icon(include_str!("../ui/icons/menu/pause.svg")));
    icons.set_play(icon(include_str!("../ui/icons/menu/play.svg")));
    icons.set_upload(icon(include_str!("../ui/icons/menu/upload.svg")));
    icons.set_clipboard_copy(icon(include_str!("../ui/icons/menu/clipboard-copy.svg")));
    icons.set_archive(icon(include_str!("../ui/icons/menu/archive.svg")));
    icons.set_archive_restore(icon(include_str!("../ui/icons/menu/archive-restore.svg")));
    icons.set_message_square(icon(include_str!("../ui/icons/menu/message-square.svg")));
}

/// File ▸ Save As…, also Save for a file that has no path yet.
fn save_as(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (start, name) = {
        let s = state.borrow();
        let e = s.editor();
        if e.id.is_none() {
            return;
        }
        let dir = e.path.as_ref().and_then(|p| p.parent()).map_or_else(|| s.root.clone(), PathBuf::from);
        let name = e.path.as_ref().and_then(|p| p.file_name()).map_or_else(|| "Untitled.txt".into(), |n| n.to_string_lossy().into_owned());
        (dir, name)
    };
    let Some(path) = rfd::FileDialog::new().set_title("Save As").set_directory(start).set_file_name(name).save_file() else { return };
    let mut s = state.borrow_mut();
    let grammar = s.languages.for_path(&path);
    s.status = match s.editor_mut().save_as(&path, grammar) {
        Ok(()) => format!("Saved as {}", path.display()),
        Err(e) => format!("Save failed: {e}"),
    };
    refresh_files(app, &s);
    app.set_selected_path(path.to_string_lossy().as_ref().into());
    refresh_editor(app, &s);
}

/// Opens a web or mail link in its app (`open`, `xdg-open`; on Windows not
/// through `cmd /C start`, which would run what follows an `&` in it).
fn open_url(url: &str) {
    korupsi_plugin_sdk::sys::open_url(url);
}

/// One explorer action (right-click menu or header button) on `path`
/// ("" = the open folder).
fn explorer_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, path: &str, is_dir: bool) {
    let mut s = state.borrow_mut();
    let path = if path.is_empty() { s.root.clone() } else { PathBuf::from(path) };
    // New items go in the folder clicked, or next to the file clicked.
    let folder = if is_dir { path.clone() } else { path.parent().map_or_else(|| s.root.clone(), PathBuf::from) };
    let shown = |p: &std::path::Path, s: &State| {
        let rel = sidebar::relative(&s.root, p);
        if rel.is_empty() { s.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() } else { rel }
    };
    match action {
        "new-file" | "new-folder" => {
            let is_dir = action == "new-folder";
            let label = format!("New {} in {}", if is_dir { "folder" } else { "file" }, shown(&folder, &s));
            s.prompt = Some(Prompt::New { parent: folder, is_dir });
            app.set_explorer_prompt(label.into());
            app.set_explorer_prompt_text(SharedString::new());
            app.invoke_focus_explorer_prompt();
        }
        "rename" if path != s.root => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            app.set_explorer_prompt(format!("Rename {}", shown(&path, &s)).into());
            app.set_explorer_prompt_text(name.into());
            s.prompt = Some(Prompt::Rename(path));
            app.invoke_focus_explorer_prompt();
        }
        "trash" if path != s.root => {
            drop(s);
            confirm_trash(app, state, path);
        }
        "copy-name" | "copy-path" | "copy-relative" => {
            let text = match action {
                "copy-name" => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                "copy-path" => path.to_string_lossy().into_owned(),
                _ => sidebar::relative(&s.root, &path),
            };
            if let Some(cb) = s.clipboard.as_mut() {
                let _ = cb.set_text(text);
            }
        }
        "reveal" => reveal(&path),
        a if a.starts_with(open_in::ACTION) => open_in_editor(app, &a[open_in::ACTION.len()..], &path, None),
        "collapse" => {
            s.tree.collapse_all();
            refresh_files(app, &s);
        }
        "refresh" => refresh_files(app, &s),
        _ => {}
    }
}

window_local! {
    /// Show Git Output: what the Source Control commands did.
    static GIT_LOG: RefCell<git_menu::Log> = const { RefCell::new(git_menu::Log::new()) };
}

// ── Run and Debug (debug.rs) ────────────────────────────────────────────

struct Debugger {
    /// The workspace the breakpoints are for.
    root: Option<PathBuf>,
    breakpoints: korupsi_dap::breakpoints::Breakpoints,
    session: Option<std::sync::Arc<debug::Session>>,
    /// The configuration last started (Start Debugging uses it again).
    last: Option<(String, bool)>,
    seen: u64,
    restart: bool,
}

window_local! {
    static DEBUGGER: RefCell<Debugger> = RefCell::new(Debugger {
        root: None,
        breakpoints: korupsi_dap::breakpoints::Breakpoints::open(None),
        session: None,
        last: None,
        seen: u64::MAX,
        restart: false,
    });
}

/// The debugger for `root`: its breakpoints are read the first time (and
/// kept per workspace in the settings folder).
fn with_debugger<T>(root: &std::path::Path, f: impl FnOnce(&mut Debugger) -> T) -> T {
    DEBUGGER.with(|d| {
        let mut d = d.borrow_mut();
        if d.root.as_deref() != Some(root) {
            let file = recent::settings_dir().map(|dir| korupsi_dap::breakpoints::Breakpoints::storage_path(&dir, &root.to_string_lossy()));
            d.breakpoints = korupsi_dap::breakpoints::Breakpoints::open(file);
            d.root = Some(root.to_path_buf());
            d.last = None;
        }
        f(&mut d)
    })
}

/// A running session (not one that ended).
fn live_session() -> Option<std::sync::Arc<debug::Session>> {
    DEBUGGER.with(|d| d.borrow().session.clone()).filter(|s| s.snapshot().phase != debug::Phase::Ended)
}

/// The `setBreakpoints` arguments for `path` and our ids, in the same order.
fn breakpoint_request(bps: &korupsi_dap::breakpoints::Breakpoints, path: &str) -> (serde_json::Value, Vec<String>) {
    let ids = bps.in_file(path).values().filter(|b| b.is_enabled).map(|b| b.id.clone()).collect();
    (bps.dap_arguments(path), ids)
}

/// The breakpoints of the active file (0-based line, placed) and the line
/// the debugger stopped on there; and edits' line moves applied to the
/// breakpoints first.
fn debug_marks(s: &State) -> (Vec<(usize, bool)>, Option<usize>) {
    let session = live_session();
    with_debugger(&s.root, |d| {
        for e in s.all_editors() {
            let Some(path) = e.path.as_ref().map(|p| p.to_string_lossy().into_owned()) else { continue };
            let edits: Vec<_> = e.line_edits.borrow_mut().drain(..).collect();
            if edits.is_empty() {
                continue;
            }
            for (line, delta, at_start) in edits {
                d.breakpoints.shift(&path, line as u32 + 1, delta as i64, at_start);
            }
            if let Some(session) = &session {
                let (args, ids) = breakpoint_request(&d.breakpoints, &path);
                session.update_breakpoints(args, ids);
            }
        }
        let Some(path) = s.editor().path.as_ref().map(|p| p.to_string_lossy().into_owned()) else { return (Vec::new(), None) };
        let marks = d
            .breakpoints
            .in_file(&path)
            .values()
            .map(|b| (b.line.saturating_sub(1) as usize, session.is_none() || d.breakpoints.status(&b.id).is_some_and(|st| st.verified)))
            .collect();
        let stopped = session
            .and_then(|s| s.snapshot().at)
            .filter(|(p, _)| std::path::Path::new(p) == std::path::Path::new(&path))
            .map(|(_, l)| l.saturating_sub(1) as usize);
        (marks, stopped)
    })
}

/// Toggle Breakpoint (⌘\, a click on a line number) on `line` (0-based) of
/// the active file; a running session gets the file's new list.
fn toggle_breakpoint(app: &AppWindow, state: &Rc<RefCell<State>>, line: usize) {
    let (root, path) = {
        let s = state.borrow();
        (s.root.clone(), s.editor().path.clone())
    };
    let Some(path) = path.map(|p| p.to_string_lossy().into_owned()) else {
        app.set_status("Save the file to set breakpoints in it".into());
        return;
    };
    with_debugger(&root, |d| {
        d.breakpoints.toggle(&path, line as u32 + 1);
        // (Inside `with_debugger`: the session from `d`, not `live_session`.)
        if let Some(session) = d.session.clone().filter(|s| s.snapshot().phase != debug::Phase::Ended) {
            let (args, ids) = breakpoint_request(&d.breakpoints, &path);
            session.update_breakpoints(args, ids);
        }
    });
    refresh_debug_view(app, state);
    refresh_editor(app, &state.borrow());
}

/// Start Debugging / Run Without Debugging from the menu: the last
/// configuration, the only one, or a pick of them.
fn start_debugging_default(app: &AppWindow, state: &Rc<RefCell<State>>, no_debug: bool) {
    let root = state.borrow().root.clone();
    let (names, file) = sidebar::launch_configurations(&root);
    if let Some((name, _)) = with_debugger(&root, |d| d.last.clone()).filter(|(n, _)| names.contains(n)) {
        return start_debugging(app, state, &name, no_debug);
    }
    match names.as_slice() {
        [] if file.is_none() => {
            app.set_status("No launch.json: Run ▸ Open 'launch.json' makes one".into());
            app.set_sidebar_mode(3);
            refresh_debug(app, &root);
        }
        [] => app.set_status("launch.json has no configurations (or an error)".into()),
        [one] => start_debugging(app, state, one, no_debug),
        many => {
            let picks = many
                .iter()
                .map(|n| palette::Command { category: "", title: n.clone(), shortcut: None, action: palette::Action::Debug(n.clone(), no_debug) })
                .collect();
            state.borrow_mut().palette_picker = Some(picks);
            app.set_palette_placeholder(if no_debug { "Run Without Debugging: pick a configuration" } else { "Start Debugging: pick a configuration" }.into());
            app.invoke_open_palette(SharedString::new());
        }
    }
}

/// Starts configuration `name` (stopping a session that runs).
fn start_debugging(app: &AppWindow, state: &Rc<RefCell<State>>, name: &str, no_debug: bool) {
    let (root, active) = {
        let s = state.borrow();
        (s.root.clone(), s.editor().path.clone())
    };
    with_debugger(&root, |d| d.last = Some((name.to_owned(), no_debug)));
    match debug::prepare(&root, name, active.as_deref(), no_debug) {
        debug::Prepared::Notice(text) => {
            app.set_status(text.lines().next().unwrap_or_default().into());
            app.set_sidebar_mode(3);
            refresh_debug(app, &root);
        }
        debug::Prepared::Terminal { command } => {
            if command.is_empty() {
                app.set_status(format!("“{name}” has nothing to run").into());
            } else {
                run_in_terminal(app, root.clone(), &command);
                app.set_status(format!("Running “{name}” in the terminal").into());
            }
        }
        debug::Prepared::Debug(plan) => {
            let trust = recent::settings_dir().map(|dir| korupsi_dap::launch::AdapterTrust::new(dir.join("debug-adapter-trust.json")));
            let workspace = root.to_string_lossy().into_owned();
            let untrusted = plan.definition.clone().filter(|def| !trust.as_ref().is_some_and(|t| t.is_trusted(&workspace, &plan.kind, def)));
            match untrusted {
                None => launch_session(app, state, *plan),
                Some(def) => {
                    // launch.json can name any program as the adapter: ask once per command.
                    let text = format!("This workspace's launch.json runs “{}” to debug “{}”. Only allow it if you trust this folder.", def.command_line(), plan.kind);
                    let (kind, plan) = (plan.kind.clone(), std::cell::RefCell::new(Some(*plan)));
                    confirm_then(app, state, ("Run Debug Adapter?", &text, "Run"), move |app, state| {
                        if let Some(t) = &trust {
                            let _ = t.trust(&workspace, &kind, &def);
                        }
                        if let Some(plan) = plan.borrow_mut().take() {
                            launch_session(app, state, plan);
                        }
                    });
                }
            }
        }
    }
}

fn launch_session(app: &AppWindow, state: &Rc<RefCell<State>>, plan: debug::Plan) {
    let root = state.borrow().root.clone();
    let session = with_debugger(&root, |d| {
        if let Some(old) = d.session.take() {
            old.stop_soon();
        }
        d.breakpoints.clear_statuses();
        let paths: Vec<String> = d.breakpoints.paths().into_iter().map(str::to_owned).collect();
        let requests = paths.iter().map(|p| breakpoint_request(&d.breakpoints, p)).collect();
        let filters = d.breakpoints.exception_filters.iter().cloned().collect();
        let session = debug::Session::start(plan, requests, filters);
        d.session = Some(session.clone());
        d.seen = u64::MAX;
        session
    });
    session.note(&format!("Starting “{}”…\n", session.name), 2);
    app.set_sidebar_shown(true);
    app.set_sidebar_mode(3);
    refresh_debug(app, &root);
    refresh_debug_view(app, state);
}

/// The Run and Debug view's buttons and rows.
fn debug_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, arg: &str) {
    let root = state.borrow().root.clone();
    let session = DEBUGGER.with(|d| d.borrow().session.clone());
    match action {
        "start" => return start_debugging(app, state, arg, false),
        "continue" | "next" | "stepIn" | "stepOut" => {
            let command = match action {
                "continue" => "continue",
                "next" => "next",
                "stepIn" => "stepIn",
                _ => "stepOut",
            };
            if let Some(s) = live_session() {
                s.resume(command);
            }
        }
        "pause" => {
            if let Some(s) = live_session() {
                s.pause();
            }
        }
        "stop" => {
            if let Some(s) = live_session() {
                s.stop_soon();
            }
        }
        "restart" => match live_session() {
            Some(s) => {
                with_debugger(&root, |d| d.restart = true);
                s.stop_soon();
            }
            None => {
                if let Some((name, no_debug)) = with_debugger(&root, |d| d.last.clone()) {
                    return start_debugging(app, state, &name, no_debug);
                }
            }
        },
        "frame" => {
            if let (Some(s), Ok(id)) = (session, arg.parse()) {
                s.select_frame(id);
            }
        }
        "var" => {
            if let Some(s) = session {
                s.toggle_variable(arg);
            }
        }
        "evaluate" if !arg.trim().is_empty() => {
            if let Some(s) = live_session() {
                s.evaluate(arg.trim().to_owned());
            }
        }
        "open-breakpoint" | "remove-breakpoint" => {
            let found = with_debugger(&root, |d| d.breakpoints.all().iter().find(|b| b.id == arg).map(|b| (b.path.clone(), b.line)));
            let Some((path, line)) = found else { return };
            if action == "open-breakpoint" {
                return open_location(app, state, std::path::Path::new(&path), line.saturating_sub(1) as usize, 0, 0);
            }
            with_debugger(&root, |d| {
                d.breakpoints.remove(arg);
                if let Some(s) = d.session.clone().filter(|s| s.snapshot().phase != debug::Phase::Ended) {
                    let (args, ids) = breakpoint_request(&d.breakpoints, &path);
                    s.update_breakpoints(args, ids);
                }
            });
            refresh_editor(app, &state.borrow());
        }
        _ => {}
    }
    refresh_debug_view(app, state);
}

/// Runs on a timer: what a session reported since (a stop shows its line;
/// the adapter's breakpoint places; a program to run in the terminal).
fn debug_tick(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let Some(session) = DEBUGGER.with(|d| d.borrow().session.clone()) else { return };
    let version = session.version();
    if DEBUGGER.with(|d| d.borrow().seen) == version || state.try_borrow_mut().is_err() {
        return;
    }
    let root = state.borrow().root.clone();
    for request in session.take_terminal_requests() {
        match debug::terminal_command(&request["arguments"]) {
            Some(command) => {
                run_in_terminal(app, root.clone(), &command);
                session.respond(&request, true, None);
            }
            None => session.respond(&request, false, Some("Nothing to run")),
        }
    }
    with_debugger(&root, |d| {
        for (id, _, verified, line) in session.take_statuses() {
            d.breakpoints.set_status(&id, korupsi_dap::breakpoints::Status { verified, message: None });
            if let Some(line) = line.filter(|_| verified) {
                d.breakpoints.move_verified(&id, line);
            }
        }
    });
    if let Some((path, line)) = session.take_reveal() {
        let path = PathBuf::from(path);
        if path.is_file() {
            open_location(app, state, &path, line.saturating_sub(1) as usize, 0, 0);
        }
    }
    let ended = session.snapshot().phase == debug::Phase::Ended;
    let restart = ended && with_debugger(&root, |d| std::mem::take(&mut d.restart));
    refresh_debug_view(app, state);
    refresh_editor(app, &state.borrow());
    if restart {
        if let Some((name, no_debug)) = with_debugger(&root, |d| d.last.clone()) {
            start_debugging(app, state, &name, no_debug);
        }
    }
}

/// Puts the session (or none) and the breakpoints in the view.
fn refresh_debug_view(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let root = state.borrow().root.clone();
    let row = |key: String, text: String, detail: String, depth: usize, kind: i32, selected: bool| DbgRow { key: key.into(), text: text.into(), detail: detail.into(), depth: depth as i32, kind, selected };
    let (session, bps) = with_debugger(&root, |d| {
        d.seen = d.session.as_ref().map_or(u64::MAX, |s| s.version());
        let live = d.session.as_ref().is_some_and(|s| s.snapshot().phase != debug::Phase::Ended);
        let bps: Vec<DbgRow> = d
            .breakpoints
            .all()
            .iter()
            .map(|b| {
                let placed = !live || d.breakpoints.status(&b.id).is_some_and(|st| st.verified);
                let name = std::path::Path::new(&b.path).strip_prefix(&root).map_or(b.path.clone(), |p| p.to_string_lossy().into_owned());
                row(b.id.clone(), format!("{name}:{}", b.line), String::new(), 0, placed as i32, false)
            })
            .collect();
        (d.session.clone(), bps)
    });
    app.set_dbg_breakpoints(ModelRc::new(VecModel::from(bps)));
    let Some(session) = session else {
        app.set_dbg_active(false);
        app.set_dbg_stopped(false);
        return;
    };
    let snap = session.snapshot();
    let phase = match snap.phase {
        debug::Phase::Building => "Building…".to_owned(),
        debug::Phase::Starting => "Starting…".to_owned(),
        debug::Phase::Running => "Running".to_owned(),
        debug::Phase::Stopped => format!("Paused on {}", if snap.reason.is_empty() { "a stop" } else { &snap.reason }),
        debug::Phase::Ended => "Ended".to_owned(),
    };
    app.set_dbg_title(format!("{} — {phase}", snap.name).into());
    app.set_dbg_active(snap.phase != debug::Phase::Ended);
    app.set_dbg_stopped(snap.phase == debug::Phase::Stopped);
    let frames: Vec<DbgRow> = snap
        .frames
        .iter()
        .map(|f| {
            let place = f.path.as_deref().map(|p| format!("{}:{}", std::path::Path::new(p).file_name().map_or(p.into(), |n| n.to_string_lossy()), f.line)).unwrap_or_default();
            row(f.id.to_string(), f.name.clone(), place, 0, 0, Some(f.id) == snap.frame)
        })
        .collect();
    app.set_dbg_frames(ModelRc::new(VecModel::from(frames)));
    let vars: Vec<DbgRow> = snap
        .variables
        .iter()
        .map(|v| row(v.key.clone(), v.name.clone(), v.value.clone(), v.depth, if !v.expandable { 0 } else if v.expanded { 2 } else { 1 }, false))
        .collect();
    app.set_dbg_vars(ModelRc::new(VecModel::from(vars)));
    // The console's last lines, one row per line of text.
    let mut lines: Vec<DbgRow> = Vec::new();
    for (text, kind) in snap.console.iter().rev() {
        for l in text.trim_end_matches('\n').rsplit('\n') {
            lines.push(row(String::new(), l.to_owned(), String::new(), 0, *kind as i32, false));
        }
        if lines.len() > 400 {
            break;
        }
    }
    lines.reverse();
    app.set_dbg_console(ModelRc::new(VecModel::from(lines)));
}

/// Types `command` into a new terminal tab (and shows the terminal).
fn run_in_terminal(app: &AppWindow, cwd: PathBuf, command: &str) {
    new_terminal(app, cwd);
    if let Some(id) = active_terminal() {
        editor_core::terminal::write(id, format!("{command}\r").as_bytes());
    }
}

/// Run ▸ Open 'launch.json' / 'tasks.json': the workspace's, or a new one
/// in .vscode/ to fill in.
fn open_debug_json(app: &AppWindow, state: &Rc<RefCell<State>>, launch: bool) {
    let root = state.borrow().root.clone();
    let existing = if launch { debug::launch_file(&root) } else { debug::tasks_file(&root) };
    let path = match existing {
        Some(p) => p,
        None => {
            let path = root.join(".vscode").join(if launch { "launch.json" } else { "tasks.json" });
            let template = if launch {
                "{\n  \"version\": \"0.2.0\",\n  \"configurations\": [\n    {\n      \"name\": \"Debug\",\n      \"type\": \"lldb\",\n      \"request\": \"launch\",\n      \"program\": \"${workspaceFolder}/target/debug/${workspaceFolderBasename}\",\n      \"preLaunchTask\": \"build\"\n    }\n  ]\n}\n"
            } else {
                "{\n  \"version\": \"2.0.0\",\n  \"tasks\": [\n    { \"label\": \"build\", \"command\": \"cargo\", \"args\": [\"build\"] }\n  ]\n}\n"
            };
            if let Err(e) = std::fs::create_dir_all(root.join(".vscode")).and_then(|()| std::fs::write(&path, template)) {
                app.set_status(format!("Can't make {}: {e}", path.display()).into());
                return;
            }
            path
        }
    };
    open_location(app, state, &path, 0, 0, 0);
    refresh_debug(app, &root);
}

window_local! {
    /// Each Jump to Definition gets a number; a newer one drops the older
    /// one's results (and cancels its workspace scan).
    static JUMP: RefCell<(u64, Option<std::sync::Arc<std::sync::atomic::AtomicBool>>)> = const { RefCell::new((0, None)) };
}

/// Jump to Definition (⌃⌘J / F12, ⌘-click): the core looks up the word at
/// the caret (this file first, then the workspace, by the language's
/// rules) off the main thread. One result opens; several are offered in
/// the palette. Go Back returns to where the jump started.
fn jump_to_definition(app: &AppWindow, state: &Rc<RefCell<State>>) {
    navigate::definition(app, state, "textDocument/definition");
}

/// Jump to Definition by the language's rules (no language server, or it
/// found nothing).
fn regex_definition(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (id, offset, root) = {
        let s = state.borrow();
        let e = s.editor();
        let Some(id) = e.id else { return };
        (id, e.caret_utf16(), s.root.clone())
    };
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token = JUMP.with(|j| {
        let mut j = j.borrow_mut();
        if let Some(old) = j.1.replace(cancel.clone()) {
            old.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        j.0 += 1;
        j.0
    });
    app.set_status("Looking for the definition…".into());
    let (weak, state) = (app.as_weak(), state.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(editor_core::syntax::find_definitions(id, offset, Some(&root), &cancel));
    });
    // The results come back on the event loop (State isn't Send).
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), in_window!(move || {
        let Ok(found) = rx.try_recv() else { return };
        keep.stop();
        let Some(app) = weak.upgrade() else { return };
        if JUMP.with(|j| j.borrow().0) != token {
            return;
        }
        show_definitions(&app, &state, found);
    }));
}

fn show_definitions(app: &AppWindow, state: &Rc<RefCell<State>>, found: Vec<editor_core::syntax::Location>) {
    let found: Vec<_> = found.into_iter().filter(|l| l.kind != "import" || !l.path.is_empty()).collect();
    match found.as_slice() {
        [] => app.set_status("No definition found".into()),
        [one] => open_location(app, state, std::path::Path::new(&one.path), one.line, one.character, one.length),
        many => {
            let root = state.borrow().root.clone();
            let picks = many
                .iter()
                .map(|l| {
                    let rel = std::path::Path::new(&l.path).strip_prefix(&root).map_or(l.path.clone(), |p| p.to_string_lossy().into_owned());
                    palette::Command {
                        category: "",
                        title: format!("{}  —  {rel}:{}  ({})", l.preview, l.line + 1, l.kind),
                        shortcut: None,
                        action: palette::Action::OpenLocation(PathBuf::from(&l.path), l.line, l.character, l.length),
                    }
                })
                .collect();
            state.borrow_mut().palette_picker = Some(picks);
            app.set_palette_placeholder(format!("{} definitions: pick one", many.len()).into());
            app.invoke_open_palette(SharedString::new());
        }
    }
}

/// Opens `path` with its `line` (0-based) and the name at UTF-16 `col`
/// selected; a step in Go Back / Go Forward.
fn open_location(app: &AppWindow, state: &Rc<RefCell<State>>, path: &std::path::Path, line: usize, col: usize, len: usize) {
    if current_mode(app) != WorkspaceMode::LockIn {
        set_mode(app, state, WorkspaceMode::LockIn);
    }
    let mut s = state.borrow_mut();
    s.open_file(path);
    if s.editor().path.as_deref() == Some(path) {
        s.editor_mut().select_at(line, col, len);
    }
    s.status = format!("{}:{}", sidebar::relative(&s.root, path), line + 1);
    app.set_selected_path(path.to_string_lossy().as_ref().into());
    refresh_editor(app, &s);
    drop(s);
    app.invoke_focus_editor();
}

/// A link clicked in a chat reply, as the macOS app follows them:
/// `korupsi-action:` links are the plugin's actions (Makelar Code links
/// the files it names as `korupsi-action:open:<line>:<path>`), web and
/// mail links open in the browser, and a path in the workspace opens in
/// the editor.
fn follow_link(app: &AppWindow, state: &Rc<RefCell<State>>, url: &str) {
    if let Some(action) = url.strip_prefix("korupsi-action:") {
        let action = percent_decode(action);
        if !action.is_empty() {
            plugins::with(|p| p.action(&action));
            refresh_plugin_panel(app);
        }
        return;
    }
    if ["http://", "https://", "mailto:"].iter().any(|s| url.starts_with(s)) {
        return open_url(url);
    }
    // "src/main.rs#L12", "src/main.rs:12", "file:///…": a file to show.
    let raw = percent_decode(url.strip_prefix("file://").unwrap_or(url));
    let (path, line) = match raw.split_once("#L").or_else(|| raw.rsplit_once(':').filter(|(_, n)| n.parse::<usize>().is_ok())) {
        Some((p, n)) => (p.to_owned(), n.split(['-', 'C']).next().and_then(|n| n.parse::<usize>().ok())),
        None => (raw.clone(), None),
    };
    let root = state.borrow().root.clone();
    // Isolation Mode: a file the engine names is the container's.
    if let Some(rel) = workspace_fs::container_rel(&path) {
        if current_mode(app) == WorkspaceMode::Vibe {
            return review_container_file(app, &root, &rel);
        }
        let Some(iso) = workspace_fs::iso_path(&rel) else { return };
        if current_mode(app) != WorkspaceMode::LockIn {
            set_mode(app, state, WorkspaceMode::LockIn);
        }
        let mut s = state.borrow_mut();
        s.open_file(&PathBuf::from(&iso));
        if let Some(line) = line {
            s.editor_mut().go_to_line(line);
        }
        app.set_selected_path(iso.into());
        refresh_editor(app, &s);
        return;
    }
    let full = if std::path::Path::new(&path).is_absolute() { PathBuf::from(&path) } else { root.join(&path) };
    if !full.is_file() {
        app.set_status(format!("Can't open {raw}").into());
        return;
    }
    if current_mode(app) == WorkspaceMode::Vibe {
        return review_linked_file(app, &root, &full);
    }
    if current_mode(app) != WorkspaceMode::LockIn {
        set_mode(app, state, WorkspaceMode::LockIn);
    }
    let mut s = state.borrow_mut();
    s.open_file(&full);
    if let Some(line) = line.filter(|&l| l > 0) {
        s.editor_mut().go_to_line(line - 1);
    }
    app.set_selected_path(full.to_string_lossy().as_ref().into());
    refresh_editor(app, &s);
    drop(s);
    app.invoke_focus_editor();
}

/// "%20" → " " (invalid escapes stay as written).
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Puts Source Control's diff view (git_diff.rs) on screen as it is now.
pub(crate) fn show_git_diff(app: &AppWindow) {
    match git_diff::header() {
        Some((title, stats, note)) => {
            app.set_gd_title(title.into());
            app.set_gd_stats(stats.into());
            app.set_gd_note(note.into());
            app.set_gd_staged(git_diff::with(|v| v.staged).unwrap_or(false));
            app.set_gd_picked(git_diff::with(|v| v.selected.len() as i32).unwrap_or(0));
            app.set_gd_rows(git_diff::rows());
            app.set_gd_split(git_diff::split());
            app.set_gd_shown(true);
        }
        None => app.set_gd_shown(false),
    }
}

/// A changed file's row in Source Control: a click opens its diff; the
/// right-click menu's items.
fn git_change_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, path: &str, staged: bool) {
    let root = git_root(&state.borrow().root);
    let full = root.join(path);
    let result: Result<String, String> = match action {
        "open-diff"
            if korupsi_git::Git::new(&root)
                .status()
                .is_ok_and(|st| st.changes.iter().any(|c| c.path == path && c.kind == korupsi_git::ChangeKind::Unmerged)) =>
        {
            return open_conflict(app, state, path);
        }
        "open-diff" => match git_diff::open(&root, path, staged) {
            Ok(()) => {
                show_git_diff(app);
                return;
            }
            Err(e) => Err(e),
        },
        "open-file" => {
            let mut s = state.borrow_mut();
            s.open_file(&full);
            app.set_selected_path(full.to_string_lossy().as_ref().into());
            refresh_editor(app, &s);
            drop(s);
            app.invoke_focus_editor();
            return;
        }
        "reveal" => return reveal(&full),
        a if a.starts_with(open_in::ACTION) => return open_in_editor(app, &a[open_in::ACTION.len()..], &full, None),
        "copy-path" | "copy-relative" => {
            let text = if action == "copy-path" { full.to_string_lossy().into_owned() } else { path.to_owned() };
            if let Some(cb) = state.borrow_mut().clipboard.as_mut() {
                let _ = cb.set_text(text);
            }
            return;
        }
        "stage" | "unstage" => sidebar::git_stage(&root, path, action == "stage").map(|()| String::new()),
        "discard" => {
            let untracked = korupsi_git::Git::new(&root)
                .status()
                .is_ok_and(|st| st.changes.iter().any(|c| c.path == path && c.kind == korupsi_git::ChangeKind::Untracked));
            let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (title, text, yes) = if untracked {
                ("Delete File", format!("Move “{name}” to the Trash? Git has no copy of it."), "Move to Trash")
            } else {
                ("Discard Changes", format!("Throw away the unstaged changes in “{name}”? This can't be undone."), "Discard")
            };
            let path = path.to_owned();
            return confirm_then(app, state, (title, &text, yes), move |app, _| {
                let result = if untracked {
                    trash::delete(&full).map(|()| format!("Moved {name} to the Trash")).map_err(|e| e.to_string())
                } else {
                    korupsi_git::Git::new(&root).run(&["restore", "--worktree", "--", &path]).map(|_| format!("Discarded the changes in {name}")).map_err(|e| e.to_string())
                };
                finish_git(app, &root, title, result);
            });
        }
        "resolve" => return open_conflict(app, state, path),
        _ => return,
    };
    finish_git(app, &root, "Source Control", result);
}

/// Shows a conflicted file's conflicts to resolve (over the editor).
fn open_conflict(app: &AppWindow, state: &Rc<RefCell<State>>, path: &str) {
    let root = git_root(&state.borrow().root);
    match git_conflict::open(&root, path) {
        Ok(()) => {
            git_diff::close();
            app.set_gd_shown(false);
            if current_mode(app) != WorkspaceMode::LockIn {
                set_mode(app, state, WorkspaceMode::LockIn);
            }
            show_conflict(app);
        }
        Err(e) => app.set_status(e.into()),
    }
}

/// Puts the conflict view on screen as it is now.
fn show_conflict(app: &AppWindow) {
    let Some(path) = git_conflict::with(|v| v.path.clone()) else {
        app.set_cf_shown(false);
        return;
    };
    let name = std::path::Path::new(&path).file_name().map_or(path.clone(), |n| n.to_string_lossy().into_owned());
    app.set_cf_title(format!("{name} (Merge Conflict)").into());
    app.set_cf_count(git_conflict::count() as i32);
    app.set_cf_rows(ModelRc::new(VecModel::from(git_conflict::rows())));
    app.set_cf_shown(true);
}

/// The conflict view's buttons.
fn conflict_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, index: i32) {
    let root = state.borrow().root.clone();
    let result = match action {
        "close" => {
            git_conflict::close();
            app.set_cf_shown(false);
            app.invoke_focus_editor();
            return;
        }
        "open-file" => {
            let Some(path) = git_conflict::with(|v| v.path.clone()) else { return };
            return git_change_action(app, state, "open-file", &path, false);
        }
        "mark-resolved" => git_conflict::mark_resolved(),
        _ => match action.strip_prefix("all-") {
            Some(side) => git_conflict::resolve(None, side),
            None => git_conflict::resolve(Some(index.max(0) as usize), action),
        },
    };
    let resolved = action == "mark-resolved" && result.is_ok();
    show_conflict(app);
    finish_git(app, &root, "Resolve Conflict", result);
    // Staged: nothing left to do here.
    if resolved {
        git_conflict::close();
        app.set_cf_shown(false);
    }
}

/// The diff view's buttons and clicks.
fn git_diff_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, row: i32, shift: bool, cmd: bool) {
    let row = row.max(0) as u64;
    let root = state.borrow().root.clone();
    let result = match action {
        "close" => {
            git_diff::close();
            app.set_gd_shown(false);
            app.invoke_focus_editor();
            return;
        }
        "open-file" => {
            let Some(path) = git_diff::with(|v| v.path.clone()) else { return };
            return git_change_action(app, state, "open-file", &path, false);
        }
        "layout-split" | "layout-unified" => {
            git_diff::set_split(action == "layout-split");
            app.set_gd_split(git_diff::split());
            return;
        }
        "click" | "click-right" => {
            git_diff::click(row, action == "click-right", shift, cmd);
            app.set_gd_picked(git_diff::with(|v| v.selected.len() as i32).unwrap_or(0));
            return;
        }
        "stage-hunk" => git_diff::apply("stage", "hunk", row),
        "stage-selected" => git_diff::apply("stage", "selected", row),
        "discard-hunk" | "discard-selected" => {
            let what = if action == "discard-hunk" { "hunk" } else { "selected" };
            let text = if what == "hunk" { "Throw away this hunk's changes in the file? This can't be undone." } else { "Throw away the picked lines' changes in the file? This can't be undone." };
            return confirm_then(app, state, ("Discard Changes", text, "Discard"), move |app, _| {
                let result = git_diff::apply("discard", what, row);
                show_git_diff(app);
                finish_git(app, &root, "Discard Changes", result);
            });
        }
        _ => return,
    };
    show_git_diff(app);
    finish_git(app, &root, "Stage Lines", result);
}

/// Commits (Stage All and Commit when nothing is staged) with the message
/// in Source Control's field.
fn commit(app: &AppWindow, root: &std::path::Path, message: &str) {
    if message.trim().is_empty() {
        app.set_status("Git: write a commit message first".into());
        return;
    }
    let result = sidebar::git_commit(root, message);
    GIT_LOG.with(|l| l.borrow_mut().add("Commit", &result.clone().map(|()| String::new())));
    match result {
        Ok(()) => {
            app.set_commit_message(SharedString::new());
            app.set_status("Committed".into());
        }
        Err(e) => app.set_status(format!("Git: {e}").into()),
    }
    refresh_git(app, root);
}

/// Shows Source Control, for a command that asks for a name there.
fn show_git_view(app: &AppWindow, state: &Rc<RefCell<State>>) {
    if current_mode(app) != WorkspaceMode::LockIn {
        set_mode(app, state, WorkspaceMode::LockIn);
    }
    if app.get_sidebar_mode() != 2 {
        app.set_sidebar_mode(2);
        refresh_git(app, &state.borrow().root);
    }
}

/// Asks for a name in Source Control's field (Enter does it, Escape cancels).
fn git_prompt(app: &AppWindow, state: &Rc<RefCell<State>>, prompt: Prompt, label: &str, text: &str) {
    show_git_view(app, state);
    state.borrow_mut().prompt = Some(prompt);
    app.set_git_prompt(label.into());
    app.set_git_prompt_text(text.into());
    app.invoke_focus_git_prompt();
}

/// A Source Control command (`git_menu::COMMANDS`), from the menu bar, the
/// palette or the view's "⋯".
fn git_command(app: &AppWindow, state: &Rc<RefCell<State>>, id: &str) {
    let root = git_root(&state.borrow().root);
    let git = korupsi_git::Git::new(&root);
    let title = git_menu::title(id);
    if let Some(pick) = git_menu::picks(id) {
        return open_git_picker(app, state, id, pick, &git);
    }
    if id == "force-push" {
        return confirm_then(
            app,
            state,
            ("Push (Force with Lease)", "Replace the remote branch with yours? If someone pushed to it since you last fetched, the push is refused instead.", "Force Push"),
            move |app, _| run_git_background(app, root, title, |git| git.push(true).map(|()| String::new())),
        );
    }
    if git_menu::is_network(id) {
        let id = id.to_owned();
        return run_git_background(app, root, title, move |git| {
            match id.as_str() {
                "pull" => git.pull(false),
                "pull-rebase" => git.pull(true),
                "push" => git.push(false),
                "fetch" => git.fetch(),
                "sync" => git.sync(),
                "publish" => git.status().and_then(|s| git.publish(&s)),
                _ => git.run(&["push", "--tags"]).map(drop),
            }
            .map(|()| String::new())
        });
    }
    let result: Result<String, korupsi_git::Error> = match id {
        "commit" => {
            let message = app.get_commit_message();
            if message.trim().is_empty() {
                show_git_view(app, state);
                app.set_status("Git: write a commit message, then Commit".into());
                return;
            }
            return commit(app, &root, message.as_str());
        }
        "amend" => {
            let message = app.get_commit_message();
            let done = git.amend(Some(message.as_str()));
            if done.is_ok() {
                app.set_commit_message(SharedString::new());
            }
            done.map(|()| "Amended the last commit".into())
        }
        "undo-commit" => git.undo_last_commit().map(|message| {
            // Its message goes back in the field, ready to commit again.
            app.set_commit_message(message.into());
            "Undid the last commit; its changes are staged".into()
        }),
        "stage-all" => git.stage(&[":/"]).map(|()| "Staged all changes".into()),
        "unstage-all" => git.unstage(&[":/"]).map(|()| "Unstaged all changes".into()),
        "discard-all" => {
            return confirm_then(
                app,
                state,
                ("Discard All Changes", "Throw away every unstaged change and delete untracked files? This can't be undone.", "Discard"),
                move |app, _| finish_git(app, &root, title, git.discard_all().map(|()| "Discarded all changes".into()).map_err(|e| e.to_string())),
            );
        }
        "create-branch" => return git_prompt(app, state, Prompt::Branch("HEAD".into()), "New branch from the current one", ""),
        "rename-branch" => {
            let current = git.status().ok().and_then(|s| s.branch).unwrap_or_default();
            return git_prompt(app, state, Prompt::RenameBranch, &format!("New name for {current}"), &current);
        }
        "create-tag" => return git_prompt(app, state, Prompt::NewTag, "Tag name (tags HEAD)", ""),
        "add-remote" => return git_prompt(app, state, Prompt::RemoteName, "Remote name", "origin"),
        "stash" | "stash-untracked" => git.stash(id == "stash-untracked", None).map(|()| "Stashed the changes".into()),
        "apply-latest-stash" => git.apply_stash("stash@{0}", false).map(|()| "Applied the latest stash".into()),
        "pop-latest-stash" => git.apply_stash("stash@{0}", true).map(|()| "Popped the latest stash".into()),
        "output" => return show_git_output(app, state),
        _ => return,
    };
    finish_git(app, &root, title, result.map_err(|e| e.to_string()));
}

/// A command's choice was picked in the palette.
fn git_picked(app: &AppWindow, state: &Rc<RefCell<State>>, id: &str, value: &str) {
    let root = git_root(&state.borrow().root);
    let git = korupsi_git::Git::new(&root);
    let title = git_menu::title(id);
    let result = match id {
        "checkout" => git.checkout(value).map(|()| format!("Switched to {value}")),
        "delete-branch" => match git.delete_branch(value, false) {
            // Not merged anywhere: deleting loses its commits, so ask.
            Err(e) if e.to_string().contains("not fully merged") => {
                let (text, value) = (format!("{value} isn't merged. Delete it anyway? Its commits are lost unless another branch has them."), value.to_owned());
                return confirm_then(app, state, ("Delete Branch", &text, "Delete"), move |app, _| {
                    finish_git(app, &root, title, git.delete_branch(&value, true).map(|()| format!("Deleted {value}")).map_err(|e| e.to_string()));
                });
            }
            r => r.map(|()| format!("Deleted {value}")),
        },
        "merge" => git.merge(value).map(|()| format!("Merged {value}")),
        "rebase" => git.rebase_onto(value).map(|()| format!("Rebased onto {value}")),
        "create-branch-from" => {
            return git_prompt(app, state, Prompt::Branch(value.to_owned()), &format!("New branch from {value}"), "");
        }
        "checkout-detached" => git.checkout_detached(value).map(|()| format!("Checked out {value} (detached HEAD)")),
        "apply-stash" => git.apply_stash(value, false).map(|()| format!("Applied {value}")),
        "pop-stash" => git.apply_stash(value, true).map(|()| format!("Popped {value}")),
        "drop-stash" => {
            let (text, value) = (format!("Delete {value}? Its changes are lost."), value.to_owned());
            return confirm_then(app, state, ("Drop Stash", &text, "Drop"), move |app, _| {
                finish_git(app, &root, title, git.drop_stash(&value).map(|()| format!("Dropped {value}")).map_err(|e| e.to_string()));
            });
        }
        "remove-remote" => git.remove_remote(value).map(|()| format!("Removed remote {value}")),
        "delete-tag" => git.delete_tag(value).map(|()| format!("Deleted tag {value}")),
        _ => return,
    };
    finish_git(app, &root, title, result.map_err(|e| e.to_string()));
}

/// Lists what a command picks from (branches, stashes…) in the palette.
fn open_git_picker(app: &AppWindow, state: &Rc<RefCell<State>>, id: &str, pick: git_menu::Pick, git: &korupsi_git::Git) {
    use git_menu::Pick;
    let current = git.status().ok().and_then(|s| s.branch);
    let branches = || git.branches().unwrap_or_default().into_iter().map(|b| (b.clone(), b));
    let tags = || {
        git.run(&["tag", "--list", "--sort=-creatordate"])
            .unwrap_or_default()
            .lines()
            .filter(|t| !t.is_empty())
            .map(|t| (t.to_owned(), format!("{t}  (tag)")))
            .collect::<Vec<_>>()
    };
    let items: Vec<(String, String)> = match pick {
        // The current branch can't be checked out, merged or deleted.
        Pick::Branches => branches().filter(|(b, _)| Some(b) != current.as_ref()).collect(),
        Pick::Refs => branches().chain(tags()).collect(),
        Pick::Stashes => git.stashes().unwrap_or_default().into_iter().map(|s| (s.reference.clone(), format!("{} — {}", s.reference, s.message))).collect(),
        Pick::Remotes => {
            let mut names: Vec<String> = git.remotes().unwrap_or_default().into_iter().map(|r| r.name).collect();
            names.dedup();
            names.into_iter().map(|n| (n.clone(), n)).collect()
        }
        Pick::Tags => tags(),
    };
    let title = git_menu::title(id).trim_end_matches('…');
    if items.is_empty() {
        let what = match pick {
            Pick::Branches => "no other branches",
            Pick::Refs => "no branches",
            Pick::Stashes => "no stashes",
            Pick::Remotes => "no remotes",
            Pick::Tags => "no tags",
        };
        app.set_status(format!("{title}: this repository has {what}").into());
        return;
    }
    let commands = items
        .into_iter()
        .map(|(value, label)| palette::Command { category: "", title: label, shortcut: None, action: palette::Action::GitPick(id.to_owned(), value) })
        .collect();
    state.borrow_mut().palette_picker = Some(commands);
    app.set_palette_placeholder(format!("{title}: pick one").into());
    app.invoke_open_palette(SharedString::new());
}

/// Runs a command that talks to a remote off the main thread; the status
/// line says it's going, then how it went.
fn run_git_background(
    app: &AppWindow,
    root: PathBuf,
    title: &'static str,
    op: impl FnOnce(&korupsi_git::Git) -> Result<String, korupsi_git::Error> + Send + 'static,
) {
    app.set_status(format!("{}…", title.trim_end_matches('…')).into());
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let result = op(&korupsi_git::Git::new(&root)).map_err(|e| e.to_string());
        let _ = weak.upgrade_in_event_loop(move |app| finish_git(&app, &root, title, result));
    });
}

/// Logs a command's result, says how it went and shows the new state.
fn finish_git(app: &AppWindow, root: &std::path::Path, title: &str, result: Result<String, String>) {
    GIT_LOG.with(|l| l.borrow_mut().add(title, &result));
    let title = title.trim_end_matches('…');
    let text = match result {
        Ok(message) if !message.is_empty() => message,
        Ok(_) => format!("{title}: done"),
        // git's message can run to many lines: the first one, the rest in the log.
        Err(e) => format!("{title} failed: {}  (Source Control ▸ Show Git Output)", e.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim()),
    };
    app.set_status(text.into());
    refresh_git(app, root);
}

/// Show Git Output: the log in a tab (a file in the temp folder).
fn show_git_output(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let path = std::env::temp_dir().join("Korupsi Git Output.log");
    if let Err(e) = std::fs::write(&path, GIT_LOG.with(|l| l.borrow().text())) {
        app.set_status(format!("Can't write the Git output: {e}").into());
        return;
    }
    if current_mode(app) != WorkspaceMode::LockIn {
        set_mode(app, state, WorkspaceMode::LockIn);
    }
    let mut s = state.borrow_mut();
    // An open copy shows the new text (it's never edited).
    if let Some(e) = s.editors.iter_mut().find(|e| e.path.as_deref() == Some(path.as_path())) {
        e.reload();
    }
    s.open_file(&path);
    let total = s.editor().total_lines();
    s.editor_mut().go_to_line(total.saturating_sub(1));
    refresh_editor(app, &s);
}

/// Asks (title, question, the button that goes ahead) with a native
/// dialog, then runs `then` if the user went ahead. Deferred to its own
/// turn of the event loop: the dialog runs a nested loop, which must not
/// find `State` borrowed.
fn confirm_then(app: &AppWindow, state: &Rc<RefCell<State>>, (title, text, yes): (&str, &str, &str), then: impl FnOnce(&AppWindow, &Rc<RefCell<State>>) + 'static) {
    let (weak, state) = (app.as_weak(), state.clone());
    dialog::ask(app, dialog::Level::Warning, title, text, &[yes, "Cancel"], move |choice| {
        if let (Some(0), Some(app)) = (choice, weak.upgrade()) {
            then(&app, &state);
        }
    });
}

/// Asks, then moves `path` to the Trash (Recycle Bin on Windows). Open tabs
/// of what was trashed close. Deferred: the dialog runs a nested loop.
/// An item of a History commit's right-click menu.
fn git_commit_action(app: &AppWindow, state: &Rc<RefCell<State>>, action: &str, hash: &str, branch: &str) {
    let mut s = state.borrow_mut();
    let root = git_root(&s.root);
    let git = korupsi_git::Git::new(&root);
    let short = &hash[..hash.len().min(8)];
    let result = match action {
        "copy-hash" | "copy-message" => {
            let text = if action == "copy-hash" { Ok(hash.to_owned()) } else { git.commit_message(hash) };
            match (text, s.clipboard.as_mut()) {
                (Ok(text), Some(cb)) => {
                    let _ = cb.set_text(text);
                    return;
                }
                (Err(e), _) => Err(e),
                _ => return,
            }
        }
        "new-branch" | "add-tag" => {
            let is_branch = action == "new-branch";
            s.prompt = Some(if is_branch { Prompt::Branch(hash.to_owned()) } else { Prompt::Tag(hash.to_owned()) });
            app.set_git_prompt(format!("{} {short}", if is_branch { "New branch from" } else { "Tag" }).into());
            app.set_git_prompt_text(SharedString::new());
            app.invoke_focus_git_prompt();
            return;
        }
        "reset-hard" => {
            drop(s);
            confirm_hard_reset(app, root, hash.to_owned());
            return;
        }
        "reset-soft" => git.reset_to(hash, "soft").map(|()| format!("Reset to {short}, changes kept staged")),
        "reset-mixed" => git.reset_to(hash, "mixed").map(|()| format!("Reset to {short}, changes kept unstaged")),
        "checkout" if !branch.is_empty() => git.checkout(branch).map(|()| format!("Switched to {branch}")),
        "checkout" => git.checkout_detached(hash).map(|()| format!("Checked out {short} (detached HEAD)")),
        "cherry-pick" => git.cherry_pick(hash).map(|()| format!("Cherry-picked {short}")),
        "revert" => git.revert(hash).map(|()| format!("Reverted {short}")),
        "merge" if !branch.is_empty() => git.merge(branch).map(|()| format!("Merged {branch}")),
        _ => return,
    };
    drop(s);
    app.set_status(result.unwrap_or_else(|e| format!("Git: {e}")).into());
    refresh_git(app, &root);
}

/// "Reset … Hard" throws work away, so it asks first.
fn confirm_hard_reset(app: &AppWindow, root: PathBuf, hash: String) {
    let weak = app.as_weak();
    let short = hash[..hash.len().min(8)].to_owned();
    let text = format!("Reset to {short} and discard all uncommitted changes? This can't be undone.");
    dialog::ask(app, dialog::Level::Warning, "Reset Hard", &text, &["Reset", "Cancel"], move |choice| {
        let (Some(0), Some(app)) = (choice, weak.upgrade()) else { return };
        let result = korupsi_git::Git::new(&root).reset_to(&hash, "hard");
        app.set_status(result.map_or_else(|e| format!("Git: {e}"), |()| format!("Reset to {short}")).into());
        refresh_git(&app, &root);
    });
}

/// The search's options as the sidebar shows them.
fn search_options(app: &AppWindow) -> editor_core::search::FindOptions {
    let mode = app.get_search_mode();
    editor_core::search::FindOptions { case_sensitive: app.get_search_case(), whole_word: mode == 1, regex: mode == 2 }
}

/// Search ▸ Replace All: every match in every file found, after asking.
/// Open files change in their tab (one undo step, left unsaved); the
/// others are rewritten on disk.
fn confirm_replace_in_files(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (query, with) = (app.get_search_query().to_string(), app.get_search_replace().to_string());
    let files: Vec<PathBuf> = {
        let model = app.get_search_results();
        (0..model.row_count()).filter_map(|i| model.row_data(i)).filter(|r| r.line < 0).map(|r| PathBuf::from(r.path.as_str())).collect()
    };
    if query.is_empty() || files.is_empty() {
        return;
    }
    let opts = search_options(app);
    let (weak, state) = (app.as_weak(), state.clone());
    let text = format!(
        "Replace every match of “{query}” with “{with}” in {} file{}? Files open in a tab can be undone there; the others are changed on disk.",
        files.len(),
        if files.len() == 1 { "" } else { "s" }
    );
    dialog::ask(app, dialog::Level::Warning, "Replace All", &text, &["Replace", "Cancel"], move |choice| {
        if choice != Some(0) {
            return;
        }
        let Some(app) = weak.upgrade() else { return };
        let (mut total, mut changed, mut failed) = (0, 0, Vec::new());
        {
            let mut s = state.borrow_mut();
            for path in &files {
                let open = s.editors.iter().position(|e| e.path.as_deref() == Some(path.as_path()));
                let text = match open {
                    Some(i) => s.editors[i].rope().to_string(),
                    None => match std::fs::read_to_string(path) {
                        Ok(t) => t,
                        Err(_) => continue,
                    },
                };
                let Ok((new, n)) = sidebar::replace_matches(&text, &query, opts, &with) else { break };
                if n == 0 {
                    continue;
                }
                let done = match open {
                    Some(i) => {
                        s.editors[i].set_text(&new);
                        Ok(())
                    }
                    // Whole or not at all: a crash mid-write can't leave half a file.
                    None => editor_core::diff::write_atomic(path, new.as_bytes()),
                };
                match done {
                    Ok(()) => {
                        total += n;
                        changed += 1;
                    }
                    Err(_) => failed.push(sidebar::relative(&s.root, path)),
                }
            }
            s.status = if failed.is_empty() {
                format!("Replaced {total} in {changed} files")
            } else {
                format!("Replaced {total} in {changed} files · couldn't write {}", failed.join(", "))
            };
            refresh_editor(&app, &s);
        }
        app.invoke_search(query.into());
    });
}

/// Diff lines as a Slint model that builds a row only when asked: the
/// ListView asks for the rows in view, so a diff of a million lines costs
/// a million Rust strings, never a million UI rows (as the editor's own
/// view, which draws only the lines on screen).
struct LazyLines {
    /// (kind, old line, new line, text); 0 = no line number.
    rows: Vec<(i32, u32, u32, Box<str>)>,
    notify: slint::ModelNotify,
}

impl LazyLines {
    fn new(rows: Vec<(i32, u32, u32, Box<str>)>) -> ModelRc<ReviewLineItem> {
        ModelRc::new(LazyLines { rows, notify: Default::default() })
    }
}

impl Model for LazyLines {
    type Data = ReviewLineItem;

    fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn row_data(&self, row: usize) -> Option<ReviewLineItem> {
        let (kind, old, new, text) = self.rows.get(row)?;
        let num = |n: &u32| if *n == 0 { SharedString::new() } else { n.to_string().into() };
        Some(ReviewLineItem { kind: *kind, old: num(old), new: num(new), text: text.replace('\t', "    ").into() })
    }

    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &self.notify
    }
}

/// The review sheet, as a pull request's "Files changed": every
/// uncommitted file in a folder tree, `path` (absolute or relative) shown.
fn open_review(app: &AppWindow, root: &std::path::Path, path: &str) {
    let root = &git_root(root);
    REVIEW_TEXTS.with(|r| r.borrow_mut().clear());
    let files = sidebar::review_files(root);
    show_review_tree(app, root, path, &files, "");
}

/// Where a review's other side comes from, besides what's
/// uncommitted (`open_review`) and the chat's own edits (`review_all`).
#[derive(Debug, Clone, PartialEq)]
enum ReviewSource {
    /// This branch against where it left `base` (its merge base).
    Branch(String),
    /// The last commit against its parent.
    LastCommit,
}

fn git_out(dir: &std::path::Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The branch this one's work is measured against: origin's default,
/// else main or master.
fn review_base(root: &std::path::Path) -> Option<String> {
    if let Some(head) = git_out(root, &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]) {
        return Some(head.trim().trim_start_matches("refs/remotes/").to_owned());
    }
    ["main", "master"].into_iter().find(|b| git_out(root, &["rev-parse", "--verify", "--quiet", b]).is_some()).map(String::from)
}

/// Each file `source` changed: (path, text before, text after), as the
/// review sheet takes a plugin's (`open_review_texts`); with its title.
fn review_source_texts(root: &std::path::Path, source: &ReviewSource) -> Result<(String, Vec<(String, String, String)>), String> {
    let (before, after, title) = match source {
        ReviewSource::Branch(base) => {
            let mb = git_out(root, &["merge-base", base, "HEAD"]).ok_or_else(|| format!("This branch shares no history with {base}."))?;
            (mb.trim().to_owned(), "HEAD".to_owned(), format!("Branch vs {base}"))
        }
        ReviewSource::LastCommit => {
            let subject = git_out(root, &["log", "-1", "--format=%s"]).unwrap_or_default();
            ("HEAD~1".to_owned(), "HEAD".to_owned(), format!("Last commit · {}", subject.trim()))
        }
    };
    let names = git_out(root, &["diff", "--name-only", "--no-renames", &before, &after]).ok_or("git couldn't compare them")?;
    let show = |rev: &str, path: &str| git_out(root, &["show", &format!("{rev}:{path}")]).unwrap_or_default();
    let texts = names.lines().filter(|l| !l.is_empty()).take(400).map(|p| (p.to_owned(), show(&before, p), show(&after, p))).collect();
    Ok((title, texts))
}

/// A file a chat link names, in Vibe: the review sheet rather than Lock
/// In's editor. A changed file shows among the folder's changes; an
/// unchanged one alone, its text as it is.
fn review_linked_file(app: &AppWindow, root: &std::path::Path, path: &std::path::Path) {
    let repo = git_root(root);
    let base = if path.starts_with(&repo) { repo } else { root.to_path_buf() };
    let rel = path.strip_prefix(&base).unwrap_or(path).to_string_lossy().into_owned();
    REVIEW_TEXTS.with(|r| r.borrow_mut().clear());
    let files = sidebar::review_files(&base);
    if files.iter().any(|f| f.path == rel) {
        return show_review_tree(app, &base, &rel, &files, "");
    }
    show_review_text(app, &base, &rel, &std::fs::read_to_string(path).unwrap_or_default());
}

/// One unchanged file in the review sheet: its text as it is.
fn show_review_text(app: &AppWindow, base: &std::path::Path, rel: &str, text: &str) {
    let name = std::path::Path::new(rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel.to_owned());
    let node = ReviewNode { depth: 0, name: name.into(), folder: false, path: rel.into(), ..Default::default() };
    app.set_review_summary("No changes".into());
    app.set_review_tree(ModelRc::new(VecModel::from(vec![node])));
    let rows = text.lines().enumerate().map(|(i, l)| (1, i as u32 + 1, i as u32 + 1, l.into())).collect();
    app.set_review_path(rel.into());
    app.set_review_lines(LazyLines::new(rows));
    app.set_review_image(image_pair(base, rel, None));
    set_review_md(app, rel, Some(text));
    app.set_review_open(true);
}

/// A file in the isolated container, in Vibe's review sheet: against its
/// last commit there (a file git doesn't have, all added).
pub fn review_container_file(app: &AppWindow, root: &std::path::Path, rel: &str) {
    let Some((before, now)) = workspace_fs::container_review_texts(rel) else {
        app.set_status(format!("Can't open {rel} in the container").into());
        return;
    };
    // Nothing to compare with (unchanged, or no git there): its text.
    if before == now {
        REVIEW_TEXTS.with(|r| r.borrow_mut().clear());
        return show_review_text(app, root, rel, &now);
    }
    let name = std::path::Path::new(rel).file_name().map_or_else(|| rel.to_owned(), |n| n.to_string_lossy().into_owned());
    open_review_texts(app, root, &name, vec![(rel.to_owned(), before, now)]);
}

window_local! {
    /// The review sheet's files when a plugin sent them (`editor/showDiffs`):
    /// path relative to the folder, the text before, the text now. Empty:
    /// the sheet shows git's changes.
    static REVIEW_TEXTS: RefCell<Vec<(String, String, String)>> = const { RefCell::new(Vec::new()) };
}

/// The review sheet with a plugin's changes (Makelar Code's Review All
/// Changes…: what the chat changed, file by file).
pub fn open_review_texts(app: &AppWindow, root: &std::path::Path, title: &str, texts: Vec<(String, String, String)>) {
    let files: Vec<sidebar::ReviewFile> = texts
        .iter()
        .map(|(path, before, after)| {
            let (_, added, removed) = sidebar::text_diff(before, after);
            let letter = if before.is_empty() { "A" } else if after.is_empty() { "D" } else { "M" };
            sidebar::ReviewFile { path: path.clone(), letter: letter.into(), added, removed }
        })
        .collect();
    REVIEW_TEXTS.with(|r| *r.borrow_mut() = texts);
    show_review_tree(app, root, "", &files, title);
}

fn show_review_tree(app: &AppWindow, root: &std::path::Path, path: &str, files: &[sidebar::ReviewFile], title: &str) {
    let tree: Vec<ReviewNode> = sidebar::review_tree(files)
        .into_iter()
        .map(|(depth, name, folder, i)| {
            let f = &files[i];
            ReviewNode {
                depth: depth as i32,
                name: name.into(),
                folder,
                path: if folder { SharedString::new() } else { f.path.as_str().into() },
                letter: if folder { SharedString::new() } else { f.letter.as_str().into() },
                added: if folder { 0 } else { f.added as i32 },
                removed: if folder { 0 } else { f.removed as i32 },
            }
        })
        .collect();
    let total = (files.iter().map(|f| f.added).sum::<usize>(), files.iter().map(|f| f.removed).sum::<usize>());
    let counts = format!("{} files changed  +{}  −{}", files.len(), total.0, total.1);
    app.set_review_summary(if title.is_empty() { counts } else { format!("{title}  ·  {counts}") }.into());
    app.set_review_tree(ModelRc::new(VecModel::from(tree)));
    let rel = std::path::Path::new(path).strip_prefix(root).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_owned());
    let first = files.iter().find(|f| f.path == rel).or(files.first()).map(|f| f.path.clone()).unwrap_or_default();
    show_review_file(app, root, &first);
    app.set_review_open(true);
}

fn show_review_file(app: &AppWindow, root: &std::path::Path, rel: &str) {
    let prefs = format::prefs();
    app.set_review_hide_ws(prefs.diff_hide_ws);
    app.set_review_colorblind(prefs.diff_colorblind);
    app.set_review_collapsed(prefs.diff_collapsed);
    let texts = REVIEW_TEXTS.with(|r| r.borrow().iter().find(|(p, _, _)| p == rel).map(|(_, b, a)| sidebar::text_diff(b, a).0));
    let lines = texts.unwrap_or_else(|| sidebar::review_diff_opts(root, rel, prefs.diff_hide_ws));
    let lines = sidebar::filter_diff_lines(lines, app.get_review_find().as_str(), prefs.diff_collapsed);
    let rows = lines.into_iter().map(|l| (l.kind, l.old as u32, l.new as u32, l.text.into_boxed_str())).collect();
    app.set_review_path(rel.into());
    app.set_review_lines(LazyLines::new(rows));
    let texts = REVIEW_TEXTS.with(|r| r.borrow().iter().find(|(p, _, _)| p == rel).map(|(_, b, a)| (b.clone(), a.clone())));
    let after = match &texts {
        Some((_, after)) => Some(after.clone()),
        None => editor::is_markdown_path(std::path::Path::new(rel)).then(|| std::fs::read_to_string(root.join(rel)).unwrap_or_default()),
    };
    set_review_md(app, rel, after.as_deref());
    app.set_review_image(image_pair(root, rel, texts));
}

/// A Markdown file in Review gets its preview, as in Lock In's editor:
/// `text` is the file as it is now (a deleted one's is empty).
fn set_review_md(app: &AppWindow, rel: &str, text: Option<&str>) {
    let markdown = editor::is_markdown_path(std::path::Path::new(rel));
    app.set_review_md(markdown);
    let blocks = if markdown { md_blocks(text.unwrap_or_default()) } else { Vec::new() };
    app.set_review_md_blocks(ModelRc::new(VecModel::from(blocks)));
}

const PICTURES: [&str; 8] = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "svg"];

/// An image file's change as two pictures, for Changes and Review: now
/// from disk, before from git's HEAD (or the chat's own copy of the text,
/// `texts`). Decoded only for the file picked; `picture::plugin_image`
/// keeps them.
fn image_pair(root: &std::path::Path, rel: &str, texts: Option<(String, String)>) -> ImagePair {
    let ext = std::path::Path::new(rel).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    if !PICTURES.contains(&ext.as_str()) {
        return ImagePair::default();
    }
    let svg = ext == "svg";
    let now = root.join(rel);
    let after_path = now.exists().then(|| now.to_string_lossy().into_owned());
    let before_bytes: Option<Vec<u8>> = match &texts {
        Some((before, _)) if svg => (!before.is_empty()).then(|| before.clone().into_bytes()),
        _ => korupsi_plugin_sdk::sys::no_console_window(&mut std::process::Command::new("git"))
            .arg("-C")
            .arg(root)
            .args(["show", &format!("HEAD:{rel}")])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success() && !o.stdout.is_empty())
            .map(|o| o.stdout),
    };
    let before_len = before_bytes.as_ref().map(|b| b.len() as u64);
    let before_path = before_bytes.and_then(|bytes| review_copy(&bytes, &ext));
    let after_len = after_path.as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len());
    // Review shows a picture at most about 1,000 points wide.
    let before = before_path.as_deref().map(|p| picture::plugin_image(p, 1024.0));
    let after = after_path.as_deref().map(|p| picture::plugin_image(p, 1024.0));
    // The file's own size, not the shrunk copy's.
    let describe = |img: &Option<slint::Image>, path: Option<&str>, len: Option<u64>| -> Option<String> {
        let img = img.as_ref()?;
        let size = img.size();
        let (w, h) = path.and_then(picture::original_size).unwrap_or((size.width, size.height));
        let bytes = len.map(human_bytes).unwrap_or_default();
        Some(if w > 0 { format!("{w}×{h} · {bytes}") } else { bytes })
    };
    let info = match (describe(&before, before_path.as_deref(), before_len), describe(&after, after_path.as_deref(), after_len)) {
        (Some(b), Some(a)) if b == a => format!("{a} · pixels changed"),
        (Some(b), Some(a)) => format!("{b}  →  {a}"),
        (None, Some(a)) => format!("Added · {a}"),
        (Some(b), None) => format!("Deleted · {b}"),
        (None, None) => "Can't show this picture".into(),
    };
    ImagePair {
        shown: true,
        svg,
        has_before: before.is_some(),
        has_after: after.is_some(),
        before: before.unwrap_or_default(),
        after: after.unwrap_or_default(),
        info: info.into(),
    }
}

/// The old version of a picture, written once to a temp file named by its
/// content (the image cache then reads it like any file); a few dozen kept.
fn review_copy(bytes: &[u8], ext: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let dir = std::env::temp_dir().join("korupsi-review-images");
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    let file = dir.join(format!("{:016x}.{ext}", h.finish()));
    if !file.exists() {
        std::fs::create_dir_all(&dir).ok()?;
        if std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0) > 48 {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).ok()?;
        }
        std::fs::write(&file, bytes).ok()?;
    }
    Some(file.to_string_lossy().into_owned())
}

fn human_bytes(b: u64) -> String {
    match b {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", (b + 512) >> 10),
        b => format!("{b} bytes"),
    }
}

/// Vibe's inspector, right of the chat: the tab picked, from the plugin's
/// values (Changes, Tasks, Plan, Context).
fn refresh_inspector(app: &AppWindow) {
    if current_mode(app) != WorkspaceMode::Vibe || !app.get_vibe_inspector_shown() {
        return;
    }
    let tab = app.get_vibe_inspector_tab();
    let rows = if tab == 4 {
        let base = WORKSPACE.with(|w| w.borrow().clone()).unwrap_or_else(|| PathBuf::from(app.get_folder_path().as_str()));
        let folder = chat_folder(&base);
        INSPECTOR_FILES.with(|c| {
            let mut c = c.borrow_mut();
            match c.as_ref() {
                Some((f, rows)) if *f == folder => rows.clone(),
                _ => {
                    let rows = vibe::inspector_files(&folder);
                    *c = Some((folder, rows.clone()));
                    rows
                }
            }
        })
    } else {
        plugins::with(|p| p.panel.as_ref().map(|x| vibe::inspector(&x.values, tab))).unwrap_or_default()
    };
    let rows: Vec<InspectorItem> = rows
        .into_iter()
        .map(|r| InspectorItem {
            kind: r.kind,
            title: r.title.into(),
            detail: r.detail.into(),
            badge: r.badge.into(),
            tone: r.tone,
            mark: r.mark,
            percent: r.percent,
            action: r.action.into(),
            selected: r.selected,
        })
        .collect();
    app.set_vibe_inspector_rows(ModelRc::new(VecModel::from(rows)));
    // The diff preview box (a file picked in Changes).
    let preview = if tab == 0 { plugins::with(|p| p.panel.as_ref().and_then(|x| vibe::preview(&x.values))) } else { None };
    match preview {
        Some(pv) => {
            let name = pv.path.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
            let mut rows: Vec<(i32, u32, u32, Box<str>)> = pv.lines.into_iter().map(|(kind, text)| (kind, 0, 0, text.into_boxed_str())).collect();
            if pv.truncated {
                rows.push((0, 0, 0, "… the rest in Review".into()));
            }
            app.set_vibe_preview_name(name.into());
            // Only rebuilt when another file is picked: the inspector
            // redraws on every plugin change.
            window_local! {
                static PREVIEWED: RefCell<String> = const { RefCell::new(String::new()) };
            }
            if PREVIEWED.with(|p| *p.borrow() != pv.path) {
                let root = Some(app.get_folder_path().to_string()).filter(|p| !p.is_empty()).map(PathBuf::from);
                app.set_vibe_preview_image(root.map(|r| image_pair(&r, &pv.path, None)).unwrap_or_default());
                PREVIEWED.with(|p| *p.borrow_mut() = pv.path.clone());
            }
            app.set_vibe_preview_path(pv.path.into());
            app.set_vibe_preview_lines(LazyLines::new(rows));
        }
        None => app.set_vibe_preview_path(SharedString::new()),
    }
    // The commit box (Changes): its message follows a newly drafted one.
    window_local! {
        static LAST_DRAFT: RefCell<String> = const { RefCell::new(String::new()) };
    }
    let commit = plugins::with(|p| p.panel.as_ref().and_then(|x| vibe::commit_box(&x.values)));
    app.set_vibe_commit_shown(tab == 0 && commit.is_some());
    if let Some(c) = commit {
        if LAST_DRAFT.with(|d| *d.borrow() != c.draft) {
            if !c.draft.is_empty() {
                app.set_vibe_commit_message(c.draft.as_str().into());
            }
            LAST_DRAFT.with(|d| *d.borrow_mut() = c.draft.clone());
        }
        app.set_vibe_commit_root(c.root.into());
        app.set_vibe_commit_title(c.title.into());
        app.set_vibe_commit_busy(c.busy);
        app.set_vibe_commit_error(c.error.into());
    }
}

// ── A one-line text dialog (Rename…, New Group…) ─────────────────────────

window_local! {
    /// Tints the title bar once the native window exists (then dropped).
    static TITLE_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

window_local! {
    /// What the open text dialog does with the name typed.
    static TEXT_PROMPT: RefCell<Option<Box<dyn FnOnce(&AppWindow, String)>>> = RefCell::new(None);
    /// The open text dialog takes an empty answer too.
    static TEXT_PROMPT_EMPTY_OK: Cell<bool> = Cell::new(false);
}

/// Asks for a name in the window's own dialog (Enter confirms, Esc
/// cancels), then runs `done` with it (trimmed, not empty).
fn ask_text(app: &AppWindow, title: &str, placeholder: &str, confirm: &str, initial: &str, done: impl FnOnce(&AppWindow, String) + 'static) {
    open_text_prompt(app, title, placeholder, confirm, initial, false, done);
}

/// As [`ask_text`], confirming an empty answer too (a name to make up).
fn ask_text_or_empty(app: &AppWindow, title: &str, placeholder: &str, confirm: &str, done: impl FnOnce(&AppWindow, String) + 'static) {
    open_text_prompt(app, title, placeholder, confirm, "", true, done);
}

fn open_text_prompt(app: &AppWindow, title: &str, placeholder: &str, confirm: &str, initial: &str, empty_ok: bool, done: impl FnOnce(&AppWindow, String) + 'static) {
    TEXT_PROMPT_EMPTY_OK.with(|e| e.set(empty_ok));
    TEXT_PROMPT.with(|p| *p.borrow_mut() = Some(Box::new(done)));
    app.set_text_prompt_title(title.into());
    app.set_text_prompt_placeholder(placeholder.into());
    app.set_text_prompt_confirm(confirm.into());
    app.set_text_prompt_value(initial.into());
    app.set_text_prompt_open(true);
}

fn wire_text_prompt(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_text_prompt_done(in_window!(move |text, ok| {
        let app = weak.unwrap();
        app.set_text_prompt_open(false);
        let done = TEXT_PROMPT.with(|p| p.borrow_mut().take());
        let text = text.trim().to_owned();
        let empty_ok = TEXT_PROMPT_EMPTY_OK.with(|e| e.replace(false));
        if let (Some(done), true, true) = (done, ok, empty_ok || !text.is_empty()) {
            done(&app, text);
        }
    }));
}

// ── Vibe's chat list: the right-click menu ───────────────────────────────

window_local! {
    /// What the app keeps about Vibe's open sheet (vibe_sheets.rs).
    static SHEET: RefCell<vibe_sheets::Ui> = RefCell::new(vibe_sheets::Ui::default());
}

/// Opens one of Vibe's sheets: the plugin publishes what it shows.
fn open_sheet(app: &AppWindow, kind: &str) {
    if !vibe_sheets::KINDS.contains(&kind) {
        return;
    }
    SHEET.with(|s| {
        let mut s = s.borrow_mut();
        *s = vibe_sheets::Ui { kind: Some(kind.to_owned()), history_tab: s.history_tab, ..Default::default() };
    });
    app.set_vibe_sheet_text("".into());
    app.set_vibe_sheet_search("".into());
    app.set_vibe_sheet_toggle(false);
    plugins::with(|p| p.action(&format!("sheet_open:{kind}")));
    refresh_sheet(app);
}

/// Closes the sheet shown: a rewind on offer is cancelled, else the plugin
/// stops publishing the open one.
fn close_sheet(app: &AppWindow) {
    let rewinding = plugins::with(|p| p.panel.as_ref().is_some_and(|x| x.values.get("_rewind").is_some_and(|v| !v.is_null())));
    if rewinding {
        plugins::with(|p| p.action("rewind_cancel"));
    } else if SHEET.with(|s| s.borrow_mut().kind.take()).is_some() {
        plugins::with(|p| p.action("sheet_close"));
    }
    refresh_sheet(app);
}

/// Draws the sheet from the plugin's values (and closes Send Feedback
/// once it went through).
fn refresh_sheet(app: &AppWindow) {
    let values = plugins::with(|p| p.panel.as_ref().map(|x| x.values.clone())).unwrap_or_default();
    let sent = SHEET.with(|s| s.borrow().sending) && vibe_sheets::feedback_sent(&values) == Some(true);
    if sent {
        SHEET.with(|s| *s.borrow_mut() = vibe_sheets::Ui::default());
        plugins::with(|p| p.action("sheet_close"));
    }
    let sheet = SHEET.with(|s| vibe_sheets::build(&s.borrow(), &values));
    let strings = |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
    let rows: Vec<SheetRow> = sheet
        .rows
        .into_iter()
        .map(|r| SheetRow {
            kind: r.kind,
            title: r.title.into(),
            detail: r.detail.into(),
            badge: r.badge.into(),
            tone: r.tone,
            mark: r.mark,
            percent: r.percent,
            action: r.action.into(),
            selected: r.selected,
            buttons: ModelRc::new(VecModel::from(
                r.buttons.into_iter().map(|(label, action)| SheetAction { label: label.into(), action: action.into() }).collect::<Vec<_>>(),
            )),
        })
        .collect();
    let buttons: Vec<SheetButton> = sheet
        .buttons
        .into_iter()
        .map(|b| SheetButton {
            label: b.label.into(),
            action: b.action.into(),
            primary: b.primary,
            destructive: b.destructive,
            enabled: b.enabled,
            needs_text: b.needs_text,
        })
        .collect();
    let choices: Vec<SheetChoice> = sheet.choices.into_iter().map(|(title, detail)| SheetChoice { title: title.into(), detail: detail.into() }).collect();
    app.set_vibe_sheet(VibeSheet {
        open: !sheet.kind.is_empty(),
        title: sheet.title.into(),
        subtitle: sheet.subtitle.into(),
        tabs: strings(sheet.tabs),
        tab: sheet.tab as i32,
        choices: ModelRc::new(VecModel::from(choices)),
        choice: sheet.choice as i32,
        rows: ModelRc::new(VecModel::from(rows)),
        field: sheet.field,
        field_label: sheet.field_label.into(),
        search: sheet.search,
        toggle_label: sheet.toggle_label.into(),
        note: sheet.note.into(),
        note_warn: sheet.note_warn,
        note_busy: sheet.note_busy,
        buttons: ModelRc::new(VecModel::from(buttons)),
        wide: sheet.wide,
    });
}

/// What the sheet's tabs, choices, rows and buttons do, and the sidebar's
/// worktree rows.
fn wire_vibe_sheets(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_vibe_sheet_event(in_window!(move |event| {
        let app = weak.unwrap();
        let event = event.as_str();
        if event == "close" || event == "host:close" {
            close_sheet(&app);
        } else if let Some(n) = event.strip_prefix("tab:") {
            let tab: usize = n.parse().unwrap_or(0);
            // Plan & Usage's tabs are the dashboard's span, the plugin's.
            if SHEET.with(|s| s.borrow().kind.as_deref() == Some("usage")) {
                let values = plugins::with(|p| p.panel.as_ref().map(|x| x.values.clone())).unwrap_or_default();
                if let Some(action) = vibe_sheets::usage_span_action(&values, tab) {
                    plugins::with(|p| p.action(&action));
                }
                return;
            }
            SHEET.with(|s| s.borrow_mut().history_tab = tab);
            // The cloud sessions are read once asked for.
            if tab == vibe_sheets::HISTORY_CLOUD {
                plugins::with(|p| {
                    p.set_value("history_filter", serde_json::Value::String("cloud".into()));
                    p.action("history_filter");
                });
            }
            refresh_sheet(&app);
        } else if let Some(q) = event.strip_prefix("search:") {
            SHEET.with(|s| s.borrow_mut().history_query = q.to_owned());
            refresh_sheet(&app);
        } else if let Some(n) = event.strip_prefix("choice:") {
            SHEET.with(|s| s.borrow_mut().rewind_choice = n.parse().unwrap_or(0));
            refresh_sheet(&app);
        } else if let Some(id) = event.strip_prefix("host:agent:") {
            SHEET.with(|s| {
                let mut s = s.borrow_mut();
                s.agent = if s.agent.as_deref() == Some(id) { None } else { Some(id.to_owned()) };
            });
            refresh_sheet(&app);
        } else if event == "host:rewind" {
            let offer = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_rewind").cloned())).unwrap_or_default();
            let choice = SHEET.with(|s| s.borrow().rewind_choice);
            if !offer.is_null() {
                plugins::with(|p| p.action(&vibe_sheets::rewind_action(&offer, choice)));
            }
        } else if event == "host:feedback-send" {
            let text = app.get_vibe_sheet_text().trim().to_owned();
            if text.is_empty() {
                return;
            }
            SHEET.with(|s| s.borrow_mut().sending = true);
            let transcript = app.get_vibe_sheet_toggle();
            plugins::with(|p| {
                p.set_value("feedback_text", serde_json::Value::String(text));
                p.set_value("feedback_transcript", serde_json::Value::Bool(transcript));
                p.action("feedback_send");
            });
            refresh_sheet(&app);
        } else if let Some(a) = event.strip_prefix("plugin-close:") {
            plugins::with(|p| p.action(a));
            close_sheet(&app);
        } else if let Some(a) = event.strip_prefix("plugin:") {
            plugins::with(|p| p.action(a));
        }
    }));
    let weak = app.as_weak();
    app.on_vibe_worktree_action(in_window!(move |action, w| {
        let app = weak.unwrap();
        // Its git actions work on the chat shown: show the chat in it first.
        let in_chat = |a: String| {
            let session = w.session.to_string();
            if !session.is_empty() {
                plugins::with(|p| {
                    p.action(&format!("open_session:{session}"));
                    if !a.is_empty() {
                        p.action(&a);
                    }
                });
            }
        };
        match action.as_str() {
            "open" => in_chat(String::new()),
            "push" => in_chat("worktree_push".into()),
            "cancel-push" => plugins::with(|p| p.action("git_cancel")),
            "reveal" => reveal(std::path::Path::new(w.dir.as_str())),
            "remove" => plugins::with(|p| p.action(&format!("remove_worktree:{}", w.dir))),
            other => {
                if let Some(branch) = other.strip_prefix("bring:") {
                    in_chat(format!("bring_to:{branch}"));
                }
            }
        }
        refresh_plugin_panel(&app);
    }));
}

/// A project's favicon, read once per path.
fn project_favicon(path: &str) -> slint::Image {
    thread_local! {
        static FAVICONS: RefCell<std::collections::HashMap<String, slint::Image>> = RefCell::new(std::collections::HashMap::new());
    }
    if path.is_empty() {
        return slint::Image::default();
    }
    FAVICONS.with(|f| f.borrow_mut().entry(path.to_owned()).or_insert_with(|| slint::Image::load_from_path(std::path::Path::new(path)).unwrap_or_default()).clone())
}

/// The sidebar's conversations as listed (`shown`, from `vibe::entries`),
/// with the picked ones marked.
pub(crate) fn show_vibe_chats(app: &AppWindow, shown: Vec<vibe::Entry>, now: f64) {
    let picked = VIBE_PICKED.with(|p| p.borrow().clone());
    let list: Vec<VibeChat> = shown
        .iter()
        .cloned()
        .map(|e| VibeChat {
            selected: !e.header && picked.contains(&e.id),
            drop: e.drop.as_str().into(),
            color: e.color.as_str().into(),
            icon: e.icon.as_str().into(),
            tint: e.tint,
            prs: e.prs as i32,
            watched: e.watched,
            has_image: !e.image.is_empty(),
            image: project_favicon(&e.image),
            archived: e.archived,
            missing: e.missing.as_str().into(),
            snoozed: e.snoozed(now),
            settled: e.settled,
            never_settle: e.never_settle,
            collapsible: e.collapsible,
            collapsed: e.collapsed,
            header: e.header,
            id: e.id.into(),
            title: e.title.into(),
            current: e.current,
            running: e.running,
            unread: e.unread,
            tab: e.tab,
            group: e.group.into(),
            folder: e.folder.into(),
            pinned: e.pinned,
            project: e.project.into(),
        })
        .collect();
    app.set_vibe_chats(ModelRc::new(VecModel::from(list)));
    // Picks no longer listed (archived, searched away) are dropped.
    let count = VIBE_PICKED.with(|p| {
        let mut p = p.borrow_mut();
        p.retain(|id| shown.iter().any(|e| !e.header && e.id == *id));
        p.len()
    });
    app.set_vibe_picked_count(count as i32);
    VIBE_ENTRIES.with(|v| *v.borrow_mut() = shown);
}

/// Keyboard navigation in the Vibe sidebar: ↑/↓ moves selection
/// across conversation rows, Enter opens it, F2 renames it.
fn vibe_sidebar_nav(app: &AppWindow, cmd: &str) {
    let chats: Vec<vibe::Entry> = VIBE_ENTRIES.with(|v| v.borrow().iter().filter(|e| !e.header).cloned().collect());
    if chats.is_empty() {
        return;
    }
    let picked = VIBE_PICKED.with(|p| p.borrow().first().cloned());
    let cur_idx = picked
        .as_deref()
        .and_then(|id| chats.iter().position(|e| e.id == id))
        .or_else(|| chats.iter().position(|e| e.current))
        .unwrap_or(0);
    match cmd {
        "up" | "down" => {
            let next = if cmd == "up" {
                cur_idx.saturating_sub(1)
            } else {
                (cur_idx + 1).min(chats.len() - 1)
            };
            let id = chats[next].id.clone();
            VIBE_PICKED.with(|p| *p.borrow_mut() = vec![id]);
            let shown = VIBE_ENTRIES.with(|v| v.borrow().clone());
            show_vibe_chats(app, shown, vibe::now());
        }
        "open" => {
            let c = &chats[cur_idx];
            if c.folder.is_empty() {
                plugins::with(|p| p.action(&format!("open_session:{}", c.id)));
            } else {
                plugins::with(|p| {
                    p.set_value("project_from", serde_json::Value::String(c.folder.clone()));
                    p.action(&format!("open_session_in:{}", c.id));
                });
            }
        }
        "rename" => {
            let c = chats[cur_idx].clone();
            ask_text(app, "Rename Chat", "Chat title", "Rename", &c.title, move |_, t| {
                plugins::with(|p| {
                    p.set_value("rename_title", serde_json::Value::String(t));
                    p.action(&format!("rename_session:{}", c.id));
                });
            });
        }
        _ => {}
    }
}

/// Shows the picked rows as picked (in place, the list isn't rebuilt).
fn show_vibe_picks(app: &AppWindow) {
    let picked = VIBE_PICKED.with(|p| p.borrow().clone());
    let model = app.get_vibe_chats();
    for n in 0..model.row_count() {
        if let Some(mut c) = model.row_data(n) {
            let on = !c.header && picked.iter().any(|id| id.as_str() == c.id.as_str());
            if c.selected != on {
                c.selected = on;
                model.set_row_data(n, c);
            }
        }
    }
    app.set_vibe_picked_count(picked.len() as i32);
}

/// The conversations a drag of `id` moves: the picked ones when it's
/// among them, else just it.
fn vibe_moving(id: &str) -> Vec<String> {
    VIBE_PICKED.with(|p| {
        let p = p.borrow();
        if p.iter().any(|x| x == id) { p.clone() } else { vec![id.to_owned()] }
    })
}

/// Dragging conversations in the sidebar, and picking several with ⌘/⇧:
/// what a drop means is `vibe::plan_drop`'s.
fn wire_vibe_chat_drag(app: &AppWindow) {
    app.on_chat_transfer(slint::DataTransfer::from);
    app.on_vibe_drop_ok(in_window!(move |id, onto| {
        let Ok(onto) = usize::try_from(onto) else { return false };
        !id.is_empty() && VIBE_ENTRIES.with(|v| vibe::plan_drop(&v.borrow(), &vibe_moving(&id), onto).is_some())
    }));
    let weak = app.as_weak();
    app.on_vibe_chat_dropped(in_window!(move |id, onto| {
        let app = weak.unwrap();
        let Ok(onto) = usize::try_from(onto) else { return };
        let Some(steps) = VIBE_ENTRIES.with(|v| vibe::plan_drop(&v.borrow(), &vibe_moving(&id), onto)) else { return };
        plugins::with(|p| {
            for step in steps {
                for (key, value) in step.values {
                    p.set_value(key, serde_json::Value::String(value));
                }
                p.action(&step.action);
            }
        });
        VIBE_PICKED.with(|p| p.borrow_mut().clear());
        show_vibe_picks(&app);
        refresh_plugin_panel(&app);
    }));
    let weak = app.as_weak();
    app.on_vibe_chat_pick(in_window!(move |index, range| {
        let app = weak.unwrap();
        let entries = VIBE_ENTRIES.with(|v| v.borrow().clone());
        let row = usize::try_from(index).ok().and_then(|n| entries.get(n).map(|e| (n, e))).filter(|(_, e)| !e.header);
        // -1 (a plain click): none picked.
        let Some((at, e)) = row else {
            VIBE_PICKED.with(|p| p.borrow_mut().clear());
            show_vibe_picks(&app);
            return;
        };
        let anchor = VIBE_PICK_ANCHOR.with(|a| a.borrow().clone());
        let from = entries.iter().position(|x| !x.header && x.id == anchor).filter(|_| range);
        VIBE_PICKED.with(|p| {
            let mut p = p.borrow_mut();
            match from {
                // ⇧: every row from the last picked to this one.
                Some(from) => {
                    for x in &entries[from.min(at)..=from.max(at)] {
                        if !x.header && !p.contains(&x.id) {
                            p.push(x.id.clone());
                        }
                    }
                }
                None => match p.iter().position(|x| *x == e.id) {
                    Some(n) => {
                        p.remove(n);
                    }
                    None => p.push(e.id.clone()),
                },
            }
        });
        VIBE_PICK_ANCHOR.with(|a| *a.borrow_mut() = e.id.clone());
        show_vibe_picks(&app);
    }));
}

/// Copies the `korupsi://` link that opens conversation `id` of `folder`.
fn copy_chat_link(app: &AppWindow, id: &str, folder: &std::path::Path) {
    let copied = arboard::Clipboard::new().and_then(|mut cb| cb.set_text(chat_links::session_link(id, folder))).is_ok();
    app.set_status(if copied { "Copied the chat's link".into() } else { "Couldn't copy the link".into() });
}

/// What the row menu can do to several picked conversations at once.
fn vibe_action_for_many(action: &str) -> bool {
    matches!(action, "pin" | "settle" | "unsettle" | "unsnooze" | "group-new" | "group-clear" | "archive" | "snooze-custom")
        || ["group:", "snooze:", "project:"].iter().any(|p| action.starts_with(p))
}

/// As the macOS sidebar's row menu; each pick is a Makelar Code action.
fn wire_vibe_chat_menu(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_vibe_chat_action(in_window!(move |action, chat| {
        let app = weak.unwrap();
        let send = |a: String| plugins::with(|p| p.action(&a));
        let id = chat.id.to_string();
        // Picked with others: the menu acts on all of them.
        let many: Vec<VibeChat> = if chat.selected { app.get_vibe_chats().iter().filter(|c| c.selected).collect() } else { Vec::new() };
        if action.as_str() == "deselect" {
            VIBE_PICKED.with(|p| p.borrow_mut().clear());
            show_vibe_picks(&app);
            return;
        }
        if many.len() > 1 && vibe_action_for_many(action.as_str()) {
            act_on_many(&app, action.as_str(), &chat, many);
            return;
        }
        // A project heading's menu.
        if let Some(project) = chat.drop.strip_prefix("project:").filter(|_| chat.header).map(str::to_owned) {
            let pick_folder = |title: &'static str, then: Box<dyn Fn(PathBuf)>| {
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(folder) = rfd::FileDialog::new().set_title(title).pick_folder() {
                        then(korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder));
                    }
                });
            };
            match action.as_str() {
                "project-pin" => send(format!("project_pin:{project}")),
                "project-archive" => send(format!("project_archive:{project}")),
                "project-remove" => send(format!("project_remove:{project}")),
                "project-change" => {
                    // The missing folder, else the main one (the first listed).
                    let from = if chat.missing.is_empty() {
                        plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions").map(|v| vibe::project_folders(v, &project))))
                            .unwrap_or_default()
                            .into_iter()
                            .next()
                            .unwrap_or_default()
                    } else {
                        chat.missing.to_string()
                    };
                    pick_folder(
                        "Change Project Folder",
                        Box::new(move |to| {
                            plugins::with(|p| {
                                p.set_value("project_from", serde_json::Value::String(from.clone()));
                                p.set_value("project_to", serde_json::Value::String(to.display().to_string()));
                                p.action(&format!("project_change:{project}"));
                            })
                        }),
                    );
                }
                "project-add-folder" => pick_folder(
                    "Add Folder to Project",
                    Box::new(move |to| {
                        plugins::with(|p| {
                            p.set_value("project_to", serde_json::Value::String(to.display().to_string()));
                            p.action(&format!("project_folder_add:{project}"));
                        })
                    }),
                ),
                other => {
                    if let Some(icon) = other.strip_prefix("project-icon:") {
                        send(format!("project_icon:{project}:{icon}"));
                    }
                }
            }
            return;
        }
        // A chat group heading's menu.
        if let Some(group) = chat.drop.strip_prefix("group:").filter(|_| chat.header) {
            if let Some(color) = action.strip_prefix("group-color:") {
                send(format!("group_color:{color}:{group}"));
            } else if let Some(icon) = action.strip_prefix("group-icon:") {
                send(format!("group_icon:{icon}:{group}"));
            } else if action.as_str() == "group-tint" {
                send(format!("group_tint:{group}"));
            }
            return;
        }
        match action.as_str() {
            "split-view" => {
                let folder = if chat.folder.is_empty() {
                    WORKSPACE.with(|w| w.borrow().clone()).unwrap_or_else(|| PathBuf::from(app.get_folder_path().as_str()))
                } else {
                    PathBuf::from(chat.folder.as_str())
                };
                split_view_chat(&app, id, folder);
            }
            "pop-out" => {
                let folder = if chat.folder.is_empty() {
                    WORKSPACE.with(|w| w.borrow().clone()).unwrap_or_else(|| PathBuf::from(app.get_folder_path().as_str()))
                } else {
                    PathBuf::from(chat.folder.as_str())
                };
                pop_out_chat(id, folder);
            }
            "copy-link" => {
                let folder = if chat.folder.is_empty() { app.get_folder_path().to_string() } else { chat.folder.to_string() };
                copy_chat_link(&app, &id, std::path::Path::new(&folder));
            }
            "toggle-unread" => send(format!("toggle_unread:{id}")),
            "close-tab" => send(format!("close_tab:{}", chat.tab)),
            "open-tab" => send(format!("open_session_tab:{id}")),
            "rename" => {
                let current = chat.current;
                ask_text(&app, "Rename Conversation", "Conversation title", "Rename", chat.title.as_str(), move |_, title| {
                    // The chat on screen is renamed live; another in its transcript.
                    let (key, a) = if current { ("rename_title", "rename_save".to_owned()) } else { ("history_title", format!("history_rename_save:{id}")) };
                    plugins::with(|p| {
                        p.set_value(key, serde_json::Value::String(title));
                        p.action(&a);
                    });
                });
            }
            "group-new" => ask_text(&app, "New Group", "Group name", "Create", "", move |_, name| {
                plugins::with(|p| p.action(&format!("group_set:{id}:{name}")));
            }),
            "group-clear" => send(format!("group_clear:{id}")),
            "archive" => {
                send(format!("archive:{id}"));
                show_undo(&app, &format!("Archived “{}”", chat.title), &format!("unarchive:{id}"));
            }
            // The multi-project sidebar.
            "pin" => {
                send(format!("pin:{id}"));
                if chat.pinned {
                    show_undo(&app, &format!("Unpinned “{}”", chat.title), &format!("pin:{id}"));
                }
            }
            // Pins in an order of your own, as now shown.
            "pin-up" | "pin-down" => {
                let shown: Vec<String> = app.get_vibe_chats().iter().filter(|c| !c.header && c.pinned).map(|c| c.id.to_string()).collect();
                let dir = if action.as_str() == "pin-up" { "up" } else { "down" };
                plugins::with(|p| {
                    p.set_value("pins_shown", serde_json::Value::String(shown.join("\n")));
                    p.action(&format!("pin_move:{dir}:{id}"));
                });
            }
            // Settle and snooze, each undoable for a while.
            "settle" => {
                send(format!("settle:{id}"));
                show_undo(&app, &format!("Settled “{}”", chat.title), &format!("unsettle:{id}"));
            }
            "unsettle" => send(format!("unsettle:{id}")),
            "unsnooze" => send(format!("unsnooze:{id}")),
            "never-settle" => send(format!("never_settle:{id}")),
            "snooze-custom" => {
                let title = chat.title.to_string();
                ask_text(&app, "Snooze Conversation", "For how long? 2h, 3d, 1w…", "Snooze", "", move |app, len| {
                    plugins::with(|p| p.action(&format!("snooze:{id}:{}", len.trim())));
                    show_undo(app, &format!("Snoozed “{title}”"), &format!("unsnooze:{id}"));
                });
            }
            "open-elsewhere" => open_makelar_link(chat_links::MakelarLink::Session { id: id.clone(), folder: Some(PathBuf::from(chat.folder.as_str())) }),
            "delete" => {
                let text = format!("Delete “{}”? The conversation moves to the Trash.", chat.title);
                dialog::ask(&app, dialog::Level::Warning, "Delete Conversation", &text, &["Delete", "Cancel"], move |choice| {
                    if choice == Some(0) {
                        plugins::with(|p| p.action(&format!("delete_session:{id}")));
                    }
                });
            }
            other => {
                if let Some(group) = other.strip_prefix("group:") {
                    send(format!("group_set:{id}:{group}"));
                } else if let Some(preset) = other.strip_prefix("snooze:") {
                    send(format!("snooze:{id}:{preset}"));
                    show_undo(&app, &format!("Snoozed “{}”", chat.title), &format!("unsnooze:{id}"));
                } else if let Some(project) = other.strip_prefix("project:") {
                    plugins::with(|p| {
                        p.set_value("project_from", serde_json::Value::String(chat.folder.to_string()));
                        p.action(&format!("project_move:{id}:{project}"));
                    });
                }
            }
        }
    }));
}

/// The row menu's `action` on every one of `many` (picked together),
/// with one undo for all of them; then none stays picked.
fn act_on_many(app: &AppWindow, action: &str, chat: &VibeChat, many: Vec<VibeChat>) {
    let n = many.len();
    let ids: Vec<String> = many.iter().map(|c| c.id.to_string()).collect();
    let each = |f: &dyn Fn(&str) -> String| plugins::with(|p| ids.iter().for_each(|id| p.action(&f(id))));
    let undo_all = |app: &AppWindow, text: String, f: &dyn Fn(&str) -> String| {
        show_undo(app, &text, &ids.iter().map(|id| f(id)).collect::<Vec<_>>().join("\n"));
    };
    match action {
        // As the row right-clicked: all pinned, or all unpinned.
        "pin" => {
            let to_pin = !chat.pinned;
            plugins::with(|p| many.iter().filter(|c| c.pinned != to_pin).for_each(|c| p.action(&format!("pin:{}", c.id))));
        }
        "settle" => {
            let ids: Vec<String> = many.iter().filter(|c| !c.running && !c.settled).map(|c| c.id.to_string()).collect();
            plugins::with(|p| ids.iter().for_each(|id| p.action(&format!("settle:{id}"))));
            show_undo(app, &format!("Settled {} conversations", ids.len()), &ids.iter().map(|id| format!("unsettle:{id}")).collect::<Vec<_>>().join("\n"));
        }
        "unsettle" => each(&|id| format!("unsettle:{id}")),
        "unsnooze" => each(&|id| format!("unsnooze:{id}")),
        "group-clear" => each(&|id| format!("group_clear:{id}")),
        "archive" => {
            let ids: Vec<String> = many.iter().filter(|c| !c.running && c.folder.is_empty()).map(|c| c.id.to_string()).collect();
            plugins::with(|p| ids.iter().for_each(|id| p.action(&format!("archive:{id}"))));
            show_undo(app, &format!("Archived {} conversations", ids.len()), &ids.iter().map(|id| format!("unarchive:{id}")).collect::<Vec<_>>().join("\n"));
        }
        "group-new" => {
            let ids: Vec<String> = many.iter().filter(|c| c.folder.is_empty()).map(|c| c.id.to_string()).collect();
            ask_text(app, "New Group", "Group name", "Create", "", move |_, name| {
                plugins::with(|p| ids.iter().for_each(|id| p.action(&format!("group_set:{id}:{name}"))));
            });
        }
        "snooze-custom" => {
            let ids = ids.clone();
            ask_text(app, "Snooze Conversations", "For how long? 2h, 3d, 1w…", "Snooze", "", move |app, len| {
                plugins::with(|p| ids.iter().for_each(|id| p.action(&format!("snooze:{id}:{}", len.trim()))));
                show_undo(app, &format!("Snoozed {} conversations", ids.len()), &ids.iter().map(|id| format!("unsnooze:{id}")).collect::<Vec<_>>().join("\n"));
            });
        }
        other => {
            if let Some(group) = other.strip_prefix("group:") {
                plugins::with(|p| many.iter().filter(|c| c.folder.is_empty()).for_each(|c| p.action(&format!("group_set:{}:{group}", c.id))));
            } else if let Some(preset) = other.strip_prefix("snooze:") {
                each(&|id| format!("snooze:{id}:{preset}"));
                undo_all(app, format!("Snoozed {n} conversations"), &|id| format!("unsnooze:{id}"));
            } else if let Some(project) = other.strip_prefix("project:") {
                plugins::with(|p| {
                    for c in &many {
                        p.set_value("project_from", serde_json::Value::String(c.folder.to_string()));
                        p.action(&format!("project_move:{}:{project}", c.id));
                    }
                });
            }
        }
    }
    VIBE_PICKED.with(|p| p.borrow_mut().clear());
    show_vibe_picks(app);
}

// ── Undo toast ──────────────────────────────────────────────

window_local! {
    /// The toast's Undo: the plugin action that takes the last one back,
    /// and which toast it is (a newer one outlives an older's timer).
    static UNDO: RefCell<(u64, String)> = const { RefCell::new((0, String::new())) };
}

/// How long the toast stays.
const UNDO_FOR: Duration = Duration::from_secs(5);

/// "Archived “x”  Undo" at the bottom of the window for five seconds;
/// Undo runs `undo` (Makelar Code actions, one per line).
/// File ▸ Quit / ⌘Q, through Hold ⌘Q to Quit (quit_hold.rs).
fn quit_pressed(app: &AppWindow) {
    use quit_hold::Step;
    let mode = quit_hold::Mode::from_name(&format::prefs().quit_confirm);
    let can_poll = quit_hold::cmd_q_down().is_some();
    let step = quit_hold::STATE.with(|q| q.borrow_mut().press(mode, std::time::Instant::now(), quit_hold::from_key(), can_poll));
    match step {
        Step::Quit => {
            let _ = slint::quit_event_loop();
        }
        Step::Hint(text) => {
            let hint = app.global::<QuitHint>();
            hint.set_text(text.into());
            hint.set_shown(true);
            let weak = app.as_weak();
            if mode == quit_hold::Mode::Hold && can_poll {
                // Poll the key until it's let go (quit_hold::poll).
                let timer = std::rc::Rc::new(slint::Timer::default());
                let keep = timer.clone();
                timer.start(slint::TimerMode::Repeated, quit_hold::POLL, in_window!(move || {
                    let down = quit_hold::cmd_q_down().unwrap_or(false);
                    let step = quit_hold::STATE.with(|q| q.borrow_mut().poll(std::time::Instant::now(), down));
                    let Some(app) = weak.upgrade() else { return keep.stop() };
                    let hint = app.global::<QuitHint>();
                    match step {
                        Step::Wait => {}
                        Step::Hint(text) => hint.set_text(text.into()),
                        Step::Quit => {
                            keep.stop();
                            let _ = slint::quit_event_loop();
                        }
                        Step::Cancel => {
                            keep.stop();
                            hint.set_shown(false);
                        }
                    }
                }));
            } else {
                let window = if mode == quit_hold::Mode::Hold { quit_hold::HOLD } else { quit_hold::DOUBLE_PRESS };
                slint::Timer::single_shot(window + Duration::from_millis(20), in_window!(move || {
                    if quit_hold::STATE.with(|q| q.borrow_mut().expire(std::time::Instant::now(), window)) {
                        if let Some(app) = weak.upgrade() {
                            app.global::<QuitHint>().set_shown(false);
                        }
                    }
                }));
            }
        }
        Step::Wait | Step::Cancel => {}
    }
}

fn show_undo(app: &AppWindow, text: &str, undo: &str) {
    let n = UNDO.with(|u| {
        let mut u = u.borrow_mut();
        u.0 += 1;
        u.1 = undo.to_owned();
        u.0
    });
    let toast = app.global::<UndoToast>();
    toast.set_text(text.into());
    toast.set_shown(true);
    let weak = app.as_weak();
    slint::Timer::single_shot(UNDO_FOR, in_window!(move || {
        if UNDO.with(|u| u.borrow().0) == n {
            if let Some(app) = weak.upgrade() {
                app.global::<UndoToast>().set_shown(false);
            }
        }
    }));
}

fn wire_undo_toast(app: &AppWindow) {
    let weak = app.as_weak();
    app.global::<UndoToast>().on_undo(in_window!(move || {
        let action = UNDO.with(|u| std::mem::take(&mut u.borrow_mut().1));
        if !action.is_empty() {
            // One action per line (several conversations at once).
            plugins::with(|p| action.lines().for_each(|a| p.action(a)));
        }
        if let Some(app) = weak.upgrade() {
            app.global::<UndoToast>().set_shown(false);
        }
    }));
    let weak = app.as_weak();
    app.global::<UndoToast>().on_dismiss(in_window!(move || {
        UNDO.with(|u| u.borrow_mut().1.clear());
        if let Some(app) = weak.upgrade() {
            app.global::<UndoToast>().set_shown(false);
        }
    }));
}

// ── Find in Chat ────────────────────────────────────────────

window_local! {
    /// The body rows holding the text looked for, and the one shown.
    static CHAT_FIND_HITS: RefCell<(Vec<usize>, usize)> = const { RefCell::new((Vec::new(), 0)) };
}

fn open_chat_find(app: &AppWindow) {
    // Its field takes focus as the bar opens.
    app.global::<ChatFind>().set_shown(true);
    chat_find_update(app);
}

fn close_chat_find(app: &AppWindow) {
    app.global::<ChatFind>().set_shown(false);
    CHAT_FIND_HITS.with(|h| *h.borrow_mut() = (Vec::new(), 0));
    CHAT_SELECT.with(|s| s.borrow_mut().range = None);
    show_chat_selection(app);
}

fn wire_chat_find(app: &AppWindow) {
    let find = app.global::<ChatFind>();
    let weak = app.as_weak();
    find.on_edited(in_window!(move || {
        if let Some(app) = weak.upgrade() {
            chat_find_update(&app);
        }
    }));
    let weak = app.as_weak();
    find.on_step(in_window!(move |back| {
        if let Some(app) = weak.upgrade() {
            chat_find_step(&app, back);
        }
    }));
    let weak = app.as_weak();
    find.on_close(in_window!(move || {
        if let Some(app) = weak.upgrade() {
            close_chat_find(&app);
        }
    }));
    let weak = app.as_weak();
    find.on_ask_side(in_window!(move || {
        if let Some(app) = weak.upgrade() {
            act_on_chat_selection(&app, SelAction::AskSide);
        }
    }));
    let weak = app.as_weak();
    find.on_copied(in_window!(move || {
        if let Some(app) = weak.upgrade() {
            chat_words_copied(&app);
        }
    }));
    let weak = app.as_weak();
    find.on_cite(in_window!(move || {
        if let Some(app) = weak.upgrade() {
            act_on_chat_selection(&app, SelAction::Cite);
        }
    }));
}

/// Go to Source: the newest earlier row holding what the
/// selection quotes, found as Find in Chat finds it (older pages too).
fn go_to_cited(app: &AppWindow, text: &str, first: usize) {
    let Some(query) = chat_select::cite_query(text) else { return app.set_status("Nothing in the selection to look for".into()) };
    let find = app.global::<ChatFind>();
    find.set_text(query.as_str().into());
    find.set_shown(true);
    let hits = BODY_ROWS.with(|rows| chat_select::find(&rows.borrow(), &query));
    let before: Vec<usize> = hits.iter().copied().filter(|&r| r < first).collect();
    if before.is_empty() {
        CHAT_FIND_HITS.with(|h| *h.borrow_mut() = (hits, 0));
        if !chat_find_older(app) {
            chat_find_show(app);
        }
        return;
    }
    let at = hits.iter().position(|&r| r == *before.last().unwrap()).unwrap_or(0);
    CHAT_FIND_HITS.with(|h| *h.borrow_mut() = (hits, at));
    chat_find_show(app);
}

/// The rows holding the text, again (it changed); the first at or after
/// the view's top is shown.
fn chat_find_update(app: &AppWindow) {
    let query = app.global::<ChatFind>().get_text().to_string();
    let hits = BODY_ROWS.with(|rows| chat_select::find(&rows.borrow(), &query));
    let top = CHAT.with(|c| {
        let c = c.borrow();
        c.tops().partition_point(|&t| t < c.y)
    });
    let at = hits.iter().position(|&r| r >= top).unwrap_or(0);
    CHAT_FIND_HITS.with(|h| *h.borrow_mut() = (hits, at));
    chat_find_show(app);
}

/// The next (or previous) row holding the text, wrapping around.
fn chat_find_step(app: &AppWindow, back: bool) {
    if !app.global::<ChatFind>().get_shown() {
        return open_chat_find(app);
    }
    // Back from the first hit (or none here): the older, unloaded part.
    let at_first = CHAT_FIND_HITS.with(|h| h.borrow().1 == 0 || h.borrow().0.is_empty());
    if back && at_first && chat_find_older(app) {
        return;
    }
    CHAT_FIND_HITS.with(|h| {
        let mut h = h.borrow_mut();
        let n = h.0.len();
        if n > 0 {
            h.1 = if back { (h.1 + n - 1) % n } else { (h.1 + 1) % n };
        }
    });
    chat_find_show(app);
}

/// Asks Makelar Code for the newest older message holding the text;
/// once the chat shows it, it's the hit. False when Find has no text.
fn chat_find_older(app: &AppWindow) -> bool {
    let query = app.global::<ChatFind>().get_text().to_string();
    if query.trim().is_empty() {
        return false;
    }
    let before = BODY_ROWS.with(|rows| rows.borrow().first().map(Rc::as_ptr));
    plugins::with(|p| {
        p.set_value("chat_find_query", serde_json::Value::String(query));
        p.action("chat_find_older");
    });
    app.global::<ChatFind>().set_status("Searching earlier…".into());
    // The rows change once the plugin moved its window: then show the
    // last hit (the window ends at it). Nothing in 2 s: none older.
    let weak = app.as_weak();
    let tries = Rc::new(std::cell::Cell::new(0));
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), in_window!(move || {
        tries.set(tries.get() + 1);
        let Some(app) = weak.upgrade() else { return keep.stop() };
        let now = BODY_ROWS.with(|rows| rows.borrow().first().map(Rc::as_ptr));
        if now != before {
            keep.stop();
            let query = app.global::<ChatFind>().get_text().to_string();
            let hits = BODY_ROWS.with(|rows| chat_select::find(&rows.borrow(), &query));
            let last = hits.len().saturating_sub(1);
            CHAT_FIND_HITS.with(|h| *h.borrow_mut() = (hits, last));
            chat_find_show(&app);
        } else if tries.get() >= 20 {
            keep.stop();
            chat_find_show(&app);
        }
    }));
    true
}

/// The shown hit selected (so Quote and ⌘C take it) and scrolled to, a
/// third down the view; "2 of 5" in the bar.
fn chat_find_show(app: &AppWindow) {
    let (hit, count, at) = CHAT_FIND_HITS.with(|h| {
        let h = h.borrow();
        (h.0.get(h.1).copied(), h.0.len(), h.1)
    });
    let find = app.global::<ChatFind>();
    let empty = find.get_text().trim().is_empty();
    find.set_status(match (empty, count) {
        (true, _) => SharedString::new(),
        (false, 0) => "No results".into(),
        (false, n) => format!("{} of {n}", at + 1).into(),
    });
    CHAT_SELECT.with(|s| s.borrow_mut().range = hit.map(|r| (r, r)));
    show_chat_selection(app);
    if let Some(row) = hit {
        CHAT.with(|c| {
            let mut c = c.borrow_mut();
            let top = c.tops().get(row).copied().unwrap_or(0.0);
            let room = (c.total() - c.h).max(0.0);
            c.scroll_request = Some((top - c.h / 3.0).clamp(0.0, room));
        });
        place_body(app);
    }
}

/// Ask in Side Chat: the selected chat rows, quoted in the
/// side chat's box with the pane open, for a question under them.
fn ask_selection_in_side_chat(app: &AppWindow, text: &str) -> bool {
    plugins::with(|p| {
        p.set_value("side_input", serde_json::Value::String(chat_select::quote_into("", text)));
        p.action("side_open");
    });
    refresh_plugin_panel(app);
    app.set_status("In the side chat: ask about it under the quote".into());
    true
}

// ── Connect Phone ────────────────────────────────────────────────────────

/// The bridge a phone drives (korupsi-phone): one per app, its token and
/// folder kept in the settings folder's phone.json.
fn phone() -> &'static korupsi_phone::Bridge {
    static BRIDGE: std::sync::OnceLock<korupsi_phone::Bridge> = std::sync::OnceLock::new();
    BRIDGE.get_or_init(|| {
        let dir = recent::settings_dir().unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&dir);
        let bridge = korupsi_phone::Bridge::new(dir.join("phone.json"));
        bridge.set_desktop_handler(|cmd| {
            let _ = slint::invoke_from_event_loop(move || handle_phone_desktop_command(cmd));
        });
        bridge
    })
}

/// Forwards a `_phone` snapshot published by Makelar Code in the current window
/// straight into the `korupsi-phone` bridge for immediate broadcast to phones.
pub(crate) fn handle_plugin_phone_snapshot(value: serde_json::Value) {
    let ws = WORKSPACE
        .with(|w| w.borrow().clone())
        .or_else(|| value["workspace"].as_str().filter(|s| !s.is_empty()).map(PathBuf::from));
    let Some(workspace) = ws else { return };
    let snap = korupsi_phone::DesktopWorkspaceSnapshot::from_phone_value(workspace, &value);
    phone().update_desktop_state(window::current(), snap);
}

fn find_window_for_workspace(target: &std::path::Path) -> Option<u32> {
    let target = korupsi_phone::desktop::canonical_workspace(target);
    open_windows().into_iter().find(|&id| {
        let _w = window::enter(id);
        WORKSPACE.with(|w| {
            w.borrow()
                .as_deref()
                .is_some_and(|p| korupsi_phone::desktop::canonical_workspace(p) == target)
        })
    })
}

fn handle_phone_desktop_command(cmd: korupsi_phone::DesktopCommand) {
    use korupsi_phone::DesktopCommand;
    match cmd {
        DesktopCommand::PhoneCountChanged(count) => {
            let enabled = count > 0;
            plugins::set_phone_sync_active(enabled);
            for id in open_windows() {
                let _w = window::enter(id);
                plugins::with(|p| {
                    if p.panel.is_some() {
                        p.editor_event(serde_json::json!({ "type": "phone:sync", "enabled": enabled }));
                    }
                });
            }
        }
        DesktopCommand::SendChat { workspace, session_id, text, files } => {
            let Some(id) = find_window_for_workspace(&workspace) else { return };
            let _w = window::enter(id);
            let file_strings: Vec<String> = files.iter().map(|f| f.to_string_lossy().into_owned()).collect();
            plugins::with(|p| {
                p.editor_event(serde_json::json!({
                    "type": "phone:send",
                    "sessionId": session_id,
                    "text": text,
                    "files": file_strings,
                }));
            });
        }
        DesktopCommand::Interrupt { workspace, session_id } => {
            let Some(id) = find_window_for_workspace(&workspace) else { return };
            let _w = window::enter(id);
            plugins::with(|p| {
                p.editor_event(serde_json::json!({
                    "type": "phone:interrupt",
                    "sessionId": session_id,
                }));
            });
        }
        DesktopCommand::SetPin { workspace, session_id, pinned } => {
            let Some(id) = find_window_for_workspace(&workspace) else { return };
            let _w = window::enter(id);
            plugins::with(|p| {
                p.editor_event(serde_json::json!({
                    "type": "phone:pin",
                    "sessionId": session_id,
                    "pinned": pinned,
                }));
            });
        }
        DesktopCommand::AnswerPermission { workspace, session_id, request_id, allow } => {
            let Some(id) = find_window_for_workspace(&workspace) else { return };
            let _w = window::enter(id);
            plugins::with(|p| {
                p.editor_event(serde_json::json!({
                    "type": "phone:permission",
                    "sessionId": session_id,
                    "requestId": request_id,
                    "allow": allow,
                }));
            });
        }
    }
}

/// Window ▸ Connect Phone…, the Vibe footer's phone and the status bar's:
/// starts with the app once paired; the window shows the QR and the code.
fn wire_phone(app: &AppWindow) {
    phone().start_if_paired();
    let weak = app.as_weak();
    app.on_phone_action(in_window!(move |action| {
        let app = weak.unwrap();
        let bridge = phone();
        match action.as_str() {
            "open" => {
                bridge.start();
                // The relay's form starts as saved (later edits are the user's).
                let relay = bridge.relay_config().unwrap_or_default();
                app.set_phone_relay_target(relay.target.into());
                app.set_phone_relay_port(if relay.remote_port == 0 { String::new() } else { relay.remote_port.to_string() }.into());
                app.set_phone_relay_url(relay.public_url.into());
                app.set_phone_open(true);
            }
            "relay-save" => {
                let config = korupsi_phone::relay::RelayConfig {
                    target: app.get_phone_relay_target().trim().to_owned(),
                    remote_port: app.get_phone_relay_port().trim().parse().unwrap_or(0),
                    public_url: app.get_phone_relay_url().trim().to_owned(),
                };
                if let Err(e) = bridge.set_relay(Some(config)) {
                    dialog::tell(&app, dialog::Level::Warning, "Relay", &e);
                }
            }
            "relay-off" => {
                let _ = bridge.set_relay(None);
            }
            "close" => app.set_phone_open(false),
            "start" => bridge.start(),
            "stop" => bridge.stop(),
            "new-code" => bridge.code().renew(),
            "copy-link" => {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(bridge.pair_url());
                }
            }
            "choose-folder" => {
                if let Some(dir) = rfd::FileDialog::new().set_directory(bridge.folder()).pick_folder() {
                    bridge.set_folder(dir);
                }
            }
            "reset" => {
                let weak = app.as_weak();
                let text = "Phones paired with this computer are disconnected and have to scan the new code.";
                dialog::ask(&app, dialog::Level::Warning, "Reset Pairing", text, &["Reset", "Cancel"], move |choice| {
                    if choice == Some(0) {
                        phone().reset_pairing();
                        if let Some(app) = weak.upgrade() {
                            refresh_phone(&app);
                        }
                    }
                });
            }
            other => {
                if let Some(id) = other.strip_prefix("scope:") {
                    if let Some(d) = bridge.devices().into_iter().find(|d| d.id == id) {
                        bridge.set_device_scope(id, d.scope.next());
                    }
                } else if let Some(id) = other.strip_prefix("revoke:") {
                    let Some(d) = bridge.devices().into_iter().find(|d| d.id == id) else { return };
                    let text = if id == korupsi_phone::devices::LEGACY {
                        "Phones on an older Korupsi app share the QR code's key. They are disconnected and the QR code changes; phones that paired with a newer app stay paired.".to_owned()
                    } else {
                        format!("\"{}\" is disconnected and has to pair again to connect. Other phones stay paired.", d.name)
                    };
                    let (weak, id) = (app.as_weak(), id.to_owned());
                    dialog::ask(&app, dialog::Level::Warning, "Revoke Phone", &text, &["Revoke", "Cancel"], move |choice| {
                        if choice == Some(0) {
                            phone().revoke_device(&id);
                            if let Some(app) = weak.upgrade() {
                                refresh_phone(&app);
                            }
                        }
                    });
                }
            }
        }
        refresh_phone(&app);
    }));
    refresh_phone(app);
    // Who is connected, and the code's countdown, once a second.
    let weak = app.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), in_window!(move || {
        if let Some(app) = weak.upgrade() {
            refresh_phone(&app);
        }
    }));
    keep_timer(timer);
}

fn refresh_phone(app: &AppWindow) {
    window_local! {
        /// The pairing link the QR shows (redrawn only when it changes).
        static QR_FOR: RefCell<String> = const { RefCell::new(String::new()) };
    }
    use korupsi_phone::Status;
    let bridge = phone();
    let phones = bridge.phones();
    let status = bridge.status();
    let (state, text) = match &status {
        Status::Stopped => (0, "Off".to_owned()),
        Status::Failed(e) => (3, format!("Not running: {e}")),
        Status::Listening if phones.is_empty() => (1, "Waiting for a phone…".to_owned()),
        Status::Listening if phones.len() == 1 => (2, "Connected".to_owned()),
        Status::Listening => (2, format!("{} phones connected", phones.len())),
    };
    app.set_phone_state(state);
    app.set_phone_status(text.into());
    if !app.get_phone_open() {
        return;
    }
    let listening = status == Status::Listening;
    app.set_phone_address(if listening { format!("{}:{}", korupsi_phone::net::lan_address(), phone().port()) } else { "—".into() }.into());
    app.set_phone_name(korupsi_phone::net::local_host_name().unwrap_or_default().into());
    use korupsi_phone::relay::RelayStatus;
    let (relay_state, relay_text) = match bridge.relay_status() {
        RelayStatus::Off => (0, String::new()),
        RelayStatus::Connecting => (1, "Connecting…".to_owned()),
        RelayStatus::Up => (2, format!("On via {}", bridge.relay_config().map(|r| r.server()).unwrap_or_default())),
        RelayStatus::Failed(why) => (3, why),
    };
    app.set_phone_relay_state(relay_state);
    app.set_phone_relay_status(relay_text.into());
    let tailnet = korupsi_phone::net::tailscale().filter(|_| listening);
    app.set_phone_tailscale(tailnet.map(|t| format!("{}:{}", t.host(), phone().port())).unwrap_or_default().into());
    let now = korupsi_phone::devices::now();
    let devices: Vec<PhoneDevice> = bridge
        .devices()
        .into_iter()
        .map(|d| PhoneDevice {
            id: d.id.into(),
            name: d.name.into(),
            scope: d.scope.label().into(),
            detail: if d.connected { "Connected".into() } else { format!("Last seen {}", korupsi_phone::devices::ago(d.last_seen, now)).into() },
            connected: d.connected,
        })
        .collect();
    if app.get_phone_devices().iter().ne(devices.iter().cloned()) {
        app.set_phone_devices(slint::ModelRc::new(slint::VecModel::from(devices)));
    }
    let folder = bridge.folder();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let shown = home.as_ref().and_then(|h| folder.strip_prefix(h).ok()).map_or_else(
        || folder.display().to_string(),
        |rest| format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
    );
    app.set_phone_folder(shown.into());
    let (code, expires) = bridge.code().current();
    app.set_phone_code(format!("{} {}", &code[..3.min(code.len())], &code[3.min(code.len())..]).into());
    let left = expires.saturating_duration_since(Instant::now()).as_secs();
    app.set_phone_expires(format!("{}:{:02}", left / 60, left % 60).into());
    let url = bridge.pair_url();
    if QR_FOR.with(|q| *q.borrow() != url) {
        if let Ok(qr) = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M) {
            let svg = qr.render::<qrcode::render::svg::Color>().quiet_zone(false).min_dimensions(196, 196).build();
            if let Ok(image) = slint::Image::load_from_svg_data(svg.as_bytes()) {
                app.set_phone_qr(image);
                QR_FOR.with(|q| *q.borrow_mut() = url);
            }
        }
    }
}

fn confirm_trash(app: &AppWindow, state: &Rc<RefCell<State>>, path: PathBuf) {
    let (weak, state) = (app.as_weak(), state.clone());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let text = format!("Move \"{name}\" to the Trash? Unsaved changes in its open tabs are lost.");
    dialog::ask(app, dialog::Level::Warning, "Move to Trash", &text, &["Move to Trash", "Cancel"], move |choice| {
        if choice != Some(0) {
            return;
        }
        let Some(app) = weak.upgrade() else { return };
        let mut s = state.borrow_mut();
        match trash::delete(&path) {
            Ok(()) => {
                s.join_panes();
                while let Some(i) = s.editors.iter().position(|e| e.path.as_deref().is_some_and(|p| p.starts_with(&path))) {
                    let mut editor = s.editors.remove(i);
                    editor.close();
                }
                s.active = s.active.min(s.editors.len().saturating_sub(1));
                s.status = format!("Moved {name} to the Trash");
            }
            Err(e) => s.status = format!("Can't move {name} to the Trash: {e}"),
        }
        refresh_files(&app, &s);
        refresh_editor(&app, &s);
    });
}

/// Shows `path` selected in Finder / File Explorer / the file manager.
fn reveal(path: &std::path::Path) {
    korupsi_plugin_sdk::sys::reveal(path);
}

/// The folder Vibe's chat works in: its worktree, else the workspace.
fn chat_folder(root: &std::path::Path) -> PathBuf {
    let bar = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default();
    if bar.worktree_dir.is_empty() { root.to_path_buf() } else { PathBuf::from(bar.worktree_dir) }
}

/// Open in ▸ `editor`: `path` (at `line`) in another code editor.
fn open_in_editor(app: &AppWindow, editor: &str, path: &std::path::Path, line: Option<usize>) {
    let opened = open_in::by_name(editor).map(|e| e.open(path, line));
    match opened {
        Some(Ok(())) => {}
        Some(Err(e)) => app.set_status(format!("Couldn't open {editor}: {e}").into()),
        None => app.set_status(format!("{editor} isn't installed here").into()),
    }
}

/// Shows the Open Folder dialog. Deferred to its own turn of the event loop:
/// the native dialog runs a nested loop, which must not find `State` borrowed.
fn pick_folder(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let (weak, state) = (app.as_weak(), state.clone());
    slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
        let start = state.borrow().root.clone();
        let asked = Instant::now();
        let picked = rfd::FileDialog::new().set_title("Open Folder").set_directory(&start).pick_folder();
        let Some(app) = weak.upgrade() else { return };
        match picked {
            Some(folder) => switch_folder(&app, &state, folder),
            // Linux with neither a file chooser portal nor zenity: rfd
            // answers at once without showing anything (a person can't
            // cancel that fast). The folder is typed instead.
            None if cfg!(all(unix, not(target_os = "macos"))) && asked.elapsed() < Duration::from_millis(250) => {
                let state = state.clone();
                ask_text(&app, "Open Folder", "Folder path", "Open", &start.to_string_lossy(), move |app, path| {
                    let path = PathBuf::from(path);
                    if path.is_dir() {
                        switch_folder(app, &state, path);
                    } else {
                        app.set_status(format!("{} isn't a folder", path.display()).into());
                    }
                });
            }
            None => {}
        }
    }));
}

/// Another window that has `folder` open in the same mode (Lock In, Vibe,
/// or Agent), if any.
fn window_on(folder: &std::path::Path, mode: WorkspaceMode) -> Option<AppWindow> {
    let here = window::current();
    WINDOWS.with(|w| {
        w.borrow()
            .iter()
            .filter(|(id, app)| *id != here && !app.get_welcome() && current_mode(app) == mode)
            .find(|(id, _)| {
                let _w = window::enter(*id);
                WORKSPACE.with(|r| r.borrow().as_deref() == Some(folder))
            })
            .map(|(_, app)| app.clone_strong())
    })
}

/// Brings `app`'s window to the front: out of the Dock / taskbar if
/// minimized, and to its desktop (on macOS a full-screen window's Space).
/// Wayland lets no app raise its own window: there the compositor is asked
/// to (xdg-activation), which most show as "ready" instead.
fn bring_to_front(app: &AppWindow) {
    use slint::winit_030::WinitWindowAccessor;
    app.window().with_winit_window(|w| {
        if w.is_minimized() == Some(true) {
            w.set_minimized(false);
        }
        w.focus_window();
        #[cfg(target_os = "linux")]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if w.window_handle().is_ok_and(|h| matches!(h.as_raw(), RawWindowHandle::Wayland(_))) {
                w.request_user_attention(Some(slint::winit_030::winit::window::UserAttentionType::Informational));
            }
        }
    });
}

fn switch_folder(app: &AppWindow, state: &Rc<RefCell<State>>, folder: PathBuf) {
    // A folder already open in this mode in another window: that window
    // comes up instead of a second copy.
    let folder = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
    let mode = current_mode(app);
    if let Some(other) = window_on(&folder, mode) {
        let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        app.set_status(format!("{name} is already open in {} in another window", mode.label()).into());
        bring_to_front(&other);
        return;
    }
    // Leaving the welcome page: the workspace opens in the mode picked there.
    if app.get_welcome() {
        app.set_welcome(false);
        switch_folder(app, state, folder);
        set_mode(app, state, current_mode(app));
        return;
    }
    let mut s = state.borrow_mut();
    let switched = s.open_folder(folder);
    if switched {
        HAS_PROJECT_FOLDER.with(|h| h.set(true));
        WORKSPACE.with(|w| *w.borrow_mut() = Some(s.root.clone()));
        app.set_selected_path("".into());
        refresh_files(app, &s);
        refresh_recent(app, &s);
        // Shells were started in the old folder: a shown panel restarts here.
        if app.get_term_visible() {
            start_terminal(app, s.root.clone());
        } else {
            for id in TERMINALS.with(|t| t.take()) {
                editor_core::terminal::close(id);
            }
        }
        app.set_search_results(ModelRc::default());
        app.set_search_summary(SharedString::new());
        match app.get_sidebar_mode() {
            2 => refresh_git(app, &s.root),
            3 => refresh_debug(app, &s.root),
            _ => {}
        }
    }
    refresh_editor(app, &s);
    drop(s);
    if switched {
        reopen_panel_in_new_folder(app, state);
    }
}

/// A plugin works in the folder it was started for: after a folder switch
/// the open panel's plugin starts again there, so Vibe's chat list, Agent's
/// bots and a Lock In side panel follow the new folder (the old instance stops).
fn reopen_panel_in_new_folder(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let root = state.borrow().root.clone();
    let reopened = plugins::with(|p| {
        let plugin = p.panel.as_ref().map(|panel| panel.plugin.clone())?;
        p.open(plugin, &root);
        Some(())
    });
    if reopened.is_none() {
        return;
    }
    refresh_plugin_panel(app);
    if current_mode(app) == WorkspaceMode::Vibe {
        refresh_branches(app, &state.borrow().root);
    }
}

/// The terminal on screen.
fn active_terminal() -> Option<u64> {
    TERMINALS.with(|t| t.borrow().get(ACTIVE_TERMINAL.with(Cell::get)).copied())
}

/// Closes every terminal and starts one in `cwd` (a new folder).
window_local! {
    /// The folder the window had before Isolation Mode gave it the session's,
    /// and whether a real project folder was open (vs the Welcome screen).
    static PRE_ISOLATION_ROOT: RefCell<Option<(PathBuf, bool)>> = const { RefCell::new(None) };
}

/// The session's own empty folder (in the app's data), with the marker
/// naming its container (`korupsi_isolation::write_marker`), as the
/// window's folder: what the chat and its engines are opened for.
fn enter_isolated_folder(app: &AppWindow, st: &Rc<RefCell<State>>) {
    let Some(container) = workspace_fs::active_container() else { return };
    let sid = app.get_iso_session_id().to_string();
    let dir = korupsi_plugin_sdk::dirs::data_root().unwrap_or_else(std::env::temp_dir).join("isolated-sessions").join(&sid);
    if let Err(e) = korupsi_isolation::write_marker(&dir, &container.0, &container.1, &sid) {
        app.set_status(format!("🔒 Couldn't make the session's folder: {e}").into());
        return;
    }
    let had_folder = HAS_PROJECT_FOLDER.with(Cell::get);
    let mut s = st.borrow_mut();
    let previous = std::mem::replace(&mut s.root, dir.clone());
    PRE_ISOLATION_ROOT.with(|p| {
        p.borrow_mut().get_or_insert((previous, had_folder));
    });
    s.tree = files::Tree::new(dir);
}

/// After Destroy: the session's folder goes. Returns `true` only if a separate
/// trusted host project was restored; if the window came from Welcome or from
/// the untrusted folder that was just isolated, returns to Welcome so nothing
/// ever runs workspace hooks or MCP servers on that untrusted folder.
fn leave_isolated_folder(app: &AppWindow, st: &Rc<RefCell<State>>, isolated_local: Option<&std::path::Path>) -> bool {
    let Some((previous, had_folder)) = PRE_ISOLATION_ROOT.with(|p| p.borrow_mut().take()) else {
        return false;
    };
    let same_as_isolated = isolated_local.is_some_and(|src| {
        let a = korupsi_plugin_sdk::dirs::canonicalize(&previous).unwrap_or_else(|_| previous.clone());
        let b = korupsi_plugin_sdk::dirs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
        a == b || a.starts_with(&b) || b.starts_with(&a)
    });
    if let Some(src) = isolated_local {
        korupsi_plugin_sdk::trust::set_workspace_trust(src, korupsi_plugin_sdk::trust::WorkspaceTrust::Untrusted);
    }
    let mut s = st.borrow_mut();
    if !had_folder || same_as_isolated {
        let home = korupsi_plugin_sdk::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let session = std::mem::replace(&mut s.root, home.clone());
        if session.join(korupsi_isolation::MARKER_FILE).is_file() {
            let _ = std::fs::remove_dir_all(&session);
        }
        s.tree = files::Tree::new(home);
        HAS_PROJECT_FOLDER.with(|h| h.set(false));
        app.set_welcome(true);
        return false;
    }
    let session = std::mem::replace(&mut s.root, previous.clone());
    if session.join(korupsi_isolation::MARKER_FILE).is_file() {
        let _ = std::fs::remove_dir_all(&session);
    }
    s.tree = files::Tree::new(previous);
    true
}

/// After Launch or Copy Again: the container's files in the Explorer, its
/// first file open, and Terminal's shells inside it (host ones closed).
fn show_isolated_workspace(app: &AppWindow, st: &Rc<RefCell<State>>, first_file: Option<String>) {
    app.set_welcome(false);
    HAS_PROJECT_FOLDER.with(|h| h.set(true));
    for id in TERMINALS.with(|t| t.take()) {
        editor_core::terminal::close(id);
    }
    if app.get_term_visible() {
        start_terminal(app, st.borrow().root.clone());
    }
    app.set_sidebar_shown(true);
    app.set_sidebar_mode(0);
    if let Some(iso_path) = first_file {
        let mut s = st.borrow_mut();
        s.open_file(&PathBuf::from(&iso_path));
        app.set_selected_path(iso_path.into());
        refresh_editor(app, &s);
    }
}

fn start_terminal(app: &AppWindow, cwd: PathBuf) {
    for id in TERMINALS.with(|t| t.take()) {
        editor_core::terminal::close(id);
    }
    new_terminal(app, cwd);
}

/// Ctrl+` / the palette: shows the panel (a shell starts if none runs) and
/// focuses it, or hides it. Hidden shells keep running until closed.
fn toggle_terminal(app: &AppWindow, cwd: PathBuf) {
    if app.get_term_visible() {
        app.set_term_visible(false);
        app.invoke_focus_editor();
        return;
    }
    app.set_term_visible(true);
    if active_terminal().is_none() {
        new_terminal(app, cwd);
    } else {
        resize_active(app);
        refresh_terminal(app);
    }
    app.invoke_focus_terminal();
}

/// Opens a shell in a new tab and shows it.
fn new_terminal(app: &AppWindow, cwd: PathBuf) {
    app.set_term_visible(true);
    let weak = app.as_weak();
    let notify: editor_core::terminal::Notify = Box::new(move || {
        let _ = weak.upgrade_in_event_loop(|app| refresh_terminal(&app));
    });
    match terminal::open(Some(cwd), notify) {
        Ok(id) => {
            let index = TERMINALS.with(|t| {
                let mut t = t.borrow_mut();
                t.push(id);
                t.len() - 1
            });
            ACTIVE_TERMINAL.with(|a| a.set(index));
            resize_active(app);
            refresh_terminal(app);
        }
        Err(e) => app.set_term_title(format!("Terminal failed to start: {e}").into()),
    }
}

/// Fits the shown terminal to the panel (hidden tabs keep their size
/// until they're shown).
fn resize_active(app: &AppWindow) {
    let Some(id) = active_terminal() else { return };
    editor_core::terminal::resize(
        id,
        editor_core::terminal::Size {
            cols: app.get_term_cols().clamp(2, 1000) as u16,
            rows: app.get_term_rows_fit().clamp(1, 500) as u16,
            ..Default::default()
        },
    );
}

/// The app's shortcut modifier: Cmd on macOS, Ctrl elsewhere. Slint's
/// `control` is already Command on macOS (and `meta` is Control there).
/// `KORUPSI_DEBUG_KEYS=1` prints what arrives. Synthetic keystrokes (System
/// Events) carry no modifiers at all, so test shortcuts by hand.
fn command(ctrl: bool, _meta: bool) -> bool {
    ctrl
}

fn editor_key(s: &mut State, text: &str, cmd: bool, ctl: bool, shift: bool, alt: bool) -> bool {
    let k = |key: Key| -> char { key.into() };
    let mut chars = text.chars();
    let Some(c) = chars.next() else { return false };
    let single = chars.next().is_none();
    if cmd && c.eq_ignore_ascii_case(&'o') {
        s.want_open = true;
        return true;
    }
    if s.editor().id.is_none() {
        return false;
    }
    if single && editor_line_key(s, c, cmd, ctl, shift, alt) {
        return true;
    }
    // Word-wise moves and deletes: Option on macOS, Ctrl elsewhere (where
    // Ctrl is also the shortcut key, so these come first).
    let word = if cfg!(target_os = "macos") { alt && !cmd } else { cmd };
    if word && single {
        let e = s.editor_mut();
        match c {
            _ if c == k(Key::LeftArrow) => e.each(false, |e, _| e.move_caret_extending(Move::WordLeft, shift)),
            _ if c == k(Key::RightArrow) => e.each(false, |e, _| e.move_caret_extending(Move::WordRight, shift)),
            _ if c == k(Key::Backspace) => e.each(true, |e, _| e.delete_word(false)),
            _ if c == k(Key::Delete) => e.each(true, |e, _| e.delete_word(true)),
            _ => return editor_key_rest(s, c, single, cmd, shift),
        }
        return true;
    }
    editor_key_rest(s, c, single, cmd, shift)
}

/// The line commands' keys, as VS Code's: Option/Alt+Up/Down moves the
/// lines (with Shift, copies them), Cmd/Ctrl+Shift+K deletes them,
/// Cmd/Ctrl+Return opens a line below (Shift: above), Ctrl+J joins
/// (Cmd/Ctrl+J off macOS), Ctrl+G goes to a line (Ctrl+L off macOS).
fn editor_line_key(s: &mut State, c: char, cmd: bool, ctl: bool, shift: bool, alt: bool) -> bool {
    let k = |key: Key| -> char { key.into() };
    let mac = cfg!(target_os = "macos");
    let vertical = c == k(Key::UpArrow) || c == k(Key::DownArrow);
    let enter = c == k(Key::Return) || c == '\n' || c == '\r';
    // Control's letter keys arrive as control characters on some systems.
    let letter = if (c as u32) < 27 && c != '\0' && !enter && c != k(Key::Tab) { char::from(b'a' + c as u8 - 1) } else { c.to_ascii_lowercase() };
    if (mac && ctl && !cmd && !shift && letter == 'g') || (!mac && cmd && !shift && letter == 'l') {
        s.want_goto = true;
        return true;
    }
    let e = s.editor_mut();
    // ⌘D / ⇧⌘L (Ctrl elsewhere): the selection's next occurrence, all of them.
    if cmd && !alt && letter == 'd' && !shift {
        if !e.add_next_occurrence(false) {
            s.status = "No other occurrence".into();
        }
        return true;
    }
    if cmd && !alt && shift && letter == 'l' {
        e.select_all_occurrences();
        return true;
    }
    let tab = c == k(Key::Tab) || c == k(Key::Backtab);
    if !tab && e.caret_count() > 1 && ((alt && !cmd && !ctl && vertical) || (cmd && shift && letter == 'k') || (cmd && !alt && enter) || ((cmd || ctl) && letter == 'j')) {
        e.single_caret();
    }
    match () {
        _ if alt && !cmd && !ctl && !shift && (letter == 'z' || c == 'Ω') => {
            let next = !e.word_wrap;
            e.set_word_wrap(next);
            s.status = if next { "Word wrap on" } else { "Word wrap off" }.into();
        }
        _ if alt && !cmd && !ctl && vertical => {
            let up = c == k(Key::UpArrow);
            if shift { e.copy_lines(up) } else { e.move_lines(up) }
        }
        _ if cmd && shift && letter == 'k' => e.delete_lines(),
        _ if cmd && !alt && enter => e.open_line(shift),
        _ if c == k(Key::Backtab) || (shift && c == k(Key::Tab)) => e.each(true, |e, _| e.tab(true)),
        // ⇥ after a completion's snippet: its next placeholder.
        _ if !cmd && !ctl && !alt && !shift && c == k(Key::Tab) && e.next_snippet_stop() => {}
        _ if !cmd && !ctl && !alt && c == k(Key::Tab) => e.each(true, |e, _| e.tab(false)),
        _ if alt && !cmd && c == k(Key::F5) => {
            e.go_to_change(shift);
        }
        _ if !alt && !cmd && c == k(Key::F8) => {
            let caret = e.lsp_position(e.cursor);
            let next = e.path.as_deref().and_then(|p| lsp::next_problem(p, caret, shift));
            match next {
                Some((line, col, len)) => e.select_at(line, col, len),
                None => s.status = "No problems in this file".into(),
            }
        }
        _ if mac && ctl && !cmd && !shift && letter == 'j' => e.join_lines(),
        _ if !mac && cmd && !shift && letter == 'j' => e.join_lines(),
        _ => return false,
    }
    true
}

fn editor_key_rest(s: &mut State, c: char, single: bool, cmd: bool, shift: bool) -> bool {
    let k = |key: Key| -> char { key.into() };
    if cmd {
        match c.to_ascii_lowercase() {
            'z' if shift => s.editor_mut().undo(true),
            'z' => s.editor_mut().undo(false),
            'y' => s.editor_mut().undo(true),
            'a' => {
                s.editor_mut().single_caret();
                s.editor_mut().select_all();
            }
            'c' => s.copy(false),
            'x' => s.copy(true),
            'v' => s.paste(),
            'f' => s.want_find = true,
            'g' => s.editor_mut().find_next(shift),
            'w' => {
                let i = s.active;
                s.close_tab(i);
            }
            's' if s.editor().disk_state() == editor_core::buffer::BufferStaleness::ModifiedExternally => {
                s.want_save_conflict = true;
            }
            's' => {
                s.status = match s.editor_mut().save() {
                    Ok(()) => "Saved".into(),
                    Err(err) => format!("Save failed: {err}"),
                };
            }
            _ if c == k(Key::UpArrow) || c == k(Key::Home) => s.editor_mut().each(false, |e, _| e.move_caret_extending(Move::DocStart, shift)),
            _ if c == k(Key::DownArrow) || c == k(Key::End) => s.editor_mut().each(false, |e, _| e.move_caret_extending(Move::DocEnd, shift)),
            _ if c == k(Key::LeftArrow) => s.editor_mut().each(false, |e, _| e.move_caret_extending(Move::Home, shift)),
            _ if c == k(Key::RightArrow) => s.editor_mut().each(false, |e, _| e.move_caret_extending(Move::End, shift)),
            _ => return false,
        }
        return true;
    }
    let e = s.editor_mut();
    if single {
        let to = match c {
            _ if c == k(Key::LeftArrow) => Some(Move::Left),
            _ if c == k(Key::RightArrow) => Some(Move::Right),
            _ if c == k(Key::UpArrow) => Some(Move::Up),
            _ if c == k(Key::DownArrow) => Some(Move::Down),
            _ if c == k(Key::Home) => Some(Move::Home),
            _ if c == k(Key::End) => Some(Move::End),
            _ if c == k(Key::PageUp) => Some(Move::PageUp),
            _ if c == k(Key::PageDown) => Some(Move::PageDown),
            _ => None,
        };
        if let Some(to) = to {
            e.each(false, |e, _| e.move_caret_extending(to, shift));
            return true;
        }
        match c {
            _ if c == k(Key::Backspace) => e.each(true, |e, _| e.backspace()),
            _ if c == k(Key::Delete) => e.each(true, |e, _| e.delete_forward()),
            _ if c == k(Key::Return) || c == '\n' || c == '\r' => e.each(true, |e, _| e.newline()),
            // Escape: back to one caret, then drops the selection.
            _ if c == k(Key::Escape) => {
                if !e.single_caret() {
                    e.move_caret_extending(Move::Right, false);
                }
            }
            // Other special keys (F-keys, modifiers alone).
            _ if c.is_control() || ('\u{F700}'..='\u{F8FF}').contains(&c) => return false,
            // Typed text goes on to the editor's text input (IME), which
            // hands it back through `editor-text`.
            _ => return false,
        }
        return true;
    }
    false
}

// ── Model → UI ───────────────────────────────────────────────────────────

/// What the Source Control view shows, read off the UI thread.
struct GitData {
    view: sidebar::GitView,
    history: Vec<sidebar::HistoryRow>,
    current: String,
    branches: Vec<String>,
}

fn load_git(root: &std::path::Path, nested: &[PathBuf]) -> GitData {
    let git = korupsi_git::Git::new(root);
    let status = git.status().ok();
    let mut view = sidebar::git_status(root);
    // A repository inside this one isn't an untracked folder here.
    let hidden: Vec<String> = nested
        .iter()
        .filter_map(|n| n.strip_prefix(root).ok())
        .map(|rel| format!("{}/", rel.to_string_lossy()))
        .collect();
    view.rows.retain(|r| !(r.letter == "?" && hidden.contains(&r.path)));
    GitData {
        view,
        history: sidebar::git_history(root, 300).unwrap_or_default(),
        current: status.as_ref().and_then(|s| s.branch.clone().or(s.head_short_hash.clone())).unwrap_or_default(),
        branches: git.branches().unwrap_or_default(),
    }
}

/// The repositories in a workspace, as the macOS app's: its own (when it
/// is in one) and those inside it (`backend/`, `mobile/`, … each its own
/// clone), and the one Source Control acts on.
#[derive(Default)]
struct Repos {
    workspace: PathBuf,
    list: Vec<PathBuf>,
    active: Option<PathBuf>,
}

window_local! {
    static REPOS: RefCell<Repos> = RefCell::new(Repos::default());
}

/// The repository git commands in `workspace` act on: the one picked in
/// Source Control, else its own, else the first inside it.
fn git_root(workspace: &std::path::Path) -> PathBuf {
    REPOS.with(|r| {
        let r = r.borrow();
        match &r.active {
            Some(active) if r.workspace == workspace => active.clone(),
            _ => workspace.to_path_buf(),
        }
    })
}

/// The workspace a repository root (or the workspace itself) belongs to.
fn workspace_of(root: &std::path::Path) -> PathBuf {
    REPOS.with(|r| {
        let r = r.borrow();
        if !r.workspace.as_os_str().is_empty() && root.starts_with(&r.workspace) { r.workspace.clone() } else { root.to_path_buf() }
    })
}

/// Folders not searched for repositories: dependencies and build output.
const SKIPPED_FOLDERS: [&str; 7] = ["node_modules", "target", "build", "dist", "Pods", "vendor", "DerivedData"];

/// Folders under `dir` (not `dir` itself, `depth` levels down) with a
/// `.git` (a folder, or a file for a worktree or submodule); not looked inside.
fn find_repositories(dir: &std::path::Path, depth: usize) -> Vec<PathBuf> {
    if depth == 0 {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.') && !SKIPPED_FOLDERS.contains(&n)))
        .collect();
    children.sort();
    let mut found = Vec::new();
    for child in children {
        if child.join(".git").exists() {
            found.push(child);
        } else {
            found.extend(find_repositories(&child, depth - 1));
        }
    }
    found
}

/// The workspace's repositories: the one it is in first, then those inside.
fn workspace_repositories(workspace: &std::path::Path) -> Vec<PathBuf> {
    let own = korupsi_git::Git::new(workspace)
        .run(&["rev-parse", "--show-toplevel"])
        .ok()
        .map(|top| PathBuf::from(top.trim()))
        .filter(|top| !top.as_os_str().is_empty());
    // The workspace's own folder, not git's spelling of it (symlinks,
    // a subfolder of a bigger repository): the paths git prints are
    // relative to the folder `-C` names only when it is the top.
    let own = own.map(|top| if korupsi_plugin_sdk::dirs::canonicalize(&top).ok() == korupsi_plugin_sdk::dirs::canonicalize(&workspace).ok() { workspace.to_path_buf() } else { top });
    own.into_iter().chain(find_repositories(workspace, 3)).collect()
}

/// Reads git on a worker thread and shows it when done, so switching to
/// Source Control (or any git action) never waits on `git status` / `git
/// log` (as the macOS app). A newer read wins over an older one.
fn refresh_git(app: &AppWindow, root: &std::path::Path) {
    // A commit, checkout or stash may have moved HEAD: the gutter's bars
    // read the committed text again.
    git_gutter::forget_all();
    // Per window: another window's read doesn't win over this one's.
    window_local! {
        static GENERATION: Cell<u64> = const { Cell::new(0) };
    }
    let generation = GENERATION.get() + 1;
    GENERATION.set(generation);
    let workspace = workspace_of(root);
    let picked = REPOS.with(|r| r.borrow().active.clone().filter(|_| r.borrow().workspace == workspace));
    let weak = app.as_weak();
    std::thread::spawn(move || {
        let list = workspace_repositories(&workspace);
        let active = picked.filter(|p| list.contains(p)).or_else(|| list.first().cloned()).unwrap_or_else(|| workspace.clone());
        let nested: Vec<PathBuf> = list.iter().filter(|p| **p != active && p.starts_with(&active)).cloned().collect();
        let data = load_git(&active, &nested);
        let _ = weak.upgrade_in_event_loop(move |app| {
            if GENERATION.get() == generation {
                let names: Vec<SharedString> = list.iter().map(|p| repo_name(&workspace, p).into()).collect();
                app.set_git_repo_name(repo_name(&workspace, &active).into());
                app.set_git_repo_index(list.iter().position(|p| *p == active).map_or(-1, |i| i as i32));
                app.set_git_repos(ModelRc::new(VecModel::from(names)));
                REPOS.with(|r| *r.borrow_mut() = Repos { workspace, list, active: Some(active) });
                apply_git(&app, data);
            }
        });
    });
}

/// "mobile", "apps/backend": a repository's folder in the workspace.
fn repo_name(workspace: &std::path::Path, repo: &std::path::Path) -> String {
    match repo.strip_prefix(workspace) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().replace('\\', "/"),
        _ => repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// Source Control's repository menu picked another repository.
fn pick_repo(app: &AppWindow, state: &Rc<RefCell<State>>, index: usize) {
    let picked = REPOS.with(|r| r.borrow().list.get(index).cloned());
    let Some(picked) = picked else { return };
    REPOS.with(|r| r.borrow_mut().active = Some(picked));
    git_diff::close();
    git_conflict::close();
    show_git_diff(app);
    show_conflict(app);
    refresh_git(app, &state.borrow().root);
}

fn apply_git(app: &AppWindow, data: GitData) {
    // The diff on show follows what git has now (staged from the list, a
    // commit, an edit on disk).
    if git_diff::with(|_| ()).is_some() {
        let _ = git_diff::reload();
        show_git_diff(app);
    }
    let view = data.view;
    app.set_git_branch(view.branch.into());
    app.set_git_error(view.error.unwrap_or_default().into());
    // As the macOS app: "Staged" and "Changes" subheaders with counts and
    // their Unstage All / Stage All buttons.
    let staged = view.rows.iter().filter(|r| r.staged).count();
    let changes = view.rows.len() - staged;
    app.set_git_staged_count(staged as i32);
    app.set_git_change_count(view.rows.len() as i32);
    let header = |title: &str, count: usize, staged: bool| GitItem {
        name: format!("{title}  {count}").into(),
        header: true,
        staged,
        ..Default::default()
    };
    let mut items: Vec<GitItem> = Vec::new();
    if staged > 0 {
        items.push(header("Staged", staged, true));
    }
    for r in view.rows {
        if !r.staged && !items.iter().any(|i| i.header && !i.staged) {
            items.push(header("Changes", changes, false));
        }
        let path = std::path::Path::new(&r.path);
        items.push(GitItem {
            name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            folder: path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default().into(),
            path: r.path.as_str().into(),
            letter: r.letter.into(),
            staged: r.staged,
            header: false,
        });
    }
    app.set_git_changes(ModelRc::new(VecModel::from(items)));
    show_history(app, &data.history);
    app.set_vibe_branch(data.current.into());
    app.set_vibe_branches(ModelRc::new(VecModel::from(data.branches.into_iter().map(SharedString::from).collect::<Vec<_>>())));
}

/// The graph's line colors, as the macOS app's (system blue, orange…).
const GRAPH_COLORS: [(u8, u8, u8); 12] = [
    (0x0a, 0x84, 0xff), (0xff, 0x9f, 0x0a), (0x30, 0xd1, 0x58), (0xbf, 0x5a, 0xf2),
    (0xff, 0x37, 0x5f), (0x40, 0xc8, 0xe0), (0xff, 0xd6, 0x0a), (0xff, 0x45, 0x3a),
    (0x5e, 0x5c, 0xe6), (0x66, 0xd4, 0xcf), (0x64, 0xd2, 0xff), (0xac, 0x8e, 0x68),
];

fn graph_color(i: usize) -> Color {
    let (r, g, b) = GRAPH_COLORS[i % GRAPH_COLORS.len()];
    Color::from_rgb_u8(r, g, b)
}

/// The checked-out branch and the local ones, for Vibe's branch menu.
fn refresh_branches(app: &AppWindow, root: &std::path::Path) {
    let root = &git_root(root);
    let git = korupsi_git::Git::new(root);
    let status = git.status().ok();
    let current = status.as_ref().and_then(|s| s.branch.clone().or(s.head_short_hash.clone())).unwrap_or_default();
    let branches: Vec<SharedString> = git.branches().unwrap_or_default().into_iter().map(SharedString::from).collect();
    app.set_vibe_branch(current.into());
    app.set_vibe_branches(ModelRc::new(VecModel::from(branches)));
}

/// The History list: the newest 300 commits with their graph.
fn show_history(app: &AppWindow, rows: &[sidebar::HistoryRow]) {
    let lanes = rows.iter().map(|r| r.graph.lane_count).max().unwrap_or(1).clamp(1, sidebar::MAX_LANES);
    app.set_git_graph_width(lanes as f32 * sidebar::LANE + 4.0);
    let items: Vec<CommitItem> = rows
        .iter()
        .map(|r| {
            let lines: Vec<GraphLine> = r
                .graph
                .segments
                .iter()
                .filter(|seg| seg.lane < sidebar::MAX_LANES)
                .map(|seg| GraphLine { commands: sidebar::segment_path(&r.graph, seg).into(), color: graph_color(seg.color) })
                .collect();
            let refs: Vec<GitRef> =
                r.refs.iter().map(|(name, kind, head)| GitRef { name: name.as_str().into(), kind: *kind, head: *head }).collect();
            // A branch other than the current one that ends here, to check
            // out or merge from the commit's menu.
            let branch = r.refs.iter().find(|(_, kind, head)| *kind == 0 && !*head).map(|(n, ..)| n.as_str()).unwrap_or_default();
            CommitItem {
                hash: r.hash.as_str().into(),
                branch: branch.into(),
                subject: r.subject.as_str().into(),
                detail: r.detail.as_str().into(),
                refs: ModelRc::new(VecModel::from(refs)),
                lines: ModelRc::new(VecModel::from(lines)),
                dot_x: sidebar::dot_x(r.graph.lane.min(sidebar::MAX_LANES - 1)),
                dot_color: graph_color(r.graph.color),
                head: r.is_head,
                merge: r.is_merge,
            }
        })
        .collect();
    let head_branch = rows.iter().flat_map(|r| &r.refs).find(|(_, kind, head)| *kind == 0 && *head).map(|(n, ..)| n.as_str());
    app.set_git_head_branch(head_branch.unwrap_or_default().into());
    app.set_git_history(ModelRc::new(VecModel::from(items)));
}

fn refresh_debug(app: &AppWindow, root: &std::path::Path) {
    let (names, file) = sidebar::launch_configurations(root);
    app.set_launch_file(file.map(|f| sidebar::relative(root, &f)).unwrap_or_default().into());
    let names: Vec<SharedString> = names.into_iter().map(Into::into).collect();
    app.set_launch_configs(ModelRc::new(VecModel::from(names)));
}

/// Lists plugins in three sections (panels, languages, themes) as the
/// macOS app does, and reloads the grammars so a language installed
/// meanwhile colors the files already open.
fn refresh_plugins(app: &AppWindow, s: &mut State) {
    let (list, dir) = sidebar::plugins();
    app.set_plugins_dir(dir.map(|d| d.display().to_string()).unwrap_or_default().into());
    s.languages = Languages::from_plugins(&list.iter().map(|p| p.info.folder.clone()).collect::<Vec<_>>());
    let grammars: Vec<_> = s.all_editors().map(|e| e.path.as_deref().and_then(|p| s.languages.for_path(p))).collect();
    for (e, grammar) in s.all_editors_mut().zip(grammars) {
        e.grammar = grammar;
    }
    // A tile color that stays the same per plugin, as the macOS app's.
    const TINTS: [(u8, u8, u8); 8] = [
        (0x0a, 0x84, 0xff), (0xbf, 0x5a, 0xf2), (0xff, 0x37, 0x5f), (0xff, 0x9f, 0x0a),
        (0x40, 0xc8, 0xe0), (0x5e, 0x5c, 0xe6), (0x30, 0xd1, 0x58), (0xff, 0x45, 0x3a),
    ];
    let tint = |name: &str| {
        let (r, g, b) = TINTS[name.chars().map(|c| c as usize).sum::<usize>() % TINTS.len()];
        Color::from_rgb_u8(r, g, b)
    };
    let row = |p: &sidebar::Plugin, kind: i32, title: String, detail: String| PluginItem {
        // `ui.logo` from plugin.json (a picture in the plugin's folder);
        // language plugins always show the code tile.
        logo: (kind != 2)
            .then(|| sidebar::plugin_logo(&p.info.folder))
            .flatten()
            .and_then(|f| slint::Image::load_from_path(&f).ok())
            .unwrap_or_default(),
        kind,
        header: false,
        name: p.info.name.clone().into(),
        title: title.into(),
        tint: tint(&p.info.name),
        detail: detail.into(),
        running: kind == 0 && plugins::with(|x| x.is_open(&p.info.name)),
        asks: !korupsi_plugin_client::permissions::Request::of(&p.info).is_empty(),
        removable: !p.bundled,
    };
    let header = |title: &str, count: usize| PluginItem {
        header: true,
        name: format!("{title}  {count}").into(),
        ..Default::default()
    };
    let mut items = Vec::new();
    let panels: Vec<_> = list.iter().filter(|p| p.info.has_ui || (p.info.runs_code() && p.languages.is_empty() && !p.has_themes)).collect();
    let languages: Vec<_> = list.iter().filter(|p| !p.languages.is_empty()).collect();
    let themes: Vec<_> = list.iter().filter(|p| p.has_themes).collect();
    // The filter at the bottom: a word of the title, name or description.
    let filter = app.get_plugin_filter().trim().to_lowercase();
    let matches = |p: &&&sidebar::Plugin| {
        filter.is_empty()
            || [p.title.as_str(), p.info.name.as_str(), p.description.as_deref().unwrap_or_default(), &p.language_labels.join(" "), &p.extensions.join(" ")]
                .iter()
                .any(|t| t.to_lowercase().contains(&filter))
    };
    for (title, group, kind) in [("PLUGINS", &panels, 0), ("LANGUAGES", &languages, 2), ("THEMES", &themes, 1)] {
        let group: Vec<_> = group.iter().filter(matches).collect();
        if group.is_empty() {
            continue;
        }
        items.push(header(title, group.len()));
        for p in group {
            // As the macOS list: "Rust" / ".rs · Built-in" for a language,
            // the title and description (or "Panel · v1.0") otherwise.
            let (name, detail) = match kind {
                2 => {
                    let exts = p.extensions.join(" ");
                    (p.language_labels.join(", "), if p.bundled { format!("{exts} · Built-in") } else { exts })
                }
                0 => (p.title.clone(), p.description.clone().unwrap_or_else(|| format!("Panel · v{}", p.info.version))),
                _ => (p.title.clone(), p.description.clone().unwrap_or_else(|| format!("Theme · v{}", p.info.version))),
            };
            items.push(row(p, kind, name, detail));
        }
    }
    app.set_plugins(ModelRc::new(VecModel::from(items)));
}

/// The welcome screen's Recent list, narrowed by its search field: every
/// word of the query must appear in the folder's path (any case).
fn refresh_recent_matches(app: &AppWindow) {
    let query = app.get_recent_query().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let matches: Vec<RecentItem> = app
        .get_recent()
        .iter()
        .filter(|r| {
            let shown = r.shown.to_lowercase();
            words.iter().all(|w| shown.contains(w))
        })
        .collect();
    app.set_recent_matches(ModelRc::new(VecModel::from(matches)));
}

fn refresh_recent(app: &AppWindow, s: &State) {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let items: Vec<RecentItem> = s
        .recent
        .folders
        .iter()
        .map(|f| {
            let shown = home.as_ref().and_then(|h| f.strip_prefix(h).ok()).map_or_else(
                || f.display().to_string(),
                |rest| format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
            );
            RecentItem {
                name: f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| shown.clone()).into(),
                path: f.to_string_lossy().as_ref().into(),
                shown: shown.into(),
            }
        })
        .collect();
    app.set_recent(ModelRc::new(VecModel::from(items)));
    // A folder was opened or the list cleared: start the search over.
    app.set_recent_query(Default::default());
    refresh_recent_matches(app);
    app.set_folder_name(s.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into());
    app.set_folder_path(s.root.to_string_lossy().as_ref().into());
    // The branch shows in Vibe's footer and in Lock In's status bar.
    if !app.get_welcome() {
        refresh_branches(app, &s.root);
    }
}

fn refresh_files(app: &AppWindow, s: &State) {
    if workspace_fs::is_active() {
        app.set_files(ModelRc::new(VecModel::from(workspace_fs::list_active_file_items())));
        return;
    }
    // No project (the welcome page, Agent without one): the root is the
    // home folder, and listing it reads inside Documents, Desktop,
    // Downloads and any drive mounted there, which macOS asks the user
    // about at launch. Nothing is listed until a folder is opened.
    let items = if HAS_PROJECT_FOLDER.with(|h| h.get()) { file_items(s) } else { Vec::new() };
    app.set_files(ModelRc::new(VecModel::from(items)));
}

/// The explorer's rows: the tree as it is on disk now.
fn file_items(s: &State) -> Vec<FileItem> {
    s.tree
        .entries()
        .into_iter()
        .map(|e| FileItem {
            name: e.name.into(),
            path: e.path.to_string_lossy().as_ref().into(),
            depth: e.depth as i32,
            is_dir: e.is_dir,
            expanded: e.expanded,
            ignored: e.ignored,
        })
        .collect()
}

window_local! {
    /// Follows the workspace folder on disk (none on the welcome page).
    static WATCHER: RefCell<Option<watch::Watcher>> = const { RefCell::new(None) };
    /// A folder that couldn't be watched, and when that was.
    static WATCH_FAILED: RefCell<Option<(PathBuf, Instant)>> = const { RefCell::new(None) };
}

/// Runs on a timer: (re)starts the watcher when the folder changes, and
/// applies what changed on disk once a burst of changes has settled.
fn watch_workspace(app: &AppWindow, state: &Rc<RefCell<State>>) {
    let root = (!app.get_welcome() && HAS_PROJECT_FOLDER.with(|h| h.get())).then(|| state.borrow().root.clone());
    let changes = WATCHER.with(|w| {
        let mut w = w.borrow_mut();
        if w.as_ref().map(|w| &w.root) != root.as_ref() {
            // A folder that couldn't be watched is tried again every half
            // minute, not on every tick (a start walks it all on Linux).
            let failed = WATCH_FAILED.with(|f| f.borrow().as_ref().is_some_and(|(r, at)| Some(r) == root.as_ref() && at.elapsed() < Duration::from_secs(30)));
            if failed {
                return None;
            }
            *w = root.as_ref().and_then(|r| match watch::Watcher::start(r) {
                Ok(watcher) => {
                    WATCH_FAILED.with(|f| *f.borrow_mut() = None);
                    Some(watcher)
                }
                Err(e) => {
                    eprintln!("Can't watch {} for changes: {e}", r.display());
                    WATCH_FAILED.with(|f| *f.borrow_mut() = Some((r.clone(), Instant::now())));
                    None
                }
            });
            if w.as_ref().is_some_and(|w| w.limited) {
                app.set_status("Some folders aren't watched for changes: Linux's limit ran out (raise fs.inotify.max_user_watches)".into());
            }
            return None;
        }
        w.as_mut().and_then(watch::Watcher::take)
    });
    let Some(changes) = changes else { return };
    // A dialog's nested event loop can run this timer: State is then borrowed.
    if state.try_borrow_mut().is_err() {
        return;
    }
    if changes.files {
        let items = file_items(&state.borrow());
        let shown = app.get_files();
        if items.len() != shown.row_count() || items.iter().zip(shown.iter()).any(|(a, b)| *a != b) {
            app.set_files(ModelRc::new(VecModel::from(items)));
        }
        check_open_files(app, state);
    }
    if git_diff::with(|_| ()).is_some() {
        let _ = git_diff::reload();
        show_git_diff(app);
    }
    if git_conflict::with(|_| ()).is_some() {
        let _ = git_conflict::reload();
        show_conflict(app);
    }
    if app.get_sidebar_mode() == 2 {
        refresh_git(app, &state.borrow().root);
    }
}

/// Open tabs whose file changed on disk: one with no unsaved edits shows
/// the new text (the caret stays); one with edits keeps them, and the user
/// is told once — saving it then asks which version to keep.
fn check_open_files(app: &AppWindow, state: &Rc<RefCell<State>>) {
    use editor_core::buffer::BufferStaleness as Disk;
    let mut s = state.borrow_mut();
    let active = s.active;
    let split = s.side.is_some();
    let (mut redraw, mut note) = (false, None);
    for (i, e) in s.all_editors_mut().enumerate() {
        let name = || e.path.as_deref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match e.disk_state() {
            Disk::ModifiedExternally if !e.is_dirty() => {
                if e.reload() && (i == active || split) {
                    redraw = true;
                }
            }
            Disk::ModifiedExternally if !e.disk_noted => {
                note = Some(format!("“{}” changed on disk. Your unsaved edits are kept; saving asks which version to keep.", name()));
                e.disk_noted = true;
            }
            Disk::DeletedExternally if !e.disk_noted => {
                note = Some(format!("“{}” was deleted on disk. Saving writes it again.", name()));
                e.disk_noted = true;
            }
            _ => {}
        }
    }
    if let Some(note) = note {
        s.status = note;
        redraw = true;
    }
    if redraw {
        refresh_editor(app, &s);
    }
}

/// Save asked for a tab whose file changed on disk since it was read:
/// Overwrite, Reload from Disk (dropping the edits) or Cancel, as the macOS
/// app asks. Deferred: the dialog runs a nested loop.
fn ask_save_conflict(app: &AppWindow, state: &Rc<RefCell<State>>, path: PathBuf) {
    let (weak, state) = (app.as_weak(), state.clone());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let title = format!("“{name}” was modified on disk");
    let text = "It changed since you opened it. Overwrite the file with your version, or reload it from disk and drop your unsaved changes?";
    dialog::ask(app, dialog::Level::Warning, &title, text, &["Overwrite", "Reload from Disk", "Cancel"], move |answer| {
        let choice = match answer {
            Some(0) => 1,
            Some(1) => 2,
            _ => 0,
        };
        let Some(app) = weak.upgrade() else { return };
        let mut s = state.borrow_mut();
        let Some(e) = s.editors.iter_mut().find(|e| e.path.as_deref() == Some(path.as_path())) else { return };
        let text = match choice {
            1 => {
                e.keep_mine();
                match e.save() {
                    Ok(()) => format!("Saved “{name}” over the version on disk"),
                    Err(err) => format!("Save failed: {err}"),
                }
            }
            2 if e.reload() => format!("Reloaded “{name}” from disk"),
            2 => format!("Can't read “{name}”"),
            _ => return,
        };
        s.status = text;
        refresh_editor(&app, &s);
    });
}

/// The editor's line height (logical px), as `Theme.line-height`.
/// Updates editor font size (`editor.json`), recreates the glyph painter,
/// syncs `Theme.line-height`, and repaints the active editor.
fn apply_editor_font_size(app: &AppWindow, state: &Rc<RefCell<State>>, size: f32) {
    let prefs = format::update_prefs(|p| p.font_size = size);
    PAINTER.with(|p| *p.borrow_mut() = None);
    app.global::<Theme>().set_line_height(prefs.line_height());
    let mut s = state.borrow_mut();
    s.status = format!("Editor font size: {:.0} px", prefs.font_size);
    app.set_status(s.status.as_str().into());
    refresh_editor(app, &s);
}

/// Cells the gutter grows by for blame annotations.
const BLAME_CELLS: usize = 26;

/// The blame annotations for the lines on screen (once the file's blame is
/// read; until then none, and the gutter timer redraws when it's in).
fn blame_labels(e: &Editor, lines: &[editor::LineView]) -> Vec<(usize, String)> {
    let Some(path) = e.path.as_deref() else { return Vec::new() };
    let (Some(Some(blame)), Some(Some(base))) = (git_gutter::file_blame(path), git_gutter::base(path)) else { return Vec::new() };
    let changes = git_gutter::changes(&base, e.rope().to_string().as_bytes());
    lines
        .iter()
        .map(|l| (l.number, git_gutter::gutter_label(&blame, &changes, l.number, BLAME_CELLS - 2)))
        .filter(|(_, label)| !label.is_empty())
        .collect()
}

/// Clicking a blame annotation: that commit's changes in the review sheet.
fn show_commit_of_line(app: &AppWindow, state: &Rc<RefCell<State>>, line: usize) {
    let (path, root) = {
        let s = state.borrow();
        (s.editor().path.clone(), s.root.clone())
    };
    let Some(path) = path else { return };
    let (Some(Some(blame)), Some(Some(base))) = (git_gutter::file_blame(&path), git_gutter::base(&path)) else { return };
    let changes = git_gutter::changes(&base, state.borrow().editor().rope().to_string().as_bytes());
    let Some(commit) = git_gutter::blame_of(&blame, &changes, line).cloned() else {
        app.set_status("This line isn't committed yet".into());
        return;
    };
    let repo = git_root(&root);
    let git = korupsi_git::Git::new(&repo);
    let files = git.capture(&["show", "--name-only", "--format=", &commit.hash]).stdout;
    let show = |rev: String| git.capture(&["show", &rev]);
    let texts: Vec<(String, String, String)> = files
        .lines()
        .filter(|f| !f.is_empty())
        .take(50)
        .map(|f| {
            let before = show(format!("{}^:{f}", commit.hash));
            let after = show(format!("{}:{f}", commit.hash));
            (f.to_owned(), if before.status == 0 { before.stdout } else { String::new() }, if after.status == 0 { after.stdout } else { String::new() })
        })
        .collect();
    let short = &commit.hash[..7.min(commit.hash.len())];
    let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) - commit.time;
    let title = format!("{short} — {} ({}, {})", commit.summary, commit.author, sidebar::relative_time(when));
    open_review_texts(app, &repo, &title, texts);
}

pub(crate) fn refresh_editor(app: &AppWindow, s: &State) {
    note_editor_context(app, s);
    if app.get_gd_shown() && git_diff::with(|_| ()).is_none() {
        app.set_gd_shown(false);
    }
    if app.get_cf_shown() && git_conflict::with(|_| ()).is_none() {
        app.set_cf_shown(false);
    }
    lsp::sync(s.all_editors(), &s.root);
    let e = s.editor();
    let mut lines = e.visible_lines();
    lsp::mark_lines(e, &mut lines);
    let total = e.total_lines();
    let (line, col) = e.caret();
    // After the caret's line: its problem, else its blame.
    let problem = e.path.as_deref().and_then(|p| lsp::message_at(p, line));
    let digits = total.to_string().len().max(3);
    let blame_cells = if s.blame_gutter && e.path.is_some() { BLAME_CELLS } else { 0 };
    app.set_blame_cells(blame_cells as i32);
    let (width, height) = (app.get_editor_width(), app.get_editor_height());
    if width > 0.0 && height > 0.0 {
        let scale = app.window().scale_factor();
        let image = PAINTER.with(|p| {
            let mut p = p.borrow_mut();
            let ed_prefs = format::prefs();
            let painter = p.get_or_insert_with(|| render::Painter::new(&mono_font(), ed_prefs.font_size, ed_prefs.line_height()));
            app.set_cell_width(painter.cell_width());
            // The text columns beside the gutter (and its 8px gap).
            let cell = painter.cell_width();
            e.visible_cols.set((((width - (digits + 2 + blame_cells) as f32 * cell - 8.0) / cell).floor().max(1.0)) as usize);
            let (breakpoints, stopped) = debug_marks(s);
            let blame = if blame_cells > 0 { blame_labels(e, &lines) } else { Vec::new() };
            let hints = inlay::for_lines(e.path.as_deref(), lines.iter().map(|l| l.number));
            let view = render::View { lines: &lines, cursor_line: line, gutter_digits: digits, first_col: e.first_col, breakpoints: &breakpoints, stopped, git_marks: &e.git_marks, blame_cells, blame: &blame, hints: &hints, ghost: problem.as_deref().map(|t| (line, t)).or_else(|| e.blame.as_ref().filter(|_| s.inline_blame).map(|(l, t)| (*l, t.as_str()))), offset: e.scroll_offset(), width, height, scale };
            slint::Image::from_rgba8(painter.paint(&view))
        });
        app.set_editor_image(image);
    }
    paint_side(app, s);
    refresh_preview(app, e);
    route_custom_file(app, s);
    app.set_first_line(e.first_line as i32);
    app.set_editor_scroll_px(e.scroll_offset());
    app.set_total_lines(total as i32);
    app.set_cursor_line(line as i32);
    let screen = e.screen_pos_of(line, col);
    app.set_cursor_row(screen.map_or(-1, |(r, _)| r as i32));
    app.set_cursor_col(screen.map_or(col, |(_, c)| c) as i32);
    let servers = lsp::summary();
    let crumb = navigate::breadcrumb(s);
    let info = match (e.id.is_some(), servers.is_empty()) {
        (true, true) => e.status_meta(),
        (true, false) => format!("{servers}   {}", e.status_meta()),
        (false, _) => servers,
    };
    let info = if crumb.is_empty() { info } else { format!("{crumb}   {info}") };
    app.set_editor_info(info.into());
    if e.id.is_some() {
        app.set_editor_indent(e.indent_label().into());
        app.set_editor_eol(e.eol_label().into());
    } else {
        app.set_editor_indent("".into());
        app.set_editor_eol("".into());
    }
    app.set_editor_first_col(e.first_col as i32);
    app.set_gutter_digits(digits as i32);
    app.set_dirty(e.is_dirty());
    let tabs: Vec<Tab> = s
        .editors
        .iter()
        .enumerate()
        .map(|(i, ed)| Tab {
            title: ed.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            dirty: ed.is_dirty(),
            active: i == s.active,
        })
        .collect();
    app.set_tabs(ModelRc::new(VecModel::from(tabs)));
    let title: SharedString = match &e.path {
        Some(p) => p.strip_prefix(&s.root).unwrap_or(p).to_string_lossy().as_ref().into(),
        None => SharedString::new(),
    };
    app.set_file_title(title);
    app.set_find_status(e.find_status().into());
    app.set_status(s.status.as_str().into());
}

/// The split editor's other pane: its tabs, and its file painted as the
/// focused one is (no caret: it isn't focused).
fn paint_side(app: &AppWindow, s: &State) {
    app.set_split_shown(s.side.is_some());
    app.set_split_down(s.split_down);
    app.set_split_focus_second(s.focus_second);
    let Some(side) = s.side.as_ref() else {
        if app.get_side_tabs().row_count() > 0 {
            app.set_side_tabs(ModelRc::default());
        }
        return;
    };
    let tabs: Vec<Tab> = side
        .editors
        .iter()
        .enumerate()
        .map(|(i, ed)| Tab {
            title: ed.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            dirty: ed.is_dirty(),
            active: i == side.active,
        })
        .collect();
    app.set_side_tabs(ModelRc::new(VecModel::from(tabs)));
    let Some(e) = side.editors.get(side.active) else { return };
    let (width, height) = (app.get_side_width(), app.get_side_height());
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let mut lines = e.visible_lines();
    lsp::mark_lines(e, &mut lines);
    let total = e.total_lines();
    let digits = total.to_string().len().max(3);
    let scale = app.window().scale_factor();
    let image = PAINTER.with(|p| {
        let mut p = p.borrow_mut();
        let ed_prefs = format::prefs();
        let painter = p.get_or_insert_with(|| render::Painter::new(&mono_font(), ed_prefs.font_size, ed_prefs.line_height()));
        let hints = inlay::for_lines(e.path.as_deref(), lines.iter().map(|l| l.number));
        let view = render::View { lines: &lines, cursor_line: usize::MAX, gutter_digits: digits, first_col: e.first_col, breakpoints: &[], stopped: None, git_marks: &e.git_marks, ghost: None, blame_cells: 0, blame: &[], hints: &hints, offset: e.scroll_offset(), width, height, scale };
        slint::Image::from_rgba8(painter.paint(&view))
    });
    app.set_side_image(image);
}

window_local! {
    /// A file just opened that a plugin's custom editor shows.
    static CUSTOM_FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// The text last sent to the custom editor for the file being edited,
    /// and the pause in typing before the next is sent.
    static CUSTOM_SENT: RefCell<Option<(PathBuf, ropey::Rope)>> = const { RefCell::new(None) };
    static CUSTOM_TIMER: slint::Timer = slint::Timer::default();
}

/// Text formats a custom editor shows beside the code (SVG); the others
/// (PNG, JPEG…) only open in the viewer.
fn custom_file_is_text(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Opens a just-opened file in its plugin's panel (`customFileOpen`), and
/// sends a text file's edits after a pause in typing (`customFileText`),
/// so the preview follows the code without a render per key.
fn route_custom_file(app: &AppWindow, s: &State) {
    if let Some(path) = CUSTOM_FILE.with(|c| c.borrow_mut().take()) {
        let Some(plugin) = plugins::custom_editor_for(&path) else { return };
        let root = s.root.clone();
        let opened = path.to_string_lossy().into_owned();
        plugins::with(|p| {
            p.open(plugin, &root);
            p.editor_event(serde_json::json!({ "type": "customFileOpen", "path": opened }));
        });
        let sent = s.editors.iter().find(|e| e.path.as_deref() == Some(path.as_path())).map(|e| (path.clone(), e.rope()));
        CUSTOM_SENT.with(|c| *c.borrow_mut() = sent);
        app.set_plugin_shown(true);
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
            if let Some(app) = weak.upgrade() {
                refresh_plugin_panel(&app);
            }
        }));
        return;
    }
    let e = s.editor();
    let tracked = CUSTOM_SENT.with(|c| c.borrow().as_ref().is_some_and(|(p, _)| e.path.as_deref() == Some(p.as_path())));
    if !tracked {
        return;
    }
    let rope = e.rope();
    CUSTOM_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(250), in_window!(move || {
            let Some(path) = CUSTOM_SENT.with(|c| {
                let mut c = c.borrow_mut();
                let (path, last) = c.as_mut()?;
                if *last == rope {
                    return None;
                }
                *last = rope.clone();
                Some(path.clone())
            }) else {
                return;
            };
            let event = serde_json::json!({ "type": "customFileText", "path": path.to_string_lossy(), "text": rope.to_string() });
            plugins::with(|p| p.editor_event(event));
        }));
    });
}

window_local! {
    /// The buffer and length the shown preview was built from.
    static PREVIEW_OF: Cell<Option<(editor_core::manager::BufferId, usize)>> = const { Cell::new(None) };
}

/// Shows the Markdown preview of `e`, parsed again only when its text changed.
fn refresh_preview(app: &AppWindow, e: &Editor) {
    let markdown = e.is_markdown();
    app.set_md_file(markdown);
    app.set_md_file_name(e.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into());
    app.set_md_mode(e.md_mode);
    if !markdown || e.md_mode == 0 {
        return;
    }
    let rope = e.rope();
    let key = e.id.map(|id| (id, rope.len_chars()));
    if PREVIEW_OF.with(|p| p.get()) == key {
        return;
    }
    PREVIEW_OF.with(|p| p.set(key));
    app.set_md_blocks(ModelRc::new(VecModel::from(md_blocks(&rope.to_string()))));
}

/// Markdown as the preview's blocks (the editor's and Review's).
fn md_blocks(text: &str) -> Vec<MdBlock> {
    use markdown::Block;
    let blank = || MdBlock {
        kind: 0,
        level: 0,
        text: Default::default(),
        code: SharedString::new(),
        marker: SharedString::new(),
        cells: ModelRc::default(),
        header: false,
        odd: false,
        last: false,
    };
    let parsed = markdown::parse(text);
    let mut row = 0;
    parsed
        .iter()
        .enumerate()
        .map(|(i, b)| match b {
            // Headings are bold, as the macOS app's semibold/bold fonts.
            Block::Heading(level, t) => MdBlock { kind: 0, level: *level as i32, text: markdown::styled(&format!("**{t}**")), ..blank() },
            Block::Paragraph(t) => MdBlock { kind: 1, text: markdown::styled(t), ..blank() },
            Block::Code(lang, code) => MdBlock { kind: 2, code: code.as_str().into(), marker: lang.to_uppercase().into(), ..blank() },
            Block::Quote(t) => MdBlock { kind: 3, text: markdown::styled(t), ..blank() },
            Block::Item(marker, t) => MdBlock { kind: 4, text: markdown::styled(t), marker: marker.as_str().into(), ..blank() },
            Block::Rule => MdBlock { kind: 5, ..blank() },
            Block::Row(cells, header) => {
                row = if *header { 0 } else { row + 1 };
                let cells: Vec<slint::StyledText> =
                    cells.iter().map(|c| if *header { markdown::styled(&format!("**{c}**")) } else { markdown::styled(c) }).collect();
                MdBlock {
                    kind: 6,
                    cells: ModelRc::new(VecModel::from(cells)),
                    header: *header,
                    odd: row % 2 == 0 && row > 0,
                    last: !matches!(parsed.get(i + 1), Some(Block::Row(_, false))),
                    ..blank()
                }
            }
        })
        .collect()
}

fn refresh_terminal(app: &AppWindow) {
    let Some(id) = active_terminal() else { return };
    let Some(snap) = editor_core::terminal::snapshot(id) else { return };
    let rows: Vec<TermRow> = terminal::rows(&snap)
        .into_iter()
        .map(|runs| TermRow {
            runs: ModelRc::new(VecModel::from(
                runs.into_iter()
                    .map(|r| TermRun {
                        col: r.col as i32,
                        text: r.text.into(),
                        fg: rgb(r.fg),
                        bg: r.bg.map(rgb).unwrap_or_default(),
                        has_bg: r.bg.is_some(),
                        bold: r.bold,
                    })
                    .collect::<Vec<_>>(),
            )),
        })
        .collect();
    app.set_term_rows(ModelRc::new(VecModel::from(rows)));
    app.set_term_cursor_row(snap.cursor_row);
    app.set_term_cursor_col(snap.cursor_col as i32);
    let active = ACTIVE_TERMINAL.with(Cell::get);
    let tabs: Vec<TermTab> = TERMINALS.with(|t| t.borrow().clone())
        .into_iter()
        .enumerate()
        .map(|(i, id)| {
            let title = editor_core::terminal::info(id).map_or_else(
                || "Terminal".to_owned(),
                |info| {
                    let title = info.title.or(info.foreground).unwrap_or_else(|| "Terminal".into());
                    if info.exited { format!("{title} — exited") } else { title }
                },
            );
            TermTab { title: title.into(), active: i == active }
        })
        .collect();
    app.set_term_tabs(ModelRc::new(VecModel::from(tabs)));
}

fn rgb(c: terminal::Rgb) -> Color {
    Color::from_rgb_u8(c.0, c.1, c.2)
}


/// The code font (editor, terminal, monospaced text): Menlo on macOS, as
/// the macOS app; Consolas on Windows; on Linux the system's own monospace
/// font (fontconfig's `monospace`: DejaVu Sans Mono, Noto Sans Mono, Adwaita
/// Mono…), as a fixed name could be one the distribution lacks.
fn mono_font() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".into()
    } else if cfg!(windows) {
        "Consolas".into()
    } else {
        use slint::fontique_012::fontique::GenericFamily;
        let mut fonts = slint::fontique_012::shared_collection();
        let first = fonts.generic_families(GenericFamily::Monospace).next();
        first.and_then(|id| fonts.family_name(id).map(str::to_owned)).unwrap_or_else(|| "DejaVu Sans Mono".into())
    }
}

// ── Settings (settings.rs) ───────────────────────────────────────────────

window_local! {
    static SETTINGS: RefCell<settings::Page> = RefCell::new(settings::Page::default());
    /// The rows shown, updated in place so a field keeps its focus.
    static SETTINGS_ROWS: Rc<VecModel<SettingRow>> = Rc::new(VecModel::default());
    /// Which theme (index into `THEMES`) each card of the gallery is.
    static THEME_CARDS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// What was last shown (categories, rows, theme cards): a plugin event
    /// that changes none of it leaves the page alone, so a click or an
    /// open menu isn't lost to a redraw.
    #[allow(clippy::type_complexity)]
    static SETTINGS_SHOWN: RefCell<Option<((Vec<(i32, String, bool)>, String, Vec<(String, String)>), Vec<settings::Row>, Vec<usize>, usize)>> = const { RefCell::new(None) };
    /// The installed Korupsi plugins, read when the page opens.
    static SETTINGS_PLUGINS: RefCell<(Vec<(String, String, String)>, String)> = const { RefCell::new((Vec::new(), String::new())) };
}

fn wire_settings(app: &AppWindow, state: &Rc<RefCell<State>>) {
    app.set_settings_rows(SETTINGS_ROWS.with(|m| ModelRc::from(m.clone())));
    let weak = app.as_weak();
    app.on_settings_pick(in_window!(move |id| {
        if id <= -100 {
            // The Engine section's picker: its pages show that engine.
            SETTINGS.with(|p| {
                let mut p = p.borrow_mut();
                if let Some(engine) = p.engine_ids.get((-100 - id) as usize).cloned() {
                    p.engine = engine;
                }
            });
        } else {
            SETTINGS.with(|p| p.borrow_mut().cat = Some(settings::Cat::from_id(id.max(0) as usize)));
        }
        refresh_settings(&weak.unwrap());
    }));
    let weak = app.as_weak();
    app.on_settings_search(in_window!(move |query| {
        SETTINGS.with(|p| p.borrow_mut().query = query.to_string());
        refresh_settings(&weak.unwrap());
    }));
    let weak = app.as_weak();
    app.on_settings_edit(in_window!(move |key, text| {
        SETTINGS.with(|p| p.borrow_mut().drafts.insert(key.to_string(), text.to_string()));
        refresh_settings(&weak.unwrap());
    }));
    let weak = app.as_weak();
    app.on_settings_close(in_window!(move || close_settings(&weak.unwrap())));
    let (weak, st) = (app.as_weak(), state.clone());
    app.on_settings_act(in_window!(move |cmd, value| {
        let app = weak.unwrap();
        settings_act(&app, &st, cmd.max(0) as usize, value.as_str(), false);
    }));
    let (weak, st) = (app.as_weak(), state.clone());
    app.on_settings_confirm_done(in_window!(move |ok| {
        let app = weak.unwrap();
        app.set_settings_confirm_shown(false);
        let pending = SETTINGS.with(|p| p.borrow_mut().pending.take());
        if let (true, Some((cmd, value))) = (ok, pending) {
            settings_act(&app, &st, cmd, &value, true);
        }
    }));
    let (weak, st) = (app.as_weak(), state.clone());
    app.on_system_dark_changed(in_window!(move |_| {
        let app = weak.unwrap();
        if theme::saved().as_deref() == Some(SYSTEM_THEME) {
            apply_theme(&app, Some(SYSTEM_THEME));
            refresh_editor(&app, &st.borrow());
            refresh_settings(&app);
        }
    }));
}

/// Every Settings row as a palette command ("Settings: General ▸ Word
/// Wrap"), listed once the palette has a query.
fn settings_commands() -> Vec<palette::Command> {
    let agent = agent_panel();
    let running = agent.as_ref().is_some_and(|(_, asking, problem, _, _)| !asking && problem.is_empty());
    let info = settings::AppInfo { agent_installed: agent.is_some(), agent_running: running, ..Default::default() };
    let published = agent.and_then(|a| a.3).filter(|_| running);
    settings::palette_rows(&info, published.as_ref())
        .into_iter()
        .map(|(cat, title)| palette::Command {
            category: "Settings",
            title: format!("{} ▸ {title}", cat.title()),
            shortcut: None,
            action: palette::Action::OpenSetting(cat.id(), title),
        })
        .collect()
}

/// Settings opened on one row, lit as if searched for (the palette's
/// Settings commands).
fn open_setting(app: &AppWindow, cat: usize, title: &str) {
    open_settings(app);
    SETTINGS.with(|p| {
        let mut p = p.borrow_mut();
        p.cat = Some(settings::Cat::from_id(cat));
        p.query = title.to_owned();
    });
    app.set_settings_query(title.into());
    refresh_settings(app);
}

/// Settings opened on `cat`, showing the chat's engine (the chat
/// toolbar's gear and Customize).
fn open_engine_settings(app: &AppWindow, cat: settings::Cat) {
    open_settings(app);
    SETTINGS.with(|p| {
        let mut p = p.borrow_mut();
        p.cat = Some(cat);
        p.query.clear();
        p.engine.clear();
    });
    app.set_settings_query("".into());
    refresh_settings(app);
}

/// Opens Settings on a category requested by a plugin (`editor/openSettings`),
/// optionally selecting a specific engine.
pub(crate) fn open_plugin_settings(app: &AppWindow, category: &str, engine: Option<&str>) {
    let cat = match category {
        "account" => settings::Cat::Account,
        "iso-accounts" => settings::Cat::IsoAccounts,
        "iso-engines" => settings::Cat::IsoEngines,
        "iso-usage" => settings::Cat::IsoUsage,
        "model" => settings::Cat::Model,
        "permissions" => settings::Cat::Permissions,
        "mcp" => settings::Cat::Mcp,
        _ => settings::Cat::Engine,
    };
    open_engine_settings(app, cat);
    if let Some(eng) = engine.filter(|s| !s.is_empty()) {
        SETTINGS.with(|p| p.borrow_mut().engine = eng.to_owned());
        refresh_settings(app);
    }
}

/// Settings… (⌘, / Ctrl+,): the page over the window.
fn open_settings(app: &AppWindow) {
    let (list, dir) = sidebar::plugins();
    let rows = list
        .iter()
        .map(|p| {
            let mut kinds = Vec::new();
            if p.info.has_ui {
                kinds.push("Panel");
            }
            if p.has_themes {
                kinds.push("Themes");
            }
            if !p.languages.is_empty() {
                kinds.push("Languages");
            }
            let mut detail = vec![p.info.version.clone()];
            if p.bundled {
                detail.push("built in".into());
            }
            if !p.languages.is_empty() {
                detail.push(p.languages.join(", "));
            }
            (p.info.name.clone(), kinds.join(", "), detail.into_iter().filter(|d| !d.is_empty()).collect::<Vec<_>>().join(" · "))
        })
        .collect();
    SETTINGS_PLUGINS.with(|c| *c.borrow_mut() = (rows, dir.map(|d| d.display().to_string()).unwrap_or_default()));
    SETTINGS.with(|p| {
        let mut p = p.borrow_mut();
        p.open = true;
        p.opened_for = None;
        SETTINGS_SHOWN.with(|k| *k.borrow_mut() = None);
        p.customize_asked = false;
    });
    // Drop any cached snapshot from a previous open so reopening on another
    // engine never flashes or sticks on the old engine's settings.
    plugins::with(|p| {
        p.remove_value("_settings");
        p.remove_value("_customize");
    });
    app.set_settings_open(true);
    refresh_settings(app);
    iso_accounts::reload(app);
}

/// The bench's way into an isolated window's own Settings page.
fn bench_open_iso_settings(app: &AppWindow, page: &str) {
    open_settings(app);
    let cat = match page {
        "engines" => settings::Cat::IsoEngines,
        "usage" => settings::Cat::IsoUsage,
        _ => settings::Cat::IsoAccounts,
    };
    SETTINGS.with(|p| p.borrow_mut().cat = Some(cat));
    refresh_settings(app);
}

fn close_settings(app: &AppWindow) {
    let was_open = SETTINGS.with(|p| {
        let mut p = p.borrow_mut();
        p.open = false;
        p.pending = None;
        p.opened_for.take()
    });
    // The plugin stops publishing what the page showed; drop cached values
    // so they cannot go stale while Settings is closed.
    if was_open.is_some() {
        plugins::with(|p| {
            p.remove_value("_settings");
            p.remove_value("_customize");
            p.action("settings_close");
        });
    }
    app.set_settings_open(false);
    app.set_settings_confirm_shown(false);
    app.invoke_focus_editor();
}

/// The Makelar Code panel, when it's the one running: its instance, whether
/// it waits for permission, why it stopped, and what it publishes.
fn agent_panel() -> Option<(String, bool, String, Option<serde_json::Value>, Option<serde_json::Value>)> {
    plugins::with(|p| {
        let panel = p.panel.as_ref().filter(|x| x.plugin.name == VIBE_PLUGIN)?;
        Some((
            panel.instance.clone(),
            panel.asking,
            panel.problem.clone().unwrap_or_default(),
            panel.values.get("_settings").cloned(),
            panel.values.get("_customize").cloned(),
        ))
    })
}

fn refresh_settings(app: &AppWindow) {
    if !SETTINGS.with(|p| p.borrow().open) {
        return;
    }
    let agent = agent_panel();
    let running = agent.as_ref().is_some_and(|(_, asking, problem, _, _)| !asking && problem.is_empty());
    // Ask the plugin to publish (again, for a new instance), and for
    // Customize's lists once one of its categories is shown.
    if let Some((instance, ..)) = agent.as_ref().filter(|_| running) {
        let (open, load) = SETTINGS.with(|p| {
            let mut p = p.borrow_mut();
            let open = p.opened_for.as_ref() != Some(instance);
            if open {
                p.opened_for = Some(instance.clone());
                p.customize_asked = false;
            }
            let load = p.cat().is_customize() && !p.customize_asked;
            if load {
                p.customize_asked = true;
            }
            (open, load)
        });
        if open {
            plugins::with(|p| p.action("settings_open"));
        }
        if load {
            plugins::with(|p| p.action("customize_load"));
        }
    }
    let (settings_value, customize_value) = match agent.as_ref() {
        Some((_, _, _, s, c)) if running => (s.clone(), c.clone()),
        _ => (None, None),
    };

    let saved = theme::saved().unwrap_or_default();
    let (themes, theme_index) = THEMES.with(|t| {
        let t = t.borrow();
        let list: Vec<(String, bool, String)> = t
            .iter()
            .map(|x| {
                let from = if x.id.starts_with("default-") { "Built in".to_owned() } else { x.id.split('.').next().unwrap_or_default().to_owned() };
                (x.label.clone(), x.palette.dark, from)
            })
            .collect();
        let current = THEME_ID.with(|c| c.borrow().clone());
        (list, t.iter().position(|x| x.id == current).unwrap_or(0))
    });
    let theme_mode = match saved.as_str() {
        SYSTEM_THEME => "system",
        "default-light" => "light",
        "default-dark" | "" => "dark",
        _ => "",
    };
    let (plugin_rows, plugins_dir) = SETTINGS_PLUGINS.with(|c| c.borrow().clone());
    let ed_prefs = format::prefs();
    let info = settings::AppInfo {
        mode: current_mode(app).as_settings().to_owned(),
        perf_shown: app.get_perf_shown(),
        open_at_last_user: format::prefs().open_at_last_user,
        quit_confirm: format::prefs().quit_confirm,
        format_on_save: ed_prefs.format_on_save,
        editor_font_size: format!("{:.0}", ed_prefs.font_size),
        editor_tab_size: ed_prefs.tab_size.to_string(),
        editor_insert_spaces: ed_prefs.insert_spaces,
        editor_word_wrap: ed_prefs.word_wrap,
        editor_trim_whitespace: ed_prefs.trim_trailing_whitespace,
        editor_final_newline: ed_prefs.insert_final_newline,
        editor_default_formatter: ed_prefs.default_formatter,
        text_size: theme::saved_text_size(),
        theme_mode: theme_mode.into(),
        plugins: plugin_rows,
        plugins_dir,
        agent_installed: plugins::panel_plugins().iter().any(|p| p.name == VIBE_PLUGIN),
        agent_running: running,
        agent_asking: agent.as_ref().is_some_and(|a| a.1),
        agent_problem: agent.as_ref().map(|a| a.2.clone()).unwrap_or_default(),
        isolation: iso_accounts::info(),
        browser: default_browser::status(),
    };

    settings::clear_choices();
    let (rows, cats, cat, filter) = SETTINGS.with(|p| {
        let mut p = p.borrow_mut();
        // A search that hides the shown category moves to its first match
        // (by name, keyword, or one of its rows).
        let cats = p.categories_with(&info, settings_value.as_ref(), customize_value.as_ref());
        if !cats.is_empty() && !cats.contains(&p.cat()) {
            p.cat = Some(cats[0]);
        }
        // Looking through the other categories' rows filled in their
        // pickers' choices: only the shown page's count.
        settings::clear_choices();
        let rows = p.build(&info, settings_value.as_ref(), customize_value.as_ref());
        (rows, cats, p.cat(), p.theme_filter)
    });

    // Nothing to redraw: the same categories, rows and gallery.
    let shown: Vec<usize> = (0..themes.len()).filter(|&i| filter == 0 || themes[i].1 == (filter == 1)).collect();
    let engine = SETTINGS.with(|p| settings::shown_engine(&p.borrow().engine, settings_value.as_ref()));
    let choices = settings::engine_choices(settings_value.as_ref());
    SETTINGS.with(|p| p.borrow_mut().engine_ids = choices.iter().map(|(id, _)| id.clone()).collect());
    let cat_key: Vec<(i32, String, bool)> = cats.iter().map(|c| (c.id() as i32, c.title().to_owned(), settings::needs_attention(*c, settings_value.as_ref(), &engine))).collect();
    let cat_key = (cat_key, engine.clone(), choices.clone());
    let key = (cat_key, rows.clone(), shown.clone(), theme_index);
    let same = SETTINGS_SHOWN.with(|k| k.borrow().as_ref() == Some(&key));
    SETTINGS_SHOWN.with(|k| *k.borrow_mut() = Some(key));
    if same && app.get_settings_cat() == cat.id() as i32 {
        return;
    }

    // The category list, under its sections' titles.
    let mut list = Vec::new();
    let mut group = None;
    let no_options = || ModelRc::new(VecModel::from(Vec::<SharedString>::new()));
    for c in cats {
        if group != Some(c.group()) {
            group = Some(c.group());
            if !c.group().is_empty() {
                list.push(SettingCat { id: -1, title: c.group().into(), header: true, attention: false, picker: false, options: no_options(), selected: -1 });
            }
            // The Engine section starts with the engine its pages show.
            if c.group() == "Engine" && settings_value.is_some() {
                let options: Vec<SharedString> = choices.iter().map(|(_, l)| l.into()).collect();
                let selected = choices.iter().position(|(id, _)| *id == engine).map_or(-1, |i| i as i32);
                list.push(SettingCat { id: -2, title: "Settings for".into(), header: false, attention: false, picker: true, options: ModelRc::new(VecModel::from(options)), selected });
            }
        }
        list.push(SettingCat {
            id: c.id() as i32,
            title: c.title().into(),
            header: false,
            attention: settings::needs_attention(c, settings_value.as_ref(), &engine),
            picker: false,
            options: no_options(),
            selected: -1,
        });
    }
    let engine_name = settings::engine_label(settings_value.as_ref(), &engine);
    app.set_settings_cats(ModelRc::new(VecModel::from(list)));
    app.set_settings_cat(cat.id() as i32);
    app.set_settings_title(if cat.needs_plugin() { format!("{} · {engine_name}", cat.title()).into() } else { cat.title().into() });
    app.set_settings_subtitle(cat.subtitle(&engine_name).into());

    // The theme gallery, through the Show filter.
    let c = |r: render::Rgba| Color::from_argb_u8(r.3, r.0, r.1, r.2);
    let cards: Vec<ThemeCard> = THEMES.with(|t| {
        let t = t.borrow();
        shown
            .iter()
            .filter_map(|&i| {
                let x = t.get(i)?;
                Some(ThemeCard {
                    label: x.label.as_str().into(),
                    source: themes[i].2.as_str().into(),
                    dark: x.palette.dark,
                    selected: i == theme_index,
                    canvas: c(x.palette.canvas),
                    sidebar: c(x.palette.sidebar),
                    accent: c(x.palette.accent),
                    text: c(x.palette.text),
                    dim: c(x.palette.secondary),
                })
            })
            .collect()
    });
    THEME_CARDS.with(|t| *t.borrow_mut() = shown);
    app.set_settings_themes(ModelRc::new(VecModel::from(cards)));

    let rows: Vec<SettingRow> = rows.into_iter().map(setting_row).collect();
    SETTINGS_ROWS.with(|model| {
        if model.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                model.set_row_data(i, r);
            }
        } else {
            model.set_vec(rows);
        }
    });
}

/// The chat's text size, as Settings → Appearance sets it.
fn apply_text_size(app: &AppWindow, size: &str) {
    let scale = settings::TEXT_SIZES.iter().find(|(v, ..)| *v == size).map_or(1.0, |(.., s)| *s);
    app.global::<Theme>().set_text_scale(scale);
}

fn setting_row(r: settings::Row) -> SettingRow {
    use settings::{Control, Kind, Status};
    let button = |b: settings::Button| SettingButton { label: b.label.into(), cmd: b.cmd as i32, primary: b.primary, destructive: b.destructive, enabled: b.enabled };
    SettingRow {
        kind: match r.kind {
            Kind::Header => 0,
            Kind::Footer => 1,
            Kind::Item => 2,
            Kind::Subhead => 3,
            Kind::Themes => 4,
            Kind::TextPreview => 5,
        },
        highlight: r.highlight,
        first_match: r.first_match,
        title: r.title.into(),
        detail: r.detail.into(),
        error: r.error.into(),
        value: r.value.into(),
        status: match r.status {
            Status::None => 0,
            Status::Ok => 1,
            Status::Warn => 2,
            Status::Error => 3,
            Status::Quiet => 4,
        },
        mono: r.mono,
        control: match r.control {
            Control::None => 0,
            Control::Toggle => 1,
            Control::Picker => 2,
            Control::Field => 3,
            Control::Secure => 4,
            Control::Busy => 5,
        },
        on: r.on,
        enabled: r.enabled,
        options: ModelRc::new(VecModel::from(r.options.into_iter().map(SharedString::from).collect::<Vec<_>>())),
        selected: r.selected,
        key: r.key.into(),
        placeholder: r.placeholder.into(),
        cmd: if r.cmd == usize::MAX { -1 } else { r.cmd as i32 },
        buttons: ModelRc::new(VecModel::from(r.buttons.into_iter().map(button).collect::<Vec<_>>())),
        menu: ModelRc::new(VecModel::from(r.menu.into_iter().map(button).collect::<Vec<_>>())),
        first: r.first,
        last: r.last,
    }
}

/// Runs command `cmd` of the shown rows with the control's `value`
/// (`confirmed`: its dialog was answered).
fn settings_act(app: &AppWindow, state: &Rc<RefCell<State>>, cmd: usize, value: &str, confirmed: bool) {
    use settings::{Cmd, Local};
    let Some(command) = SETTINGS.with(|p| p.borrow().cmds.get(cmd).cloned()) else { return };
    let chosen = settings::chosen(cmd, value);
    match command {
        Cmd::Plugin { confirm: Some(c), .. } if !confirmed => {
            SETTINGS.with(|p| p.borrow_mut().pending = Some((cmd, value.to_owned())));
            app.set_settings_confirm_title(c.title.into());
            app.set_settings_confirm_message(c.message.into());
            app.set_settings_confirm_button(c.button.into());
            app.set_settings_confirm_destructive(c.destructive);
            app.set_settings_confirm_shown(true);
            return;
        }
        Cmd::Plugin { ref clear, leave, .. } => {
            let Some((action, values)) = SETTINGS.with(|p| p.borrow().resolve(&command, &chosen)) else { return };
            plugins::with(|p| {
                for (k, v) in values {
                    p.set_value(&k, v);
                }
                p.action(&action);
            });
            SETTINGS.with(|p| {
                let mut p = p.borrow_mut();
                for key in clear {
                    p.drafts.insert(key.clone(), String::new());
                }
            });
            if leave {
                // It shows something in the chat: show the chat.
                close_settings(app);
                if current_mode(app) == WorkspaceMode::LockIn {
                    app.set_plugin_shown(true);
                }
                return;
            }
        }
        Cmd::Local(local) => match local {
            Local::Draft(key) => SETTINGS.with(|p| {
                p.borrow_mut().drafts.insert(key, chosen);
            }),
            Local::Sheet(kind) => {
                close_settings(app);
                return open_sheet(app, &kind);
            }
            Local::Iso(what, id) => {
                if what == "replace" {
                    SETTINGS.with(|p| p.borrow_mut().drafts.insert(format!("iso.key.{id}"), String::new()));
                } else {
                    let draft = |k: &str| SETTINGS.with(|p| p.borrow().draft(k));
                    for key in iso_accounts::act(app, &what, &id, &draft) {
                        SETTINGS.with(|p| p.borrow_mut().drafts.remove(&key));
                    }
                }
            }
            Local::Goto(engine, cat) => SETTINGS.with(|p| {
                let mut p = p.borrow_mut();
                p.engine = engine;
                p.cat = Some(settings::Cat::from_id(cat));
                p.query.clear();
            }),
            Local::Copy(text) => {
                if let Some(cb) = state.borrow_mut().clipboard.as_mut() {
                    let _ = cb.set_text(text);
                }
            }
            Local::Reveal(path) => reveal(std::path::Path::new(&path)),
            Local::DefaultBrowser(make) => {
                let done = if make { default_browser::make_default() } else { default_browser::give_back() };
                match done {
                    // macOS asks to confirm; the page shows the outcome once it's back.
                    Ok(()) => app.set_status(if make { "macOS asks whether to use Korupsi as the default browser".into() } else { "Gave the default browser back".into() }),
                    Err(e) => app.set_status(e.into()),
                }
                let weak = app.as_weak();
                slint::Timer::single_shot(Duration::from_secs(2), in_window!(move || refresh_settings(&weak.unwrap())));
            }
            Local::Theme => {
                let index = value.parse::<usize>().ok().and_then(|i| THEME_CARDS.with(|t| t.borrow().get(i).copied()));
                let id = index.and_then(|i| THEMES.with(|t| t.borrow().get(i).map(|t| t.id.clone())));
                if let Some(id) = id {
                    theme::save(&id);
                    apply_theme(app, Some(&id));
                    refresh_editor(app, &state.borrow());
                }
            }
            Local::ThemeMode => {
                let id = match chosen.as_str() {
                    "light" => "default-light",
                    "system" => SYSTEM_THEME,
                    _ => "default-dark",
                };
                theme::save(id);
                apply_theme(app, Some(id));
                refresh_editor(app, &state.borrow());
            }
            Local::ThemeFilter => SETTINGS.with(|p| p.borrow_mut().theme_filter = value.parse().unwrap_or(0)),
            Local::TextSize => {
                theme::save_text_size(&chosen);
                apply_text_size(app, &chosen);
            }
            Local::Mode => set_mode(app, state, WorkspaceMode::from_name(&chosen)),
            Local::FrameMonitor => {
                // Menu actions run on the next turn of the loop; redraw after.
                app.invoke_menu_action("toggle-fps".into());
                let weak = app.as_weak();
                slint::Timer::single_shot(Duration::from_millis(1), in_window!(move || refresh_settings(&weak.unwrap())));
            }
            Local::OpenAtLastUser => {
                format::update_prefs(|p| p.open_at_last_user = !p.open_at_last_user);
            }
            Local::QuitConfirm => {
                format::update_prefs(|p| p.quit_confirm = chosen.clone());
            }
            Local::FormatOnSave => format::set_on_save(!format::on_save()),
            Local::EditorFontSize => {
                if let Ok(sz) = chosen.parse::<f32>() {
                    apply_editor_font_size(app, state, sz);
                }
            }
            Local::EditorTabSize => {
                if let Ok(ts) = chosen.parse::<usize>() {
                    format::update_prefs(|p| p.tab_size = ts);
                    refresh_editor(app, &state.borrow());
                }
            }
            Local::EditorInsertSpaces => {
                format::update_prefs(|p| p.insert_spaces = !p.insert_spaces);
                refresh_editor(app, &state.borrow());
            }
            Local::EditorWordWrap => {
                let next = !format::prefs().word_wrap;
                format::update_prefs(|p| p.word_wrap = next);
                let mut s = state.borrow_mut();
                for e in s.all_editors_mut() {
                    e.set_word_wrap(next);
                }
                refresh_editor(app, &s);
            }
            Local::EditorTrimWhitespace => {
                format::update_prefs(|p| p.trim_trailing_whitespace = !p.trim_trailing_whitespace);
            }
            Local::EditorFinalNewline => {
                format::update_prefs(|p| p.insert_final_newline = !p.insert_final_newline);
            }
            Local::EditorDefaultFormatter => {
                format::update_prefs(|p| p.default_formatter = chosen.clone());
            }
            Local::StartPlugin => {
                let was_shown = app.get_plugin_shown();
                open_plugin(app, state, VIBE_PLUGIN);
                app.set_plugin_shown(was_shown);
            }
            Local::Decide(allow) => app.invoke_plugin_decide(allow),
            Local::OpenPluginsFolder => {
                if let Some(dir) = sidebar::plugins().1 {
                    let _ = std::fs::create_dir_all(&dir);
                    korupsi_plugin_sdk::sys::open_path(&dir);
                }
            }
        },
    }
    refresh_settings(app);
}

#[cfg(test)]
mod top_anchor_tests {
    use super::*;

    fn row(t: &str) -> Rc<plugin_view::Row> {
        Rc::new(plugin_view::Row { text: t.into(), ..Default::default() })
    }

    #[test]
    fn older_rows_anchor_on_the_first_row_that_came_back() {
        // The window began mid-turn: its loading row and the cut turn's
        // steps change once the turn's start loads (they fold together).
        let old: Vec<_> = ["Loading…", "step b", "step c", "msg 2", "reply 2", "msg 3"].map(row).into();
        let new: Vec<_> = ["Loading…", "msg 0", "reply 0", "msg 1", "3 steps", "msg 2", "reply 2", "msg 3"].map(row).into();
        assert_eq!(top_anchor(&old, &new), Some((3, 5)));
    }

    #[test]
    fn a_streaming_reply_has_no_anchor() {
        let old: Vec<_> = ["msg 1", "reply"].map(row).into();
        let new: Vec<_> = ["msg 1", "reply", "more"].map(row).into();
        assert_eq!(top_anchor(&old, &new), None);
    }
}

#[cfg(test)]
mod agent_roster_tests {
    use super::*;

    #[test]
    fn the_team_map_has_every_department_with_chiefs_first() {
        let bot = |id: &str, dept: &str, role: &str| AgentBot { id: id.into(), department: dept.into(), role: role.into(), ..AgentBot::default() };
        let bots = vec![bot("ada", "Research", "member"), bot("chief", "Research", "cos"), bot("solo", "", "member"), bot("eve", "Ops", "member")];
        let cols = team_departments(&["Research".to_owned(), "Design".to_owned()], &bots);
        let names: Vec<&str> = cols.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Research", "Design", "General", "Ops"], "the roster's order, then departments only a bot names");
        let research: Vec<String> = cols[0].1.iter().map(|b| b.id.to_string()).collect();
        assert_eq!(research, ["chief", "ada"]);
        assert!(cols[1].1.is_empty(), "an empty department still shows, to drop bots in");
        assert_eq!(cols[2].1[0].id, "solo");
    }

    #[test]
    fn last_activity_reads_as_time_ago() {
        let now = 10_000_000;
        assert_eq!(agent_time_ago(0, now), "");
        assert_eq!(agent_time_ago(now - 30, now), "now");
        assert_eq!(agent_time_ago(now - 5 * 60, now), "5m ago");
        assert_eq!(agent_time_ago(now - 4 * 3600, now), "4h ago");
        assert_eq!(agent_time_ago(now - 6 * 86_400, now), "6d ago");
        assert_eq!(agent_time_ago(now - 21 * 86_400, now), "3w ago");
    }

    #[test]
    fn a_bot_keeps_its_color() {
        assert_eq!(agent_bot_tint("yuki"), agent_bot_tint("yuki"));
        assert_eq!(agent_bot_tint("yuki").alpha(), 255);
    }
}

#[cfg(test)]
mod lazy_lines_tests {
    use super::*;

    #[test]
    fn builds_only_the_rows_asked_for() {
        let rows: Vec<(i32, u32, u32, Box<str>)> = (0..1_000_000u32).map(|i| (1, i + 1, i + 1, format!("line {i}").into_boxed_str())).collect();
        let model = LazyLines { rows, notify: Default::default() };
        assert_eq!(model.row_count(), 1_000_000);
        let row = model.row_data(999_999).unwrap();
        assert_eq!((row.old.as_str(), row.text.as_str()), ("1000000", "line 999999"));
        assert!(model.row_data(1_000_000).is_none());
    }
}

#[cfg(test)]
mod image_pair_tests {
    use super::*;

    #[test]
    fn svg_change_shows_both_pictures() {
        let dir = std::env::temp_dir().join(format!("korupsi-img-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap().status.success());
        git(&["init", "-q"]);
        std::fs::write(dir.join("a.svg"), r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#).unwrap();
        git(&["add", "."]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "a"]);
        std::fs::write(dir.join("a.svg"), r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10"/></svg>"#).unwrap();
        let pair = image_pair(&dir, "a.svg", None);
        assert!(pair.shown && pair.svg && pair.has_before && pair.has_after, "{}", pair.info);
        assert!(pair.info.contains("→"), "{}", pair.info);
        assert!(!image_pair(&dir, "a.rs", None).shown);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod repo_tests {
    use super::*;

    #[test]
    fn finds_nested_repositories_and_hides_them_from_the_outer_one() {
        let dir = std::env::temp_dir().join(format!("korupsi-repos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["", "backend", "apps/mobile", "node_modules/dep"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            korupsi_git::Git::new(dir.join(sub)).run(&["init", "-q"]).unwrap();
        }
        std::fs::write(dir.join("README"), "x").unwrap();
        let list = workspace_repositories(&dir);
        assert_eq!(list, vec![dir.clone(), dir.join("apps/mobile"), dir.join("backend")]);
        let data = load_git(&dir, &list[1..]);
        let paths: Vec<&str> = data.view.rows.iter().map(|r| r.path.as_str()).collect();
        assert!(paths.contains(&"README"), "{paths:?}");
        assert!(!paths.contains(&"backend/"), "{paths:?}");
        assert_eq!(repo_name(&dir, &list[1]), "apps/mobile");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// "#RRGGBB" as a color (a plugin's swatch or avatar color).
fn hex_color(text: &str) -> Option<slint::Color> {
    let hex = text.strip_prefix('#').filter(|h| h.len() == 6)?;
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some(slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

#[cfg(test)]
mod scratch_tests {
    use super::*;

    #[test]
    fn a_scratch_chat_becomes_a_git_project() {
        let base = std::env::temp_dir().join(format!("korupsi-scratch-test-{}", std::process::id()));
        let scratch = base.join("scratch-1");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("notes.md"), "idea").unwrap();
        assert!(turn_into_project(&scratch, &base, "../x").is_err());
        let to = turn_into_project(&scratch, &base, "My Tool").unwrap();
        assert!(!scratch.exists() && to.join(".git").is_dir());
        assert_eq!(std::fs::read_to_string(to.join("notes.md")).unwrap(), "idea");
        assert!(turn_into_project(&base.join("missing"), &base, "My Tool").unwrap_err().contains("exists"));
        assert!(!is_scratch(&to));
        std::fs::remove_dir_all(&base).ok();
    }
}

#[cfg(test)]
mod review_source_tests {
    use super::*;

    #[test]
    fn a_branch_and_a_commit_are_compared_through_git() {
        let dir = std::env::temp_dir().join(format!("korupsi-review-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap().status.success(), "{args:?}");
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        git(&["checkout", "-qb", "feature"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "second"]);
        assert_eq!(review_base(&dir).as_deref(), Some("main"));
        let (title, texts) = review_source_texts(&dir, &ReviewSource::Branch("main".into())).unwrap();
        assert_eq!(title, "Branch vs main");
        assert_eq!(texts, vec![("a.txt".to_owned(), "one\n".to_owned(), "one\ntwo\n".to_owned()), ("b.txt".to_owned(), String::new(), "new\n".to_owned())]);
        let (title, texts) = review_source_texts(&dir, &ReviewSource::LastCommit).unwrap();
        assert!(title.ends_with("second") && texts.len() == 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod stash_tests {
    use super::*;

    #[test]
    fn the_stash_keeps_the_newest_first_and_no_doubles() {
        let list = stash_push(vec!["a".into(), "b".into()], "b");
        assert_eq!(list, ["b", "a"]);
        let mut many = Vec::new();
        for n in 0..120 {
            many = stash_push(many, &n.to_string());
        }
        assert_eq!((many.len(), many[0].as_str()), (STASH_MAX, "119"));
        assert_eq!(stash_title("\n  Fix the parser\nand more"), "Fix the parser");
        assert!(stash_title(&"x".repeat(80)).ends_with('…'));
    }
}
