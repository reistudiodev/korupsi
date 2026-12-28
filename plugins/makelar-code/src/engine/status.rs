//! Whether each engine can run now, and what to do when it can't: what
//! the picker shows next to each one.

use std::path::Path;

use crate::agent::kind::EngineKind;

#[derive(Debug, Clone, PartialEq)]
pub struct EngineStatus {
    pub kind: EngineKind,
    pub ready: bool,
    /// "Signed in as …", "Not installed"…
    pub detail: String,
    /// The fix, as (button title, panel action).
    pub fix: Option<(String, String)>,
    /// Whether it asks before edits and commands: what the welcome promises.
    pub asks: bool,
}

/// Antigravity: an agy within plugin.json's range (the user's own, or the
/// tested one Makelar downloads; this runs off the UI thread) and signed in.
pub fn antigravity() -> EngineStatus {
    let kind = EngineKind::Antigravity;
    let install = match crate::engine::agy_install::locate() {
        Ok(install) => install,
        Err(detail) => {
            return EngineStatus { kind, ready: false, detail, fix: Some(("Get Antigravity…".into(), "open_url:https://antigravity.google/cli".into())), asks: true };
        }
    };
    let settings = antigravity::settings::AntigravitySettings::load(None);
    let asks = settings.tool_permission != "always-proceed";
    let version = install.version.trim_start_matches("agy ").trim().to_string();
    if crate::engine::agy_key::get().is_some() {
        return EngineStatus { kind, ready: true, detail: format!("Gemini API key · agy {version}"), fix: None, asks };
    }
    let auth = antigravity::agy::check_auth_status();
    if !auth.is_authenticated {
        return EngineStatus { kind, ready: false, detail: "Not signed in".into(), fix: Some(("Sign In…".into(), "engine_sign_in:antigravity".into())), asks };
    }
    let who = auth.account_email.unwrap_or(auth.details);
    EngineStatus { kind, ready: true, detail: format!("{who} · agy {version}"), fix: None, asks }
}

/// Why the found agy `version` can't run, when it's outside `agyVersion`
/// to `agyMaxVersion` in plugin.json.
pub fn agy_version_problem(version: &str) -> Option<String> {
    let dir = crate::claude::resolve_plugin_dir();
    let min = crate::claude::manifest_string(&dir, "agyVersion")?;
    let max = crate::claude::manifest_string(&dir, "agyMaxVersion");
    version_problem(version, &min, max.as_deref())
}

fn version_problem(version: &str, min: &str, max: Option<&str>) -> Option<String> {
    let Some(v) = crate::claude::parse_version_string(version) else {
        return Some(format!("Can't read agy's version ({version}): Makelar needs agy {min} or newer"));
    };
    if crate::claude::compatible_version(&v, min, max) {
        return None;
    }
    if crate::claude::compatible_version(&v, "0", Some(min)) && !crate::claude::compatible_version(&v, min, None) {
        Some(format!("agy {v} is too old: Makelar needs {min} or newer. Run `agy update`."))
    } else {
        Some(format!("agy {v} is newer than Makelar supports (up to {}.x)", max.unwrap_or(min)))
    }
}

/// Makelar: Grok Build found, and the active connection has a key.
pub fn makelar(makelar_data: &Path, workspace: Option<&str>) -> EngineStatus {
    let kind = EngineKind::Makelar;
    let settings = agent_backends::settings::Settings::load(Some(makelar_data), workspace);
    let asks = settings.approval != "auto";
    if let Err(e) = agent_backends::grok::locate(settings.grok_path.as_deref(), None) {
        return EngineStatus { kind, ready: false, detail: e, fix: None, asks };
    }
    let label = crate::engine::makelar::connection_label(makelar_data, workspace);
    let setup = Some(("Set Up…".to_string(), "engine_setup:makelar".to_string()));
    if !agent_backends::keychain::is_key_available(&settings.provider, &settings) {
        let detail = if settings.connections.is_empty() { "No connection: add your API connection (DeepSeek, OpenAI, BytePlus…)".to_string() } else { format!("No API key · {label}") };
        return EngineStatus { kind, ready: false, detail, fix: setup, asks };
    }
    EngineStatus { kind, ready: true, detail: label, fix: None, asks }
}

/// Codex: the `codex` CLI found (it signs in on its own first run).
pub fn codex(workspace: Option<&str>) -> EngineStatus {
    let kind = EngineKind::Codex;
    let config = crate::engine::config::EngineConfig::load(kind, workspace);
    match agent_runtime::codex::locate(config.binary().as_deref()) {
        Ok(install) => {
            let mut cmd = std::process::Command::new(&install.binary);
            cmd.args(["login", "status"]);
            for (k, v) in config.launch_env(kind) {
                cmd.env(k, v);
            }
            match run_briefly(cmd) {
                // "Logged in using ChatGPT", "Logged in using an API key - sk-…"
                Some((true, out)) => EngineStatus { kind, ready: true, detail: out.lines().next().unwrap_or("Signed in").trim().to_string(), fix: None, asks: true },
                Some((false, _)) => EngineStatus { kind, ready: false, detail: "Not signed in".into(), fix: Some(("Sign In…".into(), "eng_run:codex:login".into())), asks: true },
                None => EngineStatus { kind, ready: true, detail: format!("codex at {}", install.binary.display()), fix: None, asks: true },
            }
        }
        Err(detail) => EngineStatus { kind, ready: false, detail, fix: Some(("Get Codex…".into(), "open_url:https://github.com/openai/codex".into())), asks: true },
    }
}

/// API model: Makelar's active connection, with its key (none for a local server).
pub fn api(makelar_data: &Path, workspace: Option<&str>) -> EngineStatus {
    let kind = EngineKind::Api;
    let setup = Some(("Set Up…".to_string(), "engine_setup:makelar".to_string()));
    let settings = match crate::engine::runtime::engine_settings(kind, Some(makelar_data), workspace) {
        Ok(settings) => settings,
        Err(detail) => return EngineStatus { kind, ready: false, detail, fix: setup, asks: true },
    };
    match crate::engine::runtime::api_endpoint(&settings) {
        Ok(e) => {
            let connection = settings.active_connection.clone().unwrap_or_else(|| crate::engine::makelar::connection_label(makelar_data, workspace));
            EngineStatus { kind, ready: true, detail: format!("{} · {connection}", e.model), fix: None, asks: true }
        }
        Err(detail) => EngineStatus { kind, ready: false, detail, fix: setup, asks: true },
    }
}

/// An ACP CLI: its binary found on the login PATH (or where its settings say).
pub fn acp(kind: EngineKind, workspace: Option<&str>) -> EngineStatus {
    let Some(preset) = kind.acp_preset() else { return EngineStatus { kind, ready: false, detail: "Unknown agent".into(), fix: None, asks: true } };
    let config = crate::engine::config::EngineConfig::load(kind, workspace);
    match agent_runtime::acp::locate_preset_binary(preset.id, config.path.as_deref()) {
        Some(path) => EngineStatus { kind, ready: true, detail: format!("{} at {}", preset.binary, path.display()), fix: None, asks: true },
        None => EngineStatus { kind, ready: false, detail: format!("Not installed: {}", preset.install_hint), fix: None, asks: true },
    }
}

/// Pi RPC agent: binary available and active Makelar API connection ready.
pub fn pi(makelar_data: &Path, workspace: Option<&str>) -> EngineStatus {
    let kind = EngineKind::Pi;
    let settings = match crate::engine::runtime::engine_settings(kind, Some(makelar_data), workspace) {
        Ok(settings) => settings,
        Err(detail) => return EngineStatus { kind, ready: false, detail, fix: None, asks: true },
    };
    let config = crate::engine::config::EngineConfig::load(kind, workspace);
    if !agent_runtime::pi::is_available(config.path.as_deref().or(settings.pi_path.as_deref())) {
        return EngineStatus { kind, ready: false, detail: "Pi RPC binary (`pi` / `makelar`) not found".into(), fix: None, asks: true };
    }
    let label = crate::engine::makelar::connection_label(makelar_data, workspace);
    if !agent_backends::keychain::is_key_available(&settings.provider, &settings) {
        return EngineStatus {
            kind,
            ready: false,
            detail: format!("No API key · {label}"),
            fix: Some(("Set Up…".into(), "engine_setup:makelar".into())),
            asks: true,
        };
    }
    EngineStatus { kind, ready: true, detail: format!("Pi RPC · {label}"), fix: None, asks: true }
}

/// Custom BYOA CLI: configured in Settings ▸ Custom CLI, `KORUPSI_CUSTOM_CLI`
/// or `~/.korupsi/custom-cli.json`.
pub fn custom(workspace: Option<&str>) -> EngineStatus {
    let kind = EngineKind::Custom;
    match crate::engine::runtime::load_custom_options(workspace.map(str::to_owned)) {
        Ok(opts) => EngineStatus {
            kind,
            ready: true,
            detail: format!("Custom CLI at {}", opts.binary.display()),
            fix: None,
            asks: false,
        },
        Err(detail) => EngineStatus { kind, ready: false, detail, fix: None, asks: false },
    }
}

/// Runs `cmd` for at most 5 seconds: (succeeded, stdout and stderr), None
/// when it couldn't start or took too long.
fn run_briefly(mut cmd: std::process::Command) -> Option<(bool, String)> {
    use std::io::Read;
    let mut child = cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().ok()? {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    child.stderr.take()?.read_to_string(&mut out).ok()?;
    Some((status.success(), out))
}

fn cache_file(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("engine-checks.json")
}

/// The checks as they last came out (`engine-checks.json` in the data
/// folder): the picker shows them when the panel opens, until each engine is
/// checked again.
pub fn load_cache(data_dir: &Path) -> Vec<EngineStatus> {
    let Some(v) = std::fs::read_to_string(cache_file(data_dir)).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
        return Vec::new();
    };
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let kind = EngineKind::from_id(c["id"].as_str()?)?;
            let fix = match (c["fixTitle"].as_str(), c["fixAction"].as_str()) {
                (Some(t), Some(a)) => Some((t.to_string(), a.to_string())),
                _ => None,
            };
            Some(EngineStatus {
                kind,
                ready: c["ready"].as_bool().unwrap_or(false),
                detail: c["detail"].as_str().unwrap_or_default().to_string(),
                fix,
                asks: c["asks"].as_bool().unwrap_or(true),
            })
        })
        .collect()
}

pub fn save_cache(data_dir: &Path, checks: &[EngineStatus]) {
    let v: Vec<serde_json::Value> = checks
        .iter()
        .map(|c| {
            serde_json::json!({
                "id": c.kind.id(), "ready": c.ready, "detail": c.detail, "asks": c.asks,
                "fixTitle": c.fix.as_ref().map(|f| &f.0), "fixAction": c.fix.as_ref().map(|f| &f.1),
            })
        })
        .collect();
    let _ = std::fs::create_dir_all(data_dir);
    if let Err(e) = std::fs::write(cache_file(data_dir), serde_json::to_string_pretty(&v).unwrap_or_default()) {
        eprintln!("makelar-code: can't save the engine checks: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::version_problem;

    #[test]
    fn engine_checks_come_back_from_the_cache() {
        use super::*;
        let dir = std::env::temp_dir().join(format!("makelar-engine-checks-{}", std::process::id()));
        let checks = vec![
            EngineStatus { kind: EngineKind::Codex, ready: true, detail: "codex 1.0".into(), fix: None, asks: true },
            EngineStatus { kind: EngineKind::Antigravity, ready: false, detail: "Not signed in".into(), fix: Some(("Sign In…".into(), "engine_sign_in:antigravity".into())), asks: false },
        ];
        save_cache(&dir, &checks);
        assert_eq!(load_cache(&dir), checks);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_must_be_within_the_manifest_range() {
        assert_eq!(version_problem("1.5.20", "1.5", Some("1.6")), None);
        assert_eq!(version_problem("1.6.3", "1.5", Some("1.6")), None);
        assert!(version_problem("1.4.9", "1.5", Some("1.6")).unwrap().contains("too old"));
        assert!(version_problem("1.7.0", "1.5", Some("1.6")).unwrap().contains("newer"));
        assert!(version_problem("unknown", "1.5", Some("1.6")).is_some());
    }
}
