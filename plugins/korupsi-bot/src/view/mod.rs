//! Native declarative UI for Korupsi Bot (`korupsi_plugin_sdk::view`).
//!
//! Uses only standard SDK primitives supported identically by both
//! `apps/macos` (SwiftUI) and `apps/desktop` (Slint).

pub mod automations;
pub mod chat;
pub mod insights;
pub mod mcp;
pub mod playbook;
pub mod profile;
pub mod profile_more;
pub mod rooms;
pub mod roster;
pub mod skills;
pub mod templates;
pub mod threads;
pub mod today;

use korupsi_plugin_sdk::view::*;

use crate::state::{AppState, Screen};

pub fn render_root(state: &AppState) -> Node {
    let body = match &state.screen {
        Screen::Roster => roster::render(state),
        Screen::Chat { bot_id } => chat::render(state, bot_id),
        Screen::Profile { bot_id } => profile::render(state, bot_id),
        Screen::NewBot => playbook::render_new_bot(state),
        Screen::Skills => skills::render(state),
        Screen::PlaybookImport => playbook::render_import(state),
        Screen::Settings => playbook::render_settings(state),
        Screen::Automations => automations::render_list(state),
        Screen::EditRoutine { bot_id, routine_id } => {
            let list = state.routines_for(bot_id);
            let routine = routine_id.as_deref().and_then(|id| list.iter().find(|r| r.id == id));
            automations::render_editor(state, bot_id, routine)
        }
        Screen::Run { bot_id, run_id } => automations::render_run(state, bot_id, run_id),
        Screen::McpServers => mcp::render(state),
        Screen::Threads { bot_id } => threads::render(state, bot_id.as_deref()),
        Screen::Templates => templates::render_templates(state),
        Screen::Department { name } => templates::render_department(state, name),
        Screen::Rooms { room_id } => rooms::render(state, room_id.as_deref()),
        Screen::Insights => insights::render(state),
        Screen::TeamMap => insights::render_team_map(state),
        Screen::Today => today::render(state),
    };
    let Some((msg, is_error)) = &state.status_toast else {
        return body;
    };
    let (title, detail) = split_toast(msg, *is_error);
    let (icon, tint) = if *is_error { ("exclamationmark.triangle.fill", "red") } else { ("checkmark.circle.fill", "green") };
    let toast = notice_card(icon, tint, title, detail, [button("Dismiss", "dismiss_toast").icon("xmark").icon_only().borderless().help("Dismiss")]);
    vstack([toast, body]).spacing(0.0)
}

/// A tinted, rounded notice: the icon in its tint beside a short title in
/// the text color (readable on the tint), any buttons trailing, and the
/// detail under it in secondary text.
pub fn notice_card(icon: &str, tint: &str, title: &str, detail: &str, actions: impl IntoIterator<Item = Node>) -> Node {
    let mut top = vec![image(icon).foreground(tint), text(title).font("headline"), spacer()];
    top.extend(actions);
    let mut rows = vec![hstack(top).spacing(8.0)];
    if !detail.is_empty() {
        rows.push(text(detail).font("caption").foreground("secondary"));
    }
    vstack(rows).spacing(2.0).padding(10.0).background(tint).corner_radius(10.0)
}

/// The "Delete shared profile?" confirmation for `profile_id`, if it's the
/// one waiting: what goes and who is affected, Cancel and Delete.
pub fn profile_delete_confirm(state: &AppState, profile_id: &str) -> Option<Node> {
    if state.confirm_profile_delete.as_deref() != Some(profile_id) {
        return None;
    }
    let name = state.config.browser_profiles.iter().find(|p| p.id == profile_id).map_or(profile_id, |p| p.name.as_str());
    let value = format!("{}{profile_id}", crate::browser::BUILTIN_SHARED_PREFIX);
    let users = state.bots.iter().filter(|b| b.chrome_profile.as_deref() == Some(value.as_str())).count();
    let detail = match users {
        0 => "Its saved logins, cookies and history are erased. This can't be undone.".to_string(),
        1 => "Its saved logins, cookies and history are erased. The 1 bot using it switches to its own Built-in Browser.".to_string(),
        n => format!("Its saved logins, cookies and history are erased. The {n} bots using it switch to their own Built-in Browser."),
    };
    Some(notice_card(
        "exclamationmark.triangle.fill",
        "red",
        &format!("Delete shared profile “{name}”?"),
        &detail,
        [
            button("Cancel", "cancel_delete_browser_profile").borderless(),
            button("Delete", &format!("delete_browser_profile:{profile_id}")).icon("trash").destructive().prominent(),
        ],
    ))
}

/// A toast's short title and its detail: split at " — " or the first
/// sentence, so the title fits on the icon's line. A message with neither
/// gets a generic title and is all detail.
fn split_toast(msg: &str, is_error: bool) -> (&str, &str) {
    const TITLE_MAX: usize = 48;
    let split = msg.split_once(" — ").or_else(|| msg.split_once(". ").filter(|(_, rest)| !rest.trim().is_empty()));
    match split {
        Some((title, detail)) if title.chars().count() <= TITLE_MAX => (title.trim_end_matches('.'), detail.trim()),
        _ if msg.chars().count() <= TITLE_MAX => (msg.trim_end_matches('.'), ""),
        _ => (if is_error { "Something went wrong" } else { "Done" }, msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::test_support::store;
    use crate::state::AppState;
    use crate::store::transcript::TranscriptEntry;
    use crate::store::{roster, rooms, routines};

    /// Every screen, drawn from a roster with a bit of everything, without
    /// a panic and showing what it's about.
    #[test]
    fn every_screen_renders_from_sample_state() {
        let (store, dir) = store("view-smoke");
        let cos = "chief-of-staff".to_string();
        rooms::create_room(&store, "Launch Room", vec![cos.clone(), "code-reviewer".into()], Some(cos.clone()), rooms::RoomRoutingMode::Everyone, String::new(), None).unwrap();
        routines::save_routines(
            &store,
            &cos,
            &[roster::RoutineSpec { id: "r-1".into(), name: "Morning Brief".into(), prompt: "Summarize the inbox.".into(), enabled: true, revision: 1, ..Default::default() }],
        )
        .unwrap();
        crate::store::notifications::record(&store, &cos, "approval", "Chief needs you", "Run the deploy").unwrap();
        let mut state = AppState::new(store.clone());
        {
            let live = state.live.entry(cos.clone()).or_default();
            live.transcript.push(TranscriptEntry::user("u1", "You", "Plan the launch week"));
            live.transcript.push(TranscriptEntry::assistant("a1", "Chief of Staff", "Here is the launch plan.", true));
            let mut del = TranscriptEntry::notice("d1", "Chief of Staff asks to delete @Code Reviewer.", false);
            del.deletion_request = Some("code-reviewer".into());
            live.transcript.push(del);
            let mut file = TranscriptEntry::assistant("f1", "Chief of Staff", "The plan as a file", true);
            file.file = Some(crate::store::attachments::FileMark { name: "launch-plan.md".into(), bytes: 2048, path: "/nonexistent/launch-plan.md".into() });
            live.transcript.push(file);
        }
        let room_id = rooms::load_rooms(&store)[0].id.clone();

        let screens: Vec<(Screen, &[&str])> = vec![
            (Screen::Roster, &["Chief of Staff", "Code Reviewer"]),
            (Screen::Chat { bot_id: cos.clone() }, &["Plan the launch week", "Here is the launch plan.", "Review and Delete @Code Reviewer", "launch-plan.md", "Removed"]),
            (Screen::Profile { bot_id: cos.clone() }, &["Chief of Staff"]),
            (Screen::NewBot, &[]),
            (Screen::Skills, &[]),
            (Screen::PlaybookImport, &[]),
            (Screen::Settings, &["Learn skills automatically"]),
            (Screen::Automations, &["Morning Brief"]),
            (Screen::EditRoutine { bot_id: cos.clone(), routine_id: Some("r-1".into()) }, &["Summarize the inbox."]),
            (Screen::EditRoutine { bot_id: cos.clone(), routine_id: None }, &[]),
            (Screen::Run { bot_id: cos.clone(), run_id: "gone".into() }, &[]),
            (Screen::McpServers, &[]),
            (Screen::Threads { bot_id: Some(cos.clone()) }, &[]),
            (Screen::Threads { bot_id: None }, &[]),
            (Screen::Templates, &[]),
            (Screen::Department { name: "General".into() }, &["General"]),
            (Screen::Rooms { room_id: None }, &["Launch Room"]),
            (Screen::Rooms { room_id: Some(room_id) }, &["Launch Room"]),
            (Screen::Insights, &["Chief needs you"]),
        ];
        for (screen, wanted) in screens {
            let name = format!("{screen:?}");
            if screen == Screen::Insights {
                // The notifications are under "For your info".
                state.inbox_tab = "fyi".into();
            }
            state.screen = screen;
            let drawn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render_root(&state).to_json().to_string()));
            let json = drawn.unwrap_or_else(|_| panic!("{name} panicked"));
            assert!(json.len() > 200, "{name} drew almost nothing: {json}");
            for w in wanted {
                assert!(json.contains(w), "{name} doesn't show {w:?}");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn browser_banners_and_profile_delete_confirm() {
        let (store, dir) = store("view-browser-banners");
        let mut state = AppState::new(store);
        let cos = "chief-of-staff".to_string();
        state.config.browser_profiles.push(crate::store::BrowserProfileSpec { id: "work".into(), name: "Work".into() });
        state.update_bot(&cos, |b| b.chrome_profile = Some("builtin:work".into()));
        let draw = |state: &AppState| render_root(state).to_json().to_string();

        state.screen = Screen::Chat { bot_id: cos.clone() };
        state.live.entry(cos.clone()).or_default().browser_popped_out = true;
        let json = draw(&state);
        assert!(json.contains("open in its own window") && json.contains("browser_pop_in:chief-of-staff") && json.contains("Take Control"), "{json}");
        state.live.entry(cos.clone()).or_default().browser_control_held = true;
        assert!(draw(&state).contains("release_browser_control:chief-of-staff"));
        state.live.entry(cos.clone()).or_default().browser_popped_out = false;
        assert!(draw(&state).contains("You have control of the browser"));

        state.screen = Screen::Profile { bot_id: cos.clone() };
        assert!(draw(&state).contains("ask_delete_browser_profile:work"));
        assert!(!draw(&state).contains("Delete shared profile “Work”?"));
        state.confirm_profile_delete = Some("work".into());
        let json = draw(&state);
        assert!(json.contains("Delete shared profile “Work”?") && json.contains("The 1 bot using it") && json.contains("delete_browser_profile:work"), "{json}");
        state.screen = Screen::Settings;
        assert!(draw(&state).contains("Delete shared profile “Work”?"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn toast_splits_into_title_and_detail() {
        assert_eq!(
            split_toast("Take Control active — bot browser actions paused. Use the Browser Panel.", false),
            ("Take Control active", "bot browser actions paused. Use the Browser Panel.")
        );
        assert_eq!(split_toast("Settings saved.", false), ("Settings saved", ""));
        assert_eq!(split_toast("Fetched Markdown from GitHub — review preview below.", false).0, "Fetched Markdown from GitHub");
        let long = "The bot could not reach the configured endpoint because the connection was refused";
        assert_eq!(split_toast(long, true), ("Something went wrong", long));
    }
}
