//! Color themes, as the macOS app's `ThemeController`: two built in
//! (Default Dark, Default Light) plus every theme a plugin contributes
//! (`contributes.themes` → a JSON file of `colors` and `tokens`). A plugin
//! theme starts from the built-in of its `appearance` and overrides keys.
//! The choice is kept in the app's settings folder (`theme.json`).

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::highlight::Kind;
use crate::render::Rgba;

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub canvas: Rgba,
    pub sidebar: Rgba,
    pub rail: Rgba,
    pub tab_active: Rgba,
    pub input: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub secondary: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub success: Rgba,
    pub find_match: Rgba,
    pub find_current: Rgba,
    pub find_border: Rgba,
    /// keyword, type, string, comment, number, function, attribute, heading
    pub tokens: [Rgba; 8],
    pub shape: Shape,
}

/// How boxes are drawn, from a theme's `shape` (the Slint `Theme` global's
/// `round`, `line`, `outline`, `shadow-*`, `button-weight`). The default is
/// the built-in look; a Neubrutalism theme sets square corners, thick lines
/// and a hard shadow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// Corner radii are multiplied by this: 0 square, 1 as built in, up to 2.
    pub radius: f32,
    /// Border width of fields, cards and dialogs, in px.
    pub border_width: f32,
    /// A border on buttons that have none by default, in px.
    pub button_border: f32,
    /// The hard shadow's offset in px (0, 0: none) and color.
    pub shadow_x: f32,
    pub shadow_y: f32,
    pub shadow_color: Rgba,
    /// Weight of button labels (100–900).
    pub button_weight: i32,
}

impl Shape {
    pub const DEFAULT: Shape = Shape {
        radius: 1.0,
        border_width: 1.0,
        button_border: 0.0,
        shadow_x: 0.0,
        shadow_y: 0.0,
        shadow_color: hex(0x000000),
        button_weight: 400,
    };
}

const fn hex(v: u32) -> Rgba {
    Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 0xff)
}

const fn hexa(v: u32) -> Rgba {
    Rgba((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// The Slint app's own dark look (violet on ink).
pub const DEFAULT_DARK: Palette = Palette {
    dark: true,
    canvas: hex(0x1b1a26),
    sidebar: hex(0x16151f),
    rail: hex(0x121119),
    tab_active: hex(0x1b1a26),
    input: hex(0x201f2c),
    border: hex(0x2a2838),
    text: hex(0xe0dfe8),
    secondary: hex(0x9a97ae),
    muted: hex(0x7d7a93),
    accent: hex(0x8b7cf6),
    success: hex(0x4ec98a),
    find_match: hexa(0xe8c96b22),
    find_current: hexa(0xe8c96b55),
    find_border: hex(0xe8c96b),
    tokens: [
        hex(0xc08bf6),
        hex(0x6cd0d6),
        hex(0x9ce08f),
        hex(0x6e6b85),
        hex(0xf2a96b),
        hex(0x7aa2f7),
        hex(0xf2bf73),
        hex(0x66b3ff),
    ],
    shape: Shape::DEFAULT,
};

/// The macOS app's light palette and light token colors.
pub const DEFAULT_LIGHT: Palette = Palette {
    dark: false,
    canvas: hex(0xf8fafb),
    sidebar: hex(0xeff2f5),
    rail: hex(0xe7ebef),
    tab_active: hex(0xe3e7eb),
    input: hex(0xffffff),
    border: hex(0xd8dde3),
    text: hex(0x1e2430),
    secondary: hex(0x566073),
    muted: hex(0x828a99),
    accent: hex(0x7c3aed),
    success: hex(0x15803d),
    find_match: hexa(0xea5c0038),
    find_current: hexa(0xf8aa2880),
    find_border: hexa(0xcd7800e6),
    tokens: [
        hex(0xad00bd),
        hex(0x268099),
        hex(0xad1f1f),
        hex(0x008000),
        hex(0x0a8759),
        hex(0x785e26),
        hex(0xa65c00),
        hex(0x0059cc),
    ],
    shape: Shape::DEFAULT,
};

pub struct ThemeInfo {
    pub id: String,
    pub label: String,
    pub palette: Palette,
}

/// The built-ins, then each plugin's themes in plugin order. A theme id
/// seen before (an installed copy over the bundled one) is skipped.
pub fn all(plugin_folders: &[PathBuf]) -> Vec<ThemeInfo> {
    let mut out = vec![
        ThemeInfo { id: "default-dark".into(), label: "Default Dark".into(), palette: DEFAULT_DARK },
        ThemeInfo { id: "default-light".into(), label: "Default Light".into(), palette: DEFAULT_LIGHT },
    ];
    for root in plugin_folders {
        let Some(manifest) = read_json(&root.join("plugin.json")) else { continue };
        for t in manifest["contributes"]["themes"].as_array().into_iter().flatten() {
            let (Some(id), Some(path)) = (t["id"].as_str(), t["path"].as_str()) else { continue };
            if out.iter().any(|o| o.id == id) {
                continue;
            }
            // Stays inside the plugin's folder.
            if Path::new(path).components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                continue;
            }
            let Some(json) = read_json(&root.join(path)) else { continue };
            let base = if t["appearance"].as_str() == Some("light") { DEFAULT_LIGHT } else { DEFAULT_DARK };
            let label = t["label"].as_str().unwrap_or(id).to_owned();
            out.push(ThemeInfo { id: id.to_owned(), label, palette: palette_from(&json, base) });
        }
    }
    // User-imported themes (e.g. VS Code themes imported via P5) in `<settings_dir>/themes/*.json`.
    if let Some(dir) = user_themes_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for file in files {
            let Some(json) = read_json(&file) else { continue };
            let Some(id) = json["id"].as_str().filter(|s| !s.is_empty()) else { continue };
            if out.iter().any(|o| o.id == id) {
                continue;
            }
            let base = if json["appearance"].as_str() == Some("light") { DEFAULT_LIGHT } else { DEFAULT_DARK };
            let label = json["label"].as_str().unwrap_or(id).to_owned();
            out.push(ThemeInfo { id: id.to_owned(), label, palette: palette_from(&json, base) });
        }
    }
    out
}

pub fn user_themes_dir() -> Option<PathBuf> {
    Some(crate::recent::settings_dir()?.join("themes"))
}

/// Strips `//` line comments, `/* */` block comments, and trailing commas so
/// VS Code JSONC theme files and `keybindings.json` parse with `serde_json`.
pub fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_str = false;
    while i < bytes.len() {
        // `i` is always on a char boundary, so `chars().next()` only ends at the end.
        if in_str {
            let Some(ch) = input[i..].chars().next() else { break };
            out.push(ch);
            i += ch.len_utf8();
            if ch == '\\' {
                if let Some(next) = input[i..].chars().next() {
                    out.push(next);
                    i += next.len_utf8();
                }
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let Some(ch) = input[i..].chars().next() else { break };
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    // Remove trailing commas before `]` or `}`.
    let mut final_out = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut idx = 0;
    in_str = false;
    while idx < chars.len() {
        let c = chars[idx];
        if in_str {
            final_out.push(c);
            if c == '\\' && idx + 1 < chars.len() {
                idx += 1;
                final_out.push(chars[idx]);
            } else if c == '"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            final_out.push(c);
            idx += 1;
            continue;
        }
        if c == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && matches!(chars[look], '}' | ']') {
                idx += 1;
                continue;
            }
        }
        final_out.push(c);
        idx += 1;
    }
    final_out
}

/// Converts a VS Code theme JSON into a Korupsi theme JSON + `ThemeInfo`.
pub fn vscode_to_korupsi(vs: &Value, fallback_name: &str) -> Result<(ThemeInfo, Value), String> {
    let label = vs["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();
    let slug: String = label
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let id = format!("vscode-{}", if slug.is_empty() { "imported" } else { &slug });
    let is_light = vs["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("light"))
        || vs["colors"]["editor.background"]
            .as_str()
            .and_then(parse_color)
            .is_some_and(|c| (u32::from(c.0) * 299 + u32::from(c.1) * 587 + u32::from(c.2) * 114) / 1000 > 140);
    let base = if is_light { DEFAULT_LIGHT } else { DEFAULT_DARK };

    let vc = &vs["colors"];
    let pick = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|k| vc[*k].as_str().filter(|s| parse_color(s).is_some()).map(str::to_string))
    };
    let mut colors = serde_json::Map::new();
    let map_color = |out: &mut serde_json::Map<String, Value>, dest: &str, keys: &[&str]| {
        if let Some(val) = pick(keys) {
            out.insert(dest.into(), Value::String(val));
        }
    };
    map_color(&mut colors, "editor.background", &["editor.background"]);
    map_color(&mut colors, "editor.foreground", &["editor.foreground", "foreground"]);
    map_color(&mut colors, "sidebar.background", &["sideBar.background", "editor.background"]);
    map_color(&mut colors, "rail.background", &["activityBar.background", "sideBar.background"]);
    map_color(&mut colors, "tab.activeBackground", &["tab.activeBackground", "editor.background"]);
    map_color(&mut colors, "input.background", &["input.background", "dropdown.background"]);
    map_color(&mut colors, "border", &["panel.border", "sideBar.border", "editorGroup.border"]);
    map_color(&mut colors, "text.secondary", &["descriptionForeground", "sideBar.foreground"]);
    map_color(&mut colors, "text.muted", &["editorLineNumber.foreground", "disabledForeground"]);
    map_color(&mut colors, "accent", &["focusBorder", "button.background", "textLink.foreground"]);
    map_color(&mut colors, "status.success", &["terminal.ansiGreen", "gitDecoration.addedResourceForeground"]);
    map_color(&mut colors, "find.match", &["editor.findMatchHighlightBackground"]);
    map_color(&mut colors, "find.current", &["editor.findMatchBackground"]);
    map_color(&mut colors, "find.currentBorder", &["editor.findMatchBorder"]);

    let mut tokens = serde_json::Map::new();
    let scope_targets: &[(&str, &[&str])] = &[
        ("keyword", &["keyword", "storage.type", "keyword.control"]),
        ("type", &["entity.name.type", "support.type", "entity.name.class"]),
        ("string", &["string"]),
        ("comment", &["comment"]),
        ("number", &["constant.numeric"]),
        ("function", &["entity.name.function", "support.function"]),
        ("attribute", &["entity.other.attribute-name", "variable.other.property"]),
        ("heading", &["markup.heading"]),
    ];
    if let Some(rules) = vs["tokenColors"].as_array() {
        for (dest, prefixes) in scope_targets {
            'outer: for rule in rules {
                let Some(fg) = rule["settings"]["foreground"].as_str().filter(|s| parse_color(s).is_some()) else {
                    continue;
                };
                let scopes: Vec<&str> = match &rule["scope"] {
                    Value::String(s) => s.split(',').map(str::trim).collect(),
                    Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
                    _ => Vec::new(),
                };
                for sc in scopes {
                    if prefixes.iter().any(|p| sc == *p || sc.starts_with(&format!("{p}."))) {
                        tokens.insert((*dest).into(), Value::String(fg.to_string()));
                        break 'outer;
                    }
                }
            }
        }
    }

    let saved = serde_json::json!({
        "id": id,
        "label": label,
        "appearance": if is_light { "light" } else { "dark" },
        "colors": colors,
        "tokens": tokens,
    });
    let palette = palette_from(&saved, base);
    Ok((ThemeInfo { id, label, palette }, saved))
}

/// Imports a VS Code `.json` color theme file into `<settings_dir>/themes/`.
pub fn import_vscode_file(path: &Path) -> Result<ThemeInfo, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("Couldn't read theme file: {e}"))?;
    let clean = strip_jsonc(&raw);
    let vs: Value = serde_json::from_str(&clean).map_err(|e| format!("Not a valid VS Code theme JSON: {e}"))?;
    let fallback = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Imported Theme");
    let (info, saved) = vscode_to_korupsi(&vs, fallback)?;
    let dir = user_themes_dir().ok_or("Couldn't locate Korupsi settings directory.")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(format!("{}.json", info.id));
    std::fs::write(&dest, serde_json::to_string_pretty(&saved).unwrap_or_default()).map_err(|e| e.to_string())?;
    Ok(info)
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `base` with the theme file's `colors` and `tokens` laid over it.
pub fn palette_from(json: &Value, base: Palette) -> Palette {
    let mut p = base;
    let colors = &json["colors"];
    let set = |slot: &mut Rgba, key: &str, from: &Value| {
        if let Some(c) = from[key].as_str().and_then(parse_color) {
            *slot = c;
        }
    };
    set(&mut p.canvas, "editor.background", colors);
    set(&mut p.text, "editor.foreground", colors);
    set(&mut p.sidebar, "sidebar.background", colors);
    set(&mut p.rail, "rail.background", colors);
    set(&mut p.tab_active, "tab.activeBackground", colors);
    set(&mut p.input, "input.background", colors);
    set(&mut p.border, "border", colors);
    set(&mut p.secondary, "text.secondary", colors);
    set(&mut p.muted, "text.muted", colors);
    set(&mut p.accent, "accent", colors);
    set(&mut p.success, "status.success", colors);
    set(&mut p.find_match, "find.match", colors);
    set(&mut p.find_current, "find.current", colors);
    set(&mut p.find_border, "find.currentBorder", colors);
    let tokens = &json["tokens"];
    for (slot, key) in p.tokens.iter_mut().zip(["keyword", "type", "string", "comment", "number", "function", "attribute", "heading"]) {
        set(slot, key, tokens);
    }
    p.shape = shape_from(&json["shape"]);
    p
}

/// A theme's `shape`; missing or bad keys keep the built-in look, numbers
/// are clamped to what still draws well.
fn shape_from(json: &Value) -> Shape {
    let mut s = Shape::DEFAULT;
    let num = |key: &str, lo: f64, hi: f64| json[key].as_f64().filter(|v| v.is_finite()).map(|v| v.clamp(lo, hi) as f32);
    if let Some(v) = num("radius", 0.0, 2.0) {
        s.radius = v;
    }
    if let Some(v) = num("borderWidth", 0.0, 4.0) {
        s.border_width = v;
    }
    if let Some(v) = num("buttonBorder", 0.0, 4.0) {
        s.button_border = v;
    }
    if let Some(v) = num("shadowX", -8.0, 8.0) {
        s.shadow_x = v;
    }
    if let Some(v) = num("shadowY", -8.0, 8.0) {
        s.shadow_y = v;
    }
    if let Some(c) = json["shadowColor"].as_str().and_then(parse_color) {
        s.shadow_color = c;
    }
    if let Some(v) = num("buttonWeight", 100.0, 900.0) {
        s.button_weight = v as i32;
    }
    s
}

/// "#RGB", "#RRGGBB" or "#RRGGBBAA".
pub fn parse_color(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#')?;
    let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok();
    match h.len() {
        3 => Some(Rgba(v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17, 0xff)),
        6 => Some(Rgba(v(0, 2)?, v(2, 2)?, v(4, 2)?, 0xff)),
        8 => Some(Rgba(v(0, 2)?, v(2, 2)?, v(4, 2)?, v(6, 2)?)),
        _ => None,
    }
}

impl Palette {
    pub fn token(&self, kind: Kind) -> Rgba {
        match kind {
            Kind::Plain => self.text,
            Kind::Keyword => self.tokens[0],
            Kind::Type => self.tokens[1],
            Kind::String => self.tokens[2],
            Kind::Comment => self.tokens[3],
            Kind::Number => self.tokens[4],
            Kind::Call => self.tokens[5],
            Kind::Attribute => self.tokens[6],
            Kind::Heading => self.tokens[7],
        }
    }

    /// A tint of the text color over the canvas (hovers, current line).
    pub fn ink(&self, alpha: u8) -> Rgba {
        let Rgba(r, g, b, _) = if self.dark { Rgba(255, 255, 255, 0) } else { Rgba(0, 0, 0, 0) };
        Rgba(r, g, b, alpha)
    }
}

crate::window::window_local! {
    static CURRENT: RefCell<Palette> = const { RefCell::new(DEFAULT_DARK) };
}

/// The palette in use (the editor renderer reads it every frame).
pub fn current() -> Palette {
    CURRENT.with(|c| c.borrow().clone())
}

pub fn set_current(p: Palette) {
    CURRENT.with(|c| *c.borrow_mut() = p);
}

/// The saved theme id, if any.
pub fn saved() -> Option<String> {
    let text = std::fs::read_to_string(crate::recent::settings_dir()?.join("theme.json")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["theme"].as_str().map(str::to_owned)
}

pub fn save(id: &str) {
    let Some(dir) = crate::recent::settings_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("theme.json"), serde_json::json!({ "theme": id }).to_string());
}

/// The chat's saved text size (`settings::TEXT_SIZES`' value), or "default".
pub fn saved_text_size() -> String {
    crate::recent::settings_dir()
        .and_then(|d| std::fs::read_to_string(d.join("text-size.json")).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok()?["size"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "default".into())
}

pub fn save_text_size(size: &str) {
    let Some(dir) = crate::recent::settings_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("text-size.json"), serde_json::json!({ "size": size }).to_string());
}

impl Palette {
    /// Serializes this palette + shape into the mobile companion's `theme` JSON
    /// payload so Korupsi Mobile mirrors the active desktop theme (including
    /// custom plugin themes like Dracula, Reader, and Neubrutalism).
    pub fn to_phone_theme_json(&self, id: &str, label: &str) -> Value {
        let hex = |c: Rgba| format!("#{:02X}{:02X}{:02X}", c.0, c.1, c.2);
        let on_accent = {
            let luma = 0.299 * f32::from(self.accent.0)
                + 0.587 * f32::from(self.accent.1)
                + 0.114 * f32::from(self.accent.2);
            if luma > 160.0 { "#111111" } else { "#FFFFFF" }
        };
        serde_json::json!({
            "type": "theme",
            "id": id,
            "label": label,
            "isDark": self.dark,
            "colors": {
                "background": hex(self.canvas),
                "sidebar": hex(self.sidebar),
                "rail": hex(self.rail),
                "card": hex(self.input),
                "raised": hex(self.tab_active),
                "muted": hex(self.tab_active),
                "border": hex(self.border),
                "borderStrong": hex(self.muted),
                "foreground": hex(self.text),
                "mutedForeground": hex(self.secondary),
                "textMuted": hex(self.muted),
                "accent": hex(self.accent),
                "accentFill": hex(self.accent),
                "onAccent": on_accent,
                "green": hex(self.success),
                "destructive": if self.dark { "#F87171" } else { "#DC2626" },
                "warning": if self.dark { "#FBBF24" } else { "#D97706" },
                "user": hex(self.tab_active),
                "scrim": if self.dark { "rgba(0,0,0,0.6)" } else { "rgba(0,0,0,0.4)" },
            },
            "shape": {
                "radiusScale": self.shape.radius,
                "borderWidth": self.shape.border_width,
                "buttonBorder": self.shape.button_border,
                "shadowX": self.shape.shadow_x,
                "shadowY": self.shape.shadow_y,
                "shadowColor": hex(self.shape.shadow_color),
                "buttonWeight": self.shape.button_weight,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_theme_overrides_its_base() {
        let json = serde_json::json!({
            "colors": { "editor.background": "#0D1618", "find.match": "#FFE60044" },
            "tokens": { "keyword": "#F38" },
        });
        let p = palette_from(&json, DEFAULT_LIGHT);
        assert_eq!(p.canvas, Rgba(0x0d, 0x16, 0x18, 0xff));
        assert_eq!(p.find_match, Rgba(0xff, 0xe6, 0x00, 0x44));
        assert_eq!(p.token(Kind::Keyword), Rgba(0xff, 0x33, 0x88, 0xff));
        // Untouched keys keep the base.
        assert_eq!(p.border, DEFAULT_LIGHT.border);
        assert!(!p.dark);
    }

    #[test]
    fn bad_colors_are_ignored() {
        assert_eq!(parse_color("red"), None);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#abc"), Some(Rgba(0xaa, 0xbb, 0xcc, 0xff)));
    }

    #[test]
    fn shape_is_read_and_clamped() {
        let json = serde_json::json!({
            "shape": { "radius": 0, "borderWidth": 2, "buttonBorder": 2, "shadowX": 3, "shadowY": 40, "shadowColor": "#000", "buttonWeight": 700 },
        });
        let s = palette_from(&json, DEFAULT_LIGHT).shape;
        assert_eq!(s.radius, 0.0);
        assert_eq!(s.border_width, 2.0);
        assert_eq!(s.button_border, 2.0);
        assert_eq!((s.shadow_x, s.shadow_y), (3.0, 8.0));
        assert_eq!(s.shadow_color, Rgba(0, 0, 0, 0xff));
        assert_eq!(s.button_weight, 700);
        // A theme without `shape` keeps the built-in look.
        assert_eq!(palette_from(&serde_json::json!({}), DEFAULT_DARK).shape, Shape::DEFAULT);
    }

    #[test]
    fn bad_shape_values_are_ignored() {
        let json = serde_json::json!({ "shape": { "radius": "square", "shadowColor": "black" } });
        assert_eq!(palette_from(&json, DEFAULT_DARK).shape, Shape::DEFAULT);
    }

    #[test]
    fn phone_theme_json_exports_colors_and_shape() {
        let out = DEFAULT_LIGHT.to_phone_theme_json("default-light", "Default Light");
        assert_eq!(out["type"], "theme");
        assert_eq!(out["id"], "default-light");
        assert_eq!(out["isDark"], false);
        assert_eq!(out["colors"]["background"], "#F8FAFB");
        assert_eq!(out["shape"]["radiusScale"], 1.0);
        assert_eq!(out["shape"]["buttonBorder"], 0.0);
        assert_eq!(out["shape"]["buttonWeight"], 400);

        let neo_json = serde_json::json!({
            "colors": { "editor.background": "#FFFBEB", "border": "#000000" },
            "shape": { "radius": 0, "borderWidth": 2, "buttonBorder": 2, "shadowX": 3, "shadowY": 3, "shadowColor": "#000000", "buttonWeight": 700 },
        });
        let neo = palette_from(&neo_json, DEFAULT_LIGHT).to_phone_theme_json("neubrutalism-light", "Neubrutalism Light");
        assert_eq!(neo["shape"]["radiusScale"], 0.0);
        assert_eq!(neo["shape"]["borderWidth"], 2.0);
        assert_eq!(neo["shape"]["buttonBorder"], 2.0);
        assert_eq!(neo["shape"]["shadowX"], 3.0);
        assert_eq!(neo["shape"]["shadowY"], 3.0);
        assert_eq!(neo["shape"]["shadowColor"], "#000000");
        assert_eq!(neo["shape"]["buttonWeight"], 700);
    }

    #[test]
    fn imports_vscode_jsonc_theme() {
        let raw = r##"{
            // One Dark Pro sample
            "name": "One Dark Sample",
            "type": "dark",
            "colors": {
                "editor.background": "#282c34",
                "editor.foreground": "#abb2bf",
                "sideBar.background": "#21252b",
                "focusBorder": "#528bff",
            },
            "tokenColors": [
                { "scope": ["keyword", "storage.type"], "settings": { "foreground": "#c678dd" } },
                { "scope": "string", "settings": { "foreground": "#98c379" } },
            ],
        }"##;
        let clean = strip_jsonc(raw);
        let vs: Value = serde_json::from_str(&clean).expect("valid json after stripping comments");
        let (info, saved) = vscode_to_korupsi(&vs, "fallback").expect("converted");
        assert_eq!(info.id, "vscode-one-dark-sample");
        assert_eq!(info.label, "One Dark Sample");
        assert_eq!(info.palette.canvas, Rgba(0x28, 0x2c, 0x34, 0xff));
        assert_eq!(info.palette.accent, Rgba(0x52, 0x8b, 0xff, 0xff));
        assert_eq!(info.palette.token(Kind::Keyword), Rgba(0xc6, 0x78, 0xdd, 0xff));
        assert_eq!(info.palette.token(Kind::String), Rgba(0x98, 0xc3, 0x79, 0xff));
        assert_eq!(saved["appearance"], "dark");
    }
}
