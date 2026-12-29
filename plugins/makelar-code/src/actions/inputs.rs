use crate::*;

impl ClaudePanel {
    /// Pasted keys, images, projects and the provider pickers. True when `action` was one of these.
    pub(crate) fn input_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "keys_pasted" => {
                let keys: Vec<(String, String)> = values
                    .get("pasted_keys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|k| Some((k["name"].as_str()?.to_owned(), k["value"].as_str()?.to_owned())))
                    .collect();
                let rest = value(values, "pasted_rest").to_owned();
                let mut draft = value(values, "input").to_owned();
                if !rest.is_empty() {
                    draft = crate::voice::append_to_draft(&draft, &rest);
                }
                // An agent asking for a secret: one key fills its hidden field.
                let asking = {
                    let s = lock(&self.state);
                    s.items.iter().rev().find_map(|i| match &i.kind {
                        ItemKind::Permission { request_id, tool_name, decision: state::Decision::Pending, .. }
                            if tool_name == agent_runtime::event::SECRET_TOOL || *tool_name == claude_secret_tool() =>
                        {
                            Some(request_id.clone())
                        }
                        _ => None,
                    })
                };
                match (asking, keys.as_slice()) {
                    (Some(id), [(_, key)]) if value(values, &view::secret_field(&id)).is_empty() => {
                        ui.set_value(&view::secret_field(&id), key.clone());
                    }
                    _ => lock(&self.state).pasted_keys.extend(keys),
                }
                ui.set_value("input", draft);
            }
            _ if action.starts_with("key_") => {
                let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
                let n: Option<usize> = arg.parse().ok();
                let mut draft = value(values, "input").to_owned();
                let mut s = lock(&self.state);
                match verb {
                    "key_remove" => {
                        if let Some(n) = n.filter(|n| *n < s.pasted_keys.len()) {
                            s.pasted_keys.remove(n);
                        }
                    }
                    "key_rename" => {
                        let name = value(values, &format!("key_name_{arg}")).trim().to_owned();
                        if let (Some(k), false) = (n.and_then(|n| s.pasted_keys.get_mut(n)), name.is_empty()) {
                            k.0 = name;
                        }
                    }
                    "key_raw" => {
                        let lines: Vec<String> = s.pasted_keys.drain(..).map(|(k, v)| format!("{k}={v}")).collect();
                        draft = crate::voice::append_to_draft(&draft, &lines.join("\n"));
                    }
                    "key_secure" | "key_secure_all" => {
                        let picked: Vec<(String, String)> = match n {
                            Some(n) if n < s.pasted_keys.len() => vec![s.pasted_keys.remove(n)],
                            _ if verb == "key_secure_all" => s.pasted_keys.drain(..).collect(),
                            _ => Vec::new(),
                        };
                        for (name, secret) in picked {
                            match agent_runtime::openai_compat::store_secret(&name, &secret) {
                                Ok(path) => {
                                    let line = format!("{name} is in {} (only you can read it; use \"$(cat {})\" and never print it).", path.display(), path.display());
                                    draft = crate::voice::append_to_draft(&draft, &line);
                                }
                                Err(e) => {
                                    s.push(ItemKind::Notice { text: format!("Couldn't secure {name}: {e}"), is_error: true });
                                }
                            }
                        }
                    }
                    _ => {
                        ui.skip_render();
                        return true;
                    }
                }
                drop(s);
                ui.set_value("input", draft);
            }
            // + ▸ Shrink Large Images.
            "toggle_resize_images" => {
                let on = !lock(&self.state).ui.resize_images;
                let ws = lock(&self.state).workspace.clone();
                match settings::write_makelar_key(ws.as_deref(), "resizeImages", &serde_json::json!(on)) {
                    Ok(_) => {
                        crate::image::set_resize(on);
                        for conv in self.tabs.all() {
                            lock(&conv.state).ui.resize_images = on;
                        }
                    }
                    Err(e) => {
                        lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                    }
                }
            }
            // Mark as Read / Unread: the chat on screen.
            "toggle_unread" => self.toggle_unread(None),
            // Vibe ▸ Clone Repository…: cloned in the
            // background, then added to the sidebar as a project.
            "project_clone" => {
                let url = value(values, "clone_url").trim().to_owned();
                let parent = value(values, "clone_parent").trim().to_owned();
                let dest = scm::clone_destination(&url, Path::new(&parent));
                let notice = |text: String, is_error: bool| ItemKind::Notice { text, is_error };
                let Some(dest) = dest.filter(|_| !parent.is_empty()) else {
                    lock(&self.state).push(notice("That doesn't look like a repository address.".into(), true));
                    return true;
                };
                if dest.exists() {
                    lock(&self.state).push(notice(format!("{} already exists. Add it with Add Project Folder… instead.", dest.display()), true));
                    return true;
                }
                lock(&self.state).push(notice(format!("Cloning {url} into {}…", dest.display()), false));
                let (state, tabs, renderer) = (self.state.clone(), self.tabs.clone(), self.renderer.clone());
                let data_dir = lock(&self.state).data_dir.clone();
                std::thread::spawn(move || {
                    let (text, is_error) = match scm::clone_repo(&url, &dest) {
                        Ok(_) => {
                            if let Some(dir) = data_dir.as_deref().map(Path::new) {
                                let mut p = projects::Projects::load(dir);
                                p.add_folder(&dest.to_string_lossy());
                                p.save(dir);
                            }
                            refresh_sessions(&state, &tabs);
                            (format!("Cloned into {}. It's in the sidebar as a project.", dest.display()), false)
                        }
                        Err(e) => (format!("Couldn't clone {url}: {e}"), true),
                    };
                    lock(&state).push(ItemKind::Notice { text, is_error });
                    renderer.mark(Change::Full);
                });
            }
            "diagnostics_close" => lock(&self.state).diagnostics = None,
            "toggle_history" => {
                let mut s = lock(&self.state);
                s.history_open = !s.history_open;
                s.welcome_open = false;
                s.settings_open = false;
                s.usage_open = false;
                s.agent_map_open = false;
                if s.history_open {
                    if let Some(ws) = s.workspace.as_deref() {
                        s.sessions = history::list_sessions(std::path::Path::new(ws));
                    }
                }
            }
            "history_search" => {
                let query = value(values, "history_input");
                lock(&self.state).history_query = query.to_string();
            }
            "attach_image" => {
                let mut added_from_values = false;
                if let Some(val) = values.get("path") {
                    if let Some(p) = val.as_str() {
                        if !p.is_empty() {
                            let mut s = lock(&self.state);
                            if !s.pending_images.contains(&p.to_string()) {
                                s.pending_images.push(p.to_string());
                                added_from_values = true;
                            }
                        }
                    }
                }
                if let Some(val) = values.get("paths") {
                    if let Some(arr) = val.as_array() {
                        let mut s = lock(&self.state);
                        for item in arr {
                            if let Some(p) = item.as_str() {
                                if !p.is_empty() && !s.pending_images.contains(&p.to_string()) {
                                    s.pending_images.push(p.to_string());
                                    added_from_values = true;
                                }
                            }
                        }
                    }
                }
                if !added_from_values {
                    let (state, renderer) = (self.state.clone(), self.renderer.clone());
                    korupsi_plugin_sdk::editor::request_with(
                        "editor/chooseFiles",
                        serde_json::json!({ "prompt": "Attach Image", "multiple": true, "images": true }),
                        move |res| {
                            let Ok(val) = res else { return };
                            if let Some(paths) = val["paths"].as_array() {
                                let mut s = lock(&state);
                                let mut added = false;
                                for p in paths {
                                    if let Some(p_str) = p.as_str() {
                                        if !p_str.is_empty() && !s.pending_images.contains(&p_str.to_string()) {
                                            s.pending_images.push(p_str.to_string());
                                            added = true;
                                        }
                                    }
                                }
                                if added {
                                    renderer.mark(Change::Full);
                                }
                            }
                        },
                    );
                }
            }
            "settings_provider" => {
                let provider = value(values, "settings_provider").to_string();
                let usage = provider == "antigravity" && lock(&self.state).agy_usage.is_none();
                lock(&self.state).settings_provider = provider;
                if usage {
                    self.refresh_agy_usage();
                }
            }
            // Settings ▸ General ▸ At a Usage Limit: an engine id, or "off".
            "failover_engine" => {
                let picked = value(values, "failover_engine");
                if picked == "off" || EngineKind::from_id(picked).is_some() {
                    self.save_choice(|c| c.failover = Some(picked.to_string()));
                }
            }
            // Settings ▸ General ▸ Suggest a Fresh Start: a percent, or 0 for never.
            "context_tip_at" => {
                if let Ok(percent) = value(values, "context_tip_at").parse::<u8>() {
                    self.save_choice(|c| c.context_tip = Some(percent.min(100)));
                }
            }
            // Settings ▸ General ▸ Worktrees: for worktrees made from now on.
            "worktree_location" | "worktree_prefix" => {
                let key = if action == "worktree_location" { "worktree.location" } else { "worktree.branchPrefix" };
                let picked = value(values, action).trim().to_string();
                let ws = lock(&self.state).workspace.clone();
                if let Err(e) = settings::write_makelar_key(ws.as_deref(), key, &serde_json::json!(picked)) {
                    lock(&self.state).settings_message = Some((e, true));
                }
            }
            _ => return false,
        }
        true
    }
}
