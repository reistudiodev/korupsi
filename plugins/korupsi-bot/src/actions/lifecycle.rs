use crate::*;

impl KorupsiBotPlugin {
    /// Archiving, publishing, duplicating and deleting bots. True when `action` was one of these.
    pub(crate) fn lifecycle_action(&mut self, action: &str, _values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("archive_bot:") {
            let mut s = lock(&self.harness.state);
            if s.bot(bot_id).is_some_and(|b| b.role == BotRole::ChiefOfStaff) {
                s.status_toast = Some(("The Chief of Staff can't be archived: make another bot Chief of Staff first.".into(), true));
                return true;
            }
            if s.bots.iter().filter(|b| !b.archived).count() <= 1 {
                s.status_toast = Some(("The last bot can't be archived.".into(), true));
                return true;
            }
            s.update_bot(bot_id, |b| {
                b.archived = true;
                b.pinned = false;
            });
            if s.active_chat_bot_id() == Some(bot_id) || s.last_bot_id.as_deref() == Some(bot_id) {
                s.last_bot_id = None;
                match s.primary_bot_id() {
                    Some(next) => s.open_chat(&next),
                    None => s.screen = Screen::Roster,
                }
            }
            s.status_toast = Some(("Archived. Find it under Archived in the roster.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("unarchive_bot:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.archived = false);
            s.open_chat(bot_id);
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("new_thread_in_folder:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("thread_cwd:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Choose the New Thread's Working Folder", "multiple": false, "folders": true }));
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("publish_bot:") {
            let store = lock(&self.harness.state).store.clone();
            let Some(bot) = lock(&self.harness.state).bot(bot_id).cloned() else { return true };
            match playbook::export_template_folder(&store, &bot.name, std::slice::from_ref(&bot)) {
                Ok(report) => {
                    let mut s = lock(&self.harness.state);
                    s.share_card = Some(crate::state::ShareCard::new(&bot.name, report));
                    s.screen = Screen::PlaybookImport;
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("duplicate_bot:") {
            let store = lock(&self.harness.state).store.clone();
            match roster::duplicate_bot(&store, bot_id) {
                Ok(copy) => {
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Duplicated as '{}'.", copy.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("ask_delete_bot:") {
            let mut s = lock(&self.harness.state);
            s.confirm_delete_bot = Some(bot_id.to_string());
            s.screen = Screen::Profile { bot_id: bot_id.to_string() };
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("confirm_delete_bot:") {
            self.harness.cancel_runs_of(bot_id, "Its bot was deleted.");
            self.harness.restart_bot_session(bot_id);
            let store = lock(&self.harness.state).store.clone();
            match roster::delete_bot(&store, bot_id) {
                Ok(()) => {
                    let mut s = lock(&self.harness.state);
                    s.live.remove(bot_id);
                    s.confirm_delete_bot = None;
                    s.reload_from_disk();
                    s.screen = Screen::Roster;
                    s.status_toast = Some(("Bot deleted.".into(), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("reset_bot_rules:") {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.always_allow_tools.clear();
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            s.status_toast = Some(("Cleared per-bot Always Allow rules.".into(), false));
            return true;
        }
        false
    }
}
