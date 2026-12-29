use crate::*;

impl KorupsiBotPlugin {
    /// A bot's settings, engine, pins, presets and setup. True when `action` was one of these.
    pub(crate) fn bot_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("set_bot_cwd:") {
            let cwd_raw = val_str(values, "cwd").trim().to_string();
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.cwd = if cwd_raw.is_empty() { None } else { Some(cwd_raw.clone()) };
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            s.status_toast = Some((
                if cwd_raw.is_empty() {
                    "Cleared working folder (using the bot's own folder).".into()
                } else {
                    format!("Working folder set to {cwd_raw}.")
                },
                false,
            ));
            return true;
        }
        if let Some(rest) = action.strip_prefix("set_bot_trust:") {
            if let Some((bot_id, trust_id)) = rest.split_once(':') {
                if let Some(trust) = TrustPolicy::from_id(trust_id) {
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    if let Some(bot) = s.bot_mut(bot_id) {
                        bot.trust = trust;
                        let clone = bot.clone();
                        let _ = roster::save_bot(&store, &clone);
                    }
                    s.status_toast = Some((format!("Trust policy set to {}.", trust.label()), false));
                }
            }
            return true;
        }
        if let Some(rest) = action.strip_prefix("set_bot_engine:") {
            if let Some((bot_id, eng_id)) = rest.split_once(':') {
                if let Some(kind) = RuntimeKind::from_id(eng_id) {
                    self.harness.restart_bot_session(bot_id);
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    if let Some(bot) = s.bot_mut(bot_id) {
                        bot.engine = kind;
                        bot.session_id = None;
                        let clone = bot.clone();
                        let _ = roster::save_bot(&store, &clone);
                    }
                    if let Some(live) = s.live.get_mut(bot_id) {
                        live.caps = kind.caps();
                    }
                    s.status_toast = Some((format!("Switched engine to {}.", kind.label()), false));
                }
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("profile_engine_changed:") {
            let mut switched = false;
            if let Some(kind) = RuntimeKind::from_id(&val_str(values, "profile_engine")) {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                if let Some(bot) = s.bot_mut(bot_id).filter(|b| b.engine != kind) {
                    // One engine's model ID means nothing to another.
                    bot.engine = kind;
                    bot.model = "default".into();
                    bot.session_id = None;
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                    switched = true;
                }
                if switched {
                    s.profile_custom_model = None;
                }
            }
            if switched {
                ui.set_value("profile_model_pick", "default");
                ui.set_value("profile_model", "default");
                self.harness.restart_bot_session(bot_id);
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("profile_model_pick:") {
            let custom = val_str(values, "profile_model_pick") == CUSTOM_MODEL;
            lock(&self.harness.state).profile_custom_model = custom.then(|| bot_id.to_string());
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("save_profile:") {
            let versions_store = lock(&self.harness.state).store.clone();
            store::profile_versions::note(&versions_store, bot_id, "Earlier");
            let mut restarted = false;
            {
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                let was_cos = s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff);
                let want_cos = match val_str(values, "profile_role").as_str() {
                    "chief" => true,
                    "member" => false,
                    _ if values.contains_key("profile_cos") => val_bool(values, "profile_cos"),
                    _ => was_cos,
                };
                let new_dept = {
                    let d = val_str(values, "profile_dept");
                    if d.trim().is_empty() {
                        s.bot(bot_id).map(|b| b.department.clone()).unwrap_or_else(|| "General".into())
                    } else {
                        d.trim().to_string()
                    }
                };
                if !want_cos {
                    if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, &new_dept) {
                        s.status_toast = Some((e, true));
                        return true;
                    }
                }
                let has_model_list = s.bot(bot_id).and_then(|b| s.model_options(b)).is_some();
                s.profile_custom_model = None;
                if let Some(bot) = s.bot_mut(bot_id) {
                    let prev_engine = bot.engine;
                    let prev_model = bot.model.clone();
                    let name = val_str(values, "profile_name");
                    if !name.trim().is_empty() {
                        bot.name = name.trim().to_string();
                    }
                    if values.contains_key("profile_title") {
                        bot.title = val_str(values, "profile_title").trim().to_string();
                    }
                    bot.department = new_dept;
                    // A typed #RRGGBB wins over the swatch.
                    if values.contains_key("profile_color") || values.contains_key("profile_color_hex") {
                        let hex = val_str(values, "profile_color_hex");
                        let hex = hex.trim();
                        let color = if hex.len() == 7 && hex.starts_with('#') && hex[1..].chars().all(|c| c.is_ascii_hexdigit()) {
                            hex.to_string()
                        } else {
                            val_str(values, "profile_color")
                        };
                        bot.color = (!color.trim().is_empty()).then(|| color.trim().to_string());
                    }
                    if values.contains_key("profile_pinned") {
                        bot.pinned = val_bool(values, "profile_pinned");
                    }
                    if let Some(eng) = RuntimeKind::from_id(&val_str(values, "profile_engine")) {
                        bot.engine = eng;
                    }
                    // A picked model, else (no list, or "Custom ID…") the typed one.
                    if values.contains_key("profile_model_pick") || values.contains_key("profile_model") {
                        let pick = val_str(values, "profile_model_pick");
                        let model = if has_model_list && !pick.is_empty() && pick != CUSTOM_MODEL { pick } else { val_str(values, "profile_model") };
                        bot.model = if model.trim().is_empty() { "default".into() } else { model.trim().to_string() };
                    }
                    let effort = val_str(values, "profile_effort");
                    if !effort.is_empty() {
                        bot.effort = effort;
                    }
                    if let Some(trust) = TrustPolicy::from_id(&val_str(values, "profile_trust")) {
                        bot.trust = trust;
                    }
                    if values.contains_key("profile_cwd") {
                        let cwd = val_str(values, "profile_cwd");
                        bot.cwd = (!cwd.trim().is_empty()).then(|| cwd.trim().to_string());
                    }
                    if bot.engine == RuntimeKind::Acp {
                        let p = val_str(values, "profile_acp_preset");
                        if !p.trim().is_empty() {
                            bot.acp_preset = Some(p.trim().to_string());
                        }
                    }
                    if bot.engine == RuntimeKind::Api {
                        let p = val_str(values, "profile_api_provider");
                        if !p.trim().is_empty() {
                            bot.api_provider = Some(p.trim().to_string());
                        }
                        if values.contains_key("profile_api_base_url") {
                            let base = val_str(values, "profile_api_base_url");
                            bot.api_base_url = (!base.trim().is_empty()).then(|| base.trim().to_string());
                        }
                        if values.contains_key("profile_claude_endpoint") {
                            let ep = val_str(values, "profile_claude_endpoint");
                            bot.claude_endpoint_id = (!ep.trim().is_empty()).then(|| ep.trim().to_string());
                        }
                    }
                    if values.contains_key("profile_fb_engine") {
                        let fb_eng = val_str(values, "profile_fb_engine");
                        bot.failover.fallback_engine = if fb_eng == "none" || fb_eng.is_empty() {
                            None
                        } else {
                            RuntimeKind::from_id(&fb_eng)
                        };
                    }
                    if values.contains_key("profile_fb_model") {
                        let fb_mod = val_str(values, "profile_fb_model");
                        bot.failover.fallback_model = (!fb_mod.trim().is_empty()).then(|| fb_mod.trim().to_string());
                    }
                    if bot.engine == RuntimeKind::Custom && values.contains_key("profile_custom_bin") {
                        let bin = val_str(values, "profile_custom_bin");
                        let args: Vec<String> = val_str(values, "profile_custom_args")
                            .split_whitespace()
                            .map(str::to_string)
                            .collect();
                        let protocol = parse_custom_protocol(&val_str(values, "profile_custom_proto"));
                        bot.custom_cli = Some(CustomCliConfig { binary: bin, args, protocol });
                    }
                    restarted = bot.engine != prev_engine || bot.model != prev_model;
                    if restarted {
                        bot.session_id = None;
                    }
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                }
                if want_cos != was_cos {
                    s.toggle_chief(bot_id);
                }
                s.status_toast = Some(("Bot profile saved.".into(), false));
                s.open_chat(bot_id);
            }
            store::profile_versions::note(&versions_store, bot_id, "You");
            // A new name gets its own setup suggestions.
            self.harness.maybe_suggest_setup(bot_id);
            if restarted {
                self.harness.restart_bot_session(bot_id);
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("refresh_acp_models:") {
            let (preset_id, cli_paths) = {
                let s = lock(&self.harness.state);
                let p = s.bot(bot_id).and_then(|b| b.acp_preset.clone()).unwrap_or_else(|| "opencode".into());
                (p, s.config.cli_paths.clone())
            };
            let toast = match agent_runtime::acp::find_preset(&preset_id) {
                Some(preset) => match agent_runtime::acp::locate_preset_binary(preset.id, cli_paths.get(preset.id).map(String::as_str)) {
                    Some(bin) => {
                        let args: Vec<String> = preset.default_args.iter().map(|s| (*s).to_string()).collect();
                        match agent_runtime::acp::discover_acp_models(&bin, &args, &[]) {
                            Ok(models) => {
                                let toast = format!("{} offers {} model(s): pick one under Model.", preset.label, models.len());
                                let mut s = lock(&self.harness.state);
                                s.engine_models.insert(RuntimeKind::Acp, models.into_iter().map(|m| (m.clone(), m)).collect());
                                s.acp_models_preset = Some(preset.id.to_string());
                                (toast, false)
                            }
                            Err(e) => (e, true),
                        }
                    }
                    None => (format!("{} (`{}`) is not installed yet.", preset.label, preset.binary), true),
                },
                None => (format!("Unknown ACP preset '{preset_id}'."), true),
            };
            lock(&self.harness.state).status_toast = Some(toast);
            return true;
        }
        if let Some((bot_id, prov_id)) = action.strip_prefix("save_api_provider_key:").and_then(|r| r.split_once(':')) {
            let raw_key = val_str(values, "profile_api_key");
            if raw_key.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter an API key first.".into(), true));
                return true;
            }
            let acct = agent_runtime::openai_compat::find_api_provider(prov_id)
                .map_or_else(|| format!("kbot-api:{prov_id}"), |p| p.keychain_account.to_string());
            match agent_backends::keychain::set(&acct, raw_key.trim()) {
                Ok(()) => {
                    ui.set_value("profile_api_key", "");
                    self.harness.restart_bot_session(bot_id);
                    lock(&self.harness.state).status_toast = Some((format!("Saved API key for '{prov_id}' in OS Keychain."), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, grp)) = action.strip_prefix("toggle_tool_group:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.disabled_tool_groups.iter().any(|d| d.eq_ignore_ascii_case(grp)) {
                    b.disabled_tool_groups.retain(|d| !d.eq_ignore_ascii_case(grp));
                } else {
                    b.disabled_tool_groups.push(grp.to_string());
                }
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_pin:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.pinned = !bot.pinned;
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_unread:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.unread = if bot.unread > 0 { 0 } else { 1 };
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            return true;
        }
        if action == "mark_all_read" {
            lock(&self.harness.state).mark_all_read();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_chief:") {
            let mut s = lock(&self.harness.state);
            s.toggle_chief(bot_id);
            let chief = s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff);
            let name = s.bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            s.status_toast = Some((
                if chief { format!("{name} is now the Chief of Staff.") } else { format!("{name} is no longer the Chief of Staff.") },
                false,
            ));
            return true;
        }
        // `move_bot:<id>:<department>` ("" leaves its department for General).
        if let Some((bot_id, dept)) = action.strip_prefix("move_bot:").and_then(|r| r.split_once(':')) {
            let dept = if dept.trim().is_empty() { "General".to_string() } else { dept.trim().to_string() };
            let mut s = lock(&self.harness.state);
            if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, &dept) {
                s.status_toast = Some((e, true));
                return true;
            }
            if s.update_bot(bot_id, |b| b.department = dept.clone()) {
                s.status_toast = Some((format!("Moved to {dept}."), false));
            }
            return true;
        }
        if let Some(pid) = action.strip_prefix("select_preset:") {
            let mut s = lock(&self.harness.state);
            let all = store::presets::list_all_presets(&s.store);
            if let Some(p) = all.iter().find(|x| x.id == pid) {
                ui.set_value("preset_bot_name", p.bot_name.as_str());
                ui.set_value("preset_bot_dept", s.config.new_bot_defaults.department.as_str());
                ui.set_value("preset_bot_engine", s.config.default_engine.id());
                s.selected_preset_id = Some(p.id.clone());
                s.screen = Screen::Templates;
            }
            return true;
        }
        if let Some(pid) = action.strip_prefix("confirm_create_preset:") {
            let override_name = val_str(values, "preset_bot_name");
            let override_dept = val_str(values, "preset_bot_dept");
            let engine = RuntimeKind::from_id(&val_str(values, "preset_bot_engine"))
                .unwrap_or_else(|| lock(&self.harness.state).config.default_engine);
            let (store, defaults) = {
                let s = lock(&self.harness.state);
                (s.store.clone(), s.config.new_bot_defaults.clone())
            };
            let all = store::presets::list_all_presets(&store);
            let Some(preset) = all.iter().find(|x| x.id == pid) else { return true };
            match store::presets::create_bot_from_preset(&store, preset, Some(&override_name), Some(&override_dept), engine, &defaults) {
                Ok(bot) => {
                    let mut s = lock(&self.harness.state);
                    s.selected_preset_id = None;
                    s.reload_from_disk();
                    s.open_chat(&bot.id);
                    s.status_toast = Some((format!("Created '{}' from template.", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(pid) = action.strip_prefix("remove_preset:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = store::presets::remove_imported_preset(&store, pid);
            let mut s = lock(&self.harness.state);
            if s.selected_preset_id.as_deref() == Some(pid) {
                s.selected_preset_id = None;
            }
            s.status_toast = Some(("Removed imported template.".into(), false));
            return true;
        }
        if let Some(idx) = action.strip_prefix("forget_about_me_line:").and_then(|i| i.parse::<usize>().ok()) {
            let mut s = lock(&self.harness.state);
            let text = store::about_me::read(&s.store);
            if let Some(line) = text.lines().nth(idx).filter(|l| store::about_me::is_learned(l)) {
                let fact = store::about_me::learned_fact(line).to_string();
                let done = store::about_me::forget(&s.store, &fact);
                s.status_toast = Some(match done {
                    Ok(_) => ("Forgotten; no bot learns it again.".into(), false),
                    Err(e) => (e, true),
                });
            }
            return true;
        }
        if let Some(term) = action.strip_prefix("unforget_about_me:") {
            let s = lock(&self.harness.state);
            let _ = store::about_me::unforget(&s.store, term);
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_browser_evidence:") {
            let dir = {
                let s = lock(&self.harness.state);
                let thread = s.bot(bot_id).map(|b| b.thread_id.clone()).unwrap_or_default();
                crate::browser::evidence::dir_for(&s.store.bot_dir(bot_id), &format!("chat:{bot_id}:{thread}"))
            };
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("use_suggested_reply:") {
            let text = lock(&self.harness.state).live.get_mut(bot_id).and_then(|l| l.suggested_reply.take());
            if let Some(text) = text {
                let harness = Arc::clone(&self.harness);
                let bot_id = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bot_id, "You", &text);
                });
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("dismiss_suggested_reply:") {
            if let Some(l) = lock(&self.harness.state).live.get_mut(bot_id) {
                l.suggested_reply = None;
            }
            return true;
        }
        if let Some((bot_id, idx)) = action.strip_prefix("setup_job:").and_then(|r| r.split_once(':')) {
            let job = idx.parse::<usize>().ok().and_then(|i| lock(&self.harness.state).setup_jobs(bot_id).get(i).cloned());
            if let Some(job) = job {
                let harness = Arc::clone(&self.harness);
                let bot_id = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bot_id, "You", &format!("/setup {job}"));
                });
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("quick_setup:") {
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.send_prompt(&bot_id, "You", "/setup");
            });
            return true;
        }
        false
    }
}
