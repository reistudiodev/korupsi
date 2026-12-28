//! Playbook (`team.md`) import preview (with 1-click starter templates),
//! New Bot creation screen, and Global Korupsi Bot settings screen.

use agent_runtime::RuntimeKind;
use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::roster::BotRole;

pub const SAMPLE_ENGINEERING_TEAM: &str = r#"---
name: Engineering Squad
description: Chief of Staff coordinates architecture, implementation, and code reviews
department: Engineering Squad
connectors:
  - github
  - linear
bots:
  - slug: eng-chief
    name: Engineering Chief
    role: chief-of-staff
    title: Breaks down tickets and coordinates specialists
    skills: [team-handoff, meeting-notes]
  - slug: architect
    name: Systems Architect
    title: Designs clean Rust & TypeScript interfaces
    skills: [research-brief]
  - slug: qa-reviewer
    name: QA Reviewer
    title: Audits diffs, edge cases, and regression tests
    skills: [code-review]
routines:
  - bot: eng-chief
    name: Release Readiness Check
    schedule: Weekdays 09:30
    prompt: Review open test failures, unresolved TODOs, and summarize release readiness.
---

## Bot: Engineering Chief
Coordinate engineering milestones. Use `roster_list_bots` and `roster_delegate_task` to hand architecture questions to Systems Architect and diff audits to QA Reviewer, then deliver one unified brief.

## Bot: Systems Architect
Propose simple, maintainable module boundaries and data models. Always cite concrete files and trade-offs.

## Bot: QA Reviewer
Verify edge cases, error paths, concurrency safety, and test coverage before sign-off.
"#;

pub const SAMPLE_RESEARCH_TEAM: &str = r#"---
name: Research & Content Team
description: Deep technical research paired with crisp documentation writing
department: Research & Content
connectors:
  - notion
  - slack
bots:
  - slug: editorial-chief
    name: Editorial Chief
    role: chief-of-staff
    title: Plans briefs and reviews final drafts
    skills: [team-handoff, meeting-notes]
  - slug: researcher
    name: Deep Researcher
    title: Gathers evidence, benchmarks, and citations
    skills: [research-brief]
  - slug: writer
    name: Technical Writer
    title: Turns findings into clear guides and changelogs
    skills: [meeting-notes]
routines:
  - bot: editorial-chief
    name: Weekly Digest
    schedule: Fridays 15:00
    prompt: Gather key decisions from team memories and draft a concise weekly digest.
---

## Bot: Editorial Chief
Own the content brief. Delegate investigation to Deep Researcher and drafting to Technical Writer, then tighten the final piece.

## Bot: Deep Researcher
Investigate thoroughly, separate verified facts from assumptions, and cite every source.

## Bot: Technical Writer
Write clear, direct documentation with working examples and minimal fluff.
"#;

pub fn render_import(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Import & Share Templates (BotMRR v2)", "square.and.arrow.down").font("headline"),
        spacer(),
        button("Import Folder…", "choose_playbook_folder").icon("folder").borderless(),
        button("Choose .md…", "choose_playbook_file").borderless(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let engine_options: Vec<(&str, &str)> = RuntimeKind::ALL.iter().map(|k| (k.id(), k.label())).collect();

    let mut sections = Vec::new();
    if let Some(card) = &state.share_card {
        sections.push(share_card(state, card));
    }
    sections.push(section(
        "Playbook / Template Source",
        [
            text("Import a BotMRR v2 folder (team.md / bot.md / preset.md + skills/), fetch from a GitHub URL, load a starter sample, or paste Markdown below.")
                .font("caption")
                .foreground("secondary"),
            hstack([
                text_field("playbook_github_url", "https://github.com/org/repo/blob/main/team.md"),
                button("Fetch URL", "fetch_playbook_url").icon("arrow.down.circle"),
            ])
            .spacing(6.0),
            hstack([
                button("Sample: Engineering Squad", "load_sample_playbook:engineering").borderless(),
                button("Sample: Research Team", "load_sample_playbook:research").borderless(),
            ])
            .spacing(6.0),
            text_field("playbook_markdown", "---\nname: My Team\nbots:\n  - slug: chief\n    name: Chief of Staff\n    role: chief-of-staff\n---")
                .value(state.playbook_draft_text.as_str())
                .multiline(8),
            hstack([
                picker("playbook_engine", "Default Engine", &engine_options)
                    .value(state.playbook_engine.id())
                    .on_change("set_playbook_engine"),
                spacer(),
                button("Preview Playbook", "preview_playbook").prominent(),
            ])
            .spacing(8.0),
        ],
    ));

    if let Some(pb) = &state.playbook_preview {
        let mut preview_rows = vec![
            text(&format!("{} · v{} {} · {}", pb.name, pb.version, pb.kind.as_str(), pb.department)).font("headline"),
        ];
        if !pb.description.is_empty() {
            preview_rows.push(text(&pb.description).font("caption").foreground("secondary"));
        }
        preview_rows.push(divider());
        preview_rows.push(text(&format!("Bots to Create ({})", pb.bots.len())).font("headline"));
        for b in &pb.bots {
            let badge = if b.role == BotRole::ChiefOfStaff { "Chief of Staff" } else { "Specialist" };
            let eng = b.engine_hint.unwrap_or(state.playbook_engine).label();
            preview_rows.push(
                hstack([
                    image(&b.icon).foreground("accent"),
                    vstack([
                        text(&format!("{} ({badge})", b.name)).font("body"),
                        text(&format!("Engine: {eng} · {}", if b.title.is_empty() { "Custom persona" } else { &b.title }))
                            .font("caption")
                            .foreground("secondary"),
                    ])
                    .spacing(2.0),
                ])
                .spacing(6.0),
            );
        }

        if !pb.connectors.is_empty() {
            preview_rows.push(divider());
            preview_rows.push(
                label(&format!("Connectors Checklist: {}", pb.connectors.join(", ")), "link")
                    .font("caption")
                    .foreground("secondary"),
            );
        }

        if !pb.routines.is_empty() {
            preview_rows.push(divider());
            preview_rows.push(
                label(
                    &format!("Routines ({} — imported PAUSED for safety)", pb.routines.len()),
                    "clock",
                )
                .font("caption")
                .foreground("orange"),
            );
            for r in &pb.routines {
                preview_rows.push(
                    text(&format!("• {} ({}) → @{}", r.name, r.schedule, r.bot_slug))
                        .font("caption")
                        .foreground("secondary"),
                );
            }
        }

        let confirm_label = if pb.kind == crate::store::playbook::PlaybookKind::Preset {
            "Save Template"
        } else {
            "Create Team"
        };
        preview_rows.push(hstack([
            spacer(),
            button(confirm_label, "apply_playbook").icon("checkmark.circle").prominent(),
        ]));
        sections.push(section("Import Preview", preview_rows));
    }

    let body = scroll([form(sections)]).padding(8.0);
    vstack([header, divider(), body]).spacing(0.0)
}

pub fn render_new_bot(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("New Bot", "person.badge.plus").font("headline"),
        spacer(),
        button("Templates…", "open_templates").icon("rectangle.stack.person.crop").borderless(),
        button("Create", "create_bot").prominent(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let engine_options: Vec<(&str, &str)> = RuntimeKind::ALL.iter().map(|k| (k.id(), k.label())).collect();
    let default_dept = if state.config.new_bot_defaults.department.trim().is_empty() {
        "Engineering"
    } else {
        state.config.new_bot_defaults.department.as_str()
    };
    let mut detail_rows = vec![
        text_field("new_bot_name", "Name (e.g., Security Auditor)"),
        text_field("new_bot_title", "Role tagline (e.g., Audits auth & SQL queries)"),
        text_field("new_bot_dept", "Department (e.g., Engineering)").value(default_dept),
        toggle("new_bot_cos", "Chief of Staff (coordinator that delegates to teammates)")
            .value(state.new_bot_role_cos)
            .checkbox()
            .on_change("toggle_new_bot_cos"),
        picker("new_bot_engine", "BYOA Engine", &engine_options)
            .value(state.new_bot_engine.id())
            .on_change("set_new_bot_engine"),
    ];
    if let Some((_, ready, detail)) = state.engine_status.iter().find(|(k, _, _)| *k == state.new_bot_engine) {
        detail_rows.push(
            label(detail, if *ready { "checkmark.circle" } else { "exclamationmark.triangle" })
                .font("caption")
                .foreground(if *ready { "green" } else { "orange" }),
        );
    }

    let body = scroll([form([
        section("Bot Details", detail_rows),
        section(
            "Persona (SOUL.md)",
            [
                text_field("new_bot_soul", "Describe this bot's mission, tone, and operating rules…").multiline(6),
            ],
        )
        .footer("You can edit SOUL.md and MEMORY.md inline in Bot Profile or open them externally anytime."),
    ])])
    .padding(8.0);

    vstack([header, divider(), body]).spacing(0.0)
}

pub fn render_settings(state: &AppState) -> Node {
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Korupsi Bot Settings", "gearshape").font("headline"),
        spacer(),
        button("Save", "save_settings").prominent(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let engine_options: Vec<(&str, &str)> = RuntimeKind::ALL.iter().map(|k| (k.id(), k.label())).collect();
    let max_concurrent_opts: &[(&str, &str)] = &[("2", "2 bots"), ("4", "4 bots"), ("6", "6 bots"), ("8", "8 bots")];
    let max_depth_opts: &[(&str, &str)] = &[("1", "1 hop"), ("2", "2 hops"), ("3", "3 hops"), ("5", "5 hops")];

    let concurrent_str = state.config.max_concurrent_bots.to_string();
    let depth_str = state.config.max_delegation_depth.to_string();
    let retention_str = state.config.closed_thread_retention_days.to_string();
    let retention_opts: &[(&str, &str)] = &[
        ("0", "Off (keep forever)"),
        ("7", "After 7 days"),
        ("30", "After 30 days"),
        ("90", "After 90 days"),
    ];

    let mut status_rows: Vec<Node> = state
        .engine_status
        .iter()
        .map(|(kind, ready, detail)| {
            hstack([
                label(kind.label(), kind.icon()).font("body"),
                spacer(),
                text(detail)
                    .font("caption")
                    .foreground(if *ready { "green" } else { "orange" }),
            ])
        })
        .collect();
    status_rows.push(hstack([
        spacer(),
        button("Re-check Local CLIs", "refresh_engines").icon("arrow.clockwise").borderless(),
    ]));

    let mut ep_rows: Vec<Node> = state
        .config
        .claude_endpoints
        .iter()
        .map(|ep| {
            hstack([
                vstack([
                    text(&ep.name).font("body"),
                    text(&ep.base_url).font("monospaced").foreground("secondary").max_lines(1),
                ])
                .spacing(2.0),
                spacer(),
                button("Remove", &format!("delete_claude_endpoint:{}", ep.id))
                    .icon("trash")
                    .borderless()
                    .destructive(),
            ])
            .spacing(6.0)
        })
        .collect();
    ep_rows.push(text_field("claude_ep_name", "Endpoint name (e.g., LiteLLM, OmniRoute)"));
    ep_rows.push(text_field("claude_ep_url", "ANTHROPIC_BASE_URL (https://… or http://127.0.0.1:…)"));
    ep_rows.push(text_field("claude_ep_key", "API key / auth token (optional, stored in OS Keychain)").secure());
    ep_rows.push(hstack([
        spacer(),
        button("Add Claude Endpoint", "add_claude_endpoint").icon("plus").prominent(),
    ]));

    let mut bp_rows: Vec<Node> = state
        .config
        .browser_profiles
        .iter()
        .flat_map(|bp| {
            let users = state
                .bots
                .iter()
                .filter(|b| b.chrome_profile.as_deref() == Some(&format!("{}{}", crate::browser::BUILTIN_SHARED_PREFIX, bp.id)))
                .count();
            let row = hstack([
                vstack([
                    text(&bp.name).font("body"),
                    text(&format!("Used by {users} bot(s) · id: {}", bp.id)).font("caption").foreground("secondary"),
                ])
                .spacing(2.0),
                spacer(),
                button("Open Window", &format!("open_shared_browser:{}", bp.id)).icon("macwindow").borderless(),
                button("Delete…", &format!("ask_delete_browser_profile:{}", bp.id))
                    .icon("trash")
                    .borderless()
                    .destructive(),
            ])
            .spacing(6.0);
            std::iter::once(row).chain(super::profile_delete_confirm(state, &bp.id))
        })
        .collect();
    bp_rows.push(
        hstack([
            text_field("settings_browser_profile_name", "New shared browser profile name (e.g., Work Scraper)…"),
            button("Add Profile", "create_browser_profile:").icon("plus").prominent(),
        ])
        .spacing(6.0),
    );

    let body = scroll([form([
        section(
            "Harness & Safety Guards",
            [
                picker("cfg_default_engine", "Default Engine", &engine_options).value(state.config.default_engine.id()),
                picker("cfg_max_concurrent", "Max Concurrent Active Bots", max_concurrent_opts).value(concurrent_str.as_str()),
                picker("cfg_max_depth", "Max Delegation Depth", max_depth_opts).value(depth_str.as_str()),
                toggle("cfg_skill_authoring", "Bots may write their own skills")
                    .value(state.config.skill_authoring)
                    .checkbox(),
                toggle("cfg_suggest_replies", "Suggest my next message")
                    .value(state.config.suggest_replies)
                    .checkbox()
                    .help("After a reply, a one-line suggestion of what you might send next, above the message box. The last exchange goes to the fast helper model (OpenRouter), which needs its key."),
                toggle("cfg_auto_learn", "Learn skills automatically")
                    .value(state.config.auto_learn_skills)
                    .checkbox()
                    // Its drafts are skills the bots write.
                    .disabled(!state.config.skill_authoring)
                    .help("After a task that took many steps, the bot looks back at it in the background and drafts a skill for your review when it found a repeatable procedure. Needs \"Bots may write their own skills\"."),
                picker(
                    "cfg_dept_sharing",
                    "Share learned skills with the department",
                    &[("off", "Off"), ("ask", "Ask"), ("automatic", "Automatic")],
                )
                .value(state.config.department_skill_sharing.id()),
                toggle("cfg_webhooks", "Enable local webhook receiver (127.0.0.1)")
                    .value(state.config.webhooks_enabled)
                    .checkbox(),
                picker("cfg_thread_retention_days", "Auto-delete closed threads", retention_opts)
                    .value(retention_str.as_str())
                    .help("Closed threads older than this are removed automatically. Main and pinned threads are never deleted."),
            ],
        )
        .footer("Cycle detection (A -> B -> A) is always enforced to prevent infinite delegation loops."),
        section("Detected Local BYOA Runtimes", status_rows),
        section("Claude Custom Endpoints (ANTHROPIC_BASE_URL)", ep_rows)
            .footer("Route Claude Code bots through LiteLLM, OmniRoute, or a corporate proxy while keeping native Claude tools (Bash, Read, Edit)."),
        section("Shared Built-in Browser Profiles", bp_rows)
            .footer("Multiple bots assigned to the same shared profile share one isolated Chrome folder, cookies, and saved logins."),
        section(
            "Custom Executable Paths (Optional)",
            [
                text_field("cli_path_claude", "Claude Code binary path (blank = auto)").value(state.config.cli_paths.get("claude").map_or("", String::as_str)),
                text_field("cli_path_codex", "Codex CLI binary path (blank = auto)").value(state.config.cli_paths.get("codex").map_or("", String::as_str)),
                text_field("cli_path_grok", "Grok Build binary path (blank = auto)").value(state.config.cli_paths.get("grok").map_or("", String::as_str)),
                text_field("cli_path_antigravity", "Antigravity (`agy`) binary path (blank = auto)").value(state.config.cli_paths.get("antigravity").map_or("", String::as_str)),
                text_field("cli_path_acp", "Default ACP CLI binary path (blank = auto)").value(state.config.cli_paths.get("acp").map_or("", String::as_str)),
            ],
        )
        .footer("Blank uses the CLI found on your PATH."),
        section("CLI Engines", cli_rows(state))
            .footer("Updates run only when you press Update, with the CLI's own update command, and never while a bot is working."),
        section("About Me", about_me_rows(state))
            .footer("Every bot reads this. Bots add what they learn about you (dated lines); Forget removes a learned fact and keeps it from coming back."),
        section(
            "Local-First Data Folder",
            [
                text(&state.store.root().display().to_string()).font("monospaced").selectable(),
                hstack([
                    button("Reveal Data Folder", "reveal_data_dir").icon("folder"),
                    spacer(),
                ]),
                text("All bot configs, SOUL.md, MEMORY.md, transcripts, skills, and playbooks stay locally on your machine. API keys stay in your OS Keychain.")
                    .font("caption")
                    .foreground("secondary"),
            ],
        ),
    ])])
    .padding(8.0);

    vstack([header, divider(), body]).spacing(0.0)
}

/// Each engine CLI: installed version, newest release, and Update / Copy Install Command.
fn cli_rows(state: &AppState) -> Vec<Node> {
    let mut rows: Vec<Node> = Vec::new();
    if state.cli_rows.is_empty() {
        rows.push(text(if state.cli_checking { "Checking the engine CLIs…" } else { "Not checked yet." }).font("caption").foreground("secondary"));
    }
    for r in &state.cli_rows {
        let (status, color) = match (&r.path, &r.version) {
            (None, _) => ("Not installed".to_string(), "secondary"),
            (Some(_), v) if r.update_available() => (
                format!("{} → {} available", v.as_deref().unwrap_or("?"), r.latest.as_deref().unwrap_or("?")),
                "orange",
            ),
            (Some(_), Some(v)) if r.latest.is_some() => (format!("{v} · up to date"), "green"),
            (Some(_), Some(v)) => (v.clone(), "green"),
            (Some(_), None) => ("Installed (version unknown)".to_string(), "green"),
        };
        let action = if state.cli_updating.as_deref() == Some(r.id.as_str()) {
            text("Updating…").font("caption").foreground("secondary")
        } else if r.path.is_none() {
            button("Copy Install Command", &format!("copy_cli_install:{}", r.id)).icon("doc.on.doc").borderless()
        } else if let Some(note) = &r.note {
            text(note).font("caption").foreground("tertiary")
        } else if r.update.is_some() {
            let b = button("Update", &format!("update_cli:{}", r.id)).icon("arrow.down.circle");
            if r.update_available() { b.prominent() } else { b.borderless() }
        } else {
            text(&r.install).font("caption").foreground("tertiary").max_lines(1)
        };
        let mut info = vec![text(&r.label).font("body"), text(&status).font("caption").foreground(color)];
        if let Some(p) = &r.path {
            info.push(text(&p.display().to_string()).font("caption").foreground("tertiary").max_lines(1));
        }
        rows.push(hstack([vstack(info).spacing(1.0), spacer(), action]).spacing(6.0));
    }
    rows.push(hstack([
        spacer(),
        button(if state.cli_checking { "Checking…" } else { "Check for Updates" }, "check_cli_versions")
            .icon("arrow.clockwise")
            .borderless(),
    ]));
    rows
}

/// What a just-exported template holds, and where it can go: a folder, or a
/// GitHub repository (a branch with a pull request, or straight on main).
fn share_card(state: &AppState, card: &crate::state::ShareCard) -> Node {
    let mut rows: Vec<Node> = Vec::new();
    let pb = card.playbook.as_ref();
    let bots: Vec<String> = pb.map(|p| p.bots.iter().map(|b| b.name.clone()).collect()).unwrap_or_default();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut holds = vec![plural(bots.len(), "bot", "bots"), plural(card.skills, "skill", "skills")];
    if let Some(p) = pb {
        if !p.routines.is_empty() {
            holds.push(format!("{} (arrive paused)", plural(p.routines.len(), "routine", "routines")));
        }
        if !p.groups.is_empty() {
            holds.push(plural(p.groups.len(), "group chat", "group chats"));
        }
    }
    rows.push(text(&format!("{} · {}", bots.join(", "), holds.join(" · "))).font("caption"));
    rows.push(
        text("Left out of every template: conversations, memory, folders, model choices, approval settings, and any keys or passwords.")
            .font("caption")
            .foreground("secondary"),
    );
    if card.report.redacted_count > 0 {
        rows.push(
            text(&format!("Removed {} value(s) that looked like keys or passwords.", card.report.redacted_count))
                .font("caption")
                .foreground("orange"),
        );
    }
    if !card.report.omitted_items.is_empty() {
        rows.push(text(&format!("Left out: {}", card.report.omitted_items.join(", "))).font("caption").foreground("secondary").max_lines(3));
    }
    rows.push(
        hstack([
            button("Save Folder…", "share_save_folder").icon("folder"),
            button("Show in Finder", "share_reveal").borderless(),
            button("Copy Path", "share_copy_path").icon("doc.on.doc").borderless(),
            spacer(),
            button("Done", "share_dismiss").borderless(),
        ])
        .spacing(6.0),
    );

    // Publish to the person's own repository.
    let mut publish = vec![
        text_field("share_repo", "owner/repo (or a Git URL)").value(state.config.share_repo.as_str()),
        text_field("share_repo_folder", "Folder in the repository (optional, e.g. teams)").value(state.config.share_repo_folder.as_str()),
        toggle("share_direct", "Commit straight to the default branch (instead of a pull request)").checkbox(),
    ];
    let publish_row = if card.publishing {
        hstack([text("Publishing…").font("caption").foreground("secondary"), spacer()])
    } else {
        hstack([
            button("Upload on GitHub…", "share_upload_page").borderless(),
            spacer(),
            button("Publish", "share_publish").icon("arrow.up.circle").prominent(),
        ])
        .spacing(6.0)
    };
    publish.push(publish_row);
    if let Some(e) = &card.publish_error {
        publish.push(text(e).font("caption").foreground("red").max_lines(3));
    }
    if let Some(p) = &card.published {
        let what = if p.pull_request { format!("Pull request opened from {}.", p.branch) } else { format!("Committed on {}.", p.branch) };
        publish.push(text(&what).font("caption").foreground("green"));
        if let Some(url) = &p.url {
            publish.push(text(url).font("caption").foreground("secondary").selectable().max_lines(1));
            publish.push(
                hstack([
                    spacer(),
                    button("Copy Link", "share_copy_link").icon("doc.on.doc").borderless(),
                    button("View on GitHub", "share_open_link").icon("safari"),
                ])
                .spacing(6.0),
            );
        }
    }
    publish.push(
        text("Uses your own git and GitHub CLI sign-in (`gh auth login`); Korupsi Bot never sees the token.")
            .font("caption")
            .foreground("tertiary"),
    );
    rows.push(section("PUBLISH TO A REPOSITORY", publish));
    section(&format!("Share “{}”", card.label), rows).subtitle(&card.report.folder_path.display().to_string())
}

/// About me: the person's own text, the facts bots learned, and what they asked to forget.
fn about_me_rows(state: &AppState) -> Vec<Node> {
    use crate::store::about_me;
    let profile = about_me::read(&state.store);
    let mut rows = vec![
        text_field("about_me_text", "Who you are, your work, how you like bots to work with you…").value(profile.as_str()).multiline(6),
        hstack([spacer(), button("Save About Me", "save_about_me").prominent()]),
    ];
    let learned: Vec<(usize, &str)> = profile.lines().enumerate().filter(|(_, l)| about_me::is_learned(l)).collect();
    if !learned.is_empty() {
        rows.push(text("LEARNED FROM CHATS").font("caption").foreground("secondary"));
        for (i, line) in learned {
            let who = line.split(" · ").take(2).collect::<Vec<_>>().join(" · ").trim_start_matches("- ").to_string();
            rows.push(
                hstack([
                    text(about_me::learned_fact(line)).subtitle(&who),
                    spacer(),
                    button("Forget", &format!("forget_about_me_line:{i}")).borderless().destructive(),
                ])
                .spacing(6.0),
            );
        }
    }
    let blocked = about_me::forgotten_terms(&state.store);
    if !blocked.is_empty() {
        rows.push(text("NEVER LEARNED AGAIN").font("caption").foreground("secondary"));
        for t in blocked {
            rows.push(hstack([text(&t).font("caption"), spacer(), button("Remember Again", &format!("unforget_about_me:{t}")).borderless()]).spacing(6.0));
        }
    }
    rows
}
