//! Image Viewer plugin: shows PNG, JPEG, GIF, WebP, BMP, ICO and SVG files
//! opened in Korupsi (`contributes.customEditors`).
//!
//! The app decodes and draws the picture; this plugin keeps that cheap:
//! - a file's size and format come from its first bytes (`imagesize`),
//!   never a full decode;
//! - a picture larger than `MAX_EDGE` is decoded once, here, into a smaller
//!   copy kept in the plugin's data folder, so the app never holds the full
//!   pixels (an 8000×6000 photo is 192 MB decoded; its copy is 12 MB);
//! - an SVG opens as code in the editor with its preview here, side by
//!   side. While it's edited the app sends the text (`customFileText`,
//!   after a pause in typing); it's written to one file the preview shows,
//!   so nothing is rendered twice and nothing piles up.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use korupsi_plugin_sdk::app::{run_app, App, Ui, Values};
use korupsi_plugin_sdk::protocol::InitializeParams;
use korupsi_plugin_sdk::view::*;
use serde_json::{json, Value};

/// Longest side the app is given: twice a wide panel, for Retina screens.
const MAX_EDGE: u32 = 2048;

/// How the picture is sized in the panel.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
enum Zoom {
    /// Its own size, smaller when the panel is narrower.
    #[default]
    Fit,
    /// As wide as the panel (small icons and SVGs drawn large).
    Fill,
    Twice,
    Four,
}

impl Zoom {
    const ALL: [(Zoom, &'static str, &'static str); 4] =
        [(Zoom::Fit, "fit", "Fit"), (Zoom::Fill, "fill", "Fill"), (Zoom::Twice, "200", "200%"), (Zoom::Four, "400", "400%")];

    fn from_id(id: &str) -> Option<Zoom> {
        Self::ALL.iter().find(|(_, i, _)| *i == id).map(|(z, ..)| *z)
    }

    /// The box the picture fits in, from its own size.
    fn size(self, w: f64, h: f64) -> (f64, f64) {
        match self {
            Zoom::Fit => (w, h),
            // The app caps the width at the panel's.
            Zoom::Fill => (100_000.0, 100_000.0 * h / w.max(1.0)),
            Zoom::Twice => (w * 2.0, h * 2.0),
            Zoom::Four => (w * 4.0, h * 4.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Info {
    width: u32,
    height: u32,
    format: String,
    bytes: u64,
}

#[derive(Default)]
struct Viewer {
    data_dir: Option<PathBuf>,
    /// The file opened, and what's known of it.
    path: Option<String>,
    info: Option<Info>,
    /// The file the app draws: the original, a smaller copy, or the SVG
    /// being edited.
    shown: Option<String>,
    /// Shown smaller than it is (a copy of a very large picture).
    reduced: bool,
    /// The SVG has unsaved edits in the editor.
    live: bool,
    zoom: Zoom,
    error: Option<String>,
}

fn is_svg(path: &str) -> bool {
    Path::new(path).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// "1.4 MB", "820 KB", "96 bytes".
fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", (b + 512) >> 10),
        b => format!("{b} bytes"),
    }
}

/// An SVG's size: its `width`/`height` (px, or unitless), else its
/// `viewBox`, else 300×150 as browsers do. Only the root tag is read.
fn svg_size(text: &str) -> (u32, u32) {
    let Some(start) = text.find("<svg") else { return (300, 150) };
    let tag = &text[start..];
    let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
    let attr = |name: &str| -> Option<&str> {
        let mut rest = tag;
        loop {
            let i = rest.find(name)?;
            let before = rest[..i].chars().last();
            rest = &rest[i + name.len()..];
            let after = rest.trim_start();
            if before.is_some_and(char::is_whitespace) && after.starts_with('=') {
                let after = after[1..].trim_start();
                let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                let body = &after[1..];
                return body.find(quote).map(|end| &body[..end]);
            }
        }
    };
    let number = |v: &str| -> Option<f64> {
        let v = v.trim();
        let v = v.strip_suffix("px").unwrap_or(v);
        v.parse::<f64>().ok().filter(|n| *n > 0.0)
    };
    let view_box: Option<(f64, f64)> = attr("viewBox").and_then(|v| {
        let n: Vec<f64> = v.split(|c: char| c.is_whitespace() || c == ',').filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
        (n.len() == 4 && n[2] > 0.0 && n[3] > 0.0).then(|| (n[2], n[3]))
    });
    let (w, h) = (attr("width").and_then(number), attr("height").and_then(number));
    let (w, h) = match (w, h, view_box) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((vw, vh))) => (w, w * vh / vw),
        (None, Some(h), Some((vw, vh))) => (h * vw / vh, h),
        (None, None, Some(v)) => v,
        _ => (300.0, 150.0),
    };
    (w.round().max(1.0) as u32, h.round().max(1.0) as u32)
}

impl Viewer {
    fn open(&mut self, path: &str) {
        *self = Viewer { data_dir: self.data_dir.take(), zoom: self.zoom, ..Default::default() };
        self.path = Some(path.to_owned());
        let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if is_svg(path) {
            // The root tag is near the start; a 64 KB read is plenty.
            let head = read_head(path, 64 * 1024).unwrap_or_default();
            let (width, height) = svg_size(&head);
            self.info = Some(Info { width, height, format: "SVG".into(), bytes });
            self.shown = Some(path.to_owned());
            return;
        }
        match imagesize::size(path) {
            Ok(size) => {
                let (width, height) = (size.width as u32, size.height as u32);
                let format = imagesize::image_type(&read_bytes(path, 64).unwrap_or_default())
                    .map(|t| format!("{t:?}").to_uppercase())
                    .unwrap_or_else(|_| Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_uppercase());
                self.info = Some(Info { width, height, format, bytes });
                if width.max(height) > MAX_EDGE {
                    match self.reduced_copy(path, bytes) {
                        Ok(copy) => {
                            self.shown = Some(copy);
                            self.reduced = true;
                        }
                        Err(e) => self.error = Some(format!("Couldn't make a preview of this large image: {e}")),
                    }
                } else {
                    self.shown = Some(path.to_owned());
                }
            }
            Err(e) => self.error = Some(format!("Not an image Korupsi can read ({e}).")),
        }
    }

    /// A copy at most `MAX_EDGE` on its longest side, made once per
    /// version of the file (named by its path, size and change time).
    fn reduced_copy(&self, path: &str, bytes: u64) -> Result<String, String> {
        let dir = self.data_dir.as_ref().ok_or("no data folder")?.join("previews");
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let mut h = DefaultHasher::new();
        (path, bytes, mtime).hash(&mut h);
        let copy = dir.join(format!("{:016x}.png", h.finish()));
        if !copy.exists() {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            // Old copies go: one folder of previews, not one per edit.
            prune(&dir, 32);
            let img = image::open(path).map_err(|e| e.to_string())?;
            let small = img.thumbnail(MAX_EDGE, MAX_EDGE);
            drop(img);
            let tmp = copy.with_extension("tmp");
            small.save_with_format(&tmp, image::ImageFormat::Png).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &copy).map_err(|e| e.to_string())?;
        }
        Ok(copy.to_string_lossy().into_owned())
    }

    /// The SVG's text as it is in the editor: written to `live.svg`, which
    /// the preview shows. Saved (same as the file) goes back to the file.
    fn edited(&mut self, path: &str, text: &str) {
        if self.path.as_deref() != Some(path) || !is_svg(path) {
            return;
        }
        let on_disk = std::fs::read_to_string(path).ok();
        if on_disk.as_deref() == Some(text) {
            self.live = false;
            self.shown = Some(path.to_owned());
        } else if let Some(dir) = &self.data_dir {
            let live = dir.join("live.svg");
            if std::fs::write(&live, text).is_ok() {
                self.live = true;
                self.shown = Some(live.to_string_lossy().into_owned());
            }
        }
        if let Some(info) = self.info.as_mut() {
            (info.width, info.height) = svg_size(text);
            info.bytes = text.len() as u64;
        }
    }
}

fn read_bytes(path: &str, max: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(max);
    std::fs::File::open(path).ok()?.take(max as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_head(path: &str, max: usize) -> Option<String> {
    read_bytes(path, max).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Deletes the oldest files in `dir` past `keep`.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> =
        entries.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    if files.len() < keep {
        return;
    }
    files.sort();
    for (_, f) in &files[..files.len() + 1 - keep] {
        let _ = std::fs::remove_file(f);
    }
}

impl App for Viewer {
    fn on_initialize(&mut self, params: &InitializeParams) {
        self.data_dir = params.data_directory.as_ref().map(PathBuf::from).or_else(|| std::env::var_os("KORUPSI_PLUGIN_DATA").map(PathBuf::from));
    }

    fn view(&self) -> Node {
        let Some(path) = self.path.as_deref() else {
            return empty_state("No image open", "photo", "Open a PNG, JPEG, GIF, WebP, BMP, ICO or SVG file to see it here.");
        };
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut children = Vec::new();

        let mut zoom = Vec::new();
        for (z, id, label) in Zoom::ALL {
            let b = button(label, &format!("zoom:{id}")).checked(z == self.zoom);
            zoom.push(b);
        }
        let mut bar = vec![text(&name).font("headline"), spacer()];
        if is_svg(path) {
            bar.push(button("Code", "show_code").icon("chevron.left.forwardslash.chevron.right").help("Show the SVG source in the editor"));
        }
        bar.extend(zoom);
        children.push(hstack(bar).spacing(6.0).padding(8.0));

        if let Some(info) = &self.info {
            let mut line = format!("{} × {} · {} · {}", info.width, info.height, info.format, human_size(info.bytes));
            if self.reduced {
                line.push_str(&format!(" · shown at {MAX_EDGE} px"));
            }
            if self.live {
                line.push_str(" · unsaved");
            }
            children.push(text(&line).font("caption").foreground("secondary").padding(8.0));
        }
        if let Some(e) = &self.error {
            children.push(label(e, "exclamationmark.triangle").foreground("orange").padding(8.0));
        }
        if let (Some(shown), Some(info)) = (&self.shown, &self.info) {
            let (mut w, mut h) = (info.width as f64, info.height as f64);
            if self.reduced {
                let k = MAX_EDGE as f64 / w.max(h);
                (w, h) = (w * k, h * k);
            }
            let (w, h) = self.zoom.size(w, h);
            children.push(image_file(shown).width(w).height(h).id("picture"));
        }
        scroll([vstack(children).spacing(0.0)])
    }

    fn on_action(&mut self, action: &str, _values: &Values, _ui: &mut Ui) {
        if let Some(z) = action.strip_prefix("zoom:").and_then(Zoom::from_id) {
            self.zoom = z;
        } else if action == "show_code" {
            if let Some(path) = &self.path {
                korupsi_plugin_sdk::editor::request_tagged("code", "editor/openFile", json!({ "path": path }));
            }
        }
    }

    fn on_editor_event(&mut self, params: &Value, _ui: &mut Ui) {
        let path = params["path"].as_str().unwrap_or_default();
        match params["type"].as_str() {
            Some("customFileOpen") if !path.is_empty() => self.open(path),
            Some("customFileText") => self.edited(path, params["text"].as_str().unwrap_or_default()),
            _ => {}
        }
    }

    fn on_editor_reply(&mut self, _tag: &str, reply: korupsi_plugin_sdk::editor::Reply, _ui: &mut Ui) {
        if let Err(e) = reply {
            self.error = Some(e.to_string());
        }
    }
}

fn main() {
    run_app(Viewer::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_size_from_attributes_or_view_box() {
        assert_eq!(svg_size(r#"<svg xmlns="x" width="24" height="16px">"#), (24, 16));
        assert_eq!(svg_size(r#"<svg viewBox="0 0 48 32">"#), (48, 32));
        assert_eq!(svg_size(r#"<svg width="96" viewBox="0,0,48,32">"#), (96, 64));
        assert_eq!(svg_size(r#"<svg stroke-width="2" viewBox="0 0 10 10">"#), (10, 10));
        assert_eq!(svg_size(r#"<svg width="100%">"#), (300, 150));
        assert_eq!(svg_size("not svg"), (300, 150));
    }

    #[test]
    fn zoom_boxes() {
        assert_eq!(Zoom::Fit.size(10.0, 5.0), (10.0, 5.0));
        assert_eq!(Zoom::Four.size(10.0, 5.0), (40.0, 20.0));
        let (w, h) = Zoom::Fill.size(10.0, 5.0);
        assert_eq!(w / h, 2.0);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(human_size(96), "96 bytes");
        assert_eq!(human_size(2048), "2 KB");
        assert_eq!(human_size(3 << 20), "3.0 MB");
    }
}
