//! Portable BotMRR v1/v2 (`team.md` / `bot.md` / `preset.md`) parser, secret
//! scrubber, template-folder packager, GitHub raw fetcher, and installer.
//!
//! Safety invariants:
//! - Imported routines are **always** created with `enabled: false` (paused).
//! - Imported external skills (`skills/` folder or `skillFiles` frontmatter)
//!   are **always** installed with `enabled: false` until reviewed.
//! - Exported packages scrub API tokens, Bearer headers, PEM keys, secret
//!   assignments, and local home paths, and omit disabled skills & key files.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_runtime::RuntimeKind;

use super::presets::{self, BotPreset, PresetSkill};
use super::roster::{self, BotConfig, BotRole, NewBotInput, RoutineSpec};
use super::skills::{self, split_frontmatter, unquote, yaml_scalar, SkillEntryMeta};
use super::{atomic_write, sanitize_slug, Store};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlaybookKind {
    #[default]
    Team,
    Bot,
    Preset,
}

impl PlaybookKind {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "bot" | "agent" => Self::Bot,
            "preset" | "role" | "starting-role" => Self::Preset,
            _ => Self::Team,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Bot => "bot",
            Self::Preset => "preset",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playbook {
    pub version: u8,
    pub kind: PlaybookKind,
    pub name: String,
    pub description: String,
    pub department: String,
    pub connectors: Vec<String>,
    pub groups: Vec<PlaybookGroup>,
    pub bots: Vec<PlaybookBot>,
    pub routines: Vec<PlaybookRoutine>,
    /// Optional inline skill Markdown bodies `(skill_slug, raw_skill_md)`.
    pub skill_files: Vec<(String, String)>,
    pub raw_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybookBot {
    pub slug: String,
    pub name: String,
    pub title: String,
    pub role: BotRole,
    pub icon: String,
    pub color: Option<String>,
    pub engine_hint: Option<RuntimeKind>,
    pub skills: Vec<String>,
    pub soul_md: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybookRoutine {
    pub bot_slug: String,
    pub name: String,
    pub schedule: String,
    pub prompt: String,
    /// Always forced `false` on import.
    pub enabled: bool,
}

/// A group chat in a template: its members by bot slug.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaybookGroup {
    pub name: String,
    pub members: Vec<String>,
    pub lead: Option<String>,
    /// `auto`, `lead`, `mention` or `everyone`.
    pub mode: Option<String>,
    pub instructions: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExportReport {
    pub folder_path: PathBuf,
    pub redacted_count: usize,
    pub omitted_items: Vec<String>,
}

/// Parses a BotMRR v1/v2 Markdown file (`team.md`, `bot.md`, or `preset.md`).
pub fn parse_team_md(raw: &str) -> Result<Playbook, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Playbook Markdown is empty.".into());
    }
    let mut version = 1u8;
    let mut kind = PlaybookKind::Team;
    let mut name = String::from("Imported Team");
    let mut description = String::new();
    let mut department = String::new();
    let mut top_icon = String::new();
    let mut top_color: Option<String> = None;
    let mut top_skills: Vec<String> = Vec::new();
    let mut connectors: Vec<String> = Vec::new();
    let mut groups: Vec<PlaybookGroup> = Vec::new();
    let mut bots: Vec<PlaybookBot> = Vec::new();
    let mut routines: Vec<PlaybookRoutine> = Vec::new();
    let mut skill_files: Vec<(String, String)> = Vec::new();

    let body = if let Some((fm, rest)) = split_frontmatter(trimmed) {
        parse_frontmatter(
            fm,
            &mut version,
            &mut kind,
            &mut name,
            &mut description,
            &mut department,
            &mut top_icon,
            &mut top_color,
            &mut top_skills,
            &mut connectors,
            &mut groups,
            &mut bots,
            &mut routines,
            &mut skill_files,
        );
        rest
    } else {
        trimmed
    };

    // Extract per-bot Markdown instructions from `## Bot: <Name>` or `## <Name>` headings.
    let sections = parse_markdown_sections(body);
    for (heading, content) in sections {
        let clean = heading
            .strip_prefix("Bot:")
            .or_else(|| heading.strip_prefix("bot:"))
            .or_else(|| heading.strip_prefix("Agent:"))
            .map(str::trim)
            .unwrap_or(heading.trim());
        let slug = sanitize_slug(clean);
        if let Some(existing) = bots.iter_mut().find(|b| b.slug == slug || b.name.eq_ignore_ascii_case(clean)) {
            if !content.trim().is_empty() {
                existing.soul_md = format!("# {}\n\n{}\n", existing.name, content.trim());
            }
        } else if heading.to_ascii_lowercase().starts_with("bot:") || heading.to_ascii_lowercase().starts_with("agent:") {
            let role = if clean.to_ascii_lowercase().contains("chief") { BotRole::ChiefOfStaff } else { BotRole::Member };
            bots.push(PlaybookBot {
                slug,
                name: clean.to_string(),
                title: role.label().to_string(),
                role,
                icon: if role == BotRole::ChiefOfStaff { "crown".into() } else { "person.circle".into() },
                color: None,
                engine_hint: None,
                skills: Vec::new(),
                soul_md: format!("# {clean}\n\n{}\n", content.trim()),
            });
        }
    }

    if department.is_empty() {
        department = if kind == PlaybookKind::Team { name.clone() } else { "General".into() };
    }
    if bots.is_empty() {
        let is_single = matches!(kind, PlaybookKind::Bot | PlaybookKind::Preset);
        let role = if is_single { BotRole::Member } else { BotRole::ChiefOfStaff };
        bots.push(PlaybookBot {
            slug: sanitize_slug(&name),
            name: if is_single { name.clone() } else { format!("{name} Lead") },
            title: if !description.is_empty() { description.clone() } else { role.label().to_string() },
            role,
            icon: if !top_icon.is_empty() {
                top_icon
            } else if role == BotRole::ChiefOfStaff {
                "crown".into()
            } else {
                "person.circle".into()
            },
            color: top_color,
            engine_hint: None,
            skills: if !top_skills.is_empty() {
                top_skills
            } else if role == BotRole::ChiefOfStaff {
                vec!["team-handoff".into()]
            } else {
                Vec::new()
            },
            soul_md: body.trim().to_string(),
        });
    }
    for r in &mut routines {
        r.enabled = false;
    }

    Ok(Playbook {
        version,
        kind,
        name,
        description,
        department,
        connectors,
        groups,
        bots,
        routines,
        skill_files,
        raw_markdown: raw.to_string(),
    })
}

#[expect(clippy::too_many_arguments, reason = "one out-parameter per frontmatter field")]
fn parse_frontmatter(
    fm: &str,
    version: &mut u8,
    kind: &mut PlaybookKind,
    name: &mut String,
    description: &mut String,
    department: &mut String,
    top_icon: &mut String,
    top_color: &mut Option<String>,
    top_skills: &mut Vec<String>,
    connectors: &mut Vec<String>,
    groups: &mut Vec<PlaybookGroup>,
    bots: &mut Vec<PlaybookBot>,
    routines: &mut Vec<PlaybookRoutine>,
    skill_files: &mut Vec<(String, String)>,
) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        Top,
        Connectors,
        Groups,
        Bots,
        Routines,
        SkillFiles,
    }
    let mut section = Section::Top;
    // Groups: the indent of a group's own "- " and whether a block `members:` list is open.
    let mut group_indent: Option<usize> = None;
    let mut in_members = false;
    for raw_line in fm.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start().len();
        if indent == 0 {
            if let Some((k, v)) = trimmed.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                match key.as_str() {
                    "version" => {
                        if let Ok(ver) = unquote(val).parse::<u8>() {
                            *version = ver.max(1);
                        }
                        section = Section::Top;
                    }
                    "kind" | "type" if !val.is_empty() => {
                        *kind = PlaybookKind::from_str_lossy(&unquote(val));
                        section = Section::Top;
                    }
                    "name" | "title" if !val.is_empty() => {
                        *name = unquote(val);
                        section = Section::Top;
                    }
                    "description" | "summary" | "tagline" => {
                        *description = unquote(val);
                        section = Section::Top;
                    }
                    "department" | "team" | "room" | "category" if !val.is_empty() => {
                        *department = unquote(val);
                        section = Section::Top;
                    }
                    "icon" if !val.is_empty() => {
                        *top_icon = unquote(val);
                        section = Section::Top;
                    }
                    "color" if !val.is_empty() => {
                        *top_color = Some(unquote(val));
                        section = Section::Top;
                    }
                    "skills" if !val.is_empty() => {
                        *top_skills = parse_inline_list(val).into_iter().map(|s| sanitize_slug(&s)).collect();
                        section = Section::Top;
                    }
                    "connectors" | "apps" => {
                        section = Section::Connectors;
                        if !val.is_empty() {
                            connectors.extend(parse_inline_list(val));
                        }
                    }
                    "groups" | "channels" => {
                        section = Section::Groups;
                        group_indent = None;
                        in_members = false;
                        if !val.is_empty() {
                            groups.extend(parse_inline_list(val).into_iter().map(|name| PlaybookGroup { name, ..PlaybookGroup::default() }));
                        }
                    }
                    "skillfiles" | "skill_files" => section = Section::SkillFiles,
                    "bots" | "agents" | "members" => section = Section::Bots,
                    "routines" | "schedules" | "automations" => section = Section::Routines,
                    _ => section = Section::Top,
                }
            }
            continue;
        }

        match section {
            Section::Connectors => {
                if let Some(item) = trimmed.strip_prefix("- ") {
                    let clean = unquote(item);
                    if !clean.is_empty() {
                        connectors.push(clean);
                    }
                }
            }
            Section::Groups => {
                let starts_group = trimmed.starts_with("- ") && group_indent.is_none_or(|gi| indent <= gi);
                if starts_group {
                    group_indent = Some(indent);
                    in_members = false;
                    let item = trimmed.trim_start_matches("- ");
                    let mut g = PlaybookGroup::default();
                    match item.split_once(':') {
                        Some((k, v)) => in_members = apply_group_field(&mut g, k.trim(), v.trim()),
                        None => g.name = unquote(item),
                    }
                    groups.push(g);
                } else if let Some(g) = groups.last_mut() {
                    if let Some(member) = trimmed.strip_prefix("- ").filter(|_| in_members) {
                        let slug = sanitize_slug(&unquote(member));
                        if !slug.is_empty() {
                            g.members.push(slug);
                        }
                    } else if let Some((k, v)) = trimmed.split_once(':') {
                        in_members = apply_group_field(g, k.trim(), v.trim());
                    }
                }
            }
            Section::SkillFiles => {
                if let Some((k, v)) = trimmed.trim_start_matches("- ").split_once(':') {
                    let slug = sanitize_slug(&unquote(k));
                    let body = unquote(v);
                    if !slug.is_empty() && !body.is_empty() {
                        skill_files.push((slug, body));
                    }
                }
            }
            Section::Bots => {
                if let Some(after_dash) = trimmed.strip_prefix("- ") {
                    let mut bot = PlaybookBot {
                        slug: String::new(),
                        name: String::new(),
                        title: String::new(),
                        role: BotRole::Member,
                        icon: String::new(),
                        color: None,
                        engine_hint: None,
                        skills: Vec::new(),
                        soul_md: String::new(),
                    };
                    if let Some((k, v)) = after_dash.split_once(':') {
                        apply_bot_field(&mut bot, k.trim(), v.trim());
                    } else {
                        bot.name = unquote(after_dash);
                    }
                    finalize_bot_defaults(&mut bot);
                    bots.push(bot);
                } else if let Some(bot) = bots.last_mut() {
                    if let Some((k, v)) = trimmed.split_once(':') {
                        apply_bot_field(bot, k.trim(), v.trim());
                        finalize_bot_defaults(bot);
                    }
                }
            }
            Section::Routines => {
                if let Some(after_dash) = trimmed.strip_prefix("- ") {
                    let mut r = PlaybookRoutine {
                        bot_slug: String::new(),
                        name: "Routine".into(),
                        schedule: "Manual".into(),
                        prompt: String::new(),
                        enabled: false,
                    };
                    if let Some((k, v)) = after_dash.split_once(':') {
                        apply_routine_field(&mut r, k.trim(), v.trim());
                    }
                    routines.push(r);
                } else if let Some(r) = routines.last_mut() {
                    if let Some((k, v)) = trimmed.split_once(':') {
                        apply_routine_field(r, k.trim(), v.trim());
                    }
                }
            }
            Section::Top => {}
        }
    }
}

/// Sets one field of a group; true when it opens a block `members:` list.
fn apply_group_field(g: &mut PlaybookGroup, key: &str, val: &str) -> bool {
    match key.to_ascii_lowercase().as_str() {
        "name" | "key" if g.name.is_empty() || key.eq_ignore_ascii_case("name") => g.name = unquote(val),
        "members" | "bots" => {
            if val.is_empty() {
                return true;
            }
            g.members = parse_inline_list(val).into_iter().map(|m| sanitize_slug(&m)).filter(|m| !m.is_empty()).collect();
        }
        "lead" => {
            let l = sanitize_slug(&unquote(val));
            g.lead = (!l.is_empty()).then_some(l);
        }
        "mode" | "routing" => g.mode = Some(unquote(val).to_ascii_lowercase()).filter(|m| !m.is_empty()),
        "instructions" | "bulletin" => g.instructions = unquote(val),
        _ => {}
    }
    false
}

fn apply_bot_field(bot: &mut PlaybookBot, key: &str, val: &str) {
    match key.to_ascii_lowercase().as_str() {
        "slug" | "id" => bot.slug = sanitize_slug(&unquote(val)),
        "name" => bot.name = unquote(val),
        "title" | "tagline" => bot.title = unquote(val),
        "color" => {
            let c = unquote(val);
            bot.color = (!c.is_empty()).then_some(c);
        }
        "role" => {
            let v = unquote(val).to_ascii_lowercase();
            bot.role = if v.contains("chief") || v.contains("lead") || v.contains("coordinator") {
                BotRole::ChiefOfStaff
            } else {
                BotRole::Member
            };
        }
        "icon" => bot.icon = unquote(val),
        "engine" => bot.engine_hint = RuntimeKind::from_id(&unquote(val)),
        "skills" => bot.skills = parse_inline_list(val).into_iter().map(|s| sanitize_slug(&s)).collect(),
        _ => {}
    }
}

fn finalize_bot_defaults(bot: &mut PlaybookBot) {
    if bot.name.is_empty() && !bot.slug.is_empty() {
        bot.name = bot.slug.clone();
    }
    if bot.slug.is_empty() && !bot.name.is_empty() {
        bot.slug = sanitize_slug(&bot.name);
    }
    if bot.icon.is_empty() {
        bot.icon = if bot.role == BotRole::ChiefOfStaff { "crown".into() } else { "person.circle".into() };
    }
}

fn apply_routine_field(r: &mut PlaybookRoutine, key: &str, val: &str) {
    match key.to_ascii_lowercase().as_str() {
        "bot" | "owner" | "target" => r.bot_slug = sanitize_slug(&unquote(val)),
        "name" | "title" => r.name = unquote(val),
        "schedule" | "cadence" | "cron" => r.schedule = unquote(val),
        "prompt" | "task" | "instructions" => r.prompt = unquote(val),
        _ => {}
    }
}

fn parse_inline_list(val: &str) -> Vec<String> {
    val.trim()
        .trim_matches(['[', ']'])
        .split(',')
        .map(unquote)
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_markdown_sections(md: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut current_heading: Option<String> = None;
    let mut buf = String::new();
    for line in md.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            if let Some(prev) = current_heading.take() {
                out.push((prev, std::mem::take(&mut buf)));
            }
            current_heading = Some(h.trim().to_string());
        } else if current_heading.is_some() {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    if let Some(prev) = current_heading {
        out.push((prev, buf));
    }
    out
}

/// Applies a parsed [`Playbook`] to the local store:
/// - If `kind == PlaybookKind::Preset`, registers starting-role preset(s) in
///   `presets.json` (`source: "file"`, so bundled skills start switched off).
/// - Otherwise creates the department & bots, installs any inline `skillFiles`
///   switched off (`enabled: false`), attaches routines strictly paused
///   (`enabled: false`), and archives the playbook under `playbooks/`.
pub fn apply_playbook(store: &Store, playbook: &Playbook, default_engine: RuntimeKind, cwd: Option<String>) -> Result<Vec<BotConfig>, String> {
    // Install any inline skillFiles strictly switched off (`enabled: false`).
    for (slug, raw_body) in &playbook.skill_files {
        let saved = skills::save_skill(store, slug, "Imported template skill", raw_body)?;
        skills::save_skill_meta(
            store,
            &saved.id,
            &SkillEntryMeta { enabled: false, assign_all: false, departments: Vec::new() },
        )?;
    }

    if playbook.kind == PlaybookKind::Preset {
        let mut imported = presets::load_imported_presets(store);
        for pb in &playbook.bots {
            let preset_skills: Vec<PresetSkill> = playbook
                .skill_files
                .iter()
                .filter(|(s, _)| pb.skills.is_empty() || pb.skills.contains(s))
                .map(|(s, body)| PresetSkill {
                    name: s.clone(),
                    description: "Bundled preset skill".into(),
                    body: body.clone(),
                })
                .collect();
            let entry = BotPreset {
                id: format!("imported-{}", pb.slug),
                category: if playbook.department.is_empty() { "Imported".into() } else { playbook.department.clone() },
                name: playbook.name.clone(),
                description: if playbook.description.is_empty() { pb.title.clone() } else { playbook.description.clone() },
                bot_name: pb.name.clone(),
                bot_title: pb.title.clone(),
                icon: pb.icon.clone(),
                color: pb.color.clone(),
                soul_md: pb.soul_md.clone(),
                starter_memory: String::new(),
                skills: preset_skills,
                source: "file".into(),
            };
            match imported.iter().position(|x| x.id == entry.id) {
                Some(i) => imported[i] = entry,
                None => imported.push(entry),
            }
        }
        presets::save_imported_presets(store, &imported)?;
        return Ok(Vec::new());
    }

    let mut created = Vec::new();
    let mut slug_to_id = std::collections::HashMap::new();
    for pb in &playbook.bots {
        let mut bot = roster::create_bot(
            store,
            NewBotInput {
                name: pb.name.clone(),
                title: pb.title.clone(),
                department: playbook.department.clone(),
                icon: pb.icon.clone(),
                role: pb.role,
                engine: pb.engine_hint.unwrap_or(default_engine),
                soul_md: pb.soul_md.clone(),
                cwd: cwd.clone(),
                skill_ids: pb.skills.clone(),
            },
        )?;
        if pb.color.is_some() {
            bot.color = pb.color.clone();
            roster::save_bot(store, &bot)?;
        }
        slug_to_id.insert(pb.slug.clone(), bot.id.clone());
        created.push(bot);
    }

    // Attach routines strictly paused (`enabled: false`).
    let first_id = created.first().map(|b| b.id.clone());
    for (idx, r) in playbook.routines.iter().enumerate() {
        let target_id = slug_to_id.get(&r.bot_slug).cloned().or_else(|| first_id.clone());
        if let Some(bot_id) = target_id {
            let mut list = roster::load_routines(store, &bot_id);
            let now = super::now_secs();
            list.push(RoutineSpec {
                id: format!("routine-{}-{}", sanitize_slug(&r.name), idx + 1),
                name: r.name.clone(),
                schedule: r.schedule.clone(),
                when: super::routines::parse_schedule_text(&r.schedule, now),
                prompt: r.prompt.clone(),
                enabled: false,
                last_status: Some("Paused on import".into()),
                created_secs: now,
                updated_secs: now,
                ..RoutineSpec::default()
            });
            roster::save_routines(store, &bot_id, &list)?;
        }
    }

    // Group chats whose members all came in.
    for g in &playbook.groups {
        let members: Vec<String> = g.members.iter().filter_map(|m| slug_to_id.get(m).cloned()).collect();
        if members.is_empty() || members.len() != g.members.len() {
            continue;
        }
        let lead = g.lead.as_ref().and_then(|l| slug_to_id.get(l).cloned());
        let mode = g.mode.as_deref().and_then(super::rooms::RoomRoutingMode::from_id).unwrap_or_default();
        let _ = super::rooms::create_room(store, &g.name, members, lead, mode, g.instructions.clone(), cwd.clone());
    }

    let archive = store.playbooks_dir().join(format!("{}.team.md", sanitize_slug(&playbook.name)));
    let _ = atomic_write(&archive, playbook.raw_markdown.as_bytes());
    Ok(created)
}

/// Copies an exported template folder to `dest` (Save folder…); an existing
/// folder there is refused rather than mixed.
pub fn copy_template_folder(src: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        return Err(format!("{} already exists; choose another folder.", dest.display()));
    }
    fn copy(src: &Path, dst: &Path) -> Result<(), String> {
        fs::create_dir_all(dst).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
            let p = entry.path();
            let to = dst.join(entry.file_name());
            if p.is_dir() {
                copy(&p, &to)?;
            } else if p.is_file() {
                fs::copy(&p, &to).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    copy(src, dest)
}

/// Scrubs API tokens, Bearer headers, PEM blocks, secret assignments, and
/// local home directory paths from exported text, returning `(scrubbed, count)`.
pub fn scrub_secrets(text: &str) -> (String, usize) {
    let mut redactions = 0usize;
    let mut lines_out = Vec::new();
    let mut in_pem = false;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----") {
            in_pem = true;
            redactions += 1;
            lines_out.push("«redacted»".to_string());
            continue;
        }
        if in_pem {
            if trimmed.starts_with("-----END ") && trimmed.contains("PRIVATE KEY-----") {
                in_pem = false;
            }
            continue;
        }

        // Redact explicit key=value / key: value secret lines while keeping the key name.
        if let Some(scrubbed_kv) = scrub_secret_kv_line(line) {
            redactions += 1;
            lines_out.push(scrubbed_kv);
            continue;
        }

        let (step1, c1) = scrub_inline_tokens(line);
        let (step2, c2) = scrub_home_paths(&step1);
        redactions += c1 + c2;
        lines_out.push(step2);
    }

    let mut joined = lines_out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    (joined, redactions)
}

fn scrub_secret_kv_line(line: &str) -> Option<String> {
    for sep in [':', '='] {
        let Some((lhs, rhs)) = line.split_once(sep) else { continue };
        let key_clean = lhs
            .trim()
            .trim_start_matches("export ")
            .trim_matches(['"', '\'', '-', ' '])
            .to_ascii_lowercase();
        let is_secret_key = matches!(
            key_clean.as_str(),
            "api_key"
                | "apikey"
                | "secret"
                | "client_secret"
                | "password"
                | "passwd"
                | "access_token"
                | "auth_token"
                | "private_key"
                | "webhook_secret"
        ) || key_clean.ends_with("_api_key")
            || key_clean.ends_with("_secret")
            || key_clean.ends_with("_token");
        let val = rhs.trim().trim_matches(['"', '\'']);
        if is_secret_key && val.len() >= 6 && !val.starts_with('$') && !val.contains("«redacted»") {
            return Some(format!("{lhs}{sep} «redacted»"));
        }
    }
    None
}

fn scrub_inline_tokens(line: &str) -> (String, usize) {
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AIza",
        "AKIA",
        "glpat-",
    ];
    let mut out = line.to_string();
    let mut count = 0usize;

    // Redact `Bearer <token>` where token >= 10 chars.
    if let Some(idx) = out.find("Bearer ") {
        let start = idx + "Bearer ".len();
        let token_len = out[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .count();
        if token_len >= 10 && !out[start..].starts_with("«redacted»") {
            out.replace_range(start..start + token_len, "«redacted»");
            count += 1;
        }
    }

    for prefix in PREFIXES {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(prefix) {
            let idx = search_from + rel;
            let rest = &out[idx + prefix.len()..];
            let tail_len = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .count();
            if tail_len >= 12 {
                out.replace_range(idx..idx + prefix.len() + tail_len, "«redacted»");
                count += 1;
                search_from = idx + "«redacted»".len();
            } else {
                search_from = idx + prefix.len();
            }
        }
    }
    (out, count)
}

fn scrub_home_paths(line: &str) -> (String, usize) {
    let mut out = line.to_string();
    let mut count = 0usize;
    for marker in ["/Users/", "/home/"] {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(marker) {
            let idx = search_from + rel;
            let after = &out[idx + marker.len()..];
            let user_len = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                .count();
            if user_len > 0 {
                let end = idx + marker.len() + user_len;
                out.replace_range(idx..end, "~");
                count += 1;
                search_from = idx + 1;
            } else {
                search_from = idx + marker.len();
            }
        }
    }
    (out, count)
}

/// Exports a department or single bot to a BotMRR v2 Markdown string (`team.md`
/// or `bot.md`), scrubbing secrets and local paths automatically.
#[cfg(test)]
pub fn export_team_md(department: &str, bots: &[(&BotConfig, String, Vec<RoutineSpec>)]) -> String {
    export_team_md_with_groups(department, bots, &[]).0
}

/// A `team.md` (or `bot.md`) for `bots`, with the group chats whose members
/// are all in `bots`, and how many secret-shaped values were redacted.
pub fn export_team_md_with_groups(department: &str, bots: &[(&BotConfig, String, Vec<RoutineSpec>)], rooms: &[super::rooms::Room]) -> (String, usize) {
    let mut redacted = 0usize;
    let kind = if bots.len() == 1 { PlaybookKind::Bot } else { PlaybookKind::Team };
    let mut out = String::from("---\nversion: 2\n");
    out.push_str(&format!("kind: {}\n", kind.as_str()));
    let title_name = if kind == PlaybookKind::Bot {
        bots[0].0.name.clone()
    } else {
        format!("{department} Team")
    };
    out.push_str(&format!("name: {}\n", yaml_scalar(&title_name)));
    out.push_str(&format!("department: {}\n", yaml_scalar(department)));
    out.push_str("description: Exported from Korupsi Bot\n");
    out.push_str("bots:\n");
    for (bot, _, _) in bots {
        out.push_str(&format!("  - slug: {}\n", yaml_scalar(&bot.id)));
        out.push_str(&format!("    name: {}\n", yaml_scalar(&bot.name)));
        if !bot.title.is_empty() {
            let (clean_title, c) = scrub_secrets(&bot.title);
            redacted += c;
            out.push_str(&format!("    tagline: {}\n", yaml_scalar(clean_title.trim())));
        }
        let role = if bot.role == BotRole::ChiefOfStaff { "chief-of-staff" } else { "member" };
        out.push_str(&format!("    role: {role}\n"));
        out.push_str(&format!("    icon: {}\n", yaml_scalar(&bot.icon)));
        if let Some(color) = &bot.color {
            out.push_str(&format!("    color: {}\n", yaml_scalar(color)));
        }
        if !bot.skill_ids.is_empty() {
            out.push_str(&format!("    skills: [{}]\n", bot.skill_ids.join(", ")));
        }
    }
    let ids: std::collections::HashSet<&str> = bots.iter().map(|(b, _, _)| b.id.as_str()).collect();
    let shared: Vec<&super::rooms::Room> = rooms
        .iter()
        .filter(|r| !r.member_bot_ids.is_empty() && r.member_bot_ids.iter().all(|m| ids.contains(m.as_str())))
        .collect();
    if !shared.is_empty() {
        out.push_str("groups:\n");
        for r in shared {
            out.push_str(&format!("  - name: {}\n", yaml_scalar(&r.name)));
            out.push_str(&format!("    members: [{}]\n", r.member_bot_ids.join(", ")));
            if let Some(lead) = &r.lead_bot_id {
                out.push_str(&format!("    lead: {}\n", yaml_scalar(lead)));
            }
            out.push_str(&format!("    mode: {}\n", r.routing_mode.id()));
            if !r.shared_instructions.trim().is_empty() {
                let (clean, c) = scrub_secrets(r.shared_instructions.trim());
                redacted += c;
                out.push_str(&format!("    instructions: {}\n", yaml_scalar(&clean.replace('\n', " "))));
            }
        }
    }
    let has_routines = bots.iter().any(|(_, _, rs)| !rs.is_empty());
    if has_routines {
        out.push_str("routines:\n");
        for (bot, _, rs) in bots {
            for r in rs {
                let (clean_prompt, c) = scrub_secrets(&r.prompt);
                redacted += c;
                out.push_str(&format!("  - bot: {}\n", yaml_scalar(&bot.id)));
                out.push_str(&format!("    name: {}\n", yaml_scalar(&r.name)));
                out.push_str(&format!("    schedule: {}\n", yaml_scalar(&r.schedule)));
                out.push_str(&format!("    prompt: {}\n", yaml_scalar(clean_prompt.trim())));
            }
        }
    }
    out.push_str("---\n\n");
    for (bot, soul, _) in bots {
        let (clean_soul, c) = scrub_secrets(soul);
        redacted += c;
        out.push_str(&format!("## Bot: {}\n\n{}\n\n", bot.name, clean_soul.trim()));
    }
    (out, redacted)
}

/// Exports a full BotMRR v2 template folder (`<playbooks_dir>/<slug>/`) with
/// `team.md` (or `bot.md`) and enabled `skills/<id>/SKILL.md` (+ safe text
/// companions in `references/` & `scripts/`), omitting disabled skills & unsafe files.
pub fn export_template_folder(store: &Store, label: &str, bots: &[BotConfig]) -> Result<ExportReport, String> {
    if bots.is_empty() {
        return Err("Select at least one bot to export.".into());
    }
    let slug = sanitize_slug(label);
    let pkg_dir = store.playbooks_dir().join(&slug);
    fs::create_dir_all(&pkg_dir).map_err(|e| format!("Failed to create template folder: {e}"))?;

    let mut omitted = Vec::new();
    let mut bundle = Vec::new();
    for bot in bots {
        // Only include enabled skills in exported bot manifests; record disabled skills as omitted.
        let mut exported_bot = bot.clone();
        exported_bot.skill_ids.retain(|s_id| {
            let meta = skills::load_skill_meta(store, s_id);
            if !meta.enabled {
                let note = format!("disabled skill '{s_id}'");
                if !omitted.contains(&note) {
                    omitted.push(note);
                }
                false
            } else {
                true
            }
        });
        bundle.push((exported_bot, roster::read_soul(store, &bot.id), roster::load_routines(store, &bot.id)));
    }
    let refs: Vec<(&BotConfig, String, Vec<RoutineSpec>)> = bundle.iter().map(|(b, s, r)| (b, s.clone(), r.clone())).collect();
    let (md, mut redacted_count) = export_team_md_with_groups(label, &refs, &super::rooms::load_rooms(store));

    let main_file_name = if bots.len() == 1 { "bot.md" } else { "team.md" };
    let md_in_pkg = pkg_dir.join(main_file_name);
    atomic_write(&md_in_pkg, md.as_bytes())?;
    let standalone_md = store.playbooks_dir().join(format!("{slug}.team.md"));
    atomic_write(&standalone_md, md.as_bytes())?;

    // Copy enabled referenced skills into `<pkg>/skills/<skill_id>/`.
    let mut exported_skills = std::collections::BTreeSet::new();
    for (b, _, _) in &bundle {
        for s_id in &b.skill_ids {
            exported_skills.insert(s_id.clone());
        }
    }
    for s_id in exported_skills {
        let src_dir = store.skills_library_dir().join(&s_id);
        let src_md = src_dir.join("SKILL.md");
        let Ok(raw_skill) = fs::read_to_string(&src_md) else { continue };
        let (clean_skill, c) = scrub_secrets(&raw_skill);
        redacted_count += c;
        let dst_dir = pkg_dir.join("skills").join(&s_id);
        fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
        atomic_write(&dst_dir.join("SKILL.md"), clean_skill.as_bytes())?;

        for sub in ["references", "scripts"] {
            let sub_src = src_dir.join(sub);
            if !sub_src.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&sub_src) else { continue };
            for entry in entries.flatten() {
                let p = entry.path();
                let Some(fname) = p.file_name().and_then(|n| n.to_str()) else { continue };
                if !is_safe_export_companion(&p, fname) {
                    omitted.push(format!("{s_id}/{sub}/{fname}"));
                    continue;
                }
                if let Ok(text) = fs::read_to_string(&p) {
                    let (clean, c2) = scrub_secrets(&text);
                    redacted_count += c2;
                    let _ = atomic_write(&dst_dir.join(sub).join(fname), clean.as_bytes());
                } else {
                    omitted.push(format!("{s_id}/{sub}/{fname} (non-UTF8)"));
                }
            }
        }
    }

    Ok(ExportReport {
        folder_path: pkg_dir,
        redacted_count,
        omitted_items: omitted,
    })
}

fn is_safe_export_companion(path: &Path, file_name: &str) -> bool {
    if !path.is_file() {
        return false;
    }
    let lower = file_name.to_ascii_lowercase();
    if lower.starts_with('.')
        || lower.starts_with(".env")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".sqlite")
    {
        return false;
    }
    let Ok(meta) = fs::metadata(path) else { return false };
    meta.len() <= 256 * 1024
}

/// Imports a template folder (`team.md` / `bot.md` / `preset.md` + optional
/// `skills/<id>/` subdirectories). Bundled skills arrive switched **off** and
/// routines arrive **paused**. Returns `(playbook, created_bots, imported_skill_count)`.
pub fn import_template_folder(
    store: &Store,
    dir_path: &Path,
    default_engine: RuntimeKind,
) -> Result<(Playbook, Vec<BotConfig>, usize), String> {
    if !dir_path.is_dir() {
        return Err(format!("'{}' is not a folder.", dir_path.display()));
    }
    let md_path = ["team.md", "bot.md", "preset.md"]
        .iter()
        .map(|f| dir_path.join(f))
        .find(|p| p.is_file())
        .or_else(|| {
            fs::read_dir(dir_path)
                .ok()?
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().and_then(|x| x.to_str()) == Some("md"))
        })
        .ok_or_else(|| format!("No team.md, bot.md, or preset.md found in {}", dir_path.display()))?;

    let mut skill_count = 0usize;
    let skills_dir = dir_path.join("skills");
    if skills_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&skills_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() && p.join("SKILL.md").is_file() {
                    skills::import_skill_file(store, &p)?;
                    skill_count += 1;
                }
            }
        }
    }

    let raw = fs::read_to_string(&md_path).map_err(|e| format!("Failed to read {}: {e}", md_path.display()))?;
    let pb = parse_team_md(&raw)?;
    let created = apply_playbook(store, &pb, default_engine, None)?;
    Ok((pb, created, skill_count))
}

/// Converts a GitHub file URL (`https://github.com/<owner>/<repo>/blob/<ref>/<path>`)
/// or `https://raw.githubusercontent.com/...` URL into a safe raw HTTPS URL.
pub fn normalize_github_raw_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.starts_with('-') {
        return Err("Invalid URL.".into());
    }
    if let Some(rest) = trimmed.strip_prefix("https://raw.githubusercontent.com/") {
        if rest.split('/').count() >= 4 {
            return Ok(trimmed.to_string());
        }
        return Err("Expected https://raw.githubusercontent.com/<owner>/<repo>/<ref>/<path>.".into());
    }
    if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        // <owner> / <repo> / blob / <ref> / <path...>
        if parts.len() >= 5 && (parts[2] == "blob" || parts[2] == "raw") {
            let owner = parts[0];
            let repo = parts[1];
            let git_ref = parts[3];
            let file_path = parts[4..].join("/");
            return Ok(format!("https://raw.githubusercontent.com/{owner}/{repo}/{git_ref}/{file_path}"));
        }
        return Err("Point to a specific .md file on GitHub (e.g. https://github.com/org/repo/blob/main/team.md).".into());
    }
    Err("Only https://github.com/... and https://raw.githubusercontent.com/... URLs are supported.".into())
}

/// Fetches a Markdown playbook from GitHub (8s timeout, ≤ 1 MB).
pub fn fetch_github_playbook(url: &str) -> Result<String, String> {
    let raw_url = normalize_github_raw_url(url)?;
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "8", "--max-filesize", "1048576", "--", &raw_url])
        .output()
        .map_err(|e| format!("Failed to run curl: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Could not fetch GitHub file: {}", stderr.trim()));
    }
    let body = String::from_utf8(out.stdout).map_err(|_| "Downloaded file is not valid UTF-8 Markdown.".to_string())?;
    if body.trim().is_empty() {
        return Err("Downloaded Markdown file is empty.".into());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;

    const SAMPLE_TEAM_MD: &str = r##"---
version: 2
kind: team
name: Product Launch Squad
description: Ships launches cleanly with research and QA
department: Launch
connectors:
  - github
  - linear
bots:
  - slug: chief
    name: Launch Chief
    role: chief-of-staff
    tagline: Coordinates launch milestones
    color: "#2F7FD0"
    skills: [team-handoff, meeting-notes]
  - slug: qa
    name: QA Engineer
    title: Audits regressions
    engine: codex
    skills: [code-review]
routines:
  - bot: chief
    name: Daily Launch Check
    schedule: Weekdays 09:00
    prompt: Check open launch blockers and summarize status.
---

## Bot: Launch Chief
Coordinate every launch step and delegate deep checks to QA Engineer.

## Bot: QA Engineer
Verify tests, edge cases, and release packaging before sign-off.
"##;

    #[test]
    fn parses_applies_and_exports_team_md_with_paused_routines() {
        let pb = parse_team_md(SAMPLE_TEAM_MD).unwrap();
        assert_eq!(pb.version, 2);
        assert_eq!(pb.kind, PlaybookKind::Team);
        assert_eq!(pb.name, "Product Launch Squad");
        assert_eq!(pb.department, "Launch");
        assert_eq!(pb.connectors, vec!["github", "linear"]);
        assert_eq!(pb.bots.len(), 2);
        assert_eq!(pb.bots[0].role, BotRole::ChiefOfStaff);
        assert_eq!(pb.bots[0].color.as_deref(), Some("#2F7FD0"));
        assert_eq!(pb.bots[1].engine_hint, Some(RuntimeKind::Codex));
        assert!(pb.bots[0].soul_md.contains("delegate deep checks"));
        assert_eq!(pb.routines.len(), 1);
        assert!(!pb.routines[0].enabled, "routines must always be paused on import");

        let dir = std::env::temp_dir().join(format!("kbot-playbook-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let created = apply_playbook(&store, &pb, RuntimeKind::Claude, None).unwrap();
        assert_eq!(created.len(), 2);
        let routines = roster::load_routines(&store, &created[0].id);
        assert_eq!(routines.len(), 1);
        assert!(!routines[0].enabled);

        let bundle: Vec<_> = created
            .iter()
            .map(|b| (b, roster::read_soul(&store, &b.id), roster::load_routines(&store, &b.id)))
            .collect();
        let refs: Vec<_> = bundle.iter().map(|(b, s, r)| (*b, s.clone(), r.clone())).collect();
        let exported = export_team_md("Launch", &refs);
        let reparsed = parse_team_md(&exported).unwrap();
        assert_eq!(reparsed.version, 2);
        assert_eq!(reparsed.bots.len(), 2);
        assert_eq!(reparsed.routines.len(), 1);
        assert!(!reparsed.routines[0].enabled);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn group_chats_travel_with_their_members() {
        let dir = std::env::temp_dir().join(format!("kbot-playbook-groups-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        let raw = "---\nversion: 2\nkind: team\nname: Signals\ndepartment: Research\nbots:\n  - slug: scout\n    name: Scout\n  - slug: editor\n    name: Editor\n  - slug: solo\n    name: Solo\ngroups:\n  - key: signals\n    name: Signal Room\n    members:\n      - scout\n      - editor\n    bulletin: Separate evidence from inference.\n    lead: editor\n    mode: lead\n  - name: Ghosts\n    members: [scout, nobody]\n---\n";
        let pb = parse_team_md(raw).unwrap();
        assert_eq!(pb.groups.len(), 2, "{:?}", pb.groups);
        assert_eq!(pb.groups[0].name, "Signal Room");
        assert_eq!(pb.groups[0].members, ["scout", "editor"]);
        assert_eq!(pb.groups[0].lead.as_deref(), Some("editor"));
        let created = apply_playbook(&store, &pb, RuntimeKind::Claude, None).unwrap();
        let rooms = super::super::rooms::load_rooms(&store);
        assert_eq!(rooms.len(), 1, "a group whose members didn't all come in is left out");
        let room = &rooms[0];
        assert_eq!(room.member_bot_ids.len(), 2);
        assert_eq!(room.lead_bot_id.as_deref(), created.iter().find(|b| b.name == "Editor").map(|b| b.id.as_str()));
        assert_eq!(room.routing_mode, super::super::rooms::RoomRoutingMode::Lead);
        assert_eq!(room.shared_instructions, "Separate evidence from inference.");

        // Out again: the group goes with its two bots, not with Solo alone.
        let bundle: Vec<_> = created.iter().map(|b| (b, String::new(), Vec::new())).collect();
        let (md, _) = export_team_md_with_groups("Research", &bundle, &rooms);
        let again = parse_team_md(&md).unwrap();
        assert_eq!(again.groups.len(), 1);
        assert_eq!(again.groups[0].mode.as_deref(), Some("lead"));
        let solo: Vec<_> = bundle.iter().filter(|(b, _, _)| b.name == "Solo").cloned().collect();
        assert!(parse_team_md(&export_team_md_with_groups("Research", &solo, &rooms).0).unwrap().groups.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scrubs_secrets_exports_folder_omitting_disabled_skills_and_imports_safely() {
        let raw = "Use Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9 and sk-ant-api03-1234567890abcdef in /Users/alice/work/app\napi_key: supersecretvalue\n";
        let (clean, count) = scrub_secrets(raw);
        assert!(count >= 4, "clean was: {clean}");
        assert!(!clean.contains("sk-ant-"));
        assert!(!clean.contains("eyJhbGci"));
        assert!(!clean.contains("supersecretvalue"));
        assert!(!clean.contains("/Users/alice"));
        assert!(clean.contains("~/work/app"));

        assert_eq!(
            normalize_github_raw_url("https://github.com/acme/teams/blob/main/eng/team.md").unwrap(),
            "https://raw.githubusercontent.com/acme/teams/main/eng/team.md"
        );
        assert!(normalize_github_raw_url("http://127.0.0.1:8800/hooks/x").is_err());

        let dir = std::env::temp_dir().join(format!("kbot-pkg-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();

        let en_skill = skills::save_skill(&store, "safe-proc", "Enabled skill", "Check logs.").unwrap();
        let dis_skill = skills::save_skill(&store, "draft-proc", "Disabled skill", "Draft.").unwrap();
        skills::save_skill_meta(
            &store,
            &dis_skill.id,
            &SkillEntryMeta { enabled: false, assign_all: false, departments: Vec::new() },
        )
        .unwrap();
        // Drop an unsafe `.pem` file inside `safe-proc/references/` to verify omission.
        let unsafe_pem = store.skills_library_dir().join(&en_skill.id).join("references").join("priv.pem");
        atomic_write(&unsafe_pem, b"secret").unwrap();

        let bot = roster::create_bot(
            &store,
            NewBotInput {
                name: "Ops Bot".into(),
                title: "Ops".into(),
                department: "Ops".into(),
                icon: "checklist".into(),
                role: BotRole::Member,
                engine: RuntimeKind::Claude,
                soul_md: "Token sk-proj-1234567890abcdefghij".into(),
                cwd: None,
                skill_ids: vec![en_skill.id.clone(), dis_skill.id.clone()],
            },
        )
        .unwrap();

        let report = export_template_folder(&store, "Ops", &[bot]).unwrap();
        assert!(report.redacted_count >= 1);
        assert!(report.omitted_items.iter().any(|x| x.contains("draft-proc")));
        assert!(report.omitted_items.iter().any(|x| x.contains("priv.pem")));
        assert!(report.folder_path.join("bot.md").is_file());
        assert!(report.folder_path.join("skills/safe-proc/SKILL.md").is_file());
        assert!(!report.folder_path.join("skills/draft-proc").exists());

        // Import into a second fresh store: bundled skill must arrive switched off!
        let dir2 = std::env::temp_dir().join(format!("kbot-pkg2-{}-{}", std::process::id(), now_secs()));
        let store2 = Store::new(dir2.clone());
        store2.init().unwrap();
        let (_, imported_bots, skill_cnt) = import_template_folder(&store2, &report.folder_path, RuntimeKind::Claude).unwrap();
        assert_eq!(imported_bots.len(), 1);
        assert_eq!(skill_cnt, 1);
        assert!(!skills::load_skill_meta(&store2, "safe-proc").enabled, "imported folder skills must start disabled");

        // Also verify `kind: preset` imports into `presets.json`.
        let preset_md = "---\nversion: 2\nkind: preset\nname: Security Reviewer\ncategory: Security\n---\nAudit auth boundaries.";
        let preset_pb = parse_team_md(preset_md).unwrap();
        assert_eq!(preset_pb.kind, PlaybookKind::Preset);
        let created_from_preset = apply_playbook(&store2, &preset_pb, RuntimeKind::Claude, None).unwrap();
        assert!(created_from_preset.is_empty());
        assert!(presets::load_imported_presets(&store2).iter().any(|p| p.name == "Security Reviewer" && p.source == "file"));

        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(dir2);
    }
}
