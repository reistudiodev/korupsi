//! What a window's callbacks do, by area; `open_window` wires each.

use crate::*;

/// The plugin panel: its width, redraws, timers, and the panel's own actions.
pub(crate) fn wire_plugin_panel(app: &AppWindow, state: &Rc<RefCell<State>>) {
    {
        // Its width, as last dragged (settings folder, panel.json).
        let panel_file = recent::settings_dir().map(|d| d.join("panel.json"));
        if let Some(w) = panel_file
            .as_ref()
            .and_then(|f| std::fs::read_to_string(f).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["width"].as_f64())
        {
            app.set_plugin_width(w.clamp(300.0, 700.0) as f32);
        }
        app.on_plugin_width_changed(in_window!(move |w| {
            if let Some(f) = panel_file.as_ref() {
                let _ = f.parent().map(std::fs::create_dir_all);
                let _ = std::fs::write(f, serde_json::json!({ "width": w }).to_string());
            }
        }));
        let weak = app.as_weak();
        // Redrawn once for any number of plugin messages in a frame (a
        // streamed reply sends 30 a second); while the chat is being
        // scrolled, at most every 100 ms, as the macOS chat list.
        // `ui:chatLog`-only batches take the fast path without disk I/O or
        // rebuilding sidebar/inspector models.
        let pending = Rc::new(Cell::new(false));
        let pending_full = Rc::new(Cell::new(false));
        plugins::on_change(move |full| {
            if full {
                pending_full.set(true);
            }
            if pending.replace(true) {
                return;
            }
            let scrolling = CHAT.with(|c| c.borrow().scrolling());
            let wait = std::time::Duration::from_millis(if scrolling { 100 } else { 8 });
            let (weak, pending, pending_full) = (weak.clone(), pending.clone(), pending_full.clone());
            slint::Timer::single_shot(wait, in_window!(move || {
                pending.set(false);
                let full = pending_full.replace(false);
                if let Some(app) = weak.upgrade() {
                    if !full && refresh_chat_log_only(&app) {
                        return;
                    }
                    refresh_plugin_panel(&app);
                    refresh_settings(&app);
                }
            }));
        });
        // A log change the plugin didn't announce (or one lost).
        let poll = slint::Timer::default();
        let weak_poll = app.as_weak();
        poll.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), in_window!(move || {
            // A snoozed conversation's time came: listed again.
            let wake = VIBE_NEXT_WAKE.with(Cell::get);
            if wake > 0.0 && vibe::now() >= wake {
                if let Some(app) = weak_poll.upgrade() {
                    LAST_VIBE_CHATS_KEY.with(|k| *k.borrow_mut() = None);
                    refresh_plugin_panel(&app);
                }
            }
            if chat_log::changed() {
                if let Some(app) = weak_poll.upgrade() {
                    if !refresh_chat_log_only(&app) {
                        refresh_plugin_panel(&app);
                    }
                }
            }
        }));
        keep_timer(poll);
        // The gutter's change bars, a beat after typing stops.
        let gutter_timer = slint::Timer::default();
        let (weak, gutter_state) = (app.as_weak(), state.clone());
        let blame_seen: RefCell<Option<(PathBuf, bool)>> = RefCell::new(None);
        gutter_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), in_window!(move || {
            let Some(app) = weak.upgrade() else { return };
            // No editor is visible in Vibe or Agent mode.
            if current_mode(&app) != WorkspaceMode::LockIn {
                return;
            }
            let Ok(mut s) = gutter_state.try_borrow_mut() else { return };
            if s.editor().id.is_none() {
                return;
            }
            let bars = s.editor_mut().update_git_marks();
            let blame = s.inline_blame && s.editor_mut().update_blame();
            // Blame annotations: redrawn once the file's blame is read.
            let annotated: Option<(PathBuf, bool)> = if s.blame_gutter { s.editor().path.clone() } else { None }.map(|p| {
                let ready = matches!(git_gutter::file_blame(&p), Some(Some(_)));
                (p, ready)
            });
            let annotations = annotated != blame_seen.replace(annotated.clone());
            if bars || blame || annotations {
                refresh_editor(&app, &s);
            }
            // Inlay hints, asked for once the text settles (the request is
            // sent with `State` free: its answer redraws).
            let e = s.editor();
            let file = e.path.clone().zip(e.id).map(|(p, id)| (p, id, e.rope()));
            drop(s);
            inlay::update(&app, &gutter_state, file);
        }));
        keep_timer(gutter_timer);
        // Files changed outside the app (an agent, git, a build).
        let watch_timer = slint::Timer::default();
        let (weak, watch_state) = (app.as_weak(), state.clone());
        watch_timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), in_window!(move || {
            if let Some(app) = weak.upgrade() {
                watch_workspace(&app, &watch_state);
            }
        }));
        keep_timer(watch_timer);
        let (weak, open_state) = (app.as_weak(), state.clone());
        app.on_plugin_open(in_window!(move |name| open_plugin(&weak.unwrap(), &open_state, name.as_str())));
        let (weak, filter_state) = (app.as_weak(), state.clone());
        app.on_plugin_filter_edited(in_window!(move || refresh_plugins(&weak.unwrap(), &mut filter_state.borrow_mut())));
        let (weak, menu_state) = (app.as_weak(), state.clone());
        app.on_plugin_menu_act(in_window!(move |act, name| plugin_menu_act(&weak.unwrap(), &menu_state, act.as_str(), name.as_str())));
        let weak = app.as_weak();
        app.on_plugin_close(in_window!(move || {
            plugins::with(|p| p.close());
            weak.unwrap().set_plugin_shown(false);
        }));
        let (weak, decide_state) = (app.as_weak(), state.clone());
        app.on_plugin_decide(in_window!(move |allow| {
            let root = decide_state.borrow().root.clone();
            plugins::with(|p| p.decide(allow, &root));
            refresh_plugin_panel(&weak.unwrap());
        }));
        let (weak, link_state) = (app.as_weak(), state.clone());
        app.on_plugin_action(in_window!(move |action| {
            let action = action.as_str();
            if action == plugin_view::CLOSE_MENUS {
                plugins::with(|p| p.close_menus());
            } else if action == plugin_view::DICTATE {
                // After the click gave the composer focus.
                slint::Timer::single_shot(Duration::from_millis(60), dictation::start);
                return;
            } else if action == plugin_view::DICTATE_DOWN || action == plugin_view::DICTATE_UP {
                return microphone(&weak.unwrap(), action == plugin_view::DICTATE_DOWN);
            } else if let Some(rest) = action.strip_prefix(plugin_view::OPEN_IN) {
                // Open in ▸ from a plugin's menu: its path (from the
                // workspace, "#L12" for a line) in the editor picked.
                let Some((target, editor)) = rest.rsplit_once('\n') else { return };
                let (file, line) = match target.rsplit_once("#L") {
                    Some((f, n)) if n.parse::<usize>().is_ok() => (f, n.parse().ok()),
                    _ => (target, None),
                };
                let full = link_state.borrow().root.join(file);
                return open_in_editor(&weak.unwrap(), editor, &full, line);
            } else if let Some(url) = action.strip_prefix(plugin_view::LINK) {
                return follow_link(&weak.unwrap(), &link_state, url);
            } else if let Some(text) = action.strip_prefix(plugin_view::COPY) {
                if let Ok(mut cb) = arboard::Clipboard::new() {
                    let _ = cb.set_text(text.to_owned());
                }
                return;
            } else if let Some(text) = action.strip_prefix("\u{1}code-insert:") {
                let app = weak.unwrap();
                let mut s = link_state.borrow_mut();
                if s.editor().id.is_some() {
                    s.editor_mut().insert(text);
                    s.status = "Inserted code block at cursor".into();
                    refresh_editor(&app, &s);
                } else {
                    app.set_status("Open a file first to insert code".into());
                }
                return;
            } else if let Some(text) = action.strip_prefix("\u{1}code-apply:") {
                let app = weak.unwrap();
                let (root, path, original, proposed) = {
                    let s = link_state.borrow();
                    let e = s.editor();
                    let Some(path) = e.path.clone() else {
                        app.set_status("Open a file first to apply code".into());
                        return;
                    };
                    let full = e.rope().to_string();
                    let proposed = if let Some((a, b)) = e.selection() {
                        let rope = e.rope();
                        let len = rope.len_chars();
                        let (a, b) = (a.min(len), b.min(len));
                        format!("{}{}{}", rope.slice(..a), text, rope.slice(b..))
                    } else {
                        text.to_string()
                    };
                    (s.root.clone(), path, full, proposed)
                };
                let title = format!(
                    "Apply Code to {}",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
                );
                plugin_editor::open_local_diff(&app, &root, path, title, original, proposed);
                return;
            } else if action == "open_host_settings" {
                // The chat's gear: the window's Settings on its Engine page,
                // for the chat's own engine, not a second settings screen.
                plugins::with(|p| p.close_menus());
                return open_engine_settings(&weak.unwrap(), settings::Cat::Engine);
            } else if let Some(engine) = action.strip_prefix("engine_settings:") {
                // The chat's engine menu, on one that can't run yet:
                // Settings ▸ Engine for it, where it's installed or set up.
                plugins::with(|p| p.close_menus());
                let app = weak.unwrap();
                open_engine_settings(&app, settings::Cat::Engine);
                SETTINGS.with(|p| p.borrow_mut().engine = engine.to_owned());
                return refresh_settings(&app);
            } else if action == "open_host_customize" {
                // Its Customize button: the window's Settings ▸ Customize.
                plugins::with(|p| p.close_menus());
                return open_engine_settings(&weak.unwrap(), settings::Cat::Plugins);
            } else if action == "open_host_usage" {
                // Its Plan & Usage button: in an isolated window, open
                // isolated Plan & Usage in Settings; otherwise the host sheet.
                plugins::with(|p| p.close_menus());
                if workspace_fs::is_active() {
                    return open_engine_settings(&weak.unwrap(), settings::Cat::IsoUsage);
                }
                return open_sheet(&weak.unwrap(), "usage");
            } else if matches!(action, "auth_login_claudeai" | "auth_login_console") && workspace_fs::is_active() {
                // In an isolated window, never open host Terminal for Claude login:
                // sign in inside Settings → Account & Plan (container-only).
                plugins::with(|p| p.close_menus());
                let app = weak.unwrap();
                open_engine_settings(&app, settings::Cat::Account);
                SETTINGS.with(|p| p.borrow_mut().engine = "claude".to_owned());
                return refresh_settings(&app);
            } else if let Some(path) = action.strip_prefix(plugin_view::TOGGLE) {
                plugins::with(|p| p.toggle_expanded(path));
            } else if let Some(rest) = action.strip_prefix(plugin_view::FLIP) {
                // A toggle: its new value, then its onChange.
                let mut parts = rest.split('\0');
                let (id, on_change, on) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                plugins::with(|p| {
                    p.set_value(id, serde_json::Value::Bool(on == "1"));
                    if !on_change.is_empty() {
                        p.action(on_change);
                    }
                });
            } else if let Some(rest) = action.strip_prefix(plugin_view::PICK) {
                let mut parts = rest.split('\0');
                let (id, value, on_change) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
                plugins::with(|p| {
                    p.set_value(id, serde_json::Value::String(value.into()));
                    p.close_menus();
                    if !on_change.is_empty() {
                        p.action(on_change);
                    }
                });
            } else if !action.is_empty() {
                // A menu's item: the menu closes, as a pop-up does.
                plugins::with(|p| {
                    p.close_menus();
                    p.action(action);
                });
            }
            refresh_plugin_panel(&weak.unwrap());
        }));
        // The chat body scrolled or resized: only touch Slint models when the
        // visible window actually crosses a row boundary or `following` flips.
        let weak = app.as_weak();
        let viewport_sync_pending = Rc::new(Cell::new(false));
        app.on_plugin_viewport(in_window!(move |y, h, w, user| {
            let Some(app) = weak.upgrade() else { return };
            let (user, ask, following, window_changed, view_y) = CHAT.with(|c| {
                let mut c = c.borrow_mut();
                let user = c.viewport(y, h, w, user);
                let (top, bottom) = REACH.with(|r| r.borrow().clone());
                let mut ask = None;
                if user && !top.is_empty() && !c.asked_older && c.y < c.h && c.total() > c.h {
                    c.asked_older = true;
                    ask = Some(top);
                } else if user && c.following && !bottom.is_empty() && !c.asked_newer {
                    c.asked_newer = true;
                    ask = Some(bottom);
                }
                let window_changed = c.next_window() != c.window;
                (user, ask, c.following, window_changed, c.y)
            });
            if app.get_plugin_following() != following {
                app.set_plugin_following(following);
            }
            if app.get_plugin_view_y() != view_y {
                app.set_plugin_view_y(view_y);
            }
            if user {
                if window_changed {
                    sync_body(&app, &[], false);
                } else {
                    ensure_prewarm(&app);
                }
            } else if window_changed && !viewport_sync_pending.replace(true) {
                // Our own scroll (a row's height held the view): rows are
                // built next turn. Built now, they'd report their heights,
                // scroll again and build more within the same frame, until
                // Slint gives up and draws it half laid out (rows on top of
                // each other, the view jumping for a frame).
                let (weak, pending) = (weak.clone(), viewport_sync_pending.clone());
                slint::Timer::single_shot(std::time::Duration::ZERO, in_window!(move || {
                    pending.set(false);
                    if let Some(app) = weak.upgrade() {
                        sync_body(&app, &[], false);
                    }
                }));
            }
            if let Some(action) = ask {
                plugins::with(|p| p.action(&action));
            }
        }));
        // Where the chat body is, for selecting its rows by a drag, and
        // the composer's inset (where the Quote bar ends).
        app.on_plugin_body_rect(in_window!(move |x, y, w, h, side| {
            CHAT_SELECT.with(|s| {
                let mut s = s.borrow_mut();
                s.body = (x, y, w, h);
                s.quote_right = side;
            });
        }));
        // A built row's height: coalesced per frame so K rows measuring in one
        // layout pass update `BODY_TOPS` and `scroll_delta` once instead of K times.
        let weak = app.as_weak();
        let height_flush_pending = Rc::new(Cell::new(false));
        app.on_plugin_row_height(in_window!(move |i, h| {
            let moved = CHAT.with(|c| {
                let mut c = c.borrow_mut();
                let stick = c.stick;
                c.measured(i.max(0) as usize, h, stick)
            });
            if !moved {
                return;
            }
            if !height_flush_pending.replace(true) {
                let (weak, pending) = (weak.clone(), height_flush_pending.clone());
                slint::Timer::single_shot(std::time::Duration::ZERO, in_window!(move || {
                    pending.set(false);
                    if let Some(app) = weak.upgrade() {
                        place_body(&app);
                        sync_body(&app, &[], false);
                    }
                }));
            }
        }));
        let (weak, input_state) = (app.as_weak(), state.clone());
        app.on_plugin_input(in_window!(move |id, value| {
            let root = input_state.borrow().root.clone();
            let picks = composer_complete::update(id.as_str(), value.as_str(), &root);
            if let Some(app) = weak.upgrade() {
                show_suggestions(&app, &picks);
            }
            let v = match value.as_str() {
                "true" => serde_json::Value::Bool(true),
                "false" => serde_json::Value::Bool(false),
                other => serde_json::Value::String(other.into()),
            };
            plugins::with(|p| p.set_value(id.as_str(), v));
        }));
        // Open in ▸: the code editors installed here (found once).
        let apps: Vec<SharedString> = open_in::editors().iter().map(|e| e.name.into()).collect();
        app.global::<OpenIn>().set_apps(ModelRc::new(VecModel::from(apps)));
        // Markdown help while typing.
        let weak = app.as_weak();
        app.global::<ComposerEdit>().on_newline(in_window!(move |text, cursor| {
            let Some(edit) = composer_edit::newline(text.as_str(), cursor.max(0) as usize) else { return false };
            if let Some(app) = weak.upgrade() {
                let g = app.global::<ComposerEdit>();
                g.set_text(edit.text.into());
                g.set_cursor(edit.cursor as i32);
            }
            true
        }));
        let weak = app.as_weak();
        app.global::<ComposerEdit>().on_indent(in_window!(move |text, cursor, out| {
            let Some(edit) = composer_edit::indent(text.as_str(), cursor.max(0) as usize, out) else { return false };
            if let Some(app) = weak.upgrade() {
                let g = app.global::<ComposerEdit>();
                g.set_text(edit.text.into());
                g.set_cursor(edit.cursor as i32);
            }
            true
        }));
        let suggest = app.global::<ComposerSuggest>();
        let weak = app.as_weak();
        suggest.on_pick(in_window!(move |text, index| {
            let expand = composer_complete::expand_action(index.max(0) as usize);
            let text = composer_complete::pick(text.as_str(), index.max(0) as usize);
            // `:skill`: the plugin puts the skill's text in its place.
            if let Some((id, action)) = expand {
                plugins::with(|p| {
                    p.set_value(&id, serde_json::Value::String(text.clone()));
                    p.action(&action);
                });
            }
            if let Some(app) = weak.upgrade() {
                app.global::<ComposerSuggest>().set_cursor(text.len() as i32);
            }
            text.into()
        }));
        let weak = app.as_weak();
        suggest.on_dismiss(in_window!(move || {
            composer_complete::clear();
            if let Some(app) = weak.upgrade() {
                show_suggestions(&app, &[]);
            }
        }));
        let weak = app.as_weak();
        let submit_state = state.clone();
        let weak_quote = app.as_weak();
        app.on_plugin_quote(in_window!(move || act_on_chat_selection(&weak_quote.unwrap(), SelAction::Quote)));
        let weak_quotes = app.as_weak();
        app.global::<ComposerQuotes>().on_remove(in_window!(move |n| {
            QUOTE_ATTACH.with(|q| {
                let mut q = q.borrow_mut();
                if let Ok(n) = usize::try_from(n) {
                    if n < q.1.len() {
                        q.1.remove(n);
                    }
                }
            });
            if let Some(app) = weak_quotes.upgrade() {
                show_quote_chips(&app);
            }
        }));
        app.on_plugin_submit(in_window!(move |id, action| {
            let root = submit_state.borrow().root.clone();
            let context_app = weak.upgrade();
            // Long quotes attached above the box go first, the comment under them.
            let quotes = QUOTE_ATTACH.with(|q| {
                let mut q = q.borrow_mut();
                if q.0 == id.as_str() { std::mem::take(&mut q.1) } else { Vec::new() }
            });
            plugins::with(|p| {
                if !quotes.is_empty() {
                    let typed = p.panel.as_ref().and_then(|panel| panel.values.get(id.as_str())).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
                    p.set_value(id.as_str(), serde_json::Value::String(chat_select::with_quotes(&quotes, &typed)));
                }
                if action.as_str() == "send" {
                    let typed = p
                        .panel
                        .as_ref()
                        .and_then(|panel| panel.values.get(id.as_str()))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    let ctx = resolve_host_mentions(&typed, &root);
                    if !ctx.is_empty() {
                        p.set_value("mentionContext", serde_json::Value::String(ctx));
                    }
                }
                // The chip's file / selection, unless clicked away.
                let context_key = format!("{id}Context");
                let reference = CONTEXT_REFERENCE.with(|r| r.borrow().clone());
                let with_context = action.as_str() == "send" && !reference.is_empty() && context_app.as_ref().is_some_and(|a| a.global::<ComposerCtx>().get_included());
                if with_context {
                    p.set_value(&context_key, serde_json::Value::String(reference));
                }
                p.action(action.as_str());
                // Cleared here as the plugin would with ui:setValues.
                p.set_value(id.as_str(), serde_json::Value::String(String::new()));
                p.set_value("mentionContext", serde_json::Value::String(String::new()));
                if with_context {
                    p.set_value(&context_key, serde_json::Value::String(String::new()));
                }
            });
            if let Some(app) = context_app.as_ref() {
                app.global::<ComposerCtx>().set_included(true);
            }
            // Sending from the chat's composer shows the chat's end, where
            // the message goes (unless the plugin's setting says not).
            let to_end = COMPOSER_SCROLL.with(|c| {
                let c = c.borrow();
                c.1 && !c.0.is_empty() && c.0 == id.as_str()
            });
            if to_end {
                CHAT.with(|c| {
                    let mut c = c.borrow_mut();
                    if c.stick {
                        c.go_to(None);
                    }
                });
            }
            let app = weak.unwrap();
            refresh_plugin_panel(&app);
            if !quotes.is_empty() {
                show_quote_chips(&app);
            }
            if to_end {
                place_body(&app);
            }
        }));
    }
}

/// Plugins asking the editor: open, read, review a change, inline edits.
pub(crate) fn wire_plugin_requests(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Plugins asking the editor (open, read, review a change) ──────────
    {
        let (weak, request_state) = (app.as_weak(), state.clone());
        plugins::on_editor_request(move |instance, params| {
            if let Some(app) = weak.upgrade() {
                plugin_editor::handle(&app, &request_state, instance, params);
            }
        });
        let (weak, decide_state) = (app.as_weak(), state.clone());
        app.on_diff_decide(in_window!(move |choice| plugin_editor::decide(&weak.unwrap(), &decide_state, choice)));
        let weak = app.as_weak();
        app.on_diff_toggle_hunk(in_window!(move |hunk| plugin_editor::toggle_hunk(&weak.unwrap(), hunk)));
        // Inline Edit (⌘K) callbacks.
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_submit(in_window!(move |text| inline_edit::submit(&weak.unwrap(), &s_ie, text.as_str())));
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_accept(in_window!(move || inline_edit::accept(&weak.unwrap(), &s_ie)));
        let (weak, s_ie) = (app.as_weak(), state.clone());
        app.on_ie_reject(in_window!(move || inline_edit::reject(&weak.unwrap(), &s_ie)));
        let weak = app.as_weak();
        app.on_ie_retry(in_window!(move || inline_edit::retry(&weak.unwrap())));
        // Per-line review comments callbacks.
        let weak = app.as_weak();
        app.on_review_add_comment(in_window!(move |path, line, snippet, body| {
            let ln = line.max(1) as usize;
            inline_edit::add_comment(&weak.unwrap(), path.to_string(), ln, ln, snippet.to_string(), body.to_string());
        }));
        let (weak, s_rc) = (app.as_weak(), state.clone());
        app.on_review_send_comments(in_window!(move || {
            inline_edit::send_comments_to_makelar(&weak.unwrap(), &s_rc);
        }));
        // Fix with AI callbacks.
        let (weak, s_fix) = (app.as_weak(), state.clone());
        app.on_fix_problem_with_ai(in_window!(move |idx| fix_problem_with_ai(&weak.unwrap(), &s_fix, idx)));
        let (weak, s_tfix) = (app.as_weak(), state.clone());
        app.on_fix_terminal_with_ai(in_window!(move || fix_terminal_with_ai(&weak.unwrap(), &s_tfix)));
        // Browser Preview (CDP) callbacks.
        let weak = app.as_weak();
        app.on_bp_reload(in_window!(move |url| browser_preview::reload(&weak.unwrap(), url.as_str())));
        let weak = app.as_weak();
        app.on_bp_set_mobile(in_window!(move |m| browser_preview::set_mobile(&weak.unwrap(), m)));
        let weak = app.as_weak();
        app.on_bp_set_viewport(in_window!(move |v| browser_preview::set_viewport(&weak.unwrap(), v)));
        let (weak, s_srv) = (app.as_weak(), state.clone());
        app.on_bp_server_action(in_window!(move |action, name| {
            let root = s_srv.borrow().root.clone();
            browser_preview::server_action(&weak.unwrap(), &root, action.as_str(), name.as_str());
        }));
        let weak = app.as_weak();
        app.on_bp_open_interactive(in_window!(move || browser_preview::open_interactive(&weak.unwrap())));
        let (weak, s_bp) = (app.as_weak(), state.clone());
        app.on_bp_send_to_makelar(in_window!(move || browser_preview::send_to_makelar(&weak.unwrap(), &s_bp)));
        // The live page.
        app.on_bp_view_moved(in_window!(move |x, y, w, h| web_panel::moved(x, y, w, h)));
        let weak = app.as_weak();
        app.on_bp_nav(in_window!(move |what| web_panel::nav(&weak.unwrap(), what.as_str())));
        let weak = app.as_weak();
        app.on_bp_tab_action(in_window!(move |action, idx| browser_preview::tab_action(&weak.unwrap(), action.as_str(), idx)));
        let weak = app.as_weak();
        app.on_bp_profile_action(in_window!(move |action| browser_preview::profile_action(&weak.unwrap(), action.as_str())));
        app.on_bp_closed(in_window!(move || browser_preview::closed()));
        // Isolation Mode callbacks (Lock In & Vibe).
        let weak = app.as_weak();
        app.on_iso_browse(in_window!(move |kind| workspace_fs::browse_source(&weak.unwrap(), kind)));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_launch(in_window!(move |kind, src, net, img, custom| {
            let st = state_iso.clone();
            workspace_fs::launch(&weak.unwrap(), kind, src.as_str(), net, img, custom.as_str(), move |app, first_file| {
                // The window and its plugins work in an empty folder of the
                // session's, never the untrusted one: its `.mcp.json`, hooks
                // and files are read by nothing on this Mac. Its marker names
                // the container, for engines to run in.
                enter_isolated_folder(app, &st);
                show_isolated_workspace(app, &st, first_file);
                // The open plugin (Makelar Code) again, so it starts with the
                // container's environment: its engines check it (an engine
                // running on this Mac is refused) and its API engine's tools
                // run in the container.
                let root = st.borrow().root.clone();
                plugins::with(|p| p.restart(&root));
                // Activate the selected mode (Lock In or Vibe) so Makelar Code
                // opens immediately in Vibe mode with the isolated container.
                set_mode(app, &st, current_mode(app));
            });
        }));
        // The Network panel (workspace_fs.rs).
        let weak = app.as_weak();
        app.on_iso_net_answer(in_window!(move |host, allow, remember| workspace_fs::answer_network(&weak.unwrap(), &host, allow, remember)));
        let weak = app.as_weak();
        app.on_iso_net_flip(in_window!(move |host, allow| workspace_fs::flip_network(&weak.unwrap(), &host, allow)));
        let weak = app.as_weak();
        app.on_iso_net_mode(in_window!(move |mode| workspace_fs::set_network_mode(&weak.unwrap(), mode)));
        let weak = app.as_weak();
        app.on_iso_net_refresh(in_window!(move || workspace_fs::refresh_net_panel(&weak.unwrap())));
        let weak = app.as_weak();
        app.on_iso_net_clear(in_window!(move || workspace_fs::clear_network(&weak.unwrap())));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_copy_again(in_window!(move || {
            let st = state_iso.clone();
            workspace_fs::copy_again(&weak.unwrap(), move |app, first_file| show_isolated_workspace(app, &st, first_file));
        }));
        let (weak, state_iso) = (app.as_weak(), state.clone());
        app.on_iso_destroy(in_window!(move || {
            let app = weak.unwrap();
            let isolated_local = workspace_fs::destroy(&app);
            let restored_project = leave_isolated_folder(&app, &state_iso, isolated_local.as_deref());
            // Only restart plugins on the host workspace when returning to a
            // separate trusted project — never on the untrusted folder that
            // was just isolated and destroyed.
            if restored_project {
                let root = state_iso.borrow().root.clone();
                plugins::with(|p| p.restart(&root));
                refresh_plugin_panel(&app);
            } else {
                plugins::with(|p| p.close());
                refresh_plugin_panel(&app);
            }
        }));
    }
}

/// The menu bar and the explorer's clicks.
pub(crate) fn wire_menu_and_explorer(app: &AppWindow, state: &Rc<RefCell<State>>, perf_timer: &Rc<RefCell<Option<slint::Timer>>>) {
    // ── Menu bar ─────────────────────────────────────────────────────────
    {
        let (weak, state, perf_timer) = (app.as_weak(), state.clone(), perf_timer.clone());
        app.on_menu_action(in_window!(move |action| {
            let app = weak.unwrap();
            // Let the menu close (and the native one return) first.
            let (state, perf_timer, action) = (state.clone(), perf_timer.clone(), action.to_string());
            slint::Timer::single_shot(Duration::ZERO, in_window!(move || menu_action(&app, &state, &perf_timer, &action)));
        }));
    }

    // ── Explorer ─────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_file_clicked(in_window!(move |item| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let path = PathBuf::from(item.path.as_str());
            if item.is_dir {
                if let Some(rel) = workspace_fs::parse_iso_virtual_path(&path) {
                    workspace_fs::toggle_iso_dir(&rel);
                } else {
                    s.tree.toggle(&path);
                }
                refresh_files(&app, &s);
                return;
            }
            s.open_file(&path);
            app.set_selected_path(item.path.clone());
            refresh_editor(&app, &s);
        }));
    }
}

/// The editor: keys, text, scrolling, mouse, gutter and size.
pub(crate) fn wire_editor(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Editor ───────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_key(in_window!(move |text, ctrl, meta, shift, _alt| {
            if std::env::var_os("KORUPSI_DEBUG_KEYS").is_some() {
                eprintln!("key {:?} ctrl={ctrl} meta={meta} shift={shift} alt={_alt}", text.as_str());
            }
            let app = weak.unwrap();
            // The completion list takes ↑↓ ↩ ⇥ Esc while it's open.
            if assist::key(&app, &state, text.as_str(), ctrl || meta || _alt || shift) {
                return true;
            }
            // ⌃Space (Ctrl+Space): completions here.
            let control = if cfg!(target_os = "macos") { meta } else { ctrl };
            if control && text.as_str() == " " {
                assist::trigger(&app, &state, true);
                return true;
            }
            if let Some(action) = global_key(text.as_str(), command(ctrl, meta), meta, _alt, shift, true) {
                run_action(&app, &state, action);
                return true;
            }
            if command(ctrl, meta) && !shift && !_alt && text.eq_ignore_ascii_case("s") && format_before_save(&state) {
                format_document(&app, &state, true);
                return true;
            }
            if command(ctrl, meta) && !_alt {
                match text.as_str() {
                    "=" | "+" => {
                        editor_command(&app, &state, "zoom-in");
                        return true;
                    }
                    "-" | "_" => {
                        editor_command(&app, &state, "zoom-out");
                        return true;
                    }
                    "0" if !shift => {
                        editor_command(&app, &state, "zoom-reset");
                        return true;
                    }
                    "k" | "K" if !shift => {
                        inline_edit::open(&app, &state);
                        return true;
                    }
                    "l" | "L" if !shift && cfg!(target_os = "macos") => {
                        quote_editor_selection(&app, &state);
                        return true;
                    }
                    _ => {}
                }
            }
            if command(ctrl, meta) && _alt && !shift && !cfg!(target_os = "macos") && text.eq_ignore_ascii_case("l") {
                quote_editor_selection(&app, &state);
                return true;
            }
            let backspace = text.as_str() == SharedString::from(slint::platform::Key::Backspace).as_str();
            let mut s = state.borrow_mut();
            if s.editor().is_markdown() && s.editor().md_mode == 1 {
                return false;
            }
            let started = Instant::now();
            // The Control key itself: `meta` on macOS (where `ctrl` is Command).
            let ctl = if cfg!(target_os = "macos") { meta } else { ctrl };
            let handled = editor_key(&mut s, text.as_str(), command(ctrl, meta), ctl, shift, _alt);
            after_editor_key(&app, &state, &mut s);
            if handled {
                refresh_editor(&app, &s);
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                app.set_status(format!("{}   ·   key → model {ms:.2} ms", s.status).into());
                drop(s);
                // Backspace narrows the list; other keys (moves) close it.
                if backspace {
                    assist::deleted(&app, &state);
                } else {
                    assist::hide_all(&app);
                }
            }
            handled
        }));
    }
    {
        let state = state.clone();
        app.on_md_copy_raw(in_window!(move || {
            let mut s = state.borrow_mut();
            let text = s.editor().rope().to_string();
            if let Some(cb) = s.clipboard.as_mut() {
                let _ = cb.set_text(text);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_md_mode_set(in_window!(move |mode| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().md_mode = mode;
            refresh_editor(&app, &s);
            drop(s);
            app.invoke_focus_editor();
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_text(in_window!(move |text| {
            let mut s = state.borrow_mut();
            if s.editor().id.is_none() || text.is_empty() {
                return;
            }
            let text = text.replace("\r\n", "\n");
            s.editor_mut().each(true, |e, _| e.type_text(&text));
            let app = weak.unwrap();
            refresh_editor(&app, &s);
            drop(s);
            assist::typed(&app, &state, &text);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll_to(in_window!(move |line| {
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_to(line.max(0) as usize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll(in_window!(move |px| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_by_px(px, format::line_height());
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_scroll_cols(in_window!(move |cols| {
            let mut s = state.borrow_mut();
            s.editor_mut().scroll_cols(cols as isize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_press(in_window!(move |row, col, shift, alt| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
            if alt && !shift {
                s.editor_mut().toggle_caret_at(line, col);
                return refresh_editor(&weak.unwrap(), &s);
            }
            s.editor_mut().single_caret();
            match if shift { 1 } else { s.count_click(line, col) } {
                2 => s.editor_mut().select_word_at(line, col),
                3 => s.editor_mut().select_line(line),
                _ => s.editor_mut().press(line, col, shift),
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_drag(in_window!(move |row, col| {
            let mut s = state.borrow_mut();
            let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
            s.editor_mut().drag(line, col);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_gutter(in_window!(move |row, col| {
            let app = weak.unwrap();
            let line = state.borrow().editor().line_at_row(row.max(0) as usize);
            // The first cell holds the fold markers; then blame annotations
            // (when shown); the numbers toggle a breakpoint.
            let blame = app.get_blame_cells();
            if blame > 0 && col >= 1 && col <= blame {
                return show_commit_of_line(&app, &state, line);
            }
            if col <= 0 {
                let mut s = state.borrow_mut();
                s.editor_mut().toggle_fold_at(line);
                refresh_editor(&app, &s);
            } else {
                toggle_breakpoint(&app, &state, line);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_jump(in_window!(move |row, col| {
            let app = weak.unwrap();
            {
                let mut s = state.borrow_mut();
                let (line, col) = s.editor().pos_at_screen(row.max(0) as usize, col.max(0) as usize);
                s.editor_mut().press(line, col, false);
                refresh_editor(&app, &s);
            }
            jump_to_definition(&app, &state);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_resized(in_window!(move |visible| {
            let mut s = state.borrow_mut();
            let visible = visible.max(1) as usize;
            s.blank.visible = visible;
            for e in s.all_editors_mut() {
                e.visible = visible;
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
}

/// The problems panel, tabs, language server popovers, the split pane and find.
pub(crate) fn wire_tabs_and_find(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Problems panel ───────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_problems_filter_changed(in_window!(move || refresh_problems(&weak.unwrap(), &state.borrow().root)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_problems_open(in_window!(move |i| {
            let Some(row) = PROBLEM_ROWS.with(|p| p.borrow().get(i.max(0) as usize).cloned()) else { return };
            let app = weak.unwrap();
            // A file's header opens the file at its first problem.
            let (line, col, len) = if row.severity == 0 {
                PROBLEM_ROWS.with(|p| p.borrow().get(i as usize + 1).map_or((0, 0, 0), |r| (r.line, r.col, r.len)))
            } else {
                (row.line, row.col, row.len)
            };
            open_location(&app, &state, &row.path, line, col, len);
        }));
    }

    // ── Tabs and find ────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_tab_clicked(in_window!(move |i| {
            assist::hide_all(&weak.unwrap());
            let mut s = state.borrow_mut();
            s.active = i.max(0) as usize;
            s.pending_close = None;
            git_diff::close();
            git_conflict::close();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_tab_close(in_window!(move |i| {
            let mut s = state.borrow_mut();
            s.close_tab(i.max(0) as usize);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    // Language servers: a completion clicked, the mouse resting on a name.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_completion_pick(in_window!(move |row| assist::pick(&weak.unwrap(), &state, row.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_hover(in_window!(move |row, col| assist::mouse_at(&weak.unwrap(), &state, row, col)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_popover_action(in_window!(move |i| assist::pop_action(&weak.unwrap(), &state, i.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_editor_change_bar(in_window!(move |row| assist::change_bar(&weak.unwrap(), &state, row.max(0) as usize)));
    }
    // The other pane of the split editor: a click there focuses it.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_focus(in_window!(move || {
            let mut s = state.borrow_mut();
            s.focus_other();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_tab_clicked(in_window!(move |i| {
            let mut s = state.borrow_mut();
            if s.focus_other() {
                s.active = (i.max(0) as usize).min(s.editors.len().saturating_sub(1));
            }
            git_diff::close();
            git_conflict::close();
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_tab_close(in_window!(move |i| {
            let mut s = state.borrow_mut();
            if s.focus_other() {
                s.close_tab(i.max(0) as usize);
                // Still two panes: the focus goes back where it was.
                if s.side.is_some() {
                    s.focus_other();
                }
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_side_scroll(in_window!(move |px| {
            let mut s = state.borrow_mut();
            let Some(side) = s.side.as_mut() else { return };
            if let Some(e) = side.editors.get_mut(side.active) {
                e.scroll_by_px(px, format::line_height());
            }
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_changed(in_window!(move |text| {
            let mut s = state.borrow_mut();
            let app = weak.unwrap();
            let opts = find::FindOptions { regex: app.get_find_regex(), match_case: app.get_find_case() };
            s.editor_mut().set_find(text.as_str(), opts);
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_next(in_window!(move |back| {
            let mut s = state.borrow_mut();
            s.editor_mut().find_next(back);
            refresh_editor(&weak.unwrap(), &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_replace(in_window!(move |with, all| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().preserve_case = app.get_replace_preserve_case();
            if all {
                let n = s.editor_mut().replace_all(with.as_str());
                s.status = format!("Replaced {n}");
            } else {
                s.editor_mut().replace_current(with.as_str());
            }
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_find_close(in_window!(move || {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            s.editor_mut().clear_find();
            app.set_find_open(false);
            app.invoke_focus_editor();
            refresh_editor(&app, &s);
        }));
    }
}

/// Sidebar views: search, source control, run and debug.
pub(crate) fn wire_sidebar_views(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Sidebar views: search, source control, run and debug, plugins ─────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_sidebar_mode_changed(in_window!(move |mode| refresh_view(&weak.unwrap(), &state, mode)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_search(in_window!(move |query| {
            let app = weak.unwrap();
            let root = state.borrow().root.clone();
            let started = Instant::now();
            // Containing / Matching Word / Regular Expression, as the macOS app.
            let opts = search_options(&app);
            let (include, exclude) = (app.get_search_include(), app.get_search_exclude());
            let (rows, capped) = match sidebar::search(&root, query.as_str(), opts, include.as_str(), exclude.as_str()) {
                Ok(found) => found,
                Err(e) => {
                    app.set_search_summary(e.into());
                    app.set_search_results(ModelRc::default());
                    return;
                }
            };
            let lines = rows.iter().filter(|r| r.line.is_some()).count();
            let files = rows.len() - lines;
            app.set_search_summary(match (query.is_empty(), lines) {
                (true, _) => SharedString::new(),
                (false, 0) => "No results".into(),
                _ => format!(
                    "{lines}{} results in {files} files · {} ms",
                    if capped { "+" } else { "" },
                    started.elapsed().as_millis()
                )
                .into(),
            });
            let items: Vec<SearchItem> = rows
                .into_iter()
                .map(|r| SearchItem {
                    path: r.path.to_string_lossy().as_ref().into(),
                    rel: r.rel.into(),
                    line: r.line.map_or(-1, |l| l as i32),
                    text: r.text.into(),
                })
                .collect();
            app.set_search_results(ModelRc::new(VecModel::from(items)));
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_open_at(in_window!(move |path, line| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let path = PathBuf::from(path.as_str());
            let path = if path.is_relative() { s.root.join(path) } else { path };
            s.open_file(&path);
            if line >= 0 && s.editor().path.as_deref() == Some(path.as_path()) {
                s.editor_mut().go_to_line(line as usize);
            }
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            app.invoke_focus_editor();
            refresh_editor(&app, &s);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_stage(in_window!(move |path, stage| {
            let app = weak.unwrap();
            let root = git_root(&state.borrow().root);
            if let Err(e) = sidebar::git_stage(&root, path.as_str(), stage) {
                app.set_status(format!("Git: {e}").into());
            }
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_stage_all(in_window!(move |stage| {
            let app = weak.unwrap();
            let root = git_root(&state.borrow().root);
            if let Err(e) = sidebar::git_stage_all(&root, stage) {
                app.set_status(format!("Git: {e}").into());
            }
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_commit(in_window!(move |message| commit(&weak.unwrap(), &git_root(&state.borrow().root), message.as_str())));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_commit_action(in_window!(move |action, hash, branch| {
            git_commit_action(&weak.unwrap(), &state, action.as_str(), hash.as_str(), branch.as_str());
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_prompt_done(in_window!(move |text, ok| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let prompt = s.prompt.take();
            let is_git = matches!(
                prompt,
                Some(Prompt::Branch(_) | Prompt::Tag(_) | Prompt::RenameBranch | Prompt::NewTag | Prompt::TagMessage(_) | Prompt::RemoteName | Prompt::RemoteUrl(_))
            );
            if !(is_git && ok) {
                app.set_git_prompt(SharedString::new());
                return;
            }
            let name = text.trim().to_owned();
            let git = korupsi_git::Git::new(git_root(&s.root));
            let title = match &prompt {
                Some(Prompt::Branch(_)) => "Create Branch",
                Some(Prompt::Tag(_) | Prompt::NewTag | Prompt::TagMessage(_)) => "Create Tag",
                Some(Prompt::RenameBranch) => "Rename Branch",
                _ => "Add Remote",
            };
            let done = match &prompt {
                Some(Prompt::Branch(hash)) => git.create_branch_at(&name, hash).map(|()| format!("Switched to new branch {name}")),
                Some(Prompt::Tag(hash)) => git.tag_commit(&name, hash).map(|()| format!("Tagged {} as {name}", &hash[..hash.len().min(8)])),
                Some(Prompt::RenameBranch) => git.rename_current_branch(&name).map(|()| format!("Renamed the branch to {name}")),
                // A name first, then (optionally) a message.
                Some(Prompt::NewTag) if !name.is_empty() => {
                    s.prompt = Some(Prompt::TagMessage(name.clone()));
                    app.set_git_prompt(format!("Message for tag {name} (optional: Enter for none)").into());
                    app.set_git_prompt_text(SharedString::new());
                    app.invoke_focus_git_prompt();
                    return;
                }
                Some(Prompt::TagMessage(tag)) => git.create_tag(tag, Some(&name)).map(|()| format!("Tagged HEAD as {tag}")),
                Some(Prompt::RemoteName) if !name.is_empty() => {
                    s.prompt = Some(Prompt::RemoteUrl(name.clone()));
                    app.set_git_prompt(format!("URL of remote {name}").into());
                    app.set_git_prompt_text(SharedString::new());
                    app.invoke_focus_git_prompt();
                    return;
                }
                Some(Prompt::RemoteUrl(remote)) => git.add_remote(remote, &name).map(|()| format!("Added remote {remote}")),
                _ => Err(korupsi_git::Error::Failed("A name is needed".into())),
            };
            GIT_LOG.with(|l| l.borrow_mut().add(title, &done.as_ref().cloned().map_err(|e| e.to_string())));
            match done {
                Ok(message) => {
                    app.set_git_prompt(SharedString::new());
                    app.set_status(message.into());
                }
                // The field stays open with the problem shown, to fix the name.
                Err(e) => {
                    let label = app.get_git_prompt();
                    let label = label.split("  —  ").next().unwrap_or_default().to_owned();
                    app.set_git_prompt(format!("{label}  —  {e}").into());
                    s.prompt = prompt;
                }
            }
            let root = s.root.clone();
            drop(s);
            refresh_git(&app, &root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_refresh(in_window!(move || refresh_git(&weak.unwrap(), &state.borrow().root)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_pick_repo(in_window!(move |index| pick_repo(&weak.unwrap(), &state, index.max(0) as usize)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_git_change_action(in_window!(move |action, path, staged| git_change_action(&weak.unwrap(), &state, action.as_str(), path.as_str(), staged)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_gd_action(in_window!(move |action, row, shift, cmd| git_diff_action(&weak.unwrap(), &state, action.as_str(), row, shift, cmd)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_cf_action(in_window!(move |action, i| conflict_action(&weak.unwrap(), &state, action.as_str(), i)));
    }
    {
        let (weak, action_state) = (app.as_weak(), state.clone());
        app.on_dbg_action(in_window!(move |action, arg| debug_action(&weak.unwrap(), &action_state, action.as_str(), arg.as_str())));
        // A session's news (a stop, output, the end) shows when it comes.
        let (weak, state) = (app.as_weak(), state.clone());
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), in_window!(move || {
            if let Some(app) = weak.upgrade() {
                debug_tick(&app, &state);
            }
        }));
        keep_timer(timer);
    }
}

/// Folders, the explorer's menu and name field, and the command palette.
pub(crate) fn wire_folders_and_palette(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Folders ──────────────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_open_folder(in_window!(move || pick_folder(&weak.unwrap(), &state)));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_recent_clicked(in_window!(move |path| switch_folder(&weak.unwrap(), &state, PathBuf::from(path.as_str()))));
    }
    {
        let weak = app.as_weak();
        app.on_recent_query_edited(move |query| {
            let app = weak.unwrap();
            app.set_recent_query(query);
            refresh_recent_matches(&app);
        });
    }
    refresh_recent(app, &state.borrow());

    // ── Explorer: right-click menu, header buttons, name field ───────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_explorer_action(in_window!(move |action, path, is_dir| {
            explorer_action(&weak.unwrap(), &state, action.as_str(), path.as_str(), is_dir);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_explorer_prompt_done(in_window!(move |text, ok| {
            let app = weak.unwrap();
            let mut s = state.borrow_mut();
            let Some(prompt) = s.prompt.take().filter(|_| ok) else {
                app.set_explorer_prompt(SharedString::new());
                app.invoke_focus_editor();
                return;
            };
            let done = match &prompt {
                Prompt::New { parent, is_dir } => files::create(parent, text.as_str(), *is_dir).inspect(|made| {
                    s.tree.reveal(made.parent().unwrap_or(parent));
                    if !*is_dir {
                        s.open_file(made);
                    }
                }),
                Prompt::Rename(from) => files::rename(from, text.as_str()).inspect(|to| {
                    s.tree.renamed(from, to);
                    for e in s.all_editors_mut() {
                        e.moved(from, to);
                    }
                }),
                // Source Control's prompts: not the explorer's field.
                _ => return,
            };
            match done {
                Ok(path) => {
                    s.status = sidebar::relative(&s.root, &path);
                    app.set_selected_path(path.to_string_lossy().as_ref().into());
                    app.set_explorer_prompt(SharedString::new());
                    app.invoke_focus_editor();
                }
                // The field stays open with the problem shown, to fix the name.
                Err(e) => {
                    s.status = e.clone();
                    let label = app.get_explorer_prompt();
                    let label = label.split("  —  ").next().unwrap_or_default().to_owned();
                    app.set_explorer_prompt(format!("{label}  —  {e}").into());
                    s.prompt = Some(prompt);
                }
            }
            refresh_files(&app, &s);
            refresh_editor(&app, &s);
        }));
    }

    // ── Command palette ──────────────────────────────────────────────────
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_palette_changed(in_window!(move |query| {
            let prompt = if state.borrow().palette_picker.is_none() { navigate::prompt_rows(&weak.unwrap(), &state, query.as_str()) } else { None };
            let mut s = state.borrow_mut();
            let rows = match &s.palette_picker {
                None if prompt.is_some() => prompt.unwrap_or_default(),
                Some(picks) => palette::filter(&format!(">{query}"), &[], picks),
                None => {
                    let mut commands = palette::commands(&s.recent.folders, &s.root);
                    let snapshot = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_bot_host").cloned()));
                    commands.extend(palette::agent_commands(snapshot.as_ref()));
                    if !query.trim().is_empty() {
                        commands.extend(settings_commands());
                    }
                    palette::filter(query.as_str(), &s.palette_files, &commands)
                }
            };
            let items: Vec<PaletteItem> = rows
                .iter()
                .map(|r| PaletteItem {
                    title: r.title.as_str().into(),
                    detail: r.detail.as_str().into(),
                    shortcut: r.shortcut.as_str().into(),
                    kind: r.kind,
                })
                .collect();
            s.palette_actions = rows.into_iter().map(|r| r.action).collect();
            weak.unwrap().set_palette_items(ModelRc::new(VecModel::from(items)));
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_palette_run(in_window!(move |i| {
            let action = state.borrow().palette_actions.get(i.max(0) as usize).cloned();
            if let Some(action) = action {
                run_action(&weak.unwrap(), &state, action);
            }
        }));
    }
}

/// The terminal panel: its tabs, keys, mouse, size and scrolling.
pub(crate) fn wire_terminal(app: &AppWindow, state: &Rc<RefCell<State>>) {
    // ── Terminal ─────────────────────────────────────────────────────────
    // No shell until the panel is first shown: nothing runs for nothing.
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_toggle(in_window!(move || {
            let app = weak.unwrap();
            let root = state.borrow().root.clone();
            toggle_terminal(&app, root);
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_key(in_window!(move |text, ctrl, meta, shift, alt| {
        // Elsewhere than macOS Ctrl+Shift+V is also Toggle Markdown Preview:
        // the terminal's paste comes first there.
        if !cfg!(target_os = "macos") {
            if let Some(taken) = active_terminal().and_then(|id| terminal_clipboard_key(&state, id, text.as_str(), ctrl, shift)) {
                return taken;
            }
        }
        // ⌘L (Ctrl+Alt+L elsewhere, Ctrl+L is the shell's): the selected
        // output into the chat as a chip.
        if text.eq_ignore_ascii_case("l") && !shift && if cfg!(target_os = "macos") { ctrl && !alt } else { ctrl && alt } {
            quote_terminal_selection(&weak.unwrap(), &state);
            return true;
        }
        // In the terminal, Ctrl+letter belongs to the shell (Ctrl+P is
        // history): elsewhere than macOS only Shift or non-letter shortcuts.
        if let Some(action) = global_key(text.as_str(), command(ctrl, meta), meta, alt, shift, cfg!(target_os = "macos")) {
            run_action(&weak.unwrap(), &state, action);
            return true;
        }
        let Some(id) = active_terminal() else { return false };
        if cfg!(target_os = "macos") {
            if let Some(taken) = terminal_clipboard_key(&state, id, text.as_str(), ctrl, shift) {
                return taken;
            }
        }
        // The physical Control key: Slint reports it as `meta` on macOS,
        // where `control` is Command (its shortcuts stay with the app).
        let control = if cfg!(target_os = "macos") { meta } else { ctrl };
        if cfg!(target_os = "macos") && ctrl {
            return false;
        }
        let app_cursor = editor_core::terminal::snapshot(id).is_some_and(|s| s.mode & 0x2 != 0);
        match terminal::key_bytes(text.as_str(), control, alt, app_cursor) {
            Some(bytes) => editor_core::terminal::write(id, &bytes),
            None => false,
        }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_new(in_window!(move || {
            let app = weak.unwrap();
            let root = if current_mode(&app) == WorkspaceMode::Vibe {
                chat_folder(&state.borrow().root)
            } else {
                state.borrow().root.clone()
            };
            new_terminal(&app, root);
        }));
    }
    {
        let weak = app.as_weak();
        app.on_term_tab_clicked(in_window!(move |i| {
            let count = TERMINALS.with(|t| t.borrow().len());
            if (i as usize) < count {
                ACTIVE_TERMINAL.with(|a| a.set(i as usize));
                let app = weak.unwrap();
                resize_active(&app);
                refresh_terminal(&app);
            }
        }));
    }
    {
        let (weak, state) = (app.as_weak(), state.clone());
        app.on_term_tab_close(in_window!(move |i| {
            let app = weak.unwrap();
            let Some(id) = TERMINALS.with(|t| {
                let mut t = t.borrow_mut();
                ((i as usize) < t.len()).then(|| t.remove(i as usize))
            }) else { return };
            editor_core::terminal::close(id);
            let count = TERMINALS.with(|t| t.borrow().len());
            ACTIVE_TERMINAL.with(|a| {
                if a.get() > i as usize || a.get() >= count {
                    a.set(a.get().saturating_sub(1));
                }
            });
            // Closing the last tab hides the panel, as the macOS app does.
            if count == 0 {
                let _ = &state;
                app.set_term_visible(false);
                app.set_term_tabs(ModelRc::default());
                app.invoke_focus_editor();
            } else {
                resize_active(&app);
                refresh_terminal(&app);
            }
        }));
    }
    app.on_term_press(in_window!(move |row, col, right, shift| {
        let Some(id) = active_terminal() else { return };
        let (row, col) = (row.max(0) as u32, col.max(0) as u32);
        if shift {
            editor_core::terminal::select_update(id, row, col, right);
            return;
        }
        let now = Instant::now();
        let clicks = match TERM_PRESS.with(Cell::get) {
            Some((at, r, c, n)) if now - at < Duration::from_millis(450) && r == row as i32 && c.abs_diff(col as i32) <= 1 => n % 3 + 1,
            _ => 1,
        };
        TERM_PRESS.with(|p| p.set(Some((now, row as i32, col as i32, clicks))));
        match clicks {
            // A plain click only places the start: no selection until a drag.
            1 => editor_core::terminal::select_clear(id),
            2 => editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Word, row, col, right),
            _ => editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Line, row, col, right),
        };
    }));
    app.on_term_drag(in_window!(move |row, col, right| {
        let Some(id) = active_terminal() else { return };
        let (row, col) = (row.max(0) as u32, col.max(0) as u32);
        let Some((_, r, c, clicks)) = TERM_PRESS.with(Cell::get) else { return };
        if clicks == 1 && editor_core::terminal::selection_text(id).is_none() {
            editor_core::terminal::select_start(id, editor_core::terminal::SelectKind::Simple, r.max(0) as u32, c.max(0) as u32, false);
        }
        editor_core::terminal::select_update(id, row, col, right);
    }));
    let w = app.as_weak();
    app.on_term_resized(in_window!(move |cols, rows| {
        let Some(id) = active_terminal() else { return };
        let size = editor_core::terminal::Size {
            cols: cols.clamp(2, 1000) as u16,
            rows: rows.clamp(1, 500) as u16,
            ..Default::default()
        };
        editor_core::terminal::resize(id, size);
        if let Some(a) = w.upgrade() {
            refresh_terminal(&a);
        }
    }));
    let w = app.as_weak();
    app.on_term_scroll(in_window!(move |lines| {
        if lines == 0 {
            return;
        }
        if let Some(id) = active_terminal() {
            editor_core::terminal::scroll(id, lines);
            if let Some(a) = w.upgrade() {
                refresh_terminal(&a);
            }
        }
    }));
}
