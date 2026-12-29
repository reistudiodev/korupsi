use crate::*;

impl KorupsiBotPlugin {
    /// The profile page: sections, chief scope, peers, hiding, pausing. True when `action` was one of these.
    pub(crate) fn profile_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if action == "profile_doc_tab" {
            lock(&self.harness.state).profile_doc_tab = val_str(values, "profile_doc_tab");
            return true;
        }
        if let Some(sec_id) = action.strip_prefix("profile_toggle_sec:") {
            let mut s = lock(&self.harness.state);
            let was_open = s.profile_open_sections.contains(sec_id);
            if s.profile_solo_mode {
                s.profile_open_sections.clear();
                if !was_open {
                    s.profile_open_sections.insert(sec_id.to_string());
                }
            } else if was_open {
                s.profile_open_sections.remove(sec_id);
            } else {
                s.profile_open_sections.insert(sec_id.to_string());
            }
            return true;
        }
        if action == "profile_expand_all" {
            let mut s = lock(&self.harness.state);
            s.profile_solo_mode = false;
            for sec in ["identity", "soul", "skills", "memory", "model", "permissions", "access", "automations", "history", "manage"] {
                s.profile_open_sections.insert(sec.to_string());
            }
            return true;
        }
        if action == "profile_collapse_all" {
            lock(&self.harness.state).profile_open_sections.clear();
            return true;
        }
        if action == "profile_solo_mode" {
            let mut s = lock(&self.harness.state);
            s.profile_solo_mode = !s.profile_solo_mode;
            if s.profile_solo_mode && s.profile_open_sections.len() > 1 {
                if let Some(keep) = s.profile_open_sections.iter().next().cloned() {
                    s.profile_open_sections.clear();
                    s.profile_open_sections.insert(keep);
                }
            }
            return true;
        }
        if action == "profile_search_submit" {
            lock(&self.harness.state).profile_search = val_str(values, "profile_search").trim().to_string();
            return true;
        }
        if action == "profile_search_clear" {
            lock(&self.harness.state).profile_search.clear();
            ui.set_value("profile_search", "");
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("set_chief_scope:") {
            let all = val_str(values, "chief_scope") != "some";
            lock(&self.harness.state).update_bot(bot_id, |b| b.manages_all_departments = all);
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_chief_all_depts:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.manages_all_departments = !b.manages_all_departments);
            return true;
        }
        if let Some((bot_id, dept)) = action.strip_prefix("toggle_also_charge:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| {
                if b.also_in_charge_of.iter().any(|d| d.eq_ignore_ascii_case(dept)) {
                    b.also_in_charge_of.retain(|d| !d.eq_ignore_ascii_case(dept));
                } else {
                    b.also_in_charge_of.push(dept.to_string());
                }
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("clear_peer_limits:") {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.allowed_peers = None);
            s.status_toast = Some(("Bot can now consult & delegate to every peer on the roster.".into(), false));
            return true;
        }
        if let Some((bot_id, peer_id)) = action.strip_prefix("toggle_allowed_peer:").and_then(|r| r.split_once(':')) {
            self.harness.restart_bot_session(bot_id);
            let mut s = lock(&self.harness.state);
            let all_peers: Vec<String> = s
                .bots
                .iter()
                .filter(|b| !b.archived && b.id != bot_id)
                .map(|b| b.id.clone())
                .collect();
            s.update_bot(bot_id, |b| {
                let mut list = b.allowed_peers.clone().unwrap_or_else(|| all_peers.clone());
                if list.iter().any(|p| p == peer_id) {
                    list.retain(|p| p != peer_id);
                } else {
                    list.push(peer_id.to_string());
                }
                b.allowed_peers = if all_peers.iter().all(|p| list.contains(p)) { None } else { Some(list) };
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_hide_bot:") {
            let mut s = lock(&self.harness.state);
            let mut now_hidden = false;
            s.update_bot(bot_id, |b| {
                b.hidden_from_sidebar = !b.hidden_from_sidebar;
                now_hidden = b.hidden_from_sidebar;
            });
            if now_hidden && (s.active_chat_bot_id() == Some(bot_id) || matches!(&s.screen, Screen::Profile { bot_id: p } if p == bot_id)) {
                s.last_bot_id = None;
                let fallback = s.bots.iter().find(|b| !b.archived && !b.hidden_from_sidebar).map(|b| b.id.clone());
                match fallback {
                    Some(next) => s.open_chat(&next),
                    None => s.screen = Screen::Roster,
                }
            }
            s.status_toast = Some((
                if now_hidden { "Hidden from sidebar (restore anytime via Roster → Show Hidden).".into() } else { "Shown in sidebar.".into() },
                false,
            ));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_pause:") {
            let mut s = lock(&self.harness.state);
            let mut paused = false;
            s.update_bot(bot_id, |b| {
                b.paused = !b.paused;
                paused = b.paused;
            });
            let name = s.bot(bot_id).map(|b| b.name.clone()).unwrap_or_default();
            s.status_toast = Some((
                if paused { format!("{name} is paused: it takes no new work until resumed.") } else { format!("{name} resumed.") },
                false,
            ));
            drop(s);
            if paused {
                // Everything it's doing stops: its chat's turn and its automations' runs.
                self.harness.stop_bot(bot_id);
                self.harness.cancel_runs_of(bot_id, "Its bot was paused.");
            }
            return true;
        }
        if action == "toggle_pause_all" {
            let mut s = lock(&self.harness.state);
            s.config.all_paused = !s.config.all_paused;
            let cfg = s.config.clone();
            let saved = s.store.save_config(&cfg);
            s.status_toast = Some(match saved {
                Err(e) => (e, true),
                Ok(()) if cfg.all_paused => ("Every bot is paused: none takes new work until resumed.".into(), false),
                Ok(()) => ("Every bot resumed.".into(), false),
            });
            let ids: Vec<String> = if cfg.all_paused { s.bots.iter().map(|b| b.id.clone()).collect() } else { Vec::new() };
            drop(s);
            for id in ids {
                self.harness.stop_bot(&id);
                self.harness.cancel_runs_of(&id, "Every bot was paused.");
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("copy_session_id:") {
            let mut s = lock(&self.harness.state);
            match s.bot(bot_id).and_then(|b| b.session_id.clone()) {
                Some(id) => {
                    editor::set_clipboard(&id);
                    s.status_toast = Some(("Copied the conversation ID.".into(), false));
                }
                None => s.status_toast = Some(("This bot has no conversation yet: send it a message first.".into(), true)),
            }
            return true;
        }
        false
    }
}
