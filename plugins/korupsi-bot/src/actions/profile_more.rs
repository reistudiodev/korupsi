use crate::*;

impl KorupsiBotPlugin {
    /// Profile: usage, library, visibility, voice and alerts (view/profile_more.rs). True when `action` was one of these.
    pub(crate) fn profile_more_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(bot_id) = action.strip_prefix("save_bot_caps:") {
            use crate::view::profile_more::parse_cap;
            let mut s = lock(&self.harness.state);
            match (parse_cap(&val_str(values, "bot_cap_daily")), parse_cap(&val_str(values, "bot_cap_monthly"))) {
                (Ok(daily), Ok(monthly)) => {
                    s.update_bot(bot_id, |b| {
                        b.usage_caps.daily_usd = daily;
                        b.usage_caps.monthly_usd = monthly;
                    });
                    s.status_toast = Some(("Spending caps saved.".into(), false));
                }
                (Err(e), _) | (_, Err(e)) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if action == "library_search_submit" {
            lock(&self.harness.state).library_search = val_str(values, "library_search").trim().to_string();
            return true;
        }
        if action == "skill_filter_submit" {
            lock(&self.harness.state).skill_filter = val_str(values, "skill_filter").trim().to_string();
            return true;
        }
        if action == "skill_filter_clear" {
            lock(&self.harness.state).skill_filter.clear();
            ui.set_value("skill_filter", "");
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_bot_cwd:") {
            let dir = std::path::PathBuf::from(lock(&self.harness.state).bot_cwd(bot_id));
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return true;
        }
        for (prefix, what) in [("open_library_file:", 0), ("reveal_library_file:", 1), ("trash_library_file:", 2)] {
            let Some((bot_id, path)) = action.strip_prefix(prefix).and_then(|r| r.split_once(':')) else { continue };
            let mut s = lock(&self.harness.state);
            // Only the bot's own files, whatever the action says.
            let Some(file) = crate::view::profile_more::library_target(&s, bot_id, path) else {
                s.status_toast = Some(("That file is no longer in this bot's library.".into(), true));
                return true;
            };
            match what {
                0 => {
                    drop(s);
                    open_external_text(&file);
                    ui.skip_render();
                }
                1 => {
                    drop(s);
                    korupsi_plugin_sdk::sys::reveal(&file);
                    ui.skip_render();
                }
                _ => {
                    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    s.status_toast = Some(match korupsi_plugin_sdk::sys::move_to_trash(&file) {
                        Ok(()) => (format!("Moved {name} to the Trash."), false),
                        Err(e) => (format!("Couldn't move {name} to the Trash: {e}"), true),
                    });
                }
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("set_sidebar_visible:") {
            let mut s = lock(&self.harness.state);
            let mut hidden = false;
            s.update_bot(bot_id, |b| {
                b.hidden_from_sidebar = !b.hidden_from_sidebar;
                hidden = b.hidden_from_sidebar;
            });
            s.status_toast = Some((if hidden { "Hidden from the sidebar. Roster → Show Hidden brings it back." } else { "Shown in the sidebar." }.into(), false));
            return true;
        }
        if let Some((bot_id, peer_id)) = action.strip_prefix("toggle_reachable:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let peers: Vec<String> = s.bots.iter().filter(|b| !b.archived && b.id != bot_id).map(|b| b.id.clone()).collect();
            s.update_bot(bot_id, |b| {
                let mut list = b.reachable_by.clone().unwrap_or_else(|| peers.clone());
                if list.iter().any(|p| p == peer_id) {
                    list.retain(|p| p != peer_id);
                } else {
                    list.push(peer_id.to_string());
                }
                b.reachable_by = if peers.iter().all(|p| list.contains(p)) { None } else { Some(list) };
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("clear_reach_limits:") {
            let mut s = lock(&self.harness.state);
            s.update_bot(bot_id, |b| b.reachable_by = None);
            s.status_toast = Some(("Every bot may reach it again.".into(), false));
            return true;
        }
        if let Some((bot_id, field)) = action.strip_prefix("set_bot_alert:").and_then(|r| r.split_once(':')) {
            lock(&self.harness.state).update_bot(bot_id, |b| match field {
                "needs_you" => b.alerts.needs_you = !b.alerts.needs_you,
                "reports" => b.alerts.reports = !b.alerts.reports,
                "failures" => b.alerts.failures = !b.alerts.failures,
                "done" => b.alerts.done = !b.alerts.done,
                "auto_speak" => b.auto_speak = !b.auto_speak,
                _ => {}
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("set_bot_voice:") {
            let voice = val_str(values, "profile_voice");
            lock(&self.harness.state).update_bot(bot_id, |b| b.voice = (!voice.is_empty() && voice != "default").then_some(voice.clone()));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("test_bot_voice:") {
            let (name, voice) = {
                let s = lock(&self.harness.state);
                let b = s.bot(bot_id);
                (b.map(|b| b.name.clone()).unwrap_or_default(), b.and_then(|b| b.voice.clone()))
            };
            if let Err(e) = self.harness.read_aloud(&format!("Hi, I'm {name}. This is how my replies sound."), voice.as_deref()) {
                lock(&self.harness.state).status_toast = Some((e, true));
            }
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("reveal_bot_dir:") {
            let dir = lock(&self.harness.state).store.bot_dir(bot_id);
            korupsi_plugin_sdk::sys::reveal(&dir);
            ui.skip_render();
            return true;
        }
        if let Some(path) = action.strip_prefix("open_workspace_file:") {
            editor::request_with("editor/openFile", json!({ "path": path }), |_| {});
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("clear_memory:") {
            let store = lock(&self.harness.state).store.clone();
            let name = lock(&self.harness.state).bot(bot_id).map(|b| b.name.clone()).unwrap_or_else(|| bot_id.to_string());
            let _ = roster::write_memory(&store, bot_id, &format!("# {name} — Memory\n\n"));
            lock(&self.harness.state).status_toast = Some(("MEMORY.md cleared.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("open_soul_file:") {
            let path = roster::soul_path(&lock(&self.harness.state).store, bot_id);
            open_external_text(&path);
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("open_memory_file:") {
            let path = roster::memory_path(&lock(&self.harness.state).store, bot_id);
            open_external_text(&path);
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("attach_image:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("image:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Attach Images", "multiple": true, "images": true }));
            ui.skip_render();
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("choose_bot_cwd:") {
            lock(&self.harness.state).pending_file_picker = Some(format!("cwd:{bot_id}"));
            editor::request_tagged("choose_file", "editor/chooseFiles", json!({ "prompt": "Select Working Folder", "multiple": false }));
            ui.skip_render();
            return true;
        }
        // Automations: run one now, in a conversation of its own.
        if let Some(days_s) = action.strip_prefix("set_auto_window:") {
            if let Ok(d) = days_s.parse::<u8>() {
                lock(&self.harness.state).automations_window_days = match d {
                    1 => 1,
                    3 => 3,
                    _ => 7,
                };
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("set_auto_bot:") {
            lock(&self.harness.state).automations_bot_filter = (!bot_id.trim().is_empty()).then(|| bot_id.trim().to_string());
            return true;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("run_routine:").and_then(|r| r.split_once(':')) {
            let toast = match self.harness.run_now(bot_id, routine_id, RunTrigger::Manual) {
                Ok(_) => ("Started. Its result will appear in the bot's chat when it's done.".to_string(), false),
                Err(e) => (e, true),
            };
            lock(&self.harness.state).status_toast = Some(toast);
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("new_routine:") {
            let mut s = lock(&self.harness.state);
            for (id, value) in view::automations::editor_values(None, store::now_secs()) {
                ui.set_value(&id, value);
            }
            s.routine_form_when = "days".into();
            s.screen = Screen::EditRoutine { bot_id: bot_id.to_string(), routine_id: None };
            return true;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("edit_routine:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let list = s.routines_for(bot_id);
            let Some(routine) = list.iter().find(|r| r.id == routine_id) else { return true };
            let values = view::automations::editor_values(Some(routine), store::now_secs());
            if let Some((_, kind)) = values.iter().find(|(id, _)| id == "rt_when") {
                s.routine_form_when = kind.as_str().unwrap_or("days").to_string();
            }
            for (id, value) in values {
                ui.set_value(&id, value);
            }
            s.screen = Screen::EditRoutine { bot_id: bot_id.to_string(), routine_id: Some(routine_id.to_string()) };
            return true;
        }
        if let Some(rest) = action.strip_prefix("save_routine:") {
            let (bot_id, routine_id) = match rest.split_once(':') {
                Some((b, r)) => (b, Some(r)),
                None => (rest, None),
            };
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let now = store::now_secs();
            let mut list = routines::load_routines(&store, bot_id);
            let base = match routine_id {
                Some(id) => list.iter().find(|r| r.id == id).cloned(),
                None => Some(RoutineSpec { enabled: true, created_secs: now, ..RoutineSpec::default() }),
            };
            let Some(base) = base else { return true };
            match routine_from_form(values, base, now) {
                Ok(mut routine) => {
                    if routine.id.is_empty() {
                        routine.id = routines::new_routine_id(&list, &routine.name);
                    }
                    let is_webhook = val_str(values, "rt_when") == "webhook";
                    let mut created_secret = None;
                    if is_webhook {
                        if routine.webhook_id.is_none() {
                            let (hid, sec, verifier) = ingress::webhooks::generate_credentials();
                            routine.webhook_id = Some(hid);
                            routine.webhook_secret_hash = Some(verifier);
                            created_secret = Some(sec);
                        }
                        routine.when = None;
                        routine.reschedule(now);
                    } else {
                        routine.webhook_id = None;
                        routine.webhook_secret_hash = None;
                    }
                    let next = routine.next_run_secs.map(|at| routines::format_when(at, now));
                    let message = match next {
                        Some(next) => format!("Saved “{}”: {} · next run {next}.", routine.name, routine.schedule),
                        None => format!("Saved “{}”: {}.", routine.name, routine.schedule),
                    };
                    let saved_hook_id = routine.webhook_id.clone();
                    match list.iter().position(|r| r.id == routine.id) {
                        Some(i) => list[i] = routine,
                        None => list.push(routine),
                    }
                    s.status_toast = Some(match routines::save_routines(&store, bot_id, &list) {
                        Ok(()) => {
                            s.screen = Screen::Automations;
                            (message, false)
                        }
                        Err(e) => (e, true),
                    });
                    drop(s);
                    if let (Some(hid), Some(sec)) = (saved_hook_id, created_secret) {
                        let port = self.harness.ensure_webhook_server().unwrap_or_else(|| self.harness.webhook_port());
                        lock(&self.harness.state).last_webhook_secret_banner =
                            Some(ingress::webhooks::format_secret_banner(port, &hid, &sec));
                    }
                }
                Err(e) => s.status_toast = Some((e, true)),
            }
            return true;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("rotate_webhook:").and_then(|r| r.split_once(':')) {
            let port = self.harness.ensure_webhook_server().unwrap_or_else(|| self.harness.webhook_port());
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let mut list = routines::load_routines(&store, bot_id);
            if let Some(r) = list.iter_mut().find(|r| r.id == routine_id) {
                let (hid, sec, verifier) = ingress::webhooks::generate_credentials();
                r.webhook_id = Some(hid.clone());
                r.webhook_secret_hash = Some(verifier);
                r.revision += 1;
                r.updated_secs = store::now_secs();
                r.reschedule(r.updated_secs);
                if let Err(e) = routines::save_routines(&store, bot_id, &list) {
                    s.status_toast = Some((e, true));
                } else {
                    s.last_webhook_secret_banner = Some(ingress::webhooks::format_secret_banner(port, &hid, &sec));
                    s.screen = Screen::Automations;
                    s.status_toast = Some(("Rotated webhook address and secret (copy the new secret once).".into(), false));
                }
            }
            return true;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("toggle_routine:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            let now = store::now_secs();
            let mut list = routines::load_routines(&store, bot_id);
            let Some(r) = list.iter_mut().find(|r| r.id == routine_id) else { return true };
            if !r.enabled && r.is_done(now) {
                s.status_toast = Some(("That time is already past. Edit the automation and choose a later one.".into(), true));
                return true;
            }
            r.enabled = !r.enabled;
            r.revision += 1;
            r.updated_secs = now;
            r.reschedule(now);
            let message = match (r.enabled, r.next_run_secs) {
                (true, Some(next)) => format!("“{}” is on: next run {}.", r.name, routines::format_when(next, now)),
                (true, None) => format!("“{}” is on.", r.name),
                (false, _) => format!("“{}” is paused.", r.name),
            };
            s.status_toast = Some(match routines::save_routines(&store, bot_id, &list) {
                Ok(()) => (message, false),
                Err(e) => (e, true),
            });
            return true;
        }
        if let Some((bot_id, routine_id)) = action.strip_prefix("ask_delete_routine:").and_then(|r| r.split_once(':')) {
            let name = lock(&self.harness.state).routines_for(bot_id).into_iter().find(|r| r.id == routine_id).map(|r| r.name).unwrap_or_default();
            let harness = Arc::clone(&self.harness);
            let (bot_id, routine_id) = (bot_id.to_string(), routine_id.to_string());
            editor::confirm(
                &format!("Delete the automation “{name}”?"),
                "It stops running, and its run log goes with it. The bot's chats keep what it already posted.",
                &["Delete", "Cancel"],
                move |choice| {
                    if choice.as_deref() != Some("Delete") {
                        return;
                    }
                    // A run of it that's working stops first.
                    let working: Vec<String> = lock(&harness.state).run_lanes.iter().filter(|(_, l)| l.routine_id == routine_id).map(|(k, _)| k.clone()).collect();
                    for key in working {
                        harness.end_run(&key, RunEnd::Cancelled("Its automation was deleted.".into()));
                    }
                    let mut s = lock(&harness.state);
                    let store = s.store.clone();
                    let mut list = routines::load_routines(&store, &bot_id);
                    list.retain(|r| r.id != routine_id);
                    let mut runs = routines::load_runs(&store, &bot_id);
                    for run in runs.iter().filter(|r| r.routine_id == routine_id) {
                        let _ = std::fs::remove_file(routines::run_transcript_path(&store, &bot_id, &run.id));
                    }
                    runs.retain(|r| r.routine_id != routine_id);
                    let saved = routines::save_routines(&store, &bot_id, &list).and_then(|()| routines::save_runs(&store, &bot_id, &mut runs));
                    s.status_toast = Some(match saved {
                        Ok(()) => (format!("Deleted “{name}”."), false),
                        Err(e) => (e, true),
                    });
                    if matches!(s.screen, Screen::EditRoutine { .. }) {
                        s.screen = Screen::Automations;
                    }
                    drop(s);
                    harness.request_render();
                },
            );
            ui.skip_render();
            return true;
        }
        if let Some((bot_id, run_id)) = action.strip_prefix("open_run:").and_then(|r| r.split_once(':')) {
            let mut s = lock(&self.harness.state);
            s.status_toast = None;
            s.screen = Screen::Run { bot_id: bot_id.to_string(), run_id: run_id.to_string() };
            // Opening a run that went wrong is seeing it.
            let store = s.store.clone();
            let mut runs = routines::load_runs(&store, bot_id);
            if let Some(run) = runs.iter_mut().find(|r| r.id == run_id && r.is_problem()) {
                run.seen = true;
                let _ = routines::save_runs(&store, bot_id, &mut runs);
                s.automation_problems = s.automation_problems.saturating_sub(1);
            }
            return true;
        }
        if let Some((bot_id, run_id)) = action.strip_prefix("stop_run:").and_then(|r| r.split_once(':')) {
            let key = run_lane_key(run_id);
            if lock(&self.harness.state).run_lanes.contains_key(&key) {
                self.harness.end_run(&key, RunEnd::Cancelled("Stopped by you.".into()));
            } else {
                // Not started yet: it won't.
                let store = lock(&self.harness.state).store.clone();
                let mut runs = routines::load_runs(&store, bot_id);
                if let Some(run) = runs.iter_mut().find(|r| r.id == run_id && r.status == RunStatus::Queued) {
                    run.status = RunStatus::Cancelled;
                    run.error = Some("Stopped by you.".into());
                    run.finished_secs = Some(store::now_secs());
                    run.seen = true;
                    let _ = routines::save_runs(&store, bot_id, &mut runs);
                }
            }
            return true;
        }
        if let Some((bot_id, change_id)) = action.strip_prefix("undo_change:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            if change_id.starts_with("chg-") {
                match store::changes::undo_change(&store, bot_id, change_id) {
                    Ok((line, restart_target)) => {
                        for id in std::iter::once(bot_id).chain(restart_target.as_deref()) {
                            store::profile_versions::note(&store, id, "Undo");
                        }
                        if let Some(target_id) = restart_target {
                            self.harness.restart_bot_session(&target_id);
                        }
                        let mut s = lock(&self.harness.state);
                        s.reload_from_disk();
                        mark_change_undone(&mut s, bot_id, change_id);
                        s.status_toast = Some((line, false));
                    }
                    Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
                }
            } else {
                let mut s = lock(&self.harness.state);
                match routines::undo_change(&store, bot_id, change_id, store::now_secs()) {
                    Ok(line) => {
                        mark_change_undone(&mut s, bot_id, change_id);
                        s.status_toast = Some((line, false));
                    }
                    Err(e) => s.status_toast = Some((e, true)),
                }
            }
            return true;
        }
        if let Some(dept) = action.strip_prefix("export_dept:") {
            let store = lock(&self.harness.state).store.clone();
            let matching: Vec<_> = lock(&self.harness.state)
                .bots
                .iter()
                .filter(|b| !b.archived && b.department.eq_ignore_ascii_case(dept))
                .cloned()
                .collect();
            match playbook::export_template_folder(&store, dept, &matching) {
                Ok(report) => {
                    let mut s = lock(&self.harness.state);
                    s.share_card = Some(crate::state::ShareCard::new(dept, report));
                    s.screen = Screen::PlaybookImport;
                }
                Err(e) => lock(&self.harness.state).status_toast = Some((e, true)),
            }
            return true;
        }
        false
    }
}
