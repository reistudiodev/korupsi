//! Multi-Bot Groups / Rooms screen (`Screen::Rooms`), featuring a Group list,
//! New Group creator, and split **Group Thread Feed + Active ForkPanel** layout
//!  with collapsed `Worked for…` summaries, `@mention` / `Lead` /
//! `Everyone` / `Auto` routing modes, `stop @Bot` / `resume` controls, and Goal Run.

use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::rooms::{self, Room, RoomRoutingMode};

pub fn render(state: &AppState, selected_room_id: Option<&str>) -> Node {
    let rooms = &state.rooms;
    let active_room = selected_room_id
        .and_then(|id| rooms.iter().find(|r| r.id == id))
        .or_else(|| rooms.first());

    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Groups & Rooms", "person.3.sequence").font("headline"),
        spacer(),
        button("New Group", "open_new_room_form").icon("plus").prominent(),
    ])
    .padding(8.0)
    .spacing(6.0);

    if state.creating_room || active_room.is_none() {
        return vstack([header, divider(), render_create_or_list(state, rooms)]).spacing(0.0);
    }

    let Some(room) = active_room else {
        return vstack([header, divider(), empty_state("No Groups Yet", "person.3", "Create a group to have multiple bots collaborate in one room.")]).spacing(0.0);
    };

    render_open_room(state, header, room)
}

fn render_create_or_list(state: &AppState, rooms: &[Room]) -> Node {
    let mut sections: Vec<Node> = Vec::new();
    if !rooms.is_empty() {
        let rows: Vec<Node> = rooms
            .iter()
            .map(|r| {
                hstack([
                    vstack([
                        text(&r.name).font("headline"),
                        text(&format!("{} member(s) · {}", r.member_bot_ids.len(), r.routing_mode.label()))
                            .font("caption")
                            .foreground("secondary"),
                    ])
                    .spacing(2.0),
                    spacer(),
                    button("Open", &format!("open_room:{}", r.id)).prominent(),
                    button("Delete", &format!("delete_room:{}", r.id)).icon("trash").icon_only().borderless(),
                ])
                .spacing(6.0)
            })
            .collect();
        sections.push(section("Existing Groups", rows));
    }

    let active_bots: Vec<_> = state.bots.iter().filter(|b| !b.archived).collect();
    let mode_opts: Vec<(&str, &str)> = RoomRoutingMode::ALL.iter().map(|m| (m.id(), m.label())).collect();
    let lead_opts: Vec<(&str, &str)> = active_bots.iter().map(|b| (b.id.as_str(), b.name.as_str())).collect();

    let mut form_rows: Vec<Node> = vec![
        text_field("new_room_name", "Group Name (e.g., Release War Room, Editorial Desk)"),
        picker("new_room_mode", "Responder Mode", &mode_opts).value("auto"),
    ];
    if !lead_opts.is_empty() {
        form_rows.push(picker("new_room_lead", "Lead Bot", &lead_opts).value(lead_opts[0].0));
    }
    form_rows.push(text_field("new_room_inst", "Shared group instructions (optional)").multiline(3));
    for b in &active_bots {
        form_rows.push(
            toggle(&format!("new_room_mem_{}", b.id), &format!("{} ({})", b.name, b.department))
                .value(true)
                .checkbox(),
        );
    }
    form_rows.push(
        hstack([
            if !rooms.is_empty() {
                button("Cancel", "cancel_new_room").borderless()
            } else {
                spacer()
            },
            spacer(),
            button("Create Group", "create_room").icon("checkmark").prominent(),
        ])
        .spacing(6.0),
    );
    sections.push(section("Create Multi-Bot Group", form_rows));

    scroll([form(sections)]).padding(10.0)
}

fn render_open_room(state: &AppState, header: Node, room: &Room) -> Node {
    let room_items: Vec<Node> = state
        .rooms
        .iter()
        .map(|r| button(&r.name, &format!("open_room:{}", r.id)).checked(r.id == room.id))
        .collect();
    let mode_items: Vec<Node> = RoomRoutingMode::ALL
        .iter()
        .map(|m| {
            button(m.label(), &format!("set_room_mode:{}:{}", room.id, m.id()))
                .checked(*m == room.routing_mode)
        })
        .collect();
    let thread_items: Vec<Node> = room
        .threads
        .iter()
        .map(|t| button(&t.title, &format!("open_room_thread:{}:{}", room.id, t.id)).checked(t.id == room.open_thread_id))
        .collect();
    let cur_thread_title = room
        .threads
        .iter()
        .find(|t| t.id == room.open_thread_id)
        .map_or("General", |t| t.title.as_str());

    let group_cost_usd: f64 = room
        .member_bot_ids
        .iter()
        .filter_map(|id| state.bot(id).map(|b| b.total_cost_usd))
        .sum();
    let mut subbar_items: Vec<Node> = vec![
        menu(&room.name, room_items).icon("person.3").chip(),
        menu(cur_thread_title, thread_items).icon("bubble.left.and.bubble.right").chip(),
        button("New Topic", &format!("new_room_thread:{}", room.id))
            .icon("plus.bubble")
            .icon_only()
            .borderless()
            .help("Start a parallel topic in this group"),
        spacer(),
    ];
    if group_cost_usd > 0.0 {
        subbar_items.push(
            text(&format!("Group ${group_cost_usd:.4}"))
                .font("caption")
                .foreground("tertiary"),
        );
    }
    subbar_items.push(menu(room.routing_mode.label(), mode_items).icon("arrow.triangle.branch").chip());
    let subbar = hstack(subbar_items).padding(6.0).spacing(6.0);

    // Member strip with Hold/Resume controls (`stop @Bot` / `resume @Bot`).
    let mut member_chips: Vec<Node> = Vec::new();
    for mid in &room.member_bot_ids {
        let name = state.bot(mid).map_or(mid.as_str(), |b| b.name.as_str());
        let is_held = room.held_bots.contains(mid);
        let is_lead = room.lead_bot_id.as_deref() == Some(mid.as_str());
        let prefix = if is_lead { "★ " } else { "" };
        if is_held {
            let buffered = room.held_messages.get(mid).map_or(0, Vec::len);
            member_chips.push(
                button(
                    &format!("{prefix}{name} (Held · {buffered}) — Resume"),
                    &format!("room_cmd:{}:resume @{}", room.id, mid),
                )
                .icon("play.fill")
                .borderless(),
            );
        } else {
            member_chips.push(
                button(&format!("{prefix}{name}"), &format!("room_cmd:{}:stop @{}", room.id, mid))
                    .icon("pause.circle")
                    .borderless()
                    .help("Click to hold this bot in this group"),
            );
        }
    }
    member_chips.push(spacer());
    if room.held_bots.len() == room.member_bot_ids.len() && !room.member_bot_ids.is_empty() {
        member_chips.push(button("Resume All", &format!("room_cmd:{}:resume", room.id)).borderless());
    } else {
        member_chips.push(button("Hold Everyone", &format!("room_cmd:{}:@everyone stop", room.id)).borderless());
    }
    let member_bar = hstack(member_chips).padding(6.0).spacing(6.0);
    // The bulletin: pinned above the conversation, editable by the person and the bots.
    let bulletin_title = if room.shared_instructions.trim().is_empty() {
        "📌 Bulletin — no goal or instructions pinned yet".to_string()
    } else {
        format!("📌 {}", crate::state::preview_line(&room.shared_instructions))
    };
    let bulletin = disclosure(
        &bulletin_title,
        [
            text("The group's goal and standing instructions: every member reads them with each turn. Bots can change them too.")
                .font("caption")
                .foreground("secondary"),
            text_field(&format!("room_bulletin_{}", room.id), "Goal, rules, who does what…")
                .value(room.shared_instructions.as_str())
                .multiline(4),
            hstack([spacer(), button("Save Bulletin", &format!("save_room_bulletin:{}", room.id)).prominent()]),
        ],
    )
    .id(format!("bulletin-{}", room.id))
    .padding(6.0)
    .background("fill")
    .corner_radius(8.0);

    let entries = rooms::load_room_entries(&state.store, &room.id, &room.open_thread_id);
    let entry_nodes: Vec<Node> = if entries.is_empty() {
        vec![empty_state(
            &room.name,
            "person.3.sequence",
            "Mention @Bot, talk to the Lead, switch to Everyone/Auto, or launch a Goal Run below.",
        )]
    } else {
        entries
            .into_iter()
            .map(|e| {
                if e.is_notice {
                    return text(&e.text).font("caption").foreground("secondary").padding(4.0);
                }
                let mut rows = vec![hstack([
                    text(&e.author_name).font("headline"),
                    spacer(),
                    time(e.timestamp_secs as f64).font("caption").foreground("tertiary"),
                ])];
                if let Some(worked) = &e.worked_summary {
                    rows.push(
                        disclosure(
                            worked,
                            [text("Intermediate tool chatter folded so group peers read clean final replies.")
                                .font("caption")
                                .foreground("secondary")],
                        )
                        .id(format!("wrk-{}", e.id)),
                    );
                }
                rows.push(markdown(&e.text).selectable().copyable());
                vstack(rows)
                    .id(&e.id)
                    .padding(8.0)
                    .spacing(4.0)
                    .background("fill")
                    .corner_radius(10.0)
            })
            .collect()
    };

    let goal_disclosure = disclosure(
        match &room.goal_run {
            Some(gr) if gr.completed => "Goal Run (Completed ✓)",
            Some(_) => "Goal Run (Configured)",
            None => "Goal Run — Keep team working until goal is complete",
        },
        [
            text_field("room_goal_text", "Goal description (what the group should accomplish)…"),
            text_field("room_goal_done", "Done criteria keyword/phrase (or bots reply GOAL_COMPLETE)…"),
            text_field("room_goal_rounds", "Max rounds (1–12)").value("4"),
            hstack([
                spacer(),
                button("Start Goal Run", &format!("start_room_goal:{}", room.id))
                    .icon("flag.checkered")
                    .prominent(),
            ]),
        ],
    )
    .padding(6.0)
    .background("fill")
    .corner_radius(8.0);

    let input = composer(
        "room_chat_input",
        &format!("Message #{} (@mention, stop @Bot, resume…)", room.name),
        [],
    )
    .on_submit(&format!("send_room_chat:{}", room.id))
    .dictation();

    let bottom = vstack([goal_disclosure, input]).padding(8.0).spacing(6.0);

    vstack([
        header,
        divider(),
        subbar,
        divider(),
        member_bar,
        divider(),
        bulletin,
        scroll(entry_nodes).id("kbot-room-body").stick_to_bottom().padding(10.0).spacing(10.0),
        divider(),
        bottom,
    ])
    .spacing(0.0)
}
