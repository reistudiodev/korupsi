use crate::*;

impl ClaudePanel {
    /// Engine settings: Antigravity, Makelar connections and the engine pickers. True when `action` was one of these.
    pub(crate) fn engine_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "agy_window" => {
                if let Ok(tokens) = value(values, "agy_window").parse::<u64>() {
                    self.save_choice(|c| c.antigravity_window = Some(tokens).filter(|t| *t > 0));
                }
            }
            "settings_pane" => {
                lock(&self.state).settings_pane = value(values, "settings_pane").to_string();
                // MCP status and rules come from the session: read them when shown.
                if matches!(value(values, "settings_pane"), "mcp" | "permissions") {
                    self.refresh_live_config();
                }
            }
            // The welcome's picker: this conversation, and the next ones.
            "engine_pick" => {
                if let Some(kind) = EngineKind::from_id(value(values, "engine_choice")) {
                    self.choose_engine(kind, ui);
                }
            }
            // Settings ▸ New conversations use: only the next ones.
            "engine_default" => {
                if let Some(kind) = EngineKind::from_id(value(values, "engine_default")) {
                    self.save_choice(|c| c.engine = Some(kind));
                }
            }
            "mk_conn_save" => {
                let form = engine::makelar_setup::ConnectionForm {
                    name: value(values, "mk_name").to_string(),
                    api_type: value(values, "mk_api_type").to_string(),
                    base_url: value(values, "mk_base_url").to_string(),
                    model: value(values, "mk_model").to_string(),
                    api_key: value(values, "mk_api_key").to_string(),
                };
                self.change_makelar(ui, |s| {
                    engine::makelar_setup::save_connection(s, &form, agent_backends::keychain::set).map(|name| format!("Saved {name}. Makelar uses it from the next message."))
                });
            }
            // An empty form, for another connection.
            "mk_conn_new" => {
                for id in ["mk_name", "mk_base_url", "mk_model", "mk_api_key"] {
                    ui.set_value(id, "");
                }
                ui.set_value("mk_api_type", "openai");
                lock(&self.state).settings_message = None;
            }
            "mk_approval" => {
                let approval = value(values, "mk_approval").to_string();
                self.change_makelar(ui, |s| {
                    if !agent_backends::settings::APPROVAL.iter().any(|(id, _)| *id == approval) {
                        return Err(format!("Unknown approval mode {approval}."));
                    }
                    s.approval = approval;
                    Ok("Saved. Applies from the next message.".into())
                });
            }
            "mk_thinking" => {
                let thinking = value(values, "mk_thinking").to_string();
                self.change_makelar(ui, |s| {
                    if !agent_backends::settings::THINKING.contains(&thinking.as_str()) {
                        return Err(format!("Unknown thinking level {thinking}."));
                    }
                    s.thinking = thinking;
                    Ok("Saved. Applies from the next message.".into())
                });
            }
            "mk_ask_user" => {
                let on = values.get("mk_ask_user").and_then(Value::as_bool).unwrap_or(true);
                self.change_makelar(ui, |s| {
                    s.ask_user = on;
                    Ok("Saved. Applies from the next message.".into())
                });
            }
            "agy_agent_mode" => {
                let mode = value(values, "agy_agent_mode").trim().to_string();
                if antigravity::settings::AGENT_MODES.iter().any(|(id, _)| *id == mode) {
                    self.change_agy(|s| s.agent_mode = mode);
                }
            }
            "agy_tool_permission" => {
                let permission = value(values, "agy_tool_permission").trim().to_string();
                if antigravity::settings::TOOL_PERMISSIONS.iter().any(|(id, _)| *id == permission) {
                    self.change_agy(|s| s.tool_permission = permission);
                }
            }
            "agy_queued" => {
                let queued = value(values, "agy_queued").trim().to_string();
                if antigravity::settings::QUEUED_MESSAGES.iter().any(|(id, _)| *id == queued) {
                    self.change_agy(|s| s.queued_messages = queued);
                }
            }
            "agy_planner" | "agy_executor" => {
                let model = value(values, action).trim().to_string();
                if lock(&self.state).agy_orchestrator_roles().iter().any(|(id, _)| *id == model) {
                    let planner = action == "agy_planner";
                    self.change_agy(|s| *if planner { &mut s.orchestrator_planner } else { &mut s.orchestrator_executor } = model);
                }
            }
            "agy_skills_refresh" => self.refresh_engine_info(),
            "agy_artifact_review" => {
                let review = value(values, "agy_artifact_review").trim().to_string();
                if antigravity::settings::ARTIFACT_REVIEW.iter().any(|(id, _)| *id == review) {
                    self.change_agy(|s| s.artifact_review = review);
                }
            }
            "agy_non_workspace" => {
                let on = values.get("agy_non_workspace").and_then(Value::as_bool).unwrap_or(false);
                self.change_agy(|s| s.non_workspace_access = on);
            }
            "agy_sandbox" => {
                let on = values.get("agy_sandbox").and_then(Value::as_bool).unwrap_or(false);
                self.change_agy(|s| s.terminal_sandbox = on);
            }
            "agy_show_thinking" => {
                let on = values.get("agy_show_thinking").and_then(Value::as_bool).unwrap_or(false);
                self.change_agy(|s| s.show_thinking = on);
            }
            "agy_credits" => {
                let on = values.get("agy_credits").and_then(Value::as_bool).unwrap_or(false);
                self.change_agy(|s| s.enable_credit_overages = on);
            }
            "agy_usage_refresh" => self.refresh_agy_usage(),
            "agy_key_save" => {
                let outcome = engine::agy_key::set(value(values, "agy_key"));
                ui.set_value("agy_key", "");
                self.agy_key_changed(outcome.map(|()| "Saved. Antigravity runs on the Gemini API key from the next message.".to_string()));
            }
            "agy_key_remove" => {
                engine::agy_key::delete();
                self.agy_key_changed(Ok("Removed. Antigravity uses the Google sign-in again.".to_string()));
            }
            "agy_gcp" => {
                let project = value(values, "agy_gcp").trim().to_string();
                self.change_agy(|s| s.gcp_project_id = project);
            }
            "agy_sign_out" => self.agy_sign_out(),
            "agy_cancel_sign_in" => {
                if let Some(login) = lock(&self.agy_login).take() {
                    login.cancel();
                }
                for conv in self.tabs.all() {
                    lock(&conv.state).agy_sign_in_url = None;
                }
                lock(&self.state).settings_message = None;
            }
            "engine_refresh" => {
                lock(&self.state).settings_message = None;
                self.check_engines();
            }
            "agy_model" => {
                let model = value(values, "agy_model").trim().to_string();
                if !model.is_empty() {
                    self.save_choice(|c| c.antigravity_model = Some(model));
                    // The next message starts agy on it, continuing the conversation.
                    if lock(&self.state).engine == EngineKind::Antigravity && !lock(&self.state).running {
                        lock(&self.session).take();
                    }
                }
            }
            // The code Google's sign-in page shows, for agy.
            "agy_code" => {
                let code = value(values, "agy_code").trim().to_string();
                ui.set_value("agy_code", "");
                if !code.is_empty() {
                    if let Some(login) = lock(&self.agy_login).as_ref() {
                        let _ = login.send_code(&code);
                    } else if let Some(engine) = lock(&self.session).as_ref() {
                        let _ = engine.send(&Op::Control { request_id: "agy-code".into(), request: serde_json::json!({ "subtype": "auth_code", "code": code }) });
                    }
                }
            }
            "retry" => {
                let ws = lock(&self.state).workspace.clone();
                let loaded = ClaudeSettings::load(ws.as_deref());
                lock(&self.state).apply_settings(&loaded);
                *lock(&self.settings) = loaded;
                self.locate_in_background();
            }
            _ => return false,
        }
        true
    }
}
