use crate::*;

impl ClaudePanel {
    /// History, the transcript, customizing, plugins and skills. True when `action` was one of these.
    pub(crate) fn history_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "history_filter" => {
                let filter = value(values, "history_filter").to_string();
                let cloud = filter == "cloud";
                lock(&self.state).history_filter = filter;
                if cloud {
                    self.load_remote_sessions();
                }
            }
            "group_new_cancel" => lock(&self.state).history_grouping = None,
            "goal_pause" => self.goal_command(Ok(goal::Command::Pause), ui),
            "goal_resume" => self.goal_command(Ok(goal::Command::Resume), ui),
            "goal_clear" => self.goal_command(Ok(goal::Command::Clear), ui),
            "toggle_focus_view" => {
                let mut s = lock(&self.state);
                s.focus_view = !s.focus_view;
            }
            // Transcript ▸ Normal / Verbose / Hide Successful / Focus.
            "transcript:normal" | "transcript:verbose" | "transcript:quiet" | "transcript:focus" => {
                let mut s = lock(&self.state);
                s.focus_view = action == "transcript:focus";
                s.transcript = match action {
                    "transcript:verbose" => crate::state::TRANSCRIPT_VERBOSE,
                    "transcript:quiet" => crate::state::TRANSCRIPT_QUIET,
                    _ => crate::state::TRANSCRIPT_NORMAL,
                };
            }
            // ⌃O: Normal → Verbose → Hide Successful → Focus → Normal.
            "transcript:cycle" => {
                let mut s = lock(&self.state);
                let (focus, transcript) = crate::state::next_transcript_mode(s.focus_view, s.transcript);
                s.focus_view = focus;
                s.transcript = transcript;
            }
            "toggle_tasks" => {
                let mut s = lock(&self.state);
                s.tasks_open = !s.tasks_open;
                s.settings_open = false;
                s.history_open = false;
                s.usage_open = false;
                s.agent_map_open = false;
                s.customize_open = false;
            }
            "rename_cancel" => lock(&self.state).renaming = false,
            // Regenerate Title.
            "title_regenerate" => {
                let shared = self.shared();
                std::thread::spawn(move || shared.generate_title(false));
            }
            "rename_save" => {
                let title = value(values, "rename_title").trim().to_string();
                self.rename_current(&title);
            }
            "history_rename_cancel" => lock(&self.state).history_renaming = None,
            "export" => {
                // Mid-turn, Claude Code answers with an empty transcript.
                if lock(&self.state).running {
                    let mut s = lock(&self.state);
                    let who = s.engine.agent_name();
                    s.push(ItemKind::Notice { text: format!("Export when {who} has finished this turn."), is_error: false });
                } else if lock(&self.install).is_some() {
                    let msg = lock(&self.state).control(Control::Export, serde_json::json!({ "subtype": "export_conversation" }));
                    lock(&self.state).outbox.push(msg);
                    self.flush(true);
                }
            }
            "toggle_tree" => {
                let mut s = lock(&self.state);
                s.tree_open = !s.tree_open;
                if s.tree_open {
                    s.swarm_open = false;
                    s.customize_open = false;
                    s.settings_open = false;
                    s.history_open = false;
                    s.usage_open = false;
                }
            }
            "daemon_service_install" => self.handle_daemon_command("install"),
            "daemon_service_uninstall" => self.handle_daemon_command("uninstall"),
            "daemon_status" => self.handle_daemon_command("status"),
            "share_transcript_html" => self.handle_share_command("html"),
            "toggle_swarm" => {
                let mut s = lock(&self.state);
                s.swarm_open = !s.swarm_open;
                if s.swarm_open {
                    s.customize_open = false;
                    s.settings_open = false;
                    s.history_open = false;
                    s.usage_open = false;
                }
            }
            "toggle_customize" | "open_host_customize" => {
                let opening = {
                    let mut s = lock(&self.state);
                    s.customize_open = !s.customize_open;
                    s.settings_open = false;
                    s.history_open = false;
                    s.usage_open = false;
                    s.agent_map_open = false;
                    s.customize_open
                };
                if opening {
                    self.refresh_customize();
                }
            }
            "customize_refresh" => self.refresh_customize(),
            "customize_section" => {
                let section = value(values, "customize_section");
                if customize::SECTIONS.iter().any(|(id, _)| *id == section)
                    || customize_view::UNIFIED_SECTIONS.iter().any(|(id, _)| *id == section)
                {
                    lock(&self.state).customize_section = section.to_string();
                }
            }
            "plugin_query" => lock(&self.state).plugin_query = value(values, "plugin_query").to_string(),
            "skill_query" => lock(&self.state).skill_query = value(values, "skill_query").to_string(),
            "hook_event" => lock(&self.state).hook_event = value(values, "hook_event").to_string(),
            "hook_add" => {
                let event = match value(values, "hook_event") {
                    "" => lock(&self.state).hooks.as_ref().and_then(|h| h.events.first().map(|e| e.0.clone())).unwrap_or_default(),
                    e => e.to_string(),
                };
                let source = match value(values, "hook_source") {
                    "" => "localSettings",
                    other => other,
                };
                let input = customize::add_hook_request(source, &event, value(values, "hook_matcher"), value(values, "hook_command"));
                if input.is_ok() {
                    ui.set_value("hook_command", "");
                    ui.set_value("hook_matcher", "");
                }
                self.run_customize_edit("edit-hook", input, Control::Hooks, "get_hooks_listing");
            }
            "memory_auto" => {
                let on = lock(&self.state).memory.as_ref().and_then(|m| m.auto_memory).map(|(on, _)| on);
                if let Some(on) = on {
                    let input = Ok(serde_json::json!({ "autoMemoryEnabled": !on }));
                    self.run_customize_edit("edit-memory-settings", input, Control::Memory, "get_memory_dialog");
                }
            }
            "agent_add" => {
                let ws = lock(&self.state).workspace.clone();
                let user = value(values, "agent_scope") == "user";
                match customize::create_agent(ws.as_deref().map(Path::new), value(values, "agent_name"), value(values, "agent_description"), user) {
                    Ok(path) => {
                        ui.set_value("agent_name", "");
                        ui.set_value("agent_description", "");
                        self.open_path(&path.to_string_lossy());
                        // Claude Code reads agents when it starts.
                        lock(&self.state).restart_needed = true;
                        lock(&self.state).customize_message = Some((format!("Created {}. Describe the agent there; Claude can use it from your next message.", path.display()), false));
                        self.refresh_customize();
                    }
                    Err(e) => lock(&self.state).customize_message = Some((e, true)),
                }
            }
            "style_add" => {
                let (ws, user_dir) = {
                    let s = lock(&self.state);
                    (s.workspace.clone(), s.styles.as_ref().and_then(|st| st.user_dir.clone()))
                };
                let user = value(values, "style_scope") == "user";
                match customize::create_style(ws.as_deref().map(Path::new), user_dir.as_deref(), value(values, "style_name"), value(values, "style_description"), user) {
                    Ok(path) => {
                        ui.set_value("style_name", "");
                        ui.set_value("style_description", "");
                        self.open_path(&path.to_string_lossy());
                        {
                            let mut s = lock(&self.state);
                            let reload = s.control(Control::Ignore, serde_json::json!({ "subtype": "reload_output_styles" }));
                            let list = s.control(Control::Initialize, serde_json::json!({ "subtype": "initialize" }));
                            s.outbox.extend([reload, list]);
                            s.customize_pending += 1;
                            s.customize_message = Some((format!("Created {}. Write the style there, then choose it here.", path.display()), false));
                        }
                        self.flush(true);
                    }
                    Err(e) => lock(&self.state).customize_message = Some((e, true)),
                }
            }
            "market_add" => {
                let source = value(values, "market_source").trim().to_string();
                if !source.is_empty() {
                    ui.set_value("market_source", "");
                    self.run_plugin_cli(Ok(vec!["plugin".into(), "marketplace".into(), "add".into(), source.clone()]), format!("Added the {source} marketplace."));
                }
            }
            "market_update" => self.run_plugin_cli(
                Ok(["plugin", "marketplace", "update"].map(String::from).to_vec()),
                "Updated the marketplaces.".into(),
            ),
            // The editor reads the chat log, or couldn't (then the panel
            // sends the JSON window again); either way a full render follows.
            "chat_log_reader" => crate::chat_log::set_reader(true),
            "chat_log_failed" => crate::chat_log::set_reader(false),
            "chat_find_older" => {
                let query = value(values, "chat_find_query").to_owned();
                let found = lock(&self.state).chat_find_older(&query);
                if found {
                    self.renderer.mark(Change::Full);
                } else {
                    ui.skip_render();
                }
            }
            "chat_older" | "chat_newer" | "chat_latest" => {
                let mut s = lock(&self.state);
                let moved = match action {
                    "chat_older" => s.chat_older(),
                    "chat_newer" => s.chat_newer(),
                    _ => s.chat_end.take().is_some(),
                };
                if moved {
                    self.renderer.mark(Change::Full);
                }
                drop(s);
                ui.skip_render();
            }
            // The host lists the conversations itself (Vibe mode's sidebar).
            "sessions_refresh" => {
                let (tabs, _) = self.tabs.infos();
                let mut s = lock(&self.state);
                if let Some(ws) = s.workspace.clone() {
                    s.sessions = history::list_sessions(Path::new(&ws));
                }
                render::publish_values(view::host_values(&s, &tabs), true);
                drop(s);
                refresh_worktrees(&self.tabs, &self.renderer);
                ui.skip_render();
            }
            "diagnostics_open" => self.open_diagnostics(),
            // API keys pasted into the composer.
            _ => return false,
        }
        true
    }
}
