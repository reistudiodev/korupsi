//! Active Bot Chat screen: compact quick-switch header, virtualized ChatLog
//! transcript, tool disclosures with workspace file links, live Todos bar,
//! delegation handoff cards, inline Permission Broker & AskUserQuestion cards,
//! and skill-aware composer.

use agent_runtime::{RuntimeKind, TodoStatus};
use korupsi_plugin_sdk::view::*;

use crate::harness::broker::{ApprovalSource, PendingApproval};
use crate::harness::bot_engine_label;
use crate::state::AppState;
use crate::store::roster::{BotConfig, BotRole};
use crate::store::threads;
use crate::store::transcript::{
    AutomationMark, ChangeMark, DelegationStatus, EntryKind, InteractiveCard, TranscriptEntry,
};

pub fn render(state: &AppState, bot_id: &str) -> Node {
    let Some(bot) = state.bot(bot_id) else {
        let header = hstack([button("Roster", "open_roster").icon("chevron.left").borderless(), spacer()]).padding(8.0);
        return vstack([header, divider(), empty_state("Bot Not Found", "person.crop.circle.badge.xmark", "Return to the roster to pick a bot.")]).spacing(0.0);
    };
    let live = state.live.get(bot_id);
    let busy = live.is_some_and(|l| l.busy);
    let caps = live.map(|l| l.caps.clone()).unwrap_or_else(|| bot.engine.caps());

    // Quick-switch bot picker menu in header.
    let switch_items: Vec<Node> = state
        .bots
        .iter()
        .filter(|b| !b.archived)
        .map(|b| {
            let label = if b.unread > 0 { format!("{} ({})", b.name, b.unread) } else { b.name.clone() };
            button(&label, &format!("open_bot:{}", b.id))
                .icon(&b.icon)
                .checked(b.id == bot.id)
        })
        .collect();

    let engine_items: Vec<Node> = RuntimeKind::ALL
        .iter()
        .map(|k| {
            let ready_suffix = state
                .engine_status
                .iter()
                .find(|(ek, _, _)| ek == k)
                .map(|(_, ok, _)| if *ok { "" } else { " (Needs CLI)" })
                .unwrap_or("");
            button(&format!("{}{ready_suffix}", k.label()), &format!("set_bot_engine:{}:{}", bot.id, k.id()))
                .icon(k.icon())
                .checked(*k == bot.engine)
        })
        .collect();

    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless().help("Back to Bot Roster"),
        menu(&bot.name, switch_items).icon(&bot.icon).chip().help("Switch active bot"),
        spacer(),
        menu(&bot_engine_label(bot), engine_items.clone())
            .icon(bot.engine.icon())
            .chip()
            .help("Switch this bot's BYOA engine"),
        menu(&open_thread_title(bot), thread_items(bot))
            .icon("bubble.left.and.bubble.right")
            .chip()
            .help("This bot's threads"),
        button("New Thread", &format!("new_thread:{}", bot.id))
            .icon("square.and.pencil")
            .icon_only()
            .borderless()
            .help("New thread (this one is kept under Threads)"),
        button("Profile", &format!("open_profile:{}", bot.id))
            .icon("slider.horizontal.3")
            .icon_only()
            .borderless()
            .help("Bot persona, memory, skills, routines & trust policy"),
    ])
    .padding(8.0)
    .spacing(6.0);

    // Subtle identity strip + per-thread Ask/Auto trust selector.
    let role_tag = if bot.role == BotRole::ChiefOfStaff { "Chief of Staff" } else { bot.department.as_str() };
    let cwd_note = state.bot_cwd(&bot.id);
    let eff_trust = threads::effective_open_thread_trust(bot);
    let open_t = bot.threads.iter().find(|t| t.id == bot.thread_id);
    let mut trust_menu_items = vec![button(
        &format!("Follow Bot ({})", bot.trust.label()),
        &format!("set_thread_trust:{}:{}:bot", bot.id, bot.thread_id),
    )
    .checked(open_t.is_none_or(|t| t.trust_override.is_none()))];
    for tp in crate::store::roster::TrustPolicy::ALL {
        trust_menu_items.push(
            button(tp.label(), &format!("set_thread_trust:{}:{}:{}", bot.id, bot.thread_id, tp.id()))
                .checked(open_t.and_then(|t| t.trust_override) == Some(tp)),
        );
    }
    let subheader = hstack([
        text(&format!("{role_tag} · Trust: {}", eff_trust.label()))
            .font("caption")
            .foreground("secondary"),
        menu(eff_trust.label(), trust_menu_items).icon("hand.raised").chip().help("Approval mode for this thread"),
        spacer(),
        text(&cwd_note).font("caption").foreground("tertiary").max_lines(1),
    ])
    .padding(6.0);

    // Chat body: use ChatLog mmap path when ready; fall back to JSON window.
    let blocks = chat_blocks(state, bot_id);
    let chat_scroll = if blocks.is_empty() {
        let subtitle = if bot.is_builtin_helper {
            "Welcome to Korupsi Bot! Describe any goal, delegate across your roster, or start with a ready-made template."
        } else if bot.title.is_empty() {
            "Send a message, type /setup to have this bot interview you and configure itself, or / to run an assigned skill."
        } else {
            &bot.title
        };
        let mut jobs: Vec<Node> = Vec::new();
        if !bot.is_builtin_helper {
            jobs.push(text(&format!("What should {} help with?", bot.name)).font("headline"));
            for (i, job) in state.setup_jobs(bot_id).iter().enumerate() {
                jobs.push(button(job, &format!("setup_job:{bot_id}:{i}")).icon("wand.and.stars").borderless());
            }
        }
        scroll([
            empty_state(&bot.name, &bot.icon, subtitle),
            vstack(jobs).spacing(4.0).padding(6.0),
            hstack([
                spacer(),
                button("Set Me Up (/setup)", &format!("quick_setup:{bot_id}")).icon("wand.and.stars"),
                button("Ready-Made Templates", "open_templates").icon("rectangle.stack.person.crop").borderless(),
                spacer(),
            ])
            .spacing(8.0)
            .padding(6.0),
        ])
        .id("kbot-chat-body")
    } else if state.host_chat_log_ready {
        if let Some(path) = &state.chat_log_path {
            scroll([]).id("kbot-chat-body").stick_to_bottom().chat_log(path)
        } else {
            scroll(blocks).id("kbot-chat-body").stick_to_bottom().padding(10.0).spacing(12.0)
        }
    } else {
        scroll(blocks).id("kbot-chat-body").stick_to_bottom().padding(10.0).spacing(12.0)
    };

    let mut footer_items: Vec<Node> = Vec::new();

    // Where the browser is, said where the person types: popped out into
    // its own window (with the way back to the panel), or held by them
    // (the bot's browser actions wait until they hand it back).
    let held = live.is_some_and(|l| l.browser_control_held);
    let control = if held {
        button("Return to Bot", &format!("release_browser_control:{bot_id}")).icon("arrow.uturn.backward").prominent()
    } else {
        button("Take Control", &format!("take_browser_control:{bot_id}")).icon("hand.raised").borderless()
    };
    if live.is_some_and(|l| l.browser_popped_out) {
        footer_items.push(super::notice_card(
            "macwindow",
            "secondary",
            "The browser is open in its own window",
            if held { "You have control: the bot's browser actions are paused." } else { "Watch the bot work there, or click along. Closing the window brings it back here." },
            [button("Back to Panel", &format!("browser_pop_in:{bot_id}")).icon("sidebar.right").borderless(), control],
        ));
    } else if held {
        footer_items.push(super::notice_card(
            "hand.raised",
            "orange",
            "You have control of the browser",
            "The bot's browser actions are paused until you hand it back.",
            [control],
        ));
    }

    // Pinned messages strip for quick reference in long conversations.
    if let Some(pinned_entries) = live
        .map(|l| l.transcript.iter().filter(|e| e.pinned).collect::<Vec<_>>())
        .filter(|v| !v.is_empty())
    {
        let pin_rows: Vec<Node> = pinned_entries
            .into_iter()
            .map(|pe| {
                hstack([
                    label(&crate::state::preview_line(&pe.text), "pin.fill")
                        .font("caption")
                        .foreground("secondary")
                        .max_lines(1),
                    spacer(),
                    button("Unpin", &format!("toggle_pin_msg:{bot_id}:{}", pe.id)).borderless(),
                ])
                .spacing(6.0)
            })
            .collect();
        footer_items.push(
            disclosure(&format!("📌 {} Pinned", pin_rows.len()), pin_rows)
                .id(format!("pins-{bot_id}"))
                .padding(6.0)
                .background("fill")
                .corner_radius(8.0),
        );
    }

    // Thread attachments gallery (bot-handed files and attached documents in this thread).
    if let Some(attached_entries) = live
        .map(|l| l.transcript.iter().filter_map(|e| e.file.as_ref().map(|f| (&e.id, f))).collect::<Vec<_>>())
        .filter(|v| !v.is_empty())
    {
        let gallery_rows: Vec<Node> = attached_entries
            .into_iter()
            .map(|(eid, file)| file_card(bot_id, eid, file))
            .collect();
        footer_items.push(
            disclosure(&format!("📎 {} Attachment(s)", gallery_rows.len()), gallery_rows)
                .id(format!("attachments-{bot_id}"))
                .padding(6.0)
                .background("fill")
                .corner_radius(8.0),
        );
    }

    // Steps of this run disclosure while or after tools execute.
    // Simple mode keeps the chat calm; Advanced shows the step trace (DESIGN.md §13).
    if let Some(trace) = live.map(|l| &l.trace).filter(|t| !t.steps.is_empty() && state.config.interface_mode.is_advanced()) {
        footer_items.push(
            disclosure(&trace_title(trace), trace_rows(trace))
                .id(format!("steps-{bot_id}"))
                .padding(6.0)
                .background("fill")
                .corner_radius(8.0),
        );
    }

    // Browser steps of this conversation, kept as evidence (log + screenshots).
    if bot.chrome_profile.as_deref().is_some_and(|p| !p.trim().is_empty()) {
        let dir = crate::browser::evidence::dir_for(&state.store.bot_dir(bot_id), &format!("chat:{bot_id}:{}", bot.thread_id));
        let (steps, total) = crate::browser::evidence::recent(&dir, 20);
        if !steps.is_empty() {
            let mut rows: Vec<Node> = steps
                .iter()
                .rev()
                .map(|st| {
                    let ok = st["ok"].as_bool().unwrap_or(false);
                    let what = st["tool"].as_str().unwrap_or("").trim_start_matches("browser_");
                    let place = st["url"].as_str().filter(|u| !u.is_empty()).unwrap_or("-");
                    let line = match st["error"].as_str() {
                        Some(e) if !ok => format!("{what} · {place} · failed: {e}"),
                        _ => format!("{what} · {place}"),
                    };
                    text(&line).font("caption").foreground(if ok { "secondary" } else { "red" }).max_lines(1)
                })
                .collect();
            rows.push(hstack([spacer(), button("Show Folder", &format!("reveal_browser_evidence:{bot_id}")).icon("folder").borderless()]));
            let count = if total > steps.len() { format!("{}+", steps.len()) } else { total.to_string() };
            footer_items.push(
                disclosure(&format!("Browser steps ({count}), with screenshots"), rows)
                    .id(format!("evidence-{bot_id}"))
                    .padding(6.0)
                    .background("fill")
                    .corner_radius(8.0),
            );
        }
    }

    // Queued messages waiting for the current turn (with one-click Steer or Cancel).
    if let Some(queued) = live.map(|l| &l.queued_prompts).filter(|q| !q.is_empty()) {
        let q_rows: Vec<Node> = queued
            .iter()
            .enumerate()
            .map(|(qi, qt)| {
                hstack([
                    label(&crate::state::preview_line(qt), "clock").font("caption").max_lines(1),
                    spacer(),
                    button("Steer Now", &format!("steer_queued:{bot_id}:{qi}")).borderless(),
                    button("Cancel", &format!("cancel_queued:{bot_id}:{qi}")).icon("xmark").icon_only().borderless(),
                ])
                .spacing(6.0)
            })
            .collect();
        footer_items.push(
            vstack(q_rows)
                .padding(6.0)
                .spacing(4.0)
                .background("fill")
                .corner_radius(8.0),
        );
    }

    // Live Todo list (from Claude Code TodoWrite or Codex todo_list).
    if let Some(todos) = live.map(|l| &l.todos).filter(|t| !t.is_empty()) {
        let done = todos.iter().filter(|t| t.status == TodoStatus::Completed).count();
        let rows: Vec<Node> = todos
            .iter()
            .map(|t| {
                let (icon_name, color) = match t.status {
                    TodoStatus::Completed => ("checkmark.circle.fill", "green"),
                    TodoStatus::InProgress => ("circle.dashed", "accent"),
                    TodoStatus::Pending => ("circle", "tertiary"),
                };
                let caption = if t.status == TodoStatus::InProgress && !t.active_form.is_empty() {
                    &t.active_form
                } else {
                    &t.content
                };
                label(caption, icon_name).font("caption").foreground(color)
            })
            .collect();
        footer_items.push(
            disclosure(&format!("Tasks ({done}/{})", todos.len()), rows)
                .id(format!("todos-{bot_id}"))
                .padding(6.0)
                .background("fill")
                .corner_radius(8.0),
        );
    }

    // Pending inline Permission Broker & AskUserQuestion cards for this bot.
    let bot_approvals: Vec<&PendingApproval> = state.pending_approvals.iter().filter(|a| a.bot_id == bot_id).collect();
    for apr in &bot_approvals {
        footer_items.push(approval_or_question_card(apr));
    }

    // Composer with assigned `/skill` completions, `/learn`, `/setup`, `/steer`, `@file` mentions & images.
    let assigned = state.slash_skills(bot_id);
    let mut completions: Vec<Completion<'_>> = vec![
        Completion { name: "learn", detail: "Turn this conversation into a reusable skill", hint: "" },
        Completion { name: "setup", detail: "Have this bot interview you and set itself up", hint: "" },
        Completion { name: "steer", detail: "Steer an active turn immediately (/steer <msg>)", hint: "" },
    ];
    completions.extend(assigned.iter().map(|s| Completion { name: s.slash_name(), detail: &s.description, hint: "" }));

    let attached_images: Vec<String> = live.map(|l| l.attached_images.clone()).unwrap_or_default();
    let attached_docs_cnt = live.map_or(0, |l| l.attached_files.len());
    let attach_file_label = if attached_docs_cnt > 0 {
        format!("{attached_docs_cnt} file(s)")
    } else {
        "Attach File".to_string()
    };
    let img_refs: Vec<&str> = attached_images.iter().map(String::as_str).collect();

    let mut toolbar = vec![
        button("Attach Image", &format!("attach_image:{bot_id}"))
            .icon("photo")
            .icon_only()
            .borderless()
            .help("Attach an image")
            .disabled(!caps.images && bot.engine != RuntimeKind::Claude),
        button(&attach_file_label, &format!("attach_doc:{bot_id}"))
        .icon("paperclip")
        .borderless()
        .help("Attach documents / files (up to 512 MiB)"),
    ];
    if state.host_chrome {
        // The host's header has no engine switch, and its inspector already
        // opens SOUL.md / MEMORY.md: the engine chip sits in the input box.
        toolbar.push(
            menu(&bot_engine_label(bot), engine_items)
                .icon(bot.engine.icon())
                .chip()
                .help("Switch this bot's engine"),
        );
    } else {
        toolbar.push(
            button("Memory", &format!("open_memory_file:{bot_id}"))
                .icon("brain")
                .icon_only()
                .borderless()
                .help("Open MEMORY.md in system text editor"),
        );
        toolbar.push(
            button("SOUL", &format!("open_soul_file:{bot_id}"))
                .icon("doc.text")
                .icon_only()
                .borderless()
                .help("Open SOUL.md in system text editor"),
        );
    }
    if !assigned.is_empty() {
        toolbar.push(
            button(&format!("{} skills", assigned.len()), &format!("open_profile:{bot_id}"))
                .icon("sparkles")
                .borderless()
                .help("Type / in composer to trigger assigned skills"),
        );
    }
    toolbar.push(spacer());
    toolbar.push(
        button("Export", &format!("export_chat:{bot_id}"))
            .icon("square.and.arrow.up")
            .icon_only()
            .borderless()
            .help("Export this conversation to Markdown"),
    );
    let advanced = state.config.interface_mode.is_advanced();
    let thread_cost_usd: f64 = live
        .map(|l| l.transcript.iter().filter_map(|e| e.usage.as_ref().map(|u| u.cost_usd)).sum())
        .unwrap_or(0.0);
    if let Some(u) = live.and_then(|l| l.last_usage.as_ref()).filter(|_| advanced) {
        let shown = if thread_cost_usd > 0.0 { thread_cost_usd } else { bot.total_cost_usd };
        toolbar.push(
            text(&format!("in {} · cache {} · out {} · ${shown:.4}", u.uncached_input, u.cached_input, u.output))
                .font("caption")
                .foreground("tertiary"),
        );
    } else if thread_cost_usd > 0.0 || bot.total_cost_usd > 0.0 {
        let shown = if thread_cost_usd > 0.0 { thread_cost_usd } else { bot.total_cost_usd };
        toolbar.push(text(&format!("${shown:.4}")).font("caption").foreground("tertiary"));
    }

    let mut input = composer("chat_input", &format!("Message {}", bot.name), toolbar)
        .on_submit(&format!("send_chat:{bot_id}"))
        .dictation()
        .busy(busy)
        .stop_action(&format!("stop_bot:{bot_id}"))
        .file_mentions()
        .editor_context()
        .images(img_refs);

    if !completions.is_empty() {
        input = input.completions("/", completions);
    }
    if let Some(first_apr) = bot_approvals.first().filter(|a| a.questions.is_empty()) {
        input = input.prompt_keys(&format!("approve_allow:{}", first_apr.id), &format!("approve_deny:{}", first_apr.id));
    }

    if let Some(suggestion) = live.and_then(|l| l.suggested_reply.as_ref()).filter(|_| !busy) {
        footer_items.push(
            hstack([
                button(suggestion, &format!("use_suggested_reply:{bot_id}")).icon("text.bubble").borderless(),
                spacer(),
                button("Dismiss", &format!("dismiss_suggested_reply:{bot_id}")).icon("xmark").icon_only().borderless(),
            ])
            .spacing(4.0),
        );
    }
    footer_items.push(input);
    let bottom = vstack(footer_items).padding(8.0).spacing(6.0);

    if state.host_chrome {
        vstack([chat_scroll, bottom]).spacing(0.0)
    } else {
        vstack([header, divider(), subheader, divider(), chat_scroll, bottom]).spacing(0.0)
    }
}

/// Renders all transcript entries for `bot_id` as flat `Node` blocks suitable
/// for both inline `scroll` and mmap `ChatLog`.
pub fn chat_blocks(state: &AppState, bot_id: &str) -> Vec<Node> {
    let Some(live) = state.live.get(bot_id) else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    let mut previous_secs = None;
    for entry in &live.transcript {
        blocks.push(render_entry(state, bot_id, entry, previous_secs));
        previous_secs = Some(entry.timestamp_secs);
    }
    // Show inline activity right under the latest message bubble (like Vibe mode),
    // omitted while a streaming Thinking block is already visible so there's never a duplicate.
    if live.busy && live.streaming_thinking_id.is_none() {
        let label_text = if live.activity_label.is_empty() { "Working…" } else { live.activity_label.as_str() };
        let detail = if live.context_tokens > 0 {
            format!("{} tokens", live.context_tokens)
        } else {
            state.bot(bot_id).map(|b| b.engine.label().to_string()).unwrap_or_default()
        };
        blocks.push(activity(label_text).subtitle(&detail).padding(4.0));
    }
    blocks
}

/// A quiet gap this long before a message starts a new run under a date line.
const DATE_LINE_GAP_SECS: u64 = 30 * 60;

/// One message of `bot_id`'s chat (or of a run's conversation).
pub(crate) fn render_entry(state: &AppState, bot_id: &str, entry: &TranscriptEntry, previous_secs: Option<u64>) -> Node {
    if let Some(mark) = &entry.automation {
        return automation_message(state, bot_id, entry, mark, previous_secs);
    }
    if let Some(target) = &entry.deletion_request {
        return deletion_request_card(state, entry, target);
    }
    if let Some(change) = &entry.change {
        return change_line(bot_id, entry, change);
    }
    if let Some(mark) = &entry.rescue {
        return rescue_line(bot_id, entry, mark);
    }
    match entry.kind {
        // Messaging-app bubble on the right, in the theme's accent, under a
        // centered "Today 21:21" line when the conversation picks up again.
        EntryKind::User => {
            let mut parts = Vec::new();
            if previous_secs.is_none_or(|p| entry.timestamp_secs.saturating_sub(p) >= DATE_LINE_GAP_SECS) {
                let at = entry.timestamp_secs as f64;
                parts.push(
                    hstack([
                        spacer(),
                        day(at).font("caption").foreground("secondary"),
                        time(at).font("caption").foreground("secondary"),
                        spacer(),
                    ])
                    .spacing(4.0)
                    .padding(6.0),
                );
            }
            parts.push(
                text(&entry.text)
                    .selectable()
                    .foreground("onAccent")
                    .padding(10.0)
                    .background("accent")
                    .corner_radius(14.0)
                    .align("trailing"),
            );
            parts.push(message_action_strip(bot_id, entry, true));
            vstack(parts).id(&entry.id).spacing(4.0)
        }

        // Replies read as plain text on the canvas, plus interactive cards, reactions & rewind menu.
        EntryKind::Assistant => {
            let mut parts: Vec<Node> = Vec::new();
            if let Some(card) = &entry.card {
                parts.push(render_interactive_card(state, bot_id, &entry.id, card));
            } else if !(entry.file.is_some() && entry.text.trim().is_empty()) {
                parts.push(markdown(&entry.text).selectable().copyable().padding(4.0));
            }
            if let Some(file) = &entry.file {
                parts.push(file_card(bot_id, &entry.id, file));
            }
            if let Some(u) = entry.usage.as_ref().filter(|_| state.config.interface_mode.is_advanced()) {
                parts.push(
                    text(&format!(
                        "Tokens: {} in · {} cached · {} out · ${:.4}",
                        u.uncached_input, u.cached_input, u.output, u.cost_usd
                    ))
                    .font("caption")
                    .foreground("tertiary"),
                );
            }
            if entry.done {
                parts.push(message_action_strip(bot_id, entry, false));
            }
            vstack(parts).id(&entry.id).spacing(4.0)
        }

        EntryKind::Thinking => {
            let label_str = if entry.done { "Thought" } else { "Thinking…" };
            let mut d = disclosure(label_str, [text(&entry.text).font("caption").foreground("secondary").selectable()]);
            if !entry.done {
                d = d.expanded();
            }
            d.id(&entry.id)
        }

        EntryKind::ToolCall => {
            let name = entry.tool_name.as_deref().unwrap_or("Tool");
            let dot_color = if !entry.done {
                "accent"
            } else if entry.is_error {
                "red"
            } else {
                "green"
            };
            let mut details = Vec::new();
            if let Some(file_path) = entry
                .tool_input
                .as_ref()
                .and_then(|v| v["file_path"].as_str().or_else(|| v["path"].as_str()))
                .filter(|p| !p.is_empty())
            {
                details.push(hstack([
                    text(file_path).font("monospaced").foreground("secondary"),
                    spacer(),
                    button("Open in Editor", &format!("open_workspace_file:{file_path}"))
                        .icon("arrow.up.right.square")
                        .borderless(),
                ]));
            }
            if let Some(input) = &entry.tool_input {
                if let Ok(pretty) = serde_json::to_string_pretty(input) {
                    details.push(code(&pretty));
                }
            }
            if let Some(out) = &entry.tool_output {
                if !out.trim().is_empty() {
                    let clipped: String = out.chars().take(2000).collect();
                    details.push(code(&clipped));
                }
            }
            let title = if entry.text.is_empty() { name.to_string() } else { entry.text.clone() };
            let mut step = disclosure(&title, details).dot(dot_color);
            if !entry.done {
                step = step.pulse();
            }
            if state.expanded_tools.contains(&entry.id) {
                step = step.expanded();
            }
            timeline([step]).id(&entry.id)
        }

        EntryKind::Delegation => {
            let status = entry.delegation_status.unwrap_or(DelegationStatus::Running);
            let (status_label, dot_color) = match status {
                DelegationStatus::PendingApproval => ("Waiting for approval", "orange"),
                DelegationStatus::Running => ("Running on teammate…", "accent"),
                DelegationStatus::Completed => ("Completed", "green"),
                DelegationStatus::Failed => ("Failed", "red"),
                DelegationStatus::Denied => ("Denied", "red"),
            };
            let target_name = entry.delegation_bot_name.as_deref().unwrap_or("Teammate");
            let mut body = vec![
                hstack([
                    label(&format!("Delegation → {target_name}"), "arrow.triangle.branch").font("headline"),
                    spacer(),
                    text(status_label).font("caption").foreground(dot_color),
                ]),
                text(&entry.text).font("caption").foreground("secondary").max_lines(3),
            ];
            if let Some(out) = &entry.tool_output {
                if !out.trim().is_empty() {
                    let clipped: String = out.chars().take(1200).collect();
                    body.push(disclosure("Handoff Result", [markdown(&clipped).selectable()]));
                }
            }
            if let Some(target_id) = &entry.delegation_bot_id {
                body.push(hstack([
                    spacer(),
                    button(&format!("Open {target_name}"), &format!("open_bot:{target_id}"))
                        .icon("arrow.right.circle")
                        .borderless(),
                ]));
            }
            vstack(body)
                .id(&entry.id)
                .padding(10.0)
                .spacing(6.0)
                .background("fill")
                .bordered()
                .corner_radius(10.0)
        }

        EntryKind::Notice => text(&entry.text)
            .id(&entry.id)
            .font("caption")
            .foreground(if entry.is_error { "red" } else { "secondary" })
            .padding(6.0),
    }
}

/// An automation's message: a small line naming it and when it ran, with See
/// Run, above its report (or the line saying it failed, was missed or recovered).
fn automation_message(state: &AppState, bot_id: &str, entry: &TranscriptEntry, mark: &AutomationMark, previous_secs: Option<u64>) -> Node {
    let mut caption = vec![
        label(&mark.routine_name, "clock.arrow.circlepath").font("caption").foreground("secondary"),
        time(mark.ran_at as f64).font("caption").foreground("tertiary"),
    ];
    if mark.needs_you {
        caption.push(text("needs you").font("caption").foreground("orange"));
    }
    caption.push(spacer());
    caption.push(button("See Run", &format!("open_run:{bot_id}:{}", mark.run_id)).borderless());
    let mut plain = entry.clone();
    plain.automation = None;
    let body = render_entry(state, bot_id, &plain, previous_secs);
    vstack([hstack(caption).spacing(6.0), body]).id(&entry.id).spacing(2.0)
}

/// A file the bot handed over: its name and size, Open, Show in Finder.
fn file_card(bot_id: &str, entry_id: &str, file: &crate::store::attachments::FileMark) -> Node {
    let gone = !std::path::Path::new(&file.path).exists();
    let mut row = vec![
        text(&file.name).subtitle(&crate::store::attachments::size_label(file.bytes)).icon("doc"),
        spacer(),
    ];
    if gone {
        row.push(text("Removed").font("caption").foreground("secondary"));
    } else {
        row.push(button("Open", &format!("open_attachment:{bot_id}:{entry_id}")).borderless());
        row.push(button("Show in Finder", &format!("reveal_attachment:{bot_id}:{entry_id}")).icon("folder").icon_only().borderless().help("Show in Finder"));
    }
    hstack(row).spacing(8.0).padding(10.0).background("fill").corner_radius(8.0).id(format!("{entry_id}-file"))
}

/// A Chief of Staff's request to delete a teammate: the person opens the
/// usual confirmation from it (or sees that it's done).
fn deletion_request_card(state: &AppState, entry: &TranscriptEntry, target: &str) -> Node {
    let action = match state.bot(target) {
        Some(bot) => button(&format!("Review and Delete @{}…", bot.name), &format!("ask_delete_bot:{target}")).icon("trash").destructive(),
        None => text("Deleted.").font("caption").foreground("secondary"),
    };
    vstack([text(&entry.text).font("callout").icon("exclamationmark.triangle"), hstack([action])]).spacing(6.0).padding(10.0).background("fill").corner_radius(8.0).destructive().id(entry.id.clone())
}

/// A bot's change to its automations: one line, its details, and Undo.
/// The first-reply rescue: while waiting, another AI or a look at this one's
/// setup is a click away; once the turn ended without an answer, history.
fn rescue_line(bot_id: &str, entry: &TranscriptEntry, mark: &crate::store::transcript::RescueMark) -> Node {
    let owner = bot_id.strip_prefix("thr:").and_then(|r| r.split(':').next()).unwrap_or(bot_id);
    let mut row = vec![label(&entry.text, "clock").font("caption").foreground(if mark.over { "tertiary" } else { "orange" }).max_lines(2), spacer()];
    if !mark.over {
        row.push(button("Switch AI", &format!("open_profile:{owner}")).icon("arrow.triangle.2.circlepath").borderless());
        row.push(button("Check AI Setup", "open_settings").icon("gearshape").borderless());
    }
    hstack(row).id(&entry.id).spacing(6.0).padding(4.0)
}

fn change_line(bot_id: &str, entry: &TranscriptEntry, change: &ChangeMark) -> Node {
    let undo = if change.undone {
        text("Undone").font("caption").foreground("tertiary")
    } else {
        button("Undo", &format!("undo_change:{bot_id}:{}", change.change_id)).icon("arrow.uturn.backward").borderless()
    };
    let mut rows = vec![hstack([
        label(&entry.text, "checkmark.circle").font("caption").foreground("secondary").max_lines(2),
        spacer(),
        undo,
    ])
    .spacing(6.0)];
    if !change.details.trim().is_empty() {
        rows.push(disclosure("Details", [text(&change.details).font("caption").foreground("secondary").selectable()]).id(format!("{}-details", entry.id)));
    }
    vstack(rows).id(&entry.id).spacing(2.0).padding(4.0)
}

pub(crate) fn approval_or_question_card(apr: &PendingApproval) -> Node {
    let card = question_or_permission(apr);
    let Some(name) = &apr.origin else { return card };
    // A run's card, in the bot's chat: answering it here answers the run.
    vstack([text(&format!("From automation “{name}”")).font("caption").foreground("secondary"), card]).spacing(2.0)
}

fn question_or_permission(apr: &PendingApproval) -> Node {
    if !apr.questions.is_empty() {
        let mut rows = vec![label("Question from Bot", "questionmark.circle").font("headline").foreground("accent")];
        for (qi, q) in apr.questions.iter().enumerate() {
            if !q.header.is_empty() {
                rows.push(text(&q.header).font("caption").foreground("secondary"));
            }
            rows.push(text(&q.question).font("body").selectable());
            if !q.options.is_empty() {
                let mut opt_btns = Vec::new();
                for (oi, (opt_label, opt_desc)) in q.options.iter().enumerate() {
                    let btn = button(opt_label, &format!("answer_ask:{}:{qi}:{oi}", apr.id))
                        .help(opt_desc);
                    opt_btns.push(if oi == 0 { btn.prominent() } else { btn });
                }
                rows.push(hstack(opt_btns).spacing(6.0));
            }
        }
        rows.push(
            hstack([
                text_field(&format!("ask_custom_{}", apr.id), "Or type a custom answer…")
                    .on_submit(&format!("answer_ask_custom:{}", apr.id)),
                button("Send", &format!("answer_ask_custom:{}", apr.id)).prominent(),
                button("Dismiss", &format!("approve_deny:{}", apr.id)).borderless(),
            ])
            .spacing(6.0),
        );
        return vstack(rows)
            .id(format!("approval-{}", apr.id))
            .padding(10.0)
            .spacing(6.0)
            .background("fill")
            .bordered()
            .corner_radius(10.0);
    }

    let title = match &apr.source {
        ApprovalSource::Delegation { target_bot_name, .. } => format!("Approve Delegation to {target_bot_name}"),
        ApprovalSource::Engine { .. } => format!("Permission Request · {}", apr.tool_name),
    };
    let mut rows = vec![
        hstack([
            label(&title, "hand.raised").font("headline").foreground("orange"),
            spacer(),
        ]),
        text(&apr.summary).font("caption").selectable(),
    ];

    let mut actions = vec![
        button("Allow", &format!("approve_allow:{}", apr.id)).prominent(),
        button("Always Allow", &format!("approve_always:{}", apr.id)),
        button("Deny", &format!("approve_deny:{}", apr.id)).borderless(),
    ];
    if apr.diff_hint.is_some() {
        actions.push(spacer());
        actions.push(
            button("Review Diff…", &format!("approve_diff:{}", apr.id))
                .icon("doc.text.magnifyingglass")
                .borderless(),
        );
    }
    rows.push(hstack(actions).spacing(6.0));

    vstack(rows)
        .id(format!("approval-{}", apr.id))
        .padding(10.0)
        .spacing(6.0)
        .background("fill")
        .bordered()
        .corner_radius(10.0)
}

fn open_thread_title(bot: &BotConfig) -> String {
    bot.threads.iter().find(|t| t.id == bot.thread_id).map_or_else(|| threads::UNTITLED.to_string(), |t| t.title.clone())
}

fn message_action_strip(bot_id: &str, entry: &TranscriptEntry, align_trailing: bool) -> Node {
    let eid = &entry.id;
    let mut row: Vec<Node> = Vec::new();
    if align_trailing {
        row.push(spacer());
    }
    if entry.pinned {
        row.push(text("📌").font("caption"));
    }
    for r in &entry.reactions {
        row.push(button(r, &format!("react_msg:{bot_id}:{eid}:{r}")).borderless());
    }
    let mut items: Vec<Node> = Vec::new();
    for emoji in ["👍", "👎", "❤️", "😂", "🎉", "👀"] {
        items.push(
            button(&format!("React {emoji}"), &format!("react_msg:{bot_id}:{eid}:{emoji}"))
                .checked(entry.reactions.iter().any(|r| r == emoji)),
        );
    }
    items.push(divider());
    items.push(
        button(
            if entry.pinned { "Unpin Message" } else { "Pin Message" },
            &format!("toggle_pin_msg:{bot_id}:{eid}"),
        )
        .icon("pin"),
    );
    items.push(button("Read Aloud", &format!("read_aloud_msg:{bot_id}:{eid}")).icon("speaker.wave.2"));
    items.push(button("Stop Speaking", "stop_speaking").icon("speaker.slash"));
    items.push(divider());
    items.push(button("Retry from Here", &format!("retry_msg:{bot_id}:{eid}")).icon("arrow.clockwise"));
    items.push(button("Rewind & Branch Here", &format!("rewind_to_msg:{bot_id}:{eid}")).icon("arrow.uturn.backward"));
    items.push(
        button("Rewind & Restore Files", &format!("rewind_files_msg:{bot_id}:{eid}"))
            .icon("clock.arrow.circlepath"),
    );
    row.push(menu("", items).icon("ellipsis").chip().help("Reactions, pin, retry, or rewind"));
    if !align_trailing {
        row.push(spacer());
    }
    hstack(row).spacing(4.0)
}

fn render_interactive_card(state: &AppState, bot_id: &str, entry_id: &str, card: &InteractiveCard) -> Node {
    match card {
        InteractiveCard::Options { prompt, options, chosen } => {
            let btns: Vec<Node> = options
                .iter()
                .enumerate()
                .map(|(idx, opt)| {
                    let b = button(opt, &format!("pick_card_opt:{bot_id}:{entry_id}:{idx}"));
                    if chosen.as_deref() == Some(opt.as_str()) {
                        b.prominent()
                    } else {
                        b
                    }
                })
                .collect();
            vstack([
                label(prompt, "list.bullet.rectangle").font("headline"),
                hstack(btns).spacing(6.0),
            ])
            .padding(10.0)
            .spacing(8.0)
            .background("fill")
            .bordered()
            .corner_radius(10.0)
        }
        InteractiveCard::Widget { title, fields } => {
            let mut rows = vec![label(title, "square.grid.2x2").font("headline")];
            for (k, v) in fields {
                rows.push(
                    hstack([
                        text(k).font("caption").foreground("secondary"),
                        spacer(),
                        text(v).font("body").selectable(),
                    ])
                    .spacing(8.0),
                );
            }
            vstack(rows)
                .padding(10.0)
                .spacing(6.0)
                .background("fill")
                .bordered()
                .corner_radius(10.0)
        }
        InteractiveCard::Html { title, body } => vstack([
            hstack([
                label(&format!("{title} (Sandboxed Preview)"), "safari").font("headline"),
                spacer(),
                if state.live.get(bot_id).and_then(|l| l.open_page.as_ref()).is_some_and(|(id, _)| id == entry_id) {
                    button("Close Page", &format!("close_page:{bot_id}")).borderless()
                } else {
                    button("Open Page", &format!("open_page:{bot_id}:{entry_id}")).icon("safari").borderless()
                },
            ])
            .spacing(6.0),
            disclosure("HTML Source", [code(body)]),
        ])
        .padding(10.0)
        .spacing(6.0)
        .background("fill")
        .bordered()
        .corner_radius(10.0),
        InteractiveCard::DataTable { title, headers, rows, query, .. } => {
            let (search, wrap) = state.table_views.get(entry_id).cloned().unwrap_or_default();
            let needle = search.trim().to_lowercase();
            let shown: Vec<&Vec<String>> = rows.iter().filter(|r| needle.is_empty() || r.iter().any(|c| c.to_lowercase().contains(&needle))).collect();
            let count = if needle.is_empty() { format!("{} rows", rows.len()) } else { format!("{} of {} rows", shown.len(), rows.len()) };
            let mut table_rows: Vec<Node> = vec![
                hstack([
                    label(&format!("{title} ({count})"), "tablecells").font("headline"),
                    spacer(),
                    button(if wrap { "No Wrap" } else { "Wrap" }, &format!("table_wrap:{bot_id}:{entry_id}")).borderless(),
                    button("Copy CSV", &format!("copy_card_csv:{bot_id}:{entry_id}"))
                        .icon("doc.on.doc")
                        .borderless(),
                    button("Save CSV", &format!("save_card_csv:{bot_id}:{entry_id}"))
                        .icon("square.and.arrow.down")
                        .borderless(),
                ])
                .spacing(4.0),
            ];
            if let Some(q) = query {
                table_rows.push(text(q).font("monospaced").foreground("tertiary").selectable().max_lines(2));
            }
            table_rows.push(
                hstack([
                    text_field(&format!("table_search_{entry_id}"), "Search rows").value(search.as_str()).on_submit(&format!("table_search:{bot_id}:{entry_id}")),
                    button("Search", &format!("table_search:{bot_id}:{entry_id}")).icon("magnifyingglass").icon_only().borderless(),
                ])
                .spacing(4.0),
            );
            table_rows.push(text(&headers.join("  |  ")).font("monospaced").foreground("secondary"));
            table_rows.push(divider());
            for r in shown.iter().take(25) {
                table_rows.push(text(&r.join("  |  ")).font("monospaced").selectable().max_lines(if wrap { 6 } else { 1 }));
            }
            if shown.len() > 25 {
                table_rows.push(
                    text(&format!("…and {} more row(s) (Copy or Save CSV has them all)", shown.len() - 25))
                        .font("caption")
                        .foreground("tertiary"),
                );
            }
            vstack(table_rows)
                .padding(10.0)
                .spacing(4.0)
                .background("fill")
                .bordered()
                .corner_radius(10.0)
        }
    }
}

/// The threads menu: every thread (pinned first, then recent), then
/// starting and deleting threads.
fn thread_items(bot: &BotConfig) -> Vec<Node> {
    let id = &bot.id;
    let main_id = threads::main_thread_id(bot);
    let mut items: Vec<Node> = threads::ordered(bot)
        .into_iter()
        .filter(|t| !t.closed || t.id == bot.thread_id)
        .map(|t| {
            let mut prefix = String::new();
            if t.pinned {
                prefix.push_str("📌 ");
            }
            if t.id == main_id && bot.threads.len() > 1 {
                prefix.push_str("★ ");
            }
            let label = format!("{prefix}{}", t.title);
            button(&label, &format!("open_thread:{id}:{}", t.id)).checked(t.id == bot.thread_id)
        })
        .collect();
    items.push(divider());
    items.push(button("New Thread", &format!("new_thread:{id}")).icon("square.and.pencil"));
    items.push(button("New Thread in a Working Folder…", &format!("new_thread_in_folder:{id}")).icon("folder"));
    items.push(button("All Threads & Folders…", &format!("open_all_threads:{id}")).icon("magnifyingglass"));
    items.push(button("Rename This Thread…", &format!("start_rename_thread:{id}:{}", bot.thread_id)).icon("pencil"));
    if bot.thread_id != main_id {
        items.push(button("Set as Main Thread", &format!("set_main_thread:{id}:{}", bot.thread_id)).icon("star"));
    }
    let pinned = bot.threads.iter().any(|t| t.id == bot.thread_id && t.pinned);
    items.push(
        button(if pinned { "Unpin This Thread" } else { "Pin This Thread" }, &format!("toggle_thread_pin:{id}:{}", bot.thread_id))
            .icon("pin"),
    );
    items.push(button("Copy Chat Link", &format!("copy_thread_link:{id}:{}", bot.thread_id)).icon("link"));
    items.push(divider());
    items.push(button("Close Conversation", &format!("toggle_close_thread:{id}:{}", bot.thread_id)).icon("archivebox"));
    items.push(button("Delete This Thread…", &format!("ask_clear_thread:{id}")).icon("trash"));
    if bot.threads.len() > 1 {
        items.push(button("Delete All Threads…", &format!("ask_delete_all_threads:{id}")).icon("trash"));
    }
    items
}

/// "Steps of this run · 3 AI steps · 5 tool uses · 1 failed · 12.3k tokens · $0.04 · 41.2 s".
fn trace_title(trace: &crate::runtime::trace::RunTrace) -> String {
    use crate::runtime::trace::{format_duration, format_tokens};
    let t = trace.totals();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = vec!["Steps of this run".to_string(), plural(t.ai_steps, "AI step", "AI steps"), plural(t.tool_uses, "tool use", "tool uses")];
    if t.errors > 0 {
        parts.push(format!("{} failed", t.errors));
    }
    if t.tokens > 0 {
        parts.push(format!("{}{} tokens", if t.partial { "≥ " } else { "" }, format_tokens(t.tokens)));
    }
    if let Some(c) = t.cost_usd {
        parts.push(format!("${c:.4}"));
    }
    parts.push(format_duration(t.duration_ms));
    parts.join(" · ")
}

/// One row per AI step and tool use; tool uses indented under the AI step that asked for them.
fn trace_rows(trace: &crate::runtime::trace::RunTrace) -> Vec<Node> {
    use crate::runtime::trace::{format_duration, format_tokens, StepKind};
    let t = trace.totals();
    let mut rows: Vec<Node> = Vec::new();
    for (i, step) in trace.steps.iter().enumerate() {
        let time = match step.duration_ms {
            Some(d) => format_duration(d),
            None if trace.ended_ms.is_some() => "still running when the turn ended".into(),
            None => "running…".into(),
        };
        let row = match &step.kind {
            StepKind::Ai { tokens, cost_usd, cost_estimated } => {
                let mut parts = vec!["AI step".to_string()];
                match tokens {
                    Some(tok) => {
                        let cached = if tok.cached > 0 { format!(" ({} from cache)", format_tokens(tok.cached)) } else { String::new() };
                        parts.push(format!("{} in{cached} · {} out", format_tokens(tok.input + tok.cached), format_tokens(tok.output)));
                    }
                    None => parts.push("tokens not reported".into()),
                }
                if let Some(c) = cost_usd {
                    parts.push(format!("{}${c:.4}", if *cost_estimated { "≈" } else { "" }));
                }
                if t.costliest == Some(i) {
                    parts.push("most expensive".into());
                }
                text(&parts.join(" · ")).font("caption").foreground(if t.costliest == Some(i) { "orange" } else { "secondary" })
            }
            StepKind::Tool { summary, failed, .. } => {
                let mut line = format!("    {summary} · {time}");
                if *failed {
                    line.push_str(" · failed");
                }
                if t.slowest == Some(i) {
                    line.push_str(" · slowest");
                }
                let color = if *failed { "red" } else if t.slowest == Some(i) { "orange" } else { "secondary" };
                text(&line).font("caption").foreground(color).max_lines(2)
            }
        };
        rows.push(row);
    }
    if t.partial {
        rows.push(
            text("This AI didn't report every token count, so some figures are missing rather than zero.")
                .font("caption")
                .foreground("tertiary"),
        );
    }
    if trace.steps.iter().any(|s| matches!(s.kind, StepKind::Ai { cost_estimated: true, .. })) {
        rows.push(text("≈ costs share the turn's total by each step's tokens.").font("caption").foreground("tertiary"));
    }
    rows
}
