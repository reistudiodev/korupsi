use crate::*;

impl KorupsiBotPlugin {
    /// A bot's skills, profile versions, soul, memory and pages. True when `action` was one of these.
    pub(crate) fn memory_action(&mut self, action: &str, values: &Values, _ui: &mut Ui) -> bool {
        if let Some(rest) = action.strip_prefix("toggle_bot_skill:") {
            if let Some((bot_id, skill_id)) = rest.split_once(':') {
                let checked = val_bool(values, &format!("skill_assign_{skill_id}"));
                let mut s = lock(&self.harness.state);
                let store = s.store.clone();
                if let Some(bot) = s.bot_mut(bot_id) {
                    if checked {
                        if !bot.skill_ids.iter().any(|id| id == skill_id) {
                            bot.skill_ids.push(skill_id.to_string());
                        }
                    } else {
                        bot.skill_ids.retain(|id| id != skill_id);
                    }
                    let clone = bot.clone();
                    let _ = roster::save_bot(&store, &clone);
                }
            }
            return true;
        }
        if let Some((bot_id, at)) = action.strip_prefix("restore_profile_version:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            let done = at.parse::<u64>().map_err(|e| e.to_string()).and_then(|at| store::profile_versions::restore(&store, bot_id, at));
            match done {
                Ok(bot) => {
                    self.harness.restart_bot_session(bot_id);
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Restored {}'s earlier profile (applies on the next turn).", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("save_soul:") {
            let text = val_str(values, "profile_soul_edit");
            let store = lock(&self.harness.state).store.clone();
            store::profile_versions::note(&store, bot_id, "Earlier");
            match roster::write_soul(&store, bot_id, &text) {
                Ok(()) => {
                    store::profile_versions::note(&store, bot_id, "You");
                    self.harness.restart_bot_session(bot_id);
                    lock(&self.harness.state).status_toast = Some(("Saved SOUL.md (applies on next turn).".into(), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("save_memory:") {
            let text = val_str(values, "profile_memory_edit");
            let (store, base_snap) = {
                let s = lock(&self.harness.state);
                let snap = s
                    .profile_memory_snapshot
                    .as_ref()
                    .filter(|(id, _)| id == bot_id)
                    .map(|(_, content)| content.clone());
                (s.store.clone(), snap)
            };
            let (to_save, preserved) = if let Some(base) = base_snap {
                let current = roster::read_memory(&store, bot_id);
                harness::memory_upkeep::merge_concurrent_memory_edit(&base, &current, &text)
            } else {
                (text, 0)
            };
            let ymd = harness::memory_upkeep::today_ymd(store::now_secs());
            match harness::memory_upkeep::update_memory_bounded(&store, bot_id, &to_save, &ymd) {
                Ok(rep) => {
                    let mut extras = Vec::new();
                    if preserved > 0 {
                        extras.push(format!("{preserved} concurrent bot line(s) preserved"));
                    }
                    if rep.redacted_secrets > 0 {
                        extras.push(format!("{} secret(s) redacted", rep.redacted_secrets));
                    }
                    if rep.archived_lines > 0 {
                        extras.push(format!("{} older bullet(s) archived", rep.archived_lines));
                    }
                    let msg = if extras.is_empty() {
                        "Saved MEMORY.md.".into()
                    } else {
                        format!("Saved MEMORY.md ({}).", extras.join(", "))
                    };
                    let fresh = roster::read_memory(&store, bot_id);
                    let mut s = lock(&self.harness.state);
                    s.profile_memory_snapshot = Some((bot_id.to_string(), fresh));
                    s.status_toast = Some((msg, false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("dream_memory:") {
            let store = lock(&self.harness.state).store.clone();
            let ymd = harness::memory_upkeep::today_ymd(store::now_secs());
            match harness::memory_upkeep::dream_upkeep(&store, bot_id, &ymd) {
                Ok((dedup, exp)) => {
                    lock(&self.harness.state).status_toast = Some((
                        format!("Dream upkeep finished: {dedup} duplicate(s) removed, {exp} expired bullet(s) archived."),
                        false,
                    ));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, entry_id)) = action.strip_prefix("open_page:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let page = s.live.get(bot_id).and_then(|l| l.transcript.iter().find(|e| e.id == entry_id)).and_then(|e| match &e.card {
                Some(store::transcript::InteractiveCard::Html { title, body }) => Some((title.clone(), body.clone())),
                _ => None,
            });
            let Some((title, body)) = page else { return true };
            let path = s.store.bot_dir(bot_id).join("pages").join(format!("{}.html", store::sanitize_slug(entry_id)));
            match store::atomic_write(&path, body.as_bytes()) {
                Ok(()) => {
                    korupsi_plugin_sdk::sys::open_path(&path);
                    s.live.entry(bot_id.to_string()).or_default().open_page = Some((entry_id.to_string(), title));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("close_page:") {
            if let Some(l) = lock(&self.harness.state).live.get_mut(bot_id) {
                l.open_page = None;
            }
            return true;
        }
        false
    }
}
