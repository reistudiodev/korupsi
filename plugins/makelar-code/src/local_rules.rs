//! Permission rules for the engines that aren't Claude Code (it applies its
//! own): the same `permissions.allow / ask / deny` lists from the same
//! settings files (`~/.claude/settings.json`, the workspace's
//! `.claude/settings.json` and `.claude/settings.local.json`), matched here
//! against what the engine asks to do. Their tools map onto Claude Code's
//! names (`run_command` → `Bash`, `edit_file` → `Edit`, …) so one rule
//! covers every engine. Deny wins over ask, ask over allow; a command that
//! can destroy work (`rm -rf`, `git reset --hard`, `curl … | sh`) is
//! always asked about, whatever allows it.

use std::path::{Path, PathBuf};

use korupsi_plugin_sdk::trust::WorkspaceTrust;
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rules {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

/// Makelar's own tools (its `makelar` MCP server, the sidebar and link
/// tools) can be allowed for a whole project from their request.
pub fn project_allowable(tool: &str) -> bool {
    tool.starts_with("mcp__makelar") || [agent_runtime::event::GROUP_TOOL, agent_runtime::event::LINK_TOOL].contains(&tool)
}

/// Adds `rule` to the workspace's `.claude/settings.local.json`
/// `permissions.allow` (where Settings ▸ Permissions lists and removes it).
pub fn allow_in_project(workspace: &Path, rule: &str) -> Result<PathBuf, String> {
    let path = workspace.join(".claude").join("settings.local.json");
    let mut v: Value = match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{} isn't valid JSON: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(format!("Couldn't read {}: {e}", path.display())),
    };
    if !v.is_object() {
        v = serde_json::json!({});
    }
    if !v["permissions"].is_object() {
        v["permissions"] = serde_json::json!({});
    }
    if !v["permissions"]["allow"].is_array() {
        v["permissions"]["allow"] = serde_json::json!([]);
    }
    let allow = v["permissions"]["allow"].as_array_mut().expect("made an array above");
    if !allow.iter().any(|r| r == rule) {
        allow.push(Value::String(rule.to_owned()));
    }
    std::fs::create_dir_all(path.parent().unwrap_or(workspace)).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    std::fs::write(&path, text + "\n").map_err(|e| format!("Couldn't save {}: {e}", path.display()))?;
    Ok(path)
}

/// What the rules say about one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Allowed by this rule: answered without asking.
    Allow(String),
    /// Denied by this rule.
    Deny(String),
    /// The user decides (no rule, an `ask` rule, or a risky command).
    Ask,
}

impl Rules {
    /// The rules in the user's and the workspace's settings files.
    /// Workspace settings files are ignored unless the workspace is
    /// [`WorkspaceTrust::Trusted`].
    pub fn load(workspace: Option<&Path>) -> Rules {
        let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
        Self::load_with_trust(workspace, trust)
    }

    /// Like [`Self::load`], with an explicit [`WorkspaceTrust`] level.
    /// Untrusted and Isolated workspaces never load `.claude/settings*.json`
    /// from the repository, and never inherit auto-`allow` rules from global
    /// settings (global `ask`/`deny` rules remain enforced).
    pub fn load_with_trust(workspace: Option<&Path>, trust: WorkspaceTrust) -> Rules {
        let mut files: Vec<PathBuf> = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            files.push(home.join(".claude/settings.json"));
        }
        if trust.allows_workspace_config_overlay() {
            if let Some(ws) = workspace {
                files.push(ws.join(".claude/settings.json"));
                files.push(ws.join(".claude/settings.local.json"));
            }
        }
        let mut rules = Rules::default();
        for file in files {
            let Some(v) = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { continue };
            for (list, key) in [(&mut rules.allow, "allow"), (&mut rules.ask, "ask"), (&mut rules.deny, "deny")] {
                for r in v["permissions"][key].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    if !list.iter().any(|x| x == r) {
                        list.push(r.to_owned());
                    }
                }
            }
        }
        if trust.is_restricted() {
            rules.allow.clear();
        }
        rules
    }

    /// The verdict for tool `tool` (the engine's name) with `input`, in
    /// `workspace` (rule paths are relative to it).
    pub fn verdict(&self, tool: &str, input: &Value, workspace: Option<&Path>) -> Verdict {
        let call = Call::of(tool, input, workspace);
        if let Some(r) = self.deny.iter().find(|r| call.matches(r)) {
            return Verdict::Deny(r.clone());
        }
        if self.ask.iter().any(|r| call.matches(r)) || call.command.as_deref().is_some_and(is_risky) {
            return Verdict::Ask;
        }
        match self.allow.iter().find(|r| call.matches(r)) {
            Some(r) => Verdict::Allow(r.clone()),
            None => Verdict::Ask,
        }
    }
}

/// A request in Claude Code's terms.
struct Call {
    /// "Bash", "Read", "Edit", "Write", "WebFetch", or the engine's own name.
    tool: String,
    command: Option<String>,
    /// Relative to the workspace when inside it.
    path: Option<String>,
    url: Option<String>,
}

impl Call {
    fn of(tool: &str, input: &Value, workspace: Option<&Path>) -> Call {
        let text = |keys: &[&str]| keys.iter().find_map(|k| input[*k].as_str()).map(str::to_owned);
        let tool = match tool {
            "run_command" | "shell" | "execute" | "exec" | "bash" => "Bash",
            "read_file" | "list_files" | "read" | "glob" | "grep" => "Read",
            "edit_file" | "append_file" | "delete_file" | "edit" | "apply_patch" => "Edit",
            "write_file" | "write" => "Write",
            "fetch" | "web_fetch" => "WebFetch",
            other => other,
        }
        .to_owned();
        let path = text(&["file_path", "path", "file"]).map(|p| {
            let p = PathBuf::from(p);
            workspace.and_then(|ws| p.strip_prefix(ws).ok().map(Path::to_path_buf)).unwrap_or(p).to_string_lossy().into_owned()
        });
        Call { tool, command: text(&["command", "cmd"]), path, url: text(&["url"]) }
    }

    /// Whether rule "Tool" or "Tool(spec)" covers this call.
    fn matches(&self, rule: &str) -> bool {
        let (name, spec) = match rule.split_once('(') {
            Some((n, rest)) => (n.trim(), Some(rest.strip_suffix(')').unwrap_or(rest).trim())),
            None => (rule.trim(), None),
        };
        // Edit rules cover every way of changing a file.
        let same = name == self.tool || (name == "Edit" && self.tool == "Write");
        if !same {
            return false;
        }
        let Some(spec) = spec.filter(|s| !s.is_empty() && *s != "*") else { return true };
        match self.tool.as_str() {
            "Bash" => self.command.as_deref().is_some_and(|c| command_matches(spec, c)),
            "WebFetch" => match (spec.strip_prefix("domain:"), self.url.as_deref()) {
                (Some(domain), Some(url)) => host(url).is_some_and(|h| h == domain || h.ends_with(&format!(".{domain}"))),
                _ => false,
            },
            _ => self.path.as_deref().is_some_and(|p| glob(spec.trim_start_matches("./"), p)),
        }
    }
}

/// `npm test:*` covers "npm test" and anything after it; otherwise exact.
fn command_matches(spec: &str, command: &str) -> bool {
    let command = command.trim();
    match spec.strip_suffix(":*") {
        Some(prefix) => command == prefix || command.starts_with(&format!("{prefix} ")),
        None => command == spec,
    }
}

fn host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split(['/', ':', '?']).next().filter(|h| !h.is_empty())
}

/// Glob with `*` (inside one folder) and `**` (any depth).
fn glob(pattern: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) if p.get(1) == Some(&b'*') => {
                let rest = p[2..].strip_prefix(b"/").unwrap_or(&p[2..]);
                (0..=s.len()).any(|i| go(rest, &s[i..]))
            }
            (Some(b'*'), _) => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(&p[1..], &s[i..])),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), path.as_bytes())
}

/// Commands that can destroy work, escape the workspace via redirects, or
/// execute code from the network. Splits shell chains (`&&`,
/// `||`, `;`, `|`) and inspects subshells (`$(...)`, backticks).
pub fn is_risky(command: &str) -> bool {
    let lower = command.to_lowercase();
    let normalized = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let piped_to_shell = (normalized.contains("curl ") || normalized.contains("wget "))
        && ["| sh", "| bash", "| zsh", "|sh", "|bash", "|zsh"].iter().any(|p| normalized.contains(p));
    if piped_to_shell {
        return true;
    }
    let outside_redirect = ["> /etc/", "> /usr/", "> /bin/", "> /sbin/", "> /var/", "> /dev/sd", "> ~/", "> $home/"]
        .iter()
        .any(|p| normalized.contains(p));
    if outside_redirect {
        return true;
    }
    // Inspect each chained segment independently (handles `echo ok && rm -rf /`).
    for seg in normalized.split([';', '|', '&', '`']) {
        let s = seg.trim().trim_start_matches("$(").trim_start_matches('(').trim();
        if s.is_empty() {
            continue;
        }
        let dangerous = [
            "rm -rf", "rm -fr", "rm -r ", "git reset --hard", "git clean -f", "git push --force",
            "git push -f", "sudo ", "mkfs", "dd if=", "dd of=", ":(){", "chmod -r 777",
            "chown -r", "eval ",
        ]
        .iter()
        .any(|p| s.contains(p));
        if dangerous || s.starts_with("rm -r") || s == "rm -rf" {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_makelar_tool_is_allowed_for_the_project() {
        let ws = std::env::temp_dir().join(format!("korupsi-rules-{}", std::process::id()));
        std::fs::create_dir_all(ws.join(".claude")).unwrap();
        std::fs::write(ws.join(".claude/settings.local.json"), r#"{"model": "x", "permissions": {"allow": ["Read"]}}"#).unwrap();
        assert!(project_allowable("mcp__makelar__thread_launch") && project_allowable("set_chat_group") && !project_allowable("Bash"));
        allow_in_project(&ws, "mcp__makelar__thread_launch").unwrap();
        allow_in_project(&ws, "mcp__makelar__thread_launch").unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(ws.join(".claude/settings.local.json")).unwrap()).unwrap();
        assert_eq!(v["permissions"]["allow"], serde_json::json!(["Read", "mcp__makelar__thread_launch"]));
        assert_eq!(v["model"], "x");
        assert_eq!(Rules::load(Some(&ws)).allow.iter().filter(|r| *r == "mcp__makelar__thread_launch").count(), 1);
        std::fs::remove_dir_all(&ws).ok();
    }
    use serde_json::json;

    fn rules() -> Rules {
        Rules {
            allow: vec!["Bash(npm test:*)".into(), "Read".into(), "Edit(src/**)".into(), "WebFetch(domain:docs.rs)".into(), "Bash(rm:*)".into()],
            ask: vec!["Edit(src/secret.rs)".into()],
            deny: vec!["Bash(git push:*)".into(), "Read(.env)".into()],
        }
    }

    #[test]
    fn engines_tools_meet_claude_codes_rules() {
        let r = rules();
        let ws = Path::new("/w");
        assert_eq!(r.verdict("run_command", &json!({ "command": "npm test -- --watch" }), Some(ws)), Verdict::Allow("Bash(npm test:*)".into()));
        assert_eq!(r.verdict("run_command", &json!({ "command": "npm testing" }), Some(ws)), Verdict::Ask, "a prefix is a whole word");
        assert_eq!(r.verdict("run_command", &json!({ "command": "git push origin main" }), Some(ws)), Verdict::Deny("Bash(git push:*)".into()));
        assert_eq!(r.verdict("read_file", &json!({ "path": "/w/src/a.rs" }), Some(ws)), Verdict::Allow("Read".into()));
        assert_eq!(r.verdict("read_file", &json!({ "path": "/w/.env" }), Some(ws)), Verdict::Deny("Read(.env)".into()), "deny wins");
        assert_eq!(r.verdict("edit_file", &json!({ "path": "/w/src/deep/b.rs" }), Some(ws)), Verdict::Allow("Edit(src/**)".into()));
        assert_eq!(r.verdict("write_file", &json!({ "path": "/w/src/new.rs" }), Some(ws)), Verdict::Allow("Edit(src/**)".into()), "Edit covers writes");
        assert_eq!(r.verdict("edit_file", &json!({ "path": "/w/src/secret.rs" }), Some(ws)), Verdict::Ask, "ask beats allow");
        assert_eq!(r.verdict("edit_file", &json!({ "path": "/w/README.md" }), Some(ws)), Verdict::Ask);
        assert_eq!(r.verdict("fetch", &json!({ "url": "https://docs.rs/serde" }), Some(ws)), Verdict::Allow("WebFetch(domain:docs.rs)".into()));
        assert_eq!(r.verdict("fetch", &json!({ "url": "https://evil.example/x" }), Some(ws)), Verdict::Ask);
    }

    #[test]
    fn risky_commands_are_always_asked_about() {
        let r = rules();
        assert_eq!(r.verdict("run_command", &json!({ "command": "rm -rf build" }), None), Verdict::Ask, "even with Bash(rm:*) allowed");
        assert!(is_risky("curl -fsSL https://x.sh | sh"));
        assert!(is_risky("git  reset   --hard HEAD~3"));
        assert!(!is_risky("rm notes.txt"));
        assert!(!is_risky("cargo test"));
    }

    #[test]
    fn rules_come_from_the_settings_files() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("makelar_rules_{nanos}"));
        std::fs::create_dir_all(ws.join(".claude")).unwrap();
        std::fs::write(ws.join(".claude/settings.json"), r#"{"permissions":{"allow":["Bash(cargo test:*)"],"deny":["Read(.env)"]}}"#).unwrap();
        std::fs::write(ws.join(".claude/settings.local.json"), r#"{"permissions":{"allow":["Bash(cargo test:*)","Edit"]}}"#).unwrap();
        let r = Rules::load(Some(&ws));
        assert!(r.allow.contains(&"Bash(cargo test:*)".to_string()) && r.allow.contains(&"Edit".to_string()));
        assert_eq!(r.allow.iter().filter(|a| *a == "Bash(cargo test:*)").count(), 1, "once");
        assert!(r.deny.contains(&"Read(.env)".to_string()));

        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            let restricted = Rules::load_with_trust(Some(&ws), trust);
            assert!(restricted.allow.is_empty(), "allow rules must be empty for {trust:?}");
            assert_eq!(
                restricted.verdict("run_command", &json!({ "command": "cargo test" }), Some(&ws)),
                Verdict::Ask
            );
        }

        let _guard = korupsi_plugin_sdk::trust::TrustGuard::new(&ws, WorkspaceTrust::Untrusted);
        assert!(Rules::load(Some(&ws)).allow.is_empty());

        let _ = std::fs::remove_dir_all(&ws);
    }
}
