//! The integrated terminal: the user's login shell on a real pseudoterminal,
//! parsed by `alacritty_terminal` (VT parser, grid, scrollback, selection).
//!
//! Each session owns a PTY, a `Term` and Alacritty's PTY reader thread. The
//! reader parses output into the grid and calls `notify` once; the UI then
//! takes a [`Snapshot`] of the visible cells, which re-arms the notification.
//! Output arriving faster than the UI draws therefore costs one wakeup per
//! frame, not one per read. Colors stay symbolic (palette index or RGB):
//! the UI resolves them against its theme.
//!
//! Sessions are addressed by `u64` ids like buffers; an unknown id is a
//! no-op, never a panic.

mod snapshot;
mod sys;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::Rgb;

pub use snapshot::{Snapshot, TerminalCell, CELL_SELECTED, COLOR_RGB};

pub type TerminalId = u64;

/// Lines of scrollback kept per session.
const SCROLLBACK: usize = 10_000;

/// How to start a session.
#[derive(Debug, Default, Clone)]
pub struct Options {
    /// Program and arguments; `None` = the user's login shell, started the
    /// way Terminal.app does (`login -fp`).
    pub shell: Option<(String, Vec<String>)>,
    pub cwd: Option<PathBuf>,
    /// Added to (or replacing) the app's own environment.
    pub env: HashMap<String, String>,
    pub size: Size,
    /// When `true` (e.g. Untrusted/Isolated workspaces), refuse OSC 52
    /// clipboard writes as well (OSC 52 clipboard reads are always refused).
    pub block_clipboard: bool,
}

/// Grid size in cells, plus the cell size in pixels (programs may ask for
/// it, and `TIOCGWINSZ` reports it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl Default for Size {
    fn default() -> Self {
        Self { cols: 80, rows: 24, cell_width: 8, cell_height: 16 }
    }
}

impl Size {
    fn clamped(self) -> Self {
        Self {
            cols: self.cols.max(2),
            rows: self.rows.max(1),
            cell_width: self.cell_width.max(1),
            cell_height: self.cell_height.max(1),
        }
    }

    fn window(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.cols,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

/// What the UI shows around the grid. `bell` and `clipboard` are consumed
/// by reading them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Info {
    /// Set by the program (OSC 0/2); `None` = show the foreground process.
    pub title: Option<String>,
    /// Name of the foreground process ("zsh", "npm", "vim").
    pub foreground: Option<String>,
    /// Working directory of the foreground process.
    pub cwd: Option<String>,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub bell: bool,
    /// Text a program asked to copy (OSC 52).
    pub clipboard: Option<String>,
}

/// Selection granularity, as chosen by click count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectKind {
    Simple,
    Word,
    Line,
    Block,
}

// ── Events from the PTY thread ──────────────────────────────────────────

/// Called from the PTY thread when new content is ready to draw.
pub type Notify = Box<dyn Fn() + Send + Sync>;

struct Shared {
    /// Taken by `close`: the lock makes close wait for a callback already
    /// running, so none runs after it returns.
    notify: Mutex<Option<Notify>>,
    /// A wakeup was sent and no snapshot has been taken since.
    pending: AtomicBool,
    title: Mutex<Option<String>>,
    exited: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    bell: AtomicBool,
    clipboard: Mutex<Option<String>>,
    /// When `true`, ignore OSC 52 clipboard write requests from the PTY.
    block_clipboard: bool,
    /// Theme colors reported to programs that ask (OSC 4/10/11/12).
    palette: Mutex<HashMap<usize, Rgb>>,
    size: Mutex<Size>,
    /// Set right after the event loop is created; replies (DSR, colors)
    /// are written back through it.
    sender: OnceLock<EventLoopSender>,
}

impl Shared {
    fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            if let Some(notify) = self.notify.lock().unwrap().as_ref() {
                notify();
            }
        }
    }

    fn reply(&self, text: String) {
        if let Some(sender) = self.sender.get() {
            let _ = sender.send(Msg::Input(Cow::Owned(text.into_bytes())));
        }
    }
}

#[derive(Clone)]
struct Proxy(Arc<Shared>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        let shared = &self.0;
        match event {
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => shared.wake(),
            Event::Title(title) => {
                *shared.title.lock().unwrap() = Some(title);
                shared.wake();
            }
            Event::ResetTitle => {
                *shared.title.lock().unwrap() = None;
                shared.wake();
            }
            Event::Bell => {
                shared.bell.store(true, Ordering::Release);
                shared.wake();
            }
            Event::PtyWrite(text) => shared.reply(text),
            Event::ColorRequest(index, format) => {
                let color = shared.palette.lock().unwrap().get(&index).copied();
                // Unknown slot: answer anyway, programs wait for a reply.
                let rgb = color.unwrap_or(if index == 257 {
                    Rgb { r: 0, g: 0, b: 0 }
                } else {
                    Rgb { r: 0xcc, g: 0xcc, b: 0xcc }
                });
                shared.reply(format(rgb));
            }
            Event::TextAreaSizeRequest(format) => {
                let size = *shared.size.lock().unwrap();
                shared.reply(format(size.window()));
            }
            Event::ClipboardStore(_, text) => {
                if !shared.block_clipboard {
                    *shared.clipboard.lock().unwrap() = Some(text);
                    shared.wake();
                }
            }
            // Reading the clipboard from a program (OSC 52 paste) is refused:
            // anything running in the shell could exfiltrate it.
            Event::ClipboardLoad(..) => {}
            Event::ChildExit(status) => {
                *shared.exit_code.lock().unwrap() = sys::exit_code(status);
                shared.exited.store(true, Ordering::Release);
                shared.wake();
            }
            Event::Exit => {
                shared.exited.store(true, Ordering::Release);
                shared.wake();
            }
        }
    }
}

// ── Sessions ────────────────────────────────────────────────────────────

struct Session {
    term: Arc<FairMutex<Term<Proxy>>>,
    shared: Arc<Shared>,
    /// Our own handle on the PTY, for the foreground job.
    master: sys::Master,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    fn send(&self, msg: Msg) -> bool {
        self.shared.sender.get().is_some_and(|s| s.send(msg).is_ok())
    }

    /// Process group in the foreground of the terminal (the shell at its
    /// prompt, or the job it is running).
    fn foreground_pgrp(&self) -> Option<i32> {
        sys::foreground_pgrp(&self.master)
    }
}

fn sessions() -> &'static Mutex<HashMap<TerminalId, Arc<Session>>> {
    static SESSIONS: OnceLock<Mutex<HashMap<TerminalId, Arc<Session>>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn session(id: TerminalId) -> Option<Arc<Session>> {
    sessions().lock().unwrap().get(&id).cloned()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Starts a shell on a new PTY. `notify` runs on the PTY thread whenever
/// there is something new to draw (take a [`snapshot`] to re-arm it).
pub fn open(options: Options, notify: Notify) -> io::Result<TerminalId> {
    let size = options.size.clamped();
    let shared = Arc::new(Shared {
        notify: Mutex::new(Some(notify)),
        pending: AtomicBool::new(false),
        title: Mutex::new(None),
        exited: AtomicBool::new(false),
        exit_code: Mutex::new(None),
        bell: AtomicBool::new(false),
        clipboard: Mutex::new(None),
        block_clipboard: options.block_clipboard,
        palette: Mutex::new(HashMap::new()),
        size: Mutex::new(size),
        sender: OnceLock::new(),
    });

    let config = Config { scrolling_history: SCROLLBACK, ..Config::default() };
    let term = Arc::new(FairMutex::new(Term::new(config, &size, Proxy(shared.clone()))));

    // An app opened from the Finder or the Dock has no TERM: the shell then
    // takes the terminal for a dumb one (Backspace prints a space, arrows do
    // nothing). Say what this terminal is (alacritty's own `setup_env`, per
    // terminal instead of on the whole process), unless the caller did.
    let mut env = options.env;
    env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
    env.entry("COLORTERM".into()).or_insert_with(|| "truecolor".into());
    let pty_options = tty::Options {
        shell: options.shell.map(|(program, args)| tty::Shell::new(program, args)),
        working_directory: options.cwd,
        drain_on_exit: true,
        env,
        #[cfg(windows)]
        escape_args: true,
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let pty = tty::new(&pty_options, size.window(), id)?;
    let master = sys::master(&pty)?;

    let event_loop = EventLoop::new(term.clone(), Proxy(shared.clone()), pty, true, false)?;
    let _ = shared.sender.set(event_loop.channel());
    let handle = event_loop.spawn();
    // The loop hands back the PTY when it ends; dropping it there (on the
    // loop's thread) hangs up the shell and reaps it.
    let thread = std::thread::Builder::new()
        .name("korupsi-terminal-reaper".into())
        .spawn(move || {
            let _ = handle.join();
        })?;

    let session = Arc::new(Session { term, shared, master, thread: Mutex::new(Some(thread)) });
    sessions().lock().unwrap().insert(id, session);
    Ok(id)
}

/// Sends bytes to the program (keys, paste). Typing returns the view to
/// the bottom and drops the selection, as every terminal does.
pub fn write(id: TerminalId, bytes: &[u8]) -> bool {
    let Some(session) = session(id) else { return false };
    if bytes.is_empty() {
        return true;
    }
    {
        let mut term = session.term.lock();
        if term.grid().display_offset() != 0 {
            term.scroll_display(Scroll::Bottom);
        }
        term.selection = None;
    }
    session.send(Msg::Input(Cow::Owned(bytes.to_vec())))
}

/// Changes the grid size; the shell gets `SIGWINCH`.
pub fn resize(id: TerminalId, size: Size) -> bool {
    let Some(session) = session(id) else { return false };
    let size = size.clamped();
    {
        let mut current = session.shared.size.lock().unwrap();
        if *current == size {
            return true;
        }
        *current = size;
    }
    session.term.lock().resize(size);
    session.send(Msg::Resize(size.window()))
}

/// The visible cells, cursor and modes. Re-arms the "new content" notify.
pub fn snapshot(id: TerminalId) -> Option<Snapshot> {
    let session = session(id)?;
    // Cleared before reading: output parsed after this point notifies again.
    session.shared.pending.store(false, Ordering::Release);
    let term = session.term.lock();
    Some(Snapshot::capture(&term))
}

/// Scrolls the view through the scrollback (positive = up, into history).
pub fn scroll(id: TerminalId, lines: i32) -> bool {
    let Some(session) = session(id) else { return false };
    session.term.lock().scroll_display(Scroll::Delta(lines));
    session.shared.wake();
    true
}

pub fn scroll_to_bottom(id: TerminalId) -> bool {
    let Some(session) = session(id) else { return false };
    session.term.lock().scroll_display(Scroll::Bottom);
    session.shared.wake();
    true
}

/// Clears the scrollback (the visible screen stays; the UI sends Ctrl+L so
/// the shell redraws its prompt at the top).
pub fn clear_scrollback(id: TerminalId) -> bool {
    let Some(session) = session(id) else { return false };
    {
        let mut term = session.term.lock();
        term.scroll_display(Scroll::Bottom);
        term.selection = None;
        term.grid_mut().clear_history();
    }
    session.shared.wake();
    true
}

/// Converts a cell in the visible grid (row 0 = top of the view) to a grid
/// point, which accounts for the scrollback offset.
fn grid_point(term: &Term<Proxy>, row: u32, col: u32) -> Point {
    let offset = term.grid().display_offset() as i32;
    let last_line = term.screen_lines() as i32 - 1;
    let line = (row as i32).min(last_line) - offset;
    let col = (col as usize).min(term.columns().saturating_sub(1));
    Point::new(Line(line), Column(col))
}

/// Starts a selection at a visible cell. `right` = the pointer is on the
/// cell's right half (so a drag selects from the next character).
pub fn select_start(id: TerminalId, kind: SelectKind, row: u32, col: u32, right: bool) -> bool {
    let Some(session) = session(id) else { return false };
    {
        let mut term = session.term.lock();
        let point = grid_point(&term, row, col);
        let ty = match kind {
            SelectKind::Simple => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
            SelectKind::Block => SelectionType::Block,
        };
        let side = if right { Side::Right } else { Side::Left };
        term.selection = Some(Selection::new(ty, point, side));
    }
    session.shared.wake();
    true
}

/// Extends the selection to a visible cell (drag, Shift-click).
pub fn select_update(id: TerminalId, row: u32, col: u32, right: bool) -> bool {
    let Some(session) = session(id) else { return false };
    {
        let mut term = session.term.lock();
        let point = grid_point(&term, row, col);
        let side = if right { Side::Right } else { Side::Left };
        match term.selection.as_mut() {
            Some(selection) => selection.update(point, side),
            None => term.selection = Some(Selection::new(SelectionType::Simple, point, side)),
        }
    }
    session.shared.wake();
    true
}

/// Selects everything, scrollback included.
pub fn select_all(id: TerminalId) -> bool {
    let Some(session) = session(id) else { return false };
    {
        let mut term = session.term.lock();
        let top = term.topmost_line();
        let bottom = term.bottommost_line();
        let last = term.last_column();
        let mut selection = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
        selection.update(Point::new(bottom, last), Side::Right);
        term.selection = Some(selection);
    }
    session.shared.wake();
    true
}

pub fn select_clear(id: TerminalId) -> bool {
    let Some(session) = session(id) else { return false };
    session.term.lock().selection = None;
    session.shared.wake();
    true
}

/// The selected text (wrapped lines joined, trailing blanks trimmed).
pub fn selection_text(id: TerminalId) -> Option<String> {
    let session = session(id)?;
    let term = session.term.lock();
    term.selection_to_string().filter(|s| !s.is_empty())
}

/// Colors answered to programs that query them: `index` 0–255 is the
/// palette, 256 foreground, 257 background, 258 cursor.
pub fn set_palette(id: TerminalId, colors: &[(usize, [u8; 3])]) -> bool {
    let Some(session) = session(id) else { return false };
    let mut palette = session.shared.palette.lock().unwrap();
    for &(index, [r, g, b]) in colors {
        palette.insert(index, Rgb { r, g, b });
    }
    true
}

/// Title, foreground process, folder and exit state.
pub fn info(id: TerminalId) -> Option<Info> {
    let session = session(id)?;
    let shared = &session.shared;
    let foreground = session.foreground_pgrp();
    let title = shared.title.lock().unwrap().clone();
    let exit_code = *shared.exit_code.lock().unwrap();
    let clipboard = shared.clipboard.lock().unwrap().take();
    let info = Info {
        title,
        foreground: foreground.and_then(sys::process_name),
        cwd: foreground.and_then(sys::process_cwd),
        exited: shared.exited.load(Ordering::Acquire),
        exit_code,
        bell: shared.bell.swap(false, Ordering::AcqRel),
        clipboard,
    };
    Some(info)
}

/// Force-quits the foreground job (never the shell itself).
pub fn kill_foreground(id: TerminalId) -> bool {
    let Some(session) = session(id) else { return false };
    let Some(pgrp) = session.foreground_pgrp() else { return false };
    // At the prompt the shell is the foreground group: nothing to kill.
    if sys::process_name(pgrp).is_some_and(|name| is_shell(&name)) {
        return false;
    }
    sys::kill_group(pgrp)
}

/// Ends the session: the shell gets `SIGHUP` (and passes it to its jobs)
/// and is reaped on a background thread, so closing never blocks the UI.
/// `notify` never runs after this returns.
pub fn close(id: TerminalId) -> bool {
    let Some(session) = sessions().lock().unwrap().remove(&id) else { return false };
    session.shared.notify.lock().unwrap().take();
    session.send(Msg::Shutdown);
    // Joining here would block on a shell that ignores SIGHUP; the reaper
    // thread finishes on its own.
    drop(session.thread.lock().unwrap().take());
    true
}

fn is_shell(name: &str) -> bool {
    matches!(name.trim_start_matches('-'), "zsh" | "bash" | "sh" | "fish" | "dash" | "tcsh" | "csh" | "ksh" | "nu" | "login" | "cmd" | "powershell" | "pwsh")
}

// The tests drive `/bin/sh`, which Windows doesn't have.
#[cfg(all(test, unix))]
mod tests;
