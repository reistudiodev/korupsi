//! What the menu bar's (and the palette's) actions do, by menu.

use crate::*;

/// Shows `text` in the status bar and keeps it in the state.
fn status(app: &AppWindow, s: &mut State, text: String) {
    s.status = text;
    app.set_status(s.status.as_str().into());
}

/// File: new, open, save, close and quit. True when `action` was one of these.
pub(crate) fn file_menu(app: &AppWindow, state: &Rc<RefCell<State>>, _perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    use palette::Action as A;
    match action {
        "new-text-file" => {
            let mut s = state.borrow_mut();
            let mut e = Editor::new();
            e.visible = s.editor().visible;
            e.untitled();
            if let Some(here) = s.place() {
                s.back.push(here);
            }
            s.editors.push(e);
            s.active = s.editors.len() - 1;
            refresh_editor(app, &s);
            drop(s);
            app.invoke_focus_editor();
        }
        // The Plan & Usage sheet, as the chat's button, once Makelar Code
        // runs (it fills the sheet); else Vibe starts it, on its own screen.
        "usage" if plugins::with(|p| p.panel.as_ref().is_some_and(|x| x.plugin.name == VIBE_PLUGIN)) => open_sheet(app, "usage"),
        "usage" | "diagnostics" => {
            if current_mode(app) != WorkspaceMode::Vibe {
                set_mode(app, state, WorkspaceMode::Vibe);
            }
            plugins::with(|p| p.action(if action == "usage" { "toggle_usage" } else { "diagnostics_open" }));
            refresh_plugin_panel(app);
        }
        "new-scratch" => {
            if let Err(e) = new_scratch_chat() {
                app.set_status(format!("Couldn't start a scratch chat: {e}").into());
            }
        }
        "turn-into-project" => {
            let scratch = state.borrow().root.clone();
            let Some(parent) = rfd::FileDialog::new().set_title("Where should the project go?").set_directory(korupsi_plugin_sdk::home_dir().unwrap_or_default()).pick_folder() else { return true };
            let window = app.get_window_id() as u32;
            ask_text(app, "Turn Into Project", "Project folder name", "Create", "", move |app, name| match turn_into_project(&scratch, &parent, &name) {
                Ok(to) => {
                    NEXT_WINDOW_MODE.with(|m| m.set(Some(WorkspaceMode::Vibe)));
                    if open_window(Some(to), None).is_ok() {
                        close_window(window);
                    }
                }
                Err(e) => dialog::tell(app, dialog::Level::Warning, "Turn Into Project", &e),
            });
        }
        "new-window" => {
            // In this process, as the macOS app: one app however many windows.
            // It starts on the welcome page (Lock In or Vibe, a folder).
            if let Err(e) = open_window(None, None) {
                app.set_status(format!("Couldn't open a window: {e}").into());
            }
        }
        "open-file" => {
            let (weak, state) = (app.as_weak(), state.clone());
            let start = state.borrow().root.clone();
            if let Some(path) = rfd::FileDialog::new().set_title("Open").set_directory(start).pick_file() {
                if let Some(app) = weak.upgrade() {
                    run_action(&app, &state, A::OpenFile(path));
                }
            }
        }
        "open-folder" => run_action(app, state, A::OpenFolder),
        "open-isolated" => workspace_fs::open_dialog(app),
        // The same as the Destroy button.
        "destroy-isolated" => app.invoke_iso_destroy(),
        "clear-recent" => {
            let mut s = state.borrow_mut();
            s.recent.clear();
            refresh_recent(app, &s);
        }
        // A new file has nowhere to go yet: ask where, as Save As.
        // ⌘S in a chat puts its draft aside.
        "save" if current_mode(app) == WorkspaceMode::Vibe && state.borrow().editor().id.is_none() => stash_prompt(app),
        "stash-prompt" => stash_prompt(app),
        // ⌘⌥1…9: the project's actions.
        _ if action.starts_with("run-action:") => {
            let n: usize = action["run-action:".len()..].parse().unwrap_or(0);
            let index = app.get_vibe_chat().script_keys.row_data(n.saturating_sub(1)).unwrap_or(-1);
            if index >= 0 {
                plugins::with(|p| p.action(&format!("run_script:{index}")));
            }
        }
        "stash-clear" => {
            save_stash(&[]);
            refresh_stash(app);
        }
        _ if action.starts_with("stash-restore:") => {
            if let Ok(n) = action["stash-restore:".len()..].parse::<usize>() {
                restore_prompt(app, n);
            }
        }
        "save" if state.borrow().editor().id.is_some() && state.borrow().editor().path.is_none() => save_as(app, state),
        "save" => run_action(app, state, A::Save),
        "save-as" => save_as(app, state),
        "save-all" => {
            let mut s = state.borrow_mut();
            let mut failed = Vec::new();
            let mut saved = 0;
            let mut conflict = None;
            for e in s.all_editors_mut().filter(|e| e.is_dirty() && e.path.is_some()) {
                // Changed on disk too: asked about (one at a time), not overwritten.
                if e.disk_state() == editor_core::buffer::BufferStaleness::ModifiedExternally {
                    conflict = conflict.or_else(|| e.path.clone());
                    continue;
                }
                match e.save() {
                    Ok(()) => saved += 1,
                    Err(err) => failed.push(err),
                }
            }
            let text = if failed.is_empty() { format!("Saved {saved} files") } else { format!("Save failed: {}", failed.join("; ")) };
            status(app, &mut s, text);
            refresh_editor(app, &s);
            if let Some(path) = conflict {
                ask_save_conflict(app, state, path);
            }
        }
        "rename" => {
            let path = state.borrow().editor().path.clone();
            if let Some(path) = path {
                explorer_action(app, state, "rename", &path.to_string_lossy(), false);
            }
        }
        a if a.starts_with(open_in::ACTION) => {
            let open = {
                let s = state.borrow();
                let e = s.editor();
                e.path.clone().map(|p| (p, e.caret().0 + 1))
            };
            match open {
                Some((path, line)) => open_in_editor(app, &a[open_in::ACTION.len()..], &path, Some(line)),
                None => app.set_status("Open a file first".into()),
            }
        }
        "reveal" => {
            if let Some(path) = state.borrow().editor().path.clone() {
                reveal(&path);
            }
        }
        "revert" => {
            let mut s = state.borrow_mut();
            let text = match s.editor_mut().revert() {
                Ok(()) => "Reverted to the saved file".into(),
                Err(e) => format!("Can't revert: {e}"),
            };
            status(app, &mut s, text);
            refresh_editor(app, &s);
        }
        "close-editor" => run_action(app, state, A::CloseEditor),
        id if palette::PANE_COMMANDS.iter().any(|(c, ..)| *c == id) => pane_command(app, state, id),
        "close-folder" => {
            let mut s = state.borrow_mut();
            s.join_panes();
            for mut e in s.editors.drain(..) {
                e.close();
            }
            s.active = 0;
            refresh_editor(app, &s);
        }
        "close-window" => close_window(app.get_window_id() as u32),
        "quit" => quit_pressed(app),
        _ => return false,
    }
    true
}

/// Edit: undo, clipboard, find and replace, go to. True when `action` was one of these.
pub(crate) fn edit_menu(app: &AppWindow, state: &Rc<RefCell<State>>, _perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    use palette::Action as A;
    match action {
        "undo" => run_action(app, state, A::Undo),
        "redo" => run_action(app, state, A::Redo),
        // Edit ▸ Copy/Paste/Select All act where the keyboard is: the
        // terminal when it has it.
        "cut" | "copy" | "paste" | "select-all" if app.get_term_has_focus() => {
            let Some(id) = active_terminal() else { return true };
            let mut s = state.borrow_mut();
            match action {
                "paste" => {
                    terminal_paste(&mut s, id);
                }
                "select-all" => {
                    editor_core::terminal::select_all(id);
                }
                _ => terminal_copy(&mut s, id),
            }
            drop(s);
            refresh_terminal(app);
        }
        "cut" | "copy" => {
            let mut s = state.borrow_mut();
            s.copy(action == "cut");
            refresh_editor(app, &s);
        }
        "paste" => {
            let mut s = state.borrow_mut();
            s.paste();
            refresh_editor(app, &s);
        }
        "select-all" => run_action(app, state, A::SelectAll),
        // In Vibe (no file under review) ⌘F finds in the chat.
        "find" if current_mode(app) == WorkspaceMode::Vibe && !app.get_review_open() => open_chat_find(app),
        "find-next" if app.global::<ChatFind>().get_shown() && !app.get_review_open() => chat_find_step(app, false),
        "find-previous" if app.global::<ChatFind>().get_shown() && !app.get_review_open() => chat_find_step(app, true),
        "find" => run_action(app, state, A::Find),
        "replace" => {
            app.set_replace_shown(true);
            run_action(app, state, A::Find);
        }
        "find-next" => run_action(app, state, A::FindNext),
        "find-previous" => run_action(app, state, A::FindPrevious),
        "go-to-line" => run_action(app, state, A::GoToLinePrompt),
        id if palette::EDITOR_COMMANDS.iter().any(|(c, ..)| *c == id) => editor_command(app, state, id),
        "toggle-comment" => {
            let mut s = state.borrow_mut();
            if s.editor().id.is_some() && !s.editor_mut().toggle_comment() {
                status(app, &mut s, "This language has no line comment".into());
            }
            refresh_editor(app, &s);
        }
        "find-in-files" => run_action(app, state, A::FindInFiles),
        "go-to-file" => run_action(app, state, A::QuickOpen),
        "command-palette" => run_action(app, state, A::ShowCommands),
        _ => return false,
    }
    true
}

/// View: the sidebar, terminal, plugin panel and modes. True when `action` was one of these.
pub(crate) fn view_menu(app: &AppWindow, state: &Rc<RefCell<State>>, _perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    use palette::Action as A;
    match action {
        "toggle-sidebar" => app.set_sidebar_shown(!app.get_sidebar_shown()),
        "show-explorer" | "show-source-control" | "show-debug" | "show-plugins" => {
            let mode = match action {
                "show-explorer" => 0,
                "show-source-control" => 2,
                "show-debug" => 3,
                _ => 4,
            };
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(mode));
        }
        "next-sidebar" | "previous-sidebar" => {
            let step = if action == "next-sidebar" { 1 } else { 4 };
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView((app.get_sidebar_mode() + step) % 5));
        }
        "git-refresh" => {
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(2));
        }
        "toggle-terminal" => run_action(app, state, A::ToggleTerminal),
        "new-terminal" => run_action(app, state, A::NewTerminal),
        // ⌘. outside the terminal: Quick Fix.
        "interrupt-terminal" if !app.get_term_has_focus() => navigate::code_actions(app, state),
        "clear-terminal" | "interrupt-terminal" | "kill-terminal" => {
            if let Some(id) = active_terminal() {
                match action {
                    "clear-terminal" => {
                        // Ctrl+L redraws the prompt at the top; then drop the scrollback.
                        editor_core::terminal::write(id, b"\x0c");
                        editor_core::terminal::clear_scrollback(id);
                    }
                    "interrupt-terminal" => {
                        editor_core::terminal::write(id, b"\x03");
                    }
                    _ => {
                        editor_core::terminal::kill_foreground(id);
                    }
                }
                refresh_terminal(app);
            }
        }
        "toggle-plugin-panel" => {
            if app.get_plugin_shown() {
                app.set_plugin_shown(false);
            } else {
                let first = plugins::with(|p| p.panel.as_ref().map(|x| x.plugin.name.clone()));
                let name = first.or_else(|| plugins::panel_plugins().first().map(|p| p.name.clone()));
                match name {
                    Some(name) => open_plugin(app, state, &name),
                    None => {
                        let mut s = state.borrow_mut();
                        status(app, &mut s, "No plugin with a panel is installed".into());
                    }
                }
            }
        }
        "mode-lock-in" => set_mode(app, state, WorkspaceMode::LockIn),
        "mode-vibe" => set_mode(app, state, WorkspaceMode::Vibe),
        "mode-agent" => set_mode(app, state, WorkspaceMode::Agent),
        "mode-cycle" => set_mode(app, state, current_mode(app).next()),
        "launch-agent" => launch_agent_workspace(app, state),
        _ => return false,
    }
    true
}

/// The agent and Vibe screens: threads, bots, folders, the inspector. True when `action` was one of these.
pub(crate) fn agent_menu(app: &AppWindow, state: &Rc<RefCell<State>>, _perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    use palette::Action as A;
    match action {
        "agent-shortcuts" => run_action(app, state, A::ShowShortcuts),
        // ⌘T outside Agent mode: Go to Symbol in Workspace.
        "agent-new-thread" if current_mode(app) != WorkspaceMode::Agent => navigate::open_workspace_symbols(app, state),
        // The same keys add a caret above or below outside Agent mode.
        "agent-prev-bot" | "agent-next-bot" if current_mode(app) != WorkspaceMode::Agent => {
            editor_command(app, state, if action == "agent-prev-bot" { "add-cursor-above" } else { "add-cursor-below" })
        }
        "agent-new-bot" | "agent-prev-bot" | "agent-next-bot" | "agent-prev-thread" | "agent-next-thread" => agent_nav(app, state, action),
        a if a.strip_prefix("agent-bot-").is_some_and(|d| d.parse::<u8>().is_ok()) => agent_nav(app, state, a),
        "toggle-agent-roster" => app.set_agent_roster_shown(!app.get_agent_roster_shown()),
        "toggle-agent-inspector" => app.set_agent_inspector_shown(!app.get_agent_inspector_shown()),
        "agent-search" => refresh_plugin_panel(app),
        "agent-back-welcome" => {
            app.set_welcome(true);
        }
        "agent-new-thread" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                plugins::with(|p| p.action(&format!("reset_thread:{bot_id}")));
                refresh_plugin_panel(app);
            }
        }
        "agent-pick-cwd" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                let current_cwd = app.get_agent_active().cwd.to_string();
                let weak = app.as_weak();
                slint::Timer::single_shot(Duration::ZERO, in_window!(move || {
                    let mut dialog = rfd::FileDialog::new().set_title("Attach Working Folder to Bot");
                    if !current_cwd.is_empty() {
                        let p = PathBuf::from(&current_cwd);
                        if p.is_dir() {
                            dialog = dialog.set_directory(&p);
                        }
                    }
                    let Some(folder) = dialog.pick_folder() else { return };
                    let Some(app) = weak.upgrade() else { return };
                    let path = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
                    plugins::with(|p| {
                        p.set_value("cwd", serde_json::Value::String(path.to_string_lossy().into_owned()));
                        p.action(&format!("set_bot_cwd:{bot_id}"));
                    });
                    refresh_plugin_panel(&app);
                }));
            }
        }
        "agent-clear-cwd" => {
            let bot_id = app.get_agent_active().id.to_string();
            if !bot_id.is_empty() {
                plugins::with(|p| {
                    p.set_value("cwd", serde_json::Value::String(String::new()));
                    p.action(&format!("set_bot_cwd:{bot_id}"));
                });
                refresh_plugin_panel(app);
            }
        }
        "agent-open-cwd-lock-in" => {
            let cwd = app.get_agent_active().cwd.to_string();
            if !cwd.is_empty() {
                let path = PathBuf::from(&cwd);
                if path.is_dir() {
                    app.set_workspace_mode(WorkspaceMode::LockIn as i32);
                    switch_folder(app, state, path);
                    set_mode(app, state, WorkspaceMode::LockIn);
                }
            }
        }
        _ if action.starts_with("agent-trust:") => {
            let rest = &action["agent-trust:".len()..];
            if !rest.is_empty() {
                plugins::with(|p| p.action(&format!("set_bot_trust:{rest}")));
                refresh_plugin_panel(app);
            }
        }
        _ if action.starts_with("agent-cmd:") => {
            let cmd = &action["agent-cmd:".len()..];
            if !cmd.is_empty() {
                plugins::with(|p| p.action(cmd));
                refresh_plugin_panel(app);
            }
        }
        "agent-restart" => {
            let root = state.borrow().root.clone();
            let restarted = plugins::with(|p| {
                if p.is_open(AGENT_PLUGIN) {
                    p.restart(&root);
                    true
                } else {
                    false
                }
            });
            if !restarted {
                set_mode(app, state, WorkspaceMode::Agent);
            } else {
                refresh_plugin_panel(app);
            }
        }
        "agent-open-plugins" => {
            if HAS_PROJECT_FOLDER.with(|h| h.get()) {
                set_mode(app, state, WorkspaceMode::LockIn);
            } else {
                app.set_workspace_mode(WorkspaceMode::LockIn as i32);
                app.set_welcome(false);
                plugins::with(|p| p.set_host_chrome(false));
            }
            app.set_sidebar_shown(true);
            run_action(app, state, A::ShowView(4));
        }
        "toggle-vibe-list" => app.set_vibe_list_shown(!app.get_vibe_list_shown()),
        "vibe-chat-search" => refresh_plugin_panel(app),
        // The Settled heading folds or unfolds its conversations.
        "vibe-toggle-settled" => {
            VIBE_SETTLED_OPEN.with(|o| o.set(!o.get()));
            LAST_VIBE_CHATS_KEY.with(|k| *k.borrow_mut() = None);
            refresh_plugin_panel(app);
        }
        "toggle-inspector" => {
            app.set_vibe_inspector_shown(!app.get_vibe_inspector_shown());
            // Files may have changed outside the chat: measured again.
            if app.get_vibe_inspector_shown() {
                plugins::with(|p| p.action("changes_refresh"));
            }
            refresh_inspector(app);
        }
        _ if action.starts_with("inspector-tab:") => {
            app.set_vibe_inspector_tab(action["inspector-tab:".len()..].parse().unwrap_or(0));
            INSPECTOR_FILES.with(|c| c.borrow_mut().take());
            if app.get_vibe_inspector_tab() == 0 {
                plugins::with(|p| p.action("changes_refresh"));
            }
            refresh_inspector(app);
        }
        // A row of the inspector: Open in Editor (Lock In, the file open),
        // or the plugin's action (a file's diff).
        _ if action.starts_with("inspector-row:") => {
            let a = &action["inspector-row:".len()..];
            if let Some(path) = a.strip_prefix("review:") {
                let root = if current_mode(app) == WorkspaceMode::Vibe {
                    chat_folder(&state.borrow().root)
                } else {
                    state.borrow().root.clone()
                };
                open_review(app, &root, path);
            } else if let Some(url) = a.strip_prefix("open-url:") {
                open_url(url);
            } else if let Some(path) = a.strip_prefix("open-tab:open-editor:") {
                // In a tab of the editor, the chat staying in front.
                let path = PathBuf::from(path);
                let mut s = state.borrow_mut();
                s.open_file(&path);
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                app.set_status(format!("Opened {name} in a new editor tab (Lock In shows it)").into());
            } else if let Some(path) = a.strip_prefix("copy-path:open-editor:") {
                let copied = arboard::Clipboard::new().and_then(|mut cb| cb.set_text(path.to_owned())).is_ok();
                app.set_status(if copied { "Copied the path".into() } else { "Couldn't copy the path".into() });
            } else if let Some(path) = a.strip_prefix("reveal:open-editor:") {
                reveal(std::path::Path::new(path));
            } else if let Some(path) = a.strip_prefix("open-editor:") {
                set_mode(app, state, WorkspaceMode::LockIn);
                let path = PathBuf::from(path);
                let mut s = state.borrow_mut();
                s.open_file(&path);
                app.set_selected_path(path.to_string_lossy().as_ref().into());
                refresh_editor(app, &s);
                drop(s);
                app.invoke_focus_editor();
            } else if !a.is_empty() {
                plugins::with(|p| p.action(a));
            }
        }
        // Vibe's title menu: the plugin's actions, a name asked where needed.
        "chat-copy-link" => {
            let id = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions")?["current"].as_str().map(str::to_owned)));
            match id.filter(|id| !id.is_empty()) {
                Some(id) => copy_chat_link(app, &id, &state.borrow().root),
                None => app.set_status("This chat isn't saved yet".into()),
            }
        }
        "chat-pop-out" => {
            let id = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_sessions")?["current"].as_str().map(str::to_owned)));
            match id.filter(|id| !id.is_empty()) {
                Some(id) => pop_out_chat(id, state.borrow().root.clone()),
                None => app.set_status("Send a message first before popping out this chat".into()),
            }
        }
        "chat-dock" => dock_popout_to_main(app, state),
        "focus-next-area" => {
            // Cycle keyboard focus between main window areas (F6).
            static FOCUS_AREA: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let step = FOCUS_AREA.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match current_mode(app) {
                WorkspaceMode::Vibe => {
                    let areas = if app.get_term_visible() { 3 } else { 2 };
                    match step % areas {
                        0 => {
                            app.set_sidebar_shown(true);
                            app.invoke_focus_vibe_sidebar();
                            app.set_status("Focus: Sidebar (↑↓ to move, Enter to open, F2 to rename)".into());
                        }
                        1 => {
                            let cd = app.global::<ComposerDrop>();
                            cd.set_focus_tick(cd.get_focus_tick() + 1);
                            app.set_status("Focus: Composer".into());
                        }
                        _ => {
                            app.invoke_focus_terminal();
                            app.set_status("Focus: Terminal".into());
                        }
                    }
                }
                _ => {
                    let areas = 1 + usize::from(app.get_term_visible()) + usize::from(app.get_plugin_shown());
                    match step % areas.max(1) {
                        0 => {
                            app.invoke_focus_editor();
                            app.set_status("Focus: Editor".into());
                        }
                        1 if app.get_term_visible() => {
                            app.invoke_focus_terminal();
                            app.set_status("Focus: Terminal".into());
                        }
                        _ => {
                            let cd = app.global::<ComposerDrop>();
                            cd.set_focus_tick(cd.get_focus_tick() + 1);
                            app.set_status("Focus: Chat".into());
                        }
                    }
                }
            }
        }
        "vibe-nav:up" | "vibe-nav:down" | "vibe-nav:open" | "vibe-nav:rename" => {
            vibe_sidebar_nav(app, &action["vibe-nav:".len()..]);
        }
        "chat-rename" => {
            let title = app.get_vibe_chat().title.to_string();
            ask_text(app, "Rename Chat", "Chat title", "Rename", &title, |_, t| {
                plugins::with(|p| {
                    p.set_value("rename_title", serde_json::Value::String(t));
                    p.action("rename_save");
                });
            });
        }
        // Left empty, the plugin names it from the first message.
        "chat-worktree" => ask_text_or_empty(app, "New Worktree Chat", "Name, e.g. fix-parser · empty: named from your first message", "Create", |_, name| {
            plugins::with(|p| {
                p.set_value("worktree_name", serde_json::Value::String(name));
                p.action("worktree_create");
            });
        }),
        "chat-group-new" => {
            let session = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default().session;
            ask_text(app, "New Group", "Group name", "Create", "", move |_, name| {
                plugins::with(|p| p.action(&format!("group_set:{session}:{name}")));
            });
        }
        _ if action.starts_with("chat-group:") || action == "chat-group-clear" || action == "chat-archive" => {
            let session = plugins::with(|p| p.panel.as_ref().and_then(|x| x.values.get("_toolbar").map(vibe::toolbar))).unwrap_or_default().session;
            let a = match action {
                "chat-group-clear" => format!("group_clear:{session}"),
                "chat-archive" => format!("archive:{session}"),
                _ => format!("group_set:{session}:{}", &action["chat-group:".len()..]),
            };
            plugins::with(|p| p.action(&a));
        }
        // Vibe's sheets: All History…, Agent Map, Plan & Usage…, Send Feedback….
        _ if action.starts_with("sheet:") => open_sheet(app, &action["sheet:".len()..]),
        // Vibe's picker shortcuts: the composer opens its menu,
        // the sidebar footer its branch menu.
        _ if action.starts_with("composer-key:") => composer_key(app, &action["composer-key:".len()..]),
        "vibe-recent" | "vibe-recent-back" => switch_to_recent(app, action == "vibe-recent"),
        _ => return false,
    }
    true
}

/// Chat and Review: prompts, snapshots, the review sheet and its sources. True when `action` was one of these.
pub(crate) fn chat_menu(app: &AppWindow, state: &Rc<RefCell<State>>, _perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    match action {
        "composer-paste-text" => {
            let keys = app.global::<ComposerKeys>();
            keys.set_paste_tick(keys.get_paste_tick() + 1);
        }
        "snapshot-last" | "snapshot-pick" => take_snapshot(app, action == "snapshot-pick"),
        _ if action.starts_with("chat-plugin:") => {
            let a = action["chat-plugin:".len()..].to_owned();
            plugins::with(|p| p.action(&a));
        }
        // The review sheet: a file picked in its tree, Open File, close.
        _ if action.starts_with("review-pick:") => {
            let root = state.borrow().root.clone();
            show_review_file(app, &root, &action["review-pick:".len()..]);
        }
        "review-open-file" => {
            let root = state.borrow().root.clone();
            let path = root.join(app.get_review_path().as_str());
            app.set_review_open(false);
            set_mode(app, state, WorkspaceMode::LockIn);
            let mut s = state.borrow_mut();
            s.open_file(&path);
            app.set_selected_path(path.to_string_lossy().as_ref().into());
            refresh_editor(app, &s);
        }
        // The reviewed file, or the chat's folder, in another editor.
        _ if action.starts_with("review-open-in:") => {
            let path = state.borrow().root.join(app.get_review_path().as_str());
            open_in_editor(app, &action["review-open-in:".len()..], &path, None);
        }
        _ if action.starts_with("chat-open-in:") => {
            let folder = chat_folder(&state.borrow().root);
            open_in_editor(app, &action["chat-open-in:".len()..], &folder, None);
        }
        "chat-reveal-folder" => reveal(&chat_folder(&state.borrow().root)),
        // Vibe ▸ Add Project Folder…: its conversations join
        // the sidebar. Deferred: the dialog runs a nested event loop.
        "vibe-add-project" => {
            let start = state.borrow().root.clone();
            slint::Timer::single_shot(Duration::ZERO, move || {
                if let Some(folder) = rfd::FileDialog::new().set_title("Add Project Folder").set_directory(&start).pick_folder() {
                    let folder = korupsi_plugin_sdk::dirs::canonicalize(&folder).unwrap_or(folder);
                    plugins::with(|p| p.action(&format!("project_add:{}", folder.display())));
                }
            });
        }
        // Vibe ▸ Clone Repository…: the address, then the
        // folder it goes in; the plugin clones in the background and adds
        // it as a project.
        "vibe-clone-repo" => {
            let start = state.borrow().root.parent().map(std::path::Path::to_path_buf).unwrap_or_else(|| state.borrow().root.clone());
            ask_text(app, "Clone Repository", "https://github.com/org/repo.git", "Choose Folder…", "", move |_, url| {
                let url = url.trim().to_owned();
                if url.is_empty() {
                    return;
                }
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(parent) = rfd::FileDialog::new().set_title("Clone Into Folder").set_directory(&start).pick_folder() {
                        plugins::with(|p| {
                            p.set_value("clone_url", serde_json::json!(url));
                            p.set_value("clone_parent", serde_json::json!(parent.display().to_string()));
                            p.action("project_clone");
                        });
                    }
                });
            });
        }
        // Previous / Next Prompt: your messages in the chat on screen.
        "chat-prompt-prev" | "chat-prompt-next" => {
            let forward = action == "chat-prompt-next";
            let target = BODY_ROWS.with(|rows| CHAT.with(|c| {
                let c = c.borrow();
                chat_list::ChatList::prompt_target(&rows.borrow(), c.tops(), c.y, forward)
            }));
            match target {
                Some(row) => {
                    CHAT.with(|c| {
                        let mut c = c.borrow_mut();
                        let top = c.tops().get(row).copied().unwrap_or(0.0);
                        let room = (c.total() - c.h).max(0.0);
                        c.following = false;
                        c.scroll_request = Some((top - chat_list::ChatList::PROMPT_MARGIN).clamp(0.0, room));
                    });
                    place_body(app);
                }
                None => app.set_status(if forward { "No later prompt".into() } else { "No earlier prompt in what's loaded".into() }),
            }
        }
        "review-close" => app.set_review_open(false),
        "review-find" => {
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-ws" => {
            let next = !format::prefs().diff_hide_ws;
            format::update_prefs(|p| p.diff_hide_ws = next);
            app.set_review_hide_ws(next);
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-collapsed" => {
            let next = !format::prefs().diff_collapsed;
            format::update_prefs(|p| p.diff_collapsed = next);
            app.set_review_collapsed(next);
            let rel = app.get_review_path().to_string();
            let root = git_root(&state.borrow().root);
            show_review_file(app, &root, &rel);
        }
        "review-toggle-colorblind" => {
            let next = !format::prefs().diff_colorblind;
            format::update_prefs(|p| p.diff_colorblind = next);
            app.set_review_colorblind(next);
        }
        // Mention in Chat: the file goes with the next message (as `@file`).
        // The review sheet's source (remembered across opens).
        "review-source-uncommitted" => {
            format::update_prefs(|p| p.review_scope = "uncommitted".into());
            let root = state.borrow().root.clone();
            open_review(app, &root, "");
        }
        "review-source-chat" => {
            format::update_prefs(|p| p.review_scope = "chat".into());
            plugins::with(|p| p.action("review_all"));
        }
        "review-source-branch" | "review-source-commit" => {
            let scope = if action == "review-source-commit" { "commit" } else { "branch" };
            format::update_prefs(|p| p.review_scope = scope.into());
            let root = git_root(&state.borrow().root);
            let source = if scope == "commit" {
                Some(ReviewSource::LastCommit)
            } else {
                review_base(&root).map(ReviewSource::Branch)
            };
            match source.ok_or_else(|| "No main or master branch to compare with.".to_owned()).and_then(|s| review_source_texts(&root, &s)) {
                Ok((title, texts)) if texts.is_empty() => app.set_status(format!("{title}: no changes").into()),
                Ok((title, texts)) => open_review_texts(app, &root, &title, texts),
                Err(e) => app.set_status(e.into()),
            }
        }
        "review-cite" => {
            let rel = app.get_review_path().to_string();
            if rel.is_empty() {
                return true;
            }
            let root = git_root(&state.borrow().root);
            let lines = REVIEW_TEXTS
                .with(|r| r.borrow().iter().find(|(p, _, _)| p == &rel).map(|(_, b, a)| sidebar::text_diff(b, a).0))
                .unwrap_or_else(|| sidebar::review_diff(&root, &rel));
            let changed: Vec<_> = lines.iter().filter(|l| l.kind == 1 || l.kind == 2).take(30).collect();
            let (first, last) = changed
                .iter()
                .filter_map(|l| (l.new > 0).then_some(l.new).or_else(|| (l.old > 0).then_some(l.old)))
                .fold((usize::MAX, 0usize), |(lo, hi), n| (lo.min(n), hi.max(n)));
            let source = if first <= last {
                chat_select::quote_source(&rel, first, last)
            } else {
                format!("`{rel}`")
            };
            let snippet = if changed.is_empty() {
                String::new()
            } else {
                changed
                    .iter()
                    .map(|l| format!("{}{}", if l.kind == 1 { "+" } else { "-" }, l.text))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let body = if snippet.is_empty() { source } else { format!("{source}\n{snippet}") };
            app.set_review_open(false);
            let id = COMPOSER_SCROLL.with(|c| c.borrow().0.clone());
            let id = if id.is_empty() { "input".to_owned() } else { id };
            if quote_into_composer(app, &id, &body) {
                app.set_status("Cited diff in chat: add your comment under it".into());
            }
        }
        "review-mention" => {
            let path = state.borrow().root.join(app.get_review_path().as_str());
            app.set_review_open(false);
            plugins::with(|p| {
                p.set_value("path", serde_json::Value::String(path.to_string_lossy().into_owned()));
                p.action("attach_file");
            });
        }
        // The chat's changes (or last-used Compare scope).
        "chat-review-all" => match format::prefs().review_scope.as_str() {
            "uncommitted" => {
                let root = state.borrow().root.clone();
                open_review(app, &root, "");
            }
            "branch" => {
                let root = git_root(&state.borrow().root);
                match review_base(&root)
                    .map(ReviewSource::Branch)
                    .ok_or_else(|| "No main or master branch to compare with.".to_owned())
                    .and_then(|s| review_source_texts(&root, &s))
                {
                    Ok((title, texts)) if !texts.is_empty() => open_review_texts(app, &root, &title, texts),
                    _ => plugins::with(|p| p.action("review_all")),
                }
            }
            "commit" => {
                let root = git_root(&state.borrow().root);
                match review_source_texts(&root, &ReviewSource::LastCommit) {
                    Ok((title, texts)) if !texts.is_empty() => open_review_texts(app, &root, &title, texts),
                    _ => plugins::with(|p| p.action("review_all")),
                }
            }
            _ => plugins::with(|p| p.action("review_all")),
        },
        // The toolbar's changes chip: the inspector's Changes.
        "chat-changes" => {
            app.set_vibe_inspector_shown(true);
            app.set_vibe_inspector_tab(0);
            plugins::with(|p| p.action("changes_refresh"));
            refresh_inspector(app);
        }
        "git-cancel" => plugins::with(|p| p.action("git_cancel")),
        "commit-generate" | "commit-do" | "commit-push" => {
            let root = app.get_vibe_commit_root().to_string();
            let message = app.get_vibe_commit_message().trim().to_owned();
            plugins::with(|p| {
                p.set_value("commit_root", serde_json::Value::String(root));
                if action != "commit-generate" {
                    p.set_value("commit_message", serde_json::Value::String(message));
                    p.action(if action == "commit-push" { "commit_push" } else { "commit_do" });
                } else {
                    p.action("commit_generate");
                }
            });
        }
        _ => return false,
    }
    true
}

/// Phone, folding, debugging, git, markdown, settings, the window and help. True when `action` was one of these.
pub(crate) fn more_menu(app: &AppWindow, state: &Rc<RefCell<State>>, perf_timer: &Rc<RefCell<Option<slint::Timer>>>, action: &str) -> bool {
    use palette::Action as A;
    match action {
        "phone" => app.invoke_phone_action("open".into()),
        "fold" | "unfold" | "fold-all" | "unfold-all" => {
            let mut s = state.borrow_mut();
            let e = s.editor_mut();
            let done = match action {
                "fold" => e.fold(),
                "unfold" => e.unfold(),
                "fold-all" => {
                    e.fold_all();
                    true
                }
                _ => {
                    e.unfold_all();
                    true
                }
            };
            if !done {
                s.status = if action == "fold" { "Nothing to fold here".into() } else { "Nothing folded here".into() };
            }
            refresh_editor(app, &s);
        }
        "jump-to-definition" => jump_to_definition(app, state),
        "debug-start" | "debug-run" => start_debugging_default(app, state, action == "debug-run"),
        "toggle-breakpoint" => {
            let line = state.borrow().editor().caret().0;
            toggle_breakpoint(app, state, line);
        }
        "open-launch-json" | "open-tasks-json" => open_debug_json(app, state, action == "open-launch-json"),
        _ if action.starts_with("git:") => git_command(app, state, &action["git:".len()..]),
        // Source Control's "⋯": the Git commands, in the palette.
        "git-more" => open_palette(app, state, ">git "),
        // Vibe's sidebar footer.
        "vibe-reveal" => reveal(&state.borrow().root),
        "vibe-new-branch" => {
            state.borrow_mut().prompt = Some(Prompt::Branch("HEAD".into()));
            app.set_git_prompt("New branch from the current one".into());
            app.set_git_prompt_text(SharedString::new());
            app.invoke_focus_git_prompt();
        }
        _ if action.starts_with("vibe-checkout:") => {
            let root = git_root(&state.borrow().root);
            let branch = &action["vibe-checkout:".len()..];
            let message = korupsi_git::Git::new(&root)
                .checkout(branch)
                .map_or_else(|e| format!("Git: {}", e.to_string().trim()), |()| format!("Switched to {branch}"));
            app.set_status(message.into());
            refresh_git(app, &root);
        }
        "markdown-preview" => run_action(app, state, A::ToggleMarkdownPreview),
        "markdown-split" => run_action(app, state, A::ToggleMarkdownSplit),
        "settings" => open_settings(app),
        "toggle-screen-share" => {
            let on = !plugin_view::SCREEN_SHARE.load(std::sync::atomic::Ordering::Relaxed);
            plugin_view::SCREEN_SHARE.store(on, std::sync::atomic::Ordering::Relaxed);
            app.set_screen_share(on);
            app.set_status(if on { "Screen Sharing Mode: keys, emails and your home folder are hidden in chats".into() } else { "Screen Sharing Mode is off".into() });
            refresh_plugin_panel(app);
        }
        "toggle-fps" => {
            let mut timer = perf_timer.borrow_mut();
            if timer.take().is_some() {
                app.set_perf_shown(false);
            } else {
                *timer = Some(perf::start_now(app));
            }
        }
        "go-back" | "go-forward" => {
            let mut s = state.borrow_mut();
            s.go(action == "go-back");
            if let Some(p) = s.editor().path.clone() {
                app.set_selected_path(p.to_string_lossy().as_ref().into());
            }
            refresh_editor(app, &s);
        }
        _ if action.starts_with("theme:") => {
            let index: usize = action["theme:".len()..].parse().unwrap_or(0);
            let id = THEMES.with(|t| t.borrow().get(index).map(|t| t.id.clone()));
            if let Some(id) = id {
                theme::save(&id);
                apply_theme(app, Some(&id));
                refresh_editor(app, &state.borrow());
            }
        }
        "minimize" => app.window().set_minimized(true),
        "zoom" => app.window().set_maximized(!app.window().is_maximized()),
        "fullscreen" => app.window().set_fullscreen(!app.window().is_fullscreen()),
        "help-docs" => open_url("https://github.com/reistudiodev/korupsi"),
        "about" => {
            let mut s = state.borrow_mut();
            status(app, &mut s, format!("Korupsi {} (Slint)", env!("CARGO_PKG_VERSION")));
        }
        _ => return false,
    }
    true
}
