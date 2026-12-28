//! Messaging-app Bot Roster screen: pinned bots, department groups, search,
//! live status dots, unread & approval badges, and team/skill shortcuts.

use std::collections::BTreeMap;

use korupsi_plugin_sdk::view::*;

use crate::harness::bot_engine_label;
use crate::state::AppState;
use crate::store::roster::{BotConfig, BotRole};

pub fn render(state: &AppState) -> Node {
    let total_approvals = state.pending_approvals.len();
    let draft_count = state.skill_drafts.len();

    let header = hstack([
        label("Korupsi Bot", "person.3").font("headline"),
        spacer(),
        button(
            &if draft_count > 0 { format!("Skills ({draft_count})") } else { "Skills".into() },
            "open_skills",
        )
        .icon("sparkles")
        .borderless()
        .help("Global skills library & bot-authored skill reviews"),
        button("MCP", "open_mcp_servers")
            .icon("puzzlepiece.extension")
            .borderless()
            .help("Add & manage custom MCP tool servers"),
        button("Threads", "open_all_threads:")
            .icon("bubble.left.and.bubble.right")
            .borderless()
            .help("Browse all threads, folders & search message contents"),
        button(
            &if state.rooms.is_empty() { "Groups".into() } else { format!("Groups ({})", state.rooms.len()) },
            "open_rooms",
        )
        .icon("person.3.sequence")
        .borderless()
        .help("Multi-bot collaboration rooms & Goal Runs"),
        button("Templates", "open_templates")
            .icon("rectangle.stack.person.crop")
            .borderless()
            .help("Ready-made bots, Nib + Vera pair & defaults for new bots"),
        button("Import", "open_playbook_import")
            .icon("square.and.arrow.down")
            .borderless()
            .help("Import a team.md playbook"),
        button(
            &if state.automation_problems > 0 { format!("Automations ({})", state.automation_problems) } else { "Automations".into() },
            "open_automations",
        )
        .icon("clock")
        .borderless()
        .help("Every bot's automations, what's coming up, and runs that need you"),
        button(
            &{
                let waiting = state.pending_approvals.len() + state.credential_requests.iter().filter(|c| !c.fulfilled).count();
                if waiting > 0 { format!("Inbox ({waiting})") } else { "Inbox".into() }
            },
            "open_insights",
        )
        .icon("tray")
        .borderless()
        .help("Inbox, spending caps, vault, activity & external access"),
        button("Settings", "open_settings")
            .icon("gearshape")
            .icon_only()
            .borderless()
            .help("Korupsi Bot settings"),
        button("New Bot", "open_new_bot")
            .icon("plus")
            .prominent()
            .help("Create a new bot on the roster"),
    ])
    .padding(8.0)
    .spacing(6.0);

    let search_bar = hstack([
        text_field("roster_search", "Search bots, departments, or message text…")
            .value(state.roster_search.as_str())
            .on_submit("filter_roster"),
        button("Filter", "filter_roster").icon("magnifyingglass").icon_only().borderless(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let query = state.roster_search.trim().to_lowercase();
    let filtered: Vec<&BotConfig> = state
        .bots
        .iter()
        .filter(|b| !b.archived && !b.hidden_from_sidebar)
        .filter(|b| {
            query.is_empty()
                || b.name.to_lowercase().contains(&query)
                || b.title.to_lowercase().contains(&query)
                || b.department.to_lowercase().contains(&query)
                || b.engine.label().to_lowercase().contains(&query)
        })
        .collect();

    let mut sections: Vec<Node> = Vec::new();

    // Onboarding "Connect an AI" banner when no local engine is ready yet.
    let any_engine_ready = state.engine_status.iter().any(|(_, ready, _)| *ready)
        || !state.config.claude_endpoints.is_empty();
    if !state.engine_status.is_empty() && !any_engine_ready {
        sections.push(section(
            "Connect an AI",
            [
                text("No local AI CLI or custom endpoint was detected yet. Connect Claude Code, Codex, Grok, Antigravity, an ACP CLI, or add a custom API endpoint in Settings to start chatting with your bots.")
                    .font("caption")
                    .foreground("secondary"),
                hstack([
                    button("Connect an AI in Settings", "open_settings").icon("gearshape").prominent(),
                    button("Re-check Local CLIs", "refresh_engines").icon("arrow.clockwise").borderless(),
                    spacer(),
                ])
                .spacing(6.0),
            ],
        ));
    }

    if !query.is_empty() {
        let msg_hits = crate::store::search::search_messages(
            &state.store,
            &state.bots,
            state.roster_search.trim(),
            crate::store::search::SearchScope::AllBots,
            12,
        );
        if !msg_hits.is_empty() {
            let rows: Vec<Node> = msg_hits
                .into_iter()
                .map(|h| {
                    hstack([
                        vstack([
                            text(&format!("{} · #{}", h.bot_name, h.thread_title)).font("headline").max_lines(1),
                            text(&format!("{}: {}", h.author, h.snippet))
                                .font("caption")
                                .foreground("secondary")
                                .max_lines(2),
                        ])
                        .spacing(2.0),
                        spacer(),
                        button("Open", &format!("jump_thread:{}:{}", h.bot_id, h.thread_id)).borderless(),
                    ])
                    .padding(6.0)
                    .spacing(6.0)
                    .background("fill")
                    .corner_radius(8.0)
                })
                .collect();
            sections.push(section("Matching Messages", rows));
        }
    }

    if total_approvals > 0 {
        let mut approval_rows = Vec::new();
        for a in &state.pending_approvals {
            let bot_name = state.bot(&a.bot_id).map(|b| b.name.as_str()).unwrap_or(&a.bot_id);
            approval_rows.push(
                hstack([
                    label(&format!("{bot_name}: {}", a.summary), "hand.raised")
                        .font("caption")
                        .foreground("orange")
                        .max_lines(2),
                    spacer(),
                    button("Open", &format!("open_bot:{}", a.bot_id)).borderless(),
                ])
                .padding(6.0)
                .spacing(6.0),
            );
        }
        sections.push(section(&format!("Needs Approval ({total_approvals})"), approval_rows));
    }

    let pinned: Vec<&BotConfig> = filtered.iter().copied().filter(|b| b.pinned).collect();
    if !pinned.is_empty() {
        sections.push(section("Pinned", pinned.into_iter().map(|b| bot_row(state, b))));
    }

    let roster_meta = crate::store::roster::load_roster(&state.store);
    let mut by_dept: BTreeMap<&str, Vec<&BotConfig>> = BTreeMap::new();
    for b in filtered.iter().copied().filter(|b| !b.pinned) {
        by_dept.entry(b.department.as_str()).or_default().push(b);
    }
    for (dept, bots) in by_dept {
        let dept_paused = roster_meta.paused_departments.iter().any(|d| d.eq_ignore_ascii_case(dept));
        let heading = if dept_paused { format!("{dept} (Paused)") } else { dept.to_string() };
        let mut rows: Vec<Node> = bots.into_iter().map(|b| bot_row(state, b)).collect();
        rows.push(
            hstack([
                spacer(),
                button(&format!("Manage {dept}…"), &format!("open_dept:{dept}"))
                    .icon("folder")
                    .borderless(),
            ])
            .padding(2.0),
        );
        sections.push(section(&heading, rows));
    }

    let archived: Vec<&BotConfig> = state.bots.iter().filter(|b| b.archived).collect();
    if !archived.is_empty() {
        sections.push(section(
            &format!("Archived ({})", archived.len()),
            archived.into_iter().map(|b| {
                hstack([
                    image(&b.icon).foreground("tertiary"),
                    text(&b.name).foreground("secondary").max_lines(1),
                    spacer(),
                    button("Unarchive", &format!("unarchive_bot:{}", b.id)).borderless(),
                ])
                .spacing(6.0)
                .padding(6.0)
                .context_menu([
                    MenuItem::new("Unarchive", format!("unarchive_bot:{}", b.id)).icon("tray.and.arrow.up"),
                    MenuItem::new("Delete", format!("ask_delete_bot:{}", b.id)).icon("trash").destructive(),
                ])
            }),
        ));
    }

    let content = if sections.is_empty() {
        empty_state_with_logo(
            "No Bots Found",
            "assets/logo.png",
            "person.3",
            "Create a bot or import a team.md playbook to build your local AI roster.",
        )
    } else {
        scroll([list(sections)]).padding(4.0)
    };

    let active_count = state.delegations.busy_count();
    let hidden = state.bots.iter().filter(|b| !b.archived && b.hidden_from_sidebar).count();
    let mut footer_items = vec![
        text(&format!(
            "{} bots · {} active · {} skills",
            state.bots.len(),
            active_count,
            state.skills.len()
        ))
        .font("caption")
        .foreground("secondary"),
        spacer(),
    ];
    if hidden > 0 {
        footer_items.push(button(&format!("Show Hidden ({hidden})"), "show_hidden_helper").borderless());
    }
    footer_items.push(
        text(&format!("Max {} concurrent", state.config.max_concurrent_bots))
            .font("caption")
            .foreground("tertiary"),
    );
    let footer = hstack(footer_items).padding(8.0);

    vstack([header, divider(), search_bar, divider(), content, divider(), footer]).spacing(0.0)
}

fn bot_row(state: &AppState, bot: &BotConfig) -> Node {
    let busy = state.live.get(&bot.id).is_some_and(|l| l.busy);
    let pending = state.pending_approvals_count(&bot.id);
    let badge_text = if pending > 0 {
        format!("{pending} approval")
    } else if busy {
        "Working".into()
    } else if bot.unread > 0 {
        format!("{} new", bot.unread)
    } else {
        String::new()
    };

    let subtitle = if !bot.last_preview.is_empty() {
        bot.last_preview.clone()
    } else if !bot.title.is_empty() {
        bot.title.clone()
    } else {
        bot_engine_label(bot)
    };

    let role_prefix = if bot.role == BotRole::ChiefOfStaff { "★ " } else { "" };

    let mut top_row = vec![
        image(&bot.icon).foreground(if busy { "accent" } else if pending > 0 { "orange" } else { "secondary" }),
        text(&format!("{role_prefix}{}", bot.name)).font("headline").max_lines(1),
        spacer(),
    ];
    if !badge_text.is_empty() {
        let color = if pending > 0 { "orange" } else { "accent" };
        top_row.push(text(&badge_text).font("caption").foreground(color));
    }
    top_row.push(
        button("Open", &format!("open_bot:{}", bot.id))
            .icon("chevron.right")
            .icon_only()
            .borderless(),
    );

    let meta = format!("{} · {}", bot_engine_label(bot), subtitle);

    vstack([
        hstack(top_row).spacing(6.0),
        hstack([
            text(&meta).font("caption").foreground("secondary").max_lines(1),
            spacer(),
            button("Chat", &format!("open_bot:{}", bot.id)).borderless(),
            button("Profile", &format!("open_profile:{}", bot.id))
                .icon("slider.horizontal.3")
                .icon_only()
                .borderless(),
        ])
        .spacing(6.0),
    ])
    .id(format!("bot-row-{}", bot.id))
    .spacing(3.0)
    .padding(8.0)
    .background("fill")
    .corner_radius(8.0)
    .context_menu(bot_menu(state, bot))
}

/// A bot's right-click menu: threads,
/// then organizing, then the profile, pausing, sharing, and removal.
pub fn bot_menu(state: &AppState, bot: &BotConfig) -> Vec<MenuItem<'static>> {
    let id = &bot.id;
    let chief = bot.role == BotRole::ChiefOfStaff;
    let mut items = vec![
        MenuItem::new("New Thread", format!("new_thread:{id}")).icon("square.and.pencil"),
        MenuItem::new("New Thread in a Working Folder…", format!("new_thread_in_folder:{id}")).icon("folder"),
        MenuItem::new("Delete This Thread…", format!("ask_clear_thread:{id}")).icon("trash").destructive(),
    ];
    if bot.threads.len() > 1 {
        items.push(MenuItem::new("Delete All Threads…", format!("ask_delete_all_threads:{id}")).icon("trash").destructive());
    }
    items.extend([
        MenuItem::new(if bot.pinned { "Unpin" } else { "Pin" }, format!("toggle_pin:{id}")).icon("pin"),
        MenuItem::new(if chief { "Remove Chief of Staff" } else { "Make Chief of Staff" }, format!("toggle_chief:{id}"))
            .icon("crown"),
    ]);
    for dept in state.departments().into_iter().filter(|d| !d.eq_ignore_ascii_case(&bot.department)) {
        items.push(MenuItem::new(format!("Move to {dept}"), format!("move_bot:{id}:{dept}")).icon("folder.badge.plus"));
    }
    items.push(
        MenuItem::new(if bot.unread > 0 { "Mark as Read" } else { "Mark as Unread" }, format!("toggle_unread:{id}"))
            .icon("bell.badge"),
    );
    if state.bots.iter().any(|b| !b.archived && b.unread > 0) {
        items.push(MenuItem::new("Mark All Conversations as Read", "mark_all_read").icon("checkmark.circle"));
    }
    items.extend([
        MenuItem::new("Edit Profile", format!("open_profile:{id}")).icon("pencil"),
        MenuItem::new("Duplicate", format!("duplicate_bot:{id}")).icon("doc.on.doc"),
        MenuItem::new(if bot.paused { "Resume Bot" } else { "Pause Bot" }, format!("toggle_pause:{id}"))
            .icon(if bot.paused { "play" } else { "pause" }),
        MenuItem::new(if state.config.all_paused { "Resume Every Bot" } else { "Pause Every Bot" }, "toggle_pause_all")
            .icon(if state.config.all_paused { "play" } else { "pause" }),
        MenuItem::new("Publish Bot as team.md", format!("publish_bot:{id}")).icon("square.and.arrow.up"),
        MenuItem::new(format!("Manage {} Department…", bot.department), format!("open_dept:{}", bot.department)).icon("folder"),
        MenuItem::new(format!("Publish {} as team.md", bot.department), format!("export_dept:{}", bot.department))
            .icon("square.and.arrow.up"),
    ]);
    if !bot.archived {
        items.push(MenuItem::new("Copy Chat Link", format!("copy_bot_link:{id}")).icon("link"));
    }
    if bot.session_id.is_some() {
        items.push(MenuItem::new("Copy Conversation ID", format!("copy_session_id:{id}")).icon("doc.on.clipboard"));
    }
    if !chief {
        items.push(MenuItem::new("Archive", format!("archive_bot:{id}")).icon("archivebox"));
    }
    if bot.is_builtin_helper {
        items.push(MenuItem::new("Hide from Sidebar", format!("toggle_hide_bot:{id}")).icon("eye.slash"));
    } else {
        items.push(MenuItem::new("Delete", format!("ask_delete_bot:{id}")).icon("trash").destructive());
    }
    items
}
