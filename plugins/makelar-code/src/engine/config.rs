//! Each engine's own launch settings, as Claude Code has them
//! (`makelarCode.claude.path`, `.customFlags`, `.environmentVariables`):
//! `makelarCode.<engine>.<key>` in the same settings files, flat or nested,
//! the workspace's beating the user's. `<engine>` is `codex`, `api`, `pi`,
//! `custom`, or `acp.<preset>` (`acp.gemini`, `acp.copilot`…).
//!
//! | key                    | engines           | what                                    |
//! |------------------------|-------------------|-----------------------------------------|
//! | `enabled`              | all               | `false` leaves it out of the picker     |
//! | `path`                 | codex, pi, custom, acp | the binary, instead of finding it  |
//! | `customFlags`          | codex, custom, acp | added to its command line              |
//! | `environmentVariables` | codex, custom, acp | `{ "NAME": "value" }`                  |
//! | `homePath`             | claude, codex, acp.opencode, acp.cursor | another account's folder (`home_var`) |
//! | `protocol`             | custom            | `"plain"` or `"stream-json"`            |
//! | `connection`           | api               | a Makelar connection, not the one in use |
//! | `model`                | api, pi           | instead of the connection's model       |
//!
//! And what each CLI takes at start, the same pages as Claude Code's
//! (`OPTION_KEYS`, turned into flags by `launch_flags`): `startMode`,
//! `appServer` (Codex: `codex app-server` instead of `exec`),
//! `reasoningEffort`, `reasoningSummary`, `networkAccess`, `sandbox`,
//! `includeDirectories`, `assistedApproval`, `contextTier`, `maxCredits`,
//! `thinking`, `tools`, `excludeTools`, `temperature`, `maxTokens`,
//! `outputStyle`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;

use serde_json::Value;

use crate::agent::kind::EngineKind;
use crate::settings::{candidate_paths, makelar_root_key, parse_env, parse_flags, write_makelar_key};

#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    pub enabled: bool,
    pub path: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub home: Option<String>,
    pub protocol: Option<String>,
    pub connection: Option<String>,
    pub model: Option<String>,
    /// `OPTION_KEYS` that are set (strings, booleans or numbers).
    pub options: BTreeMap<String, Value>,
}

/// The per-engine options beyond launching it, as Settings shows them.
pub const OPTION_KEYS: &[&str] = &[
    "startMode",
    "appServer",
    "reasoningEffort",
    "reasoningSummary",
    "networkAccess",
    "sandbox",
    "includeDirectories",
    "assistedApproval",
    "contextTier",
    "maxCredits",
    "thinking",
    "tools",
    "excludeTools",
    "temperature",
    "maxTokens",
    "outputStyle",
];

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig { enabled: true, path: None, args: Vec::new(), env: Vec::new(), home: None, protocol: None, connection: None, model: None, options: BTreeMap::new() }
    }
}

/// The settings' name for `kind`: its id, `acp.<preset>` for an ACP CLI.
/// Claude Code's are its own keys (`makelarCode.claude.path`…).
pub fn key(kind: EngineKind) -> Option<String> {
    match kind {
        EngineKind::Acp(_) => kind.acp_preset().map(|p| format!("acp.{}", p.id)),
        _ => Some(kind.id()),
    }
}

/// `makelarCode.<engine>.<field>`: flat, or nested one level at a time.
fn field<'a>(value: &'a Value, engine: &str, name: &str) -> Option<&'a Value> {
    let full = format!("{engine}.{name}");
    if let Some(v) = makelar_root_key(value, &full) {
        return Some(v);
    }
    // `"makelarCode.acp.gemini": {…}`, `"makelarCode": { "acp": { "gemini": {…} } }`…
    let parts: Vec<&str> = full.split('.').collect();
    (1..parts.len()).find_map(|split| {
        let head = parts[..split].join(".");
        let mut node = makelar_root_key(value, &head)?;
        for part in &parts[split..] {
            node = node.get(part)?;
        }
        Some(node)
    })
}

fn text(v: Option<&Value>) -> Option<Option<String>> {
    v.map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
}

impl EngineConfig {
    fn apply(&mut self, value: &Value, engine: &str, env: &mut HashMap<String, String>) {
        let get = |name: &str| field(value, engine, name);
        if let Some(on) = get("enabled").and_then(Value::as_bool) {
            self.enabled = on;
        }
        // An empty string clears what a lower file set.
        for (name, slot) in [("path", &mut self.path), ("homePath", &mut self.home), ("protocol", &mut self.protocol), ("connection", &mut self.connection), ("model", &mut self.model)] {
            if let Some(v) = text(get(name)) {
                *slot = v;
            }
        }
        if let Some(flags) = get("customFlags") {
            let mut list = Vec::new();
            parse_flags(flags, &mut list);
            self.args = list;
        }
        if let Some(vars) = get("environmentVariables") {
            parse_env(vars, env);
        }
        for key in OPTION_KEYS {
            match get(key) {
                None => {}
                Some(Value::Null) => {
                    self.options.remove(*key);
                }
                Some(Value::String(t)) if t.trim().is_empty() => {
                    self.options.remove(*key);
                }
                Some(v) => {
                    self.options.insert(key.to_string(), v.clone());
                }
            }
        }
    }

    /// An option as text ("" when unset).
    pub fn opt(&self, key: &str) -> String {
        match self.options.get(key) {
            Some(Value::String(t)) => t.trim().to_string(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        }
    }

    /// An on/off option.
    pub fn flag(&self, key: &str) -> bool {
        match self.options.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(t)) => matches!(t.as_str(), "true" | "on"),
            _ => false,
        }
    }

    /// Codex's sandbox for new conversations (`startMode`), if set.
    pub fn codex_sandbox(&self) -> Option<&'static str> {
        match self.opt("startMode").as_str() {
            "read-only" => Some("read-only"),
            "workspace-write" => Some("workspace-write"),
            "danger-full-access" => Some("danger-full-access"),
            _ => None,
        }
    }

    /// `kind`'s settings, from every settings file there is.
    pub fn load(kind: EngineKind, workspace: Option<&str>) -> Self {
        let mut config = EngineConfig::default();
        let Some(engine) = key(kind) else { return config };
        let mut env = HashMap::new();
        for value in crate::settings::setting_values(workspace) {
            config.apply(&value, &engine, &mut env);
        }
        config.env = env.into_iter().collect();
        config.env.sort();
        config
    }

    /// Every configurable engine's settings, reading each file once.
    pub fn load_all(workspace: Option<&str>) -> Vec<(EngineKind, EngineConfig)> {
        let files: Vec<Value> = crate::settings::setting_values(workspace);
        EngineKind::all()
            .into_iter()
            .filter_map(|kind| {
                let engine = key(kind)?;
                let mut config = EngineConfig::default();
                let mut env = HashMap::new();
                for value in &files {
                    config.apply(value, &engine, &mut env);
                }
                config.env = env.into_iter().collect();
                config.env.sort();
                Some((kind, config))
            })
            .collect()
    }

    /// The binary set here, when it exists.
    pub fn binary(&self) -> Option<PathBuf> {
        self.path.as_deref().map(PathBuf::from)
    }

    /// The environment to start `kind` with: its account folder variable
    /// (`home_var`) from `homePath`, unless the variables set it themselves.
    pub fn launch_env(&self, kind: EngineKind) -> Vec<(String, String)> {
        // A value may be a 1Password reference (`op://…`).
        let mut env: Vec<(String, String)> = self.env.iter().map(|(k, v)| (k.clone(), korupsi_vault::resolve_op(v))).collect();
        if let (Some(home), Some(var)) = (&self.home, home_var(kind)) {
            if !env.iter().any(|(k, _)| k == var) {
                env.push((var.into(), expand_home(home)));
            }
        }
        env
    }
}

/// The variable that points `kind`'s CLI at another account's folder,
/// when it has one: what `homePath` sets.
pub fn home_var(kind: EngineKind) -> Option<&'static str> {
    match kind {
        EngineKind::Claude => Some("CLAUDE_CONFIG_DIR"),
        EngineKind::Codex => Some("CODEX_HOME"),
        EngineKind::Acp(_) => match kind.acp_preset().map(|p| p.id) {
            Some("opencode") => Some("OPENCODE_CONFIG_DIR"),
            Some("cursor") => Some("CURSOR_CONFIG_DIR"),
            _ => None,
        },
        _ => None,
    }
}

/// What `kind`'s settings add to its command line, before the user's own
/// flags: the options Settings shows for that CLI, in its own syntax.
/// `rules` (Claude Code's permission rules) go to Copilot, which enforces
/// them itself.
pub fn launch_flags(kind: EngineKind, c: &EngineConfig, rules: &crate::local_rules::Rules) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let list = |key: &str| c.opt(key).split([',', ' ']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect::<Vec<_>>();
    match kind {
        EngineKind::Codex => {
            for (key, toml) in [("reasoningEffort", "model_reasoning_effort"), ("reasoningSummary", "model_reasoning_summary")] {
                let v = c.opt(key);
                if !v.is_empty() && v != "default" {
                    out.extend(["-c".into(), format!("{toml}=\"{v}\"")]);
                }
            }
            if c.flag("networkAccess") {
                out.extend(["-c".into(), "sandbox_workspace_write.network_access=true".into()]);
            }
        }
        EngineKind::Acp(_) => match kind.acp_preset().map(|p| p.id) {
            Some("gemini") => {
                let mode = c.opt("startMode");
                if matches!(mode.as_str(), "auto_edit" | "plan" | "yolo") {
                    out.extend(["--approval-mode".into(), mode]);
                }
                if c.flag("sandbox") {
                    out.push("--sandbox".into());
                }
                let dirs = list("includeDirectories");
                if !dirs.is_empty() {
                    out.extend(["--include-directories".into(), dirs.join(",")]);
                }
            }
            Some("copilot") => {
                match c.opt("startMode").as_str() {
                    "plan" => out.push("--plan".into()),
                    "autopilot" => out.push("--autopilot".into()),
                    "allow-all" => out.push("--allow-all".into()),
                    _ => {}
                }
                let effort = c.opt("reasoningEffort");
                if !effort.is_empty() && effort != "default" {
                    out.extend(["--reasoning-effort".into(), effort]);
                }
                if c.opt("contextTier") == "long_context" {
                    out.extend(["--context".into(), "long_context".into()]);
                }
                let credits = c.opt("maxCredits");
                if credits.parse::<f64>().is_ok_and(|n| n > 0.0) {
                    out.extend(["--max-ai-credits".into(), credits]);
                }
                if c.flag("assistedApproval") {
                    out.push("--assisted-approval".into());
                }
                for dir in list("includeDirectories") {
                    out.extend(["--add-dir".into(), dir]);
                }
                for (flag, rules) in [("--allow-tool", &rules.allow), ("--deny-tool", &rules.deny)] {
                    for rule in rules.iter().filter_map(|r| copilot_rule(r)) {
                        out.extend([flag.to_string(), rule]);
                    }
                }
            }
            _ => {}
        },
        EngineKind::Pi => {
            for (key, flag) in [("tools", "--tools"), ("excludeTools", "--exclude-tools")] {
                let tools = list(key);
                if !tools.is_empty() {
                    out.extend([flag.to_string(), tools.join(",")]);
                }
            }
        }
        _ => {}
    }
    out
}

/// A Claude Code rule in Copilot's syntax: `Bash(npm test:*)` →
/// `shell(npm test:*)`, `Edit(src/**)` → `write(src/**)`; None for the
/// tools Copilot names differently.
pub fn copilot_rule(rule: &str) -> Option<String> {
    let (tool, arg) = match rule.split_once('(') {
        Some((t, rest)) => (t.trim(), Some(rest.strip_suffix(')')?)),
        None => (rule.trim(), None),
    };
    let name = match tool {
        "Bash" => "shell",
        "Edit" | "Write" | "MultiEdit" => "write",
        _ => return None,
    };
    Some(match arg {
        Some(a) if !a.is_empty() => format!("{name}({a})"),
        _ => name.to_string(),
    })
}

/// Output styles every engine can take: the built-in ones, then the
/// `.claude/output-styles/*.md` files (the user's, then the project's), as
/// (name, label).
pub fn output_styles(workspace: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = BUILT_IN_STYLES.iter().map(|(n, l, _)| (n.to_string(), l.to_string())).collect();
    for (dir, scope) in style_dirs(workspace) {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().to_str()?.strip_suffix(".md").map(String::from)).collect();
        names.sort();
        for name in names {
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name.clone(), format!("{name} ({scope})")));
            }
        }
    }
    out
}

/// The instructions a style sends, None for the default (nothing to add).
pub fn style_prompt(workspace: Option<&str>, name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name == "default" {
        return None;
    }
    if let Some((_, _, text)) = BUILT_IN_STYLES.iter().find(|(n, _, _)| *n == name) {
        return Some(text.to_string());
    }
    style_dirs(workspace).into_iter().rev().find_map(|(dir, _)| {
        let text = fs::read_to_string(dir.join(format!("{name}.md"))).ok()?;
        // The body, without the front matter.
        let body = match text.strip_prefix("---") {
            Some(rest) => rest.split_once("\n---").map_or(text.as_str(), |(_, b)| b),
            None => text.as_str(),
        };
        Some(body.trim().to_string()).filter(|b| !b.is_empty())
    })
}

const BUILT_IN_STYLES: &[(&str, &str, &str)] = &[
    ("default", "Default", ""),
    ("explanatory", "Explanatory", "Explain your reasoning as you work: before and after changes, add short insights about the choices you made and the codebase's patterns, so the user learns how it fits together."),
    ("learning", "Learning", "Work as a teacher: explain what you do and why, and leave small, clearly marked parts of the code (marked TODO(human)) for the user to write themselves, telling them what to do."),
];

fn style_dirs(workspace: Option<&str>) -> Vec<(PathBuf, &'static str)> {
    let mut dirs = Vec::new();
    if let Some(home) = korupsi_plugin_sdk::home_dir() {
        dirs.push((home.join(".claude/output-styles"), "User"));
    }
    if let Some(ws) = workspace {
        dirs.push((PathBuf::from(ws).join(".claude/output-styles"), "Project"));
    }
    dirs
}

/// `~/x` as a full path.
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), korupsi_plugin_sdk::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => path.to_string(),
    }
}

/// Saves `makelarCode.<engine>.<name>`; `Value::Null` for an empty field
/// so a lower file's value doesn't come back.
pub fn write(kind: EngineKind, workspace: Option<&str>, name: &str, value: Value) -> Result<PathBuf, String> {
    let engine = key(kind).ok_or("This engine's settings live elsewhere.")?;
    if value.is_null() {
        // Nothing to clear: no file sets it.
        let set = candidate_paths(workspace)
            .iter()
            .filter_map(|p| fs::read_to_string(p).ok())
            .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
            .any(|v| field(&v, &engine, name).is_some());
        if !set {
            return Ok(PathBuf::new());
        }
    }
    write_makelar_key(workspace, &format!("{engine}.{name}"), &value)
}

/// `"--profile work -c 'a=b c'"` as arguments: whitespace splits, quotes keep.
pub fn split_args(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            (None, c) => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

/// Arguments as one line the field shows (and `split_args` reads back).
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|a| match a {
            a if !a.contains('\'') && (a.is_empty() || a.contains(|c: char| c.is_whitespace() || c == '"')) => format!("'{a}'"),
            a if a.contains(|c: char| c.is_whitespace() || c == '\'') => format!("\"{a}\""),
            a => a.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `"A=1; B=two words"` as variables (`;` or new lines between them).
pub fn parse_env_line(line: &str) -> Result<Vec<(String, String)>, String> {
    line.split([';', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').ok_or_else(|| format!("“{pair}” needs NAME=value."))?;
            let k = k.trim();
            if k.is_empty() || k.contains(char::is_whitespace) {
                return Err(format!("“{k}” isn't a variable name."));
            }
            Ok((k.to_string(), v.trim().to_string()))
        })
        .collect()
}

/// Variables as one line, `parse_env_line`'s form.
pub fn join_env(env: &[(String, String)]) -> String {
    env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(kind: EngineKind, files: &[Value]) -> EngineConfig {
        let mut c = EngineConfig::default();
        let mut env = HashMap::new();
        for f in files {
            c.apply(f, &key(kind).unwrap(), &mut env);
        }
        c.env = env.into_iter().collect();
        c.env.sort();
        c
    }

    #[test]
    fn flat_and_nested_keys_are_read() {
        let gemini = EngineKind::from_id("acp:gemini").unwrap();
        let flat = json!({ "makelarCode.acp.gemini.path": "/opt/gemini", "makelarCode.acp.gemini.customFlags": ["--yolo"] });
        let nested = json!({ "makelarCode": { "acp": { "gemini": { "environmentVariables": { "GEMINI_API_KEY": "k" }, "enabled": false } } } });
        let c = config(gemini, &[flat, nested]);
        assert_eq!(c.path.as_deref(), Some("/opt/gemini"));
        assert_eq!(c.args, ["--yolo"]);
        assert_eq!(c.env, [("GEMINI_API_KEY".to_string(), "k".to_string())]);
        assert!(!c.enabled);
    }

    #[test]
    fn a_later_file_wins_and_an_empty_string_clears() {
        let user = json!({ "makelarCode.codex.path": "/a/codex", "makelarCode.codex.homePath": "/h" });
        let workspace = json!({ "makelarCode.codex": { "path": "" } });
        let c = config(EngineKind::Codex, &[user, workspace]);
        assert_eq!(c.path, None);
        assert_eq!(c.launch_env(EngineKind::Codex), [("CODEX_HOME".to_string(), "/h".to_string())]);
        assert_eq!(c.launch_env(EngineKind::Claude), [("CLAUDE_CONFIG_DIR".to_string(), "/h".to_string())]);
        assert!(c.launch_env(EngineKind::Api).is_empty());
    }

    #[test]
    fn options_become_each_clis_flags() {
        let rules = crate::local_rules::Rules { allow: vec!["Bash(npm test:*)".into(), "Read".into()], ask: vec![], deny: vec!["Edit(.env)".into()] };
        let codex = config(EngineKind::Codex, &[json!({ "makelarCode.codex": { "reasoningEffort": "high", "networkAccess": true, "startMode": "read-only" } })]);
        assert_eq!(launch_flags(EngineKind::Codex, &codex, &rules), ["-c", "model_reasoning_effort=\"high\"", "-c", "sandbox_workspace_write.network_access=true"]);
        assert_eq!(codex.codex_sandbox(), Some("read-only"));

        let gemini = EngineKind::from_id("acp:gemini").unwrap();
        let c = config(gemini, &[json!({ "makelarCode.acp.gemini.startMode": "auto_edit", "makelarCode.acp.gemini.includeDirectories": "../a, ../b" })]);
        assert_eq!(launch_flags(gemini, &c, &rules), ["--approval-mode", "auto_edit", "--include-directories", "../a,../b"]);

        let copilot = EngineKind::from_id("acp:copilot").unwrap();
        let c = config(copilot, &[json!({ "makelarCode.acp.copilot": { "startMode": "plan", "reasoningEffort": "high", "maxCredits": "5" } })]);
        assert_eq!(
            launch_flags(copilot, &c, &rules),
            ["--plan", "--reasoning-effort", "high", "--max-ai-credits", "5", "--allow-tool", "shell(npm test:*)", "--deny-tool", "write(.env)"]
        );

        let pi = config(EngineKind::Pi, &[json!({ "makelarCode.pi.excludeTools": "bash" })]);
        assert_eq!(launch_flags(EngineKind::Pi, &pi, &rules), ["--exclude-tools", "bash"]);
        // An empty value clears what a lower file set.
        let cleared = config(EngineKind::Codex, &[json!({ "makelarCode.codex.reasoningEffort": "high" }), json!({ "makelarCode.codex.reasoningEffort": "" })]);
        assert!(launch_flags(EngineKind::Codex, &cleared, &rules).is_empty());
    }

    #[test]
    fn styles_are_built_in_or_files() {
        assert!(style_prompt(None, "default").is_none());
        assert!(style_prompt(None, "explanatory").unwrap().contains("insights"));
        let ws = std::env::temp_dir().join(format!("mk-styles-{}", std::process::id()));
        std::fs::create_dir_all(ws.join(".claude/output-styles")).unwrap();
        std::fs::write(ws.join(".claude/output-styles/terse.md"), "---\nname: Terse\n---\n\nOne line answers.\n").unwrap();
        let ws = ws.to_str().unwrap();
        assert!(output_styles(Some(ws)).iter().any(|(n, l)| n == "terse" && l == "terse (Project)"));
        assert_eq!(style_prompt(Some(ws), "terse").as_deref(), Some("One line answers."));
    }

    #[test]
    fn every_engine_has_a_key() {
        assert_eq!(key(EngineKind::Claude).as_deref(), Some("claude"), "Claude Code's own keys");
        assert_eq!(key(EngineKind::from_id("acp:copilot").unwrap()).as_deref(), Some("acp.copilot"));
    }

    #[test]
    fn args_and_env_round_trip_through_one_line() {
        let args = split_args(r#"--profile work -c 'model_reasoning_effort="high"' "a b""#);
        assert_eq!(args, ["--profile", "work", "-c", r#"model_reasoning_effort="high""#, "a b"]);
        assert_eq!(split_args(&join_args(&args)), args);
        let env = parse_env_line("A=1; B = two words\nC=").unwrap();
        assert_eq!(env, [("A".into(), "1".into()), ("B".into(), "two words".into()), ("C".into(), String::new())]);
        assert_eq!(parse_env_line(&join_env(&env)).unwrap(), env);
        assert!(parse_env_line("nope").is_err());
    }
}
