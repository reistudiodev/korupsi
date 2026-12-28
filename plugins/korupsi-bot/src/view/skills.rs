//! Global Skills Library (`skills-library/`) & Bot-Authored Skill Review Queue
//! (`skills-review/`), with inline editing and external file reveal.

use korupsi_plugin_sdk::view::*;

use crate::state::AppState;

pub fn render(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Skills Library", "sparkles").font("headline"),
        spacer(),
        button("Import Folder…", "import_skill_folder").icon("folder").borderless(),
        button("Import SKILL.md…", "import_skill_file").icon("square.and.arrow.down").borderless(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections: Vec<Node> = Vec::new();
    sections.push(section(
        "Install from GitHub",
        [
            hstack([
                text_field("skill_github_url", "https://github.com/owner/repo/tree/main/skills/name").on_submit("install_github_skill"),
                button("Install", "install_github_skill").icon("arrow.down.circle"),
            ])
            .spacing(6.0),
            text("A repository, a folder or a SKILL.md. It arrives switched off, after the same safety scan as an import.")
                .font("caption")
                .foreground("secondary"),
        ],
    ));

    // Bot-authored skill drafts waiting for approval.
    if !state.skill_drafts.is_empty() {
        let draft_rows: Vec<Node> = state
            .skill_drafts
            .iter()
            .map(|d| {
                let preview: String = d.body.chars().take(260).collect();
                vstack([
                    hstack([
                        label(&d.name, "sparkles").font("headline").foreground("orange"),
                        spacer(),
                        text("Pending Review").font("caption").foreground("orange"),
                    ]),
                    text(&d.description).font("caption").foreground("secondary"),
                    code(&preview),
                    hstack([
                        button("Approve to Library", &format!("approve_skill_draft:{}", d.id)).prominent(),
                        button("Open File", &format!("open_skill_draft_file:{}", d.id)).borderless(),
                        spacer(),
                        button("Discard", &format!("discard_skill_draft:{}", d.id)).borderless(),
                    ])
                    .spacing(6.0),
                ])
                .padding(8.0)
                .spacing(6.0)
                .background("fill")
                .bordered()
                .corner_radius(8.0)
            })
            .collect();
        sections.push(section(&format!("Bot-Authored Drafts ({})", state.skill_drafts.len()), draft_rows));
    }

    // Inline editor when editing an existing skill.
    if let Some(edit_id) = &state.editing_skill_id {
        if let Some(skill) = state.skills.iter().find(|s| &s.id == edit_id) {
            sections.push(section(
                &format!("Edit Skill: {}", skill.name),
                [
                    text_field("edit_skill_desc", "Short description").value(skill.description.as_str()),
                    text_field("edit_skill_body", "Markdown instructions…").value(skill.body.as_str()).multiline(6),
                    hstack([
                        button("Open File", &format!("open_skill_file:{}", skill.id)).borderless(),
                        spacer(),
                        button("Cancel", "cancel_edit_skill").borderless(),
                        button("Save Changes", &format!("save_skill_edit:{}", skill.id)).prominent(),
                    ])
                    .spacing(6.0),
                ],
            ));
        }
    }

    // Create new skill inline form.
    let create_section = section(
        "Create Skill",
        [
            text_field("new_skill_name", "Skill name (e.g., Release Checklist)"),
            text_field("new_skill_desc", "Short description"),
            text_field("new_skill_body", "Markdown instructions…").multiline(4),
            hstack([
                spacer(),
                button("Save to Library", "create_skill").prominent(),
            ]),
        ],
    );
    sections.push(create_section);

    // Global library listing.
    let depts = state.departments();
    let lib_rows: Vec<Node> = state
        .skills
        .iter()
        .map(|s| {
            let users: Vec<&str> = state
                .bots
                .iter()
                .filter(|b| !b.archived && s.applies_to_bot(&b.department, &b.skill_ids))
                .map(|b| b.name.as_str())
                .collect();
            let usage = if !s.enabled {
                "Switched off — enable after reading SKILL.md".to_string()
            } else if s.assign_all {
                "Assigned to every current and future bot".to_string()
            } else if users.is_empty() {
                "Not assigned to any bot yet".to_string()
            } else {
                format!("Used by: {}", users.join(", "))
            };
            let dept_items: Vec<Node> = depts
                .iter()
                .map(|d| {
                    let on = s.departments.iter().any(|x| x.eq_ignore_ascii_case(d));
                    button(d, &format!("toggle_skill_dept:{}:{d}", s.id)).checked(on)
                })
                .collect();
            let mut rows = vec![
                hstack([
                    text(&format!("/{} · {}", s.slash_name(), s.name)).font("headline"),
                    spacer(),
                    toggle(&format!("skill_on_{}", s.id), if s.enabled { "On" } else { "Off" })
                        .value(s.enabled)
                        .on_change(&format!("toggle_skill_enabled:{}", s.id)),
                    button("Edit", &format!("edit_skill:{}", s.id)).icon("pencil").borderless(),
                    button("Open File", &format!("open_skill_file:{}", s.id)).icon("doc.text").icon_only().borderless(),
                    button("Delete", &format!("delete_skill:{}", s.id)).icon("trash").icon_only().borderless(),
                ])
                .spacing(6.0),
                text(&s.description).font("caption").foreground("secondary"),
                hstack([
                    toggle(&format!("skill_all_{}", s.id), "Assign to all bots")
                        .value(s.assign_all)
                        .checkbox()
                        .on_change(&format!("toggle_skill_all:{}", s.id)),
                    menu("Departments", dept_items).icon("person.2").chip(),
                    spacer(),
                    text(&usage).font("caption").foreground("tertiary"),
                ])
                .spacing(8.0),
            ];
            if !s.extra_files.is_empty() {
                rows.push(
                    text(&format!("Companion files ({}): {}", s.extra_files.len(), s.extra_files.join(", ")))
                        .font("caption")
                        .foreground("tertiary"),
                );
            }
            for warn in &s.warnings {
                rows.push(label(warn, "exclamationmark.triangle").font("caption").foreground("orange"));
            }
            vstack(rows)
                .padding(8.0)
                .spacing(4.0)
                .background("fill")
                .corner_radius(8.0)
        })
        .collect();
    sections.push(section(&format!("Global Library ({})", state.skills.len()), lib_rows));

    let body = scroll([form(sections)]).padding(8.0);
    vstack([header, divider(), body]).spacing(0.0)
}
