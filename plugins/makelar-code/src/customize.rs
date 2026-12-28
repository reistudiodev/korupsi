//! The Customize screen's data: plugins and marketplaces, skills, hooks,
//! memory, agents and output styles, as Claude Code reports them.
//!
//! Read from the session (`get_skills_dialog`, `get_hooks_listing`,
//! `get_memory_dialog`, `initialize`) or from `claude plugin … --json`;
//! changed with the subcommands the extension uses (`edit-skill-overrides`,
//! `edit-hook`, `edit-memory-settings`), `claude plugin`, or files Claude
//! Code reads (agents, output styles). Shapes checked against Claude Code
//! 2.1.310.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// The screen's sections, in order.
pub const SECTIONS: &[(&str, &str)] = &[
    ("plugins", "Plugins"),
    ("skills", "Skills"),
    ("hooks", "Hooks"),
    ("memory", "Memory"),
    ("agents", "Agents"),
    ("styles", "Output Style"),
];

/// Where a plugin is installed, or a hook saved.
pub const PLUGIN_SCOPES: &[(&str, &str)] = &[("user", "All projects"), ("project", "This project, shared"), ("local", "This project, only me")];
pub const HOOK_SOURCES: &[(&str, &str)] = &[
    ("localSettings", "This project, only me"),
    ("projectSettings", "This project, shared"),
    ("userSettings", "All projects"),
];

/// A skill's states, as the extension words them.
pub const SKILL_STATES: &[(&str, &str, &str)] = &[
    ("on", "On", "Listed for Claude, and yours to invoke"),
    ("name-only", "Name only", "Listed for Claude by name only, without its description"),
    ("user-invocable-only", "User only", "Yours to invoke; Claude doesn't see it"),
    ("off", "Off", "Hidden from Claude and from the command list"),
];

// ── Plugins ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct InstalledPlugin {
    /// "name@marketplace".
    pub id: String,
    pub version: String,
    pub scope: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvailablePlugin {
    pub id: String,
    pub name: String,
    pub description: String,
    pub marketplace: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Marketplace {
    pub name: String,
    /// "github: owner/repo", a URL or a path.
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plugins {
    pub installed: Vec<InstalledPlugin>,
    pub available: Vec<AvailablePlugin>,
    pub marketplaces: Vec<Marketplace>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// `claude plugin list --json --available`.
pub fn parse_plugins(list: &Value) -> (Vec<InstalledPlugin>, Vec<AvailablePlugin>) {
    let installed = list["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["id"].is_string())
        .map(|p| InstalledPlugin {
            id: text(&p["id"]),
            version: text(&p["version"]),
            scope: p["scope"].as_str().unwrap_or("user").to_string(),
            enabled: p["enabled"].as_bool().unwrap_or(true),
        })
        .collect();
    let available = list["available"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["pluginId"].is_string())
        .map(|p| AvailablePlugin {
            id: text(&p["pluginId"]),
            name: text(&p["name"]),
            description: text(&p["description"]),
            marketplace: text(&p["marketplaceName"]),
            version: text(&p["version"]),
        })
        .collect();
    (installed, available)
}

/// `claude plugin marketplace list --json`.
pub fn parse_marketplaces(list: &Value) -> Vec<Marketplace> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["name"].is_string())
        .map(|m| {
            let source = match (m["source"].as_str(), m["repo"].as_str(), m["url"].as_str(), m["path"].as_str()) {
                (_, Some(repo), _, _) => format!("GitHub: {repo}"),
                (_, _, Some(url), _) => url.to_string(),
                (_, _, _, Some(path)) => path.to_string(),
                (Some(kind), ..) => kind.to_string(),
                _ => String::new(),
            };
            Marketplace { name: text(&m["name"]), source }
        })
        .collect()
}

/// Available plugins matching `query` (name, then description), not yet
/// installed; at most `limit`.
pub fn search_plugins<'a>(plugins: &'a Plugins, query: &str, limit: usize) -> Vec<&'a AvailablePlugin> {
    let q = query.trim().to_lowercase();
    let installed = |p: &AvailablePlugin| plugins.installed.iter().any(|i| i.id == p.id);
    let mut by_name: Vec<&AvailablePlugin> = Vec::new();
    let mut by_text: Vec<&AvailablePlugin> = Vec::new();
    for p in plugins.available.iter().filter(|p| !installed(p)) {
        if q.is_empty() || p.name.to_lowercase().contains(&q) {
            by_name.push(p);
        } else if p.description.to_lowercase().contains(&q) {
            by_text.push(p);
        }
    }
    by_name.into_iter().chain(by_text).take(limit).collect()
}

/// `claude plugin …` arguments for an action on a plugin.
pub fn plugin_args(verb: &str, id: &str, scope: &str) -> Result<Vec<String>, String> {
    if !matches!(verb, "install" | "uninstall" | "enable" | "disable" | "update") {
        return Err(format!("Unknown plugin action “{verb}”."));
    }
    if id.trim().is_empty() {
        return Err("No plugin named.".into());
    }
    if !PLUGIN_SCOPES.iter().any(|(s, _)| *s == scope) {
        return Err(format!("Plugins can't be installed in “{scope}”."));
    }
    Ok(["plugin", verb, id.trim(), "--scope", scope, "--json"].map(String::from).to_vec())
}

// ── Skills ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
    pub name: String,
    pub display_name: String,
    pub description: String,
    /// "user", "project", "plugin", "claude.ai sync"…
    pub source: String,
    pub state: String,
    pub tokens: u64,
    /// Why the state can't be changed here ("plugin", "author", "policy"…).
    pub locked_by: Option<String>,
    /// Sent back with a state change, as received.
    pub handles: Value,
}

impl Skill {
    pub fn lock_reason(&self) -> Option<&'static str> {
        Some(match self.locked_by.as_deref()? {
            "plugin" => "Managed with its plugin",
            "author" => "Set in the skill's own file",
            "reserved-name" => "Rename the skill's folder or file to configure it",
            _ => "Set by a higher-priority configuration",
        })
    }
}

/// The session's answer to `get_skills_dialog`.
pub fn parse_skills(response: &Value) -> Vec<Skill> {
    response["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["name"].is_string())
        .map(|s| Skill {
            name: text(&s["name"]),
            display_name: s["display_name"].as_str().or_else(|| s["name"].as_str()).unwrap_or_default().to_string(),
            description: text(&s["description"]),
            source: text(&s["source"]),
            state: s["state"].as_str().unwrap_or("on").to_string(),
            tokens: s["tokens"].as_u64().unwrap_or(0),
            locked_by: s["locked_by"].as_str().map(str::to_string),
            handles: s["handles"].clone(),
        })
        .collect()
}

/// `edit-skill-overrides` input.
pub fn skill_state_request(skill: &Skill, state: &str) -> Result<Value, String> {
    if !SKILL_STATES.iter().any(|(s, ..)| *s == state) {
        return Err(format!("Unknown skill state “{state}”."));
    }
    if let Some(reason) = skill.lock_reason() {
        return Err(format!("{}: {reason}.", skill.display_name));
    }
    let mut input = json!({ "name": skill.name, "state": state });
    if skill.handles.is_object() {
        input["handles"] = skill.handles.clone();
    }
    Ok(input)
}

// ── Hooks ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Hook {
    pub event: String,
    pub matcher: String,
    pub source: String,
    pub source_label: String,
    pub kind: String,
    pub text: String,
    /// `{matcher, config}` when the panel can change it.
    pub editable: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hooks {
    pub hooks: Vec<Hook>,
    /// Every hook event: (name, what it's for, takes a matcher).
    pub events: Vec<(String, String, bool)>,
    /// Why hooks can't be changed here, if they can't.
    pub locked: Option<String>,
}

/// The session's answer to `get_hooks_listing`.
pub fn parse_hooks(response: &Value) -> Hooks {
    let hooks = response["hooks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| Hook {
            event: text(&h["event"]),
            matcher: text(&h["matcher"]),
            source: text(&h["source"]),
            source_label: h["sourceLabel"].as_str().or_else(|| h["source"].as_str()).unwrap_or_default().to_string(),
            kind: h["type"].as_str().unwrap_or("command").to_string(),
            text: h["displayText"].as_str().or_else(|| h["commandText"].as_str()).unwrap_or_default().to_string(),
            editable: h["editable"].is_object().then(|| h["editable"].clone()),
        })
        .collect();
    let catalog = response["eventCatalog"].as_array().or_else(|| response["events"].as_array());
    let events = catalog
        .into_iter()
        .flatten()
        .filter(|e| e["name"].is_string())
        .map(|e| (text(&e["name"]), text(&e["summary"]), e["supportsMatcher"].as_bool().unwrap_or(false)))
        .collect();
    let policy = &response["policy"];
    let locked = if policy["disabledByPolicy"] == true || policy["allDisabled"] == true {
        Some("Hooks are turned off by a managed settings file.".to_string())
    } else if policy["managedOnly"] == true {
        Some("Only managed hooks run here; they can't be changed in the panel.".to_string())
    } else {
        None
    };
    Hooks { hooks, events, locked }
}

/// `edit-hook` input adding a command hook.
pub fn add_hook_request(source: &str, event: &str, matcher: &str, command: &str) -> Result<Value, String> {
    if command.trim().is_empty() {
        return Err("Enter the command the hook runs.".into());
    }
    if event.is_empty() {
        return Err("Choose when the hook runs.".into());
    }
    if !HOOK_SOURCES.iter().any(|(s, _)| *s == source) {
        return Err(format!("Hooks can't be saved to “{source}”."));
    }
    Ok(json!({
        "op": "add", "source": source, "event": event, "matcher": matcher.trim(),
        "hook": { "type": "command", "command": command.trim() },
    }))
}

/// `edit-hook` input removing `hook`.
pub fn remove_hook_request(hook: &Hook) -> Result<Value, String> {
    let editable = hook.editable.as_ref().ok_or("This hook can't be changed here.")?;
    Ok(json!({
        "op": "remove", "source": hook.source, "event": hook.event,
        "target": { "event": hook.event, "matcher": editable["matcher"], "hook": editable["config"] },
    }))
}

// ── Memory ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct MemoryFile {
    pub label: String,
    pub description: String,
    pub path: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Memory {
    /// CLAUDE.md files (project, user…).
    pub files: Vec<MemoryFile>,
    /// Saved memories (auto-memory notes).
    pub memories: Vec<MemoryFile>,
    pub folders: Vec<MemoryFile>,
    /// Auto memory: on, and whether the panel can switch it.
    pub auto_memory: Option<(bool, bool)>,
}

/// The session's answer to `get_memory_dialog`.
pub fn parse_memory(response: &Value) -> Memory {
    let list = |key: &str, label_key: &str| -> Vec<MemoryFile> {
        response[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["path"].is_string())
            .map(|f| MemoryFile {
                label: f[label_key].as_str().or_else(|| f["name"].as_str()).unwrap_or_default().to_string(),
                description: text(&f["description"]),
                path: text(&f["path"]),
                exists: f["exists"].as_bool().unwrap_or(true),
            })
            .collect()
    };
    let auto = &response["auto_memory"];
    Memory {
        files: list("files", "label"),
        memories: list("memories", "name"),
        folders: list("folders", "label"),
        auto_memory: auto["enabled"].as_bool().map(|on| (on, auto["toggleable"].as_bool().unwrap_or(false))),
    }
}

// ── Agents and output styles (from `initialize`) ─────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    pub name: String,
    pub description: String,
    /// The agent's file, for custom agents (in `.claude/agents`).
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Styles {
    pub current: String,
    pub available: Vec<String>,
    /// Where user styles are kept (`~/.claude/output-styles`).
    pub user_dir: Option<String>,
}

/// Agents and output styles in the session's answer to `initialize`; each
/// agent with its file when one of the agent folders has it.
pub fn parse_initialize(response: &Value, workspace: Option<&Path>) -> (Vec<Agent>, Styles) {
    let files = agent_files(workspace);
    let agents = response["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a["name"].is_string())
        .map(|a| {
            let name = text(&a["name"]);
            let path = files.iter().find(|(n, _)| *n == name).map(|(_, p)| p.to_string_lossy().to_string());
            Agent { name, description: text(&a["description"]), path }
        })
        .collect();
    let styles = Styles {
        current: response["output_style"].as_str().unwrap_or("default").to_string(),
        available: response["available_output_styles"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default(),
        user_dir: response["user_output_styles_dir"].as_str().map(str::to_string),
    };
    (agents, styles)
}

fn home() -> Option<PathBuf> {
    korupsi_plugin_sdk::home_dir()
}

/// Project agents first, then the user's.
pub fn agent_dirs(workspace: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = workspace.map(|w| w.join(".claude/agents")).into_iter().collect();
    dirs.extend(home().map(|h| h.join(".claude/agents")));
    dirs
}

/// (agent name, file) for each Markdown file in the agent folders: the
/// `name:` of its front matter, else the file's name.
fn agent_files(workspace: Option<&Path>) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for dir in agent_dirs(workspace) {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "md")) {
            let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let name = std::fs::read_to_string(&path).ok().and_then(|t| front_matter(&t, "name")).unwrap_or(stem);
            found.push((name, path));
        }
    }
    found
}

/// A `key:` of a Markdown file's front matter.
fn front_matter(text: &str, key: &str) -> Option<String> {
    let body = text.strip_prefix("---")?;
    let end = body.find("\n---")?;
    body[..end].lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string()).filter(|v| !v.is_empty())
    })
}

/// "code-reviewer": what agents and styles are saved as (letters, digits,
/// hyphens).
pub fn slug(name: &str) -> Result<String, String> {
    let slug: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() {
        return Err("Enter a name (letters, digits and hyphens).".into());
    }
    Ok(slug)
}

/// Creates a custom agent's file and returns its path. `user`: in
/// `~/.claude/agents`, else the project's.
pub fn create_agent(workspace: Option<&Path>, name: &str, description: &str, user: bool) -> Result<PathBuf, String> {
    let name = slug(name)?;
    if description.trim().is_empty() {
        return Err("Describe when Claude should use the agent: Claude picks agents by their description.".into());
    }
    let dir = if user {
        home().ok_or("No home folder.")?.join(".claude/agents")
    } else {
        workspace.ok_or("Open a folder to add a project agent.")?.join(".claude/agents")
    };
    let body = format!(
        "---\nname: {name}\ndescription: {}\n---\n\nYou are {name}. Describe the agent's role, what it should do, and how it reports back.\n",
        description.trim().replace('\n', " ")
    );
    write_new(&dir, &format!("{name}.md"), &body)
}

/// Creates an output style's file and returns its path.
pub fn create_style(workspace: Option<&Path>, user_dir: Option<&str>, name: &str, description: &str, user: bool) -> Result<PathBuf, String> {
    let file = slug(name)?;
    let dir = if user {
        user_dir.map(PathBuf::from).or_else(|| home().map(|h| h.join(".claude/output-styles"))).ok_or("No home folder.")?
    } else {
        workspace.ok_or("Open a folder to add a project style.")?.join(".claude/output-styles")
    };
    let body = format!(
        "---\nname: {}\ndescription: {}\n---\n\nDescribe how Claude should respond in this style: tone, length, format.\n",
        name.trim(),
        description.trim().replace('\n', " ")
    );
    write_new(&dir, &format!("{file}.md"), &body)
}

fn write_new(dir: &Path, file: &str, body: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
    let path = dir.join(file);
    if path.exists() {
        return Err(format!("{} already exists.", path.display()));
    }
    std::fs::write(&path, body).map_err(|e| format!("Couldn't write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shapes from Claude Code 2.1.310.
    #[test]
    fn plugin_listings_are_read() {
        let list = json!({
            "installed": [{ "id": "logo-design@logo-design-skill", "version": "1.4.5", "scope": "user", "enabled": true }],
            "available": [
                { "pluginId": "superpowers@anthropic-plugin-directory", "name": "superpowers", "description": "Core skills library: TDD, debugging", "marketplaceName": "anthropic-plugin-directory", "version": "6.4.2" },
                { "pluginId": "logo-design@logo-design-skill", "name": "logo-design", "description": "Logos", "marketplaceName": "logo-design-skill" },
                { "pluginId": "tdd@x", "name": "tdd", "description": "Tests first", "marketplaceName": "x" }
            ]
        });
        let (installed, available) = parse_plugins(&list);
        let plugins = Plugins { installed, available, marketplaces: Vec::new() };
        assert_eq!(plugins.installed[0].scope, "user");
        let found: Vec<&str> = search_plugins(&plugins, "tdd", 10).iter().map(|p| p.name.as_str()).collect();
        assert_eq!(found, ["tdd", "superpowers"], "name matches first, then description");
        assert!(search_plugins(&plugins, "", 10).iter().all(|p| p.name != "logo-design"), "installed ones aren't offered");
        let markets = parse_marketplaces(&json!([{ "name": "logo-design-skill", "source": "github", "repo": "kaankiziltug/logo-design-skill" }]));
        assert_eq!(markets[0].source, "GitHub: kaankiziltug/logo-design-skill");
        assert_eq!(plugin_args("disable", "a@b", "user").unwrap(), ["plugin", "disable", "a@b", "--scope", "user", "--json"]);
        assert!(plugin_args("delete", "a@b", "user").is_err() && plugin_args("install", "a@b", "global").is_err());
    }

    #[test]
    fn skills_keep_their_handles_and_locks() {
        let response = json!({ "skills": [
            { "name": "anthropic-skills:pdf", "display_name": "pdf", "description": "PDFs", "source": "claude.ai sync", "tokens": 120, "state": "on",
              "handles": { "unqualified_name": "pdf", "aliases": ["pdf"] } },
            { "name": "logo-design:logo-design", "display_name": "logo-design", "source": "plugin", "state": "on", "locked_by": "plugin" }
        ]});
        let skills = parse_skills(&response);
        let request = skill_state_request(&skills[0], "name-only").unwrap();
        assert_eq!(request, json!({ "name": "anthropic-skills:pdf", "state": "name-only", "handles": { "unqualified_name": "pdf", "aliases": ["pdf"] } }));
        assert!(skill_state_request(&skills[1], "off").unwrap_err().contains("Managed with its plugin"));
        assert!(skill_state_request(&skills[0], "maybe").is_err());
    }

    #[test]
    fn hooks_are_listed_and_edited_in_the_extensions_shape() {
        let response = json!({
            "hooks": [{ "event": "PostToolUse", "matcher": "Edit|Write", "source": "projectSettings", "sourceLabel": "Project settings (.claude/settings.json)",
                        "type": "command", "displayText": "cargo fmt", "editable": { "matcher": "Edit|Write", "config": { "type": "command", "command": "cargo fmt", "timeout": 30 } } }],
            "eventCatalog": [{ "name": "PreToolUse", "summary": "Before tool execution", "supportsMatcher": true }, { "name": "Stop", "summary": "When Claude stops", "supportsMatcher": false }],
            "policy": { "disabledByPolicy": false, "managedOnly": false }
        });
        let hooks = parse_hooks(&response);
        assert_eq!(hooks.events.len(), 2);
        assert!(hooks.locked.is_none());
        let remove = remove_hook_request(&hooks.hooks[0]).unwrap();
        assert_eq!(remove["target"]["hook"]["command"], "cargo fmt");
        assert_eq!(remove["target"]["matcher"], "Edit|Write");
        let add = add_hook_request("localSettings", "Stop", "", "say done").unwrap();
        assert_eq!(add["hook"], json!({ "type": "command", "command": "say done" }));
        assert!(add_hook_request("localSettings", "Stop", "", " ").is_err());
        assert!(add_hook_request("policySettings", "Stop", "", "x").is_err());
    }

    #[test]
    fn memory_dialog_is_read() {
        let response = json!({
            "files": [{ "kind": "user", "path": "/h/.claude/CLAUDE.md", "label": "User instructions", "description": "Saved in ~/.claude/CLAUDE.md", "exists": false }],
            "folders": [{ "kind": "auto", "path": "/h/mem/", "label": "Open auto-memory folder" }],
            "memories": [{ "name": "MEMORY.md", "path": "/h/mem/MEMORY.md", "description": "Index" }],
            "auto_memory": { "enabled": true, "toggleable": true }
        });
        let memory = parse_memory(&response);
        assert!(!memory.files[0].exists);
        assert_eq!(memory.memories[0].label, "MEMORY.md");
        assert_eq!(memory.auto_memory, Some((true, true)));
    }

    #[test]
    fn agents_and_styles_come_from_initialize_with_their_files() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let ws = std::env::temp_dir().join(format!("claude_customize_{nanos}"));
        let path = create_agent(Some(&ws), "Code Reviewer!", "Reviews diffs", false).unwrap();
        assert!(path.ends_with(".claude/agents/code-reviewer.md"));
        assert!(create_agent(Some(&ws), "code-reviewer", "again", false).is_err(), "never overwrites");
        assert!(create_agent(Some(&ws), "x", " ", false).is_err());
        let response = json!({ "agents": [{ "name": "code-reviewer", "description": "Reviews diffs" }, { "name": "claude", "description": "Built in" }],
                               "output_style": "Concise", "available_output_styles": ["default", "Concise"] });
        let (agents, styles) = parse_initialize(&response, Some(&ws));
        assert!(agents[0].path.is_some() && agents[1].path.is_none());
        assert_eq!(styles.current, "Concise");
        let style = create_style(Some(&ws), None, "Terse Notes", "Short", false).unwrap();
        assert!(style.ends_with(".claude/output-styles/terse-notes.md"));
        assert_eq!(front_matter(&std::fs::read_to_string(&style).unwrap(), "name").as_deref(), Some("Terse Notes"));
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn slugs_are_kebab_case() {
        assert_eq!(slug(" My  Agent_2 ").unwrap(), "my-agent-2");
        assert!(slug("!!!").is_err());
    }
}
