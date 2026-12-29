use crate::*;

impl ClaudePanel {
    /// `verb:id` actions: the sidebar, conversations, tool cards and approvals.
    pub(crate) fn verb_action(&mut self, other: &str, values: &Values, ui: &mut Ui) {
            let Some((verb, id)) = other.split_once(':') else { return ui.skip_render() };
            // The sidebar's pins, projects and grouping,
            // and settling and snoozing conversations.
            if matches!(
                verb,
                "pin" | "pin_move" | "pin_order" | "project_move" | "project_add" | "project_remove" | "grouping" | "settle" | "unsettle" | "snooze" | "unsnooze" | "never_settle"
                    | "project_pin" | "project_archive" | "project_icon" | "project_folder_add" | "project_folder_remove" | "project_change"
            ) {
                let (dir, ws) = {
                    let s = lock(&self.state);
                    (s.data_dir.clone(), s.workspace.clone().unwrap_or_default())
                };
                let Some(dir) = dir else { return ui.skip_render() };
                let dir = Path::new(&dir);
                let mut p = projects::Projects::load(dir);
                match verb {
                    "pin" => p.toggle_pin(id),
                    // "<up|down>:<id>", with the pins as shown (A6).
                    "pin_move" => {
                        if let Some((dir, session)) = id.split_once(':') {
                            let shown: Vec<String> = value(values, "pins_shown").split('\n').filter(|x| !x.is_empty()).map(String::from).collect();
                            p.move_pin(session, dir == "up", &shown);
                        }
                    }
                    // The pins as dropped in the sidebar.
                    "pin_order" => {
                        let order: Vec<String> = value(values, "pins_shown").split('\n').filter(|x| !x.is_empty()).map(String::from).collect();
                        p.set_pin_order(&order);
                    }
                    // "<session>:<project>", from <folder> ("" = this one).
                    "project_move" => {
                        if let Some((session, project)) = id.split_once(':') {
                            let folder = value(values, "project_from").trim().to_owned();
                            p.assign(session, project, if folder.is_empty() { &ws } else { &folder });
                        }
                    }
                    "project_add" => {
                        p.add_folder(id);
                    }
                    "project_remove" => p.remove(id),
                    // A project's pin, archive and icon: "<name>", "<name>:<icon>".
                    "project_pin" => p.toggle_project_pin(id),
                    "project_archive" => p.toggle_project_archive(id),
                    "project_icon" => {
                        let (name, icon) = id.rsplit_once(':').unwrap_or((id, ""));
                        p.set_project_icon(name, icon);
                    }
                    // More folders (D7), and a moved or missing one (A9).
                    "project_folder_add" | "project_folder_remove" | "project_change" => {
                        let (from, to) = (value(values, "project_from").trim().to_owned(), value(values, "project_to").trim().to_owned());
                        let done = match verb {
                            "project_folder_add" => p.add_project_folder(id, &to),
                            "project_folder_remove" => {
                                p.remove_project_folder(id, &from);
                                true
                            }
                            _ => p.change_folder(id, &from, &to),
                        };
                        if !done {
                            lock(&self.state).push(ItemKind::Notice { text: format!("{to} is already another project's folder."), is_error: true });
                        }
                    }
                    "settle" => p.settle(id),
                    "unsettle" => p.unsettle(id),
                    // "<session>:<preset>" ("1h", "1d", "3d", …).
                    "snooze" => match id.split_once(':').and_then(|(session, preset)| Some((session, projects::snooze_until(preset, session_meta::now())?))) {
                        Some((session, until)) => p.snooze(session, until),
                        None => {
                            lock(&self.state).push(ItemKind::Notice { text: "Snooze for how long? Try 2h, 3d or 1w.".into(), is_error: true });
                            return ui.skip_render();
                        }
                    },
                    "unsnooze" => p.unsnooze(id),
                    "never_settle" => p.toggle_never_settle(id),
                    _ => p.set_grouping(id),
                }
                if verb == "settle" {
                    self.on_settled(id);
                }
                // Settled or snoozed: seen.
                if matches!(verb, "settle" | "snooze") {
                    let session = id.split(':').next().unwrap_or(id).to_owned();
                    if lock(&self.state).meta.unread.contains(&session) {
                        update_meta(&self.tabs, |m| {
                            m.unread.remove(&session);
                        });
                    }
                }
                p.save(dir);
                refresh_sessions(&self.state, &self.tabs);
                return ui.skip_render();
            }
            match verb {
                // Diagnostics: stop one of ours.
                "diagnostics_stop" => {
                    let (text, is_error) = match id.parse::<u32>().map_err(|_| "No such process.".to_string()).and_then(diagnostics::stop) {
                        Ok(t) => (t, false),
                        Err(e) => (e, true),
                    };
                    lock(&self.state).push(ItemKind::Notice { text, is_error });
                    self.open_diagnostics();
                }
                // Diagnostics ▸ Background Activity.
                "diagnostics_profile" => {
                    let profile = diagnostics::ActivityProfile::from_setting(id);
                    let ws = lock(&self.state).workspace.clone();
                    match settings::write_makelar_key(ws.as_deref(), "activityProfile", &serde_json::json!(profile.id())) {
                        Ok(_) => {
                            profile.set_current();
                            for conv in self.tabs.all() {
                                lock(&conv.state).ui.activity_profile = profile;
                            }
                        }
                        Err(e) => {
                            lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                        }
                    }
                    self.open_diagnostics();
                }
                // The Welcome page.
                "welcome" => match id {
                    "open" => self.open_welcome(),
                    "next" => {
                        let fix = {
                            let s = lock(&self.state);
                            s.offered_engines().into_iter().filter_map(|k| s.engine_status(k).fix).next()
                        };
                        match fix {
                            Some((_, action)) => self.on_action(&action, values, ui),
                            None => {
                                lock(&self.state).push(ItemKind::Notice { text: "Every engine is set up.".into(), is_error: false });
                            }
                        }
                    }
                    _ => {
                        let dir = {
                            let mut s = lock(&self.state);
                            s.welcome_open = false;
                            s.data_dir.clone()
                        };
                        if let Some(dir) = dir {
                            let _ = std::fs::write(Path::new(&dir).join("welcomed"), "");
                        }
                    }
                },
                // The usage dashboard's span.
                "usage_span" => lock(&self.state).usage_span = id.parse().unwrap_or(30),
                // Header ▸ Continue This Chat With.
                "continue_with" => {
                    if let Some(kind) = EngineKind::from_id(id) {
                        self.continue_with(kind);
                    }
                }
                // Header ▸ New Conversation With.
                "engine" => {
                    if let Some(kind) = EngineKind::from_id(id) {
                        self.choose_engine(kind, ui);
                    }
                }
                "mk_conn_use" => {
                    let name = id.to_string();
                    self.change_makelar(ui, |s| {
                        if s.activate_connection(&name) { Ok(format!("Makelar uses {name} from the next message.")) } else { Err(format!("{name} isn't saved any more.")) }
                    });
                    // The API model reads its endpoint when it starts.
                    if lock(&self.state).engine == EngineKind::Api {
                        self.restart_before_next_message();
                    }
                }
                "mk_conn_remove" => {
                    let name = id.to_string();
                    self.change_makelar(ui, |s| {
                        if !s.remove_connection(&name) {
                            return Err(format!("{name} isn't saved any more."));
                        }
                        agent_backends::keychain::delete(&engine::makelar_setup::key_account(&name));
                        Ok(format!("Removed {name} and its key."))
                    });
                }
                // A status row's fix, or the header menu's engine that can't
                // run yet: this engine's Settings, on a tab of it (a host with
                // a Settings window opens that instead).
                "engine_setup" | "engine_settings" => {
                    if let Some(kind) = EngineKind::from_id(id) {
                        if lock(&self.state).engine != kind {
                            self.choose_engine(kind, ui);
                        }
                        {
                            let mut s = lock(&self.state);
                            s.settings_open = true;
                            s.history_open = false;
                            s.usage_open = false;
                            s.agent_map_open = false;
                        }
                        self.refresh_engine_info();
                    }
                }
                "engine_sign_in" => match EngineKind::from_id(id) {
                    // Claude Code signs in through a session of its own.
                    Some(EngineKind::Claude) => {
                        if lock(&self.state).engine != EngineKind::Claude {
                            self.choose_engine(EngineKind::Claude, ui);
                        }
                        self.on_action("auth_login_claudeai", values, ui);
                    }
                    Some(EngineKind::Antigravity) => self.agy_sign_in(),
                    _ => {}
                },
                "select_agent" => {
                    lock(&self.state).selected_agent_id = Some(id.to_string());
                }
                // A host drawing the chrome asks with its own sheet
                // (`_rewind`: what goes, which files come back).
                "rewind_confirm" if lock(&self.state).host_chrome => {
                    lock(&self.state).rewind_offer = Some(id.to_string());
                }
                "rewind_confirm" => {
                    let turn_id = id.to_string();
                    let (state, session, renderer) = (self.state.clone(), self.session.clone(), self.renderer.clone());
                    let shared_folder = self.folder_busy_elsewhere();
                    korupsi_plugin_sdk::editor::confirm(
                        "Rewind to this message?",
                        "This can revert code edits made after this message and remove subsequent conversation turns.",
                        &["Rewind Both", "Code Only", "Conversation Only", "Cancel"],
                        move |choice| {
                            let mode = match choice.as_deref() {
                                Some("Rewind Both") => state::RewindMode::Both,
                                Some("Code Only") => state::RewindMode::CodeOnly,
                                Some("Conversation Only") => state::RewindMode::ConversationOnly,
                                _ => return,
                            };
                            apply_rewind(&turn_id, mode, shared_folder, &state, &session, &renderer);
                        },
                    );
                }
                // A copy that ends at this reply, in a new tab.
                "fork_at" => {
                    let forked = lock(&self.state).fork_at(id);
                    if let Some(forked) = forked {
                        self.open_tab(forked);
                        lock(&self.state).push(ItemKind::Notice {
                            text: "Forked from that reply: your next message continues from there. The original stays as it was in its own tab.".into(),
                            is_error: false,
                        });
                    }
                }
                "rewind_code" => {
                    lock(&self.state).rewind_offer = None;
                    apply_rewind(id, state::RewindMode::CodeOnly, self.folder_busy_elsewhere(), &self.state, &self.session, &self.renderer);
                    refresh_changes(&self.state, &self.renderer);
                }
                "rewind_conv" => {
                    lock(&self.state).rewind_offer = None;
                    apply_rewind(id, state::RewindMode::ConversationOnly, false, &self.state, &self.session, &self.renderer);
                }
                "rewind_both" => {
                    lock(&self.state).rewind_offer = None;
                    apply_rewind(id, state::RewindMode::Both, self.folder_busy_elsewhere(), &self.state, &self.session, &self.renderer);
                    refresh_changes(&self.state, &self.renderer);
                }
                // The host's Changes list: one file's hunks, or the file
                // in the diff sheet.
                "changes_diff" | "git_diff" => {
                    preview_change(&self.state, &self.renderer, id.to_string(), verb == "git_diff");
                    ui.skip_render();
                }
                "git_show" => {
                    show_git_changes(&self.state, String::new(), Some(id.to_string()));
                    ui.skip_render();
                }
                "changes_show" => {
                    let file = lock(&self.state).changed_files(None).into_iter().find(|(p, ..)| p == id);
                    if let Some((path, before, now)) = file {
                        let files = serde_json::json!([{ "path": path, "original": before, "proposed": now }]);
                        korupsi_plugin_sdk::editor::request_with("editor/showDiffs", serde_json::json!({ "title": "Changes in this conversation", "files": files }), |_| {});
                    }
                    ui.skip_render();
                }
                "remove_mcp" => {
                    if let Some((scope, name)) = id.split_once(':') {
                        let ws = lock(&self.state).workspace.clone();
                        let install = lock(&self.install).clone();
                        let bin = install.as_ref().map(|i| i.binary.as_path());
                        match mcp::remove_server(bin, ws.as_deref().map(Path::new), name, scope) {
                            Ok(()) => self.mcp_config_changed(format!("Removed {name}.")),
                            Err(e) => lock(&self.state).mcp_message = Some((format!("Couldn't remove {name}: {e}"), true)),
                        }
                    }
                }
                "mcp_toggle" => {
                    let enable = lock(&self.state).mcp_servers.iter().any(|s| s.name == id && s.status == "disabled");
                    let (kind, done) = if enable { (true, "Enabled") } else { (false, "Disabled") };
                    self.mcp_request(
                        Control::McpAction { server: id.to_string(), done },
                        serde_json::json!({ "subtype": "mcp_toggle", "serverName": id, "enabled": kind }),
                    );
                }
                "mcp_reconnect" => self.mcp_request(
                    Control::McpAction { server: id.to_string(), done: "Reconnected" },
                    serde_json::json!({ "subtype": "mcp_reconnect", "serverName": id }),
                ),
                "mcp_auth" => self.mcp_request(
                    Control::McpAuth { server: id.to_string() },
                    serde_json::json!({ "subtype": "mcp_authenticate", "serverName": id }),
                ),
                "mcp_clear_auth" => self.mcp_request(
                    Control::McpAction { server: id.to_string(), done: "Signed out of" },
                    serde_json::json!({ "subtype": "mcp_clear_auth", "serverName": id }),
                ),
                "rule_remove" => {
                    let rule = id.parse::<usize>().ok().and_then(|n| lock(&self.state).rules.as_ref()?.get(n).cloned());
                    if let Some(rule) = rule {
                        self.edit_rules(permissions::remove_request(&rule.rule, &rule.behavior, &rule.source), None);
                    }
                }
                // Vibe's Remove: taken back from Claude Code, not into the input.
                "dequeue" => {
                    let Some((request, _)) = lock(&self.state).withdraw(id) else { return };
                    // Only Claude Code holds it; the others' waits here.
                    if lock(&self.state).engine == EngineKind::Claude {
                        lock(&self.state).outbox.push(request);
                        self.flush(false);
                    }
                }
                // Send now: this turn stops and the message
                // goes first.
                "steer_now" => self.steer_now(id),
                // Earlier in the queue.
                "queue_up" => {
                    let took_back = lock(&self.state).move_queued_up(id);
                    if took_back == Some(true) {
                        self.flush(false);
                    }
                }
                "run_script" => self.run_script(id),
                "unqueue" => {
                    let Some((request, q)) = lock(&self.state).withdraw(id) else { return };
                    // Only Claude Code holds queued messages itself; the
                    // others' wait here, so there's nothing to cancel.
                    if lock(&self.state).engine == EngineKind::Claude {
                        lock(&self.state).outbox.push(request);
                        self.flush(false);
                    }
                    let typed = value(values, "input").trim().to_string();
                    let text = [q.text, typed].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
                    ui.set_value("input", text);
                    lock(&self.state).pending_images.extend(q.images);
                }
                "copy" => {
                    let Some(text) = lock(&self.state).reply_text(id).map(str::to_string) else { return ui.skip_render() };
                    copy_to_clipboard(&text);
                    lock(&self.state).copied = Some(id.to_string());
                    let (state, renderer, item) = (self.state.clone(), self.renderer.clone(), id.to_string());
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1500));
                        let mut s = lock(&state);
                        if s.copied.as_deref() == Some(item.as_str()) {
                            s.copied = None;
                            renderer.mark(Change::Item(item));
                        }
                    });
                    self.renderer.mark(Change::Item(id.to_string()));
                    ui.skip_render();
                }
                "rate" => {
                    let Some((item, sentiment)) = id.split_once(':') else { return ui.skip_render() };
                    let Some(request) = lock(&self.state).rate(item, sentiment) else { return ui.skip_render() };
                    lock(&self.state).outbox.push(request);
                    self.flush(true);
                    self.renderer.mark(Change::Item(item.to_string()));
                    ui.skip_render();
                }
                "remove_image" => {
                    if let Ok(idx) = id.parse::<usize>() {
                        let mut s = lock(&self.state);
                        if idx < s.pending_images.len() {
                            s.pending_images.remove(idx);
                        }
                    }
                }
                "open_session" => self.open_session(id),
                // `:skill` picked: its instructions, without
                // the YAML, replace it in the draft.
                "skill_expand" => {
                    let path = lock(&self.state).custom_index.skills.iter().find(|k| k.name == id).map(|k| k.path.clone());
                    let body = path.and_then(|p| std::fs::read_to_string(p).ok()).map(|t| refs::skill_body(&t)).filter(|b| !b.is_empty());
                    let draft = value(values, "input").to_owned();
                    match body.and_then(|b| refs::expand_skill(&draft, id, &b)) {
                        Some(text) => ui.set_value("input", text),
                        None => ui.skip_render(),
                    }
                }
                // Settings ▸ <engine> ▸ MCP Servers ▸ Sign In / Out.
                "mcp_oauth" | "mcp_oauth_out" => {
                    let (root, ws) = {
                        let s = lock(&self.state);
                        (s.data_dir.as_deref().and_then(|d| Path::new(d).parent().map(Path::to_path_buf)), s.workspace.clone())
                    };
                    let Some(root) = root else { return ui.skip_render() };
                    if verb == "mcp_oauth_out" {
                        let msg = mcp_oauth::forget(&root, id).map(|_| format!("Signed out of {id}.")).map_err(|e| e.to_string());
                        lock(&self.state).settings_message = Some(match msg {
                            Ok(m) => (m, false),
                            Err(e) => (e, true),
                        });
                    } else {
                        let found = mcp::list_servers(ws.as_deref().map(Path::new)).into_iter().find(|s| s.name == id && s.remote());
                        let Some(found) = found else { return ui.skip_render() };
                        let url = found.url;
                        // A client set by hand; its secret may be in the vault.
                        let manual = found.oauth.map(|mut c| {
                            if let Some(secret) = c.client_secret.as_mut().filter(|v| v.contains("${vault:") || korupsi_vault::is_op_ref(v)) {
                                *secret = korupsi_vault::Vault::open(&root, "makelar-mcp").expand_str(secret);
                            }
                            c
                        });
                        lock(&self.state).settings_message = Some((format!("Signing in to {id} in your browser…"), false));
                        let (state, renderer, server) = (self.state.clone(), self.renderer.clone(), id.to_owned());
                        std::thread::spawn(move || {
                            let outcome = mcp_oauth::sign_in(&root, &server, &url, manual.as_ref());
                            lock(&state).settings_message = Some(match outcome {
                                Ok(()) => (format!("Signed in to {server}. Chats that start from now on use it."), false),
                                Err(e) => (format!("Couldn't sign in to {server}: {e}"), true),
                            });
                            renderer.mark(Change::Full);
                        });
                    }
                }
                // Settings ▸ General ▸ Thread Details.
                "thread_row" => {
                    let shown = values.get("thread_row").and_then(Value::as_bool).unwrap_or(true);
                    let mut hidden = lock(&self.state).ui.thread_rows_hidden.clone();
                    hidden.retain(|h| h != id);
                    if !shown {
                        hidden.push(id.to_owned());
                    }
                    let ws = lock(&self.state).workspace.clone();
                    if let Err(e) = settings::write_makelar_key(ws.as_deref(), "threadDetailsHidden", &serde_json::json!(hidden)) {
                        lock(&self.state).settings_message = Some((e, true));
                    } else {
                        for conv in self.tabs.all() {
                            lock(&conv.state).ui.thread_rows_hidden = hidden.clone();
                        }
                    }
                }
                // Mark as Read / Unread: a sidebar row.
                "toggle_unread" => self.toggle_unread(Some(id)),
                "open_session_tab" => {
                    let tab = lock(&self.state).for_new_tab();
                    if self.open_tab(tab) {
                        self.open_saved(id);
                    }
                }
                "tab" => {
                    if let Some(conv) = id.parse().ok().and_then(|n| self.tabs.select(n)) {
                        self.show(conv);
                    }
                }
                "close_tab" => {
                    let closing = id.parse::<usize>().ok().and_then(|n| self.tabs.all().get(n).and_then(|c| lock(&c.state).session_id.clone()));
                    if let Some(conv) = id.parse().ok().and_then(|n| self.tabs.close(n)) {
                        if let Some(closed) = closing {
                            update_meta(&self.tabs, |m| m.push_closed(&closed));
                        }
                        self.show(conv);
                    }
                }
                "review_turn" => self.review_changes(Some(id)),
                "remove_worktree" => self.remove_worktree(id.to_string()),
                "bring_to" => {
                    let (ws, dir) = {
                        let s = lock(&self.state);
                        (s.workspace.clone(), s.worktree_dir())
                    };
                    if let (Some(ws), Some(dir)) = (ws, dir) {
                        let target = id.to_string();
                        self.git_job(move || worktree::bring_to(Path::new(&ws), Path::new(&dir), &target));
                    }
                }
                "checkout" => {
                    let ws = lock(&self.state).workspace.clone();
                    if let Some(ws) = ws {
                        let out = std::process::Command::new("git").args(["switch", id]).current_dir(&ws).output();
                        let failed = match out {
                            Ok(o) if o.status.success() => None,
                            Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                            Err(e) => Some(e.to_string()),
                        };
                        refresh_branch(&self.state);
                        let mut s = lock(&self.state);
                        match failed {
                            None => s.push(ItemKind::Notice { text: format!("Switched to {id}."), is_error: false }),
                            Some(e) => s.push(ItemKind::Notice { text: format!("Couldn't switch to {id}: {e}"), is_error: true }),
                        };
                    }
                }
                "archive" => {
                    let id = id.to_string();
                    update_meta(&self.tabs, |m| m.archive(&id));
                }
                "unarchive" => {
                    let id = id.to_string();
                    update_meta(&self.tabs, |m| m.unarchive(&id));
                }
                "group_set" => {
                    if let Some((session, group)) = id.split_once(':') {
                        let (session, group) = (session.to_string(), group.to_string());
                        update_meta(&self.tabs, |m| m.set_group(&session, Some(&group)));
                    }
                }
                "group_clear" => {
                    let id = id.to_string();
                    update_meta(&self.tabs, |m| m.set_group(&id, None));
                }
                // "<color>:<group>" ("none" for none) and "<group>".
                "group_color" => {
                    if let Some((color, group)) = id.split_once(':') {
                        let (color, group) = (color.to_string(), group.to_string());
                        update_meta(&self.tabs, |m| m.set_group_color(&group, &color));
                    }
                }
                // "<icon>:<group>" ("none" for none).
                "group_icon" => {
                    if let Some((icon, group)) = id.split_once(':') {
                        let (icon, group) = (icon.to_string(), group.to_string());
                        update_meta(&self.tabs, |m| m.set_group_icon(&group, &icon));
                    }
                }
                "group_tint" => {
                    let group = id.to_string();
                    update_meta(&self.tabs, |m| m.toggle_group_tint(&group));
                }
                "group_new" => lock(&self.state).history_grouping = Some(id.to_string()),
                "group_new_save" => {
                    let name = value(values, "group_name").trim().to_string();
                    let session = id.to_string();
                    if !name.is_empty() {
                        update_meta(&self.tabs, |m| m.set_group(&session, Some(&name)));
                    }
                    lock(&self.state).history_grouping = None;
                }
                "history_rename" => lock(&self.state).history_renaming = Some(id.to_string()),
                "remove_file" => {
                    if let Ok(n) = id.parse::<usize>() {
                        let mut s = lock(&self.state);
                        if n < s.pending_files.len() {
                            s.pending_files.remove(n);
                        }
                    }
                }
                "task_output" => self.ask_session(
                    Control::TaskOutput { task_id: id.to_string() },
                    serde_json::json!({ "subtype": "get_task_output", "task_id": id }),
                ),
                "stop_task" => self.ask_session(Control::Ignore, serde_json::json!({ "subtype": "stop_task", "task_id": id })),
                "background" => self.ask_session(Control::Ignore, serde_json::json!({ "subtype": "background_tasks", "tool_use_id": id })),
                "bookmark" => {
                    let mut s = lock(&self.state);
                    let Some(key) = s.reply_text(id).map(state::bookmark_key) else { return ui.skip_render() };
                    if !s.bookmarks.remove(&key) {
                        s.bookmarks.insert(key);
                    }
                    if let (Some(dir), Some(session)) = (s.data_dir.clone(), s.session_id.clone()) {
                        bookmarks::save(Path::new(&dir), &session, &s.bookmarks);
                    }
                }
                "jump" => {
                    lock(&self.state).show_item(id);
                }
                "jump_edit" => {
                    let target = {
                        let s = lock(&self.state);
                        s.items.iter().find_map(|item| match &item.kind {
                            ItemKind::Tool { tool_use_id, name, input, .. } if tool_use_id == id => {
                                let path = input["file_path"].as_str()?.to_string();
                                let line = match s.tool_snapshots.get(id).filter(|(before, after)| before != after) {
                                    Some((original, proposed)) => diff::first_changed_line(original, proposed),
                                    None => diff::applied_diff(s.workspace.as_deref(), name, input)
                                        .or_else(|| diff::prepare_diff(s.workspace.as_deref(), name, input))
                                        .map_or(1, |d| diff::first_changed_line(&d.original, &d.proposed)),
                                };
                                Some((path, line))
                            }
                            _ => None,
                        })
                    };
                    if let Some((path, line)) = target {
                        korupsi_plugin_sdk::editor::open_file(&path, Some(line.saturating_sub(1)));
                    }
                    ui.skip_render();
                }
                "history_rename_save" => {
                    let title = value(values, "history_title").trim().to_string();
                    self.rename_saved(id, &title);
                }
                "plugin_act" => {
                    let Some((verb, n)) = id.split_once(':') else { return ui.skip_render() };
                    let plugin = n.parse::<usize>().ok().and_then(|n| lock(&self.state).plugins.as_ref()?.installed.get(n).cloned());
                    if let Some(p) = plugin {
                        let done = match verb {
                            "enable" => "Enabled",
                            "disable" => "Disabled",
                            "update" => "Updated",
                            _ => "Uninstalled",
                        };
                        self.run_plugin_cli(customize::plugin_args(verb, &p.id, &p.scope), format!("{done} {}.", p.id));
                    }
                }
                "plugin_install" => {
                    let scope = match value(values, "plugin_scope") {
                        "" => "user",
                        other => other,
                    };
                    self.run_plugin_cli(customize::plugin_args("install", id, scope), format!("Installed {id}."));
                }
                "market_remove" => self.run_plugin_cli(
                    Ok(["plugin", "marketplace", "remove", id].map(String::from).to_vec()),
                    format!("Removed the {id} marketplace."),
                ),
                "skill_state" => {
                    let Some((state_name, name)) = id.split_once(':') else { return ui.skip_render() };
                    let skill = lock(&self.state).skills.as_ref().and_then(|k| k.iter().find(|k| k.name == name).cloned());
                    if let Some(skill) = skill {
                        let input = customize::skill_state_request(&skill, state_name);
                        self.run_customize_edit("edit-skill-overrides", input, Control::Skills, "get_skills_dialog");
                    }
                }
                "hook_remove" => {
                    let hook = id.parse::<usize>().ok().and_then(|n| lock(&self.state).hooks.as_ref()?.hooks.get(n).cloned());
                    if let Some(hook) = hook {
                        self.run_customize_edit("edit-hook", customize::remove_hook_request(&hook), Control::Hooks, "get_hooks_listing");
                    }
                }
                "memory_open" => {
                    let Some((kind, n)) = id.split_once(':') else { return ui.skip_render() };
                    let file = n.parse::<usize>().ok().and_then(|n| {
                        let s = lock(&self.state);
                        let memory = s.memory.as_ref()?;
                        let list = match kind {
                            "files" => &memory.files,
                            "memories" => &memory.memories,
                            _ => &memory.folders,
                        };
                        list.get(n).cloned()
                    });
                    if let Some(file) = file {
                        if !file.exists && kind == "files" {
                            if let Some(dir) = Path::new(&file.path).parent() {
                                let _ = fs::create_dir_all(dir);
                            }
                            let _ = fs::write(&file.path, "");
                            // It exists now: read the list again when Customize is refreshed.
                            if let Some(m) = lock(&self.state).memory.as_mut() {
                                if let Some(f) = m.files.iter_mut().find(|f| f.path == file.path) {
                                    f.exists = true;
                                }
                            }
                        }
                        self.open_path(&file.path);
                    }
                }
                "agent_open" => {
                    let path = id.parse::<usize>().ok().and_then(|n| lock(&self.state).agents.as_ref()?.get(n)?.path.clone());
                    if let Some(path) = path {
                        self.open_path(&path);
                    }
                }
                "style" => {
                    let msg = lock(&self.state).control(
                        Control::Ignore,
                        serde_json::json!({ "subtype": "update_settings", "source": "localSettings", "settings": { "outputStyle": id } }),
                    );
                    {
                        let mut s = lock(&self.state);
                        s.outbox.push(msg);
                        if let Some(styles) = s.styles.as_mut() {
                            styles.current = id.to_string();
                        }
                        s.customize_message = Some((format!("Output style: {id}. It applies from your next message."), false));
                    }
                    self.flush(true);
                    self.restart_before_next_message();
                }
                "delete_session" => {
                    let path = {
                        let mut s = lock(&self.state);
                        if let Some(idx) = s.sessions.iter().position(|sess| sess.id == id) {
                            let sess = s.sessions.remove(idx);
                            Some(sess.path)
                        } else {
                            None
                        }
                    };
                    if let Some(path) = path {
                        let _ = history::delete_session(&path);
                    }
                }
                // Composer menus: "mode:plan", "model:claude-opus-5-5", "effort:high".
                "mode" => self.set_mode(id),
                // The host's own sheets (`host_sheets`): what they show
                // is read as the plugin's screens read it.
                "sheet_open" => {
                    if let Some(kind) = host_sheets::open(id) {
                        match kind {
                            "usage" => {
                                self.refresh_usage_in_background(true, false);
                                self.refresh_engine_limits(false);
                                if lock(&self.state).session_id.is_some() {
                                    self.ask_session(Control::Context, serde_json::json!({ "subtype": "get_context_usage" }));
                                }
                            }
                            "feedback" => lock(&self.state).feedback_message = None,
                            _ => {}
                        }
                        render::publish_values(host_sheets::values(&lock(&self.state)), true);
                    }
                }
                "initial_mode" => {
                    let offered = lock(&self.state).starting_mode(id).is_some();
                    if offered {
                        self.save_claude_setting("initialPermissionMode", serde_json::json!(id));
                    }
                }
                "allow_bypass" => self.save_claude_setting("allowDangerouslySkipPermissions", serde_json::json!(id == "on")),
                // Antigravity's model, from the composer's menu.
                // "model" or "model@effort".
                "agy_pick" => {
                    let (model, effort) = id.split_once('@').unwrap_or((id, ""));
                    let changed = {
                        let s = lock(&self.state);
                        s.antigravity_model != model || (!effort.is_empty() && s.antigravity_effort != effort)
                    };
                    if changed {
                        let (model, effort) = (model.to_string(), effort.to_string());
                        self.save_choice(|c| {
                            c.antigravity_model = Some(model);
                            if !effort.is_empty() {
                                c.antigravity_effort = Some(effort);
                            }
                        });
                        if lock(&self.state).engine == EngineKind::Antigravity && !lock(&self.state).running {
                            lock(&self.session).take();
                        }
                    }
                }
                "rt_model" => {
                    let eng = lock(&self.state).engine;
                    let picked = id.trim().to_string();
                    if !picked.is_empty() {
                        match eng {
                            EngineKind::Codex => {
                                self.save_choice(|c| c.codex_model = Some(picked));
                                if !lock(&self.state).running {
                                    lock(&self.session).take();
                                }
                            }
                            EngineKind::Acp(_) => {
                                if let Some(preset) = eng.acp_preset() {
                                    let key = preset.id.to_string();
                                    self.save_choice(|c| {
                                        if picked == "default" {
                                            c.acp_models.remove(&key);
                                        } else {
                                            c.acp_models.insert(key, picked);
                                        }
                                    });
                                    if !lock(&self.state).running {
                                        lock(&self.session).take();
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "model" => {
                    if lock(&self.state).chosen_model != id {
                        lock(&self.state).chosen_model = id.to_string();
                        self.save_choice(|c| c.claude_model = Some(id.to_string()));
                        if lock(&self.state).engine == EngineKind::Claude {
                            self.restart_before_next_message();
                        }
                    }
                }
                "effort" => {
                    if lock(&self.state).chosen_effort != id {
                        lock(&self.state).chosen_effort = id.to_string();
                        self.save_choice(|c| c.claude_effort = Some(id.to_string()));
                        if lock(&self.state).engine == EngineKind::Claude {
                            self.restart_before_next_message();
                        }
                    }
                }
                "allow" => self.answer(id, Decision::Allowed, DENIED_MESSAGE),
                "always" => self.answer(id, Decision::AllowedAlways, DENIED_MESSAGE),
                // A Makelar tool, allowed for the project.
                "always_project" => {
                    let (tool, ws) = {
                        let s = lock(&self.state);
                        (s.permission_request(id).map(|(t, _)| t), s.workspace.clone())
                    };
                    if let (Some(tool), Some(ws)) = (tool, ws) {
                        let text = match local_rules::allow_in_project(Path::new(&ws), &tool) {
                            Ok(path) => (format!("{tool} is allowed in this project from now on ({}). Remove it in Settings ▸ Permissions.", path.display()), false),
                            Err(e) => (e, true),
                        };
                        lock(&self.state).push(ItemKind::Notice { text: text.0, is_error: text.1 });
                    }
                    self.answer(id, Decision::Allowed, DENIED_MESSAGE);
                }
                "deny" => self.answer(id, Decision::Denied, DENIED_MESSAGE),
                "read_aloud" => {
                    let text = lock(&self.state).items.iter().find_map(|i| {
                        if i.id != id {
                            return None;
                        }
                        match &i.kind {
                            ItemKind::Assistant { text, .. } => Some(text.clone()),
                            _ => None,
                        }
                    });
                    if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                        let _ = voice::speak_text(&t);
                    }
                    ui.skip_render()
                }
                // Plan mode: Claude asks to leave planning (ExitPlanMode).
                "plan-approve" => {
                    self.answer(id, Decision::Allowed, DENIED_MESSAGE);
                    let ask = lock(&self.state).ask_mode();
                    self.set_mode(ask);
                }
                "plan-approve-edits" => {
                    self.answer(id, Decision::Allowed, DENIED_MESSAGE);
                    self.set_mode("acceptEdits");
                }
                "plan-keep" => {
                    // Comments on the plan go back with it.
                    let field = format!("plan-comment-{id}");
                    let comments = value(values, &field).trim().to_string();
                    let message = if comments.is_empty() {
                        KEEP_PLANNING_MESSAGE.to_string()
                    } else {
                        format!("{KEEP_PLANNING_MESSAGE} Their comments on the plan:\n{comments}")
                    };
                    ui.set_value(&field, "");
                    self.answer(id, Decision::Denied, &message);
                }
                "plan_open" => {
                    let plan = lock(&self.state)
                        .permission_request(id)
                        .and_then(|(_, input)| input["plan"].as_str().map(str::to_string))
                        .or_else(|| {
                            id.strip_prefix("item-").and_then(|item_id| {
                                lock(&self.state).items.iter().find_map(|i| match &i.kind {
                                    ItemKind::Assistant { text, .. } if i.id == item_id => Some(text.clone()),
                                    _ => None,
                                })
                            })
                        });
                    let (ws, dir) = {
                        let s = lock(&self.state);
                        (s.workspace.clone(), s.data_dir.clone())
                    };
                    if let Some(plan) = plan {
                        let clean_id: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
                        // Prefer workspace `.korupsi/plans/` so the native in-app Markdown editor opens it directly.
                        let target = ws
                            .as_deref()
                            .map(|w| Path::new(w).join(".korupsi").join("plans").join(format!("plan-{clean_id}.md")))
                            .or_else(|| dir.as_deref().map(|d| Path::new(d).join("plans").join(format!("plan-{clean_id}.md"))));
                        if let Some(path) = target {
                            if let Some(parent) = path.parent() {
                                let _ = fs::create_dir_all(parent);
                            }
                            if fs::write(&path, plan).is_ok() {
                                korupsi_plugin_sdk::editor::open_file(&path.to_string_lossy(), None);
                            }
                        }
                    }
                    ui.skip_render();
                }
                "artifact_preview" => {
                    let (items, dir) = {
                        let s = lock(&self.state);
                        (s.items.clone(), s.data_dir.clone())
                    };
                    let all = artifacts::extract_from_items(&items);
                    if let (Some(art), Some(dir)) = (all.iter().find(|a| a.id == id), dir) {
                        let prev = artifacts::previous_version(&all, art);
                        match artifacts::write_sandboxed_preview_with_prev(Path::new(&dir), art, prev) {
                            Ok(path) => {
                                let url = format!("file://{}", path.display());
                                korupsi_plugin_sdk::editor::request_with(
                                    "editor/openBrowserPreview",
                                    serde_json::json!({ "url": url, "title": art.title }),
                                    |_| {},
                                );
                            }
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                            }
                        }
                    }
                }
                "artifact_open_interactive" => {
                    let (items, dir) = {
                        let s = lock(&self.state);
                        (s.items.clone(), s.data_dir.clone())
                    };
                    let all = artifacts::extract_from_items(&items);
                    if let (Some(art), Some(dir)) = (all.iter().find(|a| a.id == id), dir) {
                        let prev = artifacts::previous_version(&all, art);
                        match artifacts::write_sandboxed_preview_with_prev(Path::new(&dir), art, prev) {
                            Ok(path) => korupsi_plugin_sdk::sys::open_path(&path),
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                            }
                        }
                    }
                }
                "artifact_diff" => {
                    let (items, dir) = {
                        let s = lock(&self.state);
                        (s.items.clone(), s.data_dir.clone())
                    };
                    let all = artifacts::extract_from_items(&items);
                    if let Some(art) = all.iter().find(|a| a.id == id) {
                        if let Some(prev) = artifacts::previous_version(&all, art) {
                            let diff_text = artifacts::diff_versions(prev, art);
                            if let Some(dir) = dir {
                                let folder = Path::new(&dir).join("artifacts");
                                let _ = fs::create_dir_all(&folder);
                                let diff_path = folder.join(format!("{}-v{}-to-v{}.diff", art.slug, prev.version, art.version));
                                if fs::write(&diff_path, &diff_text).is_ok() {
                                    korupsi_plugin_sdk::editor::open_file(&diff_path.to_string_lossy(), None);
                                }
                            }
                        }
                    }
                }
                "artifact_open_code" => {
                    let (items, ws, dir) = {
                        let s = lock(&self.state);
                        (s.items.clone(), s.workspace.clone(), s.data_dir.clone())
                    };
                    if let Some(art) = artifacts::extract_from_items(&items).into_iter().find(|a| a.id == id) {
                        let base = ws
                            .as_deref()
                            .map(|w| Path::new(w).join(".korupsi").join("artifacts"))
                            .or_else(|| dir.as_deref().map(|d| Path::new(d).join("artifacts")));
                        if let Some(folder) = base {
                            let _ = fs::create_dir_all(&folder);
                            let path = folder.join(format!("{}-v{}.{}", art.slug, art.version, art.kind.extension()));
                            if fs::write(&path, &art.code).is_ok() {
                                korupsi_plugin_sdk::editor::open_file(&path.to_string_lossy(), None);
                            }
                        }
                    }
                }
                "artifact_download" => {
                    let items = lock(&self.state).items.clone();
                    if let Some(art) = artifacts::extract_from_items(&items).into_iter().find(|a| a.id == id) {
                        match artifacts::download_artifact(&art) {
                            Ok(path) => {
                                lock(&self.state).push(ItemKind::Notice {
                                    text: format!("Saved artifact to {}", path.display()),
                                    is_error: false,
                                });
                            }
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                            }
                        }
                    }
                }
                "schedule_toggle" => {
                    if let Some(dir) = lock(&self.state).data_dir.clone() {
                        let mut list = scheduler::load(Path::new(&dir));
                        if let Some(sc) = list.iter_mut().find(|s| s.id == id) {
                            sc.enabled = !sc.enabled;
                        }
                        let _ = scheduler::save(Path::new(&dir), &list);
                    }
                }
                "schedule_delete" => {
                    if let Some(dir) = lock(&self.state).data_dir.clone() {
                        let mut list = scheduler::load(Path::new(&dir));
                        list.retain(|s| s.id != id);
                        let _ = scheduler::save(Path::new(&dir), &list);
                    }
                }
                "schedule_run" => {
                    let dir = lock(&self.state).data_dir.clone();
                    if let Some(dir) = dir {
                        let mut list = scheduler::load(Path::new(&dir));
                        if let Some(sc) = list.iter_mut().find(|s| s.id == id) {
                            let now = scheduler::now_secs();
                            sc.last_run_at = now;
                            sc.last_status = "Running".into();
                            let sc_clone = sc.clone();
                            let _ = scheduler::save(Path::new(&dir), &list);
                            let base = lock(&self.state).for_new_tab();
                            match dispatch_scheduled_task(&sc_clone, base, &self.tabs, &self.install, &self.settings, &self.renderer, true) {
                                Ok(()) => {
                                    let active = self.tabs.active();
                                    self.show(active);
                                }
                                Err(err) => {
                                    scheduler::record_completion(Path::new(&dir), &sc_clone.id, "failed", &err);
                                    lock(&self.state).push(ItemKind::Notice {
                                        text: format!("Scheduled task “{}” couldn't start: {err}", sc_clone.name),
                                        is_error: true,
                                    });
                                }
                            }
                        }
                    }
                }
                "remove_context" => {
                    if let Ok(n) = id.parse::<usize>() {
                        let mut s = lock(&self.state);
                        if n < s.extra_context.len() {
                            s.extra_context.remove(n);
                        }
                    }
                }
                "cloud_open" => {
                    let title = lock(&self.state).remote_sessions.as_ref().and_then(|l| l.iter().find(|r| r.id == id).map(|r| r.title.clone()));
                    let mut tab = lock(&self.state).for_new_tab();
                    tab.teleport_id = Some(id.to_string());
                    tab.custom_title = title.map(|t| format!("☁ {t}"));
                    if self.open_tab(tab) {
                        lock(&self.state).push(ItemKind::Notice { text: "Bringing the cloud session here… Continue it below once it's loaded.".into(), is_error: false });
                        self.ensure_session();
                    }
                }
                action @ ("tree_switch" | "tree_switch_summary") => {
                    let carry = action == "tree_switch_summary";
                    let res = {
                        let mut s = lock(&self.state);
                        let switched = s.session_tree.switch_to(id, carry);
                        if let Ok(summary_opt) = &switched {
                            let mut seed = s.session_tree.active_seed_context();
                            if let Some(sum) = summary_opt {
                                seed.push_str("\n\n");
                                seed.push_str(sum);
                            }
                            s.seed_context = (!seed.is_empty()).then_some(seed);
                            s.tree_open = false;
                            s.session_id = None;
                            s.push(ItemKind::Notice {
                                text: format!(
                                    "Switched session tree branch to node `{id}`{}. Previous branch remains preserved in /tree.",
                                    if summary_opt.is_some() { " (with branch handoff summary)" } else { "" }
                                ),
                                is_error: false,
                            });
                        }
                        switched.map(|_| ())
                    };
                    if res.is_ok() {
                        lock(&self.session).take();
                    } else if let Err(e) = res {
                        lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                    }
                }
                "swarm_merge" => {
                    let board = lock(&self.state).swarm_board.clone();
                    if let Some(board) = board {
                        match board.merge_worker_branch(id) {
                            Ok(msg) => {
                                lock(&self.state).push(ItemKind::Notice { text: msg, is_error: false });
                            }
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                            }
                        }
                    }
                }
                "swarm_kill" => {
                    let board = lock(&self.state).swarm_board.clone();
                    if let Some(board) = board {
                        match board.kill_worker(id) {
                            Ok(msg) => {
                                lock(&self.state).push(ItemKind::Notice { text: msg, is_error: false });
                            }
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                            }
                        }
                    }
                }
                "ext_toggle_skill" => {
                    let (dir, ws) = {
                        let mut s = lock(&self.state);
                        if !s.disabled_skills.remove(id) {
                            s.disabled_skills.insert(id.to_string());
                        }
                        (s.data_dir.clone(), s.workspace.clone())
                    };
                    if let Some(dir) = dir {
                        let (ds, dr) = {
                            let s = lock(&self.state);
                            (s.disabled_skills.clone(), s.disabled_rules.clone())
                        };
                        let _ = memory::save_disabled_customizations(Path::new(&dir), &ds, &dr);
                        let idx = agent_runtime::skills::CustomizationIndex::discover(ws.as_deref().map(Path::new), &ds, &dr);
                        for conv in self.tabs.all() {
                            let mut s = lock(&conv.state);
                            s.disabled_skills = ds.clone();
                            s.custom_index = idx.clone();
                        }
                    }
                }
                "ext_toggle_rule" => {
                    let (dir, ws) = {
                        let mut s = lock(&self.state);
                        if !s.disabled_rules.remove(id) {
                            s.disabled_rules.insert(id.to_string());
                        }
                        (s.data_dir.clone(), s.workspace.clone())
                    };
                    if let Some(dir) = dir {
                        let (ds, dr) = {
                            let s = lock(&self.state);
                            (s.disabled_skills.clone(), s.disabled_rules.clone())
                        };
                        let _ = memory::save_disabled_customizations(Path::new(&dir), &ds, &dr);
                        let idx = agent_runtime::skills::CustomizationIndex::discover(ws.as_deref().map(Path::new), &ds, &dr);
                        for conv in self.tabs.all() {
                            let mut s = lock(&conv.state);
                            s.disabled_rules = dr.clone();
                            s.custom_index = idx.clone();
                        }
                    }
                }
                "sandbox_policy_mode" => {
                    let ws = {
                        let mut s = lock(&self.state);
                        s.sandbox_policy.mode = agent_runtime::sandbox::SandboxMode::from_str_name(id);
                        s.workspace.clone()
                    };
                    let pol = lock(&self.state).sandbox_policy.clone();
                    let res = pol.save(ws.as_deref().map(Path::new));
                    for conv in self.tabs.all() {
                        lock(&conv.state).sandbox_policy = pol.clone();
                    }
                    lock(&self.state).customize_message = Some(match res {
                        Ok(p) => (format!("Saved sandbox mode in {}.", p.display()), false),
                        Err(e) => (e, true),
                    });
                }
                "sandbox_policy_net" => {
                    let ws = {
                        let mut s = lock(&self.state);
                        s.sandbox_policy.allow_network = agent_runtime::sandbox::AccessPolicy::from_str_name(id);
                        s.workspace.clone()
                    };
                    let pol = lock(&self.state).sandbox_policy.clone();
                    let res = pol.save(ws.as_deref().map(Path::new));
                    for conv in self.tabs.all() {
                        lock(&conv.state).sandbox_policy = pol.clone();
                    }
                    lock(&self.state).customize_message = Some(match res {
                        Ok(p) => (format!("Saved network policy in {}.", p.display()), false),
                        Err(e) => (e, true),
                    });
                }
                "sandbox_set" => self.run_settings_edit("edit-sandbox-settings", extras::sandbox_edit(Some(id), None, None), Control::Sandbox, "get_sandbox_dialog"),
                "open_any" => {
                    self.open_path(id);
                    ui.skip_render();
                }
                "open_url" => {
                    if id.starts_with("https://") {
                        korupsi_plugin_sdk::sys::open_url(id);
                    }
                    ui.skip_render();
                }
                // A file link or a tool's Open button: "open:<line>:<path>" (line 1-based, 0 none).
                "open" => {
                    if let Some((line, path)) = id.split_once(':') {
                        let line = line.parse::<u32>().ok().and_then(|l| l.checked_sub(1));
                        korupsi_plugin_sdk::editor::open_file(path, line);
                    }
                    ui.skip_render();
                }
                // A step's file, from its context menu.
                "reveal" => {
                    let path = lock(&self.state).full_path(id);
                    korupsi_plugin_sdk::sys::reveal(Path::new(&path));
                    ui.skip_render();
                }
                "copy_path" => {
                    copy_to_clipboard(&lock(&self.state).full_path(id));
                    ui.skip_render();
                }
                // A secret for the agent: sent, then wiped
                // from the field; never recorded.
                "secret-give" => {
                    let field = view::secret_field(id);
                    let value = value(values, &field).to_owned();
                    if value.is_empty() {
                        return ui.skip_render();
                    }
                    ui.set_value(&field, String::new());
                    let Some((input, _, _)) = lock(&self.state).decide(id, Decision::Allowed) else { return ui.skip_render() };
                    // Claude Code's call (over MCP) gets a file Makelar
                    // writes; the API engine writes its own from the value.
                    let input = if lock(&self.state).engine == EngineKind::Claude {
                        let name = input["name"].as_str().unwrap_or("secret").to_owned();
                        match agent_runtime::openai_compat::store_secret(&name, &value) {
                            Ok(file) => serde_json::json!({ "name": name, "reason": input["reason"], "file": file }),
                            Err(e) => {
                                lock(&self.state).push(ItemKind::Notice { text: format!("Couldn't keep the secret: {e}"), is_error: true });
                                return;
                            }
                        }
                    } else {
                        serde_json::json!({ "value": value })
                    };
                    if let Some(engine) = lock(&self.session).as_ref() {
                        let _ = engine.send(&Op::Answer { request_id: id.to_string(), reply: Reply::Allow { input } });
                    }
                }
                // AskUserQuestion: "ask-pick:<request>:<question>:<option>".
                "ask-attach" => {
                    let req_id = id.to_string();
                    let (state, renderer) = (self.state.clone(), self.renderer.clone());
                    korupsi_plugin_sdk::editor::request_with(
                        "editor/chooseFiles",
                        serde_json::json!({ "prompt": "Attach to Answer", "multiple": true, "folders": false }),
                        move |reply| {
                            let Ok(val) = reply else { return };
                            let mut s = lock(&state);
                            let list = s.ask_files.entry(req_id).or_default();
                            for p in val["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                                if !p.is_empty() && !list.iter().any(|f| f == p) {
                                    list.push(p.to_string());
                                }
                            }
                            renderer.mark(Change::Full);
                        },
                    );
                }
                "ask-unattach" => {
                    let Some((req_id, idx)) = id.rsplit_once(':') else { return ui.skip_render() };
                    let Ok(idx) = idx.parse::<usize>() else { return ui.skip_render() };
                    let mut s = lock(&self.state);
                    if let Some(list) = s.ask_files.get_mut(req_id) {
                        if idx < list.len() {
                            list.remove(idx);
                        }
                    }
                }
                "ask-pick" => {
                    let mut parts = id.rsplitn(3, ':');
                    let (Some(o), Some(q), Some(request_id)) = (parts.next(), parts.next(), parts.next()) else { return ui.skip_render() };
                    let (Ok(q), Ok(o)) = (q.parse::<usize>(), o.parse::<usize>()) else { return ui.skip_render() };
                    let questions = lock(&self.state).ask_questions(request_id);
                    let Some(question) = questions.get(q) else { return ui.skip_render() };
                    if questions.len() == 1 && !question.multi {
                        let Some((label, _)) = question.options.get(o) else { return ui.skip_render() };
                        let attached = lock(&self.state).ask_files.remove(request_id).unwrap_or_default();
                        let answer = append_ask_attachments(label.clone(), &attached);
                        self.answer_question(request_id, vec![(question.question.clone(), answer)]);
                    } else {
                        lock(&self.state).ask_pick(request_id, q, o);
                    }
                }
                "ask-send" => {
                    let questions = lock(&self.state).ask_questions(id);
                    if questions.is_empty() {
                        return ui.skip_render();
                    }
                    let picks = lock(&self.state).ask_picks.get(id).cloned().unwrap_or_default();
                    let attached = lock(&self.state).ask_files.remove(id).unwrap_or_default();
                    let mut answers: Vec<(String, String)> = questions
                        .iter()
                        .enumerate()
                        .map(|(q, question)| {
                            let mut chosen: Vec<String> = question
                                .options
                                .iter()
                                .enumerate()
                                .filter(|(o, _)| match question.multi {
                                    true => values.get(&format!("ask-{id}-{q}-{o}")).and_then(Value::as_bool).unwrap_or(false),
                                    false => picks.get(q).copied().flatten() == Some(*o),
                                })
                                .map(|(_, (label, _))| label.clone())
                                .collect();
                            let field = format!("ask-other-{id}-{q}");
                            let other = value(values, &field).trim().to_string();
                            if !other.is_empty() {
                                chosen.push(other);
                                ui.set_value(&field, "");
                            }
                            let answer = if chosen.is_empty() { "No answer".to_string() } else { chosen.join(", ") };
                            (question.question.clone(), answer)
                        })
                        .collect();
                    if !attached.is_empty() {
                        if let Some((_, last)) = answers.last_mut() {
                            *last = append_ask_attachments(std::mem::take(last), &attached);
                        }
                    }
                    self.answer_question(id, answers);
                }
                "diff" => {
                    let (path, original, proposed) = {
                        let s = lock(&self.state);
                        // A replayed chat snapshots its edits already on disk
                        // (before = after): those are undone from the file instead.
                        let snapshot = s.tool_snapshots.get(id).filter(|(before, after)| before != after).cloned();
                        let item_data = s.items.iter().find_map(|item| {
                            if let ItemKind::Tool { tool_use_id: tid, name, input, .. } = &item.kind {
                                if tid == id {
                                    return Some((name.clone(), input.clone()));
                                }
                            }
                            None
                        });
                        if let Some((name, input)) = item_data {
                            let path = input["file_path"].as_str().or_else(|| input["notebook_path"].as_str()).unwrap_or_default().to_string();
                            if let Some((orig, prop)) = snapshot {
                                (path, orig, prop)
                            } else if let Some(d) = diff::applied_diff(s.workspace.as_deref(), &name, &input) {
                                (d.file_path, d.original, d.proposed)
                            } else if let Some(d) = diff::prepare_diff(s.workspace.as_deref(), &name, &input) {
                                (d.file_path, d.original, d.proposed)
                            } else {
                                (path, String::new(), String::new())
                            }
                        } else {
                            (String::new(), String::new(), String::new())
                        }
                    };
                    if !path.is_empty() {
                        let file_name = std::path::Path::new(&path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(&path);
                        korupsi_plugin_sdk::editor::request_tagged(
                            &format!("view-diff:{id}"),
                            "editor/showDiff",
                            serde_json::json!({
                                "path": path,
                                "original": original,
                                "proposed": proposed,
                                "title": format!("Diff: {file_name}"),
                                "apply": false,
                                "readOnly": true
                            }),
                        );
                    }
                    ui.skip_render();
                }
                "ask-dismiss" => self.answer(id, Decision::Denied, ASK_DISMISSED_MESSAGE),
                _ => ui.skip_render(),
            }
    }
}
