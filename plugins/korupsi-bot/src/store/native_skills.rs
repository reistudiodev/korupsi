//! Project skills: skills a project ships
//! for any agent, in `.claude/skills`, `.agents/skills` or `agents/skills`,
//! found from a bot's working folder up to the nearest git root (or in that
//! folder alone outside a repository), never in the home folder, which holds
//! the person's own skills, and never inside Korupsi Bot's own data. The nearer
//! folder wins a name. They belong to the project: always on while the bot
//! works there, changed only there.
//!
//! Claude Code loads `.claude/skills` by itself and Codex `.agents/skills`;
//! for those the bot isn't told twice. Every other skill reaches the bot
//! through its skills index, and `/name` runs it like a library skill.

use std::fs;
use std::path::{Path, PathBuf};

use agent_runtime::RuntimeKind;

use super::skills::{parse_skill_md, Skill};

/// Where a project keeps skills, inside each searched folder.
pub const PROJECT_SKILL_DIRS: [&str; 3] = [".claude/skills", ".agents/skills", "agents/skills"];
/// A SKILL.md bigger than this isn't a skill.
const MAX_SKILL_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct ProjectSkill {
    pub skill: Skill,
    /// The skills folder it was found in (`.claude/skills`, …).
    pub folder: &'static str,
    /// `user-invocable: false`: the model may use it, but `/` never runs it.
    pub model_only: bool,
}

/// `cwd` and each folder above it up to the nearest git root; `cwd` alone
/// outside a repository. Never the home folder.
fn search_dirs(cwd: &Path) -> Vec<PathBuf> {
    let home = korupsi_plugin_sdk::home_dir();
    let mut chain = Vec::new();
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if home.as_deref() == Some(d) {
            break;
        }
        chain.push(d.to_path_buf());
        if d.join(".git").exists() {
            return chain;
        }
        dir = d.parent();
    }
    // No repository: only the folder itself counts as the project.
    chain.into_iter().take(1).collect()
}

fn model_only(raw: &str) -> bool {
    let mut lines = raw.lines();
    if lines.next().map(str::trim) != Some("---") {
        return false;
    }
    lines.take_while(|l| l.trim() != "---").any(|l| {
        let l = l.trim().to_ascii_lowercase().replace(' ', "");
        l == "user-invocable:false" || l == "user_invocable:false"
    })
}

/// The project's skills for a bot working in `cwd`. `data_root` is Korupsi Bot's
/// own data folder: nothing in it is a project's.
pub fn project_skills(cwd: &Path, data_root: &Path) -> Vec<ProjectSkill> {
    let mut out: Vec<ProjectSkill> = Vec::new();
    if cwd.starts_with(data_root) {
        return out;
    }
    for dir in search_dirs(cwd) {
        for folder in PROJECT_SKILL_DIRS {
            let Ok(entries) = fs::read_dir(dir.join(folder)) else { continue };
            let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            found.sort();
            for skill_dir in found {
                let md = skill_dir.join("SKILL.md");
                let Ok(meta) = fs::metadata(&md) else { continue };
                if !meta.is_file() || meta.len() > MAX_SKILL_BYTES {
                    continue;
                }
                // A link out of the project or into Korupsi Bot's data isn't the project's.
                let real = fs::canonicalize(&skill_dir).unwrap_or_else(|_| skill_dir.clone());
                if real.starts_with(data_root) {
                    continue;
                }
                let Ok(raw) = fs::read_to_string(&md) else { continue };
                let id = skill_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if id.is_empty() || out.iter().any(|p| p.skill.id == id) {
                    continue; // the nearer folder already named it
                }
                let mut skill = parse_skill_md(&id, &raw, md.clone(), false);
                // The folder names the command, as in Claude Code.
                if skill.triggers.is_empty() {
                    skill.triggers.push(id.clone());
                }
                skill.enabled = true;
                out.push(ProjectSkill { model_only: model_only(&raw), skill, folder });
            }
        }
    }
    out
}

/// Whether `engine` loads skills from `folder` by itself.
pub fn engine_loads(engine: RuntimeKind, folder: &str) -> bool {
    matches!((engine, folder), (RuntimeKind::Claude, ".claude/skills") | (RuntimeKind::Codex, ".agents/skills"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn skills_come_from_the_folder_up_to_the_git_root_nearer_first() {
        let root = std::env::temp_dir().join(format!("kbot-native-skills-{}-{}", std::process::id(), crate::store::now_secs()));
        let repo = root.join("repo");
        let work = repo.join("apps/web");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&work).unwrap();
        write(&repo.join(".claude/skills/release/SKILL.md"), "---\nname: Release\ndescription: Cut a release\n---\nSteps");
        write(&work.join(".agents/skills/release/SKILL.md"), "---\ndescription: The web app's own release\n---\nWeb steps");
        write(&repo.join("agents/skills/lint-rules/SKILL.md"), "---\ndescription: Lint rules\nuser-invocable: false\n---\nRules");
        // Above the repository: not the project's.
        write(&root.join(".claude/skills/outside/SKILL.md"), "---\ndescription: Not this project\n---\n");
        let data = root.join("kbot-data");
        let found = project_skills(&work, &data);
        let names: Vec<(&str, &str)> = found.iter().map(|p| (p.skill.id.as_str(), p.folder)).collect();
        assert_eq!(names, [("release", ".agents/skills"), ("lint-rules", "agents/skills")], "{names:?}");
        assert_eq!(found[0].skill.description, "The web app's own release", "the nearer folder wins");
        assert_eq!(found[0].skill.slash_name(), "release");
        assert!(found[1].model_only);
        // Inside Korupsi Bot's data there are no project skills.
        assert!(project_skills(&data, &data).is_empty());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn outside_a_repository_only_the_folder_itself_counts() {
        let root = std::env::temp_dir().join(format!("kbot-native-norepo-{}-{}", std::process::id(), crate::store::now_secs()));
        let work = root.join("notes");
        write(&root.join(".claude/skills/above/SKILL.md"), "x");
        write(&work.join(".claude/skills/here/SKILL.md"), "---\ndescription: Here\n---\n");
        let found = project_skills(&work, &root.join("data"));
        assert_eq!(found.iter().map(|p| p.skill.id.as_str()).collect::<Vec<_>>(), ["here"]);
        assert!(engine_loads(RuntimeKind::Claude, ".claude/skills") && !engine_loads(RuntimeKind::Grok, ".claude/skills"));
        let _ = fs::remove_dir_all(root);
    }
}
