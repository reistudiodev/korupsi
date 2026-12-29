use crate::*;

impl KorupsiBotPlugin {
    /// The bot's browser: preview, tabs, control and profiles. True when `action` was one of these.
    pub(crate) fn browser_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if action == "toggle_browser_preview_active" {
            let active_id = {
                let s = lock(&self.harness.state);
                s.active_chat_bot_id().map(str::to_string).or_else(|| s.last_bot_id.clone())
            };
            if let Some(bot_id) = active_id {
                let now_open = {
                    let mut s = lock(&self.harness.state);
                    // Ensure the bot has at least the built-in browser enabled when the user opens Screen.
                    if s.bot(&bot_id).is_some_and(|b| b.chrome_profile.as_deref().is_none_or(|p| p.trim().is_empty())) {
                        s.update_bot(&bot_id, |b| b.chrome_profile = Some(crate::browser::BUILTIN_PROFILE.to_string()));
                    }
                    let live = s.live.entry(bot_id.clone()).or_default();
                    if live.browser_popped_out {
                        drop(s);
                        self.harness.pop_in_browser(&bot_id);
                        return true;
                    }
                    live.browser_preview_open = !live.browser_preview_open;
                    if !live.browser_preview_open {
                        live.browser_fullscreen = false;
                    }
                    live.browser_preview_open
                };
                if now_open {
                    self.harness.start_browser_preview_ticker(&bot_id);
                }
            }
            return true;
        }
        if action == "open_builtin_browser_active" {
            let active = {
                let s = lock(&self.harness.state);
                s.active_chat_bot_id().map(str::to_string).or_else(|| s.last_bot_id.clone())
            };
            if let Some(bot_id) = active {
                self.harness.pop_out_browser(&bot_id);
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("browser_pop_in:") {
            self.harness.pop_in_browser(bot_id);
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_browser_preview:") {
            let now_open = {
                let mut s = lock(&self.harness.state);
                let live = s.live.entry(bot_id.to_string()).or_default();
                if live.browser_popped_out {
                    drop(s);
                    self.harness.pop_in_browser(bot_id);
                    return true;
                }
                live.browser_preview_open = !live.browser_preview_open;
                if !live.browser_preview_open {
                    live.browser_fullscreen = false;
                }
                live.browser_preview_open
            };
            if now_open {
                self.harness.start_browser_preview_ticker(bot_id);
            }
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("toggle_browser_fullscreen:") {
            let mut s = lock(&self.harness.state);
            let live = s.live.entry(bot_id.to_string()).or_default();
            live.browser_preview_open = true;
            live.browser_fullscreen = !live.browser_fullscreen;
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("new_browser_tab:") {
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || {
                match h.browser.new_tab(&bid, &tab_key, &profile, &store_root, None) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return true;
        }
        if let Some((bot_id, target_id)) = action.strip_prefix("switch_browser_tab:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let tid = target_id.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.switch_tab(&tab_key, &tid);
                h.refresh_browser_preview(&bid);
            });
            return true;
        }
        if let Some((bot_id, target_id)) = action.strip_prefix("close_browser_tab_id:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let tid = target_id.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.close_tab_by_id(&tab_key, &tid);
                h.refresh_browser_preview(&bid);
            });
            return true;
        }
        if let Some((bot_id, url)) = action.strip_prefix("browser_go_url:").and_then(|r| r.split_once(':')) {
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let target_url = url.to_string();
            std::thread::spawn(move || {
                match h.browser.navigate(&bid, &tab_key, &profile, &store_root, &target_url) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("browser_go:") {
            let url = val_str(values, "browser_url_input");
            let (tab_key, profile, store_root) = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                let prof = bot.chrome_profile.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (format!("chat:{bot_id}:{}", bot.thread_id), prof, s.store.root().to_path_buf())
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || {
                match h.browser.navigate(&bid, &tab_key, &profile, &store_root, &url) {
                    Ok(()) => h.refresh_browser_preview(&bid),
                    Err(e) => {
                        lock(&h.state).status_toast = Some((e, true));
                        h.request_render();
                    }
                }
            });
            return true;
        }
        if let Some((bot_id, nav_cmd)) = action.strip_prefix("browser_nav:").and_then(|r| r.split_once(':')) {
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            let cmd = nav_cmd.to_string();
            std::thread::spawn(move || {
                let _ = h.browser.nav_action(&tab_key, &cmd);
                h.refresh_browser_preview(&bid);
            });
            return true;
        }
        if let Some((bot_id, input)) = action.strip_prefix("browser_input:").and_then(|r| r.split_once(':')) {
            // Only while the person holds the browser: the bot's own turn
            // must not be interleaved with stray clicks.
            let Some(input) = browser::session::UserInput::parse(input).filter(|_| self.harness.browser.is_control_held(bot_id)) else { return true };
            let tab_key = {
                let s = lock(&self.harness.state);
                let Some(bot) = s.bot(bot_id) else { return true };
                format!("chat:{bot_id}:{}", bot.thread_id)
            };
            let tx = self.browser_input.get_or_insert_with(|| spawn_browser_input_worker(Arc::clone(&self.harness)));
            let _ = tx.send((bot_id.to_string(), tab_key, input));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("refresh_browser_preview:") {
            let h = Arc::clone(&self.harness);
            let bid = bot_id.to_string();
            std::thread::spawn(move || h.refresh_browser_preview(&bid));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("take_browser_control:") {
            self.harness.browser.set_control_held(bot_id, true);
            let mut s = lock(&self.harness.state);
            s.live.entry(bot_id.to_string()).or_default().browser_control_held = true;
            // The chat's "You have control" banner says it (and stays until Return to Bot).
            s.status_toast = None;
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("release_browser_control:") {
            self.harness.browser.set_control_held(bot_id, false);
            let mut s = lock(&self.harness.state);
            s.live.entry(bot_id.to_string()).or_default().browser_control_held = false;
            s.status_toast = Some(("Returned browser control to the bot.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("open_builtin_browser:") {
            self.harness.pop_out_browser(bot_id);
            return true;
        }
        if let Some(pid) = action.strip_prefix("open_shared_browser:") {
            let store_root = lock(&self.harness.state).store.root().to_path_buf();
            let profile = format!("{}{pid}", crate::browser::BUILTIN_SHARED_PREFIX);
            let h = Arc::clone(&self.harness);
            std::thread::spawn(move || {
                match h.browser.open_builtin_window(&store_root, "", &profile, None) {
                    Ok(()) => lock(&h.state).status_toast = Some(("Opened shared browser profile window (logins & cookies are saved for every bot using it).".into(), false)),
                    Err(e) => lock(&h.state).status_toast = Some((e, true)),
                }
                h.request_render();
            });
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("close_builtin_browser:") {
            let (store_root, profile) = {
                let s = lock(&self.harness.state);
                let prof = s
                    .bot(bot_id)
                    .and_then(|b| b.chrome_profile.clone())
                    .filter(|p| crate::browser::is_builtin_profile(p))
                    .unwrap_or_else(|| crate::browser::BUILTIN_PROFILE.to_string());
                (s.store.root().to_path_buf(), prof)
            };
            let (pool_key, _) = crate::browser::builtin_profile_key_and_dir(&store_root, bot_id, &profile);
            // Closed for good: the window watcher doesn't bring it back.
            lock(&self.harness.state).live.entry(bot_id.to_string()).or_default().browser_popped_out = false;
            self.harness.browser.stop_builtin(&pool_key);
            self.harness.browser.forget_profile(&profile);
            lock(&self.harness.state).status_toast = Some(("Closed built-in browser.".into(), false));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("create_browser_profile:") {
            let field = if bot_id.is_empty() { "settings_browser_profile_name" } else { "new_browser_profile_name" };
            let name = val_str(values, field).trim().to_string();
            if name.is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter a name for the shared browser profile.".into(), true));
                return true;
            }
            let id = store::sanitize_slug(&name);
            let mut s = lock(&self.harness.state);
            if !s.config.browser_profiles.iter().any(|p| p.id == id) {
                s.config.browser_profiles.push(store::BrowserProfileSpec { id: id.clone(), name: name.clone() });
                let cfg = s.config.clone();
                let _ = s.store.save_config(&cfg);
            }
            if !bot_id.is_empty() {
                let prof_val = format!("{}{id}", crate::browser::BUILTIN_SHARED_PREFIX);
                s.update_bot(bot_id, |b| b.chrome_profile = Some(prof_val));
                drop(s);
                self.harness.restart_bot_session(bot_id);
                lock(&self.harness.state).status_toast = Some((format!("Created and assigned shared browser profile “{name}”."), false));
            } else {
                s.status_toast = Some((format!("Created shared browser profile “{name}”."), false));
            }
            ui.set_value(field, "");
            return true;
        }
        if let Some(pid) = action.strip_prefix("ask_delete_browser_profile:") {
            lock(&self.harness.state).confirm_profile_delete = Some(pid.to_string());
            return true;
        }
        if action == "cancel_delete_browser_profile" {
            lock(&self.harness.state).confirm_profile_delete = None;
            return true;
        }
        if let Some(pid) = action.strip_prefix("delete_browser_profile:") {
            let safe = store::sanitize_slug(pid);
            let target_val = format!("{}{safe}", crate::browser::BUILTIN_SHARED_PREFIX);
            // Its window, if popped out, closes for good (not back to the panel).
            {
                let mut s = lock(&self.harness.state);
                s.confirm_profile_delete = None;
                let users: Vec<String> = s.bots.iter().filter(|b| b.chrome_profile.as_deref() == Some(target_val.as_str())).map(|b| b.id.clone()).collect();
                for bid in &users {
                    let live = s.live.entry(bid.clone()).or_default();
                    live.browser_popped_out = false;
                    live.browser_control_held = false;
                    self.harness.browser.set_control_held(bid, false);
                }
            }
            self.harness.browser.stop_builtin(&format!("shared:{safe}"));
            self.harness.browser.forget_profile(&target_val);
            let mut s = lock(&self.harness.state);
            let name = s.config.browser_profiles.iter().find(|p| p.id == safe).map_or(safe.clone(), |p| p.name.clone());
            let profile_dir = s.store.root().join("browser-profiles").join(&safe);
            let _ = std::fs::remove_dir_all(&profile_dir);
            s.config.browser_profiles.retain(|p| p.id != safe);
            let cfg = s.config.clone();
            let _ = s.store.save_config(&cfg);
            // Its bots keep a browser: their own built-in one.
            let affected: Vec<String> = s
                .bots
                .iter()
                .filter(|b| b.chrome_profile.as_deref() == Some(target_val.as_str()))
                .map(|b| b.id.clone())
                .collect();
            for bid in &affected {
                s.update_bot(bid, |b| b.chrome_profile = Some(crate::browser::BUILTIN_PROFILE.to_string()));
            }
            s.status_toast = Some((
                match affected.len() {
                    0 => format!("Deleted shared profile “{name}”."),
                    n => format!("Deleted shared profile “{name}” — {n} bot(s) now use their own Built-in Browser."),
                },
                false,
            ));
            return true;
        }
        if let Some(bot_id) = action.strip_prefix("set_chrome_profile:") {
            let pick = val_str(values, "profile_chrome").trim().to_string();
            // The engine lists its tools once: restart it so the browser tools come or go.
            self.harness.restart_bot_session(bot_id);
            if !crate::browser::is_builtin_profile(&pick) {
                self.harness.browser.stop_builtin(&format!("bot:{bot_id}"));
            }
            let mut s = lock(&self.harness.state);
            let store = s.store.clone();
            if let Some(bot) = s.bot_mut(bot_id) {
                bot.chrome_profile = (!pick.is_empty()).then(|| pick.clone());
                let clone = bot.clone();
                let _ = roster::save_bot(&store, &clone);
            }
            let toast = if pick.is_empty() {
                "Browser off for this bot.".into()
            } else if pick == crate::browser::BUILTIN_PROFILE {
                "This bot now uses its own Built-in Browser profile.".into()
            } else if let Some(pid) = pick.strip_prefix(crate::browser::BUILTIN_SHARED_PREFIX) {
                let pname = s.config.browser_profiles.iter().find(|p| p.id == pid).map_or(pid, |p| p.name.as_str());
                format!("This bot now uses shared browser profile “{pname}”.")
            } else {
                format!("This bot now browses in Chrome profile “{pick}”.")
            };
            s.status_toast = Some((toast, false));
            return true;
        }
        false
    }
}
