//! Automations: every bot's routines
//! with their switch, timing, next run and last result; what's coming up;
//! runs that need attention; the editor; and the conversation one run
//! worked in ("See run").

use korupsi_plugin_sdk::view::*;

use crate::state::{run_lane_key, AppState};
use crate::store::routines::{self, RoutineRun, RoutineSpec, RunStatus, Schedule};
use crate::store::{now_secs, transcript};
use crate::view::chat;

/// Day toggles in the editor, Monday first: `(id suffix, label)`.
pub const DAY_FIELDS: [(u8, &str); 7] = [(1, "Mon"), (2, "Tue"), (3, "Wed"), (4, "Thu"), (5, "Fri"), (6, "Sat"), (0, "Sun")];

fn status_color(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Completed => "green",
        RunStatus::Failed | RunStatus::Missed => "red",
        RunStatus::Waiting => "orange",
        RunStatus::Queued | RunStatus::Running => "accent",
        RunStatus::Cancelled => "secondary",
    }
}

/// One line about a run: "Today 09:00 · Completed · Nothing new".
fn run_summary(run: &RoutineRun, now: u64) -> String {
    let at = run.finished_secs.or(run.started_secs).unwrap_or(run.scheduled_for);
    let detail = match run.status {
        RunStatus::Completed => match (&run.question, &run.report) {
            (Some(_), _) => "Asked you something".to_string(),
            (_, Some(routines::RunReport::Quiet)) => "Nothing new".to_string(),
            _ => run.output.as_deref().map(crate::state::preview_line).unwrap_or_default(),
        },
        _ => run.error.clone().unwrap_or_default(),
    };
    let mut parts = vec![routines::format_when(at, now), run.status.label().to_string()];
    if run.trigger != routines::RunTrigger::Schedule {
        parts.push(run.trigger.label().to_string());
    }
    if !detail.is_empty() {
        parts.push(detail);
    }
    parts.join(" · ")
}

fn run_row(bot_id: &str, run: &RoutineRun, now: u64) -> Node {
    let mut row = vec![
        text(&run_summary(run, now)).font("caption").foreground(status_color(run.status)).max_lines(2),
        spacer(),
    ];
    if run.status != RunStatus::Missed {
        row.push(button("See Run", &format!("open_run:{bot_id}:{}", run.id)).borderless());
    }
    hstack(row).spacing(6.0)
}

/// What a routine's card says under its name.
fn timing_line(r: &RoutineSpec, now: u64) -> String {
    if r.is_done(now) {
        return format!("{} · Done", r.schedule);
    }
    if let Some(hook) = &r.webhook_id {
        return if r.enabled {
            format!("Webhook (/hooks/{hook}) · On")
        } else {
            format!("Webhook (/hooks/{hook}) · Paused")
        };
    }
    match (r.enabled, r.next_run_secs, &r.when) {
        (_, _, None) => "Runs when you press Run Now".to_string(),
        (false, _, _) => format!("{} · Paused", r.schedule),
        (true, Some(next), _) => format!("{} · Next {}", r.schedule, routines::format_when(next, now)),
        (true, None, _) => r.schedule.clone(),
    }
}

fn routine_card(state: &AppState, bot_id: &str, paused_bot: bool, r: &RoutineSpec, runs: &[RoutineRun], now: u64) -> Node {
    let mut mine: Vec<&RoutineRun> = runs.iter().filter(|x| x.routine_id == r.id).collect();
    mine.sort_by_key(|x| std::cmp::Reverse(x.created_secs));
    let active = mine.iter().find(|x| x.status.is_active());

    let mut title = vec![text(&r.name).font("headline").max_lines(1), spacer()];
    if !r.is_done(now) && (r.when.is_some() || r.webhook_id.is_some()) {
        title.push(
            toggle(&format!("rt_on:{bot_id}:{}", r.id), if r.enabled { "On" } else { "Off" })
                .value(r.enabled)
                .on_change(&format!("toggle_routine:{bot_id}:{}", r.id))
                .help(if r.enabled { "Pause this automation" } else { "Turn this automation on" }),
        );
    }
    let mut rows = vec![hstack(title).spacing(6.0), text(&timing_line(r, now)).font("caption").foreground("secondary")];
    if paused_bot && r.enabled {
        rows.push(text("Its bot is paused, so it doesn't run.").font("caption").foreground("orange"));
    }
    let mut notes = Vec::new();
    if r.continuity {
        notes.push("Remembers the last run".to_string());
    }
    if r.run_on_startup {
        notes.push("Also runs when Korupsi starts".to_string());
    }
    if let Some(limit) = r.timeout_minutes {
        notes.push(format!("Stops after {limit} min"));
    }
    if let Some(model) = r.model_override.as_deref().filter(|m| !m.trim().is_empty()) {
        notes.push(format!("Model: {model}"));
    }
    if r.webhook_id.is_some() {
        notes.push("Webhook trigger".to_string());
    }
    if r.skipped_runs > 0 {
        notes.push(format!("Skipped {} while the previous run worked", r.skipped_runs));
    }
    if let Some(thread) = r.results_thread_id.as_deref() {
        let title = state.bot(bot_id).and_then(|b| b.threads.iter().find(|t| t.id == thread)).map(|t| t.title.clone());
        notes.push(format!("Results go to #{}", title.unwrap_or_else(|| "its main thread".into())));
    }
    if !notes.is_empty() {
        rows.push(text(&notes.join(" · ")).font("caption").foreground("tertiary"));
    }
    if let Some(run) = active {
        rows.push(hstack([
            activity(run.status.label()).subtitle(&format!("started {}", routines::format_when(run.started_secs.unwrap_or(run.created_secs), now))),
            spacer(),
            button("See Run", &format!("open_run:{bot_id}:{}", run.id)).borderless(),
            button("Stop", &format!("stop_run:{bot_id}:{}", run.id)).icon("stop.circle").borderless(),
        ]));
    } else if let Some(last) = mine.first() {
        rows.push(run_row(bot_id, last, now));
    }
    let actions = vec![
        button("Run Now", &format!("run_routine:{bot_id}:{}", r.id))
            .icon("play.circle")
            .disabled(active.is_some())
            .help("Start one run right away, separate from the schedule"),
        button("Edit", &format!("edit_routine:{bot_id}:{}", r.id)).icon("pencil").borderless(),
        spacer(),
        button("Delete", &format!("ask_delete_routine:{bot_id}:{}", r.id)).icon("trash").icon_only().borderless().help("Delete this automation"),
    ];
    rows.push(hstack(actions).spacing(6.0));
    if mine.len() > 1 {
        rows.push(disclosure(&format!("Run Log ({})", mine.len()), mine.iter().take(10).map(|x| run_row(bot_id, x, now))).id(format!("runlog-{}", r.id)));
    }
    vstack(rows).id(format!("routine-{bot_id}-{}", r.id)).spacing(4.0).padding(10.0).background("fill").bordered().corner_radius(10.0)
}

/// The next times automations run, `days` ahead: `(at, routine, bot name)`.
fn upcoming(state: &AppState, now: u64, days: u8, bot_filter: Option<&str>) -> Vec<(u64, String, String)> {
    let horizon = now + u64::from(days.max(1)) * 86_400;
    let mut out = Vec::new();
    for bot in state.bots.iter().filter(|b| !b.archived) {
        if bot_filter.is_some_and(|id| id != bot.id) {
            continue;
        }
        if state.paused_reason(&bot.id).is_some() {
            continue;
        }
        for r in routines::load_routines(&state.store, &bot.id).iter().filter(|r| r.enabled) {
            let (Some(when), Some(mut at)) = (&r.when, r.next_run_secs) else { continue };
            for _ in 0..12 {
                if at > horizon {
                    break;
                }
                out.push((at, r.name.clone(), bot.name.clone()));
                match routines::next_occurrence(when, at) {
                    Some(next) => at = next,
                    None => break,
                }
            }
        }
    }
    out.sort_by_key(|(at, _, _)| *at);
    out.truncate(32);
    out
}

/// The Automations screen.
pub fn render_list(state: &AppState) -> Node {
    let now = now_secs();
    let all_bots: Vec<_> = state.bots.iter().filter(|b| !b.archived).collect();
    let filter_bot = state.automations_bot_filter.as_deref();
    let bots: Vec<_> = all_bots.iter().copied().filter(|b| filter_bot.is_none_or(|id| id == b.id)).collect();
    let new_items: Vec<Node> = all_bots.iter().map(|b| button(&b.name, &format!("new_routine:{}", b.id)).icon(&b.icon)).collect();
    let mut bot_filter_items = vec![button("All bots", "set_auto_bot:").checked(filter_bot.is_none())];
    bot_filter_items.extend(
        all_bots
            .iter()
            .map(|b| button(&b.name, &format!("set_auto_bot:{}", b.id)).icon(&b.icon).checked(filter_bot == Some(b.id.as_str()))),
    );
    let filter_label = filter_bot
        .and_then(|id| state.bot(id).map(|b| b.name.clone()))
        .unwrap_or_else(|| "All bots".into());
    let win = state.automations_window_days;
    let window_items = vec![
        button("Today", "set_auto_window:1").checked(win == 1),
        button("3 days", "set_auto_window:3").checked(win == 3),
        button("Week", "set_auto_window:7").checked(win == 7),
    ];
    let win_label = match win {
        1 => "Today",
        3 => "3 days",
        _ => "Week",
    };
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Automations", "clock").font("headline"),
        spacer(),
        menu(&filter_label, bot_filter_items).icon("person.2").chip().help("Filter automations by bot"),
        menu(win_label, window_items).icon("calendar").chip().help("Calendar horizon"),
        menu("New Automation", new_items).icon("plus").help("Make an automation for one of your bots"),
    ])
    .padding(8.0)
    .spacing(6.0);

    let mut sections = Vec::new();
    if let Some(secret_note) = &state.last_webhook_secret_banner {
        sections.push(section(
            "Webhook Secret (copy now — shown once)",
            [
                code(secret_note),
                hstack([
                    button("Copy", "copy_webhook_secret").icon("doc.on.doc"),
                    spacer(),
                    button("Dismiss", "dismiss_webhook_secret").borderless(),
                ]),
            ],
        ));
    }
    let mut problems = Vec::new();
    let mut by_bot = Vec::new();
    for bot in &bots {
        let list = routines::load_routines(&state.store, &bot.id);
        let runs = routines::load_runs(&state.store, &bot.id);
        for run in runs.iter().filter(|r| r.is_problem()) {
            problems.push(hstack([
                text(&format!("“{}” · {}", run.routine_name, bot.name)).font("caption").max_lines(1),
                text(&run_summary(run, now)).font("caption").foreground("red").max_lines(2),
                spacer(),
                button("See Run", &format!("open_run:{}:{}", bot.id, run.id)).borderless(),
            ])
            .spacing(6.0));
        }
        if !list.is_empty() {
            let paused = state.paused_reason(&bot.id).is_some();
            by_bot.push(section(&bot.name, list.iter().map(|r| routine_card(state, &bot.id, paused, r, &runs, now))));
        }
    }
    if !problems.is_empty() {
        let count = problems.len();
        problems.push(hstack([spacer(), button("Mark All Seen", "mark_runs_seen").borderless()]));
        sections.push(section(&format!("Needs Attention ({count})"), problems));
    }
    let soon = upcoming(state, now, win, filter_bot);
    if !soon.is_empty() {
        // Group upcoming schedule occurrences by calendar day.
        let mut day_groups: Vec<(String, Vec<Node>)> = Vec::new();
        for (at, name, bot) in soon {
            let day_key = routines::local(at).format("%a, %b %-d").to_string();
            let clock = routines::local(at).format("%H:%M").to_string();
            let row = hstack([
                text(&clock).font("caption").foreground("secondary"),
                text(&format!("{name} · {bot}")).font("caption").max_lines(1),
                spacer(),
            ])
            .spacing(8.0);
            if let Some((_, rows)) = day_groups.last_mut().filter(|(d, _)| d == &day_key) {
                rows.push(row);
            } else {
                day_groups.push((day_key, vec![row]));
            }
        }
        for (day_title, rows) in day_groups {
            sections.push(section(&format!("Schedule · {day_title}"), rows));
        }
    }
    let empty = by_bot.is_empty();
    sections.extend(by_bot);
    let content = if empty {
        empty_state(
            "No Automations Yet",
            "clock",
            "Ask a bot to do something on a schedule (“every weekday at 9, check the status page”), or make one with New Automation.",
        )
    } else {
        scroll([list(sections)]).padding(4.0)
    };
    let footer = text(&format!("Automations run while Korupsi is open. Times are this computer's: {}.", routines::zone_label()))
        .font("caption")
        .foreground("tertiary")
        .padding(8.0);
    vstack([header, divider(), content, divider(), footer]).spacing(0.0)
}

/// The editor: `routine` `None` makes a new one for `bot_id`.
pub fn render_editor(state: &AppState, bot_id: &str, routine: Option<&RoutineSpec>) -> Node {
    let Some(bot) = state.bot(bot_id) else {
        let header = hstack([button("Back", "open_automations").icon("chevron.left").borderless(), spacer()]).padding(8.0);
        return vstack([header, divider(), empty_state("Bot Not Found", "person.crop.circle.badge.xmark", "Return to Automations.")]).spacing(0.0);
    };
    let save = match routine {
        Some(r) => format!("save_routine:{bot_id}:{}", r.id),
        None => format!("save_routine:{bot_id}"),
    };
    let header = hstack([
        button("Cancel", "open_automations").borderless(),
        text(&format!("{} · {}", if routine.is_some() { "Edit Automation" } else { "New Automation" }, bot.name)).font("headline"),
        spacer(),
        button("Save", &save).prominent(),
    ])
    .padding(8.0)
    .spacing(6.0);

    let what = section(
        "Automation",
        [
            text_field("rt_name", "Name").value(routine.map_or("", |r| r.name.as_str())),
            text_field("rt_prompt", "Instructions: what each run does. It won't see your chat, so give it the whole job.")
                .value(routine.map_or("", |r| r.prompt.as_str()))
                .multiline(8),
        ],
    )
    .footer("Runs happen out of sight in their own conversation and post just their final message here. If a run has nothing new, it stays silent.");

    let kind = state.routine_form_when.as_str();
    let mut when_rows = vec![picker(
        "rt_when",
        "When",
        &[
            ("days", "On chosen days"),
            ("interval", "Every few minutes"),
            ("once", "Once"),
            ("webhook", "When a webhook calls"),
            ("manual", "Only when run by hand"),
        ],
    )
    .value(kind)
    .on_change("routine_when_changed")];
    let days_row = || {
        hstack(DAY_FIELDS.iter().map(|(d, name)| toggle(&format!("rt_day_{d}"), name).checkbox()))
            .spacing(6.0)
    };
    match kind {
        "days" => {
            when_rows.push(text_field("rt_time", "Time, HH:MM (24-hour)"));
            when_rows.push(days_row());
        }
        "interval" => {
            when_rows.push(text_field("rt_every", "Every how many minutes (5–1440)"));
            when_rows.push(text_field("rt_start", "Starting at, HH:MM today (optional)"));
            when_rows.push(text("Only on (leave all on for every day):").font("caption").foreground("secondary"));
            when_rows.push(days_row());
            when_rows.push(hstack([text_field("rt_window_start", "From HH:MM (optional)"), text_field("rt_window_end", "Until HH:MM")]).spacing(6.0));
            when_rows.push(text_field("rt_ends", "Ends, YYYY-MM-DD HH:MM (optional)"));
        }
        "once" => when_rows.push(text_field("rt_once", "Date and time, YYYY-MM-DD HH:MM")),
        "webhook" => when_rows.push(
            text("Saving creates a local webhook on 127.0.0.1 and shows its Bearer secret once.")
                .font("caption")
                .foreground("secondary"),
        ),
        _ => when_rows.push(text("It runs only when you press Run Now, or when the bot runs it.").font("caption").foreground("secondary")),
    }
    let when = section("When", when_rows).footer(&format!("Times are this computer's: {}.", routines::zone_label()));

    let mut thread_options: Vec<(String, String)> = vec![(String::new(), "Main thread (shown when you open the bot)".into())];
    thread_options.extend(crate::store::threads::ordered(bot).into_iter().map(|t| (t.id.clone(), format!("#{}", t.title))));
    let refs: Vec<(&str, &str)> = thread_options.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let results = section("Results", [picker("rt_results", "Post results to", &refs)]);

    let options = section(
        "Options",
        [
            toggle("rt_continuity", "Remember the last run").checkbox(),
            text("Hands each run what the last one reported (its first 2,000 characters), useful when one run continues from the previous.")
                .font("caption")
                .foreground("secondary"),
            toggle("rt_startup", "Also run when Korupsi starts").checkbox(),
            text_field("rt_timeout", "Run limit in minutes, 5–240 (optional)"),
            text_field("rt_model", "Model override for this automation (leave empty for bot's model)")
                .value(routine.and_then(|r| r.model_override.as_deref()).unwrap_or("")),
        ],
    );

    let mut sections = vec![what, when, results, options];
    if let Some(r) = routine {
        let mut actions = vec![button("Run Now", &format!("run_routine:{bot_id}:{}", r.id)).icon("play.circle")];
        if r.webhook_id.is_some() {
            actions.push(button("Rotate Webhook Secret", &format!("rotate_webhook:{bot_id}:{}", r.id)).icon("key").borderless());
        }
        actions.push(spacer());
        actions.push(button("Delete Automation…", &format!("ask_delete_routine:{bot_id}:{}", r.id)).icon("trash").borderless());
        sections.push(section("", [hstack(actions)]));
    }
    vstack([header, divider(), scroll([form(sections)]).padding(4.0)]).spacing(0.0)
}

/// The conversation run `run_id` of `bot_id` worked in.
pub fn render_run(state: &AppState, bot_id: &str, run_id: &str) -> Node {
    let now = now_secs();
    let runs = routines::load_runs(&state.store, bot_id);
    let Some(run) = runs.iter().find(|r| r.id == run_id) else {
        let header = hstack([
            button("Back to Results", &format!("open_bot:{bot_id}")).icon("chevron.left").borderless(),
            spacer(),
            button("Automations", "open_automations").icon("clock").borderless(),
        ])
        .padding(8.0)
        .spacing(6.0);
        return vstack([
            header,
            divider(),
            empty_state("Run Not Found", "clock", "Its record was cleared. Return to the bot's chat."),
        ])
        .spacing(0.0);
    };
    let key = run_lane_key(run_id);
    let mut header_row = vec![
        button("Back to Results", &format!("open_bot:{bot_id}")).icon("chevron.left").borderless(),
        text(&run.routine_name).font("headline").max_lines(1),
        text(run.status.label()).font("caption").foreground(status_color(run.status)),
        spacer(),
        button("Automations", "open_automations").icon("clock").borderless(),
    ];
    if run.status.is_active() {
        header_row.push(button("Stop", &format!("stop_run:{bot_id}:{run_id}")).icon("stop.circle"));
    }
    let header = hstack(header_row).padding(8.0).spacing(6.0);

    let mut facts = vec![run.trigger.label().to_string(), format!("for {}", routines::format_when(run.scheduled_for, now))];
    if let Some(at) = run.started_secs {
        facts.push(format!("started {}", routines::format_when(at, now)));
    }
    if let Some(at) = run.finished_secs {
        facts.push(format!("ended {}", routines::format_when(at, now)));
    }
    if let Some(cost) = run.cost_usd.filter(|c| *c > 0.0) {
        facts.push(format!("${cost:.4}"));
    }
    let mut top = vec![text(&facts.join(" · ")).font("caption").foreground("secondary")];
    if let Some(error) = &run.error {
        top.push(text(error).font("caption").foreground(if run.status == RunStatus::Failed { "red" } else { "secondary" }));
    }
    let subheader = vstack(top).padding(8.0).spacing(2.0);

    let entries = match state.live.get(&key) {
        Some(live) => live.transcript.clone(),
        None => transcript::load_from(&routines::run_transcript_path(&state.store, bot_id, run_id)),
    };
    let mut blocks: Vec<Node> = Vec::new();
    let mut previous = None;
    for entry in &entries {
        blocks.push(chat::render_entry(state, bot_id, entry, previous));
        previous = Some(entry.timestamp_secs);
    }
    for apr in state.pending_approvals.iter().filter(|a| a.engine_key == key) {
        blocks.push(chat::approval_or_question_card(apr));
    }
    if let Some(live) = state.live.get(&key).filter(|l| l.busy) {
        blocks.push(activity(if live.activity_label.is_empty() { "Working…" } else { &live.activity_label }).padding(4.0));
    }
    let body = if blocks.is_empty() {
        empty_state("Nothing Here", "clock", match run.status {
            RunStatus::Missed => "This occurrence was missed, so it has no conversation.",
            RunStatus::Queued => "It hasn't started yet.",
            _ => "This run left no conversation.",
        })
    } else {
        scroll(blocks).id("kbot-run-body").stick_to_bottom().padding(10.0).spacing(12.0)
    };
    vstack([header, divider(), subheader, divider(), body]).spacing(0.0)
}

/// The values the editor starts with, for `ui.set_value`: a routine's, or a
/// new one's defaults.
pub fn editor_values(routine: Option<&RoutineSpec>, now: u64) -> Vec<(String, serde_json::Value)> {
    use serde_json::json;
    let mut v: Vec<(String, serde_json::Value)> = vec![
        ("rt_name".into(), json!(routine.map_or("", |r| r.name.as_str()))),
        ("rt_prompt".into(), json!(routine.map_or("", |r| r.prompt.as_str()))),
        ("rt_time".into(), json!("09:00")),
        ("rt_every".into(), json!("60")),
        ("rt_start".into(), json!("")),
        ("rt_window_start".into(), json!("")),
        ("rt_window_end".into(), json!("")),
        ("rt_ends".into(), json!("")),
        ("rt_once".into(), json!(routines::local(now + 3600).format("%Y-%m-%d %H:00").to_string())),
        ("rt_results".into(), json!(routine.and_then(|r| r.results_thread_id.clone()).unwrap_or_default())),
        ("rt_continuity".into(), json!(routine.is_some_and(|r| r.continuity))),
        ("rt_startup".into(), json!(routine.is_some_and(|r| r.run_on_startup))),
        ("rt_timeout".into(), json!(routine.and_then(|r| r.timeout_minutes).map(|m| m.to_string()).unwrap_or_default())),
        ("rt_model".into(), json!(routine.and_then(|r| r.model_override.clone()).unwrap_or_default())),
    ];
    let mut days: Vec<u8> = vec![1, 2, 3, 4, 5];
    let kind = match routine.and_then(|r| r.when.as_ref()) {
        None if routine.is_some_and(|r| r.webhook_id.is_some()) => "webhook",
        None if routine.is_some() => "manual",
        None => "days",
        Some(Schedule::Daily { time, weekdays }) => {
            v.push(("rt_time".into(), json!(time)));
            days = routines::clean_days(weekdays);
            "days"
        }
        Some(Schedule::Interval { every_minutes, anchor_at, weekdays, window, ends_at }) => {
            v.push(("rt_every".into(), json!(every_minutes.to_string())));
            v.push(("rt_start".into(), json!(routines::local(*anchor_at).format("%H:%M").to_string())));
            days = weekdays.clone().unwrap_or_else(|| (0..7).collect());
            if let Some(w) = window {
                v.push(("rt_window_start".into(), json!(w.start)));
                v.push(("rt_window_end".into(), json!(w.end)));
            }
            if let Some(end) = ends_at {
                v.push(("rt_ends".into(), json!(routines::local(*end).format("%Y-%m-%d %H:%M").to_string())));
            }
            "interval"
        }
        Some(Schedule::Once { at }) => {
            v.push(("rt_once".into(), json!(routines::local(*at).format("%Y-%m-%d %H:%M").to_string())));
            "once"
        }
    };
    for (d, _) in DAY_FIELDS {
        v.push((format!("rt_day_{d}"), json!(days.contains(&d))));
    }
    v.push(("rt_when".into(), json!(kind)));
    v
}
