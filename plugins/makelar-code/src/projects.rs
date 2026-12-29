//! Vibe's multi-project sidebar: the projects one window
//! shows, the pinned conversations, conversations moved to another
//! project, and how the list is grouped. One file for every workspace
//! (`projects.json` in the plugin's data folder), so a pin or a project
//! is the same in every window.
//!
//! Also where a conversation stands in the sidebar:
//! **settled** (done for now: still searchable, a new message brings it
//! back), **snoozed** until a time (sooner when it needs an answer or
//! something new happens in it), or settled by itself after
//! `AUTO_SETTLE_DAYS` idle unless marked "never".

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// How the sidebar groups conversations ("group": under their chat
/// groups).
pub const GROUPINGS: &[&str] = &["date", "status", "project", "group"];

/// Conversations listed per other project, newest first.
pub const PER_PROJECT: usize = 15;

/// Days idle before a conversation settles by itself (A4).
pub const AUTO_SETTLE_DAYS: u64 = 7;

/// Where a conversation stands in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Active,
    /// Snoozed until then (seconds since 1970).
    Snoozed(u64),
    Settled,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Project {
    pub name: String,
    /// The first is its main folder; more come from Add Folder.
    pub folders: Vec<String>,
    /// Listed first in the project grouping, or out of the sidebar;
    /// a chat-group icon name ("" its favicon or none).
    pub pinned: bool,
    pub archived: bool,
    pub icon: String,
}

/// Where web projects keep their favicon, first found wins.
/// PNG and SVG only: what the sidebar can draw.
const FAVICONS: &[&str] = &[
    "static/favicon.png",
    "static/favicon.svg",
    "public/favicon.png",
    "public/favicon.svg",
    "public/icon.png",
    "public/icon.svg",
    "src/app/icon.png",
    "src/app/icon.svg",
    "app/icon.png",
    "app/icon.svg",
    "assets/icon.png",
    "favicon.png",
    "favicon.svg",
    "icon.png",
];

/// A project folder's favicon, if it has one: `iconPath` in
/// `.korupsi/actions.json` first, else the usual places.
pub fn favicon(folder: &str) -> Option<String> {
    let set = std::fs::read_to_string(Path::new(folder).join(crate::project_actions::FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["iconPath"].as_str().map(|p| Path::new(folder).join(p.trim_start_matches("./"))))
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "png" || e == "svg"));
    set.or_else(|| FAVICONS.iter().map(|f| Path::new(folder).join(f)).find(|p| p.is_file())).map(|p| p.to_string_lossy().into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Projects {
    pub projects: Vec<Project>,
    pub pinned: BTreeSet<String>,
    /// The pinned ones in the order the user put them; pins
    /// not in it go after, newest first.
    pub pin_order: Vec<String>,
    /// Session id → the project it was moved to.
    pub assigned: BTreeMap<String, String>,
    /// One of `GROUPINGS` ("" = date).
    pub grouping: String,
    /// Session id → when it was settled: settled until something newer
    /// happens in it.
    pub settled: BTreeMap<String, u64>,
    /// Session id → (when it was snoozed, until when).
    pub snoozed: BTreeMap<String, (u64, u64)>,
    /// Session id → when it was unsettled: idle from then, not from its
    /// last message, for settling by itself.
    pub woken: BTreeMap<String, u64>,
    /// Conversations that never settle by themselves.
    pub never_settle: BTreeSet<String>,
}

fn now() -> u64 {
    crate::session_meta::now()
}

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("projects.json")
}

/// A folder's own name: a project's name until it's renamed.
pub fn folder_name(folder: &str) -> String {
    Path::new(folder).file_name().map_or_else(|| folder.to_owned(), |n| n.to_string_lossy().into_owned())
}

impl Projects {
    pub fn load(data_dir: &Path) -> Projects {
        let Some(v) = std::fs::read_to_string(file(data_dir)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return Projects::default();
        };
        Projects {
            projects: v["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| {
                    Some(Project {
                        name: p["name"].as_str()?.to_owned(),
                        folders: strings(&p["folders"]),
                        pinned: p["pinned"].as_bool().unwrap_or(false),
                        archived: p["archived"].as_bool().unwrap_or(false),
                        icon: p["icon"].as_str().unwrap_or_default().to_owned(),
                    })
                })
                .collect(),
            pinned: strings(&v["pinned"]).into_iter().collect(),
            pin_order: strings(&v["pinOrder"]),
            assigned: v["assigned"].as_object().map(|o| o.iter().filter_map(|(k, p)| Some((k.clone(), p.as_str()?.to_owned()))).collect()).unwrap_or_default(),
            grouping: v["grouping"].as_str().unwrap_or_default().to_owned(),
            settled: times(&v["settled"]),
            snoozed: v["snoozed"]
                .as_object()
                .map(|o| o.iter().filter_map(|(k, t)| Some((k.clone(), (t["at"].as_u64()?, t["until"].as_u64()?)))).collect())
                .unwrap_or_default(),
            woken: times(&v["woken"]),
            never_settle: strings(&v["neverSettle"]).into_iter().collect(),
        }
    }

    pub fn save(&self, data_dir: &Path) {
        let v = json!({
            "projects": self.projects.iter().map(|p| json!({ "name": p.name, "folders": p.folders, "pinned": p.pinned, "archived": p.archived, "icon": p.icon })).collect::<Vec<_>>(),
            "pinned": self.pinned,
            "pinOrder": self.pin_order,
            "assigned": self.assigned,
            "grouping": self.grouping,
            "settled": self.settled,
            "snoozed": self.snoozed.iter().map(|(k, (at, until))| (k.clone(), json!({ "at": at, "until": until }))).collect::<serde_json::Map<_, _>>(),
            "woken": self.woken,
            "neverSettle": self.never_settle,
        });
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(file(data_dir), serde_json::to_string_pretty(&v).unwrap_or_default());
    }

    /// The project a folder belongs to (the first that lists it).
    pub fn of_folder(&self, folder: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.folders.iter().any(|f| f == folder))
    }

    /// The project a conversation shows under: where it was moved, else
    /// its folder's.
    pub fn of_session(&self, id: &str, folder: &str) -> String {
        self.assigned.get(id).cloned().or_else(|| self.of_folder(folder).map(|p| p.name.clone())).unwrap_or_else(|| folder_name(folder))
    }

    /// Adds `folder` as a project of its own unless one lists it. True
    /// when something changed.
    pub fn add_folder(&mut self, folder: &str) -> bool {
        if folder.is_empty() || self.of_folder(folder).is_some() {
            return false;
        }
        let base = folder_name(folder);
        let mut name = base.clone();
        let mut n = 2;
        while self.projects.iter().any(|p| p.name == name) {
            name = format!("{base} {n}");
            n += 1;
        }
        self.projects.push(Project { name, folders: vec![folder.to_owned()], ..Project::default() });
        true
    }

    fn project_mut(&mut self, name: &str) -> Option<&mut Project> {
        self.projects.iter_mut().find(|p| p.name == name)
    }

    /// Pins or unpins project `name`.
    pub fn toggle_project_pin(&mut self, name: &str) {
        if let Some(p) = self.project_mut(name) {
            p.pinned = !p.pinned;
        }
    }

    /// Archives project `name` out of the sidebar, or brings it back.
    pub fn toggle_project_archive(&mut self, name: &str) {
        if let Some(p) = self.project_mut(name) {
            p.archived = !p.archived;
            p.pinned &= !p.archived;
        }
    }

    pub fn set_project_icon(&mut self, name: &str, icon: &str) {
        if let Some(p) = self.project_mut(name) {
            p.icon = icon.to_owned();
        }
    }

    /// Adds another folder to project `name`. False when some
    /// project lists it already.
    pub fn add_project_folder(&mut self, name: &str, folder: &str) -> bool {
        if folder.is_empty() || self.of_folder(folder).is_some() {
            return false;
        }
        self.project_mut(name).map(|p| p.folders.push(folder.to_owned())).is_some()
    }

    /// Takes `folder` out of project `name`; its main folder stays.
    pub fn remove_project_folder(&mut self, name: &str, folder: &str) {
        if let Some(p) = self.project_mut(name) {
            if p.folders.first().map(String::as_str) != Some(folder) {
                p.folders.retain(|f| f != folder);
            }
        }
    }

    /// Project `name`'s folder `from` moved to `to` (Change
    /// Folder, or finding a folder that went missing). False when another
    /// project lists `to`.
    pub fn change_folder(&mut self, name: &str, from: &str, to: &str) -> bool {
        if to.is_empty() || self.of_folder(to).is_some_and(|p| p.name != name) {
            return false;
        }
        let Some(p) = self.project_mut(name) else { return false };
        match p.folders.iter_mut().find(|f| *f == from) {
            Some(f) => {
                *f = to.to_owned();
                true
            }
            None => false,
        }
    }

    /// The other folders of the project `workspace` belongs to (D7), those
    /// still there.
    pub fn extra_folders(&self, workspace: &str) -> Vec<String> {
        self.of_folder(workspace).map(|p| p.folders.iter().filter(|f| *f != workspace && Path::new(f).is_dir()).cloned().collect()).unwrap_or_default()
    }

    /// The (project, folder) pairs whose folder isn't there any more.
    #[cfg(test)]
    pub fn missing(&self) -> Vec<(String, String)> {
        self.projects.iter().flat_map(|p| p.folders.iter().filter(|f| !Path::new(f).is_dir()).map(|f| (p.name.clone(), f.clone()))).collect()
    }

    /// The projects for the sidebar: pinned first, with their favicon,
    /// missing folders, and whether they're archived.
    pub fn value(&self) -> Value {
        let mut list: Vec<&Project> = self.projects.iter().collect();
        list.sort_by_key(|p| !p.pinned);
        Value::Array(
            list.into_iter()
                .map(|p| {
                    json!({
                        "name": p.name, "folders": p.folders, "pinned": p.pinned, "archived": p.archived, "icon": p.icon,
                        "favicon": if p.icon.is_empty() { p.folders.first().and_then(|f| favicon(f)) } else { None },
                        "missing": p.folders.iter().filter(|f| !Path::new(f).is_dir()).collect::<Vec<_>>(),
                    })
                })
                .collect(),
        )
    }

    /// Takes a project out of the sidebar (its conversations stay on disk).
    pub fn remove(&mut self, name: &str) {
        self.projects.retain(|p| p.name != name);
        self.assigned.retain(|_, p| p != name);
    }

    pub fn toggle_pin(&mut self, id: &str) {
        if self.pinned.remove(id) {
            self.pin_order.retain(|p| p != id);
        } else {
            self.pinned.insert(id.to_owned());
        }
    }

    /// Where pinned `id` goes among the pins (None: not placed by hand).
    pub fn pin_rank(&self, id: &str) -> Option<usize> {
        self.pin_order.iter().position(|p| p == id)
    }

    /// Moves pinned `id` one place up or down among `shown` (the pins in
    /// the order the sidebar shows them), and keeps that order.
    pub fn move_pin(&mut self, id: &str, up: bool, shown: &[String]) {
        let mut order: Vec<String> = shown.iter().filter(|p| self.pinned.contains(*p)).cloned().collect();
        let Some(at) = order.iter().position(|p| p == id) else { return };
        let to = if up { at.checked_sub(1) } else { (at + 1 < order.len()).then_some(at + 1) };
        if let Some(to) = to {
            order.swap(at, to);
        }
        // Pins shown elsewhere (another project) keep their places after.
        order.extend(self.pin_order.iter().filter(|p| !shown.contains(*p) && self.pinned.contains(*p)).cloned());
        self.pin_order = order;
    }

    /// Pins all of `order` and puts them in that order (a drag in the
    /// sidebar); pins not in it keep their places after.
    pub fn set_pin_order(&mut self, order: &[String]) {
        let mut out: Vec<String> = Vec::new();
        for id in order {
            if !id.is_empty() && !out.contains(id) {
                self.pinned.insert(id.clone());
                out.push(id.clone());
            }
        }
        out.extend(self.pin_order.iter().filter(|p| !order.contains(*p) && self.pinned.contains(*p)).cloned());
        self.pin_order = out;
    }

    /// Moves a conversation to `project` (its own folder's project: back).
    pub fn assign(&mut self, id: &str, project: &str, folder: &str) {
        if self.of_folder(folder).is_some_and(|p| p.name == project) {
            self.assigned.remove(id);
        } else {
            self.assigned.insert(id.to_owned(), project.to_owned());
        }
    }

    pub fn set_grouping(&mut self, mode: &str) {
        if GROUPINGS.contains(&mode) {
            self.grouping = mode.to_owned();
        }
    }

    /// Settles a conversation (A2): out of the way until something new
    /// happens in it.
    pub fn settle(&mut self, id: &str) {
        self.snoozed.remove(id);
        self.settled.insert(id.to_owned(), now());
    }

    /// Back among the active ones, also when it settled by itself.
    pub fn unsettle(&mut self, id: &str) {
        self.settled.remove(id);
        self.woken.insert(id.to_owned(), now());
    }

    /// Snoozes a conversation until `until` (A3).
    pub fn snooze(&mut self, id: &str, until: u64) {
        self.settled.remove(id);
        self.snoozed.insert(id.to_owned(), (now(), until));
    }

    pub fn unsnooze(&mut self, id: &str) {
        self.snoozed.remove(id);
        self.woken.insert(id.to_owned(), now());
    }

    /// Settling by itself (A4) on or off for a conversation.
    /// Settles a scheduled run's chat that ended with nothing to say,
    /// unless it's pinned, snoozed or kept from
    /// settling. Whether it did.
    pub fn settle_quietly(&mut self, id: &str) -> bool {
        if self.pinned.contains(id) || self.snoozed.contains_key(id) || self.never_settle.contains(id) {
            return false;
        }
        self.settle(id);
        true
    }

    pub fn toggle_never_settle(&mut self, id: &str) {
        if !self.never_settle.remove(id) {
            self.never_settle.insert(id.to_owned());
        }
    }

    /// Where conversation `id` stands, last active at `last_active`.
    /// `busy`: running or waiting for an answer (always active); `unread`:
    /// a reply not seen yet (doesn't settle by itself).
    #[cfg(test)]
    pub fn standing(&self, id: &str, last_active: u64, busy: bool, unread: bool, now: u64) -> Standing {
        self.standing_with(id, last_active, busy, unread, false, now)
    }

    /// As [`Self::standing`]; `failed`: its last turn ended in an error,
    /// which wakes it from a snooze (A3); `done`: its worktree's work is
    /// merged (or its PR), which settles it as idle days do (A4).
    #[cfg(test)]
    pub fn standing_with(&self, id: &str, last_active: u64, busy: bool, unread: bool, failed: bool, now: u64) -> Standing {
        self.standing_done(id, last_active, busy, unread, failed, false, now)
    }

    #[expect(clippy::too_many_arguments, reason = "each argument is one signal of the conversation's standing")]
    pub fn standing_done(&self, id: &str, last_active: u64, busy: bool, unread: bool, failed: bool, done: bool, now: u64) -> Standing {
        if busy {
            return Standing::Active;
        }
        // Something new in it (or an error) wakes it early.
        if let Some(&(at, until)) = self.snoozed.get(id) {
            if now < until && last_active <= at && !failed {
                return Standing::Snoozed(until);
            }
        }
        if self.settled.get(id).is_some_and(|&t| t >= last_active) {
            return Standing::Settled;
        }
        let idle_since = last_active.max(self.woken.get(id).copied().unwrap_or(0));
        let auto = !unread && !self.pinned.contains(id) && !self.never_settle.contains(id);
        // Merged: settled, unless woken since.
        let merged_settles = done && !self.woken.contains_key(id);
        if auto && (merged_settles || (last_active > 0 && now.saturating_sub(idle_since) >= AUTO_SETTLE_DAYS * 86_400)) {
            return Standing::Settled;
        }
        Standing::Active
    }

    /// The other projects' folders (not `current`), to list theirs too.
    pub fn other_folders(&self, current: &str) -> Vec<String> {
        let mut out: Vec<String> = self.projects.iter().flat_map(|p| p.folders.iter().cloned()).filter(|f| f != current).collect();
        out.dedup();
        out
    }
}

fn times(v: &Value) -> BTreeMap<String, u64> {
    v.as_object().map(|o| o.iter().filter_map(|(k, t)| Some((k.clone(), t.as_u64()?))).collect()).unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// When a snooze preset ends, from `now`: "1h", "3h", "1d", "1w", or a
/// typed "<n>m", "<n>h", "<n>d", "<n>w" ("2 days" reads too). None: not
/// one.
pub fn snooze_until(preset: &str, now: u64) -> Option<u64> {
    let p = preset.trim().to_lowercase();
    let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
    let n: u64 = digits.parse().ok().filter(|n| *n > 0)?;
    let unit = p[digits.len()..].trim();
    let secs = match unit.chars().next()? {
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => return None,
    };
    Some(now + n.checked_mul(secs)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_pin_archive_take_folders_and_find_their_favicon() {
        let root = std::env::temp_dir().join(format!("makelar_projects_d8_{}", std::process::id()));
        let (web, api, moved) = (root.join("web"), root.join("api"), root.join("web2"));
        std::fs::create_dir_all(web.join("static")).unwrap();
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(web.join("static/favicon.png"), b"png").unwrap();
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let mut p = Projects::default();
        p.add_folder(&s(&web));
        p.add_folder(&s(&api));
        p.toggle_project_pin("api");
        let v = p.value();
        assert_eq!(v[0]["name"], "api", "pinned first");
        assert_eq!(v[1]["favicon"], s(&web.join("static/favicon.png")));
        p.toggle_project_archive("api");
        assert!(p.projects[1].archived && !p.projects[1].pinned, "archived isn't pinned");
        assert!(!p.add_project_folder("web", &s(&api)), "api is a project of its own");
        p.remove("api");
        assert!(p.add_project_folder("web", &s(&api)));
        assert_eq!(p.projects[0].folders.len(), 2);
        assert_eq!(p.extra_folders(&s(&web)), [s(&api)], "Claude gets --add-dir for it");
        assert_eq!(p.extra_folders(&s(&api)), [s(&web)]);
        // The folder went away: it's missing until it's pointed at again.
        std::fs::rename(&web, &moved).unwrap();
        assert_eq!(p.missing(), [("web".to_string(), s(&web))]);
        assert!(p.change_folder("web", &s(&web), &s(&moved)));
        assert!(p.missing().is_empty());
        p.remove_project_folder("web", &s(&moved));
        assert_eq!(p.projects[0].folders[0], s(&moved), "its main folder stays");
        p.remove_project_folder("web", &s(&api));
        assert_eq!(p.projects[0].folders.len(), 1);
        let dir = root.join("data");
        p.set_project_icon("web", "bug");
        p.save(&dir);
        assert_eq!(Projects::load(&dir).projects[0].icon, "bug");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_quiet_run_settles_unless_kept_open() {
        let mut p = Projects::default();
        assert!(p.settle_quietly("plain"));
        assert!(p.settled.contains_key("plain"));
        p.toggle_pin("pinned");
        p.snooze("snoozed", u64::MAX);
        p.toggle_never_settle("kept");
        for id in ["pinned", "snoozed", "kept"] {
            assert!(!p.settle_quietly(id), "{id}");
            assert!(!p.settled.contains_key(id), "{id}");
        }
    }

    #[test]
    fn projects_pins_and_moves_survive_a_reload() {
        let dir = std::env::temp_dir().join(format!("korupsi-projects-{}", std::process::id()));
        let mut p = Projects::default();
        assert!(p.add_folder("/code/web"));
        assert!(!p.add_folder("/code/web"), "once");
        assert!(p.add_folder("/other/web"));
        assert_eq!(p.projects[1].name, "web 2", "names stay apart");
        p.add_folder("/code/api");
        p.toggle_pin("s1");
        p.assign("s1", "api", "/code/web");
        p.set_grouping("status");
        p.set_grouping("nonsense");
        p.save(&dir);
        let back = Projects::load(&dir);
        assert_eq!(back, p);
        assert_eq!(back.of_session("s1", "/code/web"), "api");
        assert_eq!(back.of_session("s2", "/code/web"), "web");
        assert_eq!(back.other_folders("/code/web"), vec!["/other/web", "/code/api"]);
        let mut moved = back.clone();
        moved.assign("s1", "web", "/code/web");
        assert!(moved.assigned.is_empty(), "back to its own project");
        moved.remove("api");
        assert_eq!(moved.projects.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pins_keep_the_order_given() {
        let mut p = Projects::default();
        for id in ["a", "b", "c"] {
            p.toggle_pin(id);
        }
        let shown: Vec<String> = ["c", "b", "a"].map(String::from).to_vec();
        p.move_pin("a", true, &shown);
        assert_eq!(p.pin_order, ["c", "a", "b"]);
        p.move_pin("c", true, &p.pin_order.clone());
        assert_eq!(p.pin_order, ["c", "a", "b"], "the first stays first");
        p.toggle_pin("a");
        assert_eq!(p.pin_order, ["c", "b"]);
        assert_eq!(p.pin_rank("b"), Some(1));
    }

    #[test]
    fn a_drag_pins_and_orders() {
        let mut p = Projects::default();
        for id in ["a", "b", "x"] {
            p.toggle_pin(id);
        }
        p.pin_order = vec!["x".into()];
        p.set_pin_order(&["b".into(), "new".into(), "a".into(), "b".into()]);
        assert!(p.pinned.contains("new"), "dropped among the pins: pinned");
        assert_eq!(p.pin_order, ["b", "new", "a", "x"], "once each; the others after");
    }

    #[test]
    fn settled_and_snoozed_until_something_new_happens() {
        let day = 86_400;
        let now = 1000 * day;
        let mut p = Projects::default();
        assert_eq!(p.standing("a", now - 60, false, false, now), Standing::Active);
        p.settle("a");
        let t = p.settled["a"];
        assert_eq!(p.standing("a", t - 60, false, false, t), Standing::Settled);
        assert_eq!(p.standing("a", t + 5, false, false, t + 10), Standing::Active, "a new message brings it back");
        assert_eq!(p.standing("a", t - 60, true, false, t), Standing::Active, "running is never settled");
        p.settle("b");
        p.snooze("b", t + 3600);
        assert!(!p.settled.contains_key("b"));
        let at = p.snoozed["b"].0;
        assert_eq!(p.standing("b", at - 60, false, false, at), Standing::Snoozed(t + 3600));
        assert_eq!(p.standing("b", at - 60, false, false, t + 3600), Standing::Active, "its time came");
        assert_eq!(p.standing("b", at + 1, false, false, at + 2), Standing::Active, "something new wakes it");
        assert_eq!(p.standing("b", at - 60, true, false, at), Standing::Active, "waiting for an answer wakes it");
        assert_eq!(p.standing_with("b", at - 60, false, false, true, at), Standing::Active, "an error wakes it");
        assert_eq!(p.standing_done("c", now, false, false, false, true, now), Standing::Settled, "a merged PR settles it");
        assert_eq!(p.standing_done("c", now, false, true, false, true, now), Standing::Active, "unless a reply waits unread");
    }

    #[test]
    fn idle_ones_settle_by_themselves_unless_never() {
        let day = 86_400;
        let now = 1000 * day;
        let old = now - (AUTO_SETTLE_DAYS + 1) * day;
        let mut p = Projects::default();
        assert_eq!(p.standing("a", old, false, false, now), Standing::Settled);
        assert_eq!(p.standing("a", old, false, true, now), Standing::Active, "unread");
        p.toggle_pin("a");
        assert_eq!(p.standing("a", old, false, false, now), Standing::Active, "pinned");
        p.toggle_pin("a");
        p.toggle_never_settle("a");
        assert_eq!(p.standing("a", old, false, false, now), Standing::Active, "never");
        p.toggle_never_settle("a");
        p.woken.insert("a".into(), now - day);
        assert_eq!(p.standing("a", old, false, false, now), Standing::Active, "unsettled a day ago");
    }

    #[test]
    fn snooze_presets() {
        assert_eq!(snooze_until("1h", 100), Some(3700));
        assert_eq!(snooze_until("2 days", 0), Some(2 * 86_400));
        assert_eq!(snooze_until("1w", 0), Some(7 * 86_400));
        assert_eq!(snooze_until("30m", 0), Some(1800));
        assert_eq!(snooze_until("soon", 0), None);
        assert_eq!(snooze_until("0h", 0), None);
    }

    #[test]
    fn standings_survive_a_reload() {
        let dir = std::env::temp_dir().join(format!("korupsi-standings-{}", std::process::id()));
        let mut p = Projects::default();
        p.settle("a");
        p.snooze("b", 99);
        p.toggle_never_settle("c");
        p.unsettle("d");
        p.save(&dir);
        assert_eq!(Projects::load(&dir), p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
