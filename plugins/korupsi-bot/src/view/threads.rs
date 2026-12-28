//! All Threads, Thread Folders & Full-Text Conversation Search screen
//! (`Screen::Threads`).

use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::roster::BotConfig;
use crate::store::search::{self, SearchScope};
use crate::store::threads::{self, ThreadMeta};

pub fn render(state: &AppState, filter_bot_id: Option<&str>) -> Node {
    let all_bots: Vec<&BotConfig> = state.bots.iter().filter(|b| !b.archived).collect();
    let bot_items: Vec<Node> = std::iter::once(button("All bots", "open_all_threads:").checked(filter_bot_id.is_none()))
        .chain(all_bots.iter().map(|b| {
            button(&b.name, &format!("open_all_threads:{}", b.id))
                .icon(&b.icon)
                .checked(filter_bot_id == Some(b.id.as_str()))
        }))
        .collect();
    let bot_label = filter_bot_id
        .and_then(|id| state.bot(id).map(|b| b.name.clone()))
        .unwrap_or_else(|| "All bots".into());

    let back_action = match filter_bot_id {
        Some(id) => format!("open_bot:{id}"),
        None => "open_roster".to_string(),
    };
    let header = hstack([
        button("Back", &back_action).icon("chevron.left").borderless(),
        label("Threads & Search", "bubble.left.and.bubble.right").font("headline"),
        spacer(),
        menu(&bot_label, bot_items).icon("person.2").chip(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let search_bar = hstack([
        text_field("threads_search_q", "Search thread titles or message text (including CJK)…")
            .value(state.threads_search_query.as_str())
            .on_submit("run_threads_search"),
        button("Search", "run_threads_search").icon("magnifyingglass").prominent(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections: Vec<Node> = Vec::new();
    let q = state.threads_search_query.trim();

    if !q.is_empty() {
        let scope = match filter_bot_id {
            Some(id) => SearchScope::BotThreads(id),
            None => SearchScope::AllBots,
        };
        let hits = search::search_messages(&state.store, &state.bots, q, scope, 30);
        let hit_rows: Vec<Node> = if hits.is_empty() {
            vec![text("No matching messages found.").font("caption").foreground("secondary")]
        } else {
            hits.into_iter()
                .map(|h| {
                    vstack([
                        hstack([
                            text(&format!("{} · #{}", h.bot_name, h.thread_title)).font("headline").max_lines(1),
                            spacer(),
                            button("Open", &format!("jump_thread:{}:{}", h.bot_id, h.thread_id))
                                .icon("arrow.right.circle")
                                .borderless(),
                        ]),
                        text(&format!("{}: {}", h.author, h.snippet))
                            .font("caption")
                            .foreground("secondary")
                            .max_lines(2),
                    ])
                    .padding(6.0)
                    .spacing(2.0)
                    .background("fill")
                    .corner_radius(8.0)
                })
                .collect()
        };
        sections.push(section("Matching Messages", hit_rows));
    }

    // Rename inline editor when renaming a thread.
    if let Some((r_bot, r_tid)) = &state.renaming_thread {
        if let Some(t) = state.bot(r_bot).and_then(|b| b.threads.iter().find(|t| t.id == *r_tid)) {
            sections.push(section(
                "Rename Thread",
                [
                    text_field("rename_thread_title", "Thread title").value(t.title.as_str()),
                    hstack([
                        spacer(),
                        button("Cancel", "cancel_rename_thread").borderless(),
                        button("Save Title", &format!("save_rename_thread:{r_bot}:{r_tid}")).prominent(),
                    ])
                    .spacing(6.0),
                ],
            ));
        }
    }

    let bots_to_show: Vec<&BotConfig> = all_bots
        .into_iter()
        .filter(|b| filter_bot_id.is_none_or(|id| id == b.id))
        .collect();

    let now = crate::store::now_secs();
    for bot in bots_to_show {
        let main_id = threads::main_thread_id(bot);
        let mut rows: Vec<Node> = Vec::new();

        // Create folder row when viewing a single bot (or compactly per bot).
        if filter_bot_id.is_some() {
            rows.push(
                hstack([
                    text_field(&format!("new_folder_name_{}", bot.id), "New thread folder name (e.g., Email)…"),
                    button("New Folder", &format!("create_thread_folder:{}", bot.id)).icon("folder.badge.plus"),
                ])
                .spacing(6.0),
            );
        }

        // Folder groups first.
        for folder in &bot.thread_folders {
            let in_folder: Vec<&ThreadMeta> = threads::ordered(bot)
                .into_iter()
                .filter(|t| !t.closed && !threads::is_snoozed(t, now) && t.folder_id.as_deref() == Some(folder.id.as_str()))
                .filter(|t| q.is_empty() || t.title.to_lowercase().contains(&q.to_lowercase()))
                .collect();
            let mut f_rows: Vec<Node> = in_folder.into_iter().map(|t| thread_row(state, bot, t, main_id, now)).collect();
            f_rows.push(hstack([
                spacer(),
                button("Ungroup & Remove Folder", &format!("delete_thread_folder:{}:{}", bot.id, folder.id))
                    .icon("trash")
                    .borderless(),
            ]));
            rows.push(disclosure(&format!("📁 {}", folder.name), f_rows).expanded().id(format!("fld-{}-{}", bot.id, folder.id)));
        }

        // Ungrouped active threads.
        for t in threads::ordered(bot)
            .into_iter()
            .filter(|t| !t.closed && !threads::is_snoozed(t, now) && t.folder_id.is_none())
            .filter(|t| q.is_empty() || t.title.to_lowercase().contains(&q.to_lowercase()))
        {
            rows.push(thread_row(state, bot, t, main_id, now));
        }

        // Snoozed threads.
        let snoozed: Vec<&ThreadMeta> = threads::ordered(bot)
            .into_iter()
            .filter(|t| !t.closed && threads::is_snoozed(t, now))
            .filter(|t| q.is_empty() || t.title.to_lowercase().contains(&q.to_lowercase()))
            .collect();
        if !snoozed.is_empty() {
            let s_rows: Vec<Node> = snoozed.iter().map(|t| thread_row(state, bot, t, main_id, now)).collect();
            rows.push(disclosure(&format!("{} snoozed thread(s)", snoozed.len()), s_rows).id(format!("snoozed-{}", bot.id)));
        }

        // Folded closed threads ("N closed threads", DESIGN.md §6).
        let closed: Vec<&ThreadMeta> = threads::ordered(bot).into_iter().filter(|t| t.closed).collect();
        if !closed.is_empty() {
            let mut c_rows: Vec<Node> = closed.iter().map(|t| thread_row(state, bot, t, main_id, now)).collect();
            c_rows.push(hstack([
                spacer(),
                button("Delete Closed Conversations", &format!("delete_closed_threads:{}", bot.id))
                    .icon("trash")
                    .borderless(),
            ]));
            rows.push(disclosure(&format!("{} closed thread(s)", closed.len()), c_rows).id(format!("closed-{}", bot.id)));
        }

        sections.push(section(&bot.name, rows));
    }

    vstack([header, divider(), search_bar, divider(), scroll([form(sections)]).padding(8.0)]).spacing(0.0)
}

fn thread_row(state: &AppState, bot: &BotConfig, t: &ThreadMeta, main_id: &str, now: u64) -> Node {
    let is_main = t.id == main_id;
    let is_open = t.id == bot.thread_id;
    let lane_key = crate::state::thread_lane_key(&bot.id, &t.id);
    let is_working = if is_open {
        state.live.get(&bot.id).is_some_and(|l| l.busy)
    } else {
        state.live.get(&lane_key).is_some_and(|l| l.busy)
    };
    let mut badges = Vec::new();
    if is_main {
        badges.push("main");
    }
    if is_open {
        badges.push("open");
    }
    if is_working {
        badges.push("working");
    }
    if t.pinned {
        badges.push("pinned");
    }
    if t.closed {
        badges.push("closed");
    }
    if threads::is_snoozed(t, now) {
        badges.push("snoozed");
    }
    if let Some(m) = &t.model_override {
        badges.push(m.as_str());
    }
    let meta = if badges.is_empty() { String::new() } else { format!(" ({})", badges.join(" · ")) };

    let mut folder_items: Vec<Node> = vec![
        button("No folder", &format!("move_thread_folder:{}:{}:", bot.id, t.id)).checked(t.folder_id.is_none()),
    ];
    for f in &bot.thread_folders {
        folder_items.push(
            button(&f.name, &format!("move_thread_folder:{}:{}:{}", bot.id, t.id, f.id))
                .checked(t.folder_id.as_deref() == Some(f.id.as_str())),
        );
    }

    let mut menu_items: Vec<Node> = vec![
        button("Rename…", &format!("start_rename_thread:{}:{}", bot.id, t.id)).icon("pencil"),
        button(
            if t.pinned { "Unpin" } else { "Pin" },
            &format!("toggle_thread_pin:{}:{}", bot.id, t.id),
        )
        .icon("pin"),
    ];
    if !is_main {
        menu_items.push(button("Set as Main Thread", &format!("set_main_thread:{}:{}", bot.id, t.id)).icon("star"));
    }
    menu_items.push(
        button(
            if t.closed { "Reopen Conversation" } else { "Close Conversation" },
            &format!("toggle_close_thread:{}:{}", bot.id, t.id),
        )
        .icon("archivebox"),
    );
    if threads::is_snoozed(t, now) {
        menu_items.push(button("Unsnooze", &format!("unsnooze_thread:{}:{}", bot.id, t.id)).icon("bell"));
    } else if !t.closed {
        menu_items.push(button("Snooze 1 Hour", &format!("snooze_thread:{}:{}:1", bot.id, t.id)).icon("moon.zzz"));
        menu_items.push(button("Snooze 24 Hours", &format!("snooze_thread:{}:{}:24", bot.id, t.id)).icon("moon.zzz"));
    }
    menu_items.push(button("Copy Chat Link", &format!("copy_thread_link:{}:{}", bot.id, t.id)).icon("link"));
    if t.model_override.is_some() {
        menu_items.push(
            button(&format!("Use {}'s Model", bot.name), &format!("clear_thread_model:{}:{}", bot.id, t.id)).icon("sparkles"),
        );
    }
    menu_items.push(divider());
    menu_items.push(button("Delete Thread…", &format!("ask_delete_thread:{}:{}", bot.id, t.id)).icon("trash"));

    hstack([
        vstack([
            text(&format!("#{}{meta}", t.title)).font("body").max_lines(1),
            text(if t.preview.is_empty() { "No messages yet" } else { &t.preview })
                .font("caption")
                .foreground("secondary")
                .max_lines(1),
        ])
        .spacing(2.0),
        spacer(),
        if !bot.thread_folders.is_empty() {
            menu("Folder", folder_items).icon("folder").chip()
        } else {
            spacer()
        },
        menu("More", menu_items).icon("ellipsis.circle").chip(),
        if is_working {
            button("Stop", &format!("stop_thread:{}:{}", bot.id, t.id)).icon("stop.circle").borderless()
        } else {
            spacer()
        },
        button("Open", &format!("jump_thread:{}:{}", bot.id, t.id)).prominent(),
    ])
    .padding(6.0)
    .spacing(6.0)
    .background("fill")
    .corner_radius(8.0)
}
