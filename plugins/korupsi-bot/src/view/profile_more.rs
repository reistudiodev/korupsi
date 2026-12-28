//! The Bot Profile's later sections: Overview, Usage, Library,
//! Visibility, and Voice & Alerts. `profile.rs` places each in its cluster;
//! each is drawn only when the profile search matches it.

use std::path::{Path, PathBuf};

use chrono::{Duration as Days, Local};
use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::roster::BotConfig;
use crate::store::{now_secs, threads, transcript};

/// What a section needs from the profile around it: whether it matches the
/// search, and whether it is open.
pub struct Ctx<'a> {
    pub matches: &'a dyn Fn(&str) -> bool,
    pub is_open: &'a dyn Fn(&str, &str) -> bool,
}

/// "3 min ago", "in 2 h", "4 days ago".
pub fn ago(at: u64) -> String {
    let now = now_secs();
    let (d, future) = if at > now { (at - now, true) } else { (now - at, false) };
    let span = match d {
        0..=59 => return if future { "in a moment".into() } else { "just now".into() },
        60..=3_599 => format!("{} min", d / 60),
        3_600..=86_399 => format!("{} h", d / 3_600),
        _ => format!("{} day{}", d / 86_400, if d / 86_400 == 1 { "" } else { "s" }),
    };
    if future { format!("in {span}") } else { format!("{span} ago") }
}

fn caption(t: &str) -> Node {
    text(t).font("caption").foreground("secondary")
}

/// A switch with its title and what it does on the left.
fn switch_row(id: &str, title: &str, hint: &str, on: bool, action: &str) -> Node {
    hstack([text(title).subtitle(hint), spacer(), toggle(id, "").value(on).on_change(action)]).spacing(10.0)
}

fn usd(v: f64) -> String {
    if v > 0.0 && v < 0.01 { "< $0.01".into() } else { format!("${v:.2}") }
}

// ── Overview ──────────────────────────────────────────────────────────────

/// What the bot did lately, what's coming, what it learned, and the prompt
/// it starts each turn with.
pub fn overview(state: &AppState, bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "overview summary recent changes scheduled coming up learned prompt preview";
    if !(cx.matches)(keys) {
        return None;
    }
    let store = &state.store;
    let mut rows: Vec<Node> = Vec::new();

    let changes = crate::store::changes::load_changes(store, &bot.id);
    let recent: Vec<Node> = changes
        .iter()
        .rev()
        .take(3)
        .map(|c| text(&c.summary).subtitle(&format!("{}{}", ago(c.at), if c.undone { " · undone" } else { "" })).icon("clock.arrow.circlepath"))
        .collect();
    rows.push(section("RECENT CHANGES", if recent.is_empty() { vec![caption("No changes recorded yet.")] } else { recent }));

    let mut routines: Vec<_> = state.routines_for(&bot.id).into_iter().filter(|r| r.enabled).collect();
    routines.sort_by_key(|r| r.next_run_secs.unwrap_or(u64::MAX));
    let coming: Vec<Node> = routines
        .iter()
        .take(3)
        .map(|r| text(&r.name).subtitle(&r.next_run_secs.map_or_else(|| "Not scheduled".to_string(), |at| format!("Next run {}", ago(at)))).icon("clock"))
        .collect();
    rows.push(section("COMING UP", if coming.is_empty() { vec![caption("No automations switched on.")] } else { coming }));

    let mut learned: Vec<Node> = Vec::new();
    if let Some(lines) = latest_journal(store, &bot.id) {
        learned.extend(lines.into_iter().map(|l| text(&l).icon("text.book.closed")));
    }
    let drafts = crate::store::skills::list_review_drafts(store).len();
    if drafts > 0 {
        learned.push(
            hstack([text(&format!("{drafts} skill draft{} waiting for review", if drafts == 1 { "" } else { "s" })).icon("sparkles"), spacer(), button("Review", "open_skills").borderless()]),
        );
    }
    rows.push(section("LEARNED", if learned.is_empty() { vec![caption("Nothing in its journal yet.")] } else { learned }));

    // The prompt is built only while the section is open: it reads memory and skills.
    let open = (cx.is_open)("overview", keys);
    if open {
        let skills = crate::harness::context::assigned_skills_for(store, bot);
        let peers: Vec<BotConfig> = state.bots.iter().filter(|b| !b.archived).cloned().collect();
        let summary = crate::harness::context::roster_summary(&peers, bot);
        let prompt = crate::harness::context::build_system_prompt(store, bot, &skills, &summary, state.config.skill_authoring);
        let shown: String = prompt.chars().take(8_000).collect();
        let more = prompt.chars().count().saturating_sub(8_000);
        let mut kids = vec![code(&shown)];
        if more > 0 {
            kids.push(caption(&format!("… and {more} more characters.")));
        }
        rows.push(disclosure(&format!("System prompt ({:.1} KB)", prompt.len() as f64 / 1024.0), kids).id(format!("prompt-preview-{}", bot.id)));
    }
    Some(
        accordion("Overview", rows)
            .icon("rectangle.grid.1x2")
            .subtitle(&format!("{} change{} · {} automation{} on", changes.len(), if changes.len() == 1 { "" } else { "s" }, routines.len(), if routines.len() == 1 { "" } else { "s" }))
            .footer("A summary of this bot: what changed, what runs next, what it learned, and the prompt it starts with.")
            .expanded_if(open)
            .on_change("profile_toggle_sec:overview"),
    )
}

/// The last few lines of the bot's newest journal day (`memory/log/`).
fn latest_journal(store: &crate::store::Store, bot_id: &str) -> Option<Vec<String>> {
    let dir = store.bot_dir(bot_id).join("memory").join("log");
    let newest = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).max()?;
    let day = newest.file_stem()?.to_string_lossy().into_owned();
    let body = std::fs::read_to_string(&newest).ok()?;
    let lines: Vec<String> = body.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(|l| l.trim_start_matches(['-', '*', ' ']).to_string()).collect();
    (!lines.is_empty()).then(|| lines.into_iter().rev().take(3).map(|l| format!("{day}: {l}")).collect())
}

// ── Usage ─────────────────────────────────────────────────────────────────

/// Spend today, this month, the last 7 and 30 days, the bot's own caps, and
/// (when open) what each thread cost.
pub fn usage(state: &AppState, bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "usage spend cost budget cap daily monthly tokens threads";
    if !(cx.matches)(keys) {
        return None;
    }
    let ledger = crate::view::insights::load_usage_ledger(&state.store);
    let days = ledger.daily_by_bot.get(&bot.id);
    let today = Local::now().date_naive();
    let spent_since = |n: i64| -> f64 {
        let from = (today - Days::days(n - 1)).format("%Y-%m-%d").to_string();
        days.map_or(0.0, |m| m.range(from..).map(|(_, v)| v).sum())
    };
    let day_spend = spent_since(1);
    let month_spend = ledger.monthly_by_bot.get(&bot.id).and_then(|m| m.get(&today.format("%Y-%m").to_string())).copied().unwrap_or(0.0);
    let stats = hstack([
        stat("Today", "sun.max", &usd(day_spend)),
        stat("7 days", "calendar", &usd(spent_since(7))),
        stat("30 days", "calendar", &usd(spent_since(30))),
        stat("All time", "sum", &usd(bot.total_cost_usd)),
    ]);
    let of_cap = |spent: f64, cap: Option<f64>| cap.filter(|c| *c > 0.0).map_or(String::new(), |c| format!("{} of {} used.", usd(spent), usd(c)));
    let caps = section(
        "SPENDING CAPS",
        [
            text_field("bot_cap_daily", "Daily cap").value(bot.usage_caps.daily_usd.map(|v| format!("{v:.2}")).unwrap_or_default().as_str()).footer(&format!("In USD; empty for none. {}", of_cap(day_spend, bot.usage_caps.daily_usd))),
            text_field("bot_cap_monthly", "Monthly cap").value(bot.usage_caps.monthly_usd.map(|v| format!("{v:.2}")).unwrap_or_default().as_str()).footer(&format!("In USD; empty for none. {}", of_cap(month_spend, bot.usage_caps.monthly_usd))),
            caption("When a cap is reached the bot stops taking new work until the next day or month."),
            hstack([spacer(), button("Save Caps", &format!("save_bot_caps:{}", bot.id)).prominent()]),
        ],
    );
    let mut rows = vec![section("", [stats]), caps];
    let open = (cx.is_open)("usage", keys);
    if open {
        let mut costs: Vec<(String, f64)> = threads::ordered(bot)
            .iter()
            .map(|t| {
                let entries = if t.id == bot.thread_id {
                    state.live.get(&bot.id).map(|l| l.transcript.clone()).unwrap_or_else(|| transcript::load_transcript(&state.store, &bot.id))
                } else {
                    transcript::load_from(&threads::parked_path(&state.store, &bot.id, &t.id))
                };
                (t.title.clone(), entries.iter().filter_map(|e| e.usage.as_ref().map(|u| u.cost_usd)).sum())
            })
            .filter(|(_, c)| *c > 0.0)
            .collect();
        costs.sort_by(|a, b| b.1.total_cmp(&a.1));
        let thread_rows: Vec<Node> = costs.iter().take(8).map(|(title, c)| hstack([text(title).max_lines(1), spacer(), text(&usd(*c)).font("monospaced")])).collect();
        rows.push(section("BY THREAD", if thread_rows.is_empty() { vec![caption("No thread has a recorded cost yet (some engines don't report one).")] } else { thread_rows }));
    }
    Some(
        accordion("Usage", rows)
            .icon("chart.bar")
            .subtitle(&format!("{} today · {} this month", usd(day_spend), usd(month_spend)))
            .footer("What this bot spent, and the most it may spend.")
            .expanded_if(open)
            .on_change("profile_toggle_sec:usage"),
    )
}

// ── Library ───────────────────────────────────────────────────────────────

/// One file the bot made or was handed: where, how big, when.
pub struct LibraryFile {
    pub path: PathBuf,
    pub shown: String,
    pub bytes: u64,
    pub modified: u64,
}

/// Folders a library walk never enters.
const SKIP: &[&str] = &["node_modules", "target", ".git", "threads", "memory", "routine-runs", "browser-preview", "evidence", "__pycache__", ".venv"];
const MAX_FILES: usize = 400;

/// The files in the bot's working folder and the ones it handed over in
/// chat, newest first.
pub fn library_files(state: &AppState, bot: &BotConfig) -> Vec<LibraryFile> {
    let cwd = PathBuf::from(state.bot_cwd(&bot.id));
    let handed = state.store.bot_dir(&bot.id).join("files");
    let mut out = Vec::new();
    walk(&cwd, &cwd, 0, &mut out);
    if !handed.starts_with(&cwd) {
        let mut more = Vec::new();
        walk(&handed, &handed, 0, &mut more);
        out.extend(more.into_iter().map(|mut f| {
            f.shown = format!("Handed over / {}", f.shown);
            f
        }));
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.modified));
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<LibraryFile>) {
    if depth > 4 || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            if !SKIP.contains(&name.as_str()) {
                walk(root, &e.path(), depth + 1, out);
            }
        } else if out.len() < MAX_FILES {
            // The bot's own bookkeeping isn't its work.
            if depth == 0 && matches!(name.as_str(), "bot.json" | "SOUL.md" | "MEMORY.md" | "changes.json" | "transcript.jsonl") || name.starts_with("runtime-") {
                continue;
            }
            let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let shown = e.path().strip_prefix(root).map(|p| p.display().to_string()).unwrap_or(name);
            out.push(LibraryFile { path: e.path(), shown, bytes: meta.len(), modified });
        }
    }
}

/// Whether `path` is one of `bot`'s library files (what Delete may touch).
pub fn in_library(state: &AppState, bot: &BotConfig, path: &Path) -> bool {
    let real = korupsi_plugin_sdk::dirs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let roots = [PathBuf::from(state.bot_cwd(&bot.id)), state.store.bot_dir(&bot.id).join("files")];
    roots.iter().any(|r| korupsi_plugin_sdk::dirs::canonicalize(r).is_ok_and(|r| real.starts_with(r)))
}

pub fn library(state: &AppState, bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "library files work output documents attachments handed over search";
    if !(cx.matches)(keys) {
        return None;
    }
    let open = (cx.is_open)("library", keys);
    let mut rows = vec![hstack([
        text_field("library_search", "Find a file").value(state.library_search.as_str()).on_submit("library_search_submit"),
        button("Reveal Folder", &format!("reveal_bot_cwd:{}", bot.id)).icon("folder").borderless(),
    ])
    .spacing(6.0)];
    let mut subtitle = "Files it made or was handed".to_string();
    if open {
        let files = library_files(state, bot);
        let q = state.library_search.trim().to_lowercase();
        let shown: Vec<&LibraryFile> = files.iter().filter(|f| q.is_empty() || f.shown.to_lowercase().contains(&q)).collect();
        subtitle = format!("{} file{}", files.len(), if files.len() == 1 { "" } else { "s" });
        for f in shown.iter().take(30) {
            let p = f.path.display().to_string();
            rows.push(hstack([
                text(&f.shown).subtitle(&format!("{} · {}", crate::store::attachments::size_label(f.bytes), ago(f.modified))).icon("doc").max_lines(1),
                spacer(),
                button("Open", &format!("open_library_file:{}:{p}", bot.id)).icon("arrow.up.right.square").borderless(),
                button("Reveal", &format!("reveal_library_file:{}:{p}", bot.id)).icon("folder").borderless(),
                button("", &format!("trash_library_file:{}:{p}", bot.id)).icon("trash").borderless().help("Move to Trash"),
            ]));
        }
        if shown.is_empty() {
            rows.push(caption(if q.is_empty() { "No files yet: what the bot writes in its working folder shows here." } else { "No file matches." }));
        } else if shown.len() > 30 {
            rows.push(caption(&format!("{} more; search to narrow them down.", shown.len() - 30)));
        }
    }
    Some(
        accordion("Library", [section("", rows)])
            .icon("books.vertical")
            .subtitle(&subtitle)
            .footer("Its working folder and the files it handed over in chat, newest first. Delete moves a file to the Trash.")
            .expanded_if(open)
            .on_change("profile_toggle_sec:library"),
    )
}

// ── Visibility ────────────────────────────────────────────────────────────

pub fn visibility(state: &AppState, bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "visibility hide sidebar show who may reach contact consult delegate peers";
    if !(cx.matches)(keys) {
        return None;
    }
    let peers: Vec<&BotConfig> = state.bots.iter().filter(|b| !b.archived && b.id != bot.id).collect();
    let mut rows = vec![switch_row(
        "show_in_sidebar",
        "Show in the sidebar",
        "Hidden bots keep working; Roster → Show Hidden brings them back.",
        !bot.hidden_from_sidebar,
        &format!("set_sidebar_visible:{}", bot.id),
    )];
    let mut summary = "Every bot may reach it".to_string();
    if !peers.is_empty() {
        let allowed = peers.iter().filter(|p| bot.accepts_from(p)).count();
        summary = if allowed == peers.len() { "Every bot may reach it".into() } else { format!("{allowed} of {} bots may reach it", peers.len()) };
        let chips: Vec<Node> = peers
            .iter()
            .map(|p| {
                // A Chief in charge of its department always may.
                let chief = p.manages_department(&bot.department);
                toggle(&format!("reach_{}", p.id), &if chief { format!("{} · Chief", p.name) } else { p.name.clone() })
                    .value(bot.accepts_from(p))
                    .chip_toggle()
                    .disabled(chief)
                    .on_change(&format!("toggle_reachable:{}:{}", bot.id, p.id))
            })
            .collect();
        for (i, c) in chips.chunks(4).enumerate() {
            let row = hstack(c.iter().cloned().chain([spacer()])).spacing(6.0);
            rows.push(if i == 0 { row.labeled("May consult or delegate to it", &summary) } else { row.under_fields() });
        }
        if bot.reachable_by.is_some() {
            rows.push(hstack([button("Let every bot reach it", &format!("clear_reach_limits:{}", bot.id)).borderless(), spacer()]).under_fields());
        }
    }
    let hidden = if bot.hidden_from_sidebar { "Hidden from the sidebar" } else { "In the sidebar" };
    Some(
        accordion("Visibility", [section("", rows)])
            .icon("eye")
            .subtitle(&format!("{hidden} · {summary}"))
            .footer("Whether it shows in the sidebar, and which bots may hand it work. Whom it may reach itself is under Access & Delegation.")
            .expanded_if((cx.is_open)("visibility", keys))
            .on_change("profile_toggle_sec:visibility"),
    )
}

// ── History ───────────────────────────────────────────────────────────────

/// Every version of its name, title, AI and instructions; any one restores.
pub fn history(state: &AppState, bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "history versions restore earlier profile instructions changes";
    if !(cx.matches)(keys) {
        return None;
    }
    let all = crate::store::profile_versions::list(&state.store, &bot.id);
    let mut rows: Vec<Node> = Vec::new();
    for (i, v) in all.iter().enumerate().rev().take(20) {
        let what = match i.checked_sub(1).and_then(|p| all.get(p)) {
            Some(earlier) => {
                let c = v.changes_from(earlier);
                if c.is_empty() { "no change".to_string() } else { format!("changed {}", c.join(", ")) }
            }
            None => "first version kept".to_string(),
        };
        let current = i + 1 == all.len();
        let action = if current {
            text("Current").font("caption").foreground("tertiary")
        } else {
            button("Restore", &format!("restore_profile_version:{}:{}", bot.id, v.at)).icon("clock.arrow.circlepath").borderless()
        };
        rows.push(
            hstack([
                text(&format!("{} · {}", v.name, what)).subtitle(&format!("{} · by {}", ago(v.at), v.by)),
                spacer(),
                action,
            ])
            .spacing(8.0),
        );
    }
    if rows.is_empty() {
        rows.push(caption("Versions appear here once its name, AI or instructions change."));
    }
    Some(
        accordion("History", [section("PROFILE VERSIONS", rows)])
            .icon("clock.arrow.circlepath")
            .subtitle(&format!("{} version(s)", all.len()))
            .footer("Restoring brings back its name, title, AI and instructions; the current ones stay in the list.")
            .expanded_if((cx.is_open)("history", keys))
            .on_change("profile_toggle_sec:history"),
    )
}

// ── Voice & Alerts ────────────────────────────────────────────────────────

pub fn alerts(bot: &BotConfig, cx: &Ctx) -> Option<Node> {
    let keys = "voice alerts notifications desktop approvals questions reports failures speak read aloud";
    if !(cx.matches)(keys) {
        return None;
    }
    let a = bot.alerts;
    let row = |id: &str, title: &str, hint: &str, on: bool, field: &str| switch_row(id, title, hint, on, &format!("set_bot_alert:{}:{field}", bot.id));
    let rows = vec![
        row("alert_needs_you", "When it needs you", "Approvals, questions, credential requests and finished waits.", a.needs_you, "needs_you"),
        row("alert_reports", "Automation reports", "Each report an automation posts into its chat.", a.reports, "reports"),
        row("alert_failures", "Failures", "An automation that couldn't finish.", a.failures, "failures"),
        row("alert_done", "When a job is done", "What you asked for is finished (waits while teammates still work on it). Only when that chat isn't open.", a.done, "done"),
        caption("Every notification is also kept in the Inbox, whatever is shown here."),
    ];
    let mut voices: Vec<(String, String)> = vec![("default".into(), "System voice".into())];
    voices.extend(crate::harness::system_voices().iter().cloned());
    if let Some(v) = bot.voice.as_ref().filter(|v| !voices.iter().any(|(id, _)| id == *v)) {
        voices.push((v.clone(), v.clone()));
    }
    let voice_opts: Vec<(&str, &str)> = voices.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let voice_rows = vec![
        hstack([
            picker("profile_voice", "Voice", &voice_opts)
                .value(bot.voice.as_deref().unwrap_or("default"))
                .on_change(&format!("set_bot_voice:{}", bot.id)),
            button("Test", &format!("test_bot_voice:{}", bot.id)).icon("speaker.wave.2").borderless(),
        ])
        .spacing(6.0),
        switch_row("alert_auto_speak", "Read replies aloud", "Each finished reply in its chat, in this voice. Read Aloud on a message works either way.", bot.auto_speak, &format!("set_bot_alert:{}:auto_speak", bot.id)),
    ];
    let on = [a.needs_you, a.reports, a.failures, a.done].iter().filter(|x| **x).count();
    Some(
        accordion("Voice & Alerts", [section("VOICE", voice_rows), section("DESKTOP NOTIFICATIONS", rows)])
            .icon("bell")
            .subtitle(&format!("{on} of 4 alerts on"))
            .footer("What this bot shows on your desktop.")
            .expanded_if((cx.is_open)("alerts", keys))
            .on_change("profile_toggle_sec:alerts"),
    )
}

/// The bot's caps from the Usage fields; an empty field clears its cap.
pub fn parse_cap(raw: &str) -> Result<Option<f64>, String> {
    let t = raw.trim().trim_start_matches('$');
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0).map(|v| (v > 0.0).then_some(v)).ok_or_else(|| format!("“{raw}” isn't an amount in USD."))
}

/// Whether a library action's path may be touched for this bot.
pub fn library_target(state: &AppState, bot_id: &str, path: &str) -> Option<PathBuf> {
    let bot = state.bot(bot_id)?;
    let p = PathBuf::from(path);
    (p.is_file() && in_library(state, bot, &p)).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::test_support::store;
    use crate::state::Screen;
    use crate::store::roster::{may_reach, BotAlerts, BotRole};

    #[test]
    fn who_may_reach_a_bot_is_its_own_list_and_its_chief() {
        let bot = |id: &str, dept: &str| BotConfig { id: id.into(), name: id.into(), department: dept.into(), ..BotConfig::default() };
        let mut vera = bot("vera", "Eng");
        let nib = bot("nib", "Eng");
        let ops = bot("ops", "Ops");
        let mut chief = bot("cos", "Eng");
        chief.role = BotRole::ChiefOfStaff;
        assert!(may_reach(&nib, &vera) && may_reach(&ops, &vera), "everyone by default");
        vera.reachable_by = Some(vec!["nib".into()]);
        assert!(may_reach(&nib, &vera));
        assert!(!may_reach(&ops, &vera), "not on its list");
        assert!(may_reach(&chief, &vera), "its department's Chief always may");
        let mut picky = nib.clone();
        picky.allowed_peers = Some(Vec::new());
        assert!(!may_reach(&picky, &vera), "the caller's own list still counts");
    }

    #[test]
    fn alerts_decide_what_shows_on_the_desktop() {
        let a = BotAlerts::default();
        assert!(a.desktop("approval", true) && a.desktop("failure", true));
        assert!(!a.desktop("report", false), "reports stay off the desktop by default");
        assert!(a.desktop("done", true) && !a.desktop("done", false), "done shows only when its chat isn't open");
        let quiet = BotAlerts { needs_you: false, reports: true, failures: false, done: false };
        assert!(!quiet.desktop("approval", true) && !quiet.desktop("failure", true) && !quiet.desktop("done", true));
        assert!(quiet.desktop("report", false));
    }

    #[test]
    fn caps_are_amounts_or_empty() {
        assert_eq!(parse_cap(" $5.50 "), Ok(Some(5.5)));
        assert_eq!(parse_cap(""), Ok(None));
        assert_eq!(parse_cap("0"), Ok(None));
        assert!(parse_cap("lots").is_err() && parse_cap("-1").is_err());
    }

    #[test]
    fn the_library_lists_the_bots_work_and_only_that() {
        let (store, dir) = store("library");
        let state = AppState::new(store.clone());
        let bot = state.bot("code-reviewer").unwrap().clone();
        let cwd = PathBuf::from(state.bot_cwd(&bot.id));
        std::fs::create_dir_all(cwd.join("out")).unwrap();
        std::fs::write(cwd.join("out/report.md"), "# Report").unwrap();
        std::fs::create_dir_all(cwd.join("node_modules/x")).unwrap();
        std::fs::write(cwd.join("node_modules/x/index.js"), "").unwrap();
        let files = library_files(&state, &bot);
        let names: Vec<&str> = files.iter().map(|f| f.shown.as_str()).collect();
        assert!(names.iter().any(|n| n.ends_with("report.md")), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("node_modules") || *n == "bot.json" || *n == "SOUL.md"), "{names:?}");
        assert!(library_target(&state, &bot.id, cwd.join("out/report.md").to_str().unwrap()).is_some());
        let outside = dir.join("elsewhere.txt");
        std::fs::write(&outside, "x").unwrap();
        assert!(library_target(&state, &bot.id, outside.to_str().unwrap()).is_none(), "nothing outside its folders");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_new_profile_sections_draw_open() {
        let (store, dir) = store("profile-more");
        let mut state = AppState::new(store);
        let id = "chief-of-staff".to_string();
        for sec in ["overview", "usage", "library", "visibility", "alerts"] {
            state.profile_open_sections.insert(sec.into());
        }
        state.screen = Screen::Profile { bot_id: id.clone() };
        let json = crate::view::render_root(&state).to_json().to_string();
        for want in ["Overview", "RECENT CHANGES", "System prompt (", "Usage", "Save Caps", "Library", "Visibility", "Show in the sidebar", "Voice & Alerts", "When it needs you"] {
            assert!(json.contains(want), "Profile doesn't show {want:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
