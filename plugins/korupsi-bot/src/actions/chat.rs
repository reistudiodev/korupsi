use crate::*;

impl KorupsiBotPlugin {
    /// Messages, cards, attachments and the send queue (`verb:bot…`). True when `action` was one of these.
    pub(crate) fn chat_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("open_bot:") {
            lock(&self.harness.state).open_chat(bot_id);
            self.harness.maybe_suggest_setup(bot_id);
            return true;
        }
        if let Some(id) = action.strip_prefix("copy_cli_install:") {
            let mut s = lock(&self.harness.state);
            if let Some(row) = s.cli_rows.iter().find(|r| r.id == id) {
                editor::set_clipboard(&row.install);
                let msg = format!("Copied: {}", row.install);
                s.status_toast = Some((msg, false));
            }
            return true;
        }
        if let Some(id) = action.strip_prefix("update_cli:") {
            let command = {
                let mut s = lock(&self.harness.state);
                if s.cli_updating.is_some() {
                    return true;
                }
                if s.live.values().any(|l| l.busy) {
                    s.status_toast = Some(("A bot is working. Update its CLI when every bot is idle.".into(), true));
                    return true;
                }
                let Some(cmd) = s.cli_rows.iter().find(|r| r.id == id).and_then(|r| r.update.clone()) else { return true };
                s.cli_updating = Some(id.to_string());
                cmd
            };
            let harness = Arc::clone(&self.harness);
            let id = id.to_string();
            std::thread::spawn(move || {
                let done = harness::cli_updates::run_update(&command);
                let paths = lock(&harness.state).config.cli_paths.clone();
                let mut rows = harness::cli_updates::probe(&paths);
                harness::cli_updates::fill_latest(&mut rows);
                let status = harness::probe_engine_availability();
                let mut s = lock(&harness.state);
                let label = rows.iter().find(|r| r.id == id).map(|r| r.label.clone()).unwrap_or(id.clone());
                let now = rows.iter().find(|r| r.id == id).and_then(|r| r.version.clone());
                s.status_toast = Some(match done {
                    Ok(_) => (format!("{label} updated{}.", now.map(|v| format!(" — now {v}")).unwrap_or_default()), false),
                    Err(e) => (e, true),
                });
                s.cli_rows = rows;
                s.engine_status = status;
                s.cli_updating = None;
                drop(s);
                harness.request_render();
            });
            return true;
        }
        if let Some(ep_id) = action.strip_prefix("delete_claude_endpoint:") {
            agent_backends::keychain::delete(&store::claude_endpoint_keychain_name(ep_id));
            let mut s = lock(&self.harness.state);
            s.config.claude_endpoints.retain(|e| e.id != ep_id);
            let cfg = s.config.clone();
            let _ = s.store.save_config(&cfg);
            let bot_ids: Vec<String> = s
                .bots
                .iter()
                .filter(|b| b.claude_endpoint_id.as_deref() == Some(ep_id))
                .map(|b| b.id.clone())
                .collect();
            for bid in bot_ids {
                s.update_bot(&bid, |b| b.claude_endpoint_id = None);
            }
            s.status_toast = Some(("Removed Claude custom endpoint.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("clear_inspector_log:") {
            if let Some(live) = lock(&self.harness.state).live.get_mut(bot_id) {
                live.inspector_events.clear();
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("open_profile:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.confirm_delete_bot = None;
            s.profile_open_sections = std::collections::HashSet::from(["identity".to_string()]);
            s.profile_search.clear();
            let mem_snap = roster::read_memory(&s.store, bot_id);
            s.profile_memory_snapshot = Some((bot_id.to_string(), mem_snap));
            s.screen = Screen::Profile { bot_id: bot_id.to_string() };
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("send_chat:") {
            let mut text = val_str(values, "chat_input");
            if let Some(ctx) = values.get("chat_inputContext").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                if !text.trim().is_empty() {
                    text = format!("@{ctx}\n\n{text}");
                }
            }
            ui.set_value("chat_input", "");
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.send_prompt(&bot_id, "You", &text);
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("stop_bot:") {
            self.harness.stop_bot(bot_id);
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("stop_thread:").and_then(|r| r.split_once(':')) {
            self.harness.stop_thread(bot_id, thread_id);
            lock(&self.harness.state).status_toast = Some(("Stopped thread.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("attach_doc:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("doc:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Attach Document(s)", "multiple": true }));
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("export_chat:") {
            let mut s = lock(&self.harness.state);
            let Some(bot) = s.bot(bot_id).cloned() else { return true };
            let title = bot
                .threads
                .iter()
                .find(|t| t.id == bot.thread_id)
                .map_or_else(|| "Conversation".to_string(), |t| t.title.clone());
            let entries = s.live.get(bot_id).map(|l| l.transcript.clone()).unwrap_or_default();
            let raw_md = store::transcript::export_transcript_markdown(&bot.name, &title, &entries);
            let vault_clean = store::vault::scrub_vault_secrets(&s.store, &bot.id, &raw_md);
            let (md, _) = harness::memory_upkeep::redact_memory_secrets(&vault_clean);
            let export_dir = s.store.root().join("exports");
            let _ = std::fs::create_dir_all(&export_dir);
            let out_path = export_dir.join(format!("{}-{}.md", bot.id, bot.thread_id));
            let _ = store::atomic_write(&out_path, md.as_bytes());
            editor::set_clipboard(&md);
            s.status_toast = Some((format!("Exported Markdown to {} (and copied).", out_path.display()), false));
            return true;
        }
        if let Some(rest) = action.strip_prefix("pick_card_opt:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, entry_id, idx_s) = (parts[0], parts[1], parts[2]);
                let idx = idx_s.parse::<usize>().unwrap_or(0);
                let chosen_opt = {
                    let mut s = lock(&self.harness.state);
                    let store = s.store.clone();
                    let mut picked: Option<String> = None;
                    if let Some(live) = s.live.get_mut(bot_id) {
                        if let Some(e) = live.transcript.iter_mut().find(|e| e.id == entry_id) {
                            if let Some(store::transcript::InteractiveCard::Options { options, chosen, .. }) = e.card.as_mut() {
                                if let Some(opt) = options.get(idx).cloned() {
                                    *chosen = Some(opt.clone());
                                    picked = Some(opt);
                                }
                            }
                        }
                        if picked.is_some() {
                            let _ = store::transcript::rewrite_transcript(&store, bot_id, &live.transcript);
                        }
                    }
                    picked
                };
                if let Some(opt_text) = chosen_opt {
                    let harness = Arc::clone(&self.harness);
                    let bid = bot_id.to_string();
                    std::thread::spawn(move || {
                        let _ = harness.send_prompt(&bid, "You", &opt_text);
                    });
                }
            }
            return true;
        }
        if let Some((_, entry_id)) = action.strip_prefix("table_search:").and_then(|r| r.split_once(':')) {
            let q = val_str(values, &format!("table_search_{entry_id}"));
            lock(&self.harness.state).table_views.entry(entry_id.to_string()).or_default().0 = q;
            return true;
        }
        if let Some((_, entry_id)) = action.strip_prefix("table_wrap:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let v = s.table_views.entry(entry_id.to_string()).or_default();
            v.1 = !v.1;
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("save_card_csv:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let card = s.live.get(bot_id).and_then(|l| l.transcript.iter().find(|e| e.id == entry_id)).and_then(|e| match &e.card {
                Some(store::transcript::InteractiveCard::DataTable { title, csv_raw, .. }) => Some((title.clone(), csv_raw.clone())),
                _ => None,
            });
            if let Some((title, csv)) = card {
                let path = s.store.root().join("exports").join(format!("{}-{}.csv", store::sanitize_slug(&title), chrono::Local::now().format("%Y%m%d-%H%M%S")));
                s.status_toast = Some(match store::atomic_write(&path, csv.as_bytes()) {
                    Ok(()) => {
                        korupsi_plugin_sdk::sys::reveal(&path);
                        (format!("Saved {}.", path.display()), false)
                    }
                    Err(e) => (e, true),
                });
            }
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("copy_card_csv:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            if let Some(csv) = s
                .live
                .get(bot_id)
                .and_then(|l| l.transcript.iter().find(|e| e.id == entry_id))
                .and_then(|e| match &e.card {
                    Some(store::transcript::InteractiveCard::DataTable { csv_raw, .. }) => Some(csv_raw.clone()),
                    _ => None,
                })
            {
                editor::set_clipboard(&csv);
                s.status_toast = Some(("Copied CSV to clipboard.".into(), false));
            }
            return true;
        }
        if action == "mark_notifications_read" {
            let store = lock(&self.harness.state).store.clone();
            let _ = crate::store::notifications::mark_read(&store, &[]);
            return true;
        }
        // A file a bot handed over (`attach_file`): its kept copy.
        for (prefix, reveal) in [("open_attachment:", false), ("reveal_attachment:", true)] {
            if let Some((bot_id, entry_id)) = action.strip_prefix(prefix).and_then(|r| r.split_once(':')) {
                let store = lock(&self.harness.state).store.clone();
                match crate::store::attachments::kept_path(&store, bot_id, entry_id) {
                    Some(p) if reveal => korupsi_plugin_sdk::sys::reveal(&p),
                    Some(p) => korupsi_plugin_sdk::sys::open_path(&p),
                    None => lock(&self.harness.state).status_toast = Some(("That file is no longer kept.".into(), true)),
                }
                return true;
            }
        }
        if let Some(rest) = action.strip_prefix("react_msg:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, entry_id, emoji) = (parts[0], parts[1], parts[2]);
                let pending_action = {
                    let mut s = lock(&self.harness.state);
                    s.toggle_reaction(bot_id, entry_id, emoji);
                    if emoji == "👍" || emoji == "👎" {
                        s.pending_approvals
                            .iter()
                            .find(|a| a.bot_id == bot_id)
                            .map(|a| (a.id.clone(), a.questions.first().cloned(), emoji == "👍"))
                    } else {
                        None
                    }
                };
                // Thumbs-up / thumbs-down also resolves an open approval or Yes/No question for this bot!
                if let Some((apr_id, q_opt, approve)) = pending_action {
                    if let Some(q) = q_opt {
                        let answer = q
                            .options
                            .get(if approve { 0 } else { 1 })
                            .map(|(l, _)| l.clone())
                            .unwrap_or_else(|| if approve { "Yes".into() } else { "No".into() });
                        self.harness.answer_ask_question(&apr_id, &[(q.question, answer)]);
                    } else {
                        self.harness.resolve_approval(&apr_id, approve, false);
                    }
                }
            }
            return true;
        }
        if action == "stop_speaking" {
            let stopped = self.harness.stop_speaking();
            if stopped {
                lock(&self.harness.state).status_toast = Some(("Stopped reading aloud.".into(), false));
            }
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("read_aloud_msg:").and_then(|r| r.split_once(':')) {
            let text = lock(&self.harness.state)
                .live
                .get(bot_id)
                .and_then(|l| l.transcript.iter().find(|e| e.id == entry_id))
                .map(|e| e.text.clone())
                .unwrap_or_default();
            let voice = lock(&self.harness.state).bot(bot_id).and_then(|b| b.voice.clone());
            match self.harness.read_aloud(&text, voice.as_deref()) {
                Ok(()) => lock(&self.harness.state).status_toast = Some(("Reading message aloud…".into(), false)),
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("toggle_pin_msg:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).toggle_pin_entry(bot_id, entry_id);
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("retry_msg:").and_then(|r| r.split_once(':')) {
            let prompt_to_retry = {
                let s = lock(&self.harness.state);
                s.live.get(bot_id).and_then(|l| {
                    let pos = l.transcript.iter().position(|e| e.id == entry_id)?;
                    l.transcript[..=pos]
                        .iter()
                        .rev()
                        .find(|e| e.kind == store::transcript::EntryKind::User)
                        .map(|e| e.text.clone())
                })
            };
            if let Some(text) = prompt_to_retry {
                let harness = Arc::clone(&self.harness);
                let bid = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bid, "You", &text);
                });
            }
            return true;
        }
        if let Some((restore_files, rest)) = action
            .strip_prefix("rewind_to_msg:")
            .map(|r| (false, r))
            .or_else(|| action.strip_prefix("rewind_files_msg:").map(|r| (true, r)))
        {
            if let Some((bot_id, entry_id)) = rest.split_once(':') {
                self.harness.restart_bot_session(bot_id);
                let mut s = lock(&self.harness.state);
                match s.rewind_and_branch(bot_id, entry_id, restore_files) {
                    Ok(rewound_text) => {
                        ui.set_value("chat_input", rewound_text);
                        s.status_toast = Some((
                            if restore_files {
                                "Branched into a fresh thread and restored workspace files.".into()
                            } else {
                                "Branched into a fresh thread before that message.".into()
                            },
                            false,
                        ));
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
            }
            return true;
        }
        if let Some((bot_id, idx_s)) = action.strip_prefix("steer_queued:").and_then(|r| r.split_once(':')) {
            let idx = idx_s.parse::<usize>().unwrap_or(0);
            let steered = {
                let mut s = lock(&self.harness.state);
                s.live.get_mut(bot_id).and_then(|l| {
                    (idx < l.queued_prompts.len()).then(|| l.queued_prompts.remove(idx))
                })
            };
            if let Some(msg) = steered {
                let harness = Arc::clone(&self.harness);
                let bid = bot_id.to_string();
                std::thread::spawn(move || {
                    let _ = harness.send_prompt(&bid, "You", &format!("/steer {msg}"));
                });
            }
            return true;
        }
        if let Some((bot_id, idx_s)) = action.strip_prefix("cancel_queued:").and_then(|r| r.split_once(':')) {
            let idx = idx_s.parse::<usize>().unwrap_or(0);
            let mut s = lock(&self.harness.state);
            if let Some(l) = s.live.get_mut(bot_id) {
                if idx < l.queued_prompts.len() {
                    l.queued_prompts.remove(idx);
                }
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("restart_bot:") {
            self.harness.restart_bot_session(bot_id);
            lock(&self.harness.state).status_toast = Some(("Bot process restarted.".into(), false));
            return true;
        }
        // Threads (`store::threads`). "reset_thread" is the old name of New Thread.
        false
    }
}
