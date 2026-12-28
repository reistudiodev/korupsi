//! Vibe's sheets, as the macOS app's `VibeSheets`: Makelar Code, told the
//! host draws the chrome, publishes what they show (`_sheet` for the open
//! one: All Conversations, Plan & Usage, the Agent Map, Send Feedback;
//! `_rewind` while a rewind is on offer) and takes back the actions its own
//! screens use. One sheet frame draws them all: tabs, a radio choice, rows,
//! a text box, a checkbox, a note and the footer's buttons.
//!
//! Row and button actions: `plugin:<a>` sends `a`, `plugin-close:<a>` sends
//! it and closes the sheet; `host:<x>` is handled by the app.

use serde_json::Value;

/// The sheets a menu opens, by the plugin's name for them.
pub const KINDS: &[&str] = &["history", "usage", "agents", "feedback"];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// 0 heading, 1 item, 2 meter (`percent`), 3 note (wraps).
    pub kind: i32,
    pub title: String,
    pub detail: String,
    pub badge: String,
    /// The badge's tone: 0 plain, 1 green, 2 red, 3 accent.
    pub tone: i32,
    /// At the left: 0 none, 1 done, 2 running, 3 unread dot, 4 failed,
    /// 5 removed (trash), 6 put back.
    pub mark: i32,
    pub percent: f32,
    pub action: String,
    pub selected: bool,
    /// Up to two small buttons at the right: (label, action).
    pub buttons: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Button {
    pub label: String,
    pub action: String,
    pub primary: bool,
    pub destructive: bool,
    pub enabled: bool,
    /// Enabled only with text in the box.
    pub needs_text: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    /// "" when none is shown.
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub tabs: Vec<String>,
    pub tab: usize,
    /// A radio choice: (title, detail).
    pub choices: Vec<(String, String)>,
    pub choice: usize,
    pub rows: Vec<Row>,
    pub field: bool,
    pub field_label: String,
    pub search: bool,
    pub toggle_label: String,
    pub note: String,
    pub note_warn: bool,
    /// Something is on its way (a spinner by the note).
    pub note_busy: bool,
    pub buttons: Vec<Button>,
    /// Wide sheets list things; narrow ones ask something.
    pub wide: bool,
}

/// What the app keeps about the open sheet (the plugin knows the rest).
#[derive(Clone, Debug, Default)]
pub struct Ui {
    pub kind: Option<String>,
    pub history_tab: usize,
    pub history_query: String,
    pub rewind_choice: usize,
    pub agent: Option<String>,
    /// Feedback sent, waiting for Claude Code's answer.
    pub sending: bool,
}

pub const HISTORY_TABS: [&str; 4] = ["All", "Unread", "Archived", "Cloud"];
pub const HISTORY_CLOUD: usize = 3;

/// The sheet to show: a rewind on offer comes first, else the open one.
pub fn build(ui: &Ui, values: &serde_json::Map<String, Value>) -> Sheet {
    let get = |k: &str| values.get(k).cloned().unwrap_or(Value::Null);
    let rewind = get("_rewind");
    if !rewind.is_null() {
        return rewind_sheet(&rewind, ui.rewind_choice);
    }
    let Some(kind) = ui.kind.as_deref() else { return Sheet::default() };
    let sheet = get("_sheet");
    let data = if sheet["kind"].as_str() == Some(kind) { sheet["data"].clone() } else { Value::Null };
    match kind {
        "history" => history_sheet(&data, &get("_sessions"), ui.history_tab, &ui.history_query),
        "usage" => usage_sheet(&data),
        "agents" => agents_sheet(&data, ui.agent.as_deref()),
        "feedback" => feedback_sheet(&data, ui.sending),
        _ => Sheet::default(),
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn button(label: &str, action: &str) -> Button {
    Button { label: label.into(), action: action.into(), enabled: true, ..Default::default() }
}

fn heading(title: &str) -> Row {
    Row { kind: 0, title: title.into(), ..Default::default() }
}

fn note(title: impl Into<String>) -> Row {
    Row { kind: 3, title: title.into(), ..Default::default() }
}

fn item(title: impl Into<String>, detail: impl Into<String>) -> Row {
    Row { kind: 1, title: title.into(), detail: detail.into(), ..Default::default() }
}

/// "1.2M", "34.5k", "980".
pub fn tokens(n: f64) -> String {
    if n >= 1e6 {
        format!("{:.1}M", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.1}k", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}

// ── Rewind ───────────────────────────────────────────────────────────────

/// The choices on offer, as the plugin's actions: Code only, unless it can
/// rewind the conversation too.
fn rewind_choices(offer: &Value) -> Vec<&'static str> {
    if offer["offers"]["conversation"].as_bool() == Some(true) { vec!["both", "conversation", "code"] } else { vec!["code"] }
}

/// The plugin's action for the chosen way back to the offered message.
pub fn rewind_action(offer: &Value, choice: usize) -> String {
    let choices = rewind_choices(offer);
    let item = offer["item"].as_str().unwrap_or_default();
    match choices.get(choice).copied().unwrap_or(choices[0]) {
        "both" => format!("rewind_both:{item}"),
        "conversation" => format!("rewind_conv:{item}"),
        _ => format!("rewind_code:{item}"),
    }
}

fn rewind_sheet(offer: &Value, choice: usize) -> Sheet {
    let choices = rewind_choices(offer);
    let choice = choice.min(choices.len() - 1);
    let turns = offer["turns"].as_u64().unwrap_or(0);
    let later = match turns {
        0 => "This message's reply goes".to_owned(),
        1 => "The next message and the replies go".to_owned(),
        n => format!("The next {n} messages and the replies go"),
    };
    let described = |c: &str| match c {
        "both" => ("Code and conversation".to_owned(), format!("{later}; the files go back to how they were.")),
        "conversation" => ("Conversation only".to_owned(), format!("{later}; the files stay as they are now.")),
        _ => ("Code only".to_owned(), "The files go back; the conversation stays.".to_owned()),
    };
    let mut rows = Vec::new();
    if choices[choice] != "conversation" {
        let files = offer["files"].as_array().cloned().unwrap_or_default();
        let git = offer["git"].as_bool() == Some(true);
        rows.push(heading(&if files.len() == 1 { "1 File".to_owned() } else { format!("{} Files", files.len()) }));
        if files.is_empty() {
            rows.push(note(if git {
                "No files recorded; the workspace goes back to its git state from then."
            } else {
                "No files were changed after this message."
            }));
        }
        for f in &files {
            let removed = f["action"] == "remove";
            rows.push(Row {
                mark: if removed { 5 } else { 6 },
                detail: if removed { "Created after this message: removed".into() } else { "Put back as it was".into() },
                ..item(text(&f["relative"]), "")
            });
        }
        if git && !files.is_empty() {
            rows.push(note("Other files tracked by git go back to how they were then too."));
        }
    }
    let running = offer["running"].as_bool() == Some(true);
    Sheet {
        kind: "rewind".into(),
        title: "Rewind to This Message?".into(),
        subtitle: format!("“{}”", text(&offer["message"])),
        choices: choices.iter().map(|c| described(c)).collect(),
        choice,
        rows,
        note: if running { "The reply in progress stops.".into() } else { String::new() },
        note_warn: running,
        buttons: vec![
            button("Cancel", "host:close"),
            Button { primary: true, destructive: true, ..button("Rewind", "host:rewind") },
        ],
        ..Default::default()
    }
}

// ── All Conversations ────────────────────────────────────────────────────

fn history_sheet(data: &Value, sessions: &Value, tab: usize, query: &str) -> Sheet {
    let q = query.trim().to_lowercase();
    let matches_any = |haystacks: &[&str]| q.is_empty() || haystacks.iter().any(|h| h.to_lowercase().contains(&q));
    let mut rows = Vec::new();
    let mut note_text = String::new();
    if tab == HISTORY_CLOUD {
        let cloud = &data["cloud"];
        if let Some(error) = cloud["error"].as_str() {
            rows.push(heading("Cloud Sessions Unavailable"));
            rows.push(note(error));
        } else if let Some(list) = cloud["sessions"].as_array() {
            let filtered: Vec<&Value> = list
                .iter()
                .filter(|s| {
                    matches_any(&[
                        s["title"].as_str().unwrap_or_default(),
                        s["repo"].as_str().unwrap_or_default(),
                        s["status"].as_str().unwrap_or_default(),
                    ])
                })
                .collect();
            if filtered.is_empty() {
                rows.push(note(if q.is_empty() {
                    "No cloud sessions. Sessions you start on claude.ai/code show here, to continue them in this workspace."
                } else {
                    "No matching cloud sessions."
                }));
            }
            for s in filtered {
                let id = text(&s["id"]);
                let detail = [text(&s["repo"]), text(&s["status"]), text(&s["updated"])].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
                rows.push(Row {
                    buttons: vec![
                        ("Open Here".into(), format!("plugin-close:cloud_open:{id}")),
                        ("claude.ai".into(), format!("plugin:open_url:https://claude.ai/code/{id}")),
                    ],
                    ..item(text(&s["title"]), detail)
                });
            }
        } else {
            note_text = "Reading your cloud sessions…".into();
        }
    } else {
        let mut list: Vec<&Value> = sessions["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                let archived = s["archived"].as_bool() == Some(true);
                let in_tab = match tab {
                    1 => s["unread"].as_bool() == Some(true) && !archived,
                    2 => archived,
                    _ => !archived,
                };
                in_tab
                    && matches_any(&[
                        s["title"].as_str().unwrap_or_default(),
                        s["group"].as_str().unwrap_or_default(),
                        s["worktree"].as_str().unwrap_or_default(),
                    ])
            })
            .collect();
        list.sort_by(|a, b| b["timestamp"].as_f64().unwrap_or(0.0).total_cmp(&a["timestamp"].as_f64().unwrap_or(0.0)));
        if list.is_empty() {
            rows.push(note(if !q.is_empty() {
                "No matching conversations."
            } else {
                match tab {
                    1 => "No unread conversations.",
                    2 => "No archived conversations.",
                    _ => "No conversations yet.",
                }
            }));
        }
        let current = sessions["current"].as_str().unwrap_or_default();
        for s in list {
            let id = text(&s["id"]);
            let mut parts = Vec::new();
            if let Some(t) = s["timestamp"].as_f64() {
                parts.push(when(if t > 1e12 { t / 1000.0 } else { t }, crate::vibe::now()));
            }
            match s["messages"].as_u64() {
                Some(1) => parts.push("1 message".into()),
                Some(n) => parts.push(format!("{n} messages")),
                None => {}
            }
            if let Some(w) = s["worktree"].as_str().filter(|w| !w.is_empty()) {
                parts.push(format!("⎇ {w}"));
            }
            if let Some(g) = s["group"].as_str().filter(|g| !g.is_empty()) {
                parts.push(g.to_owned());
            }
            let running = s["running"].as_bool() == Some(true);
            let archived = s["archived"].as_bool() == Some(true);
            let mut buttons = vec![("New Tab".to_owned(), format!("plugin-close:open_session_tab:{id}"))];
            if archived {
                buttons.push(("Unarchive".into(), format!("plugin:unarchive:{id}")));
            } else if !running {
                buttons.push(("Archive".into(), format!("plugin:archive:{id}")));
            }
            rows.push(Row {
                mark: if running { 2 } else if s["unread"].as_bool() == Some(true) { 3 } else { 0 },
                action: format!("plugin-close:open_session:{id}"),
                selected: id == current,
                buttons,
                ..item(untitled(text(&s["title"])), parts.join(" · "))
            });
        }
    }
    Sheet {
        kind: "history".into(),
        title: "All Conversations".into(),
        subtitle: "Open one here or in a new tab".into(),
        tabs: HISTORY_TABS.iter().map(|t| t.to_string()).collect(),
        tab,
        rows,
        search: true,
        note_busy: !note_text.is_empty(),
        note: note_text,
        buttons: vec![button("Close", "host:close")],
        wide: true,
        ..Default::default()
    }
}

fn untitled(title: String) -> String {
    let title = title.trim();
    if title.is_empty() { "Untitled conversation".to_owned() } else { title.to_owned() }
}

/// "Today 14:05", "Yesterday", "3 days ago", else the month heading's form.
fn when(t: f64, now: f64) -> String {
    let days = (now / 86400.0).floor() - (t / 86400.0).floor();
    match days {
        d if d <= 0.0 => {
            let secs = (t.rem_euclid(86400.0)) as u64;
            format!("Today {:02}:{:02} UTC", secs / 3600, secs % 3600 / 60)
        }
        d if d <= 1.0 => "Yesterday".into(),
        d if d <= 30.0 => format!("{d:.0} days ago"),
        _ => {
            let e = crate::vibe::entries(&serde_json::json!({ "sessions": [{ "id": "x", "timestamp": t }] }), now);
            e.first().map(|h| h.title.clone()).unwrap_or_default()
        }
    }
}

// ── Plan & Usage ─────────────────────────────────────────────────────────

fn usage_sheet(data: &Value) -> Sheet {
    let mut rows = Vec::new();
    let mut note_text = String::new();
    let busy = data.is_null() || data["refreshing"].as_bool() == Some(true);
    if data.is_null() {
        note_text = "Reading your plan…".into();
    } else {
        rows.push(heading("Limits"));
        for l in data["limits"].as_array().into_iter().flatten() {
            let Some(used) = l["used"].as_f64() else {
                rows.push(item(text(&l["title"]), "Known after the first reply"));
                continue;
            };
            rows.push(Row {
                kind: 2,
                title: text(&l["title"]),
                detail: text(&l["description"]),
                badge: format!("{used:.0}% used"),
                tone: if used >= 90.0 { 2 } else { 0 },
                percent: (used / 100.0).clamp(0.0, 1.0) as f32,
                ..Default::default()
            });
        }
        engine_rows(data, &mut rows);
        dashboard_rows(&data["dashboard"], &mut rows);
        let breakdown = data["breakdown"].as_array().cloned().unwrap_or_default();
        if !breakdown.is_empty() {
            rows.push(heading("This Week by Model"));
            for b in &breakdown {
                rows.push(Row { badge: format!("{}%", text(&b[1])), ..item(text(&b[0]), "") });
            }
        }
        for (key, title) in [("session", "This Conversation"), ("workspace", "This Workspace")] {
            let cards = data[key].as_array().cloned().unwrap_or_default();
            if cards.is_empty() {
                continue;
            }
            rows.push(heading(title));
            for c in &cards {
                let f = |k: &str| c[k].as_f64().unwrap_or(0.0);
                let mut detail = format!("{} in · {} out", tokens(f("input")), tokens(f("output")));
                if f("cacheRead") > 0.0 {
                    detail.push_str(&format!(" · {} cached", tokens(f("cacheRead"))));
                }
                let cost = c["cost"].as_f64().filter(|c| *c > 0.0).map(|c| format!("${c:.2}")).unwrap_or_default();
                rows.push(Row { badge: cost, ..item(text(&c["model"]), detail) });
            }
        }
        if let Some(hint) = data["hint"].as_str().filter(|h| !h.is_empty()) {
            rows.push(note(hint));
        }
        if let Some(m) = data["credits"]["text"].as_str() {
            rows.push(note(m));
        }
        if data["refreshing"].as_bool() == Some(true) {
            note_text = "Refreshing…".into();
        } else if let Some(r) = data["refreshed"].as_str().filter(|r| !r.is_empty()) {
            note_text = format!("Updated {r}");
        }
    }
    let mut buttons = vec![button("Open Usage Page", "plugin:open_url:https://claude.ai/settings/usage")];
    if data["offers"]["credits"].as_bool() == Some(true) {
        buttons.push(button("Usage Credits…", "plugin:usage_credits"));
    }
    buttons.push(button("Refresh", "plugin:refresh_usage"));
    buttons.push(Button { primary: true, ..button("Done", "host:close") });
    let plan = text(&data["plan"]);
    let active = text(&data["active"]);
    let spans = data["dashboard"]["spans"].as_array().cloned().unwrap_or_default();
    let span = data["dashboard"]["span"].as_u64();
    Sheet {
        kind: "usage".into(),
        tabs: spans.iter().map(|s| text(&s[0])).collect(),
        tab: spans.iter().position(|s| s[1].as_u64() == span).unwrap_or(0),
        title: "Plan & Usage".into(),
        subtitle: [plan, active].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · "),
        rows,
        note: note_text,
        note_busy: busy,
        buttons,
        wide: true,
        ..Default::default()
    }
}

/// The tab's span (`usage_span:<days>`): every engine's recorded turns.
pub fn usage_span_action(values: &serde_json::Map<String, Value>, tab: usize) -> Option<String> {
    let days = values.get("_sheet")?["data"]["dashboard"]["spans"].get(tab)?[1].as_u64()?;
    Some(format!("usage_span:{days}"))
}

/// Each other engine's plan, under its own heading: its limits as meters
/// (as Claude's), balances as badges, or why there's nothing to show.
fn engine_rows(data: &Value, rows: &mut Vec<Row>) {
    let engines = data["engines"].as_array().cloned().unwrap_or_default();
    if engines.is_empty() {
        if data["enginesLoading"].as_bool() == Some(true) {
            rows.push(heading("Other Engines"));
            rows.push(note("Asking each engine for its limits…"));
        }
        return;
    }
    for e in &engines {
        let name = text(&e["engine"]);
        let plan = text(&e["plan"]);
        rows.push(heading(&if plan.is_empty() { name } else { format!("{name} · {plan}") }));
        for l in e["lines"].as_array().into_iter().flatten() {
            match l["used"].as_f64() {
                Some(used) => rows.push(Row {
                    kind: 2,
                    title: text(&l["title"]),
                    detail: text(&l["detail"]),
                    badge: text(&l["badge"]),
                    tone: if used >= 90.0 { 2 } else { 0 },
                    percent: (used / 100.0).clamp(0.0, 1.0) as f32,
                    ..Default::default()
                }),
                None => rows.push(Row { badge: text(&l["badge"]), ..item(text(&l["title"]), text(&l["detail"])) }),
            }
        }
        if let Some(n) = e["note"].as_str().filter(|n| !n.is_empty()) {
            rows.push(note(n));
        }
    }
}

/// All Engines: what every engine's turns came to over each span, cost
/// per day, and the chosen span's costliest engines and models.
fn dashboard_rows(d: &Value, rows: &mut Vec<Row>) {
    if !d.is_object() {
        return;
    }
    let money = |c: f64| if c >= 0.01 || c == 0.0 { format!("${c:.2}") } else { format!("${c:.4}") };
    let sum = |t: &Value| {
        let f = |k: &str| t[k].as_f64().unwrap_or(0.0);
        let cached = t["cached"].as_u64().map(|h| format!(" · {h}% cached")).unwrap_or_default();
        (format!("{} turns · {} tok{cached}", f("turns"), tokens(f("tokens"))), money(f("cost")))
    };
    rows.push(heading("All Engines"));
    for p in d["periods"].as_array().into_iter().flatten() {
        let (detail, cost) = sum(&p["totals"]);
        rows.push(Row { badge: cost, ..item(text(&p["label"]), detail) });
    }
    if let Some(trend) = d["trend"].as_str().filter(|t| !t.trim().is_empty()) {
        rows.push(item(format!("Last {} days", text(&d["days"])), trend));
    }
    let engines = d["engines"].as_array().cloned().unwrap_or_default();
    if engines.is_empty() {
        rows.push(note("No turns recorded in this span yet."));
        return;
    }
    let span = d["spans"].as_array().into_iter().flatten().find(|s| s[1] == d["span"]).map(|s| text(&s[0])).unwrap_or_default();
    for (key, title) in [("engines", "By Engine"), ("models", "By Model")] {
        rows.push(heading(&format!("{title} · {span}")));
        for e in d[key].as_array().into_iter().flatten() {
            let (detail, cost) = sum(&e["totals"]);
            rows.push(Row { badge: cost, ..item(text(&e["name"]), detail) });
        }
    }
}

// ── Agent Map ────────────────────────────────────────────────────────────

fn agents_sheet(data: &Value, selected: Option<&str>) -> Sheet {
    let root = &data["root"];
    let mut rows = vec![Row {
        mark: 0,
        badge: "Coordinator".into(),
        tone: 3,
        ..item(text(&root["title"]), format!("{} · {} tokens", text(&root["model"]), tokens(root["tokens"].as_f64().unwrap_or(0.0))))
    }];
    let agents = data["agents"].as_array().cloned().unwrap_or_default();
    if agents.is_empty() {
        rows.push(note("No subagents yet. When the agent hands work to a subagent, it shows here."));
    } else {
        rows.push(heading(&format!("{} Subagent{}", agents.len(), if agents.len() == 1 { "" } else { "s" })));
    }
    for a in &agents {
        let id = text(&a["id"]);
        let status = a["status"].as_str().unwrap_or_default();
        let (mark, badge, tone) = match status {
            "running" => (2, "Running", 3),
            "failed" => (4, "Failed", 2),
            _ => (1, "Done", 1),
        };
        let steps = a["steps"].as_array().map_or(0, Vec::len);
        let mut detail = vec![text(&a["model"])];
        detail.push(format!("{steps} step{}", if steps == 1 { "" } else { "s" }));
        if let Some(t) = a["tokens"].as_f64().filter(|t| *t > 0.0) {
            detail.push(format!("{} tokens", tokens(t)));
        }
        if let Some(s) = a["seconds"].as_f64() {
            detail.push(format!("{s:.0}s"));
        }
        let open = selected == Some(id.as_str());
        let name = [text(&a["name"]), text(&a["description"])].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" — ");
        rows.push(Row {
            mark,
            badge: badge.into(),
            tone,
            action: format!("host:agent:{id}"),
            selected: open,
            ..item(name, detail.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · "))
        });
        if open {
            if let Some(p) = a["prompt"].as_str().filter(|p| !p.is_empty()) {
                rows.push(heading("Task"));
                rows.push(note(p.chars().take(1200).collect::<String>()));
            }
            let steps: Vec<String> = a["steps"].as_array().into_iter().flatten().map(text).filter(|s| !s.is_empty()).collect();
            if !steps.is_empty() {
                rows.push(heading("Steps"));
                for s in steps.iter().rev().take(20).rev() {
                    rows.push(item(s.clone(), ""));
                }
            }
            if let Some(o) = a["output"].as_str().filter(|o| !o.is_empty()) {
                rows.push(heading("Result"));
                rows.push(note(o.chars().take(2000).collect::<String>()));
            }
        }
    }
    Sheet {
        kind: "agents".into(),
        title: "Agent Map".into(),
        subtitle: "What each subagent was asked and how it went".into(),
        rows,
        buttons: vec![Button { primary: true, ..button("Done", "host:close") }],
        wide: true,
        ..Default::default()
    }
}

// ── Send Feedback ────────────────────────────────────────────────────────

fn feedback_sheet(data: &Value, sending: bool) -> Sheet {
    let message = &data["message"];
    let failed = message["error"].as_bool() == Some(true);
    let (note_text, warn) = if failed {
        (text(&message["text"]), true)
    } else if sending {
        ("Sending…".to_owned(), false)
    } else {
        (String::new(), false)
    };
    Sheet {
        kind: "feedback".into(),
        title: "Send Feedback".into(),
        subtitle: "Tell Anthropic about Claude Code".into(),
        field: true,
        field_label: "What happened?".into(),
        toggle_label: "Include this conversation".into(),
        note_busy: sending && !failed,
        note: note_text,
        note_warn: warn,
        buttons: vec![
            button("Cancel", "host:close"),
            Button { primary: true, needs_text: true, enabled: !sending || failed, ..button("Send", "host:feedback-send") },
        ],
        ..Default::default()
    }
}

/// Feedback went through: the sheet goes.
pub fn feedback_sent(values: &serde_json::Map<String, Value>) -> Option<bool> {
    let sheet = values.get("_sheet")?;
    if sheet["kind"] != "feedback" {
        return None;
    }
    let message = &sheet["data"]["message"];
    (!message.is_null()).then(|| message["error"].as_bool() != Some(true))
}

// ── Worktrees (the sidebar's section) ────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Worktree {
    pub name: String,
    pub dir: String,
    /// "worktree-login · 3 ahead of auth · 2 uncommitted".
    pub detail: String,
    pub running: bool,
    pub merged: bool,
    /// The latest conversation working in it ("" = none).
    pub session: String,
}

pub fn worktrees(value: &Value) -> Vec<Worktree> {
    value["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| {
            let name = w["name"].as_str()?.to_owned();
            let dir = w["dir"].as_str()?.to_owned();
            let base = w["base"].as_str();
            let merged = w["merged"].as_bool() == Some(true);
            let mut parts = vec![w["branch"].as_str().unwrap_or("detached").to_owned()];
            match base {
                Some(base) if merged => parts.push(format!("merged into {base}")),
                Some(base) => {
                    let ahead = w["ahead"].as_u64().unwrap_or(0);
                    parts.push(if ahead == 0 { format!("even with {base}") } else { format!("{ahead} ahead of {base}") });
                }
                None => {}
            }
            let changes = w["changes"].as_u64().unwrap_or(0);
            if changes > 0 {
                parts.push(format!("{changes} uncommitted"));
            }
            Some(Worktree {
                name,
                dir,
                detail: parts.join(" · "),
                running: w["running"].as_bool() == Some(true),
                merged,
                session: w["session"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn values(pairs: &[(&str, Value)]) -> serde_json::Map<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    #[test]
    fn a_rewind_on_offer_comes_before_the_open_sheet() {
        let offer = json!({
            "item": "i0", "message": "Fix the login", "turns": 1, "git": false, "running": true,
            "files": [{"relative": "src/a.rs", "action": "restore"}, {"relative": "src/new.rs", "action": "remove"}],
            "offers": {"conversation": true},
        });
        let ui = Ui { kind: Some("usage".into()), ..Default::default() };
        let sheet = build(&ui, &values(&[("_rewind", offer.clone())]));
        assert_eq!(sheet.kind, "rewind");
        assert_eq!(sheet.choices.len(), 3);
        assert_eq!(sheet.rows[0].title, "2 Files");
        assert_eq!((sheet.rows[1].mark, sheet.rows[2].mark), (6, 5), "put back, then removed");
        assert!(sheet.note_warn, "the reply in progress stops");
        assert_eq!(rewind_action(&offer, 0), "rewind_both:i0");
        assert_eq!(rewind_action(&offer, 1), "rewind_conv:i0");
        assert_eq!(rewind_action(&offer, 2), "rewind_code:i0");
        // Conversation only: the files stay, so none are listed.
        assert!(build(&Ui { rewind_choice: 1, ..ui }, &values(&[("_rewind", offer)])).rows.is_empty());
    }

    #[test]
    fn without_a_conversation_rewind_only_code_is_offered() {
        let offer = json!({"item": "i0", "message": "m", "files": [], "offers": {"conversation": false}});
        let sheet = rewind_sheet(&offer, 2);
        assert_eq!(sheet.choices.len(), 1);
        assert_eq!(rewind_action(&offer, 2), "rewind_code:i0");
    }

    #[test]
    fn history_filters_by_tab() {
        let sessions = json!({"current": "a", "sessions": [
            {"id": "a", "title": "One", "timestamp": 10.0, "unread": false},
            {"id": "b", "title": "Two", "timestamp": 20.0, "unread": true},
            {"id": "c", "title": "Old", "timestamp": 5.0, "archived": true},
        ]});
        let titles = |tab| history_sheet(&Value::Null, &sessions, tab, "").rows.iter().map(|r| r.title.clone()).collect::<Vec<_>>();
        assert_eq!(titles(0), ["Two", "One"], "newest first, archived left out");
        assert_eq!(titles(1), ["Two"]);
        assert_eq!(titles(2), ["Old"]);
        let rows = history_sheet(&Value::Null, &sessions, 2, "").rows;
        assert_eq!(rows[0].buttons[1].1, "plugin:unarchive:c");
        let cloud = history_sheet(&json!({"cloud": {"loading": true, "sessions": null}}), &sessions, HISTORY_CLOUD, "");
        assert_eq!(cloud.note, "Reading your cloud sessions…");
    }

    #[test]
    fn usage_shows_each_limit_as_a_meter() {
        let data = json!({"plan": "Max", "limits": [{"title": "5-hour limit", "used": 42}, {"title": "Weekly", "used": null}], "offers": {"credits": true}});
        let sheet = usage_sheet(&data);
        assert_eq!(sheet.rows[1].kind, 2);
        assert_eq!(sheet.rows[1].badge, "42% used");
        assert_eq!(sheet.rows[2].detail, "Known after the first reply");
        assert!(sheet.buttons.iter().any(|b| b.action == "plugin:usage_credits"));
    }

    #[test]
    fn usage_has_every_engines_dashboard_with_its_span_as_tabs() {
        let totals = |turns: u64, cost: f64| json!({"turns": turns, "tokens": 1500, "cost": cost, "cached": 40});
        let data = json!({"limits": [], "engines": [{"engine": "Codex", "plan": "ChatGPT Plus", "lines": [{"title": "5-Hour Limit", "used": 38, "badge": "38% used", "detail": "resets in 1h"}]}], "dashboard": {
            "span": 7, "spans": [["24 Hours", 1], ["7 Days", 7]], "days": 7, "trend": " ▂█",
            "periods": [{"label": "24 Hours", "totals": totals(2, 0.5)}],
            "engines": [{"name": "Codex", "totals": totals(3, 1.25)}], "models": [{"name": "GPT-5", "totals": totals(3, 1.25)}],
        }});
        let sheet = usage_sheet(&data);
        assert_eq!((sheet.tabs.clone(), sheet.tab), (vec!["24 Hours".to_string(), "7 Days".to_string()], 1));
        let titles: Vec<&str> = sheet.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["Limits", "Codex · ChatGPT Plus", "5-Hour Limit", "All Engines", "24 Hours", "Last 7 days", "By Engine · 7 Days", "Codex", "By Model · 7 Days", "GPT-5"]);
        assert_eq!((sheet.rows[2].kind, sheet.rows[2].badge.as_str()), (2, "38% used"), "another engine's limit is a meter too");
        assert_eq!(sheet.rows[4].detail, "2 turns · 1.5k tok · 40% cached");
        assert_eq!(sheet.rows[7].badge, "$1.25");
        let values = values(&[("_sheet", json!({"kind": "usage", "data": data}))]);
        assert_eq!(usage_span_action(&values, 0).as_deref(), Some("usage_span:1"));
    }

    #[test]
    fn the_agent_map_opens_a_subagent_for_its_details() {
        let data = json!({"root": {"title": "Chat", "model": "Opus", "tokens": 1200}, "agents": [
            {"id": "t1", "name": "Explore", "status": "done", "steps": ["Read a.rs"], "prompt": "Find it", "output": "Found"}
        ]});
        assert_eq!(agents_sheet(&data, None).rows.len(), 3);
        let open = agents_sheet(&data, Some("t1"));
        assert!(open.rows.iter().any(|r| r.title == "Found"));
        assert_eq!(open.rows[2].action, "host:agent:t1");
    }

    #[test]
    fn feedback_closes_once_sent_and_stays_on_an_error() {
        assert_eq!(feedback_sent(&values(&[("_sheet", json!({"kind": "feedback", "data": {"message": null}}))])), None);
        assert_eq!(feedback_sent(&values(&[("_sheet", json!({"kind": "feedback", "data": {"message": {"text": "ok", "error": false}}}))])), Some(true));
        let failed = json!({"kind": "feedback", "data": {"message": {"text": "No session", "error": true}}});
        assert_eq!(feedback_sent(&values(&[("_sheet", failed.clone())])), Some(false));
        assert!(feedback_sheet(&failed["data"], true).note_warn);
    }

    #[test]
    fn a_worktree_says_how_far_it_is_from_its_base() {
        let list = worktrees(&json!({"items": [
            {"name": "login", "dir": "/w/login", "branch": "wt-login", "base": "main", "ahead": 3, "changes": 2, "merged": false, "session": "s1"},
            {"name": "done", "dir": "/w/done", "branch": "wt-done", "base": "main", "merged": true},
        ]}));
        assert_eq!(list[0].detail, "wt-login · 3 ahead of main · 2 uncommitted");
        assert_eq!(list[1].detail, "wt-done · merged into main");
        assert!(list[1].session.is_empty());
    }

    #[test]
    fn history_sheet_filters_archived_by_query() {
        let sessions = json!({"sessions": [
            {"id": "a1", "title": "Fix OAuth login", "archived": true, "timestamp": 100.0},
            {"id": "a2", "title": "Refactor parser", "archived": true, "group": "Core", "timestamp": 200.0},
            {"id": "b1", "title": "Active OAuth chat", "archived": false, "timestamp": 300.0},
        ]});
        let sheet = history_sheet(&Value::Null, &sessions, 2, "oauth");
        assert!(sheet.search);
        assert_eq!(sheet.rows.len(), 1);
        assert_eq!(sheet.rows[0].title, "Fix OAuth login");
        let by_group = history_sheet(&Value::Null, &sessions, 2, "core");
        assert_eq!(by_group.rows.len(), 1);
        assert_eq!(by_group.rows[0].title, "Refactor parser");
        let none = history_sheet(&Value::Null, &sessions, 2, "nonexistent");
        assert_eq!(none.rows[0].title, "No matching conversations.");
    }
}
