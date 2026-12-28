//! Today: what the bots
//! finished in a window, what only the person can fix, and an estimate of
//! the time it saved, computed on each read from the transcripts and routine
//! runs already kept. No model, no new records.

use std::collections::BTreeMap;

use korupsi_plugin_sdk::view::*;

use crate::state::AppState;
use crate::store::routines::{self, RunStatus};
use crate::store::transcript::{DelegationStatus, EntryKind};
use crate::store::now_secs;

/// What one finished connected-app call was, for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    EmailRead,
    Draft,
    EmailSent,
    Message,
    Doc,
    Lead,
    Other,
}

impl Outcome {
    /// Minutes a person usually spends on one by hand:
    /// time saved is their sum, an estimate, never a measurement.
    pub fn minutes(self) -> u64 {
        match self {
            Self::EmailRead => 2,
            Self::Draft => 5,
            Self::EmailSent => 4,
            Self::Message => 2,
            Self::Doc => 10,
            Self::Lead => 3,
            Self::Other => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::EmailRead => "emails read or sorted",
            Self::Draft => "drafts written",
            Self::EmailSent => "emails sent",
            Self::Message => "messages posted",
            Self::Doc => "documents written",
            Self::Lead => "leads and records",
            Self::Other => "other app actions",
        }
    }
}

const EMAIL_APPS: &[&str] = &["GMAIL", "OUTLOOK", "ZOHOMAIL", "AGENTMAIL", "SENDGRID", "RESEND", "POSTMARK", "MAILGUN", "FASTMAIL"];
const CHAT_APPS: &[&str] = &["SLACK", "DISCORD", "TELEGRAM", "WHATSAPP", "TEAMS", "MICROSOFTTEAMS", "MATTERMOST"];
const DOC_APPS: &[&str] = &["NOTION", "GOOGLEDOCS", "GOOGLESHEETS", "GOOGLESLIDES", "GOOGLEDRIVE", "CONFLUENCE", "CODA", "DROPBOX", "ONEDRIVE", "AIRTABLE", "WORDPRESS", "OBSIDIAN"];
const CRM_APPS: &[&str] = &["HUBSPOT", "SALESFORCE", "PIPEDRIVE", "ATTIO", "CLOSE", "APOLLO", "HUNTER", "CLEARBIT"];
/// Korupsi Bot's own servers and tools: coordination, never an outcome.
const OWN_SERVERS: &[&str] = &["korupsi_bot", "korupsi", "browser", "computer"];
const READ: &[&str] = &["GET", "LIST", "FETCH", "SEARCH", "READ", "FIND", "RETRIEVE", "LOOKUP", "VIEW", "QUERY", "DOWNLOAD"];
const SEND: &[&str] = &["SEND", "REPLY", "RESPOND", "FORWARD", "POST"];
const WRITE: &[&str] = &["CREATE", "ADD", "UPDATE", "APPEND", "INSERT", "UPLOAD", "WRITE", "EDIT", "REPLACE", "UPSERT", "NEW", "SAVE", "PUBLISH"];
const TRIAGE: &[&str] = &["LABEL", "ARCHIVE", "MOVE", "MARK", "TRASH", "STAR", "MODIFY"];

fn words(text: &str) -> Vec<String> {
    let mut spaced = String::new();
    let mut prev_lower = false;
    for c in text.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            spaced.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        spaced.push(c);
    }
    spaced.to_uppercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// The outcome of one finished tool call, or `None` for a built-in tool
/// (Read, Bash…) or one of Korupsi Bot's own. App tools are named
/// `mcp__<server>__<action>` (an MCP server) or `APP_VERB_NOUN` (Composio).
pub fn classify(tool: &str) -> Option<Outcome> {
    let (app, action): (String, Vec<String>) = if let Some(rest) = tool.strip_prefix("mcp__") {
        let (server, action) = rest.split_once("__")?;
        if OWN_SERVERS.iter().any(|s| server.eq_ignore_ascii_case(s)) || action.is_empty() {
            return None;
        }
        let app = words(server.trim_start_matches("claude_ai_")).join("");
        let mut a = words(action);
        if a.first() == Some(&app) {
            a.remove(0);
        }
        (app, a)
    } else if tool.contains('_') && tool.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
        let mut t: Vec<String> = tool.split('_').map(str::to_string).collect();
        let app = t.remove(0);
        (app, t)
    } else {
        return None;
    };
    let has = |set: &[&str]| action.iter().any(|w| set.contains(&w.as_str()));
    let first = action.first().map(String::as_str).unwrap_or("");
    let in_app = |set: &[&str]| set.contains(&app.as_str());
    if action.iter().any(|w| w == "DRAFT" || w == "DRAFTS") {
        return Some(if has(&["SEND"]) { Outcome::EmailSent } else { Outcome::Draft });
    }
    if in_app(EMAIL_APPS) {
        if has(SEND) {
            return Some(Outcome::EmailSent);
        }
        if READ.contains(&first) || has(TRIAGE) {
            return Some(Outcome::EmailRead);
        }
    }
    if in_app(CRM_APPS) && !READ.contains(&first) {
        return Some(Outcome::Lead);
    }
    if in_app(CHAT_APPS) && has(SEND) {
        return Some(Outcome::Message);
    }
    if in_app(DOC_APPS) && !READ.contains(&first) && has(WRITE) {
        return Some(Outcome::Doc);
    }
    if READ.contains(&first) {
        return None;
    }
    Some(Outcome::Other)
}

#[derive(Debug, Default)]
pub struct TodaySummary {
    /// (when, bot name, what was asked) of each request a bot answered.
    pub finished: Vec<(u64, String, String)>,
    pub runs_done: usize,
    pub delegations_done: usize,
    pub outcomes: BTreeMap<Outcome, usize>,
    /// What only the person can do now, in words.
    pub needs_you: Vec<String>,
}

impl TodaySummary {
    pub fn minutes_saved(&self) -> u64 {
        self.outcomes.iter().map(|(o, n)| o.minutes() * *n as u64).sum()
    }
}

/// Everything since `since` (seconds).
pub fn summarize(state: &AppState, since: u64) -> TodaySummary {
    let mut out = TodaySummary::default();
    for bot in state.bots.iter().filter(|b| !b.archived) {
        if let Some(live) = state.live.get(&bot.id) {
            let mut asked: Option<&str> = None;
            for e in &live.transcript {
                match e.kind {
                    EntryKind::User if e.author == "You" => asked = Some(e.text.as_str()),
                    EntryKind::Assistant if e.done && e.timestamp_secs >= since => {
                        if let Some(q) = asked.take() {
                            out.finished.push((e.timestamp_secs, bot.name.clone(), crate::state::preview_line(q)));
                        }
                    }
                    EntryKind::ToolCall if e.done && !e.is_error && e.timestamp_secs >= since => {
                        if let Some(o) = e.tool_name.as_deref().and_then(classify) {
                            *out.outcomes.entry(o).or_default() += 1;
                        }
                    }
                    EntryKind::Delegation if e.timestamp_secs >= since && e.delegation_status == Some(DelegationStatus::Completed) => {
                        out.delegations_done += 1;
                    }
                    _ => {}
                }
            }
        }
        for run in routines::load_runs(&state.store, &bot.id) {
            let at = run.finished_secs.unwrap_or(run.created_secs);
            if at < since {
                continue;
            }
            match run.status {
                RunStatus::Completed => out.runs_done += 1,
                RunStatus::Failed => out.needs_you.push(format!("{}: automation “{}” couldn't finish", bot.name, run.routine_name)),
                _ => {}
            }
        }
        if let Some((_, false, why)) = state.engine_status.iter().find(|(k, _, _)| *k == bot.engine) {
            out.needs_you.push(format!("{}'s AI isn't ready: {why}", bot.name));
        }
    }
    for a in &state.pending_approvals {
        let who = state.bot(&a.bot_id).map_or(a.bot_id.clone(), |b| b.name.clone());
        let what = if a.questions.is_empty() { "waits for your approval" } else { "has a question for you" };
        out.needs_you.push(format!("{who} {what}: {}", crate::state::preview_line(&a.summary)));
    }
    for c in state.credential_requests.iter().filter(|c| !c.fulfilled) {
        let who = state.bot(&c.bot_id).map_or(c.bot_id.clone(), |b| b.name.clone());
        out.needs_you.push(format!("{who} needs the credential “{}”", c.secret_name));
    }
    out.finished.sort_by_key(|f| std::cmp::Reverse(f.0));
    out
}

pub fn render(state: &AppState) -> Node {
    let week = state.today_range_week;
    let now = now_secs();
    let since = if week {
        now.saturating_sub(7 * 86_400)
    } else {
        // Since local midnight.
        let offset = korupsi_plugin_sdk::sys::utc_offset_secs();
        let local = now as i64 + offset;
        (local - local.rem_euclid(86_400) - offset).max(0) as u64
    };
    let sum = summarize(state, since);
    let header = hstack([
        button("Roster", "open_roster").icon("chevron.left").borderless(),
        label("Today", "sun.max").font("headline"),
        spacer(),
        picker("today_range", "", &[("today", "Today"), ("week", "Last 7 days")])
            .picker_style("segmented")
            .value(if week { "week" } else { "today" })
            .on_change("today_range"),
    ])
    .padding(8.0)
    .spacing(6.0);

    let minutes = sum.minutes_saved();
    let saved = if minutes >= 60 { format!("{}h {}m", minutes / 60, minutes % 60) } else { format!("{minutes} min") };
    let stats = hstack([
        stat("Requests done", "checkmark.circle", &sum.finished.len().to_string()),
        stat("Automation runs", "clock", &sum.runs_done.to_string()),
        stat("Hand-offs done", "arrow.triangle.branch", &sum.delegations_done.to_string()),
        stat("Time saved (est.)", "clock", &saved),
    ])
    .spacing(8.0);

    let mut sections = vec![section("", [stats])];
    let needs: Vec<Node> = if sum.needs_you.is_empty() {
        vec![text("Nothing waits on you.").font("caption").foreground("secondary")]
    } else {
        sum.needs_you.iter().map(|n| text(n).font("caption").foreground("orange").max_lines(2)).collect()
    };
    sections.push(section("Only you can do", needs));
    if !sum.outcomes.is_empty() {
        let rows: Vec<Node> = sum
            .outcomes
            .iter()
            .map(|(o, n)| hstack([text(&format!("{n} {}", o.label())), spacer(), text(&format!("≈ {} min", o.minutes() * *n as u64)).font("caption").foreground("secondary")]))
            .collect();
        sections.push(section("Done in your apps", rows).footer("Time saved is an estimate: the minutes a person usually spends on each by hand."));
    }
    let done: Vec<Node> = if sum.finished.is_empty() {
        vec![text("Nothing finished in this window yet.").font("caption").foreground("secondary")]
    } else {
        sum.finished
            .iter()
            .take(30)
            .map(|(at, bot, what)| text(what).subtitle(&format!("{bot} · {}", crate::view::profile_more::ago(*at))).max_lines(2))
            .collect()
    };
    sections.push(section("What your bots finished", done));
    vstack([header, divider(), scroll([form(sections)]).padding(10.0)]).spacing(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_calls_become_outcomes_and_built_ins_none() {
        assert_eq!(classify("mcp__gmail__send_email"), Some(Outcome::EmailSent));
        assert_eq!(classify("GMAIL_FETCH_EMAILS"), Some(Outcome::EmailRead));
        assert_eq!(classify("GMAIL_CREATE_EMAIL_DRAFT"), Some(Outcome::Draft));
        assert_eq!(classify("mcp__notion__notion-create-pages"), Some(Outcome::Doc));
        assert_eq!(classify("mcp__slack__post_message"), Some(Outcome::Message));
        assert_eq!(classify("HUBSPOT_CREATE_CONTACT"), Some(Outcome::Lead));
        assert_eq!(classify("mcp__github__list_issues"), None, "a read is no outcome");
        assert_eq!(classify("mcp__korupsi_bot__memory_append"), None, "Korupsi Bot's own tools");
        assert_eq!(classify("Bash"), None);
        assert_eq!(classify("Read"), None);
    }

    #[test]
    fn time_saved_sums_the_outcomes() {
        let mut s = TodaySummary::default();
        s.outcomes.insert(Outcome::EmailSent, 3);
        s.outcomes.insert(Outcome::Doc, 1);
        assert_eq!(s.minutes_saved(), 3 * 4 + 10);
    }

    #[test]
    fn requests_answered_count_once_each() {
        let dir = std::env::temp_dir().join(format!("kbot-today-{}-{}", std::process::id(), now_secs()));
        let mut state = AppState::new(crate::store::Store::new(dir.clone()));
        state.bots = vec![crate::store::roster::BotConfig { id: "ada".into(), name: "Ada".into(), ..Default::default() }];
        let live = state.live.entry("ada".into()).or_default();
        live.transcript.push(crate::store::transcript::TranscriptEntry::user("u1", "You", "Draft the launch email"));
        live.transcript.push(crate::store::transcript::TranscriptEntry::assistant("a1", "Ada", "Here it is.", true));
        live.transcript.push(crate::store::transcript::TranscriptEntry::assistant("a2", "Ada", "And a shorter one.", true));
        let mut call = crate::store::transcript::TranscriptEntry::notice("t1", "Send", false);
        call.kind = EntryKind::ToolCall;
        call.tool_name = Some("mcp__gmail__send_email".into());
        call.done = true;
        live.transcript.push(call);
        let sum = summarize(&state, 0);
        assert_eq!(sum.finished.len(), 1);
        assert_eq!(sum.finished[0].2, "Draft the launch email");
        assert_eq!(sum.outcomes.get(&Outcome::EmailSent), Some(&1));
        let _ = std::fs::remove_dir_all(dir);
    }
}
