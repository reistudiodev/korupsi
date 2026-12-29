use crate::*;

impl ClaudePanel {
    /// Tabs, attachments, git, the sandbox and worktrees. True when `action` was one of these.
    pub(crate) fn workspace_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "new_tab" => {
                let tab = lock(&self.state).for_new_tab();
                self.open_tab(tab);
            }
            "fork" => {
                let forked = {
                    let s = lock(&self.state);
                    s.session_id.is_some().then(|| s.fork())
                };
                if let Some(forked) = forked {
                    self.open_tab(forked);
                    lock(&self.state).push(ItemKind::Notice {
                        text: "Forked: your next message continues in a copy. The original stays as it was in its own tab.".into(),
                        is_error: false,
                    });
                }
            }
            "rename" => lock(&self.state).renaming = true,
            "attach_files" => {
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                korupsi_plugin_sdk::editor::request_with(
                    "editor/chooseFiles",
                    serde_json::json!({ "prompt": "Attach", "multiple": true, "folders": true }),
                    move |reply| {
                        let Ok(val) = reply else { return };
                        let mut s = lock(&state);
                        for p in val["paths"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                            if !p.is_empty() && !s.pending_files.iter().any(|f| f == p) {
                                s.pending_files.push(p.to_string());
                            }
                        }
                        renderer.mark(Change::Full);
                    },
                );
            }
            "attach_file" => {
                let mut paths: Vec<String> = values.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default();
                if paths.is_empty() {
                    paths.push(value(values, "path").to_string());
                }
                // A handoff file dropped in continues that chat here.
                let (handoffs, files): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| p.ends_with(&format!(".{}", handoff::EXTENSION)));
                for file in &handoffs {
                    self.handoff_import(file, ui);
                }
                self.attach_paths(files.iter().map(String::as_str));
            }
            "review_all" => self.review_changes(None),
            "git_review_all" => {
                show_git_changes(&self.state, value(values, "commit_root").to_string(), None);
                ui.skip_render();
            }
            // The host's Changes tab came into view, or the app came back:
            // files may have changed outside the chat.
            "changes_refresh" => {
                refresh_changes(&self.state, &self.renderer);
                ui.skip_render();
            }
            // The Changes tab's commit box.
            "commit_generate" => self.generate_commit_message(value(values, "commit_root")),
            "commit_do" | "commit_push" => self.commit_all(value(values, "commit_root"), value(values, "commit_message").trim().to_string(), action == "commit_push"),
            "git_cancel" => {
                if let Some(cancel) = lock(&self.state).push_cancel.as_ref() {
                    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }

            "sandbox_fallback" => {
                let allow = lock(&self.state).sandbox.as_ref().map(|b| !b.unsandboxed_fallback);
                if let Some(allow) = allow {
                    self.run_settings_edit("edit-sandbox-settings", extras::sandbox_edit(None, Some(allow), None), Control::Sandbox, "get_sandbox_dialog");
                }
            }
            "sandbox_exclude" => {
                let cmd = value(values, "sandbox_command").to_string();
                ui.set_value("sandbox_command", "");
                self.run_settings_edit("edit-sandbox-settings", extras::sandbox_edit(None, None, Some(&cmd)), Control::Sandbox, "get_sandbox_dialog");
            }
            "chrome_default" => {
                let enable = lock(&self.state).chrome.as_ref().map(|c| !c.enabled_by_default);
                if let Some(enable) = enable {
                    self.run_settings_edit("edit-chrome-settings", Ok(serde_json::json!({ "enabledByDefault": enable })), Control::Chrome, "get_chrome_dialog");
                }
            }
            // One effort level up or down, as the picker would;
            // the model chip shows the new level.
            "effort_step:up" | "effort_step:down" => {
                let step = lock(&self.state).effort_step(action.ends_with("up"));
                match step {
                    Some((next, _)) => self.on_action(&next, values, ui),
                    None => ui.skip_render(),
                }
            }
            "fast_mode" => {
                let on = lock(&self.state).fast_mode.as_ref().is_some_and(|(state, _)| state == "on");
                lock(&self.state).settings_message = None;
                self.ask_session(Control::Ignore, serde_json::json!({ "subtype": "apply_flag_settings", "settings": { "fastMode": !on } }));
                self.ask_session(Control::Initialize, serde_json::json!({ "subtype": "initialize" }));
            }
            "remote_toggle" => {
                let on = lock(&self.state).remote_url.is_some();
                lock(&self.state).settings_message = None;
                self.ask_session(Control::Remote { enabled: !on }, serde_json::json!({ "subtype": "remote_control", "enabled": !on }));
            }
            "check_settings" if lock(&self.install).is_some() => {
                // Claude Code's own check of its settings files.
                self.ask_session(Control::SettingsErrors { path: None }, serde_json::json!({ "subtype": "get_settings" }));
            }
            "usage_credits" => {
                let Some(install) = lock(&self.install).clone() else { return true };
                let (state, renderer, ws) = (self.state.clone(), self.renderer.clone(), lock(&self.state).workspace.clone());
                lock(&state).credits_message = Some(("Asking Claude Code…".into(), false));
                std::thread::spawn(move || {
                    let answer = claude::run_slash_command(&install, ws.as_deref(), "/usage-credits");
                    lock(&state).credits_message = Some(match answer {
                        Ok(text) => (text, false),
                        Err(e) => (e, true),
                    });
                    renderer.mark(Change::Full);
                });
            }
            "check_settings" => {
                let ws = lock(&self.state).workspace.clone();
                let report = extras::settings_files(ws.as_deref().map(Path::new))
                    .into_iter()
                    .filter_map(|(label, path)| {
                        let text = fs::read_to_string(&path).ok()?;
                        Some((label.to_string(), path.to_string_lossy().to_string(), extras::check_settings(&text)))
                    })
                    .collect();
                lock(&self.state).settings_check = Some(report);
            }
            "open_terminal" => {
                let (cwd, session) = {
                    let s = lock(&self.state);
                    (s.session_cwd.clone().or_else(|| s.workspace.clone()), s.session_id.clone())
                };
                let install = lock(&self.install).clone();
                if let (Some(cwd), Some(install)) = (cwd, install) {
                    let bin = extras::shell_quote(&install.binary.to_string_lossy());
                    let command = match session {
                        Some(id) => format!("{bin} --resume {}", extras::shell_quote(&id)),
                        None => bin,
                    };
                    if let Err(e) = extras::open_in_terminal(&cwd, &command) {
                        lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                    }
                }
            }
            "show_logs" => {
                let dir = lock(&self.state).data_dir.clone();
                if let Some(dir) = dir {
                    let path = extras::log_path(Path::new(&dir));
                    if !path.exists() {
                        let _ = fs::create_dir_all(&dir);
                        extras::append_log(&path, "Claude Code's messages (errors and warnings) appear here.\n");
                    }
                    korupsi_plugin_sdk::sys::open_text(&path);
                }
                ui.skip_render();
            }
            "toggle_feedback" => {
                let mut s = lock(&self.state);
                s.feedback_open = !s.feedback_open;
                s.feedback_message = None;
                s.settings_open = false;
                s.history_open = false;
                s.usage_open = false;
            }
            "feedback_send" => {
                let description = value(values, "feedback_text").trim().to_string();
                if description.is_empty() {
                    lock(&self.state).feedback_message = Some(("Write what happened first.".into(), true));
                } else {
                    let attach = values.get("feedback_transcript").and_then(Value::as_bool).unwrap_or(false);
                    ui.set_value("feedback_text", "");
                    self.ask_session(
                        Control::Feedback,
                        serde_json::json!({ "subtype": "submit_feedback", "description": description, "surface": "ide", "attach_transcript": attach }),
                    );
                }
            }
            "onboarding_hide" => {
                let dir = lock(&self.state).data_dir.clone();
                if let Some(dir) = dir {
                    let _ = fs::create_dir_all(&dir);
                    let _ = fs::write(Path::new(&dir).join("onboarding-hidden"), "");
                }
                for conv in self.tabs.all() {
                    lock(&conv.state).onboarding_hidden = true;
                }
            }
            "attach_terminal" => {
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                korupsi_plugin_sdk::editor::request_with("editor/terminalText", serde_json::json!({}), move |reply| {
                    let text = reply.ok().and_then(|v| v["text"].as_str().map(str::to_string)).filter(|t| !t.trim().is_empty());
                    let mut s = lock(&state);
                    match text {
                        Some(t) => s.extra_context.push(("terminal".into(), t.trim_end().to_string())),
                        None => {
                            s.push(ItemKind::Notice { text: "Open the terminal (and run something) to add its output.".into(), is_error: false });
                        }
                    }
                    renderer.mark(Change::Full);
                });
            }
            "attach_problems" => {
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                korupsi_plugin_sdk::editor::request_with("editor/getDiagnostics", serde_json::json!({}), move |reply| {
                    let lines: Vec<String> = reply
                        .ok()
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .take(25)
                        .map(|d| {
                            let rel = d["relativePath"].as_str().unwrap_or_default();
                            let line = d["line"].as_u64().unwrap_or(0) + 1;
                            let sev = d["severity"].as_str().unwrap_or("error");
                            let msg = d["message"].as_str().unwrap_or_default();
                            format!("- [{sev}] {rel}:{line}: {msg}")
                        })
                        .collect();
                    let mut s = lock(&state);
                    if lines.is_empty() {
                        s.push(ItemKind::Notice { text: "No active LSP diagnostics in the workspace.".into(), is_error: false });
                    } else {
                        s.extra_context.push(("problems".into(), lines.join("\n")));
                    }
                    renderer.mark(Change::Full);
                });
            }
            "attach_browser" => {
                let (state, renderer) = (self.state.clone(), self.renderer.clone());
                std::thread::spawn(move || {
                    let found = extras::browser_tabs();
                    let mut s = lock(&state);
                    match found {
                        Ok(tabs) if !tabs.is_empty() => {
                            let list = tabs.iter().map(|(t, u)| format!("- {t}: {u}")).collect::<Vec<_>>().join("\n");
                            s.extra_context.push(("browser tabs".into(), list));
                        }
                        Ok(_) => {
                            s.push(ItemKind::Notice { text: "The browser window has no web pages open.".into(), is_error: false });
                        }
                        Err(e) => {
                            s.push(ItemKind::Notice { text: e, is_error: true });
                        }
                    }
                    renderer.mark(Change::Full);
                });
            }
            "design_status" => self.design_status(),
            "design_sign_in" => self.design_sign_in(),
            "design_code" => {
                let code = value(values, "design_code").trim().to_string();
                if let Some(stdin) = lock(&self.design_login).as_mut() {
                    use std::io::Write as _;
                    let _ = writeln!(stdin, "{}", serde_json::json!({ "code": code }));
                }
                ui.set_value("design_code", "");
            }
            "reopen_tab" => {
                let last = lock(&self.state).meta.closed.last().cloned();
                if let Some(id) = last {
                    update_meta(&self.tabs, |m| {
                        m.closed.retain(|c| c != &id);
                    });
                    let known = lock(&self.state).sessions.iter().any(|s| s.id == id);
                    if known {
                        let tab = lock(&self.state).for_new_tab();
                        if self.open_tab(tab) {
                            self.open_saved(&id);
                        }
                    }
                }
            }
            "push_branch" => {
                let ws = lock(&self.state).workspace.clone();
                if let Some(ws) = ws {
                    self.push_job(move |cancel| worktree::push_current(Path::new(&ws), cancel));
                }
            }
            "worktree_push" => {
                let dir = lock(&self.state).worktree_dir();
                if let Some(dir) = dir {
                    let name = Path::new(&dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.push_job(move |cancel| worktree::push_as(Path::new(&dir), &name, cancel));
                }
            }
            "worktree_create_pr" => {
                let (dir, base) = {
                    let s = lock(&self.state);
                    (s.worktree_dir(), s.git_branch.clone())
                };
                if let Some(dir) = dir {
                    // The text generator writes it.
                    let (config, env) = textgen_env(&self.state, &self.install);
                    self.git_job(move || {
                        let write = |head: &str, base: &str, commits: &str, stat: &str| {
                            let asked = textgen::pr_request(head, base, commits, stat, &config.pr_style);
                            textgen::generate(&config, &env, Some(Path::new(&dir)), &asked, 800, Duration::from_secs(90)).ok().and_then(|a| textgen::pr_answer(&a))
                        };
                        worktree::create_pr(Path::new(&dir), base.as_deref(), None, None, &write)
                    });
                }
            }
            "worktree_pr_status" => {
                let dir = lock(&self.state).worktree_dir();
                if let Some(dir) = dir {
                    let state = self.state.clone();
                    self.git_job(move || match worktree::pr_status(Path::new(&dir)) {
                        Some(st) => {
                            let text = format!(
                                "PR #{} ({}): {} · CI: {} · {}",
                                st.number,
                                st.state,
                                st.title,
                                if st.checks.is_empty() { "none" } else { &st.checks },
                                st.url
                            );
                            // The thread details card shows it.
                            lock(&state).pr_status = Some(st);
                            Ok(text)
                        }
                        None => Err("No open Pull Request found for this worktree branch (or `gh` not signed in).".into()),
                    });
                }
            }
            "worktree_fix_pr_comments" => {
                let dir = lock(&self.state).worktree_dir();
                if let Some(dir) = dir {
                    match worktree::fetch_pr_comments(Path::new(&dir)) {
                        Ok(prompt) => self.send(prompt, ui),
                        Err(e) => {
                            lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                        }
                    }
                }
            }
            "worktree_merge_pr" => {
                let (ws, dir, drop_credits) = {
                    let s = lock(&self.state);
                    (s.workspace.clone(), s.worktree_dir(), s.ui.remove_agent_credits)
                };
                if let (Some(ws), Some(dir)) = (ws, dir) {
                    self.git_job(move || worktree::merge_pr_and_cleanup(Path::new(&ws), Path::new(&dir), drop_credits));
                }
            }
            "worktree_remove" => {
                let dir = lock(&self.state).worktree_dir();
                if let Some(dir) = dir {
                    self.remove_worktree(dir);
                }
            }
            "worktree_new" => lock(&self.state).worktree_naming = true,
            "worktree_cancel" => lock(&self.state).worktree_naming = false,
            "worktree_create" => {
                // Left empty: named from the first message.
                let auto = value(values, "worktree_name").trim().is_empty();
                let name = if auto { Ok(format!("chat-{}", scheduler::now_secs())) } else { customize::slug(value(values, "worktree_name")) };
                match name {
                    Ok(name) => {
                        lock(&self.state).worktree_naming = false;
                        // What its work will be "ahead of" in the sidebar.
                        // Bound first: an `if let` on the lock would hold it
                        // through update_meta, which locks it again (deadlock).
                        let base = lock(&self.state).git_branch.clone();
                        if let Some(base) = base {
                            let key = name.clone();
                            update_meta(&self.tabs, |m| {
                                m.bases.insert(key, base);
                            });
                        }
                        let mut tab = lock(&self.state).for_new_tab();
                        tab.worktree_name = Some(name.clone());
                        tab.worktree_auto = auto;
                        tab.custom_title = Some(format!("⎇ {name}"));
                        tab.rename_pending = true;
                        if self.open_tab(tab) {
                            let text = if auto {
                                "This tab works in a new git worktree on its own branch, named from your first message and made when you send it.".to_string()
                            } else {
                                format!("This tab works in a new git worktree, “{name}” (.claude/worktrees/{name}), on its own branch. It's made with your first message.")
                            };
                            lock(&self.state).push(ItemKind::Notice { text, is_error: false });
                        };
                    }
                    Err(e) => {
                        lock(&self.state).push(ItemKind::Notice { text: e, is_error: true });
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
