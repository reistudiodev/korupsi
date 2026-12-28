//! App-wide `keybindings.json` with VS Code-style `when` clauses.
//! Loaded from `<settings_dir>/keybindings.json` (JSONC supported) and reloaded
//! automatically when the file's mtime changes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserBinding {
    pub key: String,
    pub command: String,
    pub when: Option<String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyContext {
    pub editor_focus: bool,
    pub terminal_focus: bool,
    pub vibe_mode: bool,
    pub agent_mode: bool,
    pub browser_open: bool,
    pub find_open: bool,
    pub palette_open: bool,
    pub settings_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub cmd: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: char,
}

impl Chord {
    /// Parses `"cmd+shift+p"`, `"ctrl+alt+d"`, `"meta+k"`, etc.
    pub fn parse(spec: &str) -> Option<Self> {
        let mut cmd = false;
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut key: Option<char> = None;
        for part in spec.split('+').map(|s| s.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "cmd" | "meta" | "super" | "mod" => cmd = true,
                "ctrl" | "control" => {
                    if cfg!(target_os = "macos") {
                        ctrl = true;
                    } else {
                        cmd = true;
                    }
                }
                "shift" => shift = true,
                "alt" | "option" | "opt" => alt = true,
                "space" => key = Some(' '),
                "enter" | "return" => key = Some('\r'),
                "escape" | "esc" => key = Some('\x1b'),
                "tab" => key = Some('\t'),
                "backquote" | "grave" => key = Some('`'),
                s if s.chars().count() == 1 => key = s.chars().next(),
                _ => return None,
            }
        }
        Some(Chord { cmd, ctrl, shift, alt, key: key?.to_ascii_lowercase() })
    }
}

/// Evaluates a `when` expression supporting `||`, `&&`, `!`, and context keys.
pub fn eval_when(expr: &str, ctx: &KeyContext) -> bool {
    let expr = expr.trim();
    if expr.is_empty() {
        return true;
    }
    expr.split("||").any(|or_branch| {
        or_branch.split("&&").all(|atom| {
            let mut a = atom.trim();
            let mut neg = false;
            while let Some(rest) = a.strip_prefix('!') {
                neg = !neg;
                a = rest.trim();
            }
            let val = match a {
                "true" => true,
                "false" => false,
                "editorFocus" | "editorTextFocus" => ctx.editor_focus,
                "terminalFocus" => ctx.terminal_focus,
                "vibeMode" => ctx.vibe_mode,
                "agentMode" => ctx.agent_mode,
                "browserOpen" => ctx.browser_open,
                "findInputFocussed" | "findOpen" => ctx.find_open,
                "inQuickOpen" | "paletteOpen" => ctx.palette_open,
                "inSettings" | "settingsOpen" => ctx.settings_open,
                "isMac" => cfg!(target_os = "macos"),
                "isWindows" => cfg!(windows),
                "isLinux" => cfg!(target_os = "linux"),
                _ => false,
            };
            if neg { !val } else { val }
        })
    })
}

pub fn file_path() -> Option<PathBuf> {
    Some(crate::recent::settings_dir()?.join("keybindings.json"))
}

/// Creates a starter `keybindings.json` if missing and returns its path.
pub fn ensure_starter_file() -> Option<PathBuf> {
    let path = file_path()?;
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let starter = r#"[
  // Custom keybindings for Korupsi (VS Code format with `when` clauses).
  // Context keys: editorFocus, terminalFocus, vibeMode, agentMode, browserOpen,
  //               findOpen, paletteOpen, settingsOpen, isMac, isWindows, isLinux.
  // Prefix a command with "-" to unbind a default shortcut.
  // Example:
  // { "key": "cmd+shift+d", "command": "dictate", "when": "!terminalFocus" }
]
"#;
        let _ = std::fs::write(&path, starter);
    }
    Some(path)
}

pub fn parse_file(text: &str) -> Vec<UserBinding> {
    let clean = crate::theme::strip_jsonc(text);
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&clean) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|v| {
            let key = v["key"].as_str()?.trim().to_string();
            let command = v["command"].as_str()?.trim().to_string();
            let when = v["when"].as_str().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            (!key.is_empty() && !command.is_empty()).then_some(UserBinding { key, command, when })
        })
        .collect()
}

/// Cached user bindings, reloaded automatically whenever `keybindings.json` changes.
pub fn load_cached() -> Vec<UserBinding> {
    static CACHE: Mutex<Option<(Option<SystemTime>, Vec<UserBinding>)>> = Mutex::new(None);
    let Some(path) = file_path() else { return Vec::new() };
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_mtime, bindings)) = guard.as_ref() {
        if *cached_mtime == mtime {
            return bindings.clone();
        }
    }
    let bindings = load_from(&path);
    *guard = Some((mtime, bindings.clone()));
    bindings
}

pub fn load_from(path: &Path) -> Vec<UserBinding> {
    std::fs::read_to_string(path).map(|t| parse_file(&t)).unwrap_or_default()
}

/// Returns the matching user command (or `Some("")` if explicitly unbound with `-cmd`).
pub fn resolve(bindings: &[UserBinding], chord: Chord, ctx: &KeyContext) -> Option<String> {
    for b in bindings.iter().rev() {
        let Some(parsed) = Chord::parse(&b.key) else { continue };
        if parsed == chord && b.when.as_deref().is_none_or(|w| eval_when(w, ctx)) {
            if b.command.starts_with('-') {
                return Some(String::new());
            }
            return Some(b.command.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_when_clauses() {
        let ctx = KeyContext { editor_focus: true, terminal_focus: false, vibe_mode: true, ..Default::default() };
        assert!(eval_when("editorFocus && !terminalFocus", &ctx));
        assert!(!eval_when("terminalFocus", &ctx));
        assert!(eval_when("terminalFocus || vibeMode", &ctx));
        assert!(eval_when("", &ctx));
    }

    #[test]
    fn parses_and_resolves_user_bindings_last_wins() {
        let text = r#"[
            // comment
            { "key": "cmd+shift+d", "command": "dictate", "when": "!terminalFocus" },
            { "key": "cmd+shift+p", "command": "-show-commands" },
        ]"#;
        let list = parse_file(text);
        assert_eq!(list.len(), 2);
        let ctx = KeyContext { editor_focus: true, ..Default::default() };
        let d = Chord::parse("cmd+shift+d").unwrap();
        assert_eq!(resolve(&list, d, &ctx).as_deref(), Some("dictate"));
        let term = KeyContext { terminal_focus: true, ..Default::default() };
        assert_eq!(resolve(&list, d, &term), None);
        let p = Chord::parse("cmd+shift+p").unwrap();
        assert_eq!(resolve(&list, p, &ctx).as_deref(), Some(""), "unbound");
    }
}
