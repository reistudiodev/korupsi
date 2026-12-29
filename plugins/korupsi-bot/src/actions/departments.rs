use crate::*;

impl KorupsiBotPlugin {
    /// Departments: open, pause, rename, members. True when `action` was one of these.
    pub(crate) fn department_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(dept) = action.strip_prefix("open_dept:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            let inst = roster::load_roster(&s.store).department_instructions.get(dept).cloned().unwrap_or_default();
            ui.set_value("dept_rename_to", dept);
            ui.set_value("dept_shared_inst", inst);
            s.screen = Screen::Department { name: dept.to_string() };
            return true;
        }
        if let Some(dept) = action.strip_prefix("toggle_pause_dept:") {
            let (store, now_paused, dept_bots) = {
                let s = lock(&self.harness.state);
                let mut r = roster::load_roster(&s.store);
                let was_paused = r.paused_departments.iter().any(|d| d.eq_ignore_ascii_case(dept));
                if was_paused {
                    r.paused_departments.retain(|d| !d.eq_ignore_ascii_case(dept));
                } else {
                    r.paused_departments.push(dept.to_string());
                }
                let _ = roster::save_roster(&s.store, &r);
                let bots_in_dept: Vec<String> = s
                    .bots
                    .iter()
                    .filter(|b| b.department.eq_ignore_ascii_case(dept))
                    .map(|b| b.id.clone())
                    .collect();
                (s.store.clone(), !was_paused, bots_in_dept)
            };
            let _ = store;
            if now_paused {
                for id in &dept_bots {
                    self.harness.stop_bot(id);
                    self.harness.cancel_runs_of(id, "Its department was paused.");
                }
            }
            lock(&self.harness.state).status_toast = Some((
                if now_paused { format!("Department '{dept}' paused.") } else { format!("Department '{dept}' resumed.") },
                false,
            ));
            return true;
        }
        if let Some(dept) = action.strip_prefix("rename_dept:") {
            let new_name = val_str(values, "dept_rename_to");
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            match roster::rename_department(&store, &mut s.bots, dept, &new_name) {
                Ok(clean) => {
                    s.screen = Screen::Department { name: clean.clone() };
                    s.status_toast = Some((format!("Renamed department to '{clean}'."), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(dept) = action.strip_prefix("save_dept_inst:") {
            let text = val_str(values, "dept_shared_inst").trim().to_string();
            let dept_bot_ids: Vec<String> = {
                let s = lock(&self.harness.state);
                let mut r = roster::load_roster(&s.store);
                if text.is_empty() {
                    r.department_instructions.remove(dept);
                } else {
                    r.department_instructions.insert(dept.to_string(), text);
                }
                let _ = roster::save_roster(&s.store, &r);
                s.bots.iter().filter(|b| b.department.eq_ignore_ascii_case(dept)).map(|b| b.id.clone()).collect()
            };
            for id in dept_bot_ids {
                self.harness.restart_bot_session(&id);
            }
            lock(&self.harness.state).status_toast = Some(("Saved shared department instructions.".into(), false));
            return true;
        }
        if let Some((dept, bot_id)) = action.strip_prefix("toggle_dept_member:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let currently_in = s.bot(bot_id).is_some_and(|b| b.department.eq_ignore_ascii_case(dept));
            let dest = if currently_in { "General" } else { dept };
            if let Err(e) = roster::can_move_bot_to_department(&s.bots, bot_id, dest) {
                s.status_toast = Some((e, true));
                return true;
            }
            s.update_bot(bot_id, |b| b.department = dest.to_string());
            return true;
        }
        if let Some(dept) = action.strip_prefix("quick_bot_in_dept:") {
            let name = val_str(values, "dept_quick_bot_name");
            if name.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Give the new bot a name.".into(), true));
                return true;
            }
            let (store, engine, defaults) = {
                let s = lock(&self.harness.state);
                (s.store.clone(), s.config.default_engine, s.config.new_bot_defaults.clone())
            };
            match roster::create_bot(
                &store,
                NewBotInput {
                    name,
                    title: String::new(),
                    department: dept.to_string(),
                    icon: "person.circle".into(),
                    role: BotRole::Member,
                    engine,
                    soul_md: defaults.instructions_prefix.clone(),
                    cwd: None,
                    skill_ids: defaults.skill_ids.clone(),
                },
            ) {
                Ok(mut bot) => {
                    bot.trust = defaults.trust;
                    let _ = roster::save_bot(&store, &bot);
                    ui.set_value("dept_quick_bot_name", "");
                    let mut s = lock(&self.harness.state);
                    s.reload_from_disk();
                    s.status_toast = Some((format!("Added '{}' to {dept}.", bot.name), false));
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some(dept) = action.strip_prefix("delete_dept:") {
            let dept_bot_ids: Vec<String> = lock(&self.harness.state)
                .bots
                .iter()
                .filter(|b| b.department.eq_ignore_ascii_case(dept))
                .map(|b| b.id.clone())
                .collect();
            for id in &dept_bot_ids {
                self.harness.stop_bot(id);
                self.harness.cancel_runs_of(id, "Its department was deleted.");
            }
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            match roster::delete_department(&store, &mut s.bots, dept) {
                Ok(moved) => {
                    s.screen = Screen::Roster;
                    s.status_toast = Some((format!("Deleted '{dept}' ({moved} bot(s) moved to General)."), false));
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        false
    }
}
