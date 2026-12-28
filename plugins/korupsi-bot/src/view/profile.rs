//! Bot Profile & Configuration screen (collapsible v3 design):
//! pinned Profile Hero & Quick Stats card, search + Solo/Expand/Collapse
//! toolbar, and 4 grouped collapsible accordion clusters (Persona & Knowledge,
//! Engine & Safety, Workflow, Activity & Lifecycle).

use agent_runtime::RuntimeKind;
use korupsi_plugin_sdk::view::*;

use crate::harness::bot_custom_protocol_options;
use crate::state::AppState;
use crate::store::roster::{self, BotRole, TrustPolicy};

pub fn render(state: &AppState, bot_id: &str) -> Node {
    let Some(bot) = state.bot(bot_id) else {
        let header = hstack([button("Roster", "open_roster").icon("chevron.left").borderless(), spacer()]).padding(8.0);
        return vstack([header, divider(), empty_state("Bot Not Found", "person.crop.circle.badge.xmark", "Return to the roster.")]).spacing(0.0);
    };

    let engine_ready = state.engine_status.iter().find(|(k, _, _)| *k == bot.engine).map(|(_, ready, detail)| (*ready, detail.clone()));
    // As the sidebar draws it: its own color, else the Chief of Staff in the
    // theme's accent ("" here), else one picked from its id.
    let color = match bot.color.clone().filter(|c| c.len() == 7 && c.starts_with('#')) {
        Some(c) => c,
        None if bot.role == BotRole::ChiefOfStaff => String::new(),
        None => auto_color(&bot.id).to_string(),
    };
    let initial: String = bot.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into());

    // ── Slim Sticky Header ──
    let header = hstack([
        button("Chat", &format!("open_bot:{bot_id}")).icon("chevron.left").borderless(),
        text("/").foreground("tertiary"),
        text(&bot.name).font("headline").max_lines(1),
        spacer(),
        button("New Thread", &format!("new_thread:{bot_id}")).icon("square.and.pencil").borderless(),
        button("Save", &format!("save_profile:{bot_id}")).prominent(),
    ])
    .padding(8.0)
    .spacing(8.0);

    // ── Shared Data & Live Summaries ──
    let soul_text = roster::read_soul(&state.store, bot_id);
    let soul_lines = soul_text.lines().filter(|l| !l.trim().is_empty()).count();
    let mem_text = roster::read_memory(&state.store, bot_id);
    let mem_bytes = mem_text.len();
    let mem_lines = mem_text.lines().filter(|l| !l.trim().is_empty()).count();
    let routines_all = state.routines_for(bot_id);
    let active_routines = routines_all.iter().filter(|r| r.enabled).count();
    let all_changes = crate::store::changes::load_changes(&state.store, bot_id);
    let recent_changes = all_changes.iter().filter(|c| !c.undone).count();
    let assigned_skills = state.assigned_skills(bot_id);
    let approx_prompt_kb = ((soul_text.len() + mem_bytes.min(crate::harness::context::MAX_INLINE_MEMORY_BYTES) + assigned_skills.len() * 140 + 1200) as f64) / 1024.0;

    let query = state.profile_search.trim().to_lowercase();
    let matches_query = |keys: &str| query.is_empty() || keys.to_lowercase().contains(&query);
    let is_open = |sec: &str, keys: &str| {
        if !query.is_empty() && keys.to_lowercase().contains(&query) {
            true
        } else {
            state.profile_open_sections.contains(sec)
        }
    };

    // ── Pinned Profile Hero & Quick Stats Card ──
    let mut hero_top = vec![
        avatar(&initial, &color),
        text(&bot.name).subtitle(if bot.title.is_empty() { "No tagline set" } else { bot.title.as_str() }),
        spacer(),
    ];
    if !bot.department.is_empty() {
        hero_top.push(text(&bot.department).pill().foreground("accent"));
    }
    hero_top.push(match &engine_ready {
        Some((true, _)) => label(&format!("{} · Ready", bot.engine.label()), "checkmark.circle").pill().foreground("green"),
        Some((false, _)) => label(&format!("{} · Needs setup", bot.engine.label()), "exclamationmark.triangle").pill().foreground("orange"),
        None => text(bot.engine.label()).pill(),
    });
    let hero_section = section(
        "",
        [
            hstack(hero_top).spacing(10.0),
            divider(),
            hstack([
                stat("Threads", "bubble.left.and.bubble.right", &bot.threads.len().to_string()),
                stat("Automations", "clock", &format!("{active_routines} of {}", routines_all.len())),
                stat("Skills", "sparkles", &assigned_skills.len().to_string()),
                stat("Memory", "archivebox", &format!("{mem_lines} / 200 lines")),
            ]),
        ],
    )
    .footer(&format!(
        "{recent_changes} recent change{} · System prompt ≈ {approx_prompt_kb:.1} KB",
        if recent_changes == 1 { "" } else { "s" }
    ));

    // ── Toolbar: Search + Solo Mode + Expand / Collapse All ──
    let mut toolbar_items = vec![
        text_field("profile_search", "Find a setting (model, soul, mcp…)")
            .value(state.profile_search.as_str())
            .on_submit("profile_search_submit"),
    ];
    if !state.profile_search.is_empty() {
        toolbar_items.push(button("Clear", "profile_search_clear").borderless());
    }
    toolbar_items.extend([
        spacer(),
        button(if state.profile_solo_mode { "Solo: On" } else { "Solo mode" }, "profile_solo_mode")
            .checked(state.profile_solo_mode)
            .borderless(),
        button("Expand all", "profile_expand_all").borderless(),
        button("Collapse all", "profile_collapse_all").borderless(),
    ]);
    let toolbar = hstack(toolbar_items).spacing(6.0);

    // ══════════════════════════════════════════════════════════════════════
    // CLUSTER 1: Persona & Knowledge
    // ══════════════════════════════════════════════════════════════════════
    let mut persona_items: Vec<Node> = Vec::new();

    // 1.1 Identity & Role
    let id_keys = "identity name tagline title avatar color department pin role chief of staff manages";
    if matches_query(id_keys) {
        let mut swatches: Vec<(&str, &str)> = vec![("", "Automatic")];
        swatches.extend(TINTS.iter().map(|t| (*t, "")));
        let own_color = bot.color.clone().unwrap_or_default();
        if !own_color.is_empty() && !swatches.iter().any(|(v, _)| v.eq_ignore_ascii_case(&own_color)) {
            swatches.push((own_color.as_str(), "Custom"));
        }
        // As the mockup: the bot's look in one box, its role in another.
        let look_box = section(
            "",
            [
                hstack([
                    avatar(&initial, &color),
                    picker("profile_color", "", &swatches).picker_style("swatches").value(own_color.as_str()),
                    text_field("profile_color_hex", "#RRGGBB").value(""),
                ])
                .spacing(10.0)
                .labeled("Avatar & accent", "Color for its avatar and chat bubbles."),
                text_field("profile_name", "Name").value(bot.name.as_str()),
                text_field("profile_title", "Tagline").value(bot.title.as_str()).footer("One line under the name in the roster."),
                text_field("profile_dept", "Department").value(bot.department.as_str()),
                toggle("profile_pinned", "Pin to top of roster").value(bot.pinned),
            ],
        );
        let mut role_rows = vec![card_picker(
            "profile_role",
            "Role",
            &[
                PickerCard { value: "member", label: "Team member", subtitle: "Works on what it's asked", icon: "person", dot: "" },
                PickerCard { value: "chief", label: "Chief of Staff", subtitle: "Coordinates & delegates", icon: "crown", dot: "" },
            ],
        )
        .columns(2)
        .footer("A Chief of Staff hears its departments' issues, retries their work, and suggests setting changes.")
        .value(if bot.role == BotRole::ChiefOfStaff { "chief" } else { "member" })];
        if bot.role == BotRole::ChiefOfStaff {
            let all = bot.manages_all_departments;
            let mut scope = vec![picker("chief_scope", "Manages", &[("all", "All departments"), ("some", "Selected only")])
                .picker_style("segmented")
                .value(if all { "all" } else { "some" })
                .on_change(&format!("set_chief_scope:{bot_id}"))];
            // Its own department is always in, locked; with "All
            // departments" every other one is too (picked, not pickable).
            let own = if bot.department.is_empty() { "No department" } else { bot.department.as_str() };
            let mut picks = vec![toggle(&format!("own_charge_{bot_id}"), &format!("{own} · own"))
                .value(true)
                .chip_toggle()
                .disabled(true)
                .help("Its own department")];
            picks.extend(state.departments().into_iter().filter(|d| !d.eq_ignore_ascii_case(&bot.department)).map(|dept| {
                if all {
                    return toggle(&format!("all_charge_{dept}"), &dept).value(true).chip_toggle().disabled(true);
                }
                let checked = bot.also_in_charge_of.iter().any(|d| d.eq_ignore_ascii_case(&dept));
                toggle(&format!("also_charge_{dept}"), &dept)
                    .value(checked)
                    .chip_toggle()
                    .on_change(&format!("toggle_also_charge:{bot_id}:{dept}"))
            }));
            for row in picks.chunks(5) {
                scope.push(hstack(row.iter().cloned().chain([spacer()])).spacing(6.0).under_fields());
            }
            let hint = if all { "Includes departments you add later." } else { "Pick the departments it coordinates besides its own." };
            scope.push(hstack([text(hint).font("caption").foreground("secondary")]).under_fields());
            role_rows.push(vstack(scope));
        }

        let id_summary = format!(
            "{} · {}{}",
            bot.name,
            if bot.department.is_empty() { "No department" } else { bot.department.as_str() },
            if bot.role == BotRole::ChiefOfStaff && bot.name != "Chief of Staff" { " · Chief of Staff" } else { "" }
        );
        persona_items.push(
            accordion("Identity & Role", [look_box, section("", role_rows)])
                .icon("person")
                .subtitle(&id_summary)
                .footer("How the bot appears in your roster and whether it coordinates other departments.")
                .expanded_if(is_open("identity", id_keys))
                .on_change("profile_toggle_sec:identity"),
        );
    }

    // 1.2 Soul (SOUL.md)
    let soul_keys = "soul persona instructions system prompt soul.md rules";
    if matches_query(soul_keys) {
        // One box: the file's path and actions, the editor, its size.
        let soul_box = section(
            "",
            [vstack([
                hstack([
                    text(&short_path(&roster::soul_path(&state.store, bot_id))).font("monospaced").foreground("tertiary").max_lines(1).selectable(),
                    spacer(),
                    button("Open", &format!("open_soul_file:{bot_id}")).icon("arrow.up.right.square").borderless(),
                    button("Reveal", &format!("reveal_bot_dir:{bot_id}")).icon("folder").borderless(),
                ]),
                text_field("profile_soul_edit", "").value(soul_text.as_str()).multiline(10),
                hstack([
                    text(&format!("{soul_lines} lines · {:.1} KB", soul_text.len() as f64 / 1024.0)).font("caption").foreground("secondary"),
                    spacer(),
                    button("Save SOUL.md", &format!("save_soul:{bot_id}")).prominent(),
                ]),
            ])],
        );
        persona_items.push(
            accordion("Soul", [soul_box])
                .icon("sparkles")
                .subtitle(&format!("SOUL.md · {soul_lines} lines"))
                .footer("Standing instructions sent as the bot's system prompt on every turn.")
                .expanded_if(is_open("soul", soul_keys))
                .on_change("profile_toggle_sec:soul"),
        );
    }

    // 1.3 Skills
    let skills_keys = "skills slash commands learned procedures teach library";
    if matches_query(skills_keys) {
        let mut skill_rows = vec![hstack([
            text(&format!("{} in your library", state.skills.len())).font("caption").foreground("secondary"),
            spacer(),
            button("Manage library", "open_skills").icon("arrow.up.right.square").borderless(),
        ])];
        if state.skills.len() > 6 || !state.skill_filter.is_empty() {
            let mut filter = vec![text_field("skill_filter", "Filter skills").value(state.skill_filter.as_str()).on_submit("skill_filter_submit")];
            if !state.skill_filter.is_empty() {
                filter.push(button("Clear", "skill_filter_clear").borderless());
            }
            skill_rows.push(hstack(filter).spacing(6.0));
        }
        let skill_q = state.skill_filter.trim().to_lowercase();
        let shown_skills = state.skills.iter().filter(|s| skill_q.is_empty() || s.name.to_lowercase().contains(&skill_q) || s.slash_name().to_lowercase().contains(&skill_q));
        skill_rows.extend(shown_skills.map(|s| {
            let assigned = bot.skill_ids.iter().any(|id| id == &s.id);
            hstack([
                text(&format!("/{}", s.slash_name())).subtitle(&s.name).icon("sparkles"),
                spacer(),
                toggle(&format!("skill_assign_{}", s.id), "")
                    .value(assigned)
                    .on_change(&format!("toggle_bot_skill:{bot_id}:{}", s.id)),
            ])
        }));
        if state.skills.is_empty() {
            skill_rows.push(text("No skills in the library yet.").font("caption").foreground("secondary"));
        }
        // The project's own skills: always on while the bot works there.
        let project = state.project_skills(bot_id);
        if !project.is_empty() {
            skill_rows.push(divider());
            skill_rows.push(text("FROM THIS PROJECT · always on here, changed in the project").font("caption").foreground("secondary"));
            for p in &project {
                let slash = if p.model_only { p.skill.name.clone() } else { format!("/{}", p.skill.slash_name()) };
                skill_rows.push(
                    hstack([
                        text(&slash).subtitle(&format!("{} · {}", p.folder, p.skill.description)).icon("folder"),
                        spacer(),
                        button("Open", &format!("open_workspace_file:{}", p.skill.path.display())).borderless(),
                    ])
                    .spacing(6.0),
                );
            }
        }
        persona_items.push(
            accordion("Skills", [section("", skill_rows)])
                .icon("book")
                .subtitle(&format!("{} of {} enabled", assigned_skills.len(), state.skills.len()))
                .footer("Slash commands from your skills library that this bot can invoke.")
                .expanded_if(is_open("skills", skills_keys))
                .on_change("profile_toggle_sec:skills"),
        );
    }

    // 1.4 Memory (MEMORY.md & Team memory)
    let mem_keys = "memory notes remember topics team memory dream upkeep memory.md";
    if matches_query(mem_keys) {
        let mem_gauge = crate::harness::memory_upkeep::gauge_for(&mem_text);
        let topics = crate::harness::memory_upkeep::list_topics(&state.store, bot_id);
        let mem_tab = if state.profile_doc_tab == "team" { "team" } else { "memory" };
        let tabs = picker("profile_doc_tab", "", &[("memory", "MEMORY.md"), ("team", "Team memory")])
            .picker_style("tabs")
            .value(mem_tab)
            .on_change("profile_doc_tab");
        let doc = if mem_tab == "team" {
            let team_mem = crate::harness::memory_upkeep::read_team_memory(&state.store);
            vstack([
                text("Every bot on the roster reads this file.").font("caption").foreground("secondary"),
                text_field("profile_team_memory_edit", "").value(team_mem.as_str()).multiline(10),
                hstack([spacer(), button("Save Team Memory", "save_team_memory").prominent()]),
            ])
        } else {
            let topic_summary = if topics.is_empty() {
                "No topic files yet".to_string()
            } else {
                format!("Topics: {}", topics.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "))
            };
            vstack([
                hstack([
                    text(&short_path(&roster::memory_path(&state.store, bot_id))).font("monospaced").foreground("tertiary").max_lines(1).selectable(),
                    spacer(),
                    button("Dream Upkeep", &format!("dream_memory:{bot_id}"))
                        .icon("sparkles")
                        .borderless()
                        .help("Deduplicate bullets & archive expired entries"),
                    button("Open", &format!("open_memory_file:{bot_id}")).icon("arrow.up.right.square").borderless(),
                    button("Clear", &format!("clear_memory:{bot_id}")).icon("trash").borderless().destructive(),
                ]),
                text_field("profile_memory_edit", "").value(mem_text.as_str()).multiline(10),
                hstack([
                    text(&mem_gauge.label()).font("caption").foreground(mem_gauge.color()),
                    spacer(),
                    text(&topic_summary).font("caption").foreground("secondary"),
                    button("Save MEMORY.md", &format!("save_memory:{bot_id}")).prominent(),
                ])
                .spacing(8.0),
            ])
        };
        persona_items.push(
            accordion("Memory", [section("", [tabs, doc])])
                .icon("archivebox")
                .subtitle(&format!("{mem_lines} / 200 lines · {mem_bytes} B"))
                .footer("What the bot retains between conversations. Secrets are automatically redacted on save.")
                .expanded_if(is_open("memory", mem_keys))
                .on_change("profile_toggle_sec:memory"),
        );
    }

    // ══════════════════════════════════════════════════════════════════════
    // CLUSTER 2: Engine & Safety
    // ══════════════════════════════════════════════════════════════════════
    let mut engine_items: Vec<Node> = Vec::new();

    // 2.1 Model & Engine
    let model_keys = "model engine provider cli effort reasoning claude codex antigravity agy grok acp api ollama failover fallback quota rate limit custom";
    if matches_query(model_keys) {
        let engine_subtitles: Vec<(String, &'static str, &'static str)> = RuntimeKind::ALL
            .iter()
            .map(|k| {
                let status = state.engine_status.iter().find(|(e, _, _)| e == k);
                let (default_sub, icon) = match k {
                    RuntimeKind::Claude => ("Your local login", "sparkles"),
                    RuntimeKind::Codex => ("OpenAI's agent CLI", "terminal"),
                    RuntimeKind::Antigravity => ("Gemini via agy", "bolt"),
                    RuntimeKind::Grok => ("xAI via ACP", "cube"),
                    RuntimeKind::Acp => ("OpenCode, Gemini CLI…", "puzzlepiece.extension"),
                    RuntimeKind::Api => ("Cloud APIs & Ollama", "network"),
                    RuntimeKind::Custom => ("Your own CLI", "gearshape"),
                };
                match status {
                    Some((_, true, _)) => (default_sub.to_string(), icon, "green"),
                    Some((_, false, _)) => ("Not installed".to_string(), icon, "gray"),
                    None => (default_sub.to_string(), icon, ""),
                }
            })
            .collect();
        let engine_cards: Vec<PickerCard> = RuntimeKind::ALL
            .iter()
            .zip(engine_subtitles.iter())
            .map(|(k, (sub, icon, dot))| PickerCard {
                value: k.id(),
                label: k.label(),
                subtitle: sub.as_str(),
                icon,
                dot,
            })
            .collect();
        let effort_options: &[(&str, &str)] = &[
            ("default", "Default"),
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Extra High"),
        ];

        // The engine cards, its status as a banner and what it is.
        let mut engine_part = vec![card_picker("profile_engine", "", &engine_cards)
            .value(bot.engine.id())
            .on_change(&format!("profile_engine_changed:{bot_id}"))];
        if let Some((ready, detail)) = &engine_ready {
            engine_part.push(
                hstack([
                    label(&format!("{} · {detail}", bot.engine.label()), if *ready { "checkmark.circle" } else { "exclamationmark.triangle" })
                        .pill()
                        .foreground(if *ready { "green" } else { "orange" }),
                    spacer(),
                    button("Re-check Providers", "refresh_engines").icon("arrow.clockwise").borderless(),
                ])
                .spacing(6.0),
            );
        }
        engine_part.push(text(bot.engine.summary()).font("caption").foreground("secondary"));
        let mut runtime_rows = vec![vstack(engine_part).spacing(8.0)];
        if bot.engine == RuntimeKind::Claude && !state.config.claude_endpoints.is_empty() {
            let mut ep_opts: Vec<(&str, &str)> = vec![("", "Default (Anthropic)")];
            for ep in &state.config.claude_endpoints {
                ep_opts.push((ep.id.as_str(), ep.name.as_str()));
            }
            runtime_rows.push(
                picker("profile_claude_endpoint", "Claude Endpoint", &ep_opts)
                    .value(bot.claude_endpoint_id.as_deref().unwrap_or(""))
                    .footer("Passes ANTHROPIC_BASE_URL + Keychain token to Claude Code so native tools keep working."),
            );
        }
        match state.model_options(bot) {
            Some(mut models) => {
                let known = models.iter().any(|(v, _)| *v == bot.model);
                if !known {
                    models.push((bot.model.clone(), format!("{} (custom)", bot.model)));
                }
                models.push((crate::CUSTOM_MODEL.to_string(), "Custom ID…".to_string()));
                let typing = state.profile_custom_model.as_deref() == Some(bot_id);
                let options: Vec<(&str, &str)> = models.iter().map(|(v, l)| (v.as_str(), l.as_str())).collect();
                runtime_rows.push(
                    picker("profile_model_pick", "Model", &options)
                        .value(if typing { crate::CUSTOM_MODEL } else { bot.model.as_str() })
                        .footer(&format!("From {}'s own list. Threads can still pick their own.", bot.engine.label()))
                        .on_change(&format!("profile_model_pick:{bot_id}")),
                );
                if typing {
                    runtime_rows.push(text_field("profile_model", "Model ID, as the CLI's --model takes it").value(if known { "" } else { bot.model.as_str() }));
                }
            }
            None => runtime_rows.push(text_field("profile_model", "Model (\"default\" = the engine's)").value(bot.model.as_str())),
        }
        runtime_rows.push(picker("profile_effort", "Reasoning effort", effort_options).picker_style("segmented").value(bot.effort.as_str()));

        let custom_thread_models = crate::store::threads::count_custom_model_threads(bot);
        if custom_thread_models > 0 {
            runtime_rows.push(hstack([
                text(&format!("{custom_thread_models} thread(s) use their own model.")).font("caption").foreground("secondary"),
                spacer(),
                button("Switch Them Too", &format!("switch_all_thread_models:{bot_id}")).borderless(),
            ]));
        }

        if bot.engine == RuntimeKind::Acp {
            let mut acp_opts: Vec<(&str, &str)> = agent_runtime::acp::ACP_PRESETS.iter().map(|p| (p.id, p.label)).collect();
            for c in &state.config.custom_acp {
                acp_opts.push((c.id.as_str(), c.display_name.as_str()));
            }
            let cur_acp = bot.acp_preset.as_deref().unwrap_or("opencode");
            runtime_rows.push(picker("profile_acp_preset", "ACP Agent Preset", &acp_opts).value(cur_acp));
            let update_cmd = agent_runtime::failover::update_hint_for(cur_acp);
            runtime_rows.push(hstack([
                text(&format!("Update CLI: `{update_cmd}`")).font("caption").foreground("tertiary"),
                spacer(),
                button("Discover ACP Models", &format!("refresh_acp_models:{bot_id}")).borderless(),
            ]));
        }

        if bot.engine == RuntimeKind::Api {
            let api_labels: Vec<(&str, String)> = agent_runtime::openai_compat::API_PROVIDERS
                .iter()
                .map(|p| {
                    let ready = if !p.needs_key {
                        true
                    } else if cfg!(test) {
                        false
                    } else {
                        agent_backends::keychain::get(p.keychain_account).is_some()
                            || agent_backends::keychain::get(&format!("kbot-api:{}", p.id)).is_some()
                    };
                    let lbl = if ready {
                        format!("● {} (ready)", p.label)
                    } else {
                        format!("○ {} — needs API key", p.label)
                    };
                    (p.id, lbl)
                })
                .collect();
            let api_opts: Vec<(&str, &str)> = api_labels.iter().map(|(id, l)| (*id, l.as_str())).collect();
            let cur_api = bot.api_provider.as_deref().unwrap_or("ollama");
            runtime_rows.push(picker("profile_api_provider", "Provider Rail (Cloud API & Local)", &api_opts).value(cur_api));
            runtime_rows.push(
                text_field("profile_api_base_url", "Custom Base URL (optional; blank uses provider default)")
                    .value(bot.api_base_url.as_deref().unwrap_or("")),
            );
            if let Some(preset) = agent_runtime::openai_compat::find_api_provider(cur_api) {
                if preset.needs_key {
                    let has_key = agent_backends::keychain::get(preset.keychain_account).is_some()
                        || agent_backends::keychain::get(&format!("kbot-api:{}", preset.id)).is_some();
                    runtime_rows.push(hstack([
                        text_field("profile_api_key", if has_key { "API key saved in Keychain (enter to replace)" } else { "Enter API key (saved to OS Keychain)…" }),
                        button("Save Key", &format!("save_api_provider_key:{bot_id}:{cur_api}")).borderless(),
                    ]));
                }
            }
        }

        if bot.engine == RuntimeKind::Custom {
            let cfg = bot.custom_cli.clone().unwrap_or_default();
            runtime_rows.push(text_field("profile_custom_bin", "Custom CLI binary path").value(cfg.binary.as_str()));
            runtime_rows.push(text_field("profile_custom_args", "Custom CLI arguments (space separated)").value(cfg.args.join(" ")));
            let proto_val = match cfg.protocol {
                agent_runtime::custom::CustomProtocol::StreamJson => "stream-json",
                agent_runtime::custom::CustomProtocol::PlainText => "plain-text",
            };
            runtime_rows.push(picker("profile_custom_proto", "Protocol", bot_custom_protocol_options()).value(proto_val));
        }

        let mut fb_opts: Vec<(&str, &str)> = vec![("none", "None (stay on primary AI)")];
        fb_opts.extend(RuntimeKind::ALL.iter().map(|k| (k.id(), k.label())));
        let cur_fb = bot.failover.fallback_engine.map_or("none", RuntimeKind::id);
        let fb_summary = bot.failover.fallback_engine.map_or("Off", RuntimeKind::label);
        runtime_rows.push(disclosure(
            &format!("Failover on quota or rate limit · {fb_summary}"),
            [
                picker("profile_fb_engine", "Fallback engine", &fb_opts).value(cur_fb),
                text_field("profile_fb_model", "Fallback model (optional)").value(bot.failover.fallback_model.as_deref().unwrap_or("")),
            ],
        ));

        let model_display = if bot.model.is_empty() || bot.model == "default" {
            "Default".to_string()
        } else {
            bot.model.clone()
        };
        let mut model_acc = accordion("Model & Engine", [section("", runtime_rows)])
            .icon("cpu")
            .footer("Bring your own agent: choose which CLI or API powers this bot.")
            .subtitle(&format!("{} · {model_display}", bot.engine.label()))
            .expanded_if(is_open("model", model_keys))
            .on_change("profile_toggle_sec:model");
        if let Some((ready, _)) = &engine_ready {
            model_acc = model_acc.dot(if *ready { "green" } else { "orange" });
            if !*ready {
                model_acc = model_acc.foreground("orange");
            }
        }
        engine_items.push(model_acc);
    }

    // 2.2 Permissions
    let perm_keys = "permissions trust approve auto mode autonomous ask tool groups";
    if matches_query(perm_keys) {
        let trust_cards: Vec<PickerCard> = TrustPolicy::ALL
            .iter()
            .map(|t| match t {
                TrustPolicy::Ask => PickerCard { value: t.id(), label: "Ask every time", subtitle: "Asks before each tool call", icon: "hand.raised", dot: "" },
                TrustPolicy::AutoEdit => PickerCard { value: t.id(), label: "Auto-approve edits", subtitle: "Asks for Bash & delegations", icon: "checkmark.shield", dot: "" },
                TrustPolicy::Autonomous => PickerCard { value: t.id(), label: "Autonomous", subtitle: "Runs everything; guards stay", icon: "bolt", dot: "" },
            })
            .collect();
        let groups = crate::harness::mcp_bridge::OPTIONAL_TOOL_GROUPS;
        let groups_on = groups.iter().filter(|(gid, _)| !bot.disabled_tool_groups.iter().any(|d| d.eq_ignore_ascii_case(gid))).count();
        let group_toggles: Vec<Node> = groups
            .iter()
            .map(|(gid, glabel)| {
                let enabled = !bot.disabled_tool_groups.iter().any(|d| d.eq_ignore_ascii_case(gid));
                toggle(&format!("tool_grp_{gid}"), glabel)
                    .value(enabled)
                    .on_change(&format!("toggle_tool_group:{bot_id}:{gid}"))
            })
            .collect();
        let perm_rows = vec![section(
            "",
            [
                card_picker("profile_trust", "", &trust_cards).value(bot.trust.id()),
                disclosure(&format!("Tool groups · {groups_on} of {} on", groups.len()), group_toggles),
            ],
        )];
        let trust_label = match bot.trust {
            TrustPolicy::Ask => "Ask every time",
            TrustPolicy::AutoEdit => "Auto-approve edits",
            TrustPolicy::Autonomous => "Autonomous",
        };
        engine_items.push(
            accordion("Permissions", perm_rows)
                .icon("checkmark.shield")
                .footer("Control what actions the bot may execute without asking for confirmation.")
                .subtitle(&format!("{trust_label} · {groups_on} / {} tool groups", groups.len()))
                .expanded_if(is_open("permissions", perm_keys))
                .on_change("profile_toggle_sec:permissions"),
        );
    }

    // 2.3 Access & Delegation (Working folder, MCP servers, Always-allowed grants, Peers)
    let access_keys = "access works on folder workspace cwd chrome browser profile mcp servers tools always allow grants consult delegate peers bots";
    if matches_query(access_keys) {
        let folder_box = section(
            "",
            [hstack([
                text_field("profile_cwd", "Bot's own folder").value(bot.cwd.as_deref().unwrap_or("")),
                button("Browse…", &format!("choose_bot_cwd:{bot_id}")).icon("folder"),
            ])
            .spacing(6.0)
            .labeled("Working folder", "Where this bot reads and saves files. Leave blank to use its own private folder.")],
        );

        let mut mcp_rows = vec![hstack([
            text("Use every enabled server").subtitle("Newly enabled servers are included automatically."),
            spacer(),
            toggle("bot_use_all_mcp", "")
                .value(bot.use_all_mcp_servers)
                .on_change(&format!("toggle_bot_all_mcp:{bot_id}")),
        ])];
        if !bot.use_all_mcp_servers {
            for srv in &state.mcp_servers {
                let checked = bot.mcp_server_ids.iter().any(|id| id == &srv.id);
                mcp_rows.push(hstack([
                    text(&srv.name).subtitle(if srv.enabled { "Enabled in Settings" } else { "Off in Settings" }).icon("puzzlepiece.extension"),
                    spacer(),
                    toggle(&format!("bot_mcp_{}", srv.id), "")
                        .value(checked)
                        .on_change(&format!("toggle_bot_mcp:{bot_id}:{}", srv.id)),
                ]));
            }
        }
        mcp_rows.push(hstack([button("Manage MCP servers", "open_mcp_servers").icon("arrow.up.right.square").borderless(), spacer()]));

        let mut grant_rows: Vec<Node> = Vec::new();
        if !bot.always_allow_tools.is_empty() {
            grant_rows.push(hstack([
                text("Always allowed").subtitle(&format!("{} · saved from \u{201c}Always allow\u{201d} prompts in chat", bot.always_allow_tools.join(", "))),
                spacer(),
                button("Reset", &format!("reset_bot_rules:{bot_id}")).borderless(),
            ]));
        }
        let peers: Vec<_> = state.bots.iter().filter(|p| !p.archived && p.id != bot.id).collect();
        if !peers.is_empty() {
            let allowed = peers.iter().filter(|p| bot.can_talk_to(&p.id)).count();
            let peer_summary = if allowed == peers.len() {
                "Every bot".to_string()
            } else if allowed == 0 {
                "Nobody".to_string()
            } else {
                format!("{allowed} of {} bots", peers.len())
            };
            let chips: Vec<Node> = peers
                .iter()
                .map(|p| {
                    toggle(&format!("peer_allow_{}", p.id), &p.name)
                        .value(bot.can_talk_to(&p.id))
                        .chip_toggle()
                        .on_change(&format!("toggle_allowed_peer:{bot_id}:{}", p.id))
                })
                .collect();
            let mut peer_rows: Vec<Node> = Vec::new();
            for (i, c) in chips.chunks(4).enumerate() {
                let row = hstack(c.iter().cloned().chain([spacer()])).spacing(6.0);
                peer_rows.push(if i == 0 { row.labeled("May consult or delegate", &peer_summary) } else { row.under_fields() });
            }
            if bot.allowed_peers.is_some() {
                peer_rows.push(hstack([button("Let it talk to every bot", &format!("clear_peer_limits:{bot_id}")).borderless(), spacer()]).under_fields());
            }
            grant_rows.push(vstack(peer_rows));
        }
        // Browser access: isolated Built-in Browser (bot-owned or shared profile) or "My Chrome" profiles.
        let installs = crate::browser::installs();
        let builtin_chrome = crate::browser::builtin::find_chrome_executable();
        let mut chrome_opts: Vec<(String, String)> = vec![(String::new(), "Off: no browser".into())];
        if let Some((label, _)) = &builtin_chrome {
            chrome_opts.push((crate::browser::BUILTIN_PROFILE.into(), format!("Built-in Browser (this bot's own {label})")));
        } else {
            chrome_opts.push((crate::browser::BUILTIN_PROFILE.into(), "Built-in Browser (this bot's own profile)".into()));
        }
        for bp in &state.config.browser_profiles {
            chrome_opts.push((format!("{}{}", crate::browser::BUILTIN_SHARED_PREFIX, bp.id), format!("Shared Browser: {}", bp.name)));
        }
        for install in &installs {
            for p in crate::browser::profiles(&install.dir) {
                let mut label = p.name.clone();
                if !p.email.is_empty() && p.email != p.name {
                    label = format!("{label} ({})", p.email);
                }
                if installs.len() > 1 {
                    label = format!("{label} · {}", install.label);
                }
                chrome_opts.push((p.dir, label));
            }
        }
        let sharing = installs.iter().any(|i| crate::browser::active_port(&i.dir).is_some());
        let is_builtin = bot.chrome_profile.as_deref().is_some_and(crate::browser::is_builtin_profile);
        let is_shared_builtin = bot
            .chrome_profile
            .as_deref()
            .is_some_and(|p| p.starts_with(crate::browser::BUILTIN_SHARED_PREFIX));
        let chrome_hint = if is_shared_builtin {
            "Shared built-in Chrome profile: every bot assigned to this profile shares the same saved logins, cookies, and cache."
        } else if is_builtin {
            if builtin_chrome.is_some() {
                "Runs an isolated Chrome with its own profile for this bot (never touches your personal Chrome or Keychain)."
            } else {
                "No Chrome/Chromium binary detected yet. Install Google Chrome or set KORUPSI_BOT_CHROME_PATH."
            }
        } else if installs.is_empty() && builtin_chrome.is_none() {
            "No Chrome found on this computer."
        } else if sharing {
            "The bot opens its own tab in your Chrome, in this profile, signed in as you."
        } else {
            "Choose Built-in Browser (own or shared profile), or turn on chrome://inspect/#remote-debugging for My Chrome."
        };
        let chrome_refs: Vec<(&str, &str)> = chrome_opts.iter().map(|(v, l)| (v.as_str(), l.as_str())).collect();
        let mut browser_rows = vec![picker("profile_chrome", "Browser", &chrome_refs)
            .value(bot.chrome_profile.as_deref().unwrap_or(""))
            .footer(chrome_hint)
            .on_change(&format!("set_chrome_profile:{bot_id}"))];
        if is_builtin {
            browser_rows.push(
                hstack([
                    button("Open Window", &format!("open_builtin_browser:{bot_id}"))
                        .icon("macwindow")
                        .prominent(),
                    button("Close", &format!("close_builtin_browser:{bot_id}"))
                        .icon("xmark.circle")
                        .borderless(),
                    spacer(),
                ])
                .spacing(6.0)
                .labeled("Browser window", "Open visibly to log in once or watch live."),
            );
        }
        if let Some(pid) = bot.chrome_profile.as_deref().and_then(|p| p.strip_prefix(crate::browser::BUILTIN_SHARED_PREFIX)) {
            browser_rows.push(
                hstack([
                    button("Delete Shared Profile…", &format!("ask_delete_browser_profile:{pid}")).icon("trash").borderless().destructive(),
                    spacer(),
                ])
                .labeled("Manage", "Erase this profile's saved logins for every bot."),
            );
            if let Some(confirm) = super::profile_delete_confirm(state, pid) {
                browser_rows.push(confirm);
            }
        }
        browser_rows.push(
            hstack([
                text_field("new_browser_profile_name", "New shared profile…"),
                button("Create & Use", &format!("create_browser_profile:{bot_id}")).icon("plus"),
            ])
            .spacing(6.0)
            .labeled("Shared profile", "Share one login across multiple bots."),
        );
        let browser_box = section("", browser_rows);

        let mut access_rows = vec![folder_box, browser_box, section("MCP SERVERS", mcp_rows)];
        if !grant_rows.is_empty() {
            access_rows.push(section("GRANTS & PEERS", grant_rows));
        }

        let cwd_short = bot
            .cwd
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|p| std::path::Path::new(p).file_name().and_then(|n| n.to_str()))
            .unwrap_or("Active workspace");
        let mcp_summary = if bot.use_all_mcp_servers {
            "all MCP servers".to_string()
        } else {
            format!("{} MCP server(s)", bot.mcp_server_ids.len())
        };
        engine_items.push(
            accordion("Access & Delegation", access_rows)
                .icon("network")
                .footer("Workspace scope, connected MCP servers, and which peer bots it can consult.")
                .subtitle(&format!("{cwd_short} · {mcp_summary}"))
                .expanded_if(is_open("access", access_keys))
                .on_change("profile_toggle_sec:access"),
        );
    }

    // ══════════════════════════════════════════════════════════════════════
    // CLUSTER 3: Workflow
    // ══════════════════════════════════════════════════════════════════════
    let mut workflow_items: Vec<Node> = Vec::new();

    // 3.1 Automations
    let auto_keys = "automations routines schedule cron tasks webhook run";
    if matches_query(auto_keys) {
        let now = crate::store::now_secs();
        let mut routine_rows: Vec<Node> = routines_all
            .iter()
            .map(|r| {
                let timing = match (r.enabled, r.next_run_secs) {
                    _ if r.is_done(now) => format!("{} · Done", r.schedule),
                    (true, Some(next)) => format!("{} · Next {}", r.schedule, crate::store::routines::format_when(next, now)),
                    (false, _) if r.when.is_some() => format!("{} · Paused", r.schedule),
                    _ => r.schedule.clone(),
                };
                hstack([
                    text(&r.name).subtitle(&timing).icon("clock"),
                    spacer(),
                    if r.enabled { label("Active", "circle.fill").pill().foreground("green") } else { text("Paused").pill() },
                    button("Run now", &format!("run_routine:{bot_id}:{}", r.id)).icon("play").borderless(),
                    button("Edit", &format!("edit_routine:{bot_id}:{}", r.id)).icon("pencil").icon_only().borderless(),
                ])
                .spacing(10.0)
            })
            .collect();
        if routine_rows.is_empty() {
            routine_rows.push(
                text("No automations yet. Ask this bot to do something on a schedule, or make one here.")
                    .font("caption")
                    .foreground("secondary"),
            );
        }
        routine_rows.push(hstack([
            button("New Automation", &format!("new_routine:{bot_id}")).icon("plus"),
            button("See all automations", "open_automations").borderless(),
            spacer(),
        ]));
        let next_run = routines_all
            .iter()
            .filter(|r| r.enabled)
            .filter_map(|r| r.next_run_secs)
            .min()
            .map(|n| format!(" · next {}", crate::store::routines::format_when(n, now)))
            .unwrap_or_default();
        let auto_summary = if routines_all.is_empty() {
            "None scheduled".to_string()
        } else {
            format!("{active_routines} active of {}{next_run}", routines_all.len())
        };
        let mut auto_acc = accordion("Automations", [section("", routine_rows)])
            .icon("calendar.badge.clock")
            .footer("Scheduled routines this bot runs automatically.")
            .subtitle(&auto_summary)
            .expanded_if(is_open("automations", auto_keys))
            .on_change("profile_toggle_sec:automations");
        if active_routines > 0 {
            auto_acc = auto_acc.dot("green");
        }
        workflow_items.push(auto_acc);
    }

    // ══════════════════════════════════════════════════════════════════════
    // CLUSTER 4: Activity & Lifecycle
    // ══════════════════════════════════════════════════════════════════════
    let mut lifecycle_items: Vec<Node> = Vec::new();

    // 4.1 History (real changes from store::changes with working Undo)
    let hist_keys = "history changes undo rollback log";
    if matches_query(hist_keys) {
        let mut hist_rows: Vec<Node> = all_changes
            .iter()
            .rev()
            .take(10)
            .map(|c| {
                let mut row_items = vec![
                    text(&c.summary).subtitle(if c.undone { "Reverted" } else { "Recorded profile change" }).icon("clock.arrow.circlepath"),
                    spacer(),
                ];
                if c.undone {
                    row_items.push(text("Undone").pill());
                } else {
                    row_items.push(
                        button("Undo", &format!("undo_change:{bot_id}:{}", c.id))
                            .icon("arrow.uturn.backward")
                            .borderless(),
                    );
                }
                hstack(row_items).spacing(10.0)
            })
            .collect();
        if hist_rows.is_empty() {
            hist_rows.push(text("No recorded profile changes yet.").font("caption").foreground("secondary"));
        }
        lifecycle_items.push(
            accordion("History", [section("", hist_rows)])
                .icon("clock.arrow.circlepath")
                .footer("Recent profile edits by you or by a bot. Click Undo to restore the previous value.")
                .subtitle(&format!("{recent_changes} recent change{}", if recent_changes == 1 { "" } else { "s" }))
                .expanded_if(is_open("history", hist_keys))
                .on_change("profile_toggle_sec:history"),
        );
    }

    // 4.1b Live Inspector (raw engine events, tool calls, reconnects)
    let insp_keys = "inspector log events tools raw engine output debug";
    if matches_query(insp_keys) {
        let events = state.live.get(bot_id).map(|l| &l.inspector_events);
        let count = events.map_or(0, std::collections::VecDeque::len);
        let mut insp_rows: Vec<Node> = Vec::new();
        if let Some(ev) = events.filter(|e| !e.is_empty()) {
            let log_text: String = ev.iter().rev().take(40).cloned().collect::<Vec<_>>().join("\n");
            insp_rows.push(code(&log_text));
            insp_rows.push(hstack([
                spacer(),
                button("Clear Log", &format!("clear_inspector_log:{bot_id}")).icon("trash").borderless(),
            ]));
        } else {
            insp_rows.push(
                text("No engine events recorded yet. Tool calls, approvals, notices, and turn results appear here live.")
                    .font("caption")
                    .foreground("secondary"),
            );
        }
        lifecycle_items.push(
            accordion("Live Inspector", [section("", insp_rows)])
                .icon("waveform.path.ecg")
                .subtitle(&format!("{count} event{}", if count == 1 { "" } else { "s" }))
                .footer("Recent raw engine events, tool calls, permission requests, and turn results (newest first).")
                .expanded_if(is_open("inspector", insp_keys))
                .on_change("profile_toggle_sec:inspector"),
        );
    }

    // 4.2 Manage Bot
    let manage_keys = "manage restart duplicate export delete hide reveal folder danger";
    if matches_query(manage_keys) {
        let manage_row = |title: &str, detail: &str, button_node: Node| hstack([text(title).subtitle(detail), spacer(), button_node]).spacing(10.0);
        let actions = section(
            "",
            [
                manage_row("Restart process", "Stops the running CLI; the next message spawns a fresh session.", button("Restart", &format!("restart_bot:{bot_id}")).icon("arrow.clockwise")),
                manage_row("Duplicate", "Creates a copy with the same persona, settings, and skills.", button("Duplicate", &format!("duplicate_bot:{bot_id}")).icon("doc.on.doc")),
                manage_row(
                    "Export department",
                    &format!("Writes {}'s team.md to share or re-import.", bot.department),
                    button("Export", &format!("export_dept:{}", bot.department)).icon("square.and.arrow.up"),
                ),
                manage_row("Bot folder", "SOUL.md, MEMORY.md, and threads in Finder.", button("Reveal", &format!("reveal_bot_dir:{bot_id}")).icon("folder")),
            ],
        );
        // The danger zone: hiding a built-in helper, deleting any other bot.
        let danger_row = if bot.is_builtin_helper {
            manage_row(
                "Built-in helper",
                &format!("{} cannot be deleted. Hide it to remove it from the sidebar.", bot.name),
                button(if bot.hidden_from_sidebar { "Show in Sidebar" } else { "Hide from Sidebar" }, &format!("toggle_hide_bot:{bot_id}")),
            )
        } else if state.confirm_delete_bot.as_deref() == Some(bot_id) {
            hstack([
                label("Delete this bot, its threads and memory permanently?", "exclamationmark.triangle").foreground("red"),
                spacer(),
                button("Cancel", "cancel_delete_bot").borderless(),
                button("Delete", &format!("confirm_delete_bot:{bot_id}")).icon("trash").destructive(),
            ])
            .spacing(6.0)
        } else {
            hstack([
                text("Delete bot").subtitle("Permanently removes the bot, its threads, and its memory.").foreground("red"),
                spacer(),
                button("Delete…", &format!("ask_delete_bot:{bot_id}")).icon("trash").destructive(),
            ])
        };
        let action_rows = vec![actions, section("", [danger_row]).destructive()];
        lifecycle_items.push(
            accordion("Manage Bot", action_rows)
                .icon("gearshape")
                .foreground("red")
                .subtitle("Restart, duplicate, export, delete")
                .expanded_if(is_open("manage", manage_keys))
                .on_change("profile_toggle_sec:manage"),
        );
    }

    // The later sections (view/profile_more.rs), each in its cluster.
    let cx = crate::view::profile_more::Ctx { matches: &matches_query, is_open: &is_open };
    let overview_items: Vec<Node> = crate::view::profile_more::overview(state, bot, &cx).into_iter().collect();
    engine_items.extend(crate::view::profile_more::visibility(state, bot, &cx));
    workflow_items.extend(crate::view::profile_more::alerts(bot, &cx));
    workflow_items.extend(crate::view::profile_more::history(state, bot, &cx));
    let mut usage_and_files: Vec<Node> = crate::view::profile_more::usage(state, bot, &cx).into_iter().collect();
    usage_and_files.extend(crate::view::profile_more::library(state, bot, &cx));
    lifecycle_items.splice(0..0, usage_and_files);

    // Assemble body clusters
    let mut form_children = vec![hero_section, toolbar];
    let mut any_match = false;
    let prompt_size = format!("System prompt ≈ {approx_prompt_kb:.1} KB");
    for (title, caption, items) in [
        ("OVERVIEW", "What changed, what's next, what it learned", overview_items),
        ("PERSONA & KNOWLEDGE", prompt_size.as_str(), persona_items),
        ("ENGINE & SAFETY", "Model runtime, tool trust & workspace access", engine_items),
        ("WORKFLOW", "Scheduled routines & alerts", workflow_items),
        ("ACTIVITY & LIFECYCLE", "Spend, files, change log & maintenance", lifecycle_items),
    ] {
        if !items.is_empty() {
            any_match = true;
            form_children.push(section(title, interleave_dividers(items)).subtitle(caption));
        }
    }
    if !any_match {
        form_children.push(empty_state(
            "No matching settings",
            "magnifyingglass",
            &format!("Nothing in this profile matches \"{}\".", state.profile_search.trim()),
        ));
    }

    let body = scroll([form(form_children)]).padding(8.0);
    vstack([header, divider(), body]).spacing(0.0)
}

/// A bot file's path as the mockup shows it: its last folders after "~/…/".
fn short_path(path: &std::path::Path) -> String {
    let parts: Vec<String> = path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if parts.len() <= 4 {
        return path.display().to_string();
    }
    format!("~/…/{}", parts[parts.len() - 4..].join("/"))
}

fn interleave_dividers(items: Vec<Node>) -> Vec<Node> {
    let mut out = Vec::with_capacity(items.len().saturating_mul(2));
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            out.push(divider());
        }
        out.push(item);
    }
    out
}

/// The avatar colors the app draws a bot in (`agent_bot_tint` in
/// apps/desktop): white initials read on all of them.
const TINTS: [&str; 8] = ["#D9534F", "#C27C0E", "#2E9E6A", "#1F8A8A", "#2F7FD0", "#5B5FD6", "#9254C8", "#C94F8C"];

/// A bot without its own color: the one the sidebar gives it (FNV-1a of
/// its id), so the Profile's avatar matches.
fn auto_color(id: &str) -> &'static str {
    let hash = id.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
    TINTS[hash as usize % TINTS.len()]
}
