use crate::*;

impl KorupsiBotPlugin {
    /// Screen changes and actions without an argument. True when `action` was one of these.
    pub(crate) fn navigate(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "open_roster" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Roster;
                s.confirm_delete_bot = None;
                return true;
            }
            "open_new_bot" => {
                let mut s = lock(&self.harness.state);
                s.new_bot_role_cos = false;
                s.new_bot_engine = s.config.default_engine;
                s.screen = Screen::NewBot;
                return true;
            }
            "open_skills" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Skills;
                return true;
            }
            "open_playbook_import" => {
                let mut s = lock(&self.harness.state);
                s.playbook_engine = s.config.default_engine;
                s.screen = Screen::PlaybookImport;
                return true;
            }
            "open_settings" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Settings;
                let first = s.cli_rows.is_empty();
                drop(s);
                if first {
                    self.check_cli_versions_async();
                }
                return true;
            }
            "share_dismiss" => {
                lock(&self.harness.state).share_card = None;
                return true;
            }
            "share_reveal" => {
                if let Some(c) = &lock(&self.harness.state).share_card {
                    korupsi_plugin_sdk::sys::reveal(&c.report.folder_path);
                }
                ui.skip_render();
                return true;
            }
            "share_copy_path" => {
                let mut s = lock(&self.harness.state);
                if let Some(path) = s.share_card.as_ref().map(|c| c.report.folder_path.display().to_string()) {
                    editor::set_clipboard(&path);
                    s.status_toast = Some(("Copied the template folder's path.".into(), false));
                }
                return true;
            }
            "share_save_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("share_save".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Save the template into this folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return true;
            }
            "share_copy_link" | "share_open_link" => {
                let mut s = lock(&self.harness.state);
                let Some(url) = s.share_card.as_ref().and_then(|c| c.published.as_ref()).and_then(|p| p.url.clone()) else { return true };
                if action == "share_open_link" {
                    korupsi_plugin_sdk::sys::open_url(&url);
                } else {
                    editor::set_clipboard(&url);
                    s.status_toast = Some(("Copied the link. Import & Share Templates → GitHub URL takes it.".into(), false));
                }
                return true;
            }
            "share_upload_page" => {
                let (repo, folder) = (val_str(values, "share_repo"), val_str(values, "share_repo_folder"));
                match harness::publish_template::upload_page(&repo, &folder) {
                    Some(url) => korupsi_plugin_sdk::sys::open_url(&url),
                    None => lock(&self.harness.state).status_toast = Some(("Name a GitHub repository as owner/repo first.".into(), true)),
                }
                return true;
            }
            "share_publish" => {
                let target = harness::publish_template::PublishTarget {
                    repo: val_str(values, "share_repo").trim().to_string(),
                    folder: val_str(values, "share_repo_folder").trim().to_string(),
                    direct: val_bool(values, "share_direct"),
                };
                let (folder, slug, label) = {
                    let mut s = lock(&self.harness.state);
                    s.config.share_repo = target.repo.clone();
                    s.config.share_repo_folder = target.folder.clone();
                    let cfg = s.config.clone();
                    let _ = s.store.save_config(&cfg);
                    let Some(card) = s.share_card.as_mut().filter(|c| !c.publishing) else { return true };
                    card.publishing = true;
                    card.publish_error = None;
                    (card.report.folder_path.clone(), card.slug.clone(), card.label.clone())
                };
                let harness = Arc::clone(&self.harness);
                std::thread::spawn(move || {
                    let done = harness::publish_template::publish(&folder, &slug, &label, &target);
                    let mut s = lock(&harness.state);
                    if let Some(card) = s.share_card.as_mut().filter(|c| c.slug == slug) {
                        card.publishing = false;
                        match done {
                            Ok(p) => card.published = Some(p),
                            Err(e) => card.publish_error = Some(e),
                        }
                    }
                    drop(s);
                    harness.request_render();
                });
                return true;
            }
            "check_cli_versions" => {
                self.check_cli_versions_async();
                return true;
            }
            "open_automations" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Automations;
                return true;
            }
            "open_mcp_servers" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::McpServers;
                return true;
            }
            "open_templates" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.selected_preset_id = None;
                s.screen = Screen::Templates;
                return true;
            }
            "open_today" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.screen = Screen::Today;
                return true;
            }
            "today_range" => {
                lock(&self.harness.state).today_range_week = val_str(values, "today_range") == "week";
                return true;
            }
            "open_team_map" => {
                lock(&self.harness.state).screen = Screen::TeamMap;
                return true;
            }
            "open_insights" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.run_sentinel();
                s.screen = Screen::Insights;
                return true;
            }
            "sentinel_scan" => {
                lock(&self.harness.state).run_sentinel();
                return true;
            }
            "toggle_interface_mode" => {
                let mut s = lock(&self.harness.state);
                s.config.interface_mode = if s.config.interface_mode.is_advanced() {
                    crate::view::insights::InterfaceMode::Simple
                } else {
                    crate::view::insights::InterfaceMode::Advanced
                };
                let cfg = s.config.clone();
                if let Err(e) = s.store.save_config(&cfg) {
                    s.status_toast = Some((e, true));
                }
                return true;
            }
            "save_usage_caps" => {
                let parse = |key: &str| -> Result<Option<f64>, String> {
                    let raw = val_str(values, key);
                    let raw = raw.trim().trim_start_matches('$');
                    if raw.is_empty() {
                        return Ok(None);
                    }
                    raw.parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .map(|v| Some(v).filter(|v| *v > 0.0))
                        .ok_or_else(|| format!("`{raw}` isn't a dollar amount."))
                };
                let mut s = lock(&self.harness.state);
                match (parse("cap_daily_usd"), parse("cap_monthly_usd")) {
                    (Ok(daily), Ok(monthly)) => {
                        s.config.usage_caps.daily_usd = daily;
                        s.config.usage_caps.monthly_usd = monthly;
                        let cfg = s.config.clone();
                        s.status_toast = Some(match s.store.save_config(&cfg) {
                            Ok(()) => ("Spending caps saved.".into(), false),
                            Err(e) => (e, true),
                        });
                    }
                    (Err(e), _) | (_, Err(e)) => s.status_toast = Some((e, true)),
                }
                return true;
            }
            "save_safety_floor" => {
                let mut s = lock(&self.harness.state);
                s.config.safety_floor_rules = val_str(values, "safety_floor_box")
                    .split([',', '\n'])
                    .map(|r| r.split_whitespace().collect::<Vec<_>>().join(" "))
                    .filter(|r| !r.is_empty())
                    .collect();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => (format!("Safety floor saved ({} rule{} of your own).", cfg.safety_floor_rules.len(), if cfg.safety_floor_rules.len() == 1 { "" } else { "s" }), false),
                    Err(e) => (e, true),
                });
                return true;
            }
            "save_cmd_allowlist" => {
                let mut s = lock(&self.harness.state);
                s.config.command_allowlist = val_str(values, "cmd_allowlist_box")
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => (format!("Command allowlist saved ({} prefixes).", cfg.command_allowlist.len()), false),
                    Err(e) => (e, true),
                });
                return true;
            }
            "create_backup_now" => {
                let store = lock(&self.harness.state).store.clone();
                let done = crate::store::backup::create_backup(&store, None);
                let mut s = lock(&self.harness.state);
                s.status_toast = Some(match done {
                    Ok((path, m)) => {
                        korupsi_plugin_sdk::sys::reveal(&path);
                        (
                            format!(
                                "Backup saved to {} ({} bot(s), {} message(s), {}). Keep it private: conversations aren't redacted.",
                                path.display(),
                                m.bots,
                                m.messages,
                                crate::store::backup::format_bytes(m.bytes)
                            ),
                            false,
                        )
                    }
                    Err(e) => (format!("Backup failed: {e}"), true),
                });
                return true;
            }
            "choose_restore_backup" => {
                lock(&self.harness.state).pending_file_picker = Some("restore_backup".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select a Korupsi Bot backup folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return true;
            }
            "cancel_restore_backup" => {
                lock(&self.harness.state).pending_restore = None;
                return true;
            }
            "confirm_restore_backup" => {
                let Some((dir, _)) = lock(&self.harness.state).pending_restore.take() else { return true };
                let done = self.harness.restore_backup(&dir);
                let mut s = lock(&self.harness.state);
                s.status_toast = Some(match done {
                    Ok(r) => (
                        format!(
                            "Restored {} bot(s) from the backup. {} routine(s) arrived paused. What was here before is kept in {}.",
                            r.manifest.bots,
                            r.routines_paused,
                            r.safety_copy.display()
                        ),
                        false,
                    ),
                    Err(e) => (format!("Restore failed: {e}"), true),
                });
                return true;
            }
            "toggle_bot_api" => {
                let enabled = {
                    let mut s = lock(&self.harness.state);
                    s.config.bot_api_enabled = !s.config.bot_api_enabled;
                    let cfg = s.config.clone();
                    if let Err(e) = s.store.save_config(&cfg) {
                        s.status_toast = Some((e, true));
                        return true;
                    }
                    cfg.bot_api_enabled
                };
                let msg = if enabled {
                    match self.harness.ensure_bot_api_server() {
                        Some(port) => (format!("Local Bot API listening on 127.0.0.1:{port}. Copy a bot's key to call it."), false),
                        None => ("Couldn't start the local Bot API.".into(), true),
                    }
                } else {
                    *lock(&self.harness.bot_api_server) = None;
                    ("Local Bot API turned off.".into(), false)
                };
                lock(&self.harness.state).status_toast = Some(msg);
                return true;
            }
            "pair_phone_companion" => {
                let res = self.harness.start_phone_pairing();
                let mut s = lock(&self.harness.state);
                match res {
                    Ok((code, uri)) => {
                        s.phone_pairing_code = Some(code);
                        s.phone_pairing_uri = Some(uri);
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
                return true;
            }
            "open_rooms" => {
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.creating_room = s.rooms.is_empty();
                let first = s.rooms.first().map(|r| r.id.clone());
                s.screen = Screen::Rooms { room_id: first };
                return true;
            }
            "open_new_room_form" => {
                let mut s = lock(&self.harness.state);
                s.creating_room = true;
                s.screen = Screen::Rooms { room_id: None };
                return true;
            }
            "cancel_new_room" => {
                let mut s = lock(&self.harness.state);
                s.creating_room = false;
                let first = s.rooms.first().map(|r| r.id.clone());
                s.screen = Screen::Rooms { room_id: first };
                return true;
            }
            "create_room" => {
                let name = val_str(values, "new_room_name");
                let mode = store::rooms::RoomRoutingMode::from_id(&val_str(values, "new_room_mode"))
                    .unwrap_or(store::rooms::RoomRoutingMode::Auto);
                let lead = Some(val_str(values, "new_room_lead")).filter(|l| !l.trim().is_empty());
                let inst = val_str(values, "new_room_inst");
                let (store, members) = {
                    let s = lock(&self.harness.state);
                    let mems: Vec<String> = s
                        .bots
                        .iter()
                        .filter(|b| !b.archived && val_bool(values, &format!("new_room_mem_{}", b.id)))
                        .map(|b| b.id.clone())
                        .collect();
                    (s.store.clone(), mems)
                };
                match store::rooms::create_room(&store, &name, members, lead, mode, inst, None) {
                    Ok(room) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.creating_room = false;
                        s.screen = Screen::Rooms { room_id: Some(room.id) };
                        s.status_toast = Some((format!("Created group '{}'.", room.name), false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "save_team_memory" => {
                let text = val_str(values, "profile_team_memory_edit");
                let store = lock(&self.harness.state).store.clone();
                match harness::memory_upkeep::write_team_memory(&store, &text) {
                    Ok(red) => {
                        let note = if red > 0 {
                            format!("Saved team-memory.md ({red} secret(s) redacted).")
                        } else {
                            "Saved shared team-memory.md.".into()
                        };
                        lock(&self.harness.state).status_toast = Some((note, false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "cancel_preset_draft" => {
                lock(&self.harness.state).selected_preset_id = None;
                return true;
            }
            "create_nib_vera_pair" => {
                let (store, primary, alt, defaults) = {
                    let s = lock(&self.harness.state);
                    let primary = s.config.default_engine;
                    let ready: Vec<RuntimeKind> = s.engine_status.iter().filter(|(_, ready, _)| *ready).map(|(k, _, _)| *k).collect();
                    let alt = Some(store::presets::checker_engine(primary, &ready));
                    let dept = if s.config.new_bot_defaults.department.trim().is_empty() {
                        "Editorial".to_string()
                    } else {
                        s.config.new_bot_defaults.department.clone()
                    };
                    let mut defs = s.config.new_bot_defaults.clone();
                    defs.department = dept;
                    (s.store.clone(), primary, alt, defs)
                };
                match store::presets::create_nib_and_vera_pair(&store, &defaults.department, primary, alt, &defaults) {
                    Ok((nib, vera)) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.open_chat(&nib.id);
                        s.status_toast = Some((
                            format!("Added {} ({}) + {} ({}).", nib.name, nib.engine.label(), vera.name, vera.engine.label()),
                            false,
                        ));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "save_new_bot_defaults" => {
                let mut s = lock(&self.harness.state);
                let dept = val_str(values, "def_bot_dept");
                s.config.new_bot_defaults.department = if dept.trim().is_empty() { "General".into() } else { dept.trim().to_string() };
                let model = val_str(values, "def_bot_model");
                s.config.new_bot_defaults.model = if model.trim().is_empty() { "default".into() } else { model.trim().to_string() };
                if let Some(trust) = TrustPolicy::from_id(&val_str(values, "def_bot_trust")) {
                    s.config.new_bot_defaults.trust = trust;
                }
                s.config.new_bot_defaults.instructions_prefix = val_str(values, "def_bot_inst").trim().to_string();
                s.config.new_bot_defaults.starter_memory = val_str(values, "def_bot_mem").trim().to_string();
                let cfg = s.config.clone();
                s.status_toast = Some(match s.store.save_config(&cfg) {
                    Ok(()) => ("Saved defaults for future bots.".into(), false),
                    Err(e) => (e, true),
                });
                return true;
            }
            "show_hidden_helper" => {
                let mut s = lock(&self.harness.state);
                let ids: Vec<String> = s.bots.iter().filter(|b| b.hidden_from_sidebar).map(|b| b.id.clone()).collect();
                for id in ids {
                    s.update_bot(&id, |b| b.hidden_from_sidebar = false);
                }
                s.status_toast = Some(("Hidden bots are back in the sidebar.".into(), false));
                return true;
            }
            "add_mcp_server" => {
                let raw = val_str(values, "mcp_paste_box");
                let explicit = val_str(values, "mcp_new_name");
                let explicit_opt = (!explicit.trim().is_empty()).then_some(explicit.trim());
                let parsed = match store::mcp_servers::parse_mcp_paste(&raw, explicit_opt) {
                    Ok(p) => p,
                    Err(e) => {
                        lock(&self.harness.state).status_toast = Some((e, true));
                        return true;
                    }
                };
                for (kind, k, v) in &parsed.concrete_secrets {
                    let _ = store::mcp_servers::set_secret(&parsed.server.id, kind, k, v);
                }
                let mut srv = parsed.server;
                let toast = if srv.missing_secrets.is_empty() {
                    match harness::mcp_external::probe_server(&srv) {
                        Ok(cnt) => {
                            srv.enabled = true;
                            srv.last_test_ok = Some(true);
                            srv.last_tool_count = cnt;
                            srv.last_error = None;
                            (format!("Connected {}: {cnt} tools.", srv.name), false)
                        }
                        Err(err) => {
                            srv.enabled = false;
                            srv.last_test_ok = Some(false);
                            srv.last_error = Some(err.clone());
                            (format!("Saved {}, but off: {err}", srv.name), true)
                        }
                    }
                } else {
                    (
                        format!("Saved {}: enter secret value(s) for {} to turn it on.", srv.name, srv.missing_secrets.join(", ")),
                        false,
                    )
                };
                let store = lock(&self.harness.state).store.clone();
                let mut list = store::mcp_servers::load_servers(&store);
                match list.iter().position(|x| x.id == srv.id) {
                    Some(i) => list[i] = srv,
                    None => list.push(srv),
                }
                let _ = store::mcp_servers::save_servers(&store, &list);
                ui.set_value("mcp_paste_box", "");
                ui.set_value("mcp_new_name", "");
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(toast);
                return true;
            }
            "routine_when_changed" => {
                lock(&self.harness.state).routine_form_when = val_str(values, "rt_when");
                return true;
            }
            "copy_webhook_secret" => {
                if let Some(sec) = lock(&self.harness.state).last_webhook_secret_banner.clone() {
                    editor::set_clipboard(&sec);
                    lock(&self.harness.state).status_toast = Some(("Copied webhook details.".into(), false));
                }
                return true;
            }
            "dismiss_webhook_secret" => {
                lock(&self.harness.state).last_webhook_secret_banner = None;
                return true;
            }
            "mark_runs_seen" => {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                for bot in s.bots.clone() {
                    let mut runs = routines::load_runs(&store, &bot.id);
                    if runs.iter().any(|r| r.is_problem()) {
                        runs.iter_mut().for_each(|r| r.seen = true);
                        let _ = routines::save_runs(&store, &bot.id, &mut runs);
                    }
                }
                s.automation_problems = 0;
                return true;
            }
            "filter_roster" => {
                lock(&self.harness.state).roster_search = val_str(values, "roster_search");
                return true;
            }
            "run_threads_search" => {
                lock(&self.harness.state).threads_search_query = val_str(values, "threads_search_q");
                return true;
            }
            "cancel_rename_thread" => {
                lock(&self.harness.state).renaming_thread = None;
                return true;
            }
            "toggle_new_bot_cos" => {
                lock(&self.harness.state).new_bot_role_cos = val_bool(values, "new_bot_cos");
                return true;
            }
            "set_new_bot_engine" => {
                if let Some(k) = RuntimeKind::from_id(&val_str(values, "new_bot_engine")) {
                    lock(&self.harness.state).new_bot_engine = k;
                }
                return true;
            }
            "set_playbook_engine" => {
                if let Some(k) = RuntimeKind::from_id(&val_str(values, "playbook_engine")) {
                    lock(&self.harness.state).playbook_engine = k;
                }
                return true;
            }
            "create_bot" => {
                let name = val_str(values, "new_bot_name");
                let title = val_str(values, "new_bot_title");
                let dept = val_str(values, "new_bot_dept");
                let soul_raw = val_str(values, "new_bot_soul");
                let is_cos = val_bool(values, "new_bot_cos");
                let engine = RuntimeKind::from_id(&val_str(values, "new_bot_engine"))
                    .unwrap_or_else(|| lock(&self.harness.state).new_bot_engine);
                let (store, defaults) = {
                    let s = lock(&self.harness.state);
                    (s.store.clone(), s.config.new_bot_defaults.clone())
                };
                let soul = match (soul_raw.trim().is_empty(), defaults.instructions_prefix.trim().is_empty()) {
                    (true, true) => String::new(),
                    (false, true) => soul_raw,
                    (true, false) => defaults.instructions_prefix.clone(),
                    (false, false) => format!("{}\n\n{}", soul_raw.trim(), defaults.instructions_prefix.trim()),
                };
                let mut skill_ids = defaults.skill_ids.clone();
                if is_cos && !skill_ids.iter().any(|x| x == "team-handoff") {
                    skill_ids.push("team-handoff".into());
                }
                match roster::create_bot(
                    &store,
                    NewBotInput {
                        name,
                        title,
                        department: dept,
                        icon: if is_cos { "crown".into() } else { "person.circle".into() },
                        role: BotRole::Member,
                        engine,
                        soul_md: soul,
                        cwd: None,
                        skill_ids,
                    },
                ) {
                    Ok(mut bot) => {
                        bot.trust = defaults.trust;
                        if !defaults.model.trim().is_empty() {
                            bot.model = defaults.model.clone();
                        }
                        if !defaults.effort.trim().is_empty() {
                            bot.effort = defaults.effort.clone();
                        }
                        let _ = roster::save_bot(&store, &bot);
                        if !defaults.starter_memory.trim().is_empty() {
                            let _ = roster::write_memory(&store, &bot.id, &format!("# {} — Memory\n\n{}\n", bot.name, defaults.starter_memory.trim()));
                        }
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        if is_cos {
                            s.toggle_chief(&bot.id);
                        }
                        s.open_chat(&bot.id);
                        s.status_toast = Some((format!("Created bot '{}'.", bot.name), false));
                        drop(s);
                        self.harness.maybe_suggest_setup(&bot.id);
                    }
                    Err(e) => {
                        lock(&self.harness.state).status_toast = Some((e, true));
                    }
                }
                return true;
            }
            "add_claude_endpoint" => {
                let name = val_str(values, "claude_ep_name");
                let url = val_str(values, "claude_ep_url");
                let key = val_str(values, "claude_ep_key");
                let name = name.trim().to_string();
                let url = url.trim().to_string();
                if name.is_empty() || !(url.starts_with("https://") || url.starts_with("http://")) {
                    lock(&self.harness.state).status_toast = Some(("Enter a name and a valid http(s):// ANTHROPIC_BASE_URL.".into(), true));
                    return true;
                }
                let id = format!("cep-{}", store::sanitize_slug(&name));
                if !key.trim().is_empty() {
                    let _ = agent_backends::keychain::set(&store::claude_endpoint_keychain_name(&id), key.trim());
                }
                let mut s = lock(&self.harness.state);
                s.config.claude_endpoints.retain(|e| e.id != id);
                s.config.claude_endpoints.push(store::ClaudeEndpoint { id, name: name.clone(), base_url: url });
                let cfg = s.config.clone();
                let saved = s.store.save_config(&cfg);
                s.status_toast = Some(match saved {
                    Ok(()) => (format!("Saved Claude endpoint “{name}”."), false),
                    Err(e) => (e, true),
                });
                ui.set_value("claude_ep_name", "");
                ui.set_value("claude_ep_url", "");
                ui.set_value("claude_ep_key", "");
                return true;
            }
            "save_settings" => {
                let mut s = lock(&self.harness.state);
                if let Some(eng) = RuntimeKind::from_id(&val_str(values, "cfg_default_engine")) {
                    s.config.default_engine = eng;
                }
                if let Ok(c) = val_str(values, "cfg_max_concurrent").parse::<usize>() {
                    s.config.max_concurrent_bots = c.clamp(1, 16);
                }
                if let Ok(d) = val_str(values, "cfg_max_depth").parse::<usize>() {
                    s.config.max_delegation_depth = d.clamp(1, 8);
                }
                s.config.skill_authoring = val_bool(values, "cfg_skill_authoring");
                s.config.auto_learn_skills = val_bool(values, "cfg_auto_learn");
                s.config.suggest_replies = val_bool(values, "cfg_suggest_replies");
                s.config.department_skill_sharing = store::DepartmentSkillSharing::from_id(&val_str(values, "cfg_dept_sharing"));
                s.config.webhooks_enabled = val_bool(values, "cfg_webhooks");
                if let Ok(days) = val_str(values, "cfg_thread_retention_days").parse::<u32>() {
                    s.config.closed_thread_retention_days = days.min(365);
                }
                for (key, field) in [
                    ("claude", "cli_path_claude"),
                    ("codex", "cli_path_codex"),
                    ("grok", "cli_path_grok"),
                    ("antigravity", "cli_path_antigravity"),
                    ("acp", "cli_path_acp"),
                ] {
                    let v = val_str(values, field);
                    if v.trim().is_empty() {
                        s.config.cli_paths.remove(key);
                    } else {
                        s.config.cli_paths.insert(key.into(), v.trim().to_string());
                    }
                }
                let cfg = s.config.clone();
                let webhooks_on = cfg.webhooks_enabled;
                match s.store.save_config(&cfg) {
                    Ok(()) => {
                        s.status_toast = Some(("Settings saved.".into(), false));
                        s.screen = Screen::Roster;
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
                drop(s);
                if webhooks_on {
                    let _ = self.harness.ensure_webhook_server();
                } else {
                    *lock(&self.harness.webhook_server) = None;
                }
                return true;
            }
            "create_skill" => {
                let name = val_str(values, "new_skill_name");
                let desc = val_str(values, "new_skill_desc");
                let body = val_str(values, "new_skill_body");
                if name.trim().is_empty() || body.trim().is_empty() {
                    lock(&self.harness.state).status_toast = Some(("Skill name and instructions are required.".into(), true));
                    return true;
                }
                let store = lock(&self.harness.state).store.clone();
                match skills::save_skill(&store, &name, &desc, &body) {
                    Ok(skill) => {
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.status_toast = Some((format!("Saved skill '/{}'.", skill.slash_name()), false));
                        ui.set_value("new_skill_name", "");
                        ui.set_value("new_skill_desc", "");
                        ui.set_value("new_skill_body", "");
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "import_skill_file" => {
                lock(&self.harness.state).pending_file_picker = Some("skill".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select SKILL.md", "multiple": false }));
                ui.skip_render();
                return true;
            }
            "save_about_me" => {
                let text = val_str(values, "about_me_text");
                let mut s = lock(&self.harness.state);
                let done = store::about_me::write(&s.store, &text);
                s.status_toast = Some(match done {
                    Ok(()) => ("Saved About me: every bot reads it from its next turn.".into(), false),
                    Err(e) => (e, true),
                });
                return true;
            }
            "install_github_skill" => {
                let url = val_str(values, "skill_github_url");
                let store = lock(&self.harness.state).store.clone();
                let done = skills::install_github_skill(&store, &url);
                let mut s = lock(&self.harness.state);
                s.reload_from_disk();
                s.status_toast = Some(match done {
                    Ok(skill) => {
                        let warn = skills::scan_skill_warnings(&skill.body);
                        let note = if warn.is_empty() { String::new() } else { format!(" Check its {} warning(s) first.", warn.len()) };
                        (format!("Installed '/{}' from GitHub, switched off.{note}", skill.slash_name()), !warn.is_empty())
                    }
                    Err(e) => (e, true),
                });
                return true;
            }
            "import_skill_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("skill".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Skill Folder", "multiple": false, "folders": true }));
                ui.skip_render();
                return true;
            }
            "choose_playbook_file" => {
                lock(&self.harness.state).pending_file_picker = Some("playbook".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select team.md / bot.md Playbook", "multiple": false }));
                ui.skip_render();
                return true;
            }
            "choose_playbook_folder" => {
                lock(&self.harness.state).pending_file_picker = Some("playbook_folder".into());
                editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Template Folder (team.md + skills/)", "multiple": false, "folders": true }));
                ui.skip_render();
                return true;
            }
            "fetch_playbook_url" => {
                let url = val_str(values, "playbook_github_url");
                match playbook::fetch_github_playbook(&url) {
                    Ok(raw) => {
                        ui.set_value("playbook_markdown", raw.clone());
                        let mut s = lock(&self.harness.state);
                        s.playbook_draft_text = raw.clone();
                        match playbook::parse_team_md(&raw) {
                            Ok(pb) => {
                                s.playbook_preview = Some(pb);
                                s.status_toast = Some(("Fetched Markdown from GitHub — review preview below.".into(), false));
                            }
                            Err(e) => s.status_toast = Some((e, true)),
                        }
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "preview_playbook" => {
                let raw = val_str(values, "playbook_markdown");
                let mut s = lock(&self.harness.state);
                s.playbook_draft_text = raw.clone();
                match playbook::parse_team_md(&raw) {
                    Ok(pb) => {
                        s.playbook_preview = Some(pb);
                        s.status_toast = None;
                    }
                    Err(e) => {
                        s.playbook_preview = None;
                        s.status_toast = Some((e, true));
                    }
                }
                return true;
            }
            "apply_playbook" => {
                let (store, preview, engine) = {
                    let s = lock(&self.harness.state);
                    (s.store.clone(), s.playbook_preview.clone(), s.playbook_engine)
                };
                let Some(pb) = preview else {
                    lock(&self.harness.state).status_toast = Some(("Preview a team.md playbook first.".into(), true));
                    return true;
                };
                match playbook::apply_playbook(&store, &pb, engine, None) {
                    Ok(created) => {
                        let first_id = created.first().map(|b| b.id.clone());
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        s.playbook_preview = None;
                        s.playbook_draft_text.clear();
                        if pb.kind == playbook::PlaybookKind::Preset {
                            s.screen = Screen::Templates;
                            s.status_toast = Some((format!("Saved template '{}' to Ready-Made Bots.", pb.name), false));
                        } else {
                            s.status_toast = Some((format!("Imported '{}' ({} bots; routines paused).", pb.name, created.len()), false));
                            if let Some(id) = first_id {
                                s.open_chat(&id);
                            } else {
                                s.screen = Screen::Roster;
                            }
                        }
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
                return true;
            }
            "cancel_delete_bot" => {
                lock(&self.harness.state).confirm_delete_bot = None;
                return true;
            }
            "cancel_edit_skill" => {
                lock(&self.harness.state).editing_skill_id = None;
                return true;
            }
            "reveal_data_dir" => {
                let root = lock(&self.harness.state).store.root().to_path_buf();
                korupsi_plugin_sdk::sys::reveal(&root);
                ui.skip_render();
                return true;
            }
            "refresh_engines" => {
                MODELS_ASKED.store(false, std::sync::atomic::Ordering::Relaxed);
                self.refresh_engines_async();
                lock(&self.harness.state).status_toast = Some(("Refreshing local BYOA CLI detection…".into(), false));
                return true;
            }
            _ => {}
        }
        false
    }
}
