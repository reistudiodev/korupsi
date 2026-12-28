//! Progressive Disclosure Skills & Conditional/Glob Rules discovery across
//! engines.
//!
//! Walks hierarchically from the workspace up to the repository root (`.git`)
//! plus global directories (`~/.korupsi/`, `~/.agents/`, `~/.claude/`),
//! deduplicating by canonical path with workspace priority over global.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::sandbox::WorkspaceTrust;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    /// `"workspace"` or `"global"`.
    pub scope: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleTrigger {
    AlwaysOn,
    Glob,
    ModelDecision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub scope: String,
    pub trigger: RuleTrigger,
    pub globs: Vec<String>,
    pub body: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CustomizationIndex {
    pub skills: Vec<SkillEntry>,
    pub rules: Vec<RuleEntry>,
}

impl CustomizationIndex {
    /// Discovers skills and rules across workspace ancestors and global config
    /// folders, marking names in `disabled_skills` / `disabled_rules` as disabled.
    /// Workspace skills and rules are skipped unless the workspace is
    /// [`WorkspaceTrust::Trusted`].
    pub fn discover(
        workspace: Option<&Path>,
        disabled_skills: &HashSet<String>,
        disabled_rules: &HashSet<String>,
    ) -> Self {
        let trust = korupsi_plugin_sdk::trust::for_optional_workspace(workspace);
        Self::discover_with_trust(workspace, disabled_skills, disabled_rules, trust)
    }

    /// Like [`Self::discover`], with an explicit [`WorkspaceTrust`] level.
    /// Untrusted and Isolated workspaces never auto-load `.korupsi/`, `.agents/`,
    /// or `.claude/` skills and rules from the repository.
    pub fn discover_with_trust(
        workspace: Option<&Path>,
        disabled_skills: &HashSet<String>,
        disabled_rules: &HashSet<String>,
        trust: WorkspaceTrust,
    ) -> Self {
        let mut skill_roots: Vec<(PathBuf, &str)> = Vec::new();
        let mut rule_roots: Vec<(PathBuf, &str)> = Vec::new();

        if trust.allows_workspace_config_overlay() {
            if let Some(ws) = workspace {
                for ancestor in workspace_ancestors(ws) {
                    for sub in [".korupsi/skills", ".agents/skills", ".claude/skills"] {
                        skill_roots.push((ancestor.join(sub), "workspace"));
                    }
                    for sub in [".korupsi/rules", ".agents/rules", ".claude/rules"] {
                        rule_roots.push((ancestor.join(sub), "workspace"));
                    }
                }
            }
        }
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            for sub in [".korupsi/skills", ".agents/skills", ".claude/skills", ".gemini/config/skills"] {
                skill_roots.push((home.join(sub), "global"));
            }
            for sub in [".korupsi/rules", ".agents/rules", ".claude/rules", ".gemini/config/rules"] {
                rule_roots.push((home.join(sub), "global"));
            }
        }

        let mut seen_skill_paths: HashSet<PathBuf> = HashSet::new();
        let mut seen_skill_names: HashSet<String> = HashSet::new();
        let mut skills = Vec::new();
        for (dir, scope) in skill_roots {
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            dirs.sort();
            for folder in dirs {
                let skill_file = folder.join("SKILL.md");
                if !skill_file.is_file() {
                    continue;
                }
                let canon = korupsi_plugin_sdk::dirs::canonicalize(&skill_file).unwrap_or_else(|_| skill_file.clone());
                if !seen_skill_paths.insert(canon.clone()) {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&canon) else { continue };
                let (fm, _) = parse_frontmatter(&raw);
                let folder_name = folder.file_name().and_then(|n| n.to_str()).unwrap_or("skill").to_string();
                let name = fm.get("name").cloned().filter(|s| !s.is_empty()).unwrap_or(folder_name);
                if !seen_skill_names.insert(name.clone()) {
                    continue;
                }
                let description = fm.get("description").cloned().unwrap_or_else(|| first_non_empty_line(&raw));
                let enabled = !disabled_skills.contains(&name);
                skills.push(SkillEntry { name, description, path: canon, scope: scope.to_string(), enabled });
            }
        }

        let mut seen_rule_paths: HashSet<PathBuf> = HashSet::new();
        let mut seen_rule_names: HashSet<String> = HashSet::new();
        let mut rules = Vec::new();
        for (dir, scope) in rule_roots {
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().and_then(|x| x.to_str()) == Some("md"))
                .collect();
            files.sort();
            for file in files {
                let canon = korupsi_plugin_sdk::dirs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                if !seen_rule_paths.insert(canon.clone()) {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&canon) else { continue };
                let (fm, body) = parse_frontmatter(&raw);
                let stem = file.file_stem().and_then(|n| n.to_str()).unwrap_or("rule").to_string();
                let name = fm.get("name").cloned().filter(|s| !s.is_empty()).unwrap_or(stem);
                if !seen_rule_names.insert(name.clone()) {
                    continue;
                }
                let globs = parse_globs(fm.get("globs").map(String::as_str).unwrap_or_default());
                let trigger = match fm.get("trigger").map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("model_decision") => RuleTrigger::ModelDecision,
                    Some("glob") => RuleTrigger::Glob,
                    Some("always_on") => RuleTrigger::AlwaysOn,
                    _ if !globs.is_empty() => RuleTrigger::Glob,
                    _ => RuleTrigger::AlwaysOn,
                };
                let description = fm.get("description").cloned().unwrap_or_default();
                let enabled = !disabled_rules.contains(&name);
                rules.push(RuleEntry { name, description, path: canon, scope: scope.to_string(), trigger, globs, body: body.trim().to_string(), enabled });
            }
        }

        Self { skills, rules }
    }

    /// Progressive disclosure preamble: lists enabled skills by name + one-line
    /// description (loaded on demand via `load_skill`), plus `always_on` rules
    /// and any `glob` rules matching `active_paths`.
    pub fn build_progressive_preamble(&self, active_paths: &[&str]) -> String {
        let mut sections = Vec::new();
        let enabled_skills: Vec<&SkillEntry> = self.skills.iter().filter(|s| s.enabled).collect();
        if !enabled_skills.is_empty() {
            let mut s = String::from("<available-skills>\nUse `load_skill` (or read the SKILL.md path) only when a task matches one of these skills:\n");
            for sk in enabled_skills.iter().take(40) {
                let desc: String = sk.description.chars().take(160).collect();
                s.push_str(&format!("- `{}`: {desc} ({})\n", sk.name, sk.path.display()));
            }
            s.push_str("</available-skills>");
            sections.push(s);
        }

        let matched = self.matching_rules_for_paths(active_paths);
        if !matched.is_empty() {
            let mut r = String::from("<active-rules>\n");
            for rule in matched {
                if !rule.body.is_empty() {
                    r.push_str(&format!("## Rule: {}\n{}\n\n", rule.name, rule.body));
                }
                if r.len() > 6_000 {
                    break;
                }
            }
            r.push_str("</active-rules>");
            sections.push(r);
        }
        sections.join("\n\n")
    }

    pub fn matching_rules_for_paths(&self, rel_paths: &[&str]) -> Vec<&RuleEntry> {
        self.rules
            .iter()
            .filter(|r| {
                if !r.enabled {
                    return false;
                }
                match r.trigger {
                    RuleTrigger::AlwaysOn => true,
                    RuleTrigger::Glob => rel_paths.iter().any(|p| r.globs.iter().any(|g| glob_matches(g, p))),
                    RuleTrigger::ModelDecision => false,
                }
            })
            .collect()
    }

    pub fn load_skill(&self, name: &str) -> Result<String, String> {
        let target = name.trim().trim_start_matches('/');
        let skill = self
            .skills
            .iter()
            .find(|s| s.enabled && s.name.eq_ignore_ascii_case(target))
            .ok_or_else(|| format!("Skill `{target}` not found or disabled."))?;
        fs::read_to_string(&skill.path).map_err(|e| format!("Failed reading skill `{}`: {e}", skill.name))
    }
}

fn workspace_ancestors(start: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(start);
    while let Some(dir) = cur {
        out.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            break;
        }
        cur = dir.parent();
        if out.len() >= 8 {
            break;
        }
    }
    out
}

fn parse_frontmatter(raw: &str) -> (HashMap<String, String>, String) {
    let mut map = HashMap::new();
    let trimmed = raw.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (map, raw.to_string());
    };
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')).unwrap_or(rest);
    let Some(end) = rest.find("\n---") else {
        return (map, raw.to_string());
    };
    let header = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']).to_string();
    let mut current_key: Option<String> = None;
    for line in header.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if !line.starts_with(' ') && !line.starts_with('\t') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                let folded = val == ">-" || val == ">" || val == "|";
                map.insert(key.clone(), if folded { String::new() } else { val });
                current_key = Some(key);
                continue;
            }
        }
        if let Some(key) = &current_key {
            let cont = line.trim().trim_start_matches("- ").trim();
            if !cont.is_empty() {
                let entry = map.entry(key.clone()).or_default();
                if !entry.is_empty() {
                    entry.push(if key == "globs" { ',' } else { ' ' });
                }
                entry.push_str(cont.trim_matches('"').trim_matches('\''));
            }
        }
    }
    (map, body)
}

fn parse_globs(raw: &str) -> Vec<String> {
    raw.trim()
        .trim_matches(['[', ']'])
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn first_non_empty_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "---")
        .unwrap_or_default()
        .trim_start_matches('#')
        .trim()
        .to_string()
}

pub fn glob_matches(pattern: &str, path: &str) -> bool {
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
    let clean_path = path.replace('\\', "/");
    let clean_pat = pattern.trim_start_matches("./");
    go(clean_pat.as_bytes(), clean_path.as_bytes())
        || (!clean_pat.contains('/')
            && Path::new(&clean_path)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|fname| go(clean_pat.as_bytes(), fname.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_skills_and_matches_glob_rules_with_progressive_disclosure() {
        let root = std::env::temp_dir().join(format!("makelar-skills-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/rust-review")).unwrap();
        fs::write(
            root.join(".agents/skills/rust-review/SKILL.md"),
            "---\nname: rust-review\ndescription: Audits Rust crates for safety\n---\n# Full Skill Body\nDetailed checklist here.",
        )
        .unwrap();
        fs::create_dir_all(root.join(".agents/rules")).unwrap();
        fs::write(
            root.join(".agents/rules/rust-only.md"),
            "---\nglobs: **/*.rs\n---\nNever use unwrap() in production code.",
        )
        .unwrap();
        fs::write(
            root.join(".agents/rules/always.md"),
            "---\ntrigger: always_on\n---\nKeep PRs small.",
        )
        .unwrap();

        let idx = CustomizationIndex::discover(Some(&root), &HashSet::new(), &HashSet::new());
        assert!(idx.skills.iter().any(|s| s.name == "rust-review" && s.scope == "workspace"));
        // Progressive preamble lists metadata, NOT the full skill body.
        let pre_ts = idx.build_progressive_preamble(&["web/app.ts"]);
        assert!(pre_ts.contains("rust-review") && !pre_ts.contains("Detailed checklist here."));
        assert!(pre_ts.contains("Keep PRs small.") && !pre_ts.contains("Never use unwrap()"));

        let pre_rs = idx.build_progressive_preamble(&["src/main.rs"]);
        assert!(pre_rs.contains("Never use unwrap()"));
        assert!(idx.load_skill("rust-review").unwrap().contains("Detailed checklist here."));

        for trust in [WorkspaceTrust::Untrusted, WorkspaceTrust::Isolated] {
            let restricted = CustomizationIndex::discover_with_trust(Some(&root), &HashSet::new(), &HashSet::new(), trust);
            assert!(!restricted.skills.iter().any(|s| s.scope == "workspace"), "workspace skills must not load under {trust:?}");
            assert!(!restricted.rules.iter().any(|r| r.scope == "workspace"), "workspace rules must not load under {trust:?}");
        }

        let _ = fs::remove_dir_all(&root);
    }
}
