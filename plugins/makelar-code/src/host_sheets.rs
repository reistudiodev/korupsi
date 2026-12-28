//! The screens a host that draws the chrome shows as its own sheets (Vibe):
//! All Conversations' cloud sessions, Plan & Usage, the Agent Map, Send
//! Feedback (`_sheet`, for the one open: `sheet_open:<kind>` …
//! `sheet_close`), and what a rewind undoes (`_rewind`, offered by
//! `rewind_confirm:` in place of the four-button alert). The host sends
//! back the actions those screens already use.

use std::sync::Mutex;

use serde_json::{json, Value};

use crate::events::ModelUsageStats;
use crate::state::{ItemKind, State, SubagentNode, SubagentStatus};
use crate::view::format_model_display;

/// Input values carrying `sheet_value` and `rewind_value`.
pub const SHEET_VALUE: &str = "_sheet";
pub const REWIND_VALUE: &str = "_rewind";

/// The sheets, by the name the host opens them with.
pub const KINDS: &[&str] = &["history", "usage", "agents", "feedback"];

/// The sheet open now (one per panel).
static OPEN: Mutex<Option<&'static str>> = Mutex::new(None);

pub fn open(kind: &str) -> Option<&'static str> {
    let kind = KINDS.iter().copied().find(|k| *k == kind)?;
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(kind);
    Some(kind)
}

pub fn close() {
    *OPEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn shown() -> Option<&'static str> {
    *OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The values to publish now: the open sheet's, and the rewind on offer
/// (null once it's done or cancelled, so the host's sheet goes).
pub fn values(s: &State) -> Vec<(&'static str, Value)> {
    let mut values = vec![(REWIND_VALUE, rewind_value(s))];
    if let Some(kind) = shown() {
        values.push((SHEET_VALUE, sheet_value(s, kind)));
    }
    values
}

fn outcome(message: &Option<(String, bool)>) -> Value {
    message.as_ref().map_or(Value::Null, |(text, error)| json!({ "text": text, "error": error }))
}

pub fn sheet_value(s: &State, kind: &str) -> Value {
    let data = match kind {
        "history" => history(s),
        "usage" => usage(s),
        "agents" => agents(s),
        _ => json!({ "message": outcome(&s.feedback_message) }),
    };
    json!({ "kind": kind, "data": data })
}

/// All Conversations reads the conversations from `_sessions`; the cloud
/// ones come from here once asked for (`history_filter` cloud).
fn history(s: &State) -> Value {
    let sessions = s.remote_sessions.as_ref().map(|list| {
        list.iter()
            .map(|r| json!({ "id": r.id, "title": r.title, "repo": r.repo, "status": r.status, "updated": r.updated }))
            .collect::<Vec<_>>()
    });
    json!({ "cloud": { "loading": s.remote_loading, "error": s.remote_error, "sessions": sessions } })
}

fn model_card(stat: &ModelUsageStats) -> Value {
    json!({
        "model": format_model_display(&stat.model),
        "id": stat.model,
        "input": stat.input_tokens,
        "output": stat.output_tokens,
        "cacheRead": stat.cache_read_tokens,
        "cacheWrite": stat.cache_creation_tokens,
        "thinking": stat.thinking_tokens,
        "window": stat.context_window,
        "total": stat.total_tokens(),
        "cost": stat.cost_usd,
    })
}

fn usage(s: &State) -> Value {
    let q = &s.quota;
    let limit = |l: &crate::claude::QuotaLimit| {
        let used = l.used_pct.or(l.remaining_pct.map(|r| 100u8.saturating_sub(r)));
        json!({ "title": l.title, "used": used, "remaining": l.remaining_pct, "description": l.description })
    };
    let active = if !s.model.is_empty() {
        s.model.as_str()
    } else {
        s.custom_model.as_deref().unwrap_or(s.chosen_model.as_str())
    };
    json!({
        "plan": q.plan_name,
        "hint": q.upgrade_hint,
        "refreshed": q.last_refreshed,
        "refreshing": s.refreshing_usage,
        "extra": { "enabled": q.extra_usage_enabled, "disclaimer": q.extra_usage_disclaimer },
        "credits": outcome(&s.credits_message),
        "limits": [limit(&q.five_hour), limit(&q.weekly)],
        "breakdown": q.weekly_breakdown.iter().map(|(name, pct)| json!([name, pct])).collect::<Vec<_>>(),
        "active": format_model_display(active),
        "cost": s.total_cost_usd,
        "session": s.session_model_usage.iter().map(model_card).collect::<Vec<_>>(),
        "workspace": s.workspace_model_usage.iter().map(model_card).collect::<Vec<_>>(),
        "offers": { "credits": s.caps.allows("usage_credits") },
        // Claude's show above, as meters; every other engine's below them.
        "engines": engines(s),
        "enginesLoading": s.engine_limits_loading || s.agy_usage_loading,
        // For a host older than `engines`.
        "quotas": crate::view::quota_lines(s).into_iter().filter(|(name, _)| !name.starts_with("Claude")).collect::<Vec<_>>(),
        "dashboard": dashboard(s),
    })
}

/// Each other engine's plan limits: Antigravity's as agy reported them,
/// the rest as their services did (`engine_limits`).
fn engines(s: &State) -> Vec<Value> {
    let mut out: Vec<Value> = s.agy_usage.iter().filter(|u| !s.agy_api_key || u.is_ok()).map(|u| crate::engine_limits::from_agy(u).to_json()).collect();
    out.extend(s.engine_limits.iter().flatten().map(|e| e.to_json()));
    out
}

/// Every engine's recorded turns (the panel's All Engines section): the
/// totals of each span, cost per day over the chosen one (`usage_span:`),
/// and its costliest engines and models.
fn dashboard(s: &State) -> Value {
    use crate::meter::{dashboard, sparkline, DASHBOARD_PERIODS};
    let Some(dir) = s.data_dir.as_deref() else { return Value::Null };
    let span = if s.usage_span == 0 { 30 } else { s.usage_span };
    let d = dashboard(std::path::Path::new(dir), None, crate::session_meta::now(), span);
    let totals = |t: &crate::meter::Totals| json!({ "turns": t.turns, "tokens": t.tokens(), "cost": t.cost_usd, "cached": t.cache_hit() });
    let per_day: Vec<u64> = d.days.iter().map(|(_, t)| (t.cost_usd * 10_000.0) as u64 + if t.cost_usd == 0.0 { t.tokens() / 1000 } else { 0 }).collect();
    let engine_name = |id: &str| crate::agent::kind::EngineKind::from_id(id).map(|k| k.label().to_string()).unwrap_or_else(|| id.to_owned());
    json!({
        "span": span,
        "spans": DASHBOARD_PERIODS.iter().map(|(label, days)| json!([label, days])).collect::<Vec<_>>(),
        "periods": d.periods.iter().map(|(label, t)| json!({ "label": label, "totals": totals(t) })).collect::<Vec<_>>(),
        "days": d.days.len(),
        "trend": if per_day.iter().any(|v| *v > 0) { sparkline(&per_day) } else { String::new() },
        "engines": d.engines.iter().map(|(id, t)| json!({ "name": engine_name(id), "totals": totals(t) })).collect::<Vec<_>>(),
        "models": d.models.iter().take(6).map(|(m, t)| json!({ "name": format_model_display(m), "totals": totals(t) })).collect::<Vec<_>>(),
    })
}

fn agents(s: &State) -> Value {
    let agents: Vec<Value> = s
        .subagents
        .iter()
        .map(|a| {
            let steps = s.subagent_steps.get(&a.id).cloned().unwrap_or_default();
            json!({
                "id": a.id, "name": a.name, "description": a.description, "model": subagent_model(s, a),
                "status": subagent_status(a), "started": a.started_at, "seconds": a.duration_secs, "tokens": a.tokens,
                "prompt": a.prompt, "steps": steps, "output": a.output,
            })
        })
        .collect();
    json!({
        "root": {
            "title": s.conversation_title(),
            "model": if s.model.is_empty() { s.engine.label().to_string() } else { format_model_display(&s.model) },
            "tokens": s.context_tokens,
        },
        "agents": agents,
    })
}

pub(crate) fn subagent_status(a: &SubagentNode) -> &'static str {
    match a.status {
        SubagentStatus::Running => "running",
        SubagentStatus::Success => "done",
        SubagentStatus::Failed => "failed",
    }
}

/// The model a subagent runs on, as people say it ("Haiku 5.5"): the one
/// it asked for ("haiku"), else the chat's.
pub(crate) fn subagent_model(s: &State, a: &SubagentNode) -> String {
    let asked = a.model.as_deref().filter(|m| *m != "inherit");
    let id = asked.unwrap_or(&s.model);
    let family = id.to_ascii_lowercase();
    s.model_options()
        .into_iter()
        .filter(|(m, _)| m != "default")
        .find(|(m, label)| m == id || label.to_ascii_lowercase().starts_with(&family))
        .map(|(_, label)| label)
        .unwrap_or_else(|| id.trim_start_matches("claude-").to_string())
}

/// What rewinding to user message `s.rewind_offer` undoes: the turns after
/// it, and each file the agent changed since, put back as it was (or
/// removed, when the agent created it). Null when no rewind is on offer.
pub fn rewind_value(s: &State) -> Value {
    let Some(id) = s.rewind_offer.as_deref() else { return Value::Null };
    let Some(start) = s.items.iter().position(|i| i.id == id) else { return Value::Null };
    let message = match &s.items[start].kind {
        ItemKind::User { text, .. } => text.chars().take(160).collect::<String>(),
        _ => return Value::Null,
    };
    let later = &s.items[start + 1..];
    let turns = later.iter().filter(|i| matches!(i.kind, ItemKind::User { .. })).count();
    let mut files: Vec<(String, bool)> = Vec::new();
    let mut git = false;
    for item in &s.items[start..] {
        if let ItemKind::User { checkpoint: Some(cp), .. } = &item.kind {
            git |= cp.git_hash.is_some();
            let mut paths: Vec<(&String, &Option<String>)> = cp.file_snapshots.iter().collect();
            paths.sort();
            for (path, before) in paths {
                if !files.iter().any(|(p, _)| p == path) {
                    files.push((path.clone(), before.is_none()));
                }
            }
        }
    }
    let root = s.workspace.as_deref().map(|w| format!("{}/", w.trim_end_matches('/')));
    let files: Vec<Value> = files
        .into_iter()
        .map(|(path, created)| {
            let relative = root.as_deref().and_then(|r| path.strip_prefix(r)).unwrap_or(&path).to_string();
            json!({ "path": path, "relative": relative, "action": if created { "remove" } else { "restore" } })
        })
        .collect();
    json!({
        "item": id,
        "message": message,
        "turns": turns,
        "replies": !later.is_empty(),
        "files": files,
        "git": git,
        "running": s.running,
        "offers": { "conversation": s.caps.allows("rewind_conv") },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Item;

    fn user(id: &str, text: &str, checkpoint: Option<crate::checkpoint::Checkpoint>) -> Item {
        Item { id: id.into(), kind: ItemKind::User { text: text.into(), images: vec![], at: 0.0, checkpoint } }
    }

    #[test]
    fn a_rewind_lists_the_turns_and_files_it_undoes() {
        let mut s = State::default();
        s.workspace = Some("/ws".into());
        assert!(rewind_value(&s).is_null(), "nothing on offer");
        let mut first = crate::checkpoint::Checkpoint::new(Some("abc".into()));
        first.file_snapshots.insert("/ws/src/a.rs".into(), Some("old".into()));
        let mut second = crate::checkpoint::Checkpoint::new(None);
        second.file_snapshots.insert("/ws/src/new.rs".into(), None);
        second.file_snapshots.insert("/ws/src/a.rs".into(), Some("newer".into()));
        s.items = vec![user("i0", "Fix the login", Some(first)), user("i1", "Now tests", Some(second))];
        s.rewind_offer = Some("i0".into());
        let value = rewind_value(&s);
        assert_eq!(value["message"], "Fix the login");
        assert_eq!(value["turns"], 1, "the later message goes");
        assert_eq!(value["git"], true);
        assert_eq!(value["files"][0]["relative"], "src/a.rs");
        assert_eq!(value["files"][0]["action"], "restore");
        assert_eq!(value["files"][1]["action"], "remove", "created after: removed");
        assert_eq!(value["files"].as_array().map(Vec::len), Some(2), "each file once");
    }

    #[test]
    fn only_the_open_sheets_value_is_published() {
        let s = State::default();
        close();
        assert_eq!(values(&s).iter().map(|(k, _)| *k).collect::<Vec<_>>(), [REWIND_VALUE]);
        assert!(open("nonsense").is_none());
        open("usage");
        let all = values(&s);
        assert_eq!(all[1].0, SHEET_VALUE);
        assert_eq!(all[1].1["kind"], "usage");
        assert_eq!(all[1].1["data"]["limits"].as_array().map(Vec::len), Some(2));
        close();
    }

    #[test]
    fn the_agent_map_says_how_each_subagent_went() {
        let mut s = State::default();
        s.subagents = vec![crate::state::SubagentNode {
            id: "t1".into(),
            name: "Explore".into(),
            prompt: "Find the auth code".into(),
            description: String::new(),
            model: None,
            started_at: None,
            status: SubagentStatus::Failed,
            duration_secs: Some(12.0),
            tokens: 900,
            output: None,
        }];
        let value = sheet_value(&s, "agents");
        assert_eq!(value["data"]["agents"][0]["status"], "failed");
        assert_eq!(value["data"]["root"]["model"], "Claude Code");
    }
}

