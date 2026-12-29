use crate::*;

impl ClaudePanel {
    /// Settings files, usage, the code graph, sign-in, MCP and rules. True when `action` was one of these.
    pub(crate) fn settings_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "open_settings_json" => {
                let ws = lock(&self.state).workspace.clone();
                if let Some(ws) = ws {
                    let ws_path = Path::new(&ws);
                    let korupsi_dir = ws_path.join(".korupsi");
                    let settings_file = korupsi_dir.join("settings.json");
                    let vscode_file = ws_path.join(".vscode/settings.json");
                    if settings_file.exists() {
                        korupsi_plugin_sdk::editor::open_file(&settings_file.to_string_lossy(), None);
                    } else if vscode_file.exists() {
                        korupsi_plugin_sdk::editor::open_file(&vscode_file.to_string_lossy(), None);
                    } else {
                        let _ = fs::create_dir_all(&korupsi_dir);
                        let _ = fs::write(&settings_file, "{\n}\n");
                        korupsi_plugin_sdk::editor::open_file(&settings_file.to_string_lossy(), None);
                    }
                } else {
                    self.open_user_settings_json();
                }
            }
            "open_user_settings_json" => {
                self.open_user_settings_json();
            }
            // The API model's menu ▸ Edit Connections: Settings ▸ Makelar,
            // where the connections are (this tab keeps its engine).
            "api_connections" => {
                self.reload_settings();
                let mut s = lock(&self.state);
                s.settings_open = true;
                s.settings_provider = "makelar".into();
                s.history_open = false;
                s.usage_open = false;
                s.agent_map_open = false;
            }
            "toggle_settings" | "open_host_settings" => {
                self.reload_settings();
                let opening = {
                    let mut s = lock(&self.state);
                    s.settings_open = !s.settings_open;
                    s.history_open = false;
                    s.usage_open = false;
                    s.agent_map_open = false;
                    s.settings_open
                };
                if opening {
                    self.load_settings_data();
                }
            }
            // The host's own Settings page (Vibe): what the screen shows,
            // published as `_settings` while it's open.
            "settings_open" => {
                host_settings::set_shown(true, false);
                // Publish immediately with the active tab's current state so the
                // host never sits on a stale engine snapshot while disk, keychain
                // or session checks run below.
                render::publish_values(host_settings::values(&lock(&self.state)), true);
                self.reload_settings();
                self.load_settings_data();
                if lock(&self.state).agy_usage.is_none() {
                    self.refresh_agy_usage();
                }
                // Publish again with the refreshed disk/keychain/engine data.
                render::publish_values(host_settings::values(&lock(&self.state)), true);
            }
            "settings_close" => host_settings::set_shown(false, false),
            "sheet_close" => host_sheets::close(),
            "rewind_cancel" => lock(&self.state).rewind_offer = None,
            // One of its Customize categories: `_customize` too.
            "customize_load" => {
                host_settings::show_customize();
                render::publish_values(host_settings::values(&lock(&self.state)), true);
                self.refresh_customize();
                render::publish_values(host_settings::values(&lock(&self.state)), true);
            }
            "toggle_usage" | "usage" | "open_host_usage" => {
                let mut s = lock(&self.state);
                s.usage_open = !s.usage_open;
                s.settings_open = false;
                s.history_open = false;
                s.agent_map_open = false;
                let opening = s.usage_open;
                drop(s);
                if opening {
                    self.refresh_usage_in_background(true, false);
                    self.refresh_engine_limits(false);
                    if lock(&self.state).session_id.is_some() {
                        self.ask_session(Control::Context, serde_json::json!({ "subtype": "get_context_usage" }));
                    }
                }
            }
            "refresh_usage" => {
                self.refresh_usage_in_background(true, true);
                self.refresh_engine_limits(true);
            }
            "build_graph" => {
                let ws = lock(&self.state).workspace.clone();
                if let Some(ws_path) = ws {
                    let mut s = lock(&self.state);
                    s.graph_building = true;
                    s.push(ItemKind::Notice {
                        text: "Building Code Review Graph in the background…".to_string(),
                        is_error: false,
                    });
                    drop(s);
                    self.renderer.mark(Change::Full);

                    let (state, renderer, install) = (self.state.clone(), self.renderer.clone(), self.install.clone());
                    std::thread::spawn(move || {
                        let path = Path::new(&ws_path);
                        let res = graph::build(path, "claude-code");
                        let inst = lock(&install).clone();
                        let _ = graph::ensure_claude_mcp_registered(inst.as_ref(), path);
                        let mut s = lock(&state);
                        s.graph_building = false;
                        s.graph_status = graph::check_status(path);
                        s.mcp_servers = mcp::list_servers(Some(path));
                        match res {
                            Ok(stats) => {
                                s.push(ItemKind::Notice {
                                    text: format!("Code Review Graph built successfully! ({stats})"),
                                    is_error: false,
                                });
                            }
                            Err(e) => {
                                s.push(ItemKind::Notice {
                                    text: format!("Code Review Graph build failed: {e}"),
                                    is_error: true,
                                });
                            }
                        }
                        renderer.mark(Change::Full);
                    });
                }
            }
            "update_graph" => {
                let ws = lock(&self.state).workspace.clone();
                if let Some(ws_path) = ws {
                    let mut s = lock(&self.state);
                    s.graph_building = true;
                    s.push(ItemKind::Notice {
                        text: "Updating Code Review Graph…".to_string(),
                        is_error: false,
                    });
                    drop(s);
                    self.renderer.mark(Change::Full);

                    let (state, renderer) = (self.state.clone(), self.renderer.clone());
                    std::thread::spawn(move || {
                        let path = Path::new(&ws_path);
                        let res = graph::update(path);
                        let mut s = lock(&state);
                        s.graph_building = false;
                        s.graph_status = graph::check_status(path);
                        match res {
                            Ok(stats) => {
                                s.push(ItemKind::Notice {
                                    text: format!("Code Review Graph updated successfully! ({stats})"),
                                    is_error: false,
                                });
                            }
                            Err(e) => {
                                s.push(ItemKind::Notice {
                                    text: format!("Code Review Graph update failed: {e}"),
                                    is_error: true,
                                });
                            }
                        }
                        renderer.mark(Change::Full);
                    });
                }
            }
            "register_graph_mcp" => {
                let ws = lock(&self.state).workspace.clone();
                let inst = lock(&self.install).clone();
                if let Some(ws_path) = ws {
                    let path = Path::new(&ws_path);
                    let res = graph::register(path, "claude-code");
                    let _ = graph::ensure_claude_mcp_registered(inst.as_ref(), path);
                    let mut s = lock(&self.state);
                    s.mcp_servers = mcp::list_servers(Some(path));
                    match res {
                        Ok(msg) => {
                            s.push(ItemKind::Notice { text: msg, is_error: false });
                        }
                        Err(e) => {
                            s.push(ItemKind::Notice { text: e, is_error: true });
                        }
                    }
                    self.renderer.mark(Change::Full);
                }
            }
            "toggle_agent_map" => {
                let mut s = lock(&self.state);
                s.agent_map_open = !s.agent_map_open;
                s.history_open = false;
                s.settings_open = false;
                s.usage_open = false;
            }
            "close_agent_map" => {
                let mut s = lock(&self.state);
                s.agent_map_open = false;
                s.selected_agent_id = None;
            }
            "deselect_agent" => {
                lock(&self.state).selected_agent_id = None;
            }
            "auth_logout" => {
                let install = lock(&self.install).clone();
                match claude::logout(install.as_ref()) {
                    Ok(_) => {
                        let mut s = lock(&self.state);
                        s.auth_status = claude::check_auth_status(install.as_ref());
                        s.push(ItemKind::Notice {
                            text: "Successfully logged out of Anthropic account.".into(),
                            is_error: false,
                        });
                    }
                    Err(e) => {
                        lock(&self.state).push(ItemKind::Notice {
                            text: format!("Logout failed: {e}"),
                            is_error: true,
                        });
                    }
                }
            }
            // Signing in is Claude Code's own `claude auth login`, in Terminal:
            // Anthropic's terms keep the sign-in in its own flow, so the panel
            // neither starts it in the session nor takes its code.
            "auth_login_claudeai" => {
                let install = lock(&self.install).clone();
                let _ = claude::trigger_login(install.as_ref(), false);
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(4));
                    let mut s = lock(&state);
                    s.auth_status = claude::check_auth_status(install.as_ref());
                    renderer.mark(Change::Full);
                });
            }
            "auth_login_console" => {
                let install = lock(&self.install).clone();
                let _ = claude::trigger_login(install.as_ref(), true);
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(4));
                    let mut s = lock(&state);
                    s.auth_status = claude::check_auth_status(install.as_ref());
                    renderer.mark(Change::Full);
                });
            }
            "refresh_auth" => {
                let install = lock(&self.install).clone();
                let status = claude::check_auth_status(install.as_ref());
                let mut s = lock(&self.state);
                s.auth_status = status.clone();
                let msg = format!("Auth status updated: {}", status.display_identity());
                s.push(ItemKind::Notice { text: msg, is_error: false });
            }
            "add_mcp" => {
                let name = value(values, "mcp_name").trim().to_string();
                let transport = lock(&self.state).mcp_transport.clone();
                let scope = match value(values, "mcp_scope") {
                    "" => "local",
                    other => other,
                };
                let (ws, data_dir) = {
                    let s = lock(&self.state);
                    (s.workspace.clone(), s.data_dir.clone())
                };
                let install = lock(&self.install).clone();
                let bin = install.as_ref().map(|i| i.binary.as_path());
                let ws_path = ws.as_deref().map(Path::new);
                let result = if transport == "stdio" {
                    let cmd = value(values, "mcp_cmd").trim().to_string();
                    let args = mcp::parse_shell_args(value(values, "mcp_args"));
                    mcp::add_server(bin, ws_path, &name, &cmd, &args, scope)
                } else {
                    let headers = mcp::parse_headers(value(values, "mcp_headers"));
                    mcp::add_remote_server_with_vault(
                        bin,
                        ws_path,
                        data_dir.as_deref().map(Path::new),
                        &mcp::RemoteServer { name: &name, transport: &transport, url: value(values, "mcp_url"), headers: &headers, scope },
                    )
                };
                match result {
                    Ok(()) => {
                        for field in ["mcp_name", "mcp_cmd", "mcp_args", "mcp_url", "mcp_headers"] {
                            ui.set_value(field, "");
                        }
                        self.mcp_config_changed(format!("Added {name}."));
                    }
                    Err(e) => lock(&self.state).mcp_message = Some((format!("Couldn't add {name}: {e}"), true)),
                }
            }
            "mcp_transport" => {
                let transport = match value(values, "mcp_transport") {
                    t @ ("http" | "sse") => t,
                    _ => "stdio",
                };
                lock(&self.state).mcp_transport = transport.to_string();
            }
            "mcp_refresh" => {
                if lock(&self.state).engine == EngineKind::Claude {
                    self.refresh_live_config();
                } else {
                    let ws = lock(&self.state).workspace.clone();
                    lock(&self.state).mcp_servers = mcp::list_servers(ws.as_deref().map(Path::new));
                }
            }
            "rules_refresh" => self.refresh_live_config(),
            "mcp_import_agents" => {
                if let Some(home) = korupsi_plugin_sdk::home_dir() {
                    let found = mcp::import_from_agent_configs(&home);
                    let mut s = lock(&self.state);
                    let mut added = 0usize;
                    for srv in found {
                        if !s.mcp_servers.iter().any(|m| m.name == srv.name) {
                            s.mcp_servers.push(srv);
                            added += 1;
                        }
                    }
                    s.push(ItemKind::Notice {
                        text: if added == 0 {
                            "No new MCP servers found in Cursor, Codex, Grok, or Antigravity configs.".into()
                        } else {
                            format!("Imported {added} MCP server(s) from other local agent configs.")
                        },
                        is_error: false,
                    });
                }
            }
            "restart_session" => self.restart_session_now(),
            "allow_all_pending" | "deny_all_pending" => {
                let decision = if action == "allow_all_pending" { Decision::Allowed } else { Decision::Denied };
                let ids: Vec<String> = lock(&self.state)
                    .items
                    .iter()
                    .filter_map(|i| match &i.kind {
                        ItemKind::Permission { request_id, tool_name, decision: Decision::Pending, .. }
                            if tool_name != "ExitPlanMode"
                                && tool_name != crate::agent::event::ASK_TOOL
                                && tool_name != agent_runtime::event::SECRET_TOOL
                                && *tool_name != crate::claude_secret_tool() =>
                        {
                            Some(request_id.clone())
                        }
                        _ => None,
                    })
                    .collect();
                for req_id in ids {
                    self.answer(&req_id, decision.clone(), DENIED_MESSAGE);
                }
            }
            "rule_add" => {
                let typed = value(values, "rule_text").to_string();
                let behavior = match value(values, "rule_behavior") {
                    "" => "allow",
                    other => other,
                };
                let destination = match value(values, "rule_destination") {
                    "" => "localSettings",
                    other => other,
                };
                let request = permissions::add_request(&permissions::split_rules(&typed), behavior, destination);
                if request.is_ok() {
                    ui.set_value("rule_text", "");
                }
                self.edit_rules(request, Some(typed));
            }
            _ => return false,
        }
        true
    }
}
