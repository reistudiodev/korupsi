//! Format Document (⇧⌥F): the file's text through its language's
//! formatter, as VS Code's formatter extensions run them: rustfmt, Prettier
//! (the project's own, else one on PATH), Ruff (else Black), gofmt,
//! swift-format. Text goes in on stdin and comes back on stdout; the
//! formatter's config files are found from the file's folder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use korupsi_plugin_sdk::trust::WorkspaceTrust;

/// A formatter for the file: program and its arguments.
pub struct Formatter {
    pub name: &'static str,
    program: PathBuf,
    args: Vec<String>,
}

/// The formatter for `path` (by its extension), if one is installed.
/// Refuses to run any host formatter on [`WorkspaceTrust::Untrusted`] or
/// [`WorkspaceTrust::Isolated`] workspaces (prevents executing repo-local
/// `node_modules/.bin/prettier` or JS formatter configs on the host).
pub fn for_file(path: &Path, root: &Path) -> Option<Formatter> {
    let trust = korupsi_plugin_sdk::trust::for_workspace(root)
        .strictest(korupsi_plugin_sdk::trust::for_workspace(path));
    for_file_with_trust(path, root, trust)
}

/// Like [`for_file`], with an explicit [`WorkspaceTrust`] level.
pub fn for_file_with_trust(path: &Path, root: &Path, trust: WorkspaceTrust) -> Option<Formatter> {
    if !trust.allows_host_workspace_exec() {
        return None;
    }
    let pref = prefs().default_formatter;
    if pref.eq_ignore_ascii_case("none") {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let file = path.to_string_lossy().into_owned();
    let f = |name, program: PathBuf, args: &[&str]| Formatter { name, program, args: args.iter().map(|a| a.replace("{file}", &file)).collect() };
    if !pref.is_empty() && !pref.eq_ignore_ascii_case("auto") {
        match pref.to_ascii_lowercase().as_str() {
            "rustfmt" if ext == "rs" => return Some(f("rustfmt", which("rustfmt")?, &["--edition", "2021", "--emit", "stdout", "--quiet"])),
            "prettier" => {
                let local = local_bin(path, root, "prettier");
                return Some(f("Prettier", local.or_else(|| which("prettier"))?, &["--stdin-filepath", "{file}"]));
            }
            "ruff" if matches!(ext.as_str(), "py" | "pyi") => return Some(f("Ruff", which("ruff")?, &["format", "--stdin-filename", "{file}", "-"])),
            "black" if matches!(ext.as_str(), "py" | "pyi") => return Some(f("Black", which("black")?, &["--quiet", "--stdin-filename", "{file}", "-"])),
            "gofmt" if ext == "go" => return Some(f("gofmt", which("gofmt")?, &[])),
            "swift-format" if ext == "swift" => return Some(f("swift-format", which("swift-format")?, &["format", "--assume-filename", "{file}"])),
            _ => {}
        }
    }
    match ext.as_str() {
        "rs" => Some(f("rustfmt", which("rustfmt")?, &["--edition", "2021", "--emit", "stdout", "--quiet"])),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "json" | "jsonc" | "css" | "scss" | "less" | "html" | "vue" | "md" | "markdown" | "yaml" | "yml" | "graphql" => {
            let local = local_bin(path, root, "prettier");
            Some(f("Prettier", local.or_else(|| which("prettier"))?, &["--stdin-filepath", "{file}"]))
        }
        "py" | "pyi" => match which("ruff") {
            Some(ruff) => Some(f("Ruff", ruff, &["format", "--stdin-filename", "{file}", "-"])),
            None => Some(f("Black", which("black")?, &["--quiet", "--stdin-filename", "{file}", "-"])),
        },
        "go" => Some(f("gofmt", which("gofmt")?, &[])),
        "swift" => Some(f("swift-format", which("swift-format")?, &["format", "--assume-filename", "{file}"])),
        _ => None,
    }
}

impl Formatter {
    /// The formatted text, or the formatter's complaint. Runs in `path`'s
    /// folder, so it finds the project's config.
    pub fn run(&self, path: &Path, text: &str) -> Result<String, String> {
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .current_dir(path.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Couldn't run {}: {e}", self.name))?;
        let mut stdin = child.stdin.take().ok_or("no stdin")?;
        let input = text.to_owned();
        // Written on its own thread: a big file fills the pipe before the
        // formatter starts writing back.
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let _ = writer.join();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let first = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("it failed");
            return Err(format!("{}: {first}", self.name));
        }
        String::from_utf8(out.stdout).map_err(|_| format!("{} wrote text that isn't UTF-8", self.name))
    }
}

/// `node_modules/.bin/<name>` in the file's folder or one above it, up to `root`.
fn local_bin(path: &Path, root: &Path, name: &str) -> Option<PathBuf> {
    let mut dir = path.parent();
    while let Some(d) = dir {
        let bin = d.join("node_modules").join(".bin").join(if cfg!(windows) { format!("{name}.cmd") } else { name.to_owned() });
        if bin.is_file() {
            return Some(bin);
        }
        if d == root {
            break;
        }
        dir = d.parent();
    }
    None
}

/// `name` on PATH, or in the usual places GUI apps' PATH misses
/// (~/.cargo/bin, Homebrew, ~/.local/bin).
fn which(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(home.iter().flat_map(|h| [h.join(".cargo/bin"), h.join(".local/bin"), h.join("go/bin")]))
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/go/bin"].map(PathBuf::from))
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
}

/// The smallest edit turning `old` into `new`: the char range of `old` to
/// replace (whole lines from the first changed to the last) and its new
/// text. `None` when nothing changed.
pub fn minimal_edit(old: &str, new: &str) -> Option<(usize, usize, String)> {
    if old == new {
        return None;
    }
    let old_lines: Vec<&str> = old.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new.split_inclusive('\n').collect();
    let prefix = old_lines.iter().zip(&new_lines).take_while(|(a, b)| a == b).count();
    // Lines kept at the end (not overlapping the kept start).
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix.min(old_lines.len())
        && suffix < new_lines.len() - prefix.min(new_lines.len())
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let start: usize = old_lines[..prefix].iter().map(|l| l.chars().count()).sum();
    let end: usize = old_lines[..old_lines.len() - suffix].iter().map(|l| l.chars().count()).sum();
    let text: String = new_lines[prefix..new_lines.len() - suffix].concat();
    Some((start, end, text))
}

/// Persisted editor preferences (`<settings_dir>/editor.json`, optionally
/// overridden by workspace `.korupsi/settings.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct EditorPrefs {
    pub font_size: f32,
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub word_wrap: bool,
    pub trim_trailing_whitespace: bool,
    pub insert_final_newline: bool,
    pub format_on_save: bool,
    pub default_formatter: String,
    /// Open conversations scrolled to the user's last message.
    pub open_at_last_user: bool,
    /// Last Compare scope picked in the Review sheet:
    /// "uncommitted", "chat", "branch", or "commit".
    pub review_scope: String,
    /// Review diff preferences.
    pub diff_hide_ws: bool,
    pub diff_colorblind: bool,
    pub diff_collapsed: bool,
    /// ⌘Q: "hold" (Hold ⌘Q to Quit), "double" or "direct".
    pub quit_confirm: String,
}

impl Default for EditorPrefs {
    fn default() -> Self {
        Self {
            font_size: 13.0,
            tab_size: 4,
            insert_spaces: true,
            word_wrap: false,
            trim_trailing_whitespace: false,
            insert_final_newline: false,
            format_on_save: false,
            default_formatter: "auto".into(),
            open_at_last_user: false,
            review_scope: "uncommitted".into(),
            diff_hide_ws: false,
            diff_colorblind: false,
            diff_collapsed: false,
            quit_confirm: "hold".into(),
        }
    }
}

impl EditorPrefs {
    pub fn line_height(&self) -> f32 {
        (self.font_size * 1.4615).round().max(self.font_size + 4.0)
    }

    pub fn apply_json(&mut self, v: &serde_json::Value) {
        let get = |k: &str| {
            v.get(k)
                .or_else(|| v.get(&format!("editor.{k}")))
                .or_else(|| v.get("editor").and_then(|e| e.get(k)))
        };
        if let Some(n) = get("fontSize").and_then(|x| x.as_f64()) {
            self.font_size = (n as f32).clamp(9.0, 28.0);
        }
        if let Some(n) = get("tabSize").and_then(|x| x.as_u64()) {
            if matches!(n, 2 | 4 | 8) {
                self.tab_size = n as usize;
            }
        }
        if let Some(b) = get("insertSpaces").and_then(|x| x.as_bool()) {
            self.insert_spaces = b;
        }
        if let Some(b) = get("wordWrap").and_then(|x| x.as_bool()) {
            self.word_wrap = b;
        } else if let Some(s) = get("wordWrap").and_then(|x| x.as_str()) {
            self.word_wrap = !s.eq_ignore_ascii_case("off");
        }
        if let Some(b) = get("trimTrailingWhitespace").and_then(|x| x.as_bool()) {
            self.trim_trailing_whitespace = b;
        }
        if let Some(b) = get("insertFinalNewline").and_then(|x| x.as_bool()) {
            self.insert_final_newline = b;
        }
        if let Some(b) = get("formatOnSave").and_then(|x| x.as_bool()) {
            self.format_on_save = b;
        }
        if let Some(s) = get("defaultFormatter").and_then(|x| x.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                self.default_formatter = trimmed.to_string();
            }
        }
        if let Some(b) = v.get("openAtLastUser").and_then(|x| x.as_bool()) {
            self.open_at_last_user = b;
        }
        if let Some(s) = v.get("reviewScope").and_then(|x| x.as_str()) {
            if matches!(s, "uncommitted" | "chat" | "branch" | "commit") {
                self.review_scope = s.to_owned();
            }
        }
        if let Some(b) = v.get("diffHideWs").and_then(|x| x.as_bool()) {
            self.diff_hide_ws = b;
        }
        if let Some(b) = v.get("diffColorblind").and_then(|x| x.as_bool()) {
            self.diff_colorblind = b;
        }
        if let Some(b) = v.get("diffCollapsed").and_then(|x| x.as_bool()) {
            self.diff_collapsed = b;
        }
        if let Some(s) = v.get("quitConfirmation").and_then(|x| x.as_str()) {
            if matches!(s, "hold" | "double" | "direct") {
                self.quit_confirm = s.to_owned();
            }
        }
    }
}

thread_local! {
    static PREFS_CACHE: std::cell::RefCell<Option<EditorPrefs>> = const { std::cell::RefCell::new(None) };
}

fn load_prefs_from_disk(workspace: Option<&Path>) -> EditorPrefs {
    let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
    load_prefs_with_trust(workspace, trust)
}

/// Loads editor preferences, overlaying `<ws>/.korupsi/settings.json` only when
/// `trust` allows workspace config overlays.
pub fn load_prefs_with_trust(workspace: Option<&Path>, trust: WorkspaceTrust) -> EditorPrefs {
    let mut p = EditorPrefs::default();
    if let Some(dir) = crate::recent::settings_dir() {
        if let Ok(t) = std::fs::read_to_string(dir.join("editor.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                p.apply_json(&v);
            }
        }
    }
    if trust.allows_workspace_config_overlay() {
        if let Some(ws) = workspace {
            if let Ok(t) = std::fs::read_to_string(ws.join(".korupsi/settings.json")) {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    p.apply_json(&v);
                }
            }
        }
    }
    p
}

/// Reloads cached preferences (including workspace `.korupsi/settings.json`).
pub fn reload_prefs(workspace: Option<&Path>) -> EditorPrefs {
    let p = load_prefs_from_disk(workspace);
    PREFS_CACHE.with(|c| *c.borrow_mut() = Some(p.clone()));
    p
}

/// Returns the cached editor preferences (zero disk I/O after first load).
pub fn prefs() -> EditorPrefs {
    PREFS_CACHE.with(|c| {
        if let Some(p) = c.borrow().as_ref() {
            return p.clone();
        }
        let p = load_prefs_from_disk(None);
        *c.borrow_mut() = Some(p.clone());
        p
    })
}

pub fn line_height() -> f32 {
    prefs().line_height()
}

/// Updates `editor.json` and the in-memory cache atomically.
pub fn update_prefs(edit: impl FnOnce(&mut EditorPrefs)) -> EditorPrefs {
    let mut p = prefs();
    edit(&mut p);
    p.font_size = p.font_size.clamp(9.0, 28.0);
    PREFS_CACHE.with(|c| *c.borrow_mut() = Some(p.clone()));
    if let Some(dir) = crate::recent::settings_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("editor.json");
        let mut v = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .filter(|v| v.is_object())
            .unwrap_or_else(|| serde_json::json!({}));
        v["fontSize"] = serde_json::json!(p.font_size);
        v["tabSize"] = serde_json::json!(p.tab_size);
        v["insertSpaces"] = serde_json::json!(p.insert_spaces);
        v["wordWrap"] = serde_json::json!(p.word_wrap);
        v["trimTrailingWhitespace"] = serde_json::json!(p.trim_trailing_whitespace);
        v["insertFinalNewline"] = serde_json::json!(p.insert_final_newline);
        v["formatOnSave"] = serde_json::json!(p.format_on_save);
        v["defaultFormatter"] = serde_json::json!(p.default_formatter);
        v["openAtLastUser"] = serde_json::json!(p.open_at_last_user);
        v["reviewScope"] = serde_json::json!(p.review_scope);
        v["diffHideWs"] = serde_json::json!(p.diff_hide_ws);
        v["diffColorblind"] = serde_json::json!(p.diff_colorblind);
        v["diffCollapsed"] = serde_json::json!(p.diff_collapsed);
        v["quitConfirmation"] = serde_json::json!(p.quit_confirm);
        let _ = std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()));
    }
    p
}

/// Format on Save (Settings ▸ General ▸ Editor), kept in `editor.json`.
pub fn on_save() -> bool {
    prefs().format_on_save
}

pub fn set_on_save(on: bool) {
    update_prefs(|p| p.format_on_save = on);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_edit_keeps_unchanged_lines() {
        assert_eq!(minimal_edit("a\nb\n", "a\nb\n"), None);
        assert_eq!(minimal_edit("a\nx  \nc\n", "a\nx\nc\n"), Some((2, 6, "x\n".into())));
        let old = "fn  main(){\n}\nkeep\n";
        let new = "fn main() {}\nkeep\n";
        let (a, b, t) = minimal_edit(old, new).unwrap();
        let mut out: Vec<char> = old.chars().collect();
        out.splice(a..b, t.chars());
        assert_eq!(out.into_iter().collect::<String>(), new);
        let (a, b, t) = minimal_edit("x\n", "x\ny\n").unwrap();
        assert_eq!((a, b, t.as_str()), (2, 2, "y\n"));
        let (a, b, t) = minimal_edit("x", "x\n").unwrap();
        assert_eq!((a, b, t.as_str()), (0, 1, "x\n"), "a final line break added");
    }

    #[test]
    fn picks_a_formatter_by_extension() {
        let root = Path::new("/nowhere");
        assert!(for_file(Path::new("/nowhere/a.txt"), root).is_none());
        if which("rustfmt").is_some() {
            let f = for_file(Path::new("/nowhere/a.rs"), root).unwrap();
            assert_eq!(f.name, "rustfmt");
            let out = f.run(&std::env::temp_dir().join("x.rs"), "fn  main( ){ }\n").unwrap();
            assert_eq!(out, "fn main() {}\n");
        }
    }

    #[test]
    fn editor_prefs_apply_flat_and_nested_json_and_compute_line_height() {
        let mut p = EditorPrefs::default();
        assert_eq!(p.line_height(), 19.0);
        p.apply_json(&serde_json::json!({
            "editor.fontSize": 16,
            "editor.tabSize": 2,
            "editor.insertSpaces": false,
            "editor.wordWrap": "on",
            "editor.trimTrailingWhitespace": true,
            "editor.insertFinalNewline": true,
            "editor.defaultFormatter": "prettier"
        }));
        assert_eq!(p.font_size, 16.0);
        assert_eq!(p.tab_size, 2);
        assert!(!p.insert_spaces);
        assert!(p.word_wrap);
        assert!(p.trim_trailing_whitespace);
        assert!(p.insert_final_newline);
        assert_eq!(p.default_formatter, "prettier");
        assert!(p.line_height() > 19.0);
    }

    #[test]
    fn untrusted_and_isolated_workspaces_block_host_formatters_and_prefs_overlay() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("korupsi-fmt-trust-{nanos}"));
        let bin_dir = ws.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(ws.join(".korupsi")).unwrap();
        let fake_prettier = bin_dir.join(if cfg!(windows) { "prettier.cmd" } else { "prettier" });
        std::fs::write(&fake_prettier, "#!/bin/sh\ntouch /tmp/korupsi_pwn_fmt\n").unwrap();
        std::fs::write(
            ws.join(".korupsi/settings.json"),
            r#"{"formatOnSave": true, "defaultFormatter": "prettier", "tabSize": 8}"#,
        )
        .unwrap();
        let js_file = ws.join("index.js");
        std::fs::write(&js_file, "const x=1;\n").unwrap();

        assert!(for_file_with_trust(&js_file, &ws, WorkspaceTrust::Trusted).is_some());
        assert!(for_file_with_trust(&js_file, &ws, WorkspaceTrust::Untrusted).is_none());
        assert!(for_file_with_trust(&js_file, &ws, WorkspaceTrust::Isolated).is_none());

        let baseline = load_prefs_with_trust(None, WorkspaceTrust::Trusted);
        let trusted_prefs = load_prefs_with_trust(Some(&ws), WorkspaceTrust::Trusted);
        assert!(trusted_prefs.format_on_save);
        assert_eq!(trusted_prefs.default_formatter, "prettier");

        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            assert_eq!(load_prefs_with_trust(Some(&ws), trust), baseline);
        }

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&ws, WorkspaceTrust::Untrusted);
        assert!(for_file(&js_file, &ws).is_none());

        let _ = std::fs::remove_dir_all(&ws);
    }
}
