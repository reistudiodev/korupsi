//! The skills agy can load for a workspace, where agy looks for them
//! (its built-in `agy-customizations` guide): the workspace's `.agents/`
//! (or `.agent/`, `_agents/`, `_agent/`) in each folder from the workspace
//! up to the repository root, then `~/.gemini/config/skills`, the
//! cross-tool `~/.agents/skills`, installed plugins' `skills/`, and agy's
//! built-in ones. A workspace skill hides a global one of the same name.

use std::path::{Path, PathBuf};

/// Where a skill comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Workspace,
    Global,
    Plugin,
    BuiltIn,
}

impl Scope {
    pub const ALL: [Scope; 4] = [Scope::Workspace, Scope::Global, Scope::Plugin, Scope::BuiltIn];

    pub fn id(self) -> &'static str {
        match self {
            Scope::Workspace => "workspace",
            Scope::Global => "global",
            Scope::Plugin => "plugin",
            Scope::BuiltIn => "builtin",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Scope::Workspace => "This Workspace",
            Scope::Global => "Global",
            Scope::Plugin => "Plugins",
            Scope::BuiltIn => "Built-in",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub scope: Scope,
    /// The plugin's name, for a plugin's skill.
    pub plugin: Option<String>,
    /// Its SKILL.md.
    pub path: PathBuf,
}

const ROOTS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];

/// The skills for `workspace` (none of its own without one), in the order
/// agy prefers them.
pub fn list(workspace: Option<&Path>) -> Vec<Skill> {
    let home = korupsi_plugin_sdk::home_dir();
    list_in(workspace, home.as_deref())
}

fn list_in(workspace: Option<&Path>, home: Option<&Path>) -> Vec<Skill> {
    let mut out: Vec<Skill> = Vec::new();
    let mut add = |found: Vec<Skill>| {
        for skill in found {
            if !out.iter().any(|s| s.name == skill.name) {
                out.push(skill);
            }
        }
    };
    if let Some(ws) = workspace {
        for dir in up_to_repo_root(ws) {
            for root in ROOTS {
                add(in_dir(&dir.join(root).join("skills"), Scope::Workspace, None));
            }
        }
    }
    if let Some(home) = home {
        add(in_dir(&home.join(".gemini/config/skills"), Scope::Global, None));
        add(in_dir(&home.join(".agents/skills"), Scope::Global, None));
        let plugins = home.join(".gemini/config/plugins");
        for plugin in sorted_dirs(&plugins) {
            let name = plugin.file_name().map(|n| n.to_string_lossy().into_owned());
            add(in_dir(&plugin.join("skills"), Scope::Plugin, name));
        }
        add(in_dir(&home.join(".gemini/antigravity-cli/builtin/skills"), Scope::BuiltIn, None));
    }
    out
}

/// `dir` and its parents up to the one holding `.git` (just `dir` outside a
/// repository).
fn up_to_repo_root(dir: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    for d in dir.ancestors() {
        chain.push(d.to_path_buf());
        if d.join(".git").exists() {
            return chain;
        }
    }
    vec![dir.to_path_buf()]
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).filter(|p| p.is_dir()).collect())
        .unwrap_or_default();
    dirs.sort();
    dirs
}

fn in_dir(dir: &Path, scope: Scope, plugin: Option<String>) -> Vec<Skill> {
    sorted_dirs(dir)
        .into_iter()
        .filter_map(|d| {
            let path = d.join("SKILL.md");
            let text = std::fs::read_to_string(&path).ok()?;
            let (name, description) = frontmatter(&text);
            let name = name.unwrap_or_else(|| d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            Some(Skill { name, description: description.unwrap_or_default(), scope, plugin: plugin.clone(), path })
        })
        .collect()
}

/// `name` and `description` from a SKILL.md's YAML frontmatter, folding a
/// `>-` / `|` block into one line.
fn frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return (None, None);
    }
    let (mut name, mut description) = (None, None);
    let mut block: Option<(&str, Vec<String>)> = None;
    let finish = |key: &str, value: String, name: &mut Option<String>, description: &mut Option<String>| match key {
        "name" if !value.is_empty() => *name = Some(value),
        "description" if !value.is_empty() => *description = Some(value),
        _ => {}
    };
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some((_, parts)) = block.as_mut() {
            if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
                if !line.trim().is_empty() {
                    parts.push(line.trim().to_string());
                }
                continue;
            }
        }
        if let Some((key, parts)) = block.take() {
            finish(key, parts.join(" "), &mut name, &mut description);
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let key = match key.trim() {
            "name" => "name",
            "description" => "description",
            _ => continue,
        };
        let value = value.trim();
        if value.is_empty() || value.starts_with('>') || value.starts_with('|') {
            block = Some((key, Vec::new()));
        } else {
            finish(key, value.trim_matches(|c| c == '"' || c == '\'').to_string(), &mut name, &mut description);
        }
    }
    if let Some((key, parts)) = block {
        finish(key, parts.join(" "), &mut name, &mut description);
    }
    (name, description)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(dir: &Path, name: &str, description: &str) {
        std::fs::create_dir_all(dir.join(name)).unwrap();
        std::fs::write(dir.join(name).join("SKILL.md"), format!("---\nname: {name}\ndescription: {description}\n---\nbody")).unwrap();
    }

    #[test]
    fn reads_the_frontmatter() {
        assert_eq!(frontmatter("---\nname: a\ndescription: >-\n  Line one\n  line two.\n---\n"), (Some("a".into()), Some("Line one line two.".into())));
        assert_eq!(frontmatter("---\nname: \"b\"\ndescription: Short.\n---"), (Some("b".into()), Some("Short.".into())));
        assert_eq!(frontmatter("# no frontmatter"), (None, None));
    }

    #[test]
    fn finds_workspace_global_plugin_and_built_in_skills() {
        let tmp = std::env::temp_dir().join(format!("agy-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        let ws = repo.join("app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        skill(&ws.join(".agents/skills"), "deploy", "Ship it.");
        skill(&repo.join("_agent/skills"), "lint", "Root of the repo.");
        skill(&home.join(".gemini/config/skills"), "deploy", "Shadowed by the workspace's.");
        skill(&home.join(".gemini/config/skills"), "notes", "Global.");
        skill(&home.join(".agents/skills"), "cross", "Cross-tool.");
        skill(&home.join(".gemini/config/plugins/devtools/skills"), "trace", "A plugin's.");
        skill(&home.join(".gemini/antigravity-cli/builtin/skills"), "guide", "Built in.");

        let found = list_in(Some(&ws), Some(&home));
        let names: Vec<(&str, Scope)> = found.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(
            names,
            [
                ("deploy", Scope::Workspace),
                ("lint", Scope::Workspace),
                ("notes", Scope::Global),
                ("cross", Scope::Global),
                ("trace", Scope::Plugin),
                ("guide", Scope::BuiltIn),
            ]
        );
        assert_eq!(found[0].description, "Ship it.");
        assert_eq!(found[4].plugin.as_deref(), Some("devtools"));
        assert!(list_in(None, Some(&home)).iter().all(|s| s.scope != Scope::Workspace));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
