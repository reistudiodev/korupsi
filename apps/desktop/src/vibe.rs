//! Vibe mode's conversation list, as the macOS app's `VibeHistorySidebar`:
//! Makelar Code publishes its conversations as the host value `_sessions`
//! (`{current, running, sessions: [{id, title, timestamp, running, …}]}`);
//! they are listed newest first under date headings.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Entry {
    /// A heading (only `title` is used) or a conversation.
    pub header: bool,
    pub id: String,
    pub title: String,
    pub current: bool,
    pub running: bool,
    /// Its turn ended, background work still going.
    pub background: bool,
    pub unread: bool,
    /// Its open tab, if it has one (else -1).
    pub tab: i32,
    /// The chat group it's in ("" = none).
    pub group: String,
    /// Another project's conversation: its folder ("" = this window's).
    pub folder: String,
    pub pinned: bool,
    /// Its place among the pins when put there by hand.
    pub pin_rank: Option<usize>,
    /// The project it shows under.
    pub project: String,
    /// Settled (done for now) or snoozed until `snoozed_until` (seconds
    /// since 1970), as the plugin found it; whether it may settle by
    /// itself.
    pub settled: bool,
    pub snoozed_until: f64,
    pub never_settle: bool,
    /// A heading that folds its rows away (Settled), and whether it is.
    pub collapsible: bool,
    pub collapsed: bool,
    /// What a drop on this row or heading means: "pin",
    /// "group:<name>", "ungroup", "project:<name>", "settle", or "".
    pub drop: String,
    /// Under a chat group's heading: the group's color and icon ("" none)
    /// and whether its rows are tinted.
    pub color: String,
    pub icon: String,
    pub tint: bool,
    /// Linked to a pull request; on a heading, how many of its rows are.
    pub pr: bool,
    pub prs: usize,
    /// Its pull request is watched.
    pub watched: bool,
    /// A project heading: its favicon's path, archived,
    /// and a folder of it that isn't there ("" none).
    pub image: String,
    pub archived: bool,
    pub missing: String,
}

impl Entry {
    /// Snoozed at `now`.
    pub fn snoozed(&self, now: f64) -> bool {
        self.snoozed_until > now
    }
}

/// The conversations whose title holds `query` (any case), under their
/// headings; headings left with none go. Empty query: all of them.
pub fn matching(list: Vec<Entry>, query: &str) -> Vec<Entry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return list;
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut heading: Option<Entry> = None;
    for e in list {
        if e.header {
            heading = Some(e);
        } else if e.title.to_lowercase().contains(&q) {
            out.extend(heading.take());
            out.push(e);
        }
    }
    out
}

/// Archived conversations matching `query`, under an "Archived"
/// heading (newest first). Empty when `query` is empty or nothing matches.
pub fn archived_matching(value: &Value, query: &str) -> Vec<Entry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let current = value["current"].as_str().unwrap_or_default();
    let mut hits: Vec<(f64, Entry)> = value["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["archived"].as_bool() == Some(true))
        .filter_map(|s| conversation(s, current, ""))
        .filter(|(_, e)| e.title.to_lowercase().contains(&q) || e.group.to_lowercase().contains(&q))
        .collect();
    if hits.is_empty() {
        return Vec::new();
    }
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out = Vec::with_capacity(hits.len() + 1);
    out.push(heading("Archived"));
    out.extend(hits.into_iter().map(|(_, e)| e));
    out
}

/// The chat groups' names (Move to Group).
pub fn groups(value: &Value) -> Vec<String> {
    value["groups"].as_array().into_iter().flatten().filter_map(|g| g["name"].as_str().map(str::to_owned)).collect()
}

/// The sidebar's projects (Move to Project) and grouping ("date",
/// "status", "project" or "group").
/// The projects' names (archived ones left out), pinned first.
pub fn projects(value: &Value) -> Vec<String> {
    value["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["archived"].as_bool() != Some(true))
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect()
}

/// Project `name`'s folders, its main one first.
pub fn project_folders(value: &Value, name: &str) -> Vec<String> {
    project_info(value, name).map(|p| p["folders"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

fn project_info<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value["projects"].as_array().into_iter().flatten().find(|p| p["name"].as_str() == Some(name))
}

pub fn grouping(value: &Value) -> String {
    value["grouping"].as_str().filter(|g| !g.is_empty()).unwrap_or("date").to_owned()
}

fn heading(title: &str) -> Entry {
    Entry { header: true, title: title.to_owned(), tab: -1, ..Default::default() }
}

/// A conversation row: (seconds since 1970, entry). `folder`: another
/// project's ("" for this window's).
fn conversation(s: &Value, current: &str, folder: &str) -> Option<(f64, Entry)> {
    let id = s["id"].as_str()?.to_owned();
    // Seconds; milliseconds from some writers.
    let mut t = s["timestamp"].as_f64().unwrap_or(0.0);
    if t > 1e12 {
        t /= 1000.0;
    }
    Some((
        t,
        Entry {
            header: false,
            current: folder.is_empty() && id == current,
            title: s["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("Untitled conversation").to_owned(),
            // Waiting for an answer counts as needing attention, not work.
            running: s["running"].as_bool().unwrap_or(false),
            background: s["background"].as_bool().unwrap_or(false),
            unread: s["unread"].as_bool().unwrap_or(false) || s["waiting"].as_bool().unwrap_or(false),
            tab: s["tab"].as_f64().map_or(-1, |t| t as i32),
            group: s["group"].as_str().unwrap_or_default().to_owned(),
            folder: folder.to_owned(),
            pinned: s["pinned"].as_bool().unwrap_or(false),
            pin_rank: s["pinRank"].as_u64().map(|r| r as usize),
            project: s["project"].as_str().unwrap_or_default().to_owned(),
            settled: s["settled"].as_bool().unwrap_or(false),
            snoozed_until: s["snoozedUntil"].as_f64().unwrap_or(0.0),
            never_settle: s["neverSettle"].as_bool().unwrap_or(false),
            collapsible: false,
            collapsed: false,
            drop: String::new(),
            color: String::new(),
            icon: String::new(),
            tint: false,
            pr: s["pr"].as_bool().unwrap_or(false),
            prs: 0,
            watched: s["watched"].as_bool().unwrap_or(false),
            image: String::new(),
            archived: false,
            missing: String::new(),
            id,
        },
    ))
}

/// The list as shown: archived conversations left out, **Pinned** first,
/// then by the plugin's grouping, then **Snoozed** and
/// **Settled** (the shown conversation never is):
/// - `date` (this folder's, as before): "Today", "Yesterday", "Previous
///   7 Days", "Previous 30 Days", then one heading per month;
/// - `status` (every project's): Running, Needs Attention, Waiting on
///   Background Work, Open, Done;
/// - `project`: one heading per project, this window's first;
/// - `group` (this folder's): one heading per chat group, then Ungrouped.
///
/// Newest first under each heading. `now` in seconds since 1970.
pub fn entries(value: &Value, now: f64) -> Vec<Entry> {
    let current = value["current"].as_str().unwrap_or_default();
    let mode = grouping(value);
    let mut sessions: Vec<(f64, Entry)> =
        value["sessions"].as_array().into_iter().flatten().filter(|s| s["archived"].as_bool() != Some(true)).filter_map(|s| conversation(s, current, "")).collect();
    // The other projects' only when the grouping spans projects (and their
    // pins always).
    for s in value["others"].as_array().into_iter().flatten() {
        let folder = s["folder"].as_str().unwrap_or_default();
        // Under "group", another project's grouped ones join their group's
        // heading: groups span projects.
        let shown = |e: &Entry| match mode.as_str() {
            "date" => e.pinned,
            "group" => e.pinned || !e.group.is_empty(),
            _ => true,
        };
        if let Some(row) = conversation(s, current, folder).filter(|(_, e)| shown(e)) {
            sessions.push(row);
        }
    }
    sessions.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<Entry> = Vec::new();
    let is_away = |e: &Entry| !e.current && (e.snoozed(now) || e.settled);
    let (away, sessions): (Vec<_>, Vec<_>) = sessions.into_iter().partition(|(_, e)| is_away(e));
    let (snoozed, settled): (Vec<_>, Vec<_>) = away.into_iter().map(|(_, e)| e).partition(|e| e.snoozed(now));
    let (mut pinned, rest): (Vec<_>, Vec<_>) = sessions.into_iter().partition(|(_, e)| e.pinned);
    // Placed by hand first, in their order; the rest newest first (stable).
    pinned.sort_by_key(|(_, e)| e.pin_rank.unwrap_or(usize::MAX));
    let mut under = |title: String, drop: String, list: Vec<Entry>| {
        if !list.is_empty() {
            // The most urgent of its rows shows on the heading.
            let running = list.iter().any(|e| e.running);
            let unread = !running && list.iter().any(|e| e.unread);
            let prs = list.iter().filter(|e| e.pr).count();
            out.push(Entry { drop: drop.clone(), running, unread, prs, ..heading(&title) });
            out.extend(list.into_iter().map(|e| Entry { drop: drop.clone(), ..e }));
        }
    };
    under("Pinned".into(), "pin".into(), pinned.into_iter().map(|(_, e)| e).collect());
    match mode.as_str() {
        "status" => {
            let mut sections: [Vec<Entry>; 5] = Default::default();
            for (_, e) in rest {
                let n = if e.running { 0 } else if e.unread { 1 } else if e.background { 2 } else if e.tab >= 0 || e.current { 3 } else { 4 };
                sections[n].push(e);
            }
            for (title, list) in ["Running", "Needs Attention", "Waiting on Background Work", "Open", "Done"].into_iter().zip(sections) {
                under(title.to_owned(), String::new(), list);
            }
        }
        "project" => {
            // Pinned projects first, then this window's, then the others as
            // listed; an archived one's rows are left out.
            let here = rest.iter().find(|(_, e)| e.folder.is_empty()).map(|(_, e)| e.project.clone()).unwrap_or_default();
            let names = projects(value);
            let pinned = |p: &String| project_info(value, p).is_some_and(|i| i["pinned"].as_bool() == Some(true));
            let mut order: Vec<String> = names.iter().filter(|p| pinned(p)).cloned().collect();
            order.push(here);
            order.extend(names);
            let mut seen = std::collections::HashSet::new();
            order.retain(|p| !p.is_empty() && seen.insert(p.clone()));
            let archived: Vec<String> = value["projects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["archived"].as_bool() == Some(true))
                .filter_map(|p| p["name"].as_str().map(str::to_owned))
                .collect();
            let mut rest: Vec<_> = rest.into_iter().filter(|(_, e)| e.current || !archived.contains(&e.project)).collect();
            for p in order {
                let (mine, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(_, e)| e.project == p);
                rest = others;
                under(p.clone(), format!("project:{p}"), mine.into_iter().map(|(_, e)| e).collect());
            }
            under("Other".into(), String::new(), rest.into_iter().map(|(_, e)| e).collect());
            // Each archived one, without its rows: its menu brings it back.
            for p in archived {
                out.push(Entry { drop: format!("project:{p}"), archived: true, ..heading(&format!("{p} (archived)")) });
            }
        }
        "group" => {
            // The groups as listed, then any a row names that isn't.
            let mut order = groups(value);
            for (_, e) in &rest {
                if !e.group.is_empty() && !order.contains(&e.group) {
                    order.push(e.group.clone());
                }
            }
            let mut rest = rest;
            for g in order {
                let (mine, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(_, e)| e.group == g);
                rest = others;
                under(g.clone(), format!("group:{g}"), mine.into_iter().map(|(_, e)| e).collect());
            }
            under("Ungrouped".into(), "ungroup".into(), rest.into_iter().map(|(_, e)| e).collect());
        }
        _ => {
            let today = (now / 86400.0).floor();
            let mut last = String::new();
            for (t, e) in rest {
                let days = today - (t / 86400.0).floor();
                let h = match days {
                    d if d <= 0.0 => "Today".to_owned(),
                    d if d <= 1.0 => "Yesterday".to_owned(),
                    d if d <= 7.0 => "Previous 7 Days".to_owned(),
                    d if d <= 30.0 => "Previous 30 Days".to_owned(),
                    _ => month_heading(t),
                };
                if h != last {
                    out.push(heading(&h));
                    last = h;
                }
                out.push(e);
            }
        }
    }
    if !snoozed.is_empty() {
        let mut snoozed = snoozed;
        // The soonest to wake first.
        snoozed.sort_by(|a, b| a.snoozed_until.total_cmp(&b.snoozed_until));
        out.push(heading("Snoozed"));
        out.extend(snoozed);
    }
    if !settled.is_empty() {
        out.push(Entry { collapsible: true, drop: "settle".into(), ..heading("Settled") });
        out.extend(settled.into_iter().map(|e| Entry { drop: "settle".into(), ..e }));
    }
    // A project heading's pin, icon or favicon, and a missing folder.
    for e in out.iter_mut().filter(|e| e.header) {
        let Some(name) = e.drop.strip_prefix("project:") else { continue };
        if let Some(p) = project_info(value, name) {
            e.project = name.to_owned();
            e.pinned = p["pinned"].as_bool().unwrap_or(false);
            e.icon = p["icon"].as_str().unwrap_or_default().to_owned();
            e.image = p["favicon"].as_str().unwrap_or_default().to_owned();
            e.missing = p["missing"][0].as_str().unwrap_or_default().to_owned();
            if !e.missing.is_empty() {
                e.title = format!("{} — folder missing", e.title);
            }
        }
    }
    // A group's color on its heading and rows.
    for e in &mut out {
        if let Some(name) = e.drop.strip_prefix("group:") {
            if let Some(g) = value["groups"].as_array().into_iter().flatten().find(|g| g["name"].as_str() == Some(name)) {
                e.color = g["color"].as_str().unwrap_or_default().to_owned();
                e.icon = g["icon"].as_str().unwrap_or_default().to_owned();
                e.tint = g["tint"].as_bool().unwrap_or(false) && !e.color.is_empty();
            }
        }
    }
    out
}

/// The conversations used last, most recent first: `current`
/// moved to the front, at most 20 kept.
pub fn used(recent: &mut Vec<String>, current: &str) {
    if current.is_empty() || recent.first().is_some_and(|r| r == current) {
        return;
    }
    recent.retain(|r| r != current);
    recent.insert(0, current.to_owned());
    recent.truncate(20);
}

/// Where ⌃Tab goes: `depth` steps back in `recent` (as it was when the
/// presses began), skipping conversations no longer listed in `value`.
pub fn recent_target(recent: &[String], value: &Value, depth: usize) -> Option<String> {
    let listed = |id: &str| value["sessions"].as_array().into_iter().flatten().any(|s| s["id"].as_str() == Some(id) && s["archived"].as_bool() != Some(true));
    let alive: Vec<&String> = recent.iter().filter(|id| listed(id)).collect();
    if alive.len() < 2 {
        return None;
    }
    Some(alive[depth % alive.len()].clone())
}

/// One step of a drop: values to set, then a Makelar Code action.
#[derive(Clone, Debug, PartialEq)]
pub struct DropStep {
    pub values: Vec<(&'static str, String)>,
    pub action: String,
}

impl DropStep {
    fn action(action: String) -> Self {
        DropStep { values: Vec::new(), action }
    }
}

/// What dropping the conversations `moving` (ids) onto `list[onto]`
/// does, or None when it does nothing (the drop is refused):
/// - on the pins: pinned there, in the order dropped (above the row when
///   dragged up, below when dragged down; first on the heading);
/// - on a group, Ungrouped, a project or Settled (heading or row): moved
///   there, and unpinned so they show there;
/// - elsewhere: pinned ones are unpinned.
///
/// Chat groups are this folder's: another project's conversation can't
/// join one.
pub fn plan_drop(list: &[Entry], moving: &[String], onto: usize) -> Option<Vec<DropStep>> {
    let target = list.get(onto)?;
    let rows: Vec<(usize, &Entry)> = list.iter().enumerate().filter(|(_, e)| !e.header && moving.contains(&e.id)).collect();
    if rows.is_empty() || (!target.header && moving.contains(&target.id)) {
        return None;
    }
    let mut steps = Vec::new();
    if target.drop == "pin" {
        let pins: Vec<String> = list.iter().filter(|e| !e.header && e.drop == "pin").map(|e| e.id.clone()).collect();
        let mut order: Vec<String> = pins.iter().filter(|id| !moving.contains(id)).cloned().collect();
        let at = if target.header {
            0
        } else {
            let at = order.iter().position(|id| *id == target.id)?;
            if rows[0].0 < onto { at + 1 } else { at }
        };
        for (n, (_, e)) in rows.iter().enumerate() {
            order.insert(at + n, e.id.clone());
        }
        if order == pins {
            return None;
        }
        steps.push(DropStep { values: vec![("pins_shown", order.join("\n"))], action: "pin_order:drag".into() });
        return Some(steps);
    }
    for (_, e) in rows {
        let step = match target.drop.as_str() {
            d if d.starts_with("group:") => {
                let g = &d["group:".len()..];
                (e.folder.is_empty() && e.group != g).then(|| DropStep::action(format!("group_set:{}:{g}", e.id)))
            }
            "ungroup" => (e.folder.is_empty() && !e.group.is_empty()).then(|| DropStep::action(format!("group_clear:{}", e.id))),
            d if d.starts_with("project:") => {
                let p = &d["project:".len()..];
                (e.project != p).then(|| DropStep { values: vec![("project_from", e.folder.clone())], action: format!("project_move:{}:{p}", e.id) })
            }
            "settle" => (!e.settled && !e.running).then(|| DropStep::action(format!("settle:{}", e.id))),
            _ => None,
        };
        // Out of the pins, to show where it went (or just unpinned).
        let unpin = e.drop == "pin" && (step.is_some() || target.drop.is_empty());
        steps.extend(step);
        if unpin {
            steps.push(DropStep::action(format!("pin:{}", e.id)));
        }
    }
    (!steps.is_empty()).then_some(steps)
}

/// The Settled section folded (unless `open`): its heading counts its
/// rows instead. While searching it stays open: settled ones are found.
pub fn fold_settled(list: Vec<Entry>, open: bool) -> Vec<Entry> {
    let Some(at) = list.iter().position(|e| e.header && e.collapsible) else { return list };
    let end = list[at + 1..].iter().position(|e| e.header).map_or(list.len(), |n| at + 1 + n);
    let count = end - at - 1;
    let mut out = list;
    out[at].title = format!("Settled · {count}");
    out[at].collapsed = !open;
    if !open {
        out.drain(at + 1..end);
    }
    out
}

/// When the next snoozed conversation wakes (seconds since 1970), to
/// list it again then.
pub fn next_wake(value: &Value, now: f64) -> Option<f64> {
    ["sessions", "others"]
        .iter()
        .flat_map(|k| value[*k].as_array().into_iter().flatten())
        .filter_map(|s| s["snoozedUntil"].as_f64())
        .filter(|t| *t > now)
        .min_by(f64::total_cmp)
}

pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// "November 2026" for seconds since 1970 (UTC; a heading needs no more).
fn month_heading(t: f64) -> String {
    // Days to civil date (Howard Hinnant's algorithm).
    let z = (t / 86400.0).floor() as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    format!("{} {y}", MONTHS[(m - 1) as usize])
}

/// One row of Vibe's inspector (the panel right of the chat): a section
/// heading, an item, a meter or a note. As the macOS app's `VibeInspector`,
/// read from Makelar Code's `_changes`, `_tasks`, `_plan` and `_context`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InspectorRow {
    /// 0 heading, 1 item, 2 meter (`percent`), 3 note (wraps), 4 diff line.
    pub kind: i32,
    pub title: String,
    pub detail: String,
    /// A short tag at the right ("+3 −1", "M", "running").
    pub badge: String,
    /// The tag's tone: 0 plain, 1 green, 2 red, 3 accent.
    pub tone: i32,
    /// A mark at the left: 0 none, 1 done, 2 now (or running), 3 to do, 4 failed.
    pub mark: i32,
    pub percent: f32,
    /// What a click does (a plugin action, or the host's "open-editor:<path>").
    pub action: String,
    /// The row picked (the file whose diff shows).
    pub selected: bool,
}

fn row(kind: i32, title: impl Into<String>) -> InspectorRow {
    InspectorRow { kind, title: title.into(), ..Default::default() }
}

/// The rows of inspector tab `tab` (0 Changes, 1 Tasks, 2 Plan, 3 Context).
pub fn inspector(values: &serde_json::Map<String, Value>, tab: i32) -> Vec<InspectorRow> {
    let empty = Value::Null;
    let get = |k: &str| values.get(k).unwrap_or(&empty);
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let mut out = Vec::new();
    match tab {
        0 => {
            let preview = get("_changes_diff");
            let shown = (text(&preview["source"]), text(&preview["path"]));
            let file = |f: &Value, source: &str| {
                let rel = f["relative"].as_str().or(f["path"].as_str()).unwrap_or_default();
                let (folder, name) = rel.rsplit_once(['/', '\\']).map_or(("", rel), |(d, n)| (d, n));
                let (added, removed) = (f["added"].as_i64().unwrap_or(0), f["removed"].as_i64().unwrap_or(0));
                let status = text(&f["status"]);
                let path = text(&f["path"]);
                InspectorRow {
                    kind: 1,
                    title: name.to_owned(),
                    detail: folder.to_owned(),
                    badge: format!("+{added} −{removed}"),
                    tone: match status.as_str() { "A" => 1, "D" => 2, _ => 0 },
                    mark: 0,
                    // A click shows its diff below the list (as the macOS app).
                    action: format!("{}:{path}", if source == "git" { "git_diff" } else { "changes_diff" }),
                    selected: shown.0 == source && shown.1 == path,
                    ..Default::default()
                }
            };
            let c = get("_changes");
            out.push(row(0, "This Chat"));
            let mine = c["files"].as_array().cloned().unwrap_or_default();
            if mine.is_empty() {
                out.push(row(3, "Files the agent edits in this chat show up here."));
            }
            out.extend(mine.iter().map(|f| file(f, "chat")));
            for repo in c["repos"].as_array().into_iter().flatten() {
                let files = repo["files"].as_array().cloned().unwrap_or_default();
                let mut head = row(0, "Uncommitted");
                head.detail = [text(&repo["name"]), text(&repo["branch"])].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
                head.badge = files.len().to_string();
                out.push(head);
                if files.is_empty() {
                    out.push(row(3, "Nothing uncommitted."));
                }
                out.extend(files.iter().map(|f| file(f, "git")));
            }
        }
        1 => {
            let t = get("_tasks");
            let items = t["items"].as_array().cloned().unwrap_or_default();
            let agents = t["subagents"].as_array().cloned().unwrap_or_default();
            if items.is_empty() && agents.is_empty() {
                out.push(row(3, "Commands and subagents the agent runs in the background show up here."));
            }
            if !items.is_empty() {
                out.push(row(0, "Background"));
            }
            for it in &items {
                let running = it["running"].as_bool().unwrap_or(false);
                out.push(InspectorRow {
                    kind: 1,
                    title: text(&it["title"]),
                    detail: text(&it["kind"]),
                    badge: text(&it["status"]),
                    mark: if running { 2 } else { 1 },
                    ..Default::default()
                });
            }
            if !agents.is_empty() {
                out.push(row(0, "Subagents"));
            }
            for a in &agents {
                let status = text(&a["status"]);
                let steps = a["steps"].as_i64().unwrap_or(0);
                out.push(InspectorRow {
                    kind: 1,
                    title: text(&a["name"]),
                    detail: [text(&a["description"]), text(&a["model"]), if steps > 0 { format!("{steps} steps") } else { String::new() }]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                    badge: status.clone(),
                    mark: match status.as_str() { "running" => 2, "failed" => 4, _ => 1 },
                    tone: if status == "failed" { 2 } else { 0 },
                    ..Default::default()
                });
            }
        }
        2 => {
            let p = get("_plan");
            if let Some(plan) = p["plan"].as_object() {
                let mut head = row(0, "Plan");
                head.badge = plan.get("state").and_then(Value::as_str).unwrap_or_default().to_owned();
                head.tone = match head.badge.as_str() { "approved" => 1, "rejected" => 2, _ => 3 };
                out.push(head);
                out.push(row(3, plan.get("text").and_then(Value::as_str).unwrap_or_default()));
            }
            let todos = p["todos"].as_array().cloned().unwrap_or_default();
            if !todos.is_empty() {
                let done = todos.iter().filter(|t| t["status"] == "done").count();
                let mut head = row(0, "To-dos");
                head.badge = format!("{done}/{}", todos.len());
                out.push(head);
            }
            for t in &todos {
                let status = text(&t["status"]);
                let title = if status == "now" { t["active"].as_str().filter(|a| !a.is_empty()).map(str::to_owned).unwrap_or_else(|| text(&t["text"])) } else { text(&t["text"]) };
                out.push(InspectorRow { kind: 1, title, mark: match status.as_str() { "done" => 1, "now" => 2, _ => 3 }, ..Default::default() });
            }
            if out.is_empty() {
                out.push(row(3, "The agent's plan and to-do list for this chat show up here."));
            }
        }
        _ => {
            let c = get("_context");
            let details = thread_details(&c["thread"]);
            if !details.is_empty() {
                out.push(row(0, "This Thread"));
                out.extend(details);
                out.push(row(0, "Context Window"));
            }
            let used = c["used"].as_f64().unwrap_or(0.0);
            let window = c["window"].as_f64().unwrap_or(0.0);
            let k = |n: f64| if n >= 1000.0 { format!("{:.0}k", n / 1000.0) } else { format!("{n:.0}") };
            if window > 0.0 {
                out.push(InspectorRow {
                    kind: 2,
                    title: format!("{} of {}", k(used), k(window)),
                    badge: format!("{:.0}%", used / window * 100.0),
                    tone: if c["full"].as_bool().unwrap_or(false) { 2 } else { 0 },
                    percent: (used / window).clamp(0.0, 1.0) as f32,
                    ..Default::default()
                });
            } else {
                out.push(row(3, "How much of the context window this chat uses shows up after its first reply."));
            }
            let cats = c["categories"].as_array().cloned().unwrap_or_default();
            if !cats.is_empty() {
                out.push(row(0, "What's Using It"));
            }
            for cat in &cats {
                let n = cat["tokens"].as_f64().unwrap_or(0.0);
                out.push(InspectorRow { kind: 1, title: text(&cat["name"]), badge: k(n), detail: text(&cat["kind"]), ..Default::default() });
            }
            let att = c["attachments"].as_array().cloned().unwrap_or_default();
            if !att.is_empty() {
                out.push(row(0, "With the Next Message"));
            }
            for a in &att {
                out.push(InspectorRow { kind: 1, title: text(&a["label"]), detail: text(&a["kind"]), ..Default::default() });
            }
            let artifacts = c["artifacts"].as_array().cloned().unwrap_or_default();
            if !artifacts.is_empty() {
                out.push(row(0, "Artifacts"));
                for a in &artifacts {
                    let id = text(&a["id"]);
                    let title = text(&a["title"]);
                    let ver = a["version"].as_u64().unwrap_or(1);
                    let kind = text(&a["kind"]);
                    out.push(InspectorRow {
                        kind: 1,
                        title: format!("{title} (v{ver})"),
                        detail: format!("{kind} · Preview"),
                        action: format!("artifact_preview:{id}"),
                        ..Default::default()
                    });
                    if ver > 1 {
                        out.push(InspectorRow {
                            kind: 2,
                            title: format!("Diff v{} → v{ver}", ver - 1),
                            detail: title.clone(),
                            action: format!("artifact_diff:{id}"),
                            ..Default::default()
                        });
                    }
                    out.push(InspectorRow {
                        kind: 2,
                        title: "Open Interactive".into(),
                        detail: format!("{kind} · browser"),
                        action: format!("artifact_open_interactive:{id}"),
                        ..Default::default()
                    });
                }
            }
            let mcp = c["mcp"].as_array().cloned().unwrap_or_default();
            if !mcp.is_empty() {
                out.push(row(0, "MCP Servers"));
            }
            for m in &mcp {
                let connected = m["status"] == "connected";
                let tools = m["tools"].as_i64().unwrap_or(0);
                out.push(InspectorRow {
                    kind: 1,
                    title: text(&m["name"]),
                    detail: m["error"].as_str().map(str::to_owned).unwrap_or_else(|| if tools > 0 { format!("{tools} tools") } else { text(&m["status"]) }),
                    mark: if connected { 1 } else { 4 },
                    tone: if connected { 0 } else { 2 },
                    ..Default::default()
                });
            }
        }
    }
    out
}

/// Files in a thread's working folder (its worktree or workspace root), for
/// the Inspector's Files tab (popped-out thread with its
/// own files, diff and terminal). Clicking a file opens it in the editor.
pub fn inspector_files(root: &std::path::Path) -> Vec<InspectorRow> {
    const SKIP: &[&str] = &[".git", "target", "node_modules", ".DS_Store", ".next", "dist", "build"];
    const MAX_FILES: usize = 250;
    const MAX_DEPTH: usize = 3;

    let mut out = Vec::new();
    let folder_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("Files");
    let mut head = row(0, folder_name);
    head.detail = root.to_string_lossy().into_owned();
    out.push(head);

    fn walk(
        base: &std::path::Path,
        dir: &std::path::Path,
        depth: usize,
        out: &mut Vec<InspectorRow>,
        count: &mut usize,
    ) {
        if depth > MAX_DEPTH || *count >= MAX_FILES {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by(|a, b| {
            let ad = a.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let bd = b.file_type().map(|t| t.is_dir()).unwrap_or(false);
            bd.cmp(&ad).then_with(|| a.file_name().cmp(&b.file_name()))
        });
        for entry in entries {
            if *count >= MAX_FILES {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                walk(base, &path, depth + 1, out, count);
            } else {
                let rel_dir = path
                    .parent()
                    .and_then(|p| p.strip_prefix(base).ok())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push(InspectorRow {
                    kind: 1,
                    title: name,
                    detail: rel_dir,
                    action: format!("open-editor:{}", path.display()),
                    ..Default::default()
                });
                *count += 1;
            }
        }
    }

    let mut count = 0;
    walk(root, root, 0, &mut out, &mut count);
    if count == 0 {
        out.push(row(3, "No files found in this folder."));
    } else if count >= MAX_FILES {
        out.push(row(3, format!("Showing first {MAX_FILES} files. Switch to Editor (</>) for the full tree.")));
    }
    out
}

/// The thread details card atop the Context tab, from
/// `_context.thread`: where it works, its Pull Request, the dev servers
/// running (each with Stop), the plan's limit.
fn thread_details(t: &Value) -> Vec<InspectorRow> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let mut out = Vec::new();
    let branch = text(&t["branch"]);
    match t["worktree"].as_str() {
        Some(wt) => out.push(InspectorRow { kind: 1, title: wt.to_owned(), detail: "Worktree".into(), badge: branch, ..Default::default() }),
        None if !branch.is_empty() => out.push(InspectorRow { kind: 1, title: branch, detail: "Branch".into(), ..Default::default() }),
        None => {}
    }
    if t["pr"].is_object() {
        let pr = &t["pr"];
        let state = text(&pr["state"]);
        let checks = text(&pr["checks"]);
        out.push(InspectorRow {
            kind: 1,
            title: format!("#{} {}", pr["number"].as_u64().unwrap_or(0), text(&pr["title"])),
            detail: ["Pull Request".to_owned(), if checks.is_empty() { String::new() } else { format!("CI {checks}") }]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            tone: match state.as_str() { "OPEN" => 1, "CLOSED" => 2, _ => 3 },
            badge: state.to_lowercase(),
            action: format!("open-url:{}", text(&pr["url"])),
            ..Default::default()
        });
    } else if t["checkPr"].as_bool().unwrap_or(false) {
        out.push(InspectorRow { kind: 1, title: "Check Pull Request".into(), detail: "Its status and CI, with gh".into(), action: "worktree_pr_status".into(), ..Default::default() });
    }
    // Linked issues and PRs: each opens in the browser.
    for l in t["links"].as_array().into_iter().flatten() {
        let kind = if l["kind"] == "pr" { "Pull Request" } else { "Issue" };
        let provider = match l["provider"].as_str().unwrap_or_default() {
            "github" => "GitHub",
            "gitlab" => "GitLab",
            "linear" => "Linear",
            "jira" => "Jira",
            _ => "",
        };
        let (key, title) = (text(&l["key"]), text(&l["title"]));
        out.push(InspectorRow {
            kind: 1,
            title: [key, title].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "),
            detail: [kind, provider].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
            badge: "linked".into(),
            action: format!("open-url:{}", text(&l["url"])),
            ..Default::default()
        });
    }
    for srv in t["servers"].as_array().into_iter().flatten() {
        let (name, url) = (text(&srv["name"]), text(&srv["url"]));
        out.push(InspectorRow {
            kind: 1,
            title: name.clone(),
            detail: if url.is_empty() { "Dev server".into() } else { url.clone() },
            badge: "running".into(),
            tone: 1,
            mark: 2,
            action: if url.is_empty() { String::new() } else { format!("open-url:{url}") },
            ..Default::default()
        });
        out.push(InspectorRow { kind: 1, title: format!("Stop {name}"), tone: 2, action: text(&srv["stop"]), ..Default::default() });
    }
    if let Some(percent) = t["usage"]["percent"].as_f64() {
        out.push(InspectorRow {
            kind: 2,
            title: t["usage"]["label"].as_str().unwrap_or("Usage limit").to_owned(),
            badge: format!("{percent:.0}%"),
            tone: if percent >= 90.0 { 2 } else { 0 },
            percent: (percent / 100.0).clamp(0.0, 1.0) as f32,
            ..Default::default()
        });
    }
    out
}

/// What Vibe's title menu needs, from Makelar Code's `_toolbar`.
#[derive(Default, Debug, PartialEq)]
pub struct Toolbar {
    pub title: String,
    pub session: String,
    pub running: bool,
    pub focus_view: bool,
    /// Transcript detail outside Focus View: 0 normal, 1 verbose, 2 hide
    /// successful steps.
    pub transcript: i32,
    pub remote: bool,
    pub remote_available: bool,
    pub reopen_tab: bool,
    /// A fork's original chat, for Merge Back.
    pub merge_back: String,
    pub group: String,
    pub groups: Vec<String>,
    /// The worktree the chat works in ("" = the folder itself).
    pub worktree: String,
    pub worktree_branch: String,
    /// Its folder (Open Folder in).
    pub worktree_dir: String,
    /// A push is running.
    pub pushing: bool,
    /// The plugin's actions this chat allows ("fork", "export", …).
    pub actions: Vec<String>,
    /// The project's actions (`run_script:<n>`), by name.
    pub scripts: Vec<String>,
    /// Which action ⌘⌥1…9 runs (-1 none).
    pub script_keys: Vec<i32>,
    /// What the chat changed: files, lines added and removed.
    pub files: i32,
    pub added: i32,
    pub removed: i32,
}

pub fn toolbar(v: &Value) -> Toolbar {
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
    let b = |k: &str| v[k].as_bool().unwrap_or(false);
    let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_owned)).collect();
    Toolbar {
        title: v["title"].as_str().filter(|t| !t.is_empty()).unwrap_or("New chat").to_owned(),
        session: s("session"),
        running: b("running"),
        focus_view: b("focusView"),
        transcript: v["transcript"].as_i64().unwrap_or(0) as i32,
        remote: b("remote"),
        remote_available: b("remoteAvailable"),
        reopen_tab: b("reopenTab"),
        merge_back: s("mergeBack"),
        group: s("group"),
        groups: list("groups"),
        worktree: v["worktree"]["name"].as_str().unwrap_or_default().to_owned(),
        worktree_branch: v["worktree"]["branch"].as_str().unwrap_or_default().to_owned(),
        worktree_dir: v["worktree"]["dir"].as_str().unwrap_or_default().to_owned(),
        pushing: b("pushing"),
        actions: list("actions"),
        scripts: list("scripts"),
        script_keys: v["scriptKeys"].as_array().into_iter().flatten().map(|k| k.as_i64().unwrap_or(-1) as i32).collect(),
        files: v["files"].as_i64().unwrap_or(0) as i32,
        added: v["added"].as_i64().unwrap_or(0) as i32,
        removed: v["removed"].as_i64().unwrap_or(0) as i32,
    }
}

/// The commit box under Changes: the first repository with something
/// uncommitted (root, name, the drafted message, busy, last error).
pub struct CommitBox {
    pub root: String,
    pub title: String,
    pub draft: String,
    pub busy: bool,
    pub error: String,
}

pub fn commit_box(values: &serde_json::Map<String, Value>) -> Option<CommitBox> {
    let repos = values.get("_changes")?["repos"].as_array()?.clone();
    let git = repos.iter().find(|r| r["files"].as_array().is_some_and(|f| !f.is_empty()))?;
    let s = |k: &str| git[k].as_str().unwrap_or_default().to_owned();
    Some(CommitBox {
        root: s("root"),
        title: [s("name"), s("branch")].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · "),
        draft: s("draft"),
        busy: git["busy"].as_bool().unwrap_or(false),
        error: s("error"),
    })
}

/// The diff preview box under Changes (as the macOS app's): the file
/// picked, and its lines; a hunk is headed "Line N". None: nothing picked.
pub struct Preview {
    pub path: String,
    /// 0 hunk heading, 1 context, 2 added, 3 removed.
    pub lines: Vec<(i32, String)>,
    pub truncated: bool,
}

pub fn preview(values: &serde_json::Map<String, Value>) -> Option<Preview> {
    let p = values.get("_changes_diff")?;
    let path = p["path"].as_str().filter(|s| !s.is_empty())?.to_owned();
    let lines = p["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let text = l["text"].as_str().unwrap_or_default();
            match l["kind"].as_str().unwrap_or(" ") {
                // "@@ -200,6 +200,9 @@" reads as "Line 200".
                "@" => (0, text.split('+').nth(1).and_then(|n| n.split([',', ' ']).next()).map_or_else(|| text.to_owned(), |n| format!("Line {n}"))),
                "+" => (2, text.to_owned()),
                "-" => (3, text.to_owned()),
                _ => (1, text.to_owned()),
            }
        })
        .collect();
    Some(Preview { path, lines, truncated: p["truncated"].as_bool().unwrap_or(false) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inspector_files_lists_the_threads_folder_skipping_build_output() {
        let dir = std::env::temp_dir().join(format!("korupsi-inspector-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("README.md"), "").unwrap();
        std::fs::write(dir.join("src/main.rs"), "").unwrap();
        std::fs::write(dir.join("target/out.o"), "").unwrap();
        let rows = inspector_files(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        // The folder's heading, then folders first: src/main.rs, README.md.
        assert_eq!(rows[0].kind, 0);
        let files: Vec<(&str, &str)> = rows[1..].iter().map(|r| (r.title.as_str(), r.detail.as_str())).collect();
        assert_eq!(files, [("main.rs", "src"), ("README.md", "")]);
        assert!(rows[1].action.starts_with("open-editor:"));
    }

    #[test]
    fn inspector_tabs_read_the_plugins_values() {
        let values: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "_changes": {"files": [{"path": "/w/src/a.rs", "relative": "src/a.rs", "status": "M", "added": 3, "removed": 1}],
                         "repos": [{"name": "w", "branch": "main", "files": []}]},
            "_tasks": {"items": [{"title": "npm test", "kind": "bash", "status": "running", "running": true}], "subagents": []},
            "_plan": {"plan": null, "todos": [{"text": "Write it", "active": "Writing it", "status": "now"}, {"text": "Test", "status": "done"}]},
            "_context": {"used": 50000, "window": 200000, "categories": [{"name": "Messages", "tokens": 30000, "kind": "used"}], "mcp": [{"name": "git", "status": "failed", "tools": 0}]},
        })).unwrap();
        let changes = inspector(&values, 0);
        assert_eq!((changes[1].title.as_str(), changes[1].detail.as_str(), changes[1].badge.as_str()), ("a.rs", "src", "+3 −1"));
        assert_eq!((changes[2].title.as_str(), changes[2].detail.as_str()), ("Uncommitted", "w · main"));
        assert_eq!(inspector(&values, 1)[1].mark, 2);
        let plan = inspector(&values, 2);
        assert_eq!((plan[0].badge.as_str(), plan[1].title.as_str(), plan[2].mark), ("1/2", "Writing it", 1));
        let ctx = inspector(&values, 3);
        assert_eq!((ctx[0].kind, ctx[0].badge.as_str(), ctx[0].percent), (2, "25%", 0.25));
        assert_eq!(ctx.last().unwrap().mark, 4);
        assert_eq!(inspector(&serde_json::Map::new(), 0)[1].kind, 3, "an empty list says what goes there");
    }

    #[test]
    fn preview_heads_each_hunk_with_its_line() {
        let values: serde_json::Map<String, Value> = serde_json::from_value(json!({"_changes_diff": {"path": "/w/a.rs", "source": "chat",
            "lines": [{"kind": "@", "text": "@@ -200,6 +200,9 @@"}, {"kind": " ", "text": "enum P {"}, {"kind": "+", "text": "  B,"}, {"kind": "-", "text": "  C,"}]}})).unwrap();
        let p = preview(&values).unwrap();
        assert_eq!(p.lines, [(0, "Line 200".to_owned()), (1, "enum P {".into()), (2, "  B,".into()), (3, "  C,".into())]);
        assert!(preview(&serde_json::Map::new()).is_none());
    }

    #[test]
    fn reads_the_toolbar() {
        let t = toolbar(&json!({"title": "Fix it", "session": "s1", "running": true, "reopenTab": true,
            "worktree": {"name": "login", "branch": "wt/login"}, "groups": ["Work"], "actions": ["fork", "export"]}));
        assert_eq!((t.title.as_str(), t.session.as_str(), t.running, t.reopen_tab), ("Fix it", "s1", true, true));
        assert_eq!((t.worktree.as_str(), t.worktree_branch.as_str(), t.groups.len(), t.actions.len()), ("login", "wt/login", 1, 2));
        assert_eq!(toolbar(&json!({})).title, "New chat");
    }

    #[test]
    fn pinned_first_then_status_or_project_across_projects() {
        let now = 20_000.0 * 86400.0;
        let v = json!({"current": "a", "grouping": "status", "projects": [{"name": "web"}, {"name": "api"}], "sessions": [
            {"id": "a", "title": "here", "timestamp": now - 10.0, "tab": 0, "project": "web"},
            {"id": "b", "title": "busy", "timestamp": now - 20.0, "running": true, "project": "web"},
            {"id": "c", "title": "asks", "timestamp": now - 30.0, "waiting": true, "project": "web"},
            {"id": "d", "title": "old", "timestamp": now - 40.0, "project": "web", "pinned": true},
            {"id": "e", "title": "agents", "timestamp": now - 50.0, "background": true, "tab": 1, "project": "web"},
        ], "others": [{"id": "x", "title": "there", "timestamp": now - 5.0, "folder": "/code/api", "project": "api"}]});
        let titles = |list: Vec<Entry>| list.iter().map(|e| e.title.clone()).collect::<Vec<_>>();
        assert_eq!(
            titles(entries(&v, now)),
            ["Pinned", "old", "Running", "busy", "Needs Attention", "asks", "Waiting on Background Work", "agents", "Open", "here", "Done", "there"]
        );
        let mut by_project = v.clone();
        by_project["grouping"] = json!("project");
        let list = entries(&by_project, now);
        assert_eq!(titles(list.clone()), ["Pinned", "old", "web", "here", "busy", "asks", "agents", "api", "there"]);
        assert_eq!(list.last().unwrap().folder, "/code/api");
        assert!(!list.last().unwrap().current, "another project's is never the shown one");
        let mut by_date = v.clone();
        by_date["grouping"] = json!("date");
        assert!(!titles(entries(&by_date, now)).contains(&"there".to_owned()), "dates list this folder only");
        assert_eq!(projects(&v), ["web", "api"]);
    }

    #[test]
    fn search_keeps_matches_under_their_headings() {
        let now = 20_000.0 * 86400.0 + 3600.0;
        let v = json!({"sessions": [
            {"id": "a", "title": "Fix the Parser", "timestamp": now - 60.0, "tab": 0, "group": "Work"},
            {"id": "b", "title": "Lunch ideas", "timestamp": now - 120.0},
            {"id": "c", "title": "parser tests", "timestamp": now - 3.0 * 86400.0},
        ], "groups": [{"name": "Work", "count": 1}]});
        let found = matching(entries(&v, now), "PARSER");
        let titles: Vec<&str> = found.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Today", "Fix the Parser", "Previous 7 Days", "parser tests"]);
        assert_eq!((found[1].tab, found[1].group.as_str(), found[3].tab), (0, "Work", -1));
        assert!(matching(entries(&v, now), "nothing").is_empty());
        assert_eq!(matching(entries(&v, now), " ").len(), entries(&v, now).len());
        assert_eq!(groups(&v), ["Work"]);
    }

    #[test]
    fn groups_newest_first_under_dates() {
        let day = 86400.0;
        let now = 20_000.0 * day + 3600.0;
        let v = json!({"current": "b", "sessions": [
            {"id": "a", "title": "old", "timestamp": now - 400.0 * day},
            {"id": "b", "title": "today", "timestamp": now - 60.0, "running": true},
            {"id": "c", "title": "", "timestamp": (now - day) * 1000.0},
            {"id": "d", "title": "gone", "timestamp": now, "archived": true},
        ]});
        let e = entries(&v, now);
        let shown: Vec<(bool, &str)> = e.iter().map(|e| (e.header, e.title.as_str())).collect();
        assert_eq!(
            shown,
            [(true, "Today"), (false, "today"), (true, "Yesterday"), (false, "Untitled conversation"), (true, "August 2023"), (false, "old")]
        );
        assert!(e[1].current && e[1].running);
    }

    #[test]
    fn snoozed_and_settled_go_last_and_settled_folds() {
        let now = 20_000.0 * 86400.0;
        let v = json!({"current": "c", "grouping": "status", "sessions": [
            {"id": "a", "title": "later", "timestamp": now - 10.0, "snoozedUntil": now + 3600.0},
            {"id": "b", "title": "done", "timestamp": now - 20.0, "settled": true},
            {"id": "c", "title": "shown", "timestamp": now - 30.0, "settled": true, "tab": 0},
            {"id": "d", "title": "woke", "timestamp": now - 40.0, "snoozedUntil": now - 1.0},
        ]});
        let titles = |list: &[Entry]| list.iter().map(|e| e.title.clone()).collect::<Vec<_>>();
        let list = entries(&v, now);
        assert_eq!(titles(&list), ["Open", "shown", "Done", "woke", "Snoozed", "later", "Settled", "done"]);
        assert_eq!(next_wake(&v, now), Some(now + 3600.0));
        let folded = fold_settled(list.clone(), false);
        assert_eq!(titles(&folded).last().map(String::as_str), Some("Settled · 1"));
        assert!(folded.last().unwrap().collapsed);
        assert_eq!(fold_settled(list, true).len(), 8);
        let found = fold_settled(matching(entries(&v, now), "done"), true);
        assert_eq!(titles(&found), ["Settled · 1", "done"], "settled ones are still found");
    }

    #[test]
    fn groups_head_their_conversations() {
        let now = 20_000.0 * 86400.0;
        let v = json!({"current": "", "grouping": "group", "groups": [{"name": "Auth", "count": 1, "color": "blue", "icon": "shield", "tint": true}], "sessions": [
            {"id": "a", "title": "login", "timestamp": now - 10.0, "group": "Auth", "pr": true},
            {"id": "b", "title": "misc", "timestamp": now - 20.0, "unread": true},
            {"id": "c", "title": "fresh", "timestamp": now - 30.0, "group": "Parser", "running": true},
        ], "others": [{"id": "o", "title": "elsewhere", "folder": "/x", "timestamp": now}]});
        let list = entries(&v, now);
        let shown: Vec<(&str, &str)> = list.iter().map(|e| (e.title.as_str(), e.drop.as_str())).collect();
        assert!(!list[0].running && !list[0].unread);
        assert_eq!(
            shown,
            [("Auth", "group:Auth"), ("login", "group:Auth"), ("Parser", "group:Parser"), ("fresh", "group:Parser"), ("Ungrouped", "ungroup"), ("misc", "ungroup")],
            "this folder's only; a group not yet listed still gets a heading"
        );
        let head = |t: &str| list.iter().find(|e| e.header && e.title == t).map(|e| (e.running, e.unread)).unwrap();
        assert_eq!((head("Parser"), head("Ungrouped")), ((true, false), (false, true)), "the heading shows its most urgent row");
        let styled: Vec<(&str, &str, bool)> = list.iter().filter(|e| !e.color.is_empty()).map(|e| (e.title.as_str(), e.color.as_str(), e.tint)).collect();
        assert_eq!(styled, [("Auth", "blue", true), ("login", "blue", true)], "the group's color on its heading and rows");
        assert_eq!((list[0].prs, list[2].prs), (1, 0), "a heading counts its rows with a pull request");
        assert_eq!(list[0].icon, "shield");
    }

    #[test]
    fn drops_pin_reorder_and_move() {
        let now = 20_000.0 * 86400.0;
        let v = json!({"current": "", "grouping": "group", "groups": [{"name": "Auth", "count": 1}], "sessions": [
            {"id": "p1", "title": "p1", "timestamp": now - 1.0, "pinned": true, "pinRank": 0},
            {"id": "p2", "title": "p2", "timestamp": now - 2.0, "pinned": true, "pinRank": 1},
            {"id": "p3", "title": "p3", "timestamp": now - 3.0, "pinned": true, "pinRank": 2},
            {"id": "a", "title": "a", "timestamp": now - 10.0, "group": "Auth"},
            {"id": "b", "title": "b", "timestamp": now - 20.0},
            {"id": "s", "title": "s", "timestamp": now - 30.0, "settled": true},
        ]});
        let list = entries(&v, now);
        let at = |title: &str| list.iter().position(|e| e.title == title).unwrap();
        let ids = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let pins = |steps: Vec<DropStep>| steps[0].values[0].1.clone();
        // Down onto p3: below it; up onto p1: above it.
        assert_eq!(pins(plan_drop(&list, &ids(&["p1"]), at("p3")).unwrap()), "p2\np3\np1");
        assert_eq!(pins(plan_drop(&list, &ids(&["p3"]), at("p1")).unwrap()), "p3\np1\np2");
        // An unpinned one on the Pinned heading: pinned first.
        assert_eq!(pins(plan_drop(&list, &ids(&["b"]), at("Pinned")).unwrap()), "b\np1\np2\np3");
        // Onto itself, or where it already is: nothing.
        assert_eq!(plan_drop(&list, &ids(&["p2"]), at("p2")), None);
        assert_eq!(plan_drop(&list, &ids(&["p1"]), at("Pinned")), None);
        assert_eq!(plan_drop(&list, &ids(&["a"]), at("Auth")), None);
        // Into a group (heading or row): grouped; a pin is unpinned too.
        let steps = plan_drop(&list, &ids(&["p1", "b"]), at("a")).unwrap();
        let actions: Vec<&str> = steps.iter().map(|s| s.action.as_str()).collect();
        assert_eq!(actions, ["group_set:p1:Auth", "pin:p1", "group_set:b:Auth"]);
        assert_eq!(plan_drop(&list, &ids(&["a"]), at("Ungrouped")).unwrap()[0].action, "group_clear:a");
        assert_eq!(plan_drop(&list, &ids(&["b"]), at("Settled")).unwrap()[0].action, "settle:b");
    }

    #[test]
    fn drops_onto_a_project_carry_the_folder() {
        let now = 20_000.0 * 86400.0;
        let v = json!({"current": "", "grouping": "project", "projects": [{"name": "web"}, {"name": "api"}], "sessions": [
            {"id": "w", "title": "w", "timestamp": now - 1.0, "project": "web"},
        ], "others": [{"id": "x", "title": "x", "folder": "/code/api", "timestamp": now - 2.0, "project": "api"}]});
        let list = entries(&v, now);
        let at = |title: &str| list.iter().position(|e| e.title == title).unwrap();
        let step = &plan_drop(&list, &["x".to_string()], at("web")).unwrap()[0];
        assert_eq!((step.action.as_str(), step.values[0].1.as_str()), ("project_move:x:web", "/code/api"));
        // Another project's conversation joins no chat group; on a date or
        // status heading an unpinned one goes nowhere.
        assert_eq!(plan_drop(&list, &["w".to_string()], at("w")), None);
    }

    #[test]
    fn ctrl_tab_goes_back_through_the_used_ones() {
        let mut recent = Vec::new();
        for id in ["a", "b", "c", "b"] {
            used(&mut recent, id);
        }
        assert_eq!(recent, ["b", "c", "a"]);
        let v = json!({"sessions": [{"id": "a"}, {"id": "b"}, {"id": "c", "archived": true}]});
        assert_eq!(recent_target(&recent, &v, 1).as_deref(), Some("a"), "the archived one is skipped");
        assert_eq!(recent_target(&recent, &v, 2).as_deref(), Some("b"), "round again");
        assert_eq!(recent_target(&["b".into()], &v, 1), None);
    }

    #[test]
    fn linked_items_show_in_the_thread_card() {
        let values: serde_json::Map<String, Value> = serde_json::from_value(json!({"_context": {"thread": {
            "links": [{"kind": "pr", "provider": "github", "key": "#42", "title": "Fix login", "url": "https://github.com/me/app/pull/42"}],
        }}})).unwrap();
        let rows = inspector(&values, 3);
        let link = rows.iter().find(|r| r.title == "#42 Fix login").expect("the linked PR");
        assert_eq!((link.detail.as_str(), link.action.as_str()), ("Pull Request · GitHub", "open-url:https://github.com/me/app/pull/42"));
    }

    #[test]
    fn thread_details_head_the_context_tab() {
        let values: serde_json::Map<String, Value> = serde_json::from_value(json!({"_context": {"thread": {
            "worktree": "login", "branch": "wt/login", "checkPr": true,
            "servers": [{"name": "web", "url": "http://localhost:3000", "stop": "preview_stop:web"}],
            "usage": {"label": "5-hour limit", "percent": 40.0},
        }}})).unwrap();
        let rows = inspector(&values, 3);
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(&titles[..7], ["This Thread", "login", "Check Pull Request", "web", "Stop web", "5-hour limit", "Context Window"]);
        assert_eq!((rows[3].action.as_str(), rows[4].action.as_str()), ("open-url:http://localhost:3000", "preview_stop:web"));
        assert_eq!(rows[5].percent, 0.4);
        assert_eq!(inspector(&serde_json::Map::new(), 3)[0].kind, 3, "no thread: as before");
    }

    #[test]
    fn month_names() {
        assert_eq!(month_heading(0.0), "January 1970");
        assert_eq!(month_heading(1_764_201_600.0), "November 2025");
    }
}
