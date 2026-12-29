use crate::*;

impl KorupsiBotPlugin {
    /// Rooms: bulletins, modes, threads, commands and goal runs. True when `action` was one of these.
    pub(crate) fn room_action(&mut self, action: &str, values: &Values, ui: &mut Ui) -> bool {
        if let Some(room_id) = action.strip_prefix("save_room_bulletin:") {
            let text = val_str(values, &format!("room_bulletin_{room_id}"));
            let store = lock(&self.harness.state).store.clone();
            let done = store::rooms::set_bulletin(&store, room_id, &text, "You");
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            if let Err(e) = done {
                s.status_toast = Some((e, true));
            }
            return true;
        }
        if let Some(room_id) = action.strip_prefix("open_room:") {
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            s.creating_room = false;
            s.screen = Screen::Rooms { room_id: Some(room_id.to_string()) };
            return true;
        }
        if let Some(room_id) = action.strip_prefix("delete_room:") {
            let store = lock(&self.harness.state).store.clone();
            let _ = store::rooms::delete_room(&store, room_id);
            let mut s = lock(&self.harness.state);
            s.reload_from_disk();
            let first = s.rooms.first().map(|r| r.id.clone());
            s.creating_room = first.is_none();
            s.screen = Screen::Rooms { room_id: first };
            s.status_toast = Some(("Group deleted.".into(), false));
            return true;
        }
        if let Some((room_id, mode_id)) = action.strip_prefix("set_room_mode:").and_then(|r| r.split_once(':')) {
            if let Some(mode) = store::rooms::RoomRoutingMode::from_id(mode_id) {
                let store = lock(&self.harness.state).store.clone();
                if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                    room.routing_mode = mode;
                    let _ = store::rooms::save_room(&store, &room);
                }
                lock(&self.harness.state).reload_from_disk();
            }
            return true;
        }
        if let Some(room_id) = action.strip_prefix("new_room_thread:") {
            let store = lock(&self.harness.state).store.clone();
            if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                let _ = store::rooms::new_room_thread(&store, &mut room, "New Topic");
            }
            lock(&self.harness.state).reload_from_disk();
            return true;
        }
        if let Some((room_id, tid)) = action.strip_prefix("open_room_thread:").and_then(|r| r.split_once(':')) {
            let store = lock(&self.harness.state).store.clone();
            if let Some(mut room) = store::rooms::load_room(&store, room_id) {
                room.open_thread_id = tid.to_string();
                let _ = store::rooms::save_room(&store, &room);
            }
            lock(&self.harness.state).reload_from_disk();
            return true;
        }
        if let Some((room_id, cmd_text)) = action.strip_prefix("room_cmd:").and_then(|r| r.split_once(':')) {
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            let cmd = cmd_text.to_string();
            std::thread::spawn(move || {
                let _ = harness.post_room_message(&rid, "You", &cmd);
            });
            return true;
        }
        if let Some(room_id) = action.strip_prefix("send_room_chat:") {
            let text = val_str(values, "room_chat_input");
            ui.set_value("room_chat_input", "");
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            std::thread::spawn(move || {
                let _ = harness.post_room_message(&rid, "You", &text);
            });
            return true;
        }
        if let Some(room_id) = action.strip_prefix("start_room_goal:") {
            let goal = val_str(values, "room_goal_text");
            let done_when = val_str(values, "room_goal_done");
            let rounds = val_str(values, "room_goal_rounds").parse::<u32>().unwrap_or(4);
            if goal.trim().is_empty() {
                lock(&self.harness.state).status_toast = Some(("Enter a goal description first.".into(), true));
                return true;
            }
            let harness = Arc::clone(&self.harness);
            let rid = room_id.to_string();
            std::thread::spawn(move || {
                if let Err(e) = harness.run_room_goal(&rid, &goal, &done_when, rounds) {
                    lock(&harness.state).status_toast = Some((e, true));
                    harness.render_now();
                }
            });
            lock(&self.harness.state).status_toast = Some(("Started Goal Run in background…".into(), false));
            return true;
        }
        false
    }
}
