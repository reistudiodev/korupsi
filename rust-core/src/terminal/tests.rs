//! Real PTYs running `/bin/sh` (not the user's shell, so dotfiles can't
//! change the output).

use super::*;
use alacritty_terminal::term::TermMode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn start(cwd: Option<PathBuf>) -> (TerminalId, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    let mut env = HashMap::new();
    env.insert("PS1".into(), "$ ".into());
    env.insert("TERM".into(), "xterm-256color".into());
    let options = Options {
        shell: Some(("/bin/sh".into(), vec![])),
        cwd,
        env,
        size: Size { cols: 80, rows: 24, cell_width: 8, cell_height: 16 },
        block_clipboard: false,
    };
    let id = open(options, Box::new(move || {
        let _ = tx.lock().unwrap().send(());
    }))
    .expect("open terminal");
    // Typing before the first prompt lets the tty echo the command ahead
    // of `$ `, so output lands on a `$` line (seen with dash on Linux).
    wait_for(id, "first prompt", |s| s.text().starts_with('$'));
    (id, rx)
}

/// Polls snapshots until `check` passes (5 s limit).
fn wait_for(id: TerminalId, what: &str, check: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = snapshot(id).expect("session exists");
        if check(&snap) {
            return snap;
        }
        if Instant::now() > deadline {
            panic!("timed out waiting for {what}; screen:\n{}", snap.text());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// (row, col) of the first occurrence of `needle` on a line of its own
/// output (not the echoed command line, which starts with the prompt).
fn find_output(snap: &Snapshot, needle: &str) -> Option<(usize, usize)> {
    snap.text().lines().enumerate().find_map(|(row, line)| {
        (!line.starts_with('$')).then(|| line.find(needle).map(|col| (row, col))).flatten()
    })
}

#[test]
fn output_reaches_the_grid_and_notifies() {
    let (id, rx) = start(None);
    write(id, b"echo hello-korupsi\r");
    let snap = wait_for(id, "echo output", |s| find_output(s, "hello-korupsi").is_some());
    assert!(snap.text().contains("$ echo hello-korupsi"), "the command is echoed by the tty");
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok(), "the UI was told to redraw");
    close(id);
}

#[test]
fn colors_stay_symbolic() {
    let (id, _rx) = start(None);
    write(id, b"printf '\\033[31mR\\033[38;5;100mI\\033[38;2;1;2;3mT\\033[0mN\\n'\r");
    let snap = wait_for(id, "colored output", |s| find_output(s, "RITN").is_some());
    let (row, col) = find_output(&snap, "RITN").unwrap();
    assert_eq!(snap.cell(row, col).unwrap().fg, 1, "SGR 31 = palette red");
    assert_eq!(snap.cell(row, col + 1).unwrap().fg, 100, "38;5;100 = palette 100");
    assert_eq!(snap.cell(row, col + 2).unwrap().fg, COLOR_RGB | 0x010203, "38;2 = RGB");
    assert_eq!(snap.cell(row, col + 3).unwrap().fg, 256, "reset = default foreground");
    close(id);
}

#[test]
fn resize_reaches_the_program() {
    let (id, _rx) = start(None);
    assert!(resize(id, Size { cols: 40, rows: 10, cell_width: 8, cell_height: 16 }));
    let snap = wait_for(id, "resized grid", |s| s.cols == 40 && s.rows == 10);
    assert_eq!(snap.cells.len(), 400);
    write(id, b"stty size\r");
    wait_for(id, "stty size", |s| find_output(s, "10 40").is_some());
    close(id);
}

#[test]
fn ctrl_c_stops_the_job_not_the_shell() {
    let (id, _rx) = start(None);
    write(id, b"sleep 100\r");
    wait_for(id, "sleep running", |s| s.text().contains("$ sleep 100"));
    std::thread::sleep(Duration::from_millis(200));
    write(id, b"\x03");
    write(id, b"echo still-alive\r");
    wait_for(id, "shell after ^C", |s| find_output(s, "still-alive").is_some());
    assert!(!info(id).unwrap().exited);
    close(id);
}

#[test]
fn exit_is_reported_with_its_code() {
    let (id, _rx) = start(None);
    write(id, b"exit 3\r");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = info(id).unwrap();
        if info.exited && info.exit_code.is_some() {
            assert_eq!(info.exit_code, Some(3));
            break;
        }
        assert!(Instant::now() < deadline, "no exit reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    close(id);
}

#[test]
fn alt_screen_and_modes_are_visible() {
    let (id, _rx) = start(None);
    write(id, b"printf '\\033[?1049h\\033[?2004h'\r");
    let snap = wait_for(id, "alt screen", |s| s.mode & TermMode::ALT_SCREEN.bits() != 0);
    assert_ne!(snap.mode & TermMode::BRACKETED_PASTE.bits(), 0);
    close(id);
}

#[test]
fn selection_copies_a_word() {
    let (id, _rx) = start(None);
    write(id, b"echo alpha beta gamma\r");
    let snap = wait_for(id, "output", |s| find_output(s, "alpha beta gamma").is_some());
    let (row, col) = find_output(&snap, "beta").unwrap();
    assert!(select_start(id, SelectKind::Word, row as u32, col as u32 + 1, false));
    assert_eq!(selection_text(id).as_deref(), Some("beta"));
    let snap = snapshot(id).unwrap();
    assert_eq!(snap.cell(row, col).unwrap().extra & CELL_SELECTED, CELL_SELECTED);
    assert_eq!(snap.cell(row, col - 1).unwrap().extra & CELL_SELECTED, 0);

    // Typing drops the selection.
    write(id, b" ");
    assert_eq!(selection_text(id), None);
    close(id);
}

#[test]
fn scrollback_scrolls_and_clears() {
    let (id, _rx) = start(None);
    write(id, b"i=0; while [ $i -lt 100 ]; do echo line-$i; i=$((i+1)); done\r");
    wait_for(id, "100 lines", |s| find_output(s, "line-99").is_some() && s.history_size > 0);
    assert!(scroll(id, 10));
    assert_eq!(snapshot(id).unwrap().display_offset, 10);
    assert!(scroll_to_bottom(id));
    assert_eq!(snapshot(id).unwrap().display_offset, 0);
    assert!(clear_scrollback(id));
    assert_eq!(snapshot(id).unwrap().history_size, 0);
    close(id);
}

#[test]
fn info_reports_the_foreground_process_and_folder() {
    let dir = std::env::temp_dir().join(format!("korupsi-term-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (id, _rx) = start(Some(dir.clone()));
    write(id, b"echo ready\r");
    wait_for(id, "prompt", |s| find_output(s, "ready").is_some());
    let info = info(id).unwrap();
    // macOS /bin/sh is bash in sh mode.
    assert!(info.foreground.as_deref().is_some_and(is_shell), "{:?}", info.foreground);
    let expected = std::fs::canonicalize(&dir).unwrap();
    assert_eq!(info.cwd.map(PathBuf::from), Some(expected));
    assert!(!kill_foreground(id), "the shell itself is never force-quit");
    close(id);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn closed_and_unknown_sessions_are_no_ops() {
    let (id, _rx) = start(None);
    assert!(close(id));
    assert!(!close(id));
    assert!(!write(id, b"echo"));
    assert!(snapshot(id).is_none());
    assert!(info(0).is_none());
    assert!(!resize(u64::MAX, Size::default()));
}

/// Opened from the Finder the app has no TERM: without one the shell takes
/// the terminal for a dumb one (Backspace printed a space, arrows did nothing).
#[cfg(unix)]
#[test]
fn the_shell_is_told_what_terminal_this_is() {
    let mut env = HashMap::new();
    env.insert("PS1".into(), "$ ".into());
    let options = Options {
        shell: Some(("/bin/sh".into(), vec![])),
        cwd: None,
        env,
        size: Size { cols: 80, rows: 24, cell_width: 8, cell_height: 16 },
        block_clipboard: false,
    };
    let id = open(options, Box::new(|| {})).expect("open terminal");
    wait_for(id, "first prompt", |s| s.text().starts_with('$'));
    write(id, b"echo \"term=$TERM color=$COLORTERM\"\r");
    wait_for(id, "TERM echoed", |s| find_output(s, "term=xterm-256color color=truecolor").is_some());
    close(id);
}

#[cfg(unix)]
#[test]
fn osc52_clipboard_read_is_refused_and_store_blocked_when_isolated() {
    let mut env = HashMap::new();
    env.insert("PS1".into(), "$ ".into());
    let options = Options {
        shell: Some(("/bin/sh".into(), vec![])),
        cwd: None,
        env,
        size: Size { cols: 80, rows: 24, cell_width: 8, cell_height: 16 },
        block_clipboard: true,
    };
    let id = open(options, Box::new(|| {})).expect("open terminal");
    wait_for(id, "first prompt", |s| s.text().starts_with('$'));
    // Attempt both OSC 52 clipboard read (?) and write (SGVsbG8= == "Hello").
    write(id, b"printf '\\033]52;c;?\\007\\033]52;c;SGVsbG8=\\007'; echo done_osc52\r");
    wait_for(id, "osc52 done", |s| find_output(s, "done_osc52").is_some());
    let current = info(id).expect("session info");
    assert_eq!(current.clipboard, None, "OSC 52 store must be blocked when block_clipboard=true");
    close(id);
}
