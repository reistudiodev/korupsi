//! The app's handlers run against the real window, built on Slint's
//! testing backend (no screen, no event loop): what a click or a menu item
//! does, checked on the window's properties and on disk.

use super::*;

/// A window and a state over `root`, as `main` makes them.
pub(crate) fn app(root: &std::path::Path) -> (AppWindow, Rc<RefCell<State>>) {
    // Settings (breakpoints, trust) go to a scratch folder, not the user's.
    static SETTINGS: std::sync::Once = std::sync::Once::new();
    SETTINGS.call_once(|| {
        let dir = std::env::temp_dir().join(format!("korupsi-ui-settings-{}", std::process::id()));
        // SAFETY: set once, before any test reads it (every test starts here).
        unsafe { std::env::set_var("KORUPSI_DESKTOP_SETTINGS", dir) };
    });
    // Once per test thread: a test may open two windows.
    thread_local! {
        static BACKEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if !BACKEND.with(|b| b.replace(true)) {
        i_slint_backend_testing::init_no_event_loop();
    }
    let app = AppWindow::new().unwrap();
    let state = Rc::new(RefCell::new(State::new(root.to_path_buf(), recent::Recent::in_memory())));
    (app, state)
}

/// A scratch folder (made fresh) under the temp folder.
pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("korupsi-ui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    korupsi_plugin_sdk::dirs::canonicalize(&dir).unwrap()
}

/// A repository with one commit of `files`.
pub(crate) fn repo(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = scratch(name);
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "core.autocrlf", "false"]);
    git(&["config", "commit.gpgsign", "false"]);
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "first"]);
    dir
}

pub(crate) fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn an_open_file_follows_the_disk() {
    let dir = scratch("disk");
    let file = dir.join("a.rs");
    std::fs::write(&file, "fn a() {}\n").unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().open_file(&file);
    std::fs::write(dir.join("b.rs"), "").unwrap();

    // Changed outside, no edits here: the tab shows the new text.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "fn changed() {}\n").unwrap();
    check_open_files(&app, &state);
    assert_eq!(state.borrow().editor().rope().to_string(), "fn changed() {}\n");

    // Edited here and changed outside: the edits stay, the user is told.
    state.borrow_mut().editor_mut().insert("// mine\n");
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&file, "theirs\n").unwrap();
    check_open_files(&app, &state);
    assert!(state.borrow().editor().rope().to_string().contains("mine"));
    assert!(app.get_status().contains("changed on disk"), "{}", app.get_status());
    // Saving now asks first instead of writing.
    {
        let mut s = state.borrow_mut();
        editor_key_rest(&mut s, 's', true, true, false);
        assert!(s.want_save_conflict);
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs\n");
}

#[test]
fn source_control_commands_run_git() {
    let dir = repo("git", &[("a.txt", "one\n")]);
    let (app, state) = app(&dir);

    // Stash and pop the latest stash.
    // A different size: git can take a same-size rewrite within the same
    // second for the unchanged file ("racy clean").
    std::fs::write(dir.join("a.txt"), "second version\n").unwrap();
    git_command(&app, &state, "stash");
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    assert!(git_out(&dir, &["stash", "list"]).contains("stash@{0}"));
    git_command(&app, &state, "pop-latest-stash");
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "second version\n");

    // Stage all, commit from the field, undo it (message back in the field).
    app.set_commit_message("second".into());
    git_command(&app, &state, "stage-all");
    assert!(git_out(&dir, &["diff", "--cached", "--name-only"]).contains("a.txt"));
    git_command(&app, &state, "commit");
    assert!(git_out(&dir, &["log", "--format=%s"]).starts_with("second"));
    git_command(&app, &state, "undo-commit");
    assert_eq!(app.get_commit_message().as_str(), "second");
    assert!(git_out(&dir, &["log", "--format=%s"]).starts_with("first"));

    // Create Branch…: the name field, then Enter.
    git_command(&app, &state, "create-branch");
    assert!(app.get_git_prompt().contains("New branch"));
    assert!(matches!(state.borrow().prompt, Some(Prompt::Branch(_))));
}

#[test]
fn pickers_list_branches_and_run_the_choice() {
    let dir = repo("pick", &[("a.txt", "one\n")]);
    git_out(&dir, &["branch", "feature"]);
    let (app, state) = app(&dir);
    git_command(&app, &state, "checkout");
    let picks = state.borrow().palette_picker.as_ref().map(|p| p.iter().map(|c| c.title.clone()).collect::<Vec<_>>());
    // The current branch isn't offered.
    assert_eq!(picks, Some(vec!["feature".to_owned()]));
    assert!(app.get_palette_open());
    git_picked(&app, &state, "checkout", "feature");
    assert_eq!(git_out(&dir, &["branch", "--show-current"]).trim(), "feature");
    // Nothing to pick: said so, no palette.
    app.set_palette_open(false);
    git_command(&app, &state, "apply-stash");
    assert!(!app.get_palette_open());
    assert!(app.get_status().contains("no stashes"), "{}", app.get_status());
}

#[test]
fn a_changed_file_opens_its_diff_and_a_conflicted_one_its_conflicts() {
    let dir = repo("open-diff", &[("a.txt", "one\n")]);
    std::fs::write(dir.join("a.txt"), "two\n").unwrap();
    let (app, state) = app(&dir);
    git_change_action(&app, &state, "open-diff", "a.txt", false);
    assert!(app.get_gd_shown());
    assert_eq!(app.get_gd_title().as_str(), "a.txt (Working Tree)");
    assert_eq!(app.get_gd_rows().row_count(), 3);
    // A hunk staged from the view: the staged side now has it.
    git_diff_action(&app, &state, "stage-hunk", 0, false, false);
    assert!(git_out(&dir, &["diff", "--cached"]).contains("+two"));
    assert_eq!(app.get_gd_rows().row_count(), 0);
    // Opening a file puts the diff away.
    state.borrow_mut().open_file(&dir.join("a.txt"));
    refresh_editor(&app, &state.borrow());
    assert!(!app.get_gd_shown());

    // A conflicted file opens the conflict view instead.
    let g = |args: &[&str]| {
        std::process::Command::new("git").arg("-C").arg(&dir).args(args).output().unwrap();
    };
    g(&["commit", "-qm", "two"]);
    g(&["switch", "-q", "-c", "other", "HEAD~1"]);
    std::fs::write(dir.join("a.txt"), "three\n").unwrap();
    g(&["commit", "-qam", "three"]);
    g(&["switch", "-q", "main"]);
    g(&["merge", "other"]);
    git_change_action(&app, &state, "open-diff", "a.txt", false);
    assert!(app.get_cf_shown() && !app.get_gd_shown());
    assert_eq!(app.get_cf_count(), 1);
    conflict_action(&app, &state, "incoming", 0);
    assert_eq!(app.get_cf_count(), 0);
    conflict_action(&app, &state, "mark-resolved", -1);
    assert!(!app.get_cf_shown());
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "three\n");
}

#[test]
fn links_in_a_reply_open_files_and_decode() {
    assert_eq!(percent_decode("open:3:my%20file.rs"), "open:3:my file.rs");
    assert_eq!(percent_decode("100%"), "100%");
    let dir = scratch("links");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "a\nb\nc\n").unwrap();
    let (app, state) = app(&dir);
    follow_link(&app, &state, "src/main.rs#L3");
    assert_eq!(state.borrow().editor().path.as_deref(), Some(dir.join("src/main.rs").as_path()));
    assert_eq!(state.borrow().editor().caret().0, 2);
    follow_link(&app, &state, "src/main.rs:2");
    assert_eq!(state.borrow().editor().caret().0, 1);
    follow_link(&app, &state, "nope.rs");
    assert!(app.get_status().contains("Can't open"));
}

#[test]
fn links_in_vibe_show_the_file_in_the_review_sheet() {
    let dir = scratch("vibe-links");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/main.rs"), "a\nb\n").unwrap();
    let (app, state) = app(&dir);
    app.set_workspace_mode(WorkspaceMode::Vibe as i32);
    follow_link(&app, &state, "src/main.rs:2");
    assert!(app.get_review_open());
    assert_eq!(app.get_workspace_mode(), WorkspaceMode::Vibe as i32, "stays in Vibe");
    assert_eq!(app.get_review_path().as_str(), "src/main.rs");
    let lines: Vec<_> = app.get_review_lines().iter().map(|l| (l.kind, l.text.to_string())).collect();
    assert_eq!(lines, [(1, "a".to_string()), (1, "b".to_string())], "an unchanged file shows as it is");
    assert!(state.borrow().editor().path.is_none(), "the editor stays as it was");
    assert!(!app.get_review_md(), "code has no preview");
}

#[test]
fn markdown_in_the_review_sheet_has_its_preview() {
    let dir = scratch("vibe-md");
    std::fs::write(dir.join("plan.md"), "# Plan\n\n| a | b |\n|---|---|\n| 1 | 2 |\n").unwrap();
    let (app, state) = app(&dir);
    app.set_workspace_mode(WorkspaceMode::Vibe as i32);
    follow_link(&app, &state, "plan.md");
    assert!(app.get_review_open());
    assert!(app.get_review_md());
    let kinds: Vec<i32> = app.get_review_md_blocks().iter().map(|b| b.kind).collect();
    assert_eq!(kinds, [0, 6, 6], "a heading, then the table's two rows");
}

/// The languages that ship with the app (as `main` loads them).
fn bundled_languages() -> highlight::Languages {
    let langs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/languages");
    let folders: Vec<PathBuf> = std::fs::read_dir(langs).unwrap().flatten().map(|e| e.path()).collect();
    highlight::Languages::from_plugins(&folders)
}

#[test]
fn folding_hides_a_block_and_the_caret_steps_over_it() {
    let dir = scratch("fold");
    let file = dir.join("a.rs");
    std::fs::write(&file, "use x;\nfn a() {\n    x();\n    y();\n}\nfn b() {}\n").unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().languages = bundled_languages();
    state.borrow_mut().open_file(&file);
    {
        let mut s = state.borrow_mut();
        let e = s.editor_mut();
        e.go_to_line(2);
        assert!(e.fold());
        // The caret went to the fold's first line; lines 2-3 are hidden.
        assert_eq!(e.caret().0, 1);
        let numbers: Vec<usize> = e.visible_lines().iter().map(|l| l.number).collect();
        assert_eq!(numbers, [0, 1, 4, 5, 6]);
        assert_eq!(e.visible_lines()[1].fold, 2);
        assert_eq!((e.line_at_row(2), e.row_of(4), e.row_of(2)), (4, Some(2), None));
        // Down from the folded line lands below it.
        e.move_caret(Move::Down);
        assert_eq!(e.caret().0, 4);
        // Typing on the folded line keeps the fold.
        e.go_to_line(1);
        e.move_caret(Move::End);
        e.insert(" ");
        assert_eq!(e.folds.len(), 1);
        // A line typed above moves the fold with it.
        e.go_to_line(0);
        e.move_caret(Move::Home);
        e.move_caret(Move::Home);
        e.insert("// top\n");
    }
    refresh_editor(&app, &state.borrow());
    {
        let s = state.borrow();
        assert_eq!(s.editor().folds.iter().next(), Some((&2, &4)));
        assert_eq!(app.get_cursor_row(), 1);
    }
    menu_action(&app, &state, &Rc::new(RefCell::new(None)), "unfold-all");
    assert!(state.borrow().editor().folds.is_empty());
    // The gutter marker folds it again.
    let row = state.borrow().editor().row_of(2).unwrap() as i32;
    {
        let mut s = state.borrow_mut();
        let line = s.editor().line_at_row(row as usize);
        s.editor_mut().toggle_fold_at(line);
        assert_eq!(s.editor().folds.len(), 1);
    }
}

#[test]
fn jump_to_definition_opens_the_definition() {
    let dir = scratch("jump");
    std::fs::write(dir.join("lib.rs"), "pub fn helper() -> u32 {\n    1\n}\n").unwrap();
    std::fs::write(dir.join("main.rs"), "fn main() {\n    helper();\n}\n").unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().languages = bundled_languages();
    state.borrow_mut().open_file(&dir.join("main.rs"));
    let (id, at) = {
        let mut s = state.borrow_mut();
        s.editor_mut().select_at(1, 6, 0);
        (s.editor().id.unwrap(), s.editor().caret_utf16())
    };
    let found = editor_core::syntax::find_definitions(id, at, Some(&dir), &std::sync::atomic::AtomicBool::new(false));
    assert_eq!(found.len(), 1, "{found:?}");
    show_definitions(&app, &state, found);
    let s = state.borrow();
    assert_eq!(s.editor().path.as_deref(), Some(dir.join("lib.rs").as_path()));
    assert_eq!(s.editor().selected_text().as_deref(), Some("helper"));
    // Go Back has where the jump started.
    assert_eq!(s.back.last().map(|(p, _)| p.clone()), Some(dir.join("main.rs")));
}

#[test]
fn a_debug_session_from_the_window() {
    let env = korupsi_dap::env::load();
    if korupsi_dap::env::find("python3", &env).is_none() {
        return;
    }
    let dir = scratch("dbg-window");
    std::fs::write(dir.join("adapter.py"), debug::tests::MOCK_ADAPTER).unwrap();
    std::fs::write(dir.join("prog.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::create_dir_all(dir.join(".vscode")).unwrap();
    std::fs::write(
        dir.join(".vscode/launch.json"),
        r#"{ "adapters": { "mock": { "command": "python3", "args": ["${workspaceFolder}/adapter.py"] } },
             "configurations": [ { "name": "Mock", "type": "mock", "request": "launch", "program": "${workspaceFolder}/prog.txt" } ] }"#,
    )
    .unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().open_file(&dir.join("prog.txt"));
    // A click on line 2's number sets a breakpoint there.
    toggle_breakpoint(&app, &state, 1);
    assert_eq!(app.get_dbg_breakpoints().row_count(), 1);
    assert_eq!(debug_marks(&state.borrow()).0, vec![(1, true)]);
    // A new line above moves it along.
    {
        let mut s = state.borrow_mut();
        s.editor_mut().go_to_line(0);
        s.editor_mut().insert("zero\n");
    }
    assert_eq!(debug_marks(&state.borrow()).0, vec![(2, true)]);
    std::fs::write(dir.join("prog.txt"), "zero\none\ntwo\nthree\n").unwrap();

    let debug::Prepared::Debug(plan) = debug::prepare(&dir, "Mock", None, false) else { panic!() };
    launch_session(&app, &state, *plan);
    let tick_until = |what: &str, done: &dyn Fn() -> bool| {
        for _ in 0..200 {
            debug_tick(&app, &state);
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("{what}: {}", app.get_dbg_title());
    };
    tick_until("stopped", &|| app.get_dbg_stopped() && app.get_dbg_frames().row_count() == 2);
    // The stop's line is shown (the mock stops on line 2 of its program).
    assert_eq!(state.borrow().editor().caret().0, 1);
    assert_eq!(debug_marks(&state.borrow()).1, Some(1));
    assert!(app.get_dbg_title().contains("Paused on breakpoint"), "{}", app.get_dbg_title());
    debug_action(&app, &state, "next", "");
    tick_until("stepped", &|| app.get_dbg_stopped() && debug_marks(&state.borrow()).1 == Some(2));
    debug_action(&app, &state, "continue", "");
    tick_until("ended", &|| !app.get_dbg_active());
    assert!((0..app.get_dbg_console().row_count()).any(|i| app.get_dbg_console().row_data(i).unwrap().text.contains("hello from the program")));
}

#[test]
fn the_plugins_sidebar_filters_and_offers_what_each_plugin_can_do() {
    let plugins = scratch("plugins-sidebar");
    for (name, title) in [("alpha-agent", "Alpha Agent"), ("beta-viewer", "Beta Viewer")] {
        let dir = plugins.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "name": name, "version": "1.0.0", "entry": name,
            "ui": { "type": "declarative", "title": title },
            "permissions": { "workspace": "read", "reason": "test" },
        });
        std::fs::write(dir.join("plugin.json"), manifest.to_string()).unwrap();
    }
    // SAFETY: only this test reads the plugins folder from the environment.
    unsafe { std::env::set_var("KORUPSI_PLUGINS", &plugins) };
    let root = scratch("plugins-sidebar-root");
    let (app, state) = app(&root);
    let names = |app: &AppWindow| app.get_plugins().iter().filter(|p| !p.header && p.kind == 0).map(|p| p.name.to_string()).collect::<Vec<_>>();

    refresh_plugins(&app, &mut state.borrow_mut());
    let mine: Vec<_> = names(&app).into_iter().filter(|n| n == "alpha-agent" || n == "beta-viewer").collect();
    assert_eq!(mine, ["alpha-agent", "beta-viewer"]);
    let alpha = app.get_plugins().iter().find(|p| p.name == "alpha-agent").unwrap();
    assert!(alpha.removable && alpha.asks && !alpha.running);

    app.set_plugin_filter("beta".into());
    refresh_plugins(&app, &mut state.borrow_mut());
    assert_eq!(names(&app), ["beta-viewer"]);

    // Settings (JSON)… makes the folder's settings file and opens it.
    plugin_menu_act(&app, &state, "settings", "beta-viewer");
    let file = root.join(".korupsi").join("settings.json");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\n}\n");
    assert_eq!(state.borrow().editor().path.as_deref(), Some(file.as_path()));
}

/// Two windows in one process keep their own state (window.rs), as two
/// processes did: a diff open in one isn't in the other, and a handle
/// upgraded marks its window.
#[test]
fn two_windows_keep_their_own_state() {
    let one = repo("window-one", &[("a.txt", "one\n")]);
    let two = repo("window-two", &[("b.txt", "one\n")]);
    std::fs::write(one.join("a.txt"), "changed\n").unwrap();
    let (a, b) = (window::new_id(), window::new_id());
    let (app_a, state_a) = {
        let _w = window::enter(a);
        let (app, state) = app(&one);
        app.set_window_id(a as i32);
        (app, state)
    };
    let (app_b, _state_b) = {
        let _w = window::enter(b);
        let (app, state) = app(&two);
        app.set_window_id(b as i32);
        (app, state)
    };
    {
        let _w = window::enter(a);
        git_change_action(&app_a, &state_a, "open-diff", "a.txt", false);
        assert!(app_a.get_gd_shown());
        assert!(git_diff::with(|v| v.path.clone()).is_some());
    }
    {
        let _w = window::enter(b);
        assert!(git_diff::with(|_| ()).is_none(), "window B has no diff open");
        assert!(!app_b.get_gd_shown());
    }
    // A callback in A reaching B's handle works in B from then on.
    let _w = window::enter(a);
    let weak_b = app_b.as_weak();
    assert!(weak_b.upgrade().is_some());
    assert_eq!(window::current(), b);
    assert!(git_diff::with(|_| ()).is_none());
    // A closed window's state goes; the other's stays.
    window::forget(b);
    window::set(a);
    assert!(git_diff::with(|_| ()).is_some());
}

#[test]
fn a_folder_open_in_a_mode_opens_once() {
    let dir = scratch("once");
    // Window 1 has the folder open in Vibe.
    let first = window::new_id();
    let (one, _) = {
        let _w = window::enter(first);
        WORKSPACE.with(|w| *w.borrow_mut() = Some(dir.clone()));
        app(&dir)
    };
    one.set_welcome(false);
    one.set_workspace_mode(WorkspaceMode::Vibe as i32);
    WINDOWS.with(|w| w.borrow_mut().push((first, one.clone_strong())));

    // A new window on its welcome page, Vibe picked: the folder isn't opened
    // a second time; the window stays on its welcome page.
    let second = window::new_id();
    let _w = window::enter(second);
    let (two, state) = app(&std::env::temp_dir());
    two.set_welcome(true);
    two.set_workspace_mode(WorkspaceMode::Vibe as i32);
    switch_folder(&two, &state, dir.clone());
    assert!(two.get_welcome());
    assert!(two.get_status().contains("already open in Vibe"), "{}", two.get_status());
    assert_ne!(state.borrow().root, dir);

    // In Agent mode it's a distinct workspace mode: it opens cleanly.
    two.set_workspace_mode(WorkspaceMode::Agent as i32);
    switch_folder(&two, &state, dir.clone());
    assert!(!two.get_welcome());
    assert_eq!(state.borrow().root, dir);
    assert_eq!(WORKSPACE.with(|w| w.borrow().clone()), Some(dir.clone()));
    assert_eq!(current_mode(&two), WorkspaceMode::Agent);

    // A third window trying to open the same folder in Agent mode is deduplicated.
    WINDOWS.with(|w| w.borrow_mut().push((second, two.clone_strong())));
    let third = window::new_id();
    let _w3 = window::enter(third);
    let (three, state3) = app(&std::env::temp_dir());
    three.set_welcome(true);
    three.set_workspace_mode(WorkspaceMode::Agent as i32);
    switch_folder(&three, &state3, dir.clone());
    assert!(three.get_welcome());
    assert!(three.get_status().contains("already open in Agent"), "{}", three.get_status());
    assert_ne!(state3.borrow().root, dir);

    // In Lock In it's another workspace: it opens.
    three.set_workspace_mode(WorkspaceMode::LockIn as i32);
    switch_folder(&three, &state3, dir.clone());
    assert!(!three.get_welcome());
    assert_eq!(state3.borrow().root, dir);

    WINDOWS.with(|w| w.borrow_mut().retain(|(id, _)| *id != first && *id != second));
    window::forget(first);
    window::forget(second);
    window::forget(third);
}

#[test]
fn three_workspace_modes_cycle_and_name_round_trip() {
    assert_eq!(WorkspaceMode::LockIn.next(), WorkspaceMode::Vibe);
    assert_eq!(WorkspaceMode::Vibe.next(), WorkspaceMode::Agent);
    assert_eq!(WorkspaceMode::Agent.next(), WorkspaceMode::LockIn);
    assert_eq!(WorkspaceMode::from_name("vibe"), WorkspaceMode::Vibe);
    assert_eq!(WorkspaceMode::from_name("agent"), WorkspaceMode::Agent);
    assert_eq!(WorkspaceMode::from_name("lockIn"), WorkspaceMode::LockIn);
    assert_eq!(WorkspaceMode::from_name("lock-in"), WorkspaceMode::LockIn);
    assert_eq!(VIBE_PLUGIN, "makelar-code");
    assert_eq!(AGENT_PLUGIN, "korupsi-bot");
}

#[test]
fn agent_mode_launches_without_project_folder_and_populates_three_pane_roster() {
    let dir = scratch("agent-free");
    let wid = window::new_id();
    let _w = window::enter(wid);
    let (win, state) = app(&dir);
    win.set_welcome(true);
    let recent_before = state.borrow().recent.folders.len();

    // Launch Agent mode directly without opening a project folder.
    launch_agent_workspace(&win, &state);
    assert!(!win.get_welcome());
    assert_eq!(current_mode(&win), WorkspaceMode::Agent);
    assert!(!HAS_PROJECT_FOLDER.with(|h| h.get()));
    assert_eq!(state.borrow().recent.folders.len(), recent_before, "agent-home must not pollute Recent");

    // Populate native 3-pane Agent chrome from a `_bot_host` snapshot.
    let snap = serde_json::json!({
        "screen": "chat",
        "activeBotId": "chief-of-staff",
        "skillDrafts": 1,
        "skillsCount": 3,
        "activeCount": 1,
        "maxConcurrent": 4,
        "bots": [
            {
                "id": "chief-of-staff",
                "name": "Chief of Staff",
                "title": "Team coordinator",
                "department": "Executive",
                "section": "Pinned",
                "role": "cos",
                "engine": "claude",
                "engineLabel": "Claude Code",
                "pinned": true,
                "busy": true,
                "activity": "Thinking…",
                "pendingApprovals": 0,
                "unread": 0,
                "preview": "Delegating code review",
                "cwd": "",
                "hasOwnCwd": false,
                "trust": "ask",
                "trustLabel": "Ask",
                "skillsCount": 2,
                "messagesCount": 5,
                "active": true
            },
            {
                "id": "code-reviewer",
                "name": "Code Reviewer",
                "title": "Audits diffs",
                "department": "Engineering",
                "section": "Engineering",
                "role": "member",
                "engine": "codex",
                "engineLabel": "Codex CLI",
                "pinned": false,
                "busy": false,
                "activity": "",
                "pendingApprovals": 1,
                "unread": 2,
                "preview": "Found a null check",
                "cwd": dir.to_string_lossy(),
                "hasOwnCwd": true,
                "trust": "auto-edit",
                "trustLabel": "Auto-Edit",
                "skillsCount": 1,
                "messagesCount": 3,
                "active": false
            }
        ],
        "approvals": [{ "id": "apr-1", "botId": "code-reviewer", "botName": "Code Reviewer", "summary": "Run cargo test" }],
        "engines": [{ "id": "claude", "label": "Claude Code", "ready": true, "detail": "ready" }]
    });
    apply_agent_host_snapshot(&win, &snap);
    assert_eq!(win.get_agent_bot_count(), 2);
    assert_eq!(win.get_agent_chiefs().row_count(), 1, "the Chief of Staff above Bots");
    assert_eq!(win.get_agent_bots().row_count(), 1, "the team under Bots");
    let reviewer = win.get_agent_bots().row_data(0).unwrap();
    assert_eq!((reviewer.initial.as_str(), reviewer.last_time.as_str()), ("C", ""));
    assert_eq!(win.get_agent_active().id.as_str(), "chief-of-staff");
    assert_eq!(win.get_agent_active().cwd.as_str(), "");
    assert_eq!(win.get_agent_approvals().row_count(), 1);
    assert_eq!(win.get_agent_engines().row_count(), 1);

    // An archived bot goes to Archived, not Bots; the menu gets the
    // departments and "Pause every bot".
    let mut with_archived = snap.clone();
    with_archived["bots"].as_array_mut().unwrap().push(serde_json::json!({
        "id": "old-bot", "name": "Old Bot", "department": "Engineering", "role": "member",
        "archived": true, "paused": true, "active": false
    }));
    with_archived["departments"] = serde_json::json!(["Engineering", "Executive"]);
    with_archived["allPaused"] = serde_json::json!(true);
    with_archived["anyUnread"] = serde_json::json!(true);
    with_archived["automationProblems"] = serde_json::json!(2);
    apply_agent_host_snapshot(&win, &with_archived);
    assert_eq!(win.get_agent_automation_problems(), 2, "Tools ▸ Automations counts runs that need you");
    assert_eq!(win.get_agent_bot_count(), 2, "archived bots aren't counted");
    assert_eq!(win.get_agent_bots().row_count(), 1);
    let old = win.get_agent_archived().row_data(0).unwrap();
    assert!(old.archived && old.paused);
    assert_eq!(win.get_agent_departments().row_count(), 2);
    assert!(win.get_agent_all_paused() && win.get_agent_any_unread());

    // The open bot's threads come along for the roster.
    with_archived["activeThreads"] = serde_json::json!([
        { "id": "t2", "title": "Fix login", "pinned": true, "open": true, "updated": 0 },
        { "id": "main", "title": "Kickoff", "pinned": false, "open": false, "updated": 0 }
    ]);
    apply_agent_host_snapshot(&win, &with_archived);
    let threads = win.get_agent_threads();
    assert_eq!(threads.row_count(), 2);
    let first = threads.row_data(0).unwrap();
    assert!(first.open && first.pinned && first.title == "Fix login");

    // Search filters roster live.
    win.set_agent_search("reviewer".into());
    apply_agent_host_snapshot(&win, &snap);
    assert_eq!(win.get_agent_bots().row_count(), 1, "the matching bot");
    assert_eq!(win.get_agent_chiefs().row_count(), 0, "the Chief of Staff doesn't match");

    // Switching from folder-free Agent (with no bound bot cwd) to Lock In returns cleanly to Welcome.
    set_mode(&win, &state, WorkspaceMode::LockIn);
    assert!(win.get_welcome());
    assert_eq!(current_mode(&win), WorkspaceMode::LockIn);

    window::forget(wid);
}

/// Key presses through the window, as a keyboard sends them: modifiers
/// first, released last.
fn press(app: &AppWindow, keys: &[char]) {
    use slint::platform::WindowEvent;
    for k in keys {
        app.window().dispatch_event(WindowEvent::KeyPressed { text: (*k).into() });
    }
    for k in keys.iter().rev() {
        app.window().dispatch_event(WindowEvent::KeyReleased { text: (*k).into() });
    }
}

#[test]
fn the_shell_keeps_its_ctrl_keys_off_macos() {
    use slint::platform::Key;
    let (app, _state) = app(&scratch("shell-keys"));
    app.show().unwrap();
    let ran = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = ran.clone();
    app.on_menu_action(move |a| log.borrow_mut().push(a.to_string()));
    let ctrl = char::from(Key::Control);
    let shift = char::from(Key::Shift);

    // Windows/Linux, the editor has the keyboard: Ctrl+R starts debugging.
    app.set_is_mac(false);
    press(&app, &[ctrl, 'r']);
    assert_eq!(ran.borrow().as_slice(), ["debug-start"]);

    // The terminal has it: Ctrl+R (history search), Ctrl+W, Ctrl+P and
    // Ctrl+Shift+V (paste) are the shell's; Ctrl+Shift+P stays the app's.
    app.set_term_has_focus(true);
    for keys in [&[ctrl, 'r'][..], &[ctrl, 'w'], &[ctrl, 'p'], &[ctrl, shift, 'v']] {
        press(&app, keys);
    }
    assert_eq!(ran.borrow().as_slice(), ["debug-start"], "the menu let the shell have them");
    press(&app, &[ctrl, shift, 'p']);
    assert_eq!(ran.borrow().last().map(String::as_str), Some("command-palette"));

    // macOS: the menu's keys are ⌘ ones, which no shell uses: nothing steps aside.
    app.set_is_mac(true);
    press(&app, &[ctrl, 'r']);
    assert_eq!(ran.borrow().last().map(String::as_str), Some("debug-start"));
    app.hide().unwrap();
}

#[test]
fn alerts_in_the_window_answer_in_turn() {
    dialog::IN_WINDOW_FOR_TESTS.with(|f| f.set(true));
    let (app, _state) = app(&scratch("alerts"));
    dialog::wire(&app);
    let alert = app.global::<Alert>();
    let first = Rc::new(Cell::new(None));
    let second = Rc::new(Cell::new(None));
    let (a, b) = (first.clone(), second.clone());
    dialog::ask(&app, dialog::Level::Warning, "Move to Trash", "Move “a.txt” to the Trash?", &["Move to Trash", "Cancel"], move |c| a.set(Some(c)));
    // A second question waits behind the first, as macOS's alerts queue.
    dialog::ask(&app, dialog::Level::Info, "Second", "", &["OK"], move |c| b.set(Some(c)));
    assert!(alert.get_open());
    assert_eq!(alert.get_title(), "Move to Trash");
    assert_eq!(alert.get_buttons().iter().collect::<Vec<_>>(), ["Move to Trash", "Cancel"]);

    // The default button: the caller hears it on the next turn.
    alert.invoke_chosen(0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    assert_eq!(first.get(), Some(Some(0)));
    assert!(alert.get_open(), "the waiting one comes up");
    assert_eq!(alert.get_title(), "Second");

    // Escape dismisses: no button.
    alert.invoke_chosen(-1);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
    assert_eq!(second.get(), Some(None));
    assert!(!alert.get_open());
    dialog::IN_WINDOW_FOR_TESTS.with(|f| f.set(false));
}

/// Open Recent / Open Folder… in Vibe or Agent: the panel's plugin (Makelar's
/// chat list, Korupsi Bot's roster) starts again in the new folder instead of
/// staying on the old one while only the folder label changes.
#[test]
fn switching_folder_moves_the_open_panel_plugin_to_the_new_folder() {
    let first = scratch("panel-follow-a");
    let second = scratch("panel-follow-b");
    let (app, state) = app(&first);
    let plugin = korupsi_plugin_client::InstalledPlugin {
        name: "panel-follow-test".into(),
        version: "0.0.0".into(),
        folder: first.clone(),
        entry: first.join("none"),
        permissions: serde_json::Value::Null,
        limits: None,
        has_ui: true,
        replaces: Vec::new(),
    };
    // Not granted in the scratch settings: the panel asks and nothing spawns.
    plugins::with(|p| p.open(plugin, &first));
    let instance = || plugins::with(|p| p.panel.as_ref().map(|panel| panel.instance.clone()));
    assert_eq!(instance(), Some(korupsi_plugin_client::permissions::instance_name("panel-follow-test", &first)));

    switch_folder(&app, &state, second.clone());

    let canonical = korupsi_plugin_sdk::dirs::canonicalize(&second).unwrap_or(second);
    assert_eq!(state.borrow().root, canonical);
    assert_eq!(instance(), Some(korupsi_plugin_client::permissions::instance_name("panel-follow-test", &canonical)));
    plugins::with(plugins::Plugins::close);
}

#[test]
fn split_editor_shows_one_buffer_in_two_panes() {
    let dir = scratch("split");
    let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
    std::fs::write(&a, "one\ntwo\n").unwrap();
    std::fs::write(&b, "bee\n").unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().open_file(&a);

    pane_command(&app, &state, "split-right");
    assert!(app.get_split_shown() && app.get_split_focus_second());
    assert_eq!(app.get_side_tabs().row_count(), 1);
    // Typed in the new pane, seen in the other: one buffer.
    state.borrow_mut().editor_mut().insert("zero\n");
    {
        let s = state.borrow();
        let side = s.side.as_ref().unwrap();
        assert_eq!(side.editors[0].rope().to_string(), "zero\none\ntwo\n");
        assert_eq!(side.editors[0].id, s.editor().id);
    }

    // Another file here, then moved to the other pane (the focus goes too).
    state.borrow_mut().open_file(&b);
    pane_command(&app, &state, "move-to-other-pane");
    {
        let s = state.borrow();
        assert!(!s.focus_second, "the first pane has the focus now");
        assert_eq!(s.editor().path.as_deref(), Some(b.as_path()));
        assert_eq!(s.editors.len(), 2);
        assert_eq!(s.side.as_ref().unwrap().editors.len(), 1);
    }

    // Closing a.txt in one pane keeps its (unsaved) buffer for the other.
    {
        let mut s = state.borrow_mut();
        s.active = 0;
        s.close_tab(0);
        assert!(s.pending_close.is_some(), "unsaved: asks first");
        s.close_tab(0);
        assert_eq!(s.editors.len(), 1);
        assert_eq!(s.side.as_ref().unwrap().editors[0].rope().to_string(), "zero\none\ntwo\n");
    }

    // The pane's last tab closed: the other pane takes the whole area.
    state.borrow_mut().close_tab(0);
    refresh_editor(&app, &state.borrow());
    assert!(!app.get_split_shown());
    assert_eq!(state.borrow().editor().path.as_deref(), Some(a.as_path()));

    // Split again and join: a file open in both keeps one tab.
    pane_command(&app, &state, "split-down");
    assert!(app.get_split_down());
    pane_command(&app, &state, "join-panes");
    assert!(!app.get_split_shown());
    assert_eq!(state.borrow().editors.len(), 1);
    assert_eq!(state.borrow().editor().rope().to_string(), "zero\none\ntwo\n");
}

/// Rows selected by a drag show Quote and Ask in Side Chat inside the
/// window, at the chat's bottom right; in Vibe, flush with the centered
/// composer's right edge. Finds elements by id, so it needs
/// `SLINT_EMIT_DEBUG_INFO=1 cargo test`; without it, it says so and passes.
#[test]
fn a_long_find_in_chat_query_stays_in_its_bar() {
    use i_slint_backend_testing::ElementHandle;
    let (app, _state) = app(&scratch("chat-find-long"));
    app.window().set_size(slint::LogicalSize::new(1400.0, 800.0));
    app.show().unwrap();
    show_test_chat(&app, vec![plugin_view::Row { text: "Line".into(), ..Default::default() }]);
    if ElementHandle::find_by_element_id(&app, "PluginPanelView::chat-body").next().is_none() {
        eprintln!("skipped: element ids need SLINT_EMIT_DEBUG_INFO=1");
        return;
    }
    let find = app.global::<ChatFind>();
    find.set_shown(true);
    find.set_text("asasasasasahsashahsahhsahsahsahshashhahsh".repeat(3).into());
    find.set_status("No results".into());
    let one = |id: &str| ElementHandle::find_by_element_id(&app, id).next().unwrap_or_else(|| panic!("no {id}"));
    let (bar, count) = (one("PluginPanelView::chat-find-bar"), one("PluginPanelView::chat-find-count"));
    let (bp, bs, cp, cs) = (bar.absolute_position(), bar.size(), count.absolute_position(), count.size());
    eprintln!("bar {bp:?} {bs:?}, count {cp:?} {cs:?}");
    // The count and, after it, the three buttons (22px each) fit in the bar.
    assert!(cp.x >= bp.x && cp.x + cs.width + 3.0 * 22.0 <= bp.x + bs.width + 0.5, "the count is pushed out: bar {bp:?} {bs:?}, count {cp:?} {cs:?}");
    assert!(cs.width > 30.0, "the count has room");
    // Typing at the end of a long query keeps the caret in sight: the text
    // scrolls left inside the field.
    let input = one("PluginPanelView::find-input");
    let field = one("PluginPanelView::find-clip");
    find.set_text("".into());
    for c in "asasasasasahsashahsahhsahsahsahshashhahsh".repeat(2).chars() {
        let text: slint::SharedString = c.to_string().into();
        app.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
        app.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    }
    assert!(find.get_text().len() > 40, "typed: {}", find.get_text());
    let (ip, is, fp, fs) = (input.absolute_position(), input.size(), field.absolute_position(), field.size());
    eprintln!("input {ip:?} {is:?}, field {fp:?} {fs:?}");
    assert!(is.width > fs.width, "the text is wider than the field");
    assert!(ip.x < fp.x, "scrolled to the caret at the end: input {ip:?}, field {fp:?}");
    assert!(ip.x + is.width <= fp.x + fs.width + 3.0, "its end is in sight: input {ip:?} {is:?}, field {fp:?} {fs:?}");
}

#[test]
fn the_quote_bar_shows_by_the_composer() {
    use i_slint_backend_testing::ElementHandle;
    let (app, _state) = app(&scratch("quote-bar"));
    app.window().set_size(slint::LogicalSize::new(1400.0, 800.0));
    app.show().unwrap();
    let rows = (0..12).map(|i| plugin_view::Row { text: format!("Line {i}"), ..Default::default() }).collect();
    show_test_chat(&app, rows);
    if ElementHandle::find_by_element_id(&app, "PluginPanelView::chat-body").next().is_none() {
        eprintln!("skipped: element ids need SLINT_EMIT_DEBUG_INFO=1");
        return;
    }
    for vibe in [false, true] {
        if vibe {
            show_test_header(&app);
        }
        app.set_plugin_sel_first(1);
        app.set_plugin_sel_last(2);
        let bars: Vec<_> = ElementHandle::find_by_element_id(&app, "PluginPanelView::quote-label").collect();
        assert!(!bars.is_empty(), "vibe {vibe}: no Quote");
        for e in &bars {
            let (p, s) = (e.absolute_position(), e.size());
            eprintln!("vibe {vibe}: Quote at {p:?} size {s:?}");
            assert!(p.x >= 0.0 && p.x + s.width <= 1400.0 && p.y >= 0.0 && p.y + s.height <= 800.0, "vibe {vibe}: off screen at {p:?}");
            assert!(s.width > 20.0, "vibe {vibe}: no width");
        }
        // Rust's hit test covers every button, Go to Source at the left
        // end too: a press there must not clear the selection.
        let bar_w = app.global::<ChatFind>().get_sel_bar_width();
        let right = ElementHandle::find_by_element_id(&app, "PluginPanelView::quote-label").map(|e| e.absolute_position().x + e.size().width).fold(0.0, f32::max);
        for id in ["PluginPanelView::cite-label", "PluginPanelView::side-label", "PluginPanelView::quote-label"] {
            for e in ElementHandle::find_by_element_id(&app, id) {
                let p = e.absolute_position();
                assert!(p.x >= right - bar_w - 0.5, "vibe {vibe}: {id} at {p:?} is left of the {bar_w}px hit zone ending at {right}");
            }
        }
        app.set_plugin_sel_first(-1);
        assert_eq!(ElementHandle::find_by_element_id(&app, "PluginPanelView::quote-label").count(), 0);
    }
}

/// Words dragged over inside one chat row (its own text selection, not
/// rows) show the selection bar too, and a cleared selection hides it.
#[test]
fn words_selected_in_a_row_show_the_selection_bar() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{PointerEventButton, WindowEvent};
    let (app, _state) = app(&scratch("word-select"));
    app.window().set_size(slint::LogicalSize::new(1000.0, 700.0));
    app.show().unwrap();
    show_test_chat(&app, vec![plugin_view::Row { text: "Some words to pick from in this line".into(), ..Default::default() }]);
    let Some(body) = ElementHandle::find_by_element_id(&app, "PluginPanelView::chat-body").next() else {
        eprintln!("skipped: element ids need SLINT_EMIT_DEBUG_INFO=1");
        return;
    };
    let p = body.absolute_position();
    let (y, x0) = (p.y + 12.0, p.x + 40.0);
    let w = app.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x0, y) });
    w.dispatch_event(WindowEvent::PointerPressed { position: slint::LogicalPosition::new(x0, y), button: PointerEventButton::Left });
    for dx in [10.0, 30.0, 60.0, 90.0] {
        w.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(x0 + dx, y) });
    }
    w.dispatch_event(WindowEvent::PointerReleased { position: slint::LogicalPosition::new(x0 + 90.0, y), button: PointerEventButton::Left });
    slint::platform::update_timers_and_animations();
    let find = app.global::<ChatFind>();
    assert!(find.get_text_sel(), "no words selected at y {y}");
    assert_eq!(find.get_text_sel_row(), 0);
    assert!(ElementHandle::find_by_element_id(&app, "PluginPanelView::cite-label").next().is_some(), "no bar");
    find.set_clear_tick(find.get_clear_tick() + 1);
    slint::platform::update_timers_and_animations();
    assert!(!find.get_text_sel(), "the cleared selection keeps the bar");
}

/// Sidebar conversations dragged onto the pins or a group heading reach
/// the drop with the row they land on, and ⌘/⇧-click picks.
#[test]
fn sidebar_conversations_drag_and_pick() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let (app, _state) = app(&scratch("vibe-drag"));
    app.window().set_size(slint::LogicalSize::new(1200.0, 800.0));
    app.show().unwrap();
    show_test_chat(&app, Vec::new());
    show_test_header(&app);
    let now = vibe::now();
    let v = serde_json::json!({"current": "", "grouping": "group", "groups": [{"name": "Auth", "count": 1}], "sessions": [
        {"id": "p1", "title": "pinned one", "timestamp": now - 1.0, "pinned": true, "pinRank": 0},
        {"id": "p2", "title": "pinned two", "timestamp": now - 2.0, "pinned": true, "pinRank": 1},
        {"id": "a", "title": "login", "timestamp": now - 10.0, "group": "Auth"},
        {"id": "b", "title": "misc", "timestamp": now - 20.0},
        {"id": "c", "title": "other", "timestamp": now - 30.0},
    ]});
    let entries = vibe::entries(&v, now);
    let at = |title: &str| entries.iter().position(|e| e.title == title).unwrap();
    show_vibe_chats(&app, entries.clone(), now);
    wire_vibe_chat_drag(&app);

    // ⌘-click picks and drops a row; ⇧-click picks the rows between.
    app.invoke_vibe_chat_pick(at("pinned two") as i32, false);
    app.invoke_vibe_chat_pick(at("misc") as i32, true);
    let picked = || app.get_vibe_chats().iter().filter(|c| c.selected).map(|c| c.id.to_string()).collect::<Vec<_>>();
    assert_eq!(picked(), ["p2", "a", "b"], "from the last picked, headings skipped");
    assert_eq!(app.get_vibe_picked_count(), 3);
    app.invoke_vibe_chat_pick(at("login") as i32, false);
    assert_eq!(picked(), ["p2", "b"]);
    assert!(app.invoke_vibe_drop_ok("b".into(), at("Pinned") as i32), "a picked one moves with the others");
    app.invoke_vibe_chat_pick(-1, false);
    assert!(picked().is_empty());

    let dropped = Rc::new(RefCell::new(Vec::new()));
    let d = dropped.clone();
    app.on_vibe_chat_dropped(move |id, onto| d.borrow_mut().push((id.to_string(), onto)));
    // (ListView rows aren't found by `find_by_element_id`.)
    let mut rows: Vec<_> = i_slint_backend_testing::ElementQuery::from_root(&app)
        .match_descendants()
        .match_id("AppWindow::row-box")
        .find_all()
        .into_iter()
        .map(|e| (e.absolute_position(), e.size()))
        .filter(|(_, size)| size.width > 0.0)
        .collect();
    if rows.is_empty() {
        eprintln!("skipped: element ids need SLINT_EMIT_DEBUG_INFO=1");
        return;
    }
    // (Each is found more than once.)
    rows.sort_by(|a, b| a.0.y.total_cmp(&b.0.y));
    rows.dedup_by(|a, b| a.0.y == b.0.y);
    assert_eq!(rows.len(), entries.len(), "every row on screen");
    let centre = |n: usize| slint::LogicalPosition::new(rows[n].0.x + rows[n].1.width / 2.0, rows[n].0.y + rows[n].1.height / 2.0);
    let w = app.window();
    let drag = |from: usize, to: usize| {
        let (a, b) = (centre(from), centre(to));
        w.dispatch_event(WindowEvent::PointerMoved { position: a });
        w.dispatch_event(WindowEvent::PointerPressed { position: a, button: PointerEventButton::Left });
        for k in 1..=6 {
            let t = k as f32 / 6.0;
            w.dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(a.x, a.y + (b.y - a.y) * t) });
        }
        w.dispatch_event(WindowEvent::PointerReleased { position: b, button: PointerEventButton::Left });
        slint::platform::update_timers_and_animations();
    };
    drag(at("misc"), at("pinned one"));
    drag(at("other"), at("Auth"));
    // Onto a date-less, drop-less place it would do nothing: refused.
    drag(at("login"), at("login"));
    assert_eq!(*dropped.borrow(), [("b".to_string(), at("pinned one") as i32), ("c".to_string(), at("Auth") as i32)]);
    assert_eq!(app.get_vibe_drag_id(), "", "the drag ended");

    // A click still opens the conversation.
    let opened = Rc::new(RefCell::new(Vec::new()));
    let o = opened.clone();
    app.on_plugin_action(move |a| o.borrow_mut().push(a.to_string()));
    let p = centre(at("misc"));
    w.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
    assert_eq!(*opened.borrow(), ["open_session:b"]);
}

/// The text input at the caret lies under the editor's click area: a
/// double-click's second press, which lands right on the caret, still
/// reaches the editor (it used to go to the input, so no word was selected).
#[test]
fn a_press_on_the_caret_reaches_the_editor() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{PointerEventButton, WindowEvent};
    let dir = scratch("caret-press");
    std::fs::write(dir.join("a.txt"), "an example word\n").unwrap();
    let (app, state) = app(&dir);
    state.borrow_mut().open_file(&dir.join("a.txt"));
    app.window().set_size(slint::LogicalSize::new(1000.0, 700.0));
    app.show().unwrap();
    refresh_editor(&app, &state.borrow());
    app.set_cursor_row(0);
    app.set_cursor_col(5);
    let presses = Rc::new(RefCell::new(Vec::new()));
    let p = presses.clone();
    app.on_editor_press(move |row, col, _, _| p.borrow_mut().push((row, col)));
    let Some(ime) = ElementHandle::find_by_element_id(&app, "AppWindow::ime").next() else {
        eprintln!("skipped: element ids need SLINT_EMIT_DEBUG_INFO=1");
        return;
    };
    let (at, size) = (ime.absolute_position(), ime.size());
    assert!(size.width > 0.0 && size.height > 0.0, "the input is laid out");
    let p = slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let w = app.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: p });
    w.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
    assert_eq!(presses.borrow().len(), 1, "the press on the caret went to the editor");
}
