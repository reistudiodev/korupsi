//! Draws the editor ourselves, as the macOS app's `TextLayoutEngine` does:
//! the visible lines (current-line band, selection, find matches, gutter
//! numbers, colored text) are rasterized into one bitmap that Slint shows
//! as a single `Image`, instead of a `Text` element per colored run.
//!
//! Glyphs come from `swash` (fonts found with `fontdb`) and are cached per
//! font, glyph and scale, so a frame is mostly copying cached masks. The
//! caret and the input-method field stay Slint elements on top.

use std::collections::HashMap;
use std::sync::Arc;

use slint::{Rgba8Pixel, SharedPixelBuffer};
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Format;
use swash::FontRef;
use unicode_width::UnicodeWidthChar;

use crate::editor::LineView;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

/// Fonts tried, in order, for characters the editor font lacks.
const FALLBACKS: &[&str] = &[
    "Apple Color Emoji",
    "Segoe UI Emoji",
    "Noto Color Emoji",
    "PingFang SC",
    "Hiragino Sans",
    "Microsoft YaHei",
    "Noto Sans CJK SC",
    "Apple Symbols",
    "Segoe UI Symbol",
    "DejaVu Sans",
];

/// A font file, memory-mapped: only the pages of the glyphs drawn are read
/// in (Apple Color Emoji alone is ~180 MB; copying it cost that much RAM).
struct Face {
    data: Arc<dyn AsRef<[u8]> + Send + Sync>,
    index: usize,
}

impl Face {
    fn font(&self) -> Option<FontRef<'_>> {
        FontRef::from_index((*self.data).as_ref(), self.index)
    }
}

/// Maps the font file of `id`.
fn map_face(db: &mut fontdb::Database, id: fontdb::ID) -> Option<Face> {
    // SAFETY: fontdb maps the file; it must not change while mapped. These
    // are installed system fonts, which nothing rewrites in place while the
    // app runs (an update replaces the file, leaving our mapping intact).
    let (data, index) = unsafe { db.make_shared_face_data(id) }?;
    Some(Face { data, index: index as usize })
}

/// A rasterized glyph: an alpha mask, or (emoji) premultiplied-free RGBA.
struct Glyph {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    color: bool,
    data: Vec<u8>,
}

/// What to draw: the editor's visible lines and where the caret is.
pub struct View<'a> {
    pub lines: &'a [LineView],
    pub cursor_line: usize,
    pub gutter_digits: usize,
    /// Horizontal scroll: the first text column (in cells) on screen.
    pub first_col: usize,
    /// Breakpoints in this file: 0-based line, and whether the debugger
    /// placed it (a hollow mark until then).
    pub breakpoints: &'a [(usize, bool)],
    /// The line the debugger stopped on (0-based).
    pub stopped: Option<usize>,
    /// Changes against the last commit (`git_gutter`): the gutter's bars.
    pub git_marks: &'a [(usize, usize, crate::git_gutter::Mark)],
    /// Faint text after a line's end: the caret line's blame.
    pub ghost: Option<(usize, &'a str)>,
    /// Blame annotations: cells added to the gutter for them, and per
    /// line number its label ("a1b2c3d Name 3d", on a run's first line).
    pub blame_cells: usize,
    pub blame: &'a [(usize, String)],
    /// Inlay hints per line ("x: i32  y: String"), after the line's end.
    pub hints: &'a [(usize, String)],
    /// How far the first line is scrolled up out of view (logical px).
    pub offset: f32,
    /// Logical size and the window's scale factor.
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

pub struct Painter {
    db: fontdb::Database,
    /// The editor font first, then fallbacks as they're needed.
    faces: Vec<Face>,
    fallback_names: Vec<&'static str>,
    /// Which face draws a char (index into `faces`); `None` = none has it.
    face_for: HashMap<char, Option<usize>>,
    context: ScaleContext,
    glyphs: HashMap<(usize, u16), Option<Glyph>>,
    font_size: f32,
    line_height: f32,
    /// The scale the glyph cache and metrics are for.
    scale: f32,
    cell: f32,
    ascent: f32,
    descent: f32,
}

impl Painter {
    /// `family` is the editor font; sizes are logical pixels.
    pub fn new(family: &str, font_size: f32, line_height: f32) -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let query = |families: &[fontdb::Family]| db.query(&fontdb::Query { families, ..Default::default() });
        let id = query(&[fontdb::Family::Name(family), fontdb::Family::Monospace])
            .or_else(|| db.faces().next().map(|f| f.id));
        let face = id.and_then(|id| map_face(&mut db, id));
        let mut painter = Self {
            db,
            faces: face.into_iter().collect(),
            fallback_names: FALLBACKS.to_vec(),
            face_for: HashMap::new(),
            context: ScaleContext::new(),
            glyphs: HashMap::new(),
            font_size,
            line_height,
            scale: 0.0,
            cell: 0.0,
            ascent: 0.0,
            descent: 0.0,
        };
        painter.set_scale(1.0);
        painter
    }

    /// Recomputes metrics (and drops cached glyphs) for a new scale factor.
    fn set_scale(&mut self, scale: f32) {
        if (scale - self.scale).abs() < f32::EPSILON {
            return;
        }
        self.scale = scale;
        self.glyphs.clear();
        let px = self.font_size * scale;
        let Some(font) = self.faces.first().and_then(Face::font) else {
            (self.cell, self.ascent, self.descent) = (px * 0.6, px * 0.8, px * 0.2);
            return;
        };
        let metrics = font.metrics(&[]).scale(px);
        let zero = font.charmap().map('0');
        self.cell = font.glyph_metrics(&[]).scale(px).advance_width(zero);
        self.ascent = metrics.ascent;
        self.descent = metrics.descent;
    }

    /// One column's width in logical pixels (for mouse hit-testing).
    pub fn cell_width(&self) -> f32 {
        self.cell / self.scale
    }

    /// The face with a glyph for `c`, loading a fallback font if needed.
    fn face_for(&mut self, c: char) -> Option<usize> {
        if let Some(&known) = self.face_for.get(&c) {
            return known;
        }
        let has = |face: &Face| face.font().is_some_and(|f| f.charmap().map(c) != 0);
        let mut found = self.faces.iter().position(has);
        while found.is_none() && !self.fallback_names.is_empty() {
            let name = self.fallback_names.remove(0);
            let id = self.db.query(&fontdb::Query { families: &[fontdb::Family::Name(name)], ..Default::default() });
            // `query` falls back to any font: keep only the one asked for.
            let id = id.filter(|id| self.db.face(*id).is_some_and(|f| f.families.iter().any(|(n, _)| n == name)));
            let Some(face) = id.and_then(|id| map_face(&mut self.db, id)) else {
                continue;
            };
            let hit = has(&face);
            self.faces.push(face);
            if hit {
                found = Some(self.faces.len() - 1);
            }
        }
        self.face_for.insert(c, found);
        found
    }

    fn glyph(&mut self, face: usize, id: u16) -> Option<&Glyph> {
        if !self.glyphs.contains_key(&(face, id)) {
            let px = self.font_size * self.scale;
            let target = self.line_height * self.scale;
            let rendered = self.faces[face].font().and_then(|font| {
                let mut scaler = self.context.builder(font).size(px).hint(true).build();
                Render::new(&[Source::ColorOutline(0), Source::ColorBitmap(StrikeWith::BestFit), Source::Outline])
                    .format(Format::Alpha)
                    .render(&mut scaler, id)
            });
            let glyph = rendered.map(|img| {
                let p = img.placement;
                let mut g = Glyph {
                    left: p.left,
                    top: p.top,
                    width: p.width as usize,
                    height: p.height as usize,
                    color: matches!(img.content, Content::Color),
                    data: img.data,
                };
                // Bitmap emoji come at their strike size (often 160 px): shrink to the line.
                if g.color && g.height as f32 > target {
                    g = shrink(&g, target / g.height as f32);
                }
                g
            });
            self.glyphs.insert((face, id), glyph);
        }
        self.glyphs.get(&(face, id)).and_then(Option::as_ref)
    }

    /// Draws `view` into a new bitmap of its physical size.
    pub fn paint(&mut self, view: &View) -> SharedPixelBuffer<Rgba8Pixel> {
        self.set_scale(view.scale);
        let s = self.scale;
        let width = (view.width * s).round().max(1.0) as usize;
        let height = (view.height * s).round().max(1.0) as usize;
        let pal = crate::theme::current();
        let mut canvas = Canvas::new(width, height, pal.canvas);

        let line_h = self.line_height * s;
        let cell = self.cell;
        let gutter = (view.gutter_digits + 2 + view.blame_cells) as f32 * cell;
        // Scrolled sideways, text left of the first column is cut off
        // where the text starts (the gutter and its gap stay clear).
        let text_left = if view.first_col > 0 { gutter + 8.0 * s } else { 0.0 };
        let text_x = gutter + 8.0 * s - view.first_col as f32 * cell;
        // The text sits centered in the line, as Slint's vertical-alignment: center.
        let baseline_in_line = ((line_h - (self.ascent + self.descent)) / 2.0 + self.ascent).round();

        // Whole physical pixels, so the glyphs stay crisp.
        let offset = (view.offset * s).round();
        for (i, line) in view.lines.iter().enumerate() {
            let top = i as f32 * line_h - offset;
            if top >= height as f32 {
                break;
            }
            let bottom = top + line_h;
            if line.number == view.cursor_line {
                canvas.fill(0.0, top, width as f32, bottom, pal.ink(0x08));
            }
            // Where the debugger stopped: a band across the line.
            if view.stopped == Some(line.number) {
                canvas.fill(0.0, top, width as f32, bottom, Rgba(0xf2, 0xc0, 0x4b, 0x30));
            }
            canvas.min_x = text_left;
            for &(from, to) in line.selected.iter().chain(&line.extra_selected) {
                canvas.fill(text_x + from as f32 * cell, top, text_x + to as f32 * cell, bottom, Rgba(pal.accent.0, pal.accent.1, pal.accent.2, 0x40));
            }
            // A language server's problems: a wavy line under them.
            for &(from, to, severity) in &line.squiggles {
                let color = match severity {
                    1 => Rgba(0xf1, 0x4c, 0x4c, 0xff),
                    2 => Rgba(0xe2, 0xb3, 0x40, 0xff),
                    3 => Rgba(0x3b, 0x9e, 0xff, 0xff),
                    _ => Rgba(0x9a, 0x9a, 0x9a, 0x90),
                };
                let (x0, x1) = ((text_x + from as f32 * cell).max(text_left), text_x + to as f32 * cell);
                let (amp, period) = (1.5 * s, 4.0 * s);
                let base = bottom - 1.5 * s;
                let mut x = x0;
                while x < x1 {
                    // A triangle wave, a pixel column at a time.
                    let phase = ((x - x0) % period) / period;
                    let y = base - amp * (1.0 - (2.0 * phase - 1.0).abs() * 2.0).abs();
                    canvas.fill(x, y, (x + s).min(x1), y + s, color);
                    x += s;
                }
            }
            // The bracket at the caret and its partner: a thin box each.
            for &col in &line.brackets {
                let x = text_x + col as f32 * cell;
                canvas.stroke(x, top + s, x + cell, bottom - s, s.round().max(1.0), pal.ink(0x70));
            }
            // The other carets (the primary one is a Slint element on top).
            for &col in &line.extra_carets {
                let x = text_x + col as f32 * cell;
                canvas.fill(x, top + 2.0 * s, x + 2.0 * s, bottom - 2.0 * s, pal.accent);
            }
            for &(from, to, current) in &line.hits {
                let (x0, x1) = (text_x + from as f32 * cell, text_x + to as f32 * cell);
                let (y0, y1) = (top + s, bottom - s);
                canvas.fill(x0, y0, x1, y1, if current { pal.find_current } else { pal.find_match });
                if current {
                    canvas.stroke(x0, y0, x1, y1, s.round().max(1.0), pal.find_border);
                }
            }
            canvas.min_x = 0.0;
            let baseline = top + baseline_in_line;

            let first_visual = line.wrap_start == 0;
            // A breakpoint: a tag behind the line number, as Xcode's (hollow
            // until the debugger places it); the stopped line gets an arrow tip.
            let breakpoint = first_visual.then(|| view.breakpoints.iter().find(|b| b.0 == line.number).map(|b| b.1)).flatten();
            if let Some(verified) = breakpoint {
                let (x0, x1, y0, y1) = (1.2 * cell, gutter + 3.0 * s, top + 2.0 * s, bottom - 2.0 * s);
                let red = Rgba(0xe5, 0x48, 0x4d, 255);
                if verified {
                    canvas.fill(x0, y0, x1, y1, red);
                } else {
                    canvas.stroke(x0, y0, x1, y1, (1.5 * s).round().max(1.0), red);
                }
            }
            if first_visual && view.stopped == Some(line.number) {
                self.draw_char(&mut canvas, '▶', gutter - 0.2 * cell, baseline, Rgba(0xf2, 0xc0, 0x4b, 255));
            }
            // Blame: who last changed the run of lines starting here.
            if first_visual {
                if let Some((_, label)) = view.blame.iter().find(|b| b.0 == line.number) {
                    let color = mix(pal.muted, pal.canvas, 0.2);
                    let mut x = 1.7 * cell;
                    for c in label.chars() {
                        if !c.is_whitespace() {
                            self.draw_char(&mut canvas, c, x, baseline, color);
                        }
                        x += c.width().unwrap_or(1).max(1) as f32 * cell;
                    }
                }
            }
            if view.blame_cells > 0 {
                let x = (view.blame_cells as f32 + 1.0) * cell;
                canvas.fill(x, top, x + s.round().max(1.0), bottom, pal.ink(0x14));
            }
            // Line number, right-aligned in the gutter (only on the first visual row of a wrapped line).
            if first_visual {
                let number = (line.number + 1).to_string();
                let color = match breakpoint {
                    Some(true) => Rgba(255, 255, 255, 255),
                    _ if line.problem == 1 => Rgba(0xf1, 0x4c, 0x4c, 0xff),
                    _ if line.problem == 2 => Rgba(0xe2, 0xb3, 0x40, 0xff),
                    _ if line.number == view.cursor_line => pal.text,
                    _ => pal.muted,
                };
                let start = gutter - number.len() as f32 * cell;
                for (k, c) in number.chars().enumerate() {
                    self.draw_char(&mut canvas, c, start + k as f32 * cell, baseline, color);
                }
            }

            // Quick diff: a bar between the numbers and the text (green
            // added, blue changed), a red notch where lines were deleted.
            if !view.git_marks.is_empty() {
                use crate::git_gutter::Mark;
                let (bar, deleted_above) = crate::git_gutter::at_line(view.git_marks, line.number);
                let (x0, x1) = (gutter + 2.0 * s, gutter + 5.0 * s);
                match bar {
                    Some(Mark::Added) => canvas.fill(x0, top, x1, bottom, Rgba(0x4c, 0xb8, 0x6a, 0xd0)),
                    Some(Mark::Modified) => canvas.fill(x0, top, x1, bottom, Rgba(0x4a, 0x8f, 0xe0, 0xd0)),
                    _ => {}
                }
                if first_visual && deleted_above {
                    let h = (3.0 * s).round().max(2.0);
                    canvas.fill(x0 - s, top - h / 2.0, x1 + 2.0 * s, top + h / 2.0, Rgba(0xe5, 0x48, 0x4d, 0xe0));
                }
            }

            // Fold markers at the gutter's left edge: ▸ folded, a faint ▾
            // where a region starts (as the macOS app's chevrons).
            if first_visual && line.fold != 0 {
                let (mark, color) = if line.fold == 2 { ('▸', pal.text) } else { ('▾', mix(pal.muted, pal.canvas, 0.45)) };
                self.draw_char(&mut canvas, mark, 0.35 * cell, baseline, color);
            }
            canvas.min_x = text_left;
            // A folded region: "⋯" in a capsule after its first line.
            if line.wrap_last && line.fold == 2 {
                let x0 = text_x + (line.width as f32 + 1.0) * cell;
                canvas.fill(x0, top + 3.0 * s, x0 + 3.0 * cell, bottom - 3.0 * s, pal.ink(0x18));
                self.draw_char(&mut canvas, '⋯', x0 + cell, baseline, pal.muted);
            }

            // Inlay hints after the text, in a faint capsule (not on the
            // caret line's problem or blame, which take that place).
            let ghosted = view.ghost.is_some_and(|g| g.0 == line.number);
            if line.wrap_last {
                if let Some((_, hint)) = view.hints.iter().find(|h| h.0 == line.number).filter(|_| !ghosted && line.fold != 2) {
                    let x0 = text_x + (line.width as f32 + 2.0) * cell;
                    let cells: usize = hint.chars().map(|c| c.width().unwrap_or(1).max(1)).sum();
                    canvas.fill(x0 - 0.4 * cell, top + 2.0 * s, x0 + (cells as f32 + 0.4) * cell, bottom - 2.0 * s, pal.ink(0x0c));
                    let color = mix(pal.muted, pal.canvas, 0.1);
                    let mut x = x0;
                    for c in hint.chars() {
                        if !c.is_whitespace() {
                            self.draw_char(&mut canvas, c, x, baseline, color);
                        }
                        x += c.width().unwrap_or(1).max(1) as f32 * cell;
                    }
                }
                if let Some((_, ghost)) = view.ghost.filter(|g| g.0 == line.number && line.fold != 2) {
                    let color = mix(pal.muted, pal.canvas, 0.35);
                    let mut x = text_x + (line.width as f32 + 3.0) * cell;
                    for c in ghost.chars() {
                        if !c.is_whitespace() {
                            self.draw_char(&mut canvas, c, x, baseline, color);
                        }
                        x += c.width().unwrap_or(1).max(1) as f32 * cell;
                    }
                }
            }

            for (col, text, kind) in &line.runs {
                let color = pal.token(*kind);
                let mut x = text_x + *col as f32 * cell;
                let mut last_x = x;
                for c in text.chars() {
                    let w = c.width().unwrap_or(0);
                    // A combining mark sits on the char before it.
                    let at = if w == 0 { last_x } else { x };
                    if !c.is_whitespace() {
                        self.draw_char(&mut canvas, c, at, baseline, color);
                    }
                    last_x = at;
                    x += w as f32 * cell;
                }
            }
            canvas.min_x = 0.0;
        }
        canvas.into_buffer()
    }

    fn draw_char(&mut self, canvas: &mut Canvas, c: char, x: f32, baseline: f32, color: Rgba) {
        let Some(face) = self.face_for(c) else {
            // No font has it: an outlined box, as a .notdef glyph looks.
            let s = self.scale;
            canvas.stroke(x + s, baseline - self.ascent * 0.75, x + self.cell - s, baseline, s.round().max(1.0), color);
            return;
        };
        let Some(id) = self.faces[face].font().map(|f| f.charmap().map(c)) else { return };
        let Some(glyph) = self.glyph(face, id) else { return };
        let gx = x.round() as i32 + glyph.left;
        let gy = baseline as i32 - glyph.top;
        canvas.blit(glyph, gx, gy, color);
    }
}

/// `a` moved `t` of the way toward `b`.
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), 255)
}

/// Box-filters a color glyph down by `factor` (< 1).
fn shrink(g: &Glyph, factor: f32) -> Glyph {
    let (w, h) = (((g.width as f32 * factor).round() as usize).max(1), ((g.height as f32 * factor).round() as usize).max(1));
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (sx0, sx1) = (x * g.width / w, ((x + 1) * g.width / w).max(x * g.width / w + 1));
            let (sy0, sy1) = (y * g.height / h, ((y + 1) * g.height / h).max(y * g.height / h + 1));
            let mut sum = [0u32; 4];
            let mut n = 0;
            for sy in sy0..sy1.min(g.height) {
                for sx in sx0..sx1.min(g.width) {
                    let i = (sy * g.width + sx) * 4;
                    for (s, &b) in sum.iter_mut().zip(&g.data[i..i + 4]) {
                        *s += b as u32;
                    }
                    n += 1;
                }
            }
            let o = (y * w + x) * 4;
            for k in 0..4 {
                data[o + k] = (sum[k] / n.max(1)) as u8;
            }
        }
    }
    Glyph {
        left: (g.left as f32 * factor).round() as i32,
        top: (g.top as f32 * factor).round() as i32,
        width: w,
        height: h,
        color: true,
        data,
    }
}

/// An opaque RGBA bitmap with source-over blending.
/// Draws straight into the buffer Slint shows (no copy per frame).
struct Canvas {
    width: usize,
    height: usize,
    /// Nothing is drawn left of this x (the gutter, under scrolled text).
    min_x: f32,
    buffer: SharedPixelBuffer<Rgba8Pixel>,
}

impl Canvas {
    fn new(width: usize, height: usize, bg: Rgba) -> Self {
        let mut buffer = SharedPixelBuffer::new(width as u32, height as u32);
        buffer.make_mut_slice().fill(Rgba8Pixel { r: bg.0, g: bg.1, b: bg.2, a: 255 });
        Self { width, height, min_x: 0.0, buffer }
    }

    fn into_buffer(self) -> SharedPixelBuffer<Rgba8Pixel> {
        self.buffer
    }

    #[inline]
    fn blend(&mut self, x: usize, y: usize, c: Rgba, alpha: u32) {
        let a = alpha * c.3 as u32 / 255;
        if a == 0 {
            return;
        }
        let width = self.width;
        let p = &mut self.buffer.make_mut_slice()[y * width + x];
        if a == 255 {
            (p.r, p.g, p.b) = (c.0, c.1, c.2);
            return;
        }
        let mix = |d: u8, s: u8| ((d as u32 * (255 - a) + s as u32 * a + 127) / 255) as u8;
        p.r = mix(p.r, c.0);
        p.g = mix(p.g, c.1);
        p.b = mix(p.b, c.2);
    }

    fn clip(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> (usize, usize, usize, usize) {
        let cx = |v: f32| (v.max(self.min_x).round().max(0.0) as usize).min(self.width);
        let cy = |v: f32| (v.round().max(0.0) as usize).min(self.height);
        (cx(x0), cy(y0), cx(x1), cy(y1))
    }

    fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: Rgba) {
        let (x0, y0, x1, y1) = self.clip(x0, y0, x1, y1);
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend(x, y, c, 255);
            }
        }
    }

    fn stroke(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32, c: Rgba) {
        self.fill(x0, y0, x1, y0 + w, c);
        self.fill(x0, y1 - w, x1, y1, c);
        self.fill(x0, y0 + w, x0 + w, y1 - w, c);
        self.fill(x1 - w, y0 + w, x1, y1 - w, c);
    }

    fn blit(&mut self, g: &Glyph, gx: i32, gy: i32, color: Rgba) {
        for row in 0..g.height {
            let y = gy + row as i32;
            if y < 0 || y as usize >= self.height {
                continue;
            }
            for col in 0..g.width {
                let x = gx + col as i32;
                if x < 0 || (x as f32) < self.min_x || x as usize >= self.width {
                    continue;
                }
                let (x, y) = (x as usize, y as usize);
                if g.color {
                    let i = (row * g.width + col) * 4;
                    let c = Rgba(g.data[i], g.data[i + 1], g.data[i + 2], 255);
                    self.blend(x, y, c, g.data[i + 3] as u32);
                } else {
                    self.blend(x, y, color, g.data[row * g.width + col] as u32);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::Kind;

    #[test]
    fn paints_text_selection_and_gutter() {
        let mut painter = Painter::new("Menlo", 13.0, 19.0);
        assert!(painter.cell_width() > 4.0, "a font was found");
        let lines = [
            LineView { number: 0, runs: vec![(0, "fn main".into(), Kind::Keyword)], selected: Some((3, 7)), hits: vec![], fold: 2, width: 7, extra_carets: vec![], extra_selected: vec![], squiggles: vec![], brackets: vec![], problem: 0, wrap_start: 0, wrap_last: true },
            LineView { number: 1, runs: vec![(0, "日本 🦀".into(), Kind::Plain)], selected: None, hits: vec![(0, 2, true)], fold: 1, width: 7, extra_carets: vec![], extra_selected: vec![], squiggles: vec![], brackets: vec![], problem: 0, wrap_start: 0, wrap_last: true },
        ];
        let view = View { lines: &lines, cursor_line: 0, gutter_digits: 3, first_col: 0, breakpoints: &[(0, true), (1, false)], stopped: Some(1), git_marks: &[(0, 1, crate::git_gutter::Mark::Added), (1, 1, crate::git_gutter::Mark::Deleted)], ghost: Some((0, "You • x")), blame_cells: 0, blame: &[], hints: &[(1, "x: i32".into())], offset: 0.0, width: 300.0, height: 60.0, scale: 2.0 };
        let buffer = painter.paint(&view);
        assert_eq!((buffer.width(), buffer.height()), (600, 120));
        let px = buffer.as_slice();
        let differs = |p: &Rgba8Pixel| (p.r, p.g, p.b) != (crate::theme::DEFAULT_DARK.canvas.0, crate::theme::DEFAULT_DARK.canvas.1, crate::theme::DEFAULT_DARK.canvas.2);
        // Something was drawn in the text column of both lines.
        let text_x = ((3 + 2) as f32 * painter.cell + 16.0) as usize;
        for line in 0..2 {
            let rows = line * 38..(line + 1) * 38;
            assert!(rows.into_iter().any(|y| (text_x..text_x + 60).any(|x| differs(&px[y * 600 + x]))), "line {line} drawn");
        }
        // Scale 1 gives half the size and a fresh cache.
        let view = View { scale: 1.0, ..view };
        assert_eq!(painter.paint(&view).width(), 300);
    }
}
