use crate::*;

impl KorupsiBotPlugin {
    /// Conversations (threads), their folders, links and trust. True when `action` was one of these.
    pub(crate) fn thread_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("reset_thread:").or_else(|| action.strip_prefix("new_thread:")) {
            let done = self.harness.new_thread(bot_id, None);
            self.after_thread_change(bot_id, done, "New thread.");
            return true;
        }
        // A `korupsi://korupsi-bot/<bot>[/<thread>]` link opened from outside the
        // app: shows that chat and nothing else (no message, no new thread).
        if let Some(rest) = action.strip_prefix("open_link:") {
            self.open_link(rest);
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("open_thread:").and_then(|r| r.split_once(':')) {
            let done = self.harness.change_thread(bot_id, |store, bot| store::threads::switch_thread(store, bot, thread_id));
            self.after_thread_change(bot_id, done, "");
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("toggle_thread_pin:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).update_bot(bot_id, |b| store::threads::toggle_pin(b, thread_id));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("open_all_threads:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.screen = Screen::Threads { bot_id: (!bot_id.trim().is_empty()).then(|| bot_id.trim().to_string()) };
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("jump_thread:").and_then(|r| r.split_once(':')) {
            let done = self.harness.change_thread(bot_id, |store, bot| store::threads::switch_thread(store, bot, thread_id));
            self.after_thread_change(bot_id, done, "");
            return true;
        }
        if let Some(rest) = action.strip_prefix("snooze_thread:") {
            let parts: Vec<&str> = rest.splitn(3, ':').collect();
            if parts.len() == 3 {
                let (bot_id, thread_id, hours) = (parts[0], parts[1], parts[2].parse::<u64>().unwrap_or(1).max(1));
                let until = store::now_secs().saturating_add(hours * 3_600);
                let mut s = lock(&self.harness.state);
                let mut res = Ok(());
                s.update_bot(bot_id, |b| res = store::threads::snooze_thread(b, thread_id, Some(until)));
                s.status_toast = Some(match res {
                    Ok(()) => (format!("Thread snoozed for {hours}h."), false),
                    Err(e) => (e, true),
                });
            }
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("unsnooze_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let mut res = Ok(());
            s.update_bot(bot_id, |b| res = store::threads::snooze_thread(b, thread_id, None));
            s.status_toast = Some(match res {
                Ok(()) => ("Thread unsnoozed.".into(), false),
                Err(e) => (e, true),
            });
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("start_rename_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.renaming_thread = Some((bot_id.to_string(), thread_id.to_string()));
            if !matches!(s.screen, Screen::Threads { .. }) {
                s.screen = Screen::Threads { bot_id: Some(bot_id.to_string()) };
            }
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("save_rename_thread:").and_then(|r| r.split_once(':')) {
            let new_title = val_str(values, "rename_thread_title");
            let mut s = lock(&self.harness.state);
            let mut outcome = Ok(());
            s.update_bot(bot_id, |b| outcome = store::threads::rename_thread(b, thread_id, &new_title));
            match outcome {
                Ok(()) => {
                    s.renaming_thread = None;
                    s.status_toast = Some(("Thread renamed.".into(), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("set_main_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let mut res = Ok(());
            s.update_bot(bot_id, |b| res = store::threads::set_main_thread(b, thread_id));
            s.status_toast = Some(match res {
                Ok(()) => ("Set as main thread.".into(), false),
                Err(e) => (e, true),
            });
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("toggle_close_thread:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let now_closed = s.bot(bot_id).and_then(|b| b.threads.iter().find(|t| t.id == thread_id)).is_none_or(|t| !t.closed);
            s.update_bot(bot_id, |b| {
                let _ = store::threads::set_closed(b, thread_id, now_closed);
            });
            s.status_toast = Some((
                if now_closed { "Conversation closed.".into() } else { "Conversation reopened.".into() },
                false,
            ));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("delete_closed_threads:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let mut removed = 0usize;
            s.update_bot(bot_id, |b| removed = store::threads::delete_closed_threads(&store, b));
            s.status_toast = Some((format!("Deleted {removed} closed conversation(s)."), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("create_thread_folder:") {
            let name = val_str(values, &format!("new_folder_name_{bot_id}"));
            let mut s = lock(&self.harness.state);
            let mut res = Ok(String::new());
            s.update_bot(bot_id, |b| res = store::threads::create_folder(b, &name));
            match res {
                Ok(_) => {
                    ui.set_value(&format!("new_folder_name_{bot_id}"), "");
                    s.status_toast = Some(("Created thread folder.".into(), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, folder_id)) = action.strip_prefix("delete_thread_folder:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| store::threads::delete_folder(b, folder_id));
            s.status_toast = Some(("Folder removed (conversations kept).".into(), false));
            return true;
        }
        if let Some(rest) = action.strip_prefix("move_thread_folder:") {
            let mut parts = rest.splitn(3, ':');
            if let (Some(bot_id), Some(tid), Some(fid)) = (parts.next(), parts.next(), parts.next()) {
                let mut s = lock(&self.harness.state);
                s.update_bot(bot_id, |b| {
                    let _ = store::threads::move_to_folder(b, tid, (!fid.is_empty()).then_some(fid));
                });
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("copy_bot_link:") {
            let mut s = lock(&self.harness.state);
            if let Some(thread_id) = s.bot(bot_id).map(|b| b.thread_id.clone()) {
                let link = store::threads::chat_link(bot_id, &thread_id);
                editor::set_clipboard(&link);
                s.status_toast = Some((format!("Copied link: {link}"), false));
            }
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("copy_thread_link:").and_then(|r| r.split_once(':')) {
            let link = store::threads::chat_link(bot_id, thread_id);
            editor::set_clipboard(&link);
            lock(&self.harness.state).status_toast = Some((format!("Copied link: {link}"), false));
            return true;
        }
        if let Some((bot_id, thread_id)) = action.strip_prefix("clear_thread_model:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                let _ = store::threads::set_thread_model(b, thread_id, None);
            });
            s.status_toast = Some(("Thread now follows its bot's model.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("switch_all_thread_models:") {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let mut count = 0usize;
            s.update_bot(bot_id, |b| count = store::threads::reset_all_thread_models(b));
            s.status_toast = Some((format!("Switched {count} thread(s) back onto this bot's model."), false));
            return true;
        }
        if let Some(rest) = action.strip_prefix("set_thread_trust:") {
            let mut parts = rest.splitn(3, ':');
            if let (Some(bot_id), Some(tid), Some(mode)) = (parts.next(), parts.next(), parts.next()) {
                let override_trust = if mode == "bot" { None } else { TrustPolicy::from_id(mode) };
                let effective = {
                    let mut s = lock(&self.harness.state);
                    let mut eff = TrustPolicy::default();
                    s.update_bot(bot_id, |b| {
                        let _ = store::threads::set_thread_trust(b, tid, override_trust);
                        eff = store::threads::effective_open_thread_trust(b);
                    });
                    eff
                };
                let live_ok = self.harness.set_live_permission_mode(bot_id, effective);
                lock(&self.harness.state).status_toast = Some((
                    if live_ok {
                        format!("Approval mode set to {} (applied live).", effective.label())
                    } else {
                        format!("Approval mode set to {}.", effective.label())
                    },
                    false,
                ));
            }
            return true;
        }
        // `ask_delete_thread:<bot>:<thread>`; `ask_clear_thread:<bot>` is the open one.
        let delete_one = action
            .strip_prefix("ask_delete_thread:")
            .and_then(|r| r.split_once(':'))
            .map(|(b, t)| (b.to_string(), t.to_string()))
            .or_else(|| {
                let bot_id = action.strip_prefix("ask_clear_thread:")?;
                let open = lock(&self.harness.state).bot(bot_id)?.thread_id.clone();
                Some((bot_id.to_string(), open))
            });
        if let Some((bot_id, thread_id)) = delete_one {
            let title = lock(&self.harness.state)
                .bot(&bot_id)
                .and_then(|b| b.threads.iter().find(|t| t.id == thread_id).map(|t| t.title.clone()))
                .unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            editor::confirm(
                &format!("Delete the thread “{title}”?"),
                "Its messages are deleted. SOUL.md, MEMORY.md and the bot's other threads are kept.",
                &["Delete", "Cancel"],
                move |choice| {
                    if choice.as_deref() == Some("Delete") {
                        let done = harness.change_thread(&bot_id, |store, bot| store::threads::delete_thread(store, bot, &thread_id));
                        thread_toast(&harness, done, "Deleted the thread.");
                    }
                },
            );
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("ask_delete_all_threads:") {
            let name = lock(&self.harness.state).bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            let bot_id = bot_id.to_string();
            editor::confirm(
                &format!("Delete all of {name}'s threads?"),
                "Every conversation with this bot is deleted and a new empty thread opens. SOUL.md and MEMORY.md are kept.",
                &["Delete All", "Cancel"],
                move |choice| {
                    if choice.as_deref() == Some("Delete All") {
                        let done = harness.change_thread(&bot_id, store::threads::delete_all_threads);
                        thread_toast(&harness, done, "Deleted all threads.");
                    }
                },
            );
            ui.skip_render();
            return true;
        }
        if let Some(sample) = action.strip_prefix("load_sample_playbook:") {
            let md = match sample {
                "research" => view::playbook::SAMPLE_RESEARCH_TEAM,
                _ => view::playbook::SAMPLE_ENGINEERING_TEAM,
            };
            ui.set_value("playbook_markdown", md);
            let mut s = lock(&self.harness.state);
            s.playbook_draft_text = md.to_string();
            match playbook::parse_team_md(md) {
                Ok(pb) => {
                    s.playbook_preview = Some(pb);
                    s.status_toast = None;
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        false
    }
}
