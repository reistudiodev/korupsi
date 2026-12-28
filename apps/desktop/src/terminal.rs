//! The integrated terminal: `editor_core::terminal` runs the shell on a PTY
//! (ConPTY on Windows) and parses its output; this turns a snapshot of the
//! grid into rows of same-styled runs, and keys into the bytes a terminal
//! sends.

use editor_core::terminal::{self, Snapshot, TerminalId, CELL_SELECTED, COLOR_RGB};
use slint::platform::Key;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// The terminal's colors follow the theme: its text and canvas, and an
/// ANSI set that reads on a dark or a light background.
#[derive(Clone, Copy)]
pub struct Colors {
    pub fg: Rgb,
    pub bg: Rgb,
    pub selection: Rgb,
    ansi: &'static [Rgb; 16],
}

impl Colors {
    pub fn from_theme() -> Self {
        let p = crate::theme::current();
        let rgb = |c: crate::render::Rgba| Rgb(c.0, c.1, c.2);
        let bg = rgb(p.canvas);
        let light = (bg.0 as u32 * 299 + bg.1 as u32 * 587 + bg.2 as u32 * 114) / 1000 > 140;
        // The accent at a third over the background.
        let mix = |a: u8, b: u8| ((a as u16 + 2 * b as u16) / 3) as u8;
        let selection = Rgb(mix(p.accent.0, bg.0), mix(p.accent.1, bg.1), mix(p.accent.2, bg.2));
        Colors { fg: rgb(p.text), bg, selection, ansi: if light { &ANSI_LIGHT } else { &ANSI } }
    }
}

/// The 16 colors on a dark background (a dim xterm set).
const ANSI: [Rgb; 16] = [
    Rgb(0x1e, 0x1d, 0x2a), Rgb(0xf0, 0x6b, 0x7a), Rgb(0x7f, 0xd8, 0x8f), Rgb(0xe8, 0xc9, 0x6b),
    Rgb(0x7a, 0xa2, 0xf7), Rgb(0xc0, 0x8b, 0xf6), Rgb(0x6c, 0xd0, 0xd6), Rgb(0xc8, 0xc6, 0xd4),
    Rgb(0x55, 0x52, 0x6b), Rgb(0xff, 0x86, 0x93), Rgb(0x9c, 0xf0, 0xaa), Rgb(0xff, 0xdf, 0x88),
    Rgb(0x98, 0xb8, 0xff), Rgb(0xd4, 0xa8, 0xff), Rgb(0x8c, 0xe6, 0xec), Rgb(0xf4, 0xf3, 0xfa),
];

/// …and on a light one (darker, so they read on paper-like themes).
const ANSI_LIGHT: [Rgb; 16] = [
    Rgb(0x3b, 0x3a, 0x45), Rgb(0xc4, 0x2b, 0x3c), Rgb(0x2a, 0x8a, 0x3e), Rgb(0x9a, 0x6e, 0x00),
    Rgb(0x2f, 0x5f, 0xd0), Rgb(0x8a, 0x3f, 0xc8), Rgb(0x13, 0x86, 0x8e), Rgb(0x6b, 0x69, 0x78),
    Rgb(0x5e, 0x5c, 0x6b), Rgb(0xd9, 0x3b, 0x4d), Rgb(0x34, 0x9e, 0x4b), Rgb(0xb0, 0x80, 0x00),
    Rgb(0x3d, 0x6f, 0xe0), Rgb(0x9b, 0x52, 0xd9), Rgb(0x1a, 0x98, 0xa0), Rgb(0x2a, 0x29, 0x33),
];

/// A color from a snapshot cell on the dark set: RGB, or a palette slot
/// (see `snapshot::COLOR_RGB`). `None` = the default background.
#[cfg(test)]
fn resolve(color: u32, is_bg: bool) -> Option<Rgb> {
    resolve_in(&Colors { fg: Rgb(0xe0, 0xdf, 0xe8), bg: Rgb(0x12, 0x11, 0x19), selection: Rgb(0x3d, 0x37, 0x6b), ansi: &ANSI }, color, is_bg)
}

fn resolve_in(k: &Colors, color: u32, is_bg: bool) -> Option<Rgb> {
    if color & COLOR_RGB != 0 {
        return Some(Rgb((color >> 16) as u8, (color >> 8) as u8, color as u8));
    }
    let slot = color as usize;
    Some(match slot {
        0..=15 => k.ansi[slot],
        16..=231 => {
            let i = slot - 16;
            let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
            Rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        232..=255 => {
            let v = (8 + (slot - 232) * 10) as u8;
            Rgb(v, v, v)
        }
        257 if is_bg => return None,
        257 => k.bg,
        259..=266 => dim(k.ansi[slot - 259]),
        268 => dim(k.fg),
        _ => k.fg,
    })
}

fn dim(c: Rgb) -> Rgb {
    Rgb((c.0 as u16 * 2 / 3) as u8, (c.1 as u16 * 2 / 3) as u8, (c.2 as u16 * 2 / 3) as u8)
}

pub struct Run {
    pub col: usize,
    pub text: String,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub bold: bool,
}

const INVERSE: u16 = 0x1;
const BOLD: u16 = 0x2;
const WIDE_SPACER: u16 = 0x40;
const DIM: u16 = 0x80;
const HIDDEN: u16 = 0x100;

/// Rows of runs: neighboring cells with the same style are one run, so a
/// row is a handful of text items, not `cols` of them.
pub fn rows(snap: &Snapshot) -> Vec<Vec<Run>> {
    let k = Colors::from_theme();
    let cols = snap.cols as usize;
    (0..snap.rows as usize)
        .map(|r| {
            let mut runs: Vec<Run> = Vec::new();
            let mut after_wide = false;
            for c in 0..cols {
                let cell = snap.cells[r * cols + c];
                if cell.flags & WIDE_SPACER != 0 {
                    after_wide = true;
                    continue;
                }
                let mut fg = resolve_in(&k, cell.fg, false).unwrap_or(k.fg);
                let mut bg = resolve_in(&k, cell.bg, true);
                if cell.flags & INVERSE != 0 {
                    (fg, bg) = (bg.unwrap_or(k.bg), Some(fg));
                }
                if cell.extra & CELL_SELECTED != 0 {
                    bg = Some(k.selection);
                }
                if cell.flags & DIM != 0 {
                    fg = dim(fg);
                }
                let ch = if cell.flags & HIDDEN != 0 { ' ' } else { char::from_u32(cell.ch).unwrap_or(' ') };
                let ch = if ch == '\0' { ' ' } else { ch };
                let bold = cell.flags & BOLD != 0;
                match runs.last_mut() {
                    Some(run) if !after_wide && run.fg == fg && run.bg == bg && run.bold == bold => run.text.push(ch),
                    _ => runs.push(Run { col: c, text: ch.to_string(), fg, bg, bold }),
                }
                after_wide = false;
            }
            // Trailing blanks without a background draw nothing.
            if let Some(last) = runs.last_mut() {
                if last.bg.is_none() {
                    let trimmed = last.text.trim_end().len();
                    last.text.truncate(trimmed);
                }
            }
            runs.retain(|r| !r.text.is_empty());
            runs
        })
        .collect()
}

/// What a key sends to the program. `ctrl` is the physical Control key.
pub fn key_bytes(text: &str, ctrl: bool, alt: bool, app_cursor: bool) -> Option<Vec<u8>> {
    let mut chars = text.chars();
    let c = chars.next()?;
    let single = chars.next().is_none();
    let k = |key: Key| -> char { key.into() };
    let arrow = |final_byte: char| {
        let lead = if app_cursor { "\x1bO" } else { "\x1b[" };
        Some(format!("{lead}{final_byte}").into_bytes())
    };
    if single {
        match c {
            _ if c == k(Key::Return) => return Some(b"\r".to_vec()),
            _ if c == k(Key::Backspace) => return Some(vec![0x7f]),
            _ if c == k(Key::Tab) => return Some(b"\t".to_vec()),
            _ if c == k(Key::Escape) => return Some(vec![0x1b]),
            _ if c == k(Key::UpArrow) => return arrow('A'),
            _ if c == k(Key::DownArrow) => return arrow('B'),
            _ if c == k(Key::RightArrow) => return arrow('C'),
            _ if c == k(Key::LeftArrow) => return arrow('D'),
            _ if c == k(Key::Home) => return arrow('H'),
            _ if c == k(Key::End) => return arrow('F'),
            _ if c == k(Key::Delete) => return Some(b"\x1b[3~".to_vec()),
            _ if c == k(Key::PageUp) => return Some(b"\x1b[5~".to_vec()),
            _ if c == k(Key::PageDown) => return Some(b"\x1b[6~".to_vec()),
            _ => {}
        }
        // Other special keys (F-keys, modifiers alone) live in the private use area.
        if ('\u{F700}'..='\u{F8FF}').contains(&c) || c == k(Key::Shift) || c == k(Key::Control) {
            return None;
        }
        if ctrl && c.is_ascii_alphabetic() {
            return Some(vec![(c.to_ascii_lowercase() as u8) & 0x1f]);
        }
    }
    let mut bytes = text.as_bytes().to_vec();
    if alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

/// What pasting `text` sends: line breaks become Return, and a program
/// that asked for bracketed paste (mode 0x10) gets it wrapped, with any
/// end marker inside removed so the paste can't end itself early.
pub fn paste_bytes(text: &str, mode: u32) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode & 0x10 == 0 {
        return text.into_bytes();
    }
    let body = text.replace("\x1b[201~", "");
    format!("\x1b[200~{body}\x1b[201~").into_bytes()
}

pub fn open(cwd: Option<std::path::PathBuf>, notify: terminal::Notify) -> std::io::Result<TerminalId> {
    if let Some(opts) = crate::workspace_fs::active_terminal_options() {
        return terminal::open(opts, notify);
    }
    let block_clipboard = korupsi_plugin_sdk::trust::for_optional_workspace(cwd.as_deref()).is_restricted();
    let mut env = std::collections::HashMap::new();
    // Pages a command opens (`gh auth login --web`, a dev server's
    // `--open`) come to the chat's browser preview.
    if let Some(helper) = browser_helper() {
        env.insert("BROWSER".to_string(), helper.to_string_lossy().into_owned());
    }
    terminal::open(terminal::Options { cwd, shell: shell(), block_clipboard, env, ..Default::default() }, notify)
}

/// The program `BROWSER` names: it hands the URL to this app as a
/// `korupsi://browse/<url>` link. Written once into the temp folder.
fn browser_helper() -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let path = std::env::temp_dir().join(format!("korupsi-browser-{}", std::process::id()));
        if !path.exists() {
            let script = format!("#!/bin/sh\n# Korupsi: open \"$1\" in the chat's browser preview.\nexec {opener} \"{}browse/$1\"\n", crate::chat_links::SCHEME);
            std::fs::write(&path, script).ok()?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).ok()?;
        }
        Some(path)
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The shell a terminal runs: `KORUPSI_SHELL` when set; else on macOS and
/// Linux the user's login shell (None: `editor_core` starts it); on Windows,
/// which has no login shell, PowerShell 7 (`pwsh`) when it's installed,
/// else Windows PowerShell.
fn shell() -> Option<(String, Vec<String>)> {
    if let Some(program) = std::env::var("KORUPSI_SHELL").ok().filter(|s| !s.trim().is_empty()) {
        return Some((program, Vec::new()));
    }
    if cfg!(windows) {
        let pwsh = korupsi_plugin_sdk::exe::find_in_path("pwsh", None);
        return Some(match pwsh {
            Some(path) => (path.to_string_lossy().into_owned(), vec!["-NoLogo".into()]),
            None => ("powershell".into(), vec!["-NoLogo".into()]),
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        assert_eq!(key_bytes("c", true, false, false), Some(vec![3]));
        assert_eq!(key_bytes("a", false, true, false), Some(vec![0x1b, b'a']));
        let up: char = Key::UpArrow.into();
        assert_eq!(key_bytes(&up.to_string(), false, false, true), Some(b"\x1bOA".to_vec()));
        let ret: char = Key::Return.into();
        assert_eq!(key_bytes(&ret.to_string(), false, false, false), Some(b"\r".to_vec()));
    }

    #[test]
    fn paste() {
        assert_eq!(paste_bytes("a\r\nb\n", 0), b"a\rb\r".to_vec());
        assert_eq!(paste_bytes("x\x1b[201~y", 0x10), b"\x1b[200~xy\x1b[201~".to_vec());
    }

    #[test]
    fn colors() {
        assert_eq!(resolve(COLOR_RGB | 0x102030, false), Some(Rgb(0x10, 0x20, 0x30)));
        assert_eq!(resolve(257, true), None);
        assert_eq!(resolve(1, false), Some(ANSI[1]));
        assert_eq!(resolve(232, false), Some(Rgb(8, 8, 8)));
    }
}
