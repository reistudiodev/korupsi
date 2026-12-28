//! Ready-made Bot Templates, Starting-role draft review, Nib + Vera pair
//! installer, New-bot defaults editor, and Department management screens.

use agent_runtime::RuntimeKind;
use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::presets::{self, BotPreset};
use crate::store::roster::TrustPolicy;

pub fn render_templates(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Templates & Defaults", "rectangle.stack.person.crop").font("headline"),
        spacer(),
        button("New Blank Bot", "open_new_bot").icon("plus").borderless(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections: Vec<Node> = Vec::new();

    // Draft review card when a preset was selected ("Add opens an editable draft first", bots-and-tasks.mdx).
    if let Some(pid) = &state.selected_preset_id {
        let all = presets::list_all_presets(&state.store);
        if let Some(p) = all.iter().find(|x| &x.id == pid) {
            let engine_opts: Vec<(&str, &str)> = RuntimeKind::ALL.iter().map(|k| (k.id(), k.label())).collect();
            let skill_note = if p.skills.is_empty() {
                "No bundled skills".to_string()
            } else if p.source == "built-in" {
                format!("Includes {} built-in skill(s) (switched on)", p.skills.len())
            } else {
                format!("Includes {} imported skill(s) (added switched off — review in Skills)", p.skills.len())
            };
            sections.push(section(
                &format!("Review Draft · {}", p.name),
                [
                    text_field("preset_bot_name", "Bot name").value(p.bot_name.as_str()),
                    text_field("preset_bot_dept", "Department").value(state.config.new_bot_defaults.department.as_str()),
                    picker("preset_bot_engine", "AI Engine", &engine_opts).value(state.config.default_engine.id()),
                    text(&skill_note).font("caption").foreground("secondary"),
                    code(&p.soul_md),
                    hstack([
                        spacer(),
                        button("Cancel", "cancel_preset_draft").borderless(),
                        button("Create Bot", &format!("confirm_create_preset:{}", p.id)).prominent(),
                    ])
                    .spacing(6.0),
                ],
            ));
        }
    }

    // Featured pair: Nib + Vera (Writer + Checker on separate providers when available).
    sections.push(section(
        "Featured Pair · Work Checked Before It Reaches You",
        [vstack([
            hstack([
                label("Nib + Vera (Writer & Independent Checker)", "checkmark.seal").font("headline"),
                spacer(),
                button("Add Pair", "create_nib_vera_pair").icon("plus").prominent(),
            ]),
            text("Nib edits only what you ask and hands every draft to Vera for up to 3 verification rounds before replying. Vera starts on another connected AI automatically when available.")
                .font("caption")
                .foreground("secondary"),
        ])
        .padding(8.0)
        .spacing(4.0)
        .background("fill")
        .corner_radius(8.0)],
    ));

    // Ready-made presets list.
    let all_presets = presets::list_all_presets(&state.store);
    let preset_rows: Vec<Node> = all_presets
        .iter()
        .map(preset_row)
        .collect();
    sections.push(section(&format!("Ready-Made Bots ({})", preset_rows.len()), preset_rows));

    // Defaults for new bots.
    let defs = &state.config.new_bot_defaults;
    let trust_opts: Vec<(&str, &str)> = TrustPolicy::ALL.iter().map(|t| (t.id(), t.label())).collect();
    sections.push(
        section(
            "Defaults for New Bots",
            [
                text_field("def_bot_dept", "Default department").value(defs.department.as_str()),
                text_field("def_bot_model", "Default model (or \"default\")").value(defs.model.as_str()),
                picker("def_bot_trust", "Default permission trust", &trust_opts).value(defs.trust.id()),
                text_field("def_bot_inst", "Standing instructions appended to new bots (optional)")
                    .value(defs.instructions_prefix.as_str())
                    .multiline(3),
                text_field("def_bot_mem", "Starter memory for new bots (optional)")
                    .value(defs.starter_memory.as_str())
                    .multiline(2),
                hstack([spacer(), button("Save New-Bot Defaults", "save_new_bot_defaults").prominent()]),
            ],
        )
        .footer("Applies only to future bots created with New Bot or Templates; existing bots keep their settings."),
    );

    vstack([header, divider(), scroll([form(sections)]).padding(8.0)]).spacing(0.0)
}

fn preset_row(p: &BotPreset) -> Node {
    let mut actions = vec![button("Review & Add…", &format!("select_preset:{}", p.id)).icon("plus")];
    if p.source != "built-in" {
        actions.push(button("Remove", &format!("remove_preset:{}", p.id)).icon("trash").borderless());
    }
    hstack([
        vstack([
            label(&format!("{} · @{}", p.name, p.bot_name), &p.icon).font("headline"),
            text(&format!("{} — {}", p.category, p.description))
                .font("caption")
                .foreground("secondary")
                .max_lines(2),
        ])
        .spacing(2.0),
        spacer(),
        hstack(actions).spacing(6.0),
    ])
    .padding(8.0)
    .spacing(6.0)
    .background("fill")
    .corner_radius(8.0)
}

/// Department management screen (`Screen::Department`): rename, pause/resume,
/// add/remove member checkboxes, create a bot straight in the department,
/// share as template, or delete (moving members safely to General).
pub fn render_department(state: &AppState, dept: &str) -> Node {
    let roster_meta = crate::store::roster::load_roster(&state.store);
    let is_paused = roster_meta.paused_departments.iter().any(|d| d.eq_ignore_ascii_case(dept));
    let shared_inst = roster_meta.department_instructions.get(dept).cloned().unwrap_or_default();

    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label(&format!("Department · {dept}"), "folder").font("headline"),
        spacer(),
        button(
            if is_paused { "Resume Department" } else { "Pause Department" },
            &format!("toggle_pause_dept:{dept}"),
        )
        .icon(if is_paused { "play.circle" } else { "pause.circle" }),
        button("Share…", &format!("export_dept:{dept}")).icon("square.and.arrow.up").borderless(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections: Vec<Node> = Vec::new();

    if !dept.eq_ignore_ascii_case("General") {
        sections.push(section(
            "Rename Department",
            [
                text_field("dept_rename_to", "New department name").value(dept),
                hstack([
                    spacer(),
                    button("Rename", &format!("rename_dept:{dept}")).prominent(),
                ]),
            ],
        ));
    }

    sections.push(section(
        "Shared Department Instructions",
        [
            text_field("dept_shared_inst", "Standing context shared with every bot in this department…")
                .value(shared_inst.as_str())
                .multiline(4),
            hstack([
                spacer(),
                button("Save Instructions", &format!("save_dept_inst:{dept}")).prominent(),
            ]),
        ],
    ));

    // Add or remove bots: checking moves into `dept`, unchecking moves to `General`.
    let mut member_rows: Vec<Node> = state
        .bots
        .iter()
        .filter(|b| !b.archived)
        .map(|b| {
            let in_dept = b.department.eq_ignore_ascii_case(dept);
            toggle(
                &format!("dept_mem_{}", b.id),
                &format!("{} ({}{})", b.name, b.department, if b.role == crate::store::roster::BotRole::ChiefOfStaff { " · Chief" } else { "" }),
            )
            .value(in_dept)
            .checkbox()
            .on_change(&format!("toggle_dept_member:{dept}:{}", b.id))
        })
        .collect();
    member_rows.push(hstack([
        text_field("dept_quick_bot_name", "New bot name in this department…"),
        button("New Bot Here", &format!("quick_bot_in_dept:{dept}")).icon("plus"),
    ]));
    sections.push(section("Add or Remove Bots", member_rows).footer("Unchecking a bot moves it to General with its conversations intact."));

    if !dept.eq_ignore_ascii_case("General") {
        sections.push(section(
            "Delete Department",
            [
                text("Bots (including archived bots) move to General with their conversations intact. Stop active work first; refused if General already has its own Chief of Staff.")
                    .font("caption")
                    .foreground("secondary"),
                button("Delete Department", &format!("delete_dept:{dept}")).icon("trash").borderless(),
            ],
        ));
    }

    vstack([header, divider(), scroll([form(sections)]).padding(8.0)]).spacing(0.0)
}
