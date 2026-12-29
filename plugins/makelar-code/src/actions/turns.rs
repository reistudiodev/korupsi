use crate::*;

impl ClaudePanel {
    /// The composer, the side chat, turns and new conversations. True when `action` was one of these.
    pub(crate) fn turn_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        match action {
            "send" => {
                let text = value(values, "input").trim().to_string();
                let has_images = !lock(&self.state).pending_images.is_empty();
                if text.is_empty() && !has_images {
                    { ui.skip_render(); return true; }
                }
                // A fresh conversation is the panel's job (Claude Code's
                // own /clear would leave this one on screen).
                if text == "/clear" || text.starts_with("/clear ") {
                    self.new_conversation();
                    { ui.set_value("input", ""); return true; }
                }
                // Generic session restart: drops the live engine
                // process so the next message resumes with refreshed MCP/skills.
                if text == "/restart" || text.starts_with("/restart ") {
                    self.restart_session_now();
                    { ui.set_value("input", ""); return true; }
                }
                // In Isolation Mode, `/login` opens Settings → Account & Plan
                // for the container-only sign-in (no Terminal needed).
                if text == "/login" || text.starts_with("/login ") {
                    let (ws, engine_id) = {
                        let s = lock(&self.state);
                        (s.workspace.clone(), s.engine.id())
                    };
                    if engine::runtime::is_isolated(ws.as_deref()) {
                        korupsi_plugin_sdk::editor_request(
                            "editor/openSettings",
                            serde_json::json!({ "category": "account", "engine": engine_id }),
                        );
                        lock(&self.state).push(ItemKind::Notice {
                            text: "Opened Settings → Account & Plan for this isolated container. Sign in there (no Terminal needed) — this account applies only inside isolated containers.".into(),
                            is_error: false,
                        });
                        { ui.set_value("input", ""); return true; }
                    }
                }
                // `/pricing`: custom model prices and "Map to" aliases.
                if text == "/pricing" || text.starts_with("/pricing ") {
                    ui.set_value("input", "");
                    let args: Vec<&str> = text.split_whitespace().skip(1).collect();
                    let mut overrides = meter::load_overrides();
                    let (msg, is_err) = match args.as_slice() {
                        [] | ["list"] => {
                            let mut lines = vec!["**Custom Model Pricing & Aliases** (`~/.korupsi/pricing.json`):".to_string()];
                            if overrides.custom.is_empty() && overrides.aliases.is_empty() {
                                lines.push("No overrides set. Usage:".into());
                                lines.push("- `/pricing set <model> <in_per_1m> <out_per_1m> [cache_read] [cache_write]`".into());
                                lines.push("- `/pricing alias <model> <map_to_model>`".into());
                                lines.push("- `/pricing rm <model>`".into());
                            } else {
                                for (m, p) in &overrides.custom {
                                    lines.push(format!("- `{m}`: ${:.2}/M in, ${:.2}/M out (cache read ${:.2}, write ${:.2})", p.input, p.output, p.cache_read, p.cache_write));
                                }
                                for (from, to) in &overrides.aliases {
                                    lines.push(format!("- `{from}` → `{to}`"));
                                }
                            }
                            (lines.join("\n"), false)
                        }
                        ["set", model, inp, out, rest @ ..] => {
                            match (inp.parse::<f64>(), out.parse::<f64>()) {
                                (Ok(i), Ok(o)) => {
                                    let cr = rest.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(i * 0.1);
                                    let cw = rest.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(i);
                                    overrides.custom.insert((*model).to_string(), meter::CustomPrice { input: i, output: o, cache_read: cr, cache_write: cw });
                                    match meter::save_overrides(&overrides) {
                                        Ok(()) => (format!("Saved custom pricing for `{model}` (${i:.2}/M in, ${o:.2}/M out)."), false),
                                        Err(e) => (format!("Couldn't save pricing: {e}"), true),
                                    }
                                }
                                _ => ("Usage: `/pricing set <model> <in_per_1m> <out_per_1m> [cache_read] [cache_write]`".into(), true),
                            }
                        }
                        ["alias", from, to] => {
                            overrides.aliases.insert((*from).to_string(), (*to).to_string());
                            match meter::save_overrides(&overrides) {
                                Ok(()) => (format!("Mapped `{from}` → `{to}` for cost estimation."), false),
                                Err(e) => (format!("Couldn't save alias: {e}"), true),
                            }
                        }
                        ["rm" | "remove" | "delete", model] => {
                            let removed = overrides.custom.remove(*model).is_some() | overrides.aliases.remove(*model).is_some();
                            if removed {
                                match meter::save_overrides(&overrides) {
                                    Ok(()) => (format!("Removed pricing override/alias for `{model}`."), false),
                                    Err(e) => (format!("Couldn't save pricing: {e}"), true),
                                }
                            } else {
                                (format!("No custom price or alias found for `{model}`."), true)
                            }
                        }
                        _ => ("Usage: `/pricing [list | set <model> <in> <out> | alias <from> <to> | rm <model>]`".into(), true),
                    };
                    lock(&self.state).push(ItemKind::Notice { text: msg, is_error: is_err });
                    return true;
                }
                // `/update-clis`: update installed CLI providers when idle.
                if text == "/update-clis" || text.starts_with("/update-clis ") {
                    ui.set_value("input", "");
                    let arg = text.split_whitespace().nth(1).unwrap_or("now");
                    match arg {
                        "on" | "off" => {
                            let mut st = cli_updater::load_state();
                            st.enabled = arg == "on";
                            cli_updater::save_state(&st);
                            let msg = if st.enabled {
                                "CLI auto-update enabled (runs at most once/day when no agent turns are active)."
                            } else {
                                "CLI auto-update disabled."
                            };
                            lock(&self.state).push(ItemKind::Notice { text: msg.into(), is_error: false });
                        }
                        "status" => {
                            let st = cli_updater::load_state();
                            let installed: Vec<&str> = cli_updater::installed_providers().iter().map(|p| p.0).collect();
                            let mut lines = vec![format!(
                                "CLI Auto-Update: **{}** · Installed: {}",
                                if st.enabled { "On (when idle)" } else { "Off" },
                                if installed.is_empty() { "none".into() } else { installed.join(", ") }
                            )];
                            for r in &st.results {
                                lines.push(format!("- {} ({}): {} — {}", r.provider, r.binary, if r.ok { "OK" } else { "Failed" }, r.detail));
                            }
                            lock(&self.state).push(ItemKind::Notice { text: lines.join("\n"), is_error: false });
                        }
                        _ => {
                            let busy = self.tabs.all().iter().any(|c| lock(&c.state).running);
                            if busy {
                                lock(&self.state).push(ItemKind::Notice {
                                    text: "An agent turn is currently running — wait until idle before updating provider CLIs.".into(),
                                    is_error: true,
                                });
                                return true;
                            }
                            lock(&self.state).push(ItemKind::Notice {
                                text: "Updating installed provider CLIs in the background…".into(),
                                is_error: false,
                            });
                            let (state, renderer) = (self.state.clone(), self.renderer.clone());
                            std::thread::spawn(move || {
                                let results = cli_updater::update_installed();
                                let summary = if results.is_empty() {
                                    "No supported provider CLIs found on PATH.".to_string()
                                } else {
                                    results
                                        .iter()
                                        .map(|r| format!("- **{}**: {} ({})", r.provider, if r.ok { "updated" } else { "failed" }, r.detail))
                                        .collect::<Vec<_>>()
                                        .join("\n")
                                };
                                lock(&state).push(ItemKind::Notice { text: format!("CLI update finished:\n{summary}"), is_error: false });
                                renderer.mark(Change::Full);
                            });
                        }
                    }
                    return true;
                }
                // `/guest`: a live read-only link to this chat for a day,
                // served by the daemon's web server.
                if text == "/guest" || text.starts_with("/guest ") {
                    ui.set_value("input", "");
                    let args: Vec<String> = text.split_whitespace().skip(1).map(String::from).collect();
                    if let Some(prompt) = self.guest_command(&args) {
                        self.send(prompt, ui);
                    }
                    return true;
                }
                // `/move-thread`: package unpushed work onto `korupsi/moved/<id>`.
                if text == "/move-thread" || text.starts_with("/move-thread ") {
                    let (ws, sid) = {
                        let s = lock(&self.state);
                        (s.workspace.clone(), s.session_id.clone().unwrap_or_else(|| "chat".into()))
                    };
                    let msg = match ws {
                        Some(w) => match makelar_daemon::threads::prepare_move_branch(Path::new(&w), &sid) {
                            Ok(br) => (format!("Thread work saved to branch `{br}` — push or fetch it on your linked machine to continue."), false),
                            Err(e) => (format!("Couldn't prepare move branch: {e}"), true),
                        },
                        None => ("Open a workspace folder first to move this thread.".into(), true),
                    };
                    lock(&self.state).push(ItemKind::Notice { text: msg.0, is_error: msg.1 });
                    { ui.set_value("input", ""); return true; }
                }
                // `/scm`, `/pr`, `/issues`, `/automations`….
                if self.hub_command(&text) {
                    { ui.set_value("input", ""); return true; }
                }
                // `/goal`: the panel's, for every engine.
                if let Some(cmd) = goal::parse(&text) {
                    ui.set_value("input", "");
                    { self.goal_command(cmd, ui); return true; }
                }
                // `/boost`: implement → challenge → verify.
                if let Some(args) = boost::parse(&text) {
                    ui.set_value("input", "");
                    { self.boost_command(&text, args); return true; }
                }
                // `/btw`: the side chat, for every engine and
                // also while the engine works. `/btw` alone opens it.
                if text == "/btw" || text.starts_with("/btw ") {
                    let question = text["/btw".len()..].trim().to_owned();
                    lock(&self.state).side.open = true;
                    if !question.is_empty() {
                        self.side_ask(&question);
                    }
                    { ui.set_value("input", ""); return true; }
                }
                let text = with_context(text, value(values, "inputContext"));
                let text = self.with_attached_files(text);
                let ws_for_mentions = lock(&self.state).workspace.clone();
                let text = mentions::expand_mentions(&text, ws_for_mentions.as_deref());
                // `#12`, `@thread:…`, `@model:…`.
                let (prs, sessions) = {
                    let s = lock(&self.state);
                    (ws_for_mentions.as_deref().map(|w| refs::prs(Path::new(w))).unwrap_or_default(), s.sessions.clone())
                };
                let (text, model, refs_context) = refs::expand(&text, &prs, &sessions, &|s| history::load_session(&s.path).ok().map(|l| state::transcript_text(&l.items)));
                if let Some(m) = model {
                    self.on_action(&format!("model:{m}"), values, ui);
                }
                let text = if refs_context.is_empty() { text } else { format!("{text}\n\n{refs_context}") };
                let host_mentions = value(values, "mentionContext").trim().to_string();
                let text = if host_mentions.is_empty() {
                    text
                } else if text.is_empty() {
                    host_mentions
                } else {
                    format!("{text}\n\n{host_mentions}")
                };
                let extra = lock(&self.state).take_extra_context();
                let text = if extra.is_empty() { text } else if text.is_empty() { extra } else { format!("{text}\n\n{extra}") };
                // Claude reads files from disk: unsaved edits first.
                if lock(&self.state).ui.autosave {
                    korupsi_plugin_sdk::editor::request_with("editor/save", serde_json::json!({}), |_| {});
                }
                self.send(text, ui);
            }
            // The side chat's pane.
            "side_toggle" => {
                let mut s = lock(&self.state);
                s.side.open = !s.side.open;
            }
            "side_close" => lock(&self.state).side.open = false,
            // Ask in Side Chat from a chat selection: the host
            // quoted it in `side_input` already.
            "side_open" => lock(&self.state).side.open = true,
            // The Tasks pane's Stop: a workflow, a dev server.
            "workflow_stop" => {
                if let Some(w) = &lock(&self.state).workflow {
                    w.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            // A dev server found listening in the chat's folder.
            _ if action.starts_with("port_stop:") => {
                let root = { let s = lock(&self.state); s.session_cwd.clone().or_else(|| s.workspace.clone()) };
                if let (Some(root), Ok(pid)) = (root, action["port_stop:".len()..].parse::<u32>()) {
                    let root = korupsi_plugin_sdk::dirs::canonicalize(Path::new(&root)).unwrap_or_else(|_| root.into());
                    let (text, is_error) = match dev_ports::stop(&root, pid) {
                        Ok(t) => (t, false),
                        Err(e) => (e, true),
                    };
                    lock(&self.state).push(ItemKind::Notice { text, is_error });
                }
            }
            _ if action.starts_with("preview_stop:") => {
                let root = { let s = lock(&self.state); s.session_cwd.clone().or_else(|| s.workspace.clone()) };
                if let Some(root) = root {
                    let name = &action["preview_stop:".len()..];
                    if let Err(e) = korupsi_plugin_sdk::preview::stop(Path::new(&root), name) {
                        lock(&self.state).push(ItemKind::Notice { text: format!("Couldn't stop {name}: {e}"), is_error: true });
                    }
                }
            }
            "side_send" => {
                let question = value(values, "side_input").trim().to_owned();
                if self.side_ask(&question) {
                    ui.set_value("side_input", "");
                }
            }
            "side_clear" => lock(&self.state).side.turns.clear(),
            // The whole side chat, carried by the next message.
            "side_merge" => {
                let mut s = lock(&self.state);
                let transcript = s.side.transcript();
                if !transcript.is_empty() {
                    s.queue_handoff(format!("A side chat about this conversation, held aside while you worked (you haven't seen it):\n\n{transcript}"));
                    s.side.open = false;
                    s.push(ItemKind::Notice { text: "The side chat goes to the agent with your next message.".into(), is_error: false });
                }
            }
            "merge_back" => self.merge_back(),
            // The last answer, quoted in the message box (not sent).
            "side_insert" => {
                let answer = lock(&self.state).side.last_answer().map(str::to_owned);
                if let Some(answer) = answer {
                    let draft = value(values, "input").trim_end().to_owned();
                    let quoted: Vec<String> = answer.lines().map(|l| if l.trim().is_empty() { ">".to_owned() } else { format!("> {l}") }).collect();
                    let sep = if draft.is_empty() { "" } else { "\n\n" };
                    ui.set_value("input", format!("{draft}{sep}{}\n\n", quoted.join("\n")));
                }
            }
            // A new conversation that starts from the side chat: it waits in
            // the message box to be read and sent.
            "side_promote" => {
                let transcript = lock(&self.state).side.transcript();
                if !transcript.is_empty() {
                    self.new_conversation();
                    lock(&self.state).side.open = false;
                    ui.set_value("input", format!("Picking up from a side chat:\n\n{transcript}\n\n"));
                }
            }
            "send_prompt" => {
                let prompt = value(values, "prompt_text").trim().to_string();
                if prompt.is_empty() {
                    { ui.skip_render(); return true; }
                }
                let auto_send = values
                    .get("prompt_auto_send")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if auto_send {
                    self.send(prompt, ui);
                } else {
                    ui.set_value("input", prompt);
                }
            }
            "inline_edit" => {
                let file = value(values, "ie_file");
                let lang = value(values, "ie_language");
                let start_line = value(values, "ie_start_line");
                let end_line = value(values, "ie_end_line");
                let selected = value(values, "ie_selected");
                let before = value(values, "ie_before");
                let after = value(values, "ie_after");
                let instruction = value(values, "ie_instruction").trim().to_string();
                if instruction.is_empty() {
                    { ui.skip_render(); return true; }
                }
                let prompt = format!(
                    "Inline edit request for `{file}` (lines {start_line}-{end_line}).\n\
                     Instruction: {instruction}\n\n\
                     Context before:\n```{lang}\n{before}\n```\n\n\
                     Selected code to replace:\n```{lang}\n{selected}\n```\n\n\
                     Context after:\n```{lang}\n{after}\n```\n\n\
                     Reply with ONLY the replacement code for the selected block inside a single ```{lang} fenced code block. Do not edit files on disk and do not add explanations."
                );
                {
                    let mut s = lock(&self.state);
                    s.inline_edit_active = true;
                    s.inline_edit_buf.clear();
                }
                self.send(prompt, ui);
            }
            "stop" => {
                // Stopping pauses a goal (`/goal resume` goes on).
                if let Some(g) = lock(&self.state).goal.as_mut() {
                    g.paused = true;
                }
                // Queued messages go back into the composer, as in the terminal.
                if let Some(engine) = lock(&self.session).as_ref() {
                    let _ = engine.send(&Op::Interrupt { cancel_queued: true });
                }
                let queued = std::mem::take(&mut lock(&self.state).queued);
                if !queued.is_empty() {
                    let typed = value(values, "input").trim().to_string();
                    let mut texts: Vec<String> = queued.iter().map(|q| q.text.clone()).filter(|t| !t.is_empty()).collect();
                    if !typed.is_empty() {
                        texts.push(typed);
                    }
                    ui.set_value("input", texts.join("\n\n"));
                    let mut s = lock(&self.state);
                    for q in queued {
                        s.pending_images.extend(q.images);
                    }
                }
            }
            // The shown tab's run goes on in its tab.
            "new" if self.busy() => {
                let tab = lock(&self.state).for_new_tab();
                self.open_tab(tab);
            }
            "new" => self.new_conversation(),
            // From the "nearly full" tip; what's typed in the box stays there.
            "context_compact" => {
                let typed = value(values, "input").to_string();
                self.send("/compact".into(), ui);
                ui.set_value("input", typed);
            }
            "context_tip_hide" => lock(&self.state).context_tip_hidden = true,
            "limit_resume" | "limit_snooze" | "limit_offer" | "limit_now" | "limit_dismiss" => self.limit_action(action),
            // ⌘⇧↩: send, then a new draft while this one works.
            "send_and_new" => {
                self.on_action("send", values, ui);
                let started = {
                    let s = lock(&self.state);
                    s.running || !s.queued.is_empty()
                };
                if started {
                    let tab = lock(&self.state).for_new_tab();
                    self.open_tab(tab);
                }
            }
            "todos_toggle" => {
                let mut s = lock(&self.state);
                s.todos_open = !s.todos_open;
            }
            _ => return false,
        }
        true
    }
}
