//! What the panel remembers about conversations beyond their transcripts,
//! in the plugin's data folder (`sessions.json`): archived ones, groups,
//! unread ones, the tabs that were open (and which turns were running in
//! them), and recently closed tabs. Per workspace, like the extension's.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// The colors a chat group can have (the host draws them).
pub const GROUP_COLORS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple", "pink", "gray"];
/// The icons a chat group can have (the host draws them).
pub const GROUP_ICONS: &[&str] = &["folder", "bug", "sparkles", "zap", "shield", "book", "package", "brain", "users", "branch", "server", "palette"];

/// A chat group's look: a color of `GROUP_COLORS` and an icon of
/// `GROUP_ICONS` ("" none), and whether its rows are tinted with the color.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupStyle {
    pub color: String,
    pub icon: String,
    pub tint: bool,
}

/// Closed tabs remembered for Reopen Closed Tab.
const MAX_CLOSED: usize = 20;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMeta {
    /// Session id → when it was archived (seconds since 1970).
    pub archived: BTreeMap<String, u64>,
    /// Session id → when it was last unarchived: not archived again for
    /// inactivity before it's used again.
    pub unarchived: BTreeMap<String, u64>,
    /// Group name → session ids.
    pub groups: BTreeMap<String, Vec<String>>,
    /// Group name → its look in the sidebar.
    pub group_styles: BTreeMap<String, GroupStyle>,
    pub unread: BTreeSet<String>,
    /// The tabs open at the last change, and the shown one's index.
    pub open_tabs: Vec<String>,
    pub active_tab: usize,
    /// Sessions whose turn was running at the last change.
    pub running: BTreeSet<String>,
    /// Times a turn the app stopped in was taken up again at start:
    /// at most `MAX_RESUMES`, reset when a turn ends.
    pub resumes: BTreeMap<String, u32>,
    /// Closed tabs' sessions, most recent last.
    pub closed: Vec<String>,
    /// Worktree name → the workspace's branch when it was made: what its
    /// work is "ahead of".
    pub bases: BTreeMap<String, String>,
    /// Session id → the pull requests and issues it is about.
    pub links: BTreeMap<String, Vec<LinkedItem>>,
    /// Session id → a usage limit's reset it waits for:
    /// (seconds since 1970, true: "continue" goes out by itself, false: a
    /// reminder). Kept here so it outlives a restart.
    pub limits: BTreeMap<String, (u64, bool)>,
    /// Session id → the MCP servers and skills off in it (tool_overrides.rs):
    /// `mcp:<name>` / `skill:<name>`.
    pub tools_off: BTreeMap<String, Vec<String>>,
}

/// A pull request or issue a conversation is linked to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedItem {
    /// "pr" or "issue".
    pub kind: String,
    /// "github", "gitlab", "linear", "jira".
    pub provider: String,
    /// "#12", "ENG-4".
    pub key: String,
    pub title: String,
    pub url: String,
}

impl LinkedItem {
    /// What `link_issue` gives: its provider and kind worked
    /// out from the address when not said.
    pub fn from_tool(input: &Value) -> Option<LinkedItem> {
        let url = input["url"].as_str().filter(|u| u.starts_with("http"))?.to_owned();
        let provider = if url.contains("github.com") {
            "github"
        } else if url.contains("gitlab") {
            "gitlab"
        } else if url.contains("linear.app") {
            "linear"
        } else if url.contains("atlassian.net") || url.contains("/browse/") {
            "jira"
        } else {
            "web"
        };
        let pr = url.contains("/pull/") || url.contains("/merge_requests/");
        let kind = input["kind"].as_str().map(str::to_owned).unwrap_or_else(|| if pr { "pr" } else { "issue" }.into());
        let number = url.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let key = input["key"].as_str().map(str::to_owned).unwrap_or_else(|| if number.chars().all(|c| c.is_ascii_digit()) { format!("#{number}") } else { number.to_owned() });
        Some(LinkedItem { kind, provider: provider.into(), key, title: input["title"].as_str().unwrap_or_default().to_owned(), url })
    }

    fn to_json(&self) -> Value {
        json!({ "kind": self.kind, "provider": self.provider, "key": self.key, "title": self.title, "url": self.url })
    }

    fn from_json(v: &Value) -> Option<LinkedItem> {
        let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        let url = s("url");
        (!url.is_empty()).then(|| LinkedItem { kind: s("kind"), provider: s("provider"), key: s("key"), title: s("title"), url })
    }
}

fn file(data_dir: &Path, workspace: &str) -> PathBuf {
    // One file per workspace: its path, hashed to a file name.
    let key = crate::state::bookmark_key(workspace);
    data_dir.join(format!("sessions-{key}.json"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect()).unwrap_or_default()
}

fn times(v: &Value) -> BTreeMap<String, u64> {
    v.as_object().map(|o| o.iter().filter_map(|(k, t)| Some((k.clone(), t.as_u64()?))).collect()).unwrap_or_default()
}

/// Times a turn is taken up again after the app stopped in it.
pub const MAX_RESUMES: u32 = 3;

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl SessionMeta {
    pub fn load(data_dir: &Path, workspace: &str) -> SessionMeta {
        let Some(v) = std::fs::read_to_string(file(data_dir, workspace)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
            return SessionMeta::default();
        };
        SessionMeta {
            archived: times(&v["archived"]),
            unarchived: times(&v["unarchived"]),
            groups: v["groups"].as_object().map(|o| o.iter().map(|(k, ids)| (k.clone(), strings(ids))).collect()).unwrap_or_default(),
            group_styles: v["groupStyles"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(k, s)| {
                            let text = |key: &str| s[key].as_str().unwrap_or_default().to_owned();
                            (k.clone(), GroupStyle { color: text("color"), icon: text("icon"), tint: s["tint"].as_bool().unwrap_or(false) })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            unread: strings(&v["unread"]).into_iter().collect(),
            open_tabs: strings(&v["openTabs"]),
            active_tab: v["activeTab"].as_u64().unwrap_or(0) as usize,
            running: strings(&v["running"]).into_iter().collect(),
            resumes: v["resumes"].as_object().map(|o| o.iter().filter_map(|(k, n)| Some((k.clone(), n.as_u64()? as u32))).collect()).unwrap_or_default(),
            closed: strings(&v["closed"]),
            bases: v["bases"].as_object().map(|o| o.iter().filter_map(|(k, b)| Some((k.clone(), b.as_str()?.to_string()))).collect()).unwrap_or_default(),
            links: v["links"]
                .as_object()
                .map(|o| {
                    o.iter()
                        .map(|(id, items)| (id.clone(), items.as_array().into_iter().flatten().filter_map(LinkedItem::from_json).collect::<Vec<_>>()))
                        .filter(|(_, items)| !items.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            limits: v["limits"]
                .as_object()
                .map(|o| o.iter().filter_map(|(id, l)| Some((id.clone(), (l["resetsAt"].as_u64()?, l["resume"].as_bool().unwrap_or(false))))).collect())
                .unwrap_or_default(),
            tools_off: v["toolsOff"].as_object().map(|o| o.iter().map(|(k, l)| (k.clone(), strings(l))).filter(|(_, l)| !l.is_empty()).collect()).unwrap_or_default(),
        }
    }

    pub fn save(&self, data_dir: &Path, workspace: &str) {
        let v = json!({
            "archived": self.archived,
            "unarchived": self.unarchived,
            "groups": self.groups,
            "groupStyles": self.group_styles.iter().map(|(k, g)| (k.clone(), json!({ "color": g.color, "icon": g.icon, "tint": g.tint }))).collect::<serde_json::Map<String, Value>>(),
            "unread": self.unread,
            "openTabs": self.open_tabs,
            "activeTab": self.active_tab,
            "running": self.running,
            "resumes": self.resumes,
            "closed": self.closed,
            "bases": self.bases,
            "toolsOff": self.tools_off,
            "limits": self.limits.iter().map(|(id, (at, resume))| (id.clone(), json!({ "resetsAt": at, "resume": resume }))).collect::<serde_json::Map<String, Value>>(),
            "links": self.links.iter().map(|(id, items)| (id.clone(), Value::Array(items.iter().map(LinkedItem::to_json).collect()))).collect::<serde_json::Map<String, Value>>(),
        });
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::write(file(data_dir, workspace), v.to_string());
    }

    /// A turn of `id` was running when the app stopped: the try this is
    /// at taking it up again (1…`MAX_RESUMES`), or None when it was
    /// tried that often already (a turn that crashes the app each time).
    pub fn resume_try(&mut self, id: &str) -> Option<u32> {
        let n = self.resumes.entry(id.to_owned()).or_insert(0);
        *n += 1;
        (*n <= MAX_RESUMES).then_some(*n)
    }

    pub fn archive(&mut self, id: &str) {
        self.archived.insert(id.to_string(), now());
    }

    pub fn unarchive(&mut self, id: &str) {
        self.archived.remove(id);
        self.unarchived.insert(id.to_string(), now());
    }

    /// Archives conversations last active more than `days` ago, unless
    /// open in a tab, unread, or unarchived since they were last active.
    /// Returns how many it archived.
    pub fn archive_inactive(&mut self, sessions: &[(String, u64)], days: u64, open: &[String]) -> usize {
        if days == 0 {
            return 0;
        }
        let cutoff = now().saturating_sub(days * 86_400);
        let mut n = 0;
        for (id, last_active) in sessions {
            let kept = open.contains(id)
                || self.unread.contains(id)
                || self.archived.contains_key(id)
                || self.unarchived.get(id).is_some_and(|t| t >= last_active);
            if !kept && *last_active < cutoff {
                self.archived.insert(id.clone(), now());
                n += 1;
            }
        }
        n
    }

    /// The group conversation `id` is in.
    pub fn group_of(&self, id: &str) -> Option<&str> {
        self.groups.iter().find(|(_, ids)| ids.iter().any(|i| i == id)).map(|(name, _)| name.as_str())
    }

    /// Moves `id` into `group` (None: out of any group). A new name makes
    /// a new group; empty groups go away.
    pub fn set_group(&mut self, id: &str, group: Option<&str>) {
        for ids in self.groups.values_mut() {
            ids.retain(|i| i != id);
        }
        if let Some(name) = group.map(str::trim).filter(|n| !n.is_empty()) {
            self.groups.entry(name.to_string()).or_default().push(id.to_string());
        }
        self.groups.retain(|_, ids| !ids.is_empty());
        let groups = &self.groups;
        self.group_styles.retain(|name, _| groups.contains_key(name));
    }

    /// Gives group `name` a color of `GROUP_COLORS` ("" or another: none).
    pub fn set_group_color(&mut self, name: &str, color: &str) {
        let color = if GROUP_COLORS.contains(&color) { color } else { "" };
        self.restyle(name, |s| {
            s.color = color.to_owned();
            // A tint needs a color.
            s.tint &= !color.is_empty();
        });
    }

    /// Gives group `name` an icon of `GROUP_ICONS` ("" or another: none).
    pub fn set_group_icon(&mut self, name: &str, icon: &str) {
        let icon = if GROUP_ICONS.contains(&icon) { icon } else { "" };
        self.restyle(name, |s| s.icon = icon.to_owned());
    }

    /// Tints group `name`'s rows with its color, or stops.
    pub fn toggle_group_tint(&mut self, name: &str) {
        self.restyle(name, |s| s.tint = !s.tint && !s.color.is_empty());
    }

    /// Changes an existing group's look; a plain one keeps none.
    fn restyle(&mut self, name: &str, change: impl FnOnce(&mut GroupStyle)) {
        if !self.groups.contains_key(name) {
            return;
        }
        let style = self.group_styles.entry(name.to_owned()).or_default();
        change(style);
        if *style == GroupStyle::default() {
            self.group_styles.remove(name);
        }
    }

    /// Links conversation `id` to `item` (once per URL).
    pub fn link(&mut self, id: &str, item: LinkedItem) {
        let items = self.links.entry(id.to_string()).or_default();
        if !items.iter().any(|i| i.url == item.url) {
            items.push(item);
        }
    }

    pub fn unlink(&mut self, id: &str, url: &str) {
        if let Some(items) = self.links.get_mut(id) {
            items.retain(|i| i.url != url);
        }
        self.links.retain(|_, items| !items.is_empty());
    }

    pub fn links_of(&self, id: &str) -> &[LinkedItem] {
        self.links.get(id).map(Vec::as_slice).unwrap_or_default()
    }

    /// The conversations linked to `url`.
    #[cfg(test)]
    pub fn linked_to(&self, url: &str) -> Vec<&str> {
        self.links.iter().filter(|(_, items)| items.iter().any(|i| i.url == url)).map(|(id, _)| id.as_str()).collect()
    }

    pub fn push_closed(&mut self, id: &str) {
        self.closed.retain(|c| c != id);
        self.closed.push(id.to_string());
        let skip = self.closed.len().saturating_sub(MAX_CLOSED);
        self.closed.drain(..skip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_turn_is_taken_up_again_three_times_at_most() {
        let mut m = SessionMeta::default();
        assert_eq!((1..=4).map(|_| m.resume_try("s")).collect::<Vec<_>>(), [Some(1), Some(2), Some(3), None]);
        let dir = std::env::temp_dir().join(format!("makelar_resumes_{}", std::process::id()));
        m.save(&dir, "/ws");
        assert_eq!(SessionMeta::load(&dir, "/ws").resumes.get("s"), Some(&4));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn dir() -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("claude_meta_{nanos}"))
    }

    #[test]
    fn a_link_from_the_agent_is_read_from_its_address() {
        let pr = LinkedItem::from_tool(&serde_json::json!({ "url": "https://github.com/me/app/pull/42", "title": "Fix login" })).unwrap();
        assert_eq!((pr.kind.as_str(), pr.provider.as_str(), pr.key.as_str()), ("pr", "github", "#42"));
        let jira = LinkedItem::from_tool(&serde_json::json!({ "url": "https://acme.atlassian.net/browse/ENG-4" })).unwrap();
        assert_eq!((jira.kind.as_str(), jira.provider.as_str(), jira.key.as_str()), ("issue", "jira", "ENG-4"));
        assert!(LinkedItem::from_tool(&serde_json::json!({ "url": "not a link" })).is_none());
    }

    #[test]
    fn meta_is_saved_per_workspace() {
        let d = dir();
        let mut meta = SessionMeta::default();
        meta.archive("old");
        meta.set_group("s1", Some("Parser"));
        meta.unread.insert("s2".into());
        meta.open_tabs = vec!["s1".into(), "s2".into()];
        meta.active_tab = 1;
        meta.running.insert("s2".into());
        meta.push_closed("s3");
        meta.bases.insert("login".into(), "auth".into());
        meta.limits.insert("s1".into(), (1_900_000_000, true));
        meta.save(&d, "/w/a");
        let back = SessionMeta::load(&d, "/w/a");
        assert_eq!(back.archived.keys().collect::<Vec<_>>(), ["old"]);
        assert_eq!(back.group_of("s1"), Some("Parser"));
        assert_eq!((back.open_tabs.len(), back.active_tab), (2, 1));
        assert!(back.running.contains("s2") && back.unread.contains("s2"));
        assert_eq!(back.closed, ["s3"]);
        assert_eq!(back.bases.get("login").map(String::as_str), Some("auth"));
        assert_eq!(back.limits.get("s1"), Some(&(1_900_000_000, true)), "a planned resume outlives a restart");
        assert_eq!(SessionMeta::load(&d, "/w/b"), SessionMeta::default(), "another workspace");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn inactive_conversations_are_archived_except_kept_ones() {
        let mut meta = SessionMeta::default();
        let long_ago = now() - 30 * 86_400;
        meta.unread.insert("unread".into());
        meta.unarchive("revived");
        let sessions: Vec<(String, u64)> =
            ["old", "open", "unread", "revived", "recent"].iter().map(|id| (id.to_string(), if *id == "recent" { now() } else { long_ago })).collect();
        assert_eq!(meta.archive_inactive(&sessions, 14, &["open".into()]), 1);
        assert!(meta.archived.contains_key("old"));
        assert_eq!(meta.archive_inactive(&sessions, 0, &[]), 0, "0 days: never");
    }

    #[test]
    fn group_colors_stay_with_their_group() {
        let mut meta = SessionMeta::default();
        meta.set_group_color("Auth", "blue");
        assert!(meta.group_styles.is_empty(), "no such group");
        meta.set_group("a", Some("Auth"));
        meta.set_group_color("Auth", "blue");
        meta.toggle_group_tint("Auth");
        meta.set_group_icon("Auth", "shield");
        assert_eq!(meta.group_styles["Auth"], GroupStyle { color: "blue".into(), icon: "shield".into(), tint: true });
        let dir = dir();
        meta.save(&dir, "/w");
        assert_eq!(SessionMeta::load(&dir, "/w").group_styles, meta.group_styles);
        meta.set_group_color("Auth", "chartreuse");
        assert_eq!(meta.group_styles["Auth"], GroupStyle { icon: "shield".into(), ..Default::default() }, "an unknown color is none, and no tint without one");
        meta.set_group_icon("Auth", "rocket");
        assert!(meta.group_styles.is_empty(), "an unknown icon is none: plain again");
        meta.set_group_color("Auth", "red");
        meta.set_group("a", None);
        assert!(meta.group_styles.is_empty(), "gone with the group");
    }

    #[test]
    fn groups_and_closed_tabs() {
        let mut meta = SessionMeta::default();
        meta.set_group("a", Some("One"));
        meta.set_group("a", Some("Two"));
        assert_eq!(meta.group_of("a"), Some("Two"));
        assert!(!meta.groups.contains_key("One"), "an empty group goes away");
        meta.set_group("a", None);
        assert!(meta.groups.is_empty());
        for n in 0..25 {
            meta.push_closed(&n.to_string());
        }
        meta.push_closed("10");
        assert_eq!(meta.closed.len(), MAX_CLOSED);
        assert_eq!(meta.closed.last().map(String::as_str), Some("10"));
    }

    #[test]
    fn links_tie_conversations_to_prs_and_issues_and_persist() {
        let dir = dir();
        let mut meta = SessionMeta::default();
        let pr = LinkedItem { kind: "pr".into(), provider: "github".into(), key: "#4".into(), title: "Fix".into(), url: "https://gh/pr/4".into() };
        meta.link("s1", pr.clone());
        meta.link("s1", pr.clone());
        meta.link("s2", pr.clone());
        meta.link("s1", LinkedItem { kind: "issue".into(), key: "ENG-1".into(), url: "https://linear/ENG-1".into(), ..LinkedItem::default() });
        assert_eq!(meta.links_of("s1").len(), 2);
        assert_eq!(meta.linked_to("https://gh/pr/4"), vec!["s1", "s2"]);
        meta.save(&dir, "/ws");
        let back = SessionMeta::load(&dir, "/ws");
        assert_eq!(back.links, meta.links);
        meta.unlink("s2", "https://gh/pr/4");
        assert!(meta.links_of("s2").is_empty() && !meta.links.contains_key("s2"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
