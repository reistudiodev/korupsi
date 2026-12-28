//! Settings → CLI Engines: which engine CLIs are installed, at what version,
//! whether a newer one is out, and an Update button that runs the CLI's own
//! update command when the person asks.
//!
//! Korupsi Bot installs no engine of its own: every CLI is the
//! person's, so nothing is updated without the button, and never while a bot
//! is working.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use agent_runtime::acp::ACP_PRESETS;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CliRow {
    /// `claude`, `codex`, `grok`, `antigravity`, or an ACP preset id.
    pub id: String,
    pub label: String,
    pub path: Option<PathBuf>,
    /// What `--version` says, as a version number when one is in it.
    pub version: Option<String>,
    /// The newest release, when the CLI is published where we can ask (npm).
    pub latest: Option<String>,
    /// Its npm package, when it ships on npm.
    pub npm: Option<String>,
    pub install: String,
    /// A command to run, or `None` when it updates some other way.
    pub update: Option<String>,
    /// Why the update can't be offered (e.g. it ships with Korupsi).
    pub note: Option<String>,
}

impl CliRow {
    pub fn update_available(&self) -> bool {
        match (&self.version, &self.latest) {
            (Some(v), Some(l)) => is_newer(l, v),
            _ => false,
        }
    }
}

/// The first `x.y.z` (or `x.y`) in `text`.
pub fn version_in(text: &str) -> Option<String> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|w| w.trim_matches('.'))
        .find(|w| w.split('.').count() >= 2 && w.split('.').all(|p| !p.is_empty() && p.len() <= 6))
        .map(str::to_string)
}

/// Whether version `a` is newer than `b` (numeric, part by part).
pub fn is_newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..pa.len().max(pb.len()) {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// The npm package an install hint like `npm i -g @google/gemini-cli` names.
fn npm_package(hint: &str) -> Option<String> {
    let words: Vec<&str> = hint.split_whitespace().collect();
    if words.first() != Some(&"npm") {
        return None;
    }
    words.iter().skip(1).find(|w| !w.starts_with('-') && !matches!(**w, "i" | "install" | "up" | "update" | "add")).map(|w| w.to_string())
}

fn run_version(binary: &Path) -> Option<String> {
    let line = agent_runtime::failover::probe_cli_version(binary)?;
    Some(version_in(&line).unwrap_or(line))
}

/// Every native CLI engine (installed or not) and the installed ACP ones.
pub fn probe(cli_paths: &BTreeMap<String, String>) -> Vec<CliRow> {
    let custom = |k: &str| cli_paths.get(k).map(String::as_str).filter(|s| !s.trim().is_empty());
    let mut rows = Vec::new();

    let claude = agent_runtime::claude::locate_with_custom(custom("claude").map(Path::new)).ok().map(|i| i.binary);
    rows.push(CliRow {
        id: "claude".into(),
        label: "Claude Code".into(),
        path: claude,
        npm: Some("@anthropic-ai/claude-code".into()),
        install: "npm i -g @anthropic-ai/claude-code".into(),
        update: Some("claude update".into()),
        ..CliRow::default()
    });
    let codex = agent_runtime::codex::locate(custom("codex").map(Path::new)).ok().map(|i| i.binary);
    rows.push(CliRow {
        id: "codex".into(),
        label: "Codex CLI".into(),
        path: codex,
        npm: Some("@openai/codex".into()),
        install: "npm i -g @openai/codex".into(),
        update: Some("npm i -g @openai/codex@latest".into()),
        ..CliRow::default()
    });
    // `agy --version` needs the login shell's PATH; its locate already asked.
    let agy = antigravity::agy::locate(custom("antigravity")).ok();
    let agy_version = agy.as_ref().map(|i| i.version.clone()).filter(|v| !v.trim().is_empty() && v != "unknown").map(|v| version_in(&v).unwrap_or(v));
    rows.push(CliRow {
        id: "antigravity".into(),
        label: "Antigravity (agy)".into(),
        path: agy.map(|i| i.program),
        version: agy_version,
        install: "Install Antigravity from antigravity.google".into(),
        update: Some("agy update".into()),
        ..CliRow::default()
    });
    let grok = agent_backends::grok::locate(custom("grok"), None).ok().map(|i| i.program);
    rows.push(CliRow {
        id: "grok".into(),
        label: "Grok Build".into(),
        path: grok,
        install: "Ships with Korupsi".into(),
        note: Some("Updates with Korupsi".into()),
        ..CliRow::default()
    });
    for p in ACP_PRESETS {
        let Some(path) = agent_runtime::acp::locate_preset_binary(p.id, None) else { continue };
        let npm = npm_package(p.install_hint);
        // A hint in words ("Install Cursor CLI from Cursor Settings") isn't a command.
        let runnable = |h: &str| h.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        let update = runnable(p.update_hint).then(|| p.update_hint.to_string()).filter(|h| !h.contains(" or "));
        rows.push(CliRow {
            id: p.id.into(),
            label: p.label.into(),
            path: Some(path),
            npm,
            install: p.install_hint.into(),
            update,
            ..CliRow::default()
        });
    }
    for row in rows.iter_mut() {
        if let (Some(path), None) = (&row.path, &row.version) {
            row.version = run_version(path);
        }
    }
    rows
}

/// The newest version of each row's npm package (installed rows only).
pub fn fill_latest(rows: &mut [CliRow]) {
    for row in rows.iter_mut().filter(|r| r.path.is_some()) {
        if let Some(pkg) = &row.npm {
            row.latest = npm_latest(pkg);
        }
    }
}

fn npm_latest(pkg: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    let url = format!("https://registry.npmjs.org/{}/latest", pkg.replace('/', "%2F"));
    let out = Command::new("curl").args(["-fsSL", "--max-time", "8", &url]).stdin(Stdio::null()).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["version"].as_str().map(str::to_string)
}

/// Runs `command` in the person's login shell (where `npm` and the CLIs are
/// on PATH, unlike a GUI app's), returning its last lines.
pub fn run_update(command: &str) -> Result<String, String> {
    #[cfg(windows)]
    let out = Command::new("cmd").args(["/C", command]).stdin(Stdio::null()).output();
    #[cfg(not(windows))]
    let out = {
        let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        Command::new(shell).args(["-lc", command]).stdin(Stdio::null()).output()
    };
    let out = out.map_err(|e| format!("Couldn't run `{command}`: {e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let tail: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" · ");
    if out.status.success() {
        Ok(tail)
    } else {
        Err(format!("`{command}` failed ({}): {tail}", out.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test -p korupsi-bot cli_probe_live -- --ignored --nocapture`: this computer's CLIs.
    #[test]
    #[ignore]
    fn cli_probe_live() {
        let mut rows = probe(&BTreeMap::new());
        for r in rows.iter_mut() {
            if let Some(pkg) = &r.npm {
                let url = format!("https://registry.npmjs.org/{}/latest", pkg.replace('/', "%2F"));
                let out = Command::new("curl").args(["-fsSL", "--max-time", "8", &url]).output().unwrap();
                r.latest = serde_json::from_slice::<serde_json::Value>(&out.stdout).ok().and_then(|v| v["version"].as_str().map(str::to_string));
            }
            println!("{:<22} {:?} latest={:?} update={:?} newer={}", r.label, r.version, r.latest, r.update, r.update_available());
        }
        assert!(rows.iter().any(|r| r.path.is_some()));
    }

    #[test]
    fn versions_are_read_and_compared_by_number() {
        assert_eq!(version_in("2.1.310 (Claude Code)").as_deref(), Some("2.1.310"));
        assert_eq!(version_in("codex-cli 0.46.0").as_deref(), Some("0.46.0"));
        assert_eq!(version_in("no version here"), None);
        assert!(is_newer("2.1.10", "2.1.9"));
        assert!(!is_newer("2.1.9", "2.1.10"));
        assert!(!is_newer("1.0", "1.0.0"));
    }

    #[test]
    fn npm_packages_come_from_install_hints() {
        assert_eq!(npm_package("npm i -g @google/gemini-cli").as_deref(), Some("@google/gemini-cli"));
        assert_eq!(npm_package("npm install -g opencode-ai").as_deref(), Some("opencode-ai"));
        assert_eq!(npm_package("uv tool install kimi-cli"), None);
    }

    #[test]
    fn an_update_shows_only_when_the_latest_is_newer() {
        let row = |v: &str, l: &str| CliRow { version: Some(v.into()), latest: Some(l.into()), ..CliRow::default() };
        assert!(row("1.2.3", "1.3.0").update_available());
        assert!(!row("1.3.0", "1.3.0").update_available());
        assert!(!CliRow::default().update_available());
    }
}
