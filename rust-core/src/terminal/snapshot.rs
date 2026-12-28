//! A copy of what the terminal view draws: the visible cells with symbolic
//! colors, the cursor and the modes that change how input is encoded.

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape};

/// Set in a color: the low 24 bits are `0xRRGGBB`. Otherwise the value is
/// a palette slot: 0–255 (16 theme colors, then the xterm cube and grays),
/// 256 foreground, 257 background, 258 cursor, 259–266 dim black…white,
/// 267 bright foreground, 268 dim foreground.
pub const COLOR_RGB: u32 = 0x8000_0000;

/// `TerminalCell::extra` bit: the cell is part of the selection.
pub const CELL_SELECTED: u8 = 1;

/// One grid cell. `flags` are Alacritty's cell flags (bold 0x2, italic 0x4,
/// underline 0x8, wide 0x20, wide spacer 0x40, dim 0x80, hidden 0x100,
/// strikeout 0x200, inverse 0x1, …).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalCell {
    pub ch: u32,
    pub fg: u32,
    pub bg: u32,
    pub flags: u16,
    pub extra: u8,
    pub _reserved: u8,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub cols: u32,
    pub rows: u32,
    /// `rows * cols` cells, row by row from the top of the view.
    pub cells: Vec<TerminalCell>,
    /// Combining marks and other zero-width characters, as
    /// `[cell index, char]` pairs in order.
    pub combining: Vec<u32>,
    /// Cursor row in the view; -1 when it is scrolled out of sight.
    pub cursor_row: i32,
    pub cursor_col: u32,
    /// 0 block, 1 underline, 2 beam, 3 hollow block, 4 hidden.
    pub cursor_shape: u8,
    /// `TermMode` bits (app cursor 0x2, bracketed paste 0x10, SGR mouse
    /// 0x20, alt screen 0x1000, mouse modes 0x8/0x40/0x2000, …).
    pub mode: u32,
    /// Lines scrolled back into history (0 = live view).
    pub display_offset: u32,
    /// Lines of history available above the screen.
    pub history_size: u32,
}

impl Snapshot {
    pub(super) fn capture<T: EventListener>(term: &Term<T>) -> Self {
        let cols = term.columns();
        let rows = term.screen_lines();
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;
        let selection = content.selection;

        let encode = |color: Color| -> u32 {
            match color {
                Color::Spec(rgb) => rgb_value(rgb.r, rgb.g, rgb.b),
                Color::Indexed(index) => palette(colors, index as usize),
                Color::Named(named) => palette(colors, named as usize),
            }
        };

        let blank = TerminalCell { ch: ' ' as u32, fg: 256, bg: 257, flags: 0, extra: 0, _reserved: 0 };
        let mut cells = vec![blank; cols * rows];
        let mut combining = Vec::new();

        for indexed in content.display_iter {
            let row = indexed.point.line.0 + offset;
            if row < 0 || row as usize >= rows {
                continue;
            }
            let col = indexed.point.column.0;
            if col >= cols {
                continue;
            }
            let index = row as usize * cols + col;
            let cell = indexed.cell;
            let selected = selection.is_some_and(|s| s.contains(indexed.point));
            cells[index] = TerminalCell {
                ch: cell.c as u32,
                fg: encode(cell.fg),
                bg: encode(cell.bg),
                flags: cell.flags.bits(),
                extra: if selected { CELL_SELECTED } else { 0 },
                _reserved: 0,
            };
            if let Some(marks) = cell.zerowidth() {
                for &mark in marks {
                    combining.push(index as u32);
                    combining.push(mark as u32);
                }
            }
        }

        let mode = content.mode;
        let cursor = content.cursor;
        let cursor_row = cursor.point.line.0 + offset;
        let visible = mode.contains(TermMode::SHOW_CURSOR) && (0..rows as i32).contains(&cursor_row);
        let cursor_shape = match cursor.shape {
            _ if !visible => 4,
            CursorShape::Block => 0,
            CursorShape::Underline => 1,
            CursorShape::Beam => 2,
            CursorShape::HollowBlock => 3,
            CursorShape::Hidden => 4,
        };

        Snapshot {
            cols: cols as u32,
            rows: rows as u32,
            cells,
            combining,
            cursor_row: if visible { cursor_row } else { -1 },
            cursor_col: cursor.point.column.0 as u32,
            cursor_shape,
            mode: mode.bits(),
            display_offset: content.display_offset as u32,
            history_size: term.grid().history_size() as u32,
        }
    }

    /// The visible text, one line per row with trailing blanks trimmed
    /// (tests and accessibility).
    pub fn text(&self) -> String {
        let cols = self.cols as usize;
        let mut out = String::new();
        for row in 0..self.rows as usize {
            let mut line = String::new();
            for cell in &self.cells[row * cols..(row + 1) * cols] {
                if cell.flags & Flags::WIDE_CHAR_SPACER.bits() != 0 {
                    continue;
                }
                line.push(char::from_u32(cell.ch).unwrap_or(' '));
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&TerminalCell> {
        self.cells.get(row * self.cols as usize + col)
    }
}

fn rgb_value(r: u8, g: u8, b: u8) -> u32 {
    COLOR_RGB | (r as u32) << 16 | (g as u32) << 8 | b as u32
}

/// A palette slot, unless a program redefined it (OSC 4/10/11): then the
/// color it set, as RGB.
fn palette(colors: &alacritty_terminal::term::color::Colors, index: usize) -> u32 {
    match colors[index] {
        Some(rgb) => rgb_value(rgb.r, rgb.g, rgb.b),
        None => index as u32,
    }
}
