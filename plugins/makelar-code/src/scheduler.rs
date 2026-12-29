//! Scheduled / recurring background tasks for Makelar Code.
//!
//! Persists cron schedules in `<data_dir>/schedules.json` with a zero-dependency
//! 5-field cron evaluator (`min hour dom month dow`) and run history log.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct RunLog {
    pub at: u64,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub cron: String,
    /// Optional timezone override: empty/\"local\" uses local machine time,
    /// \"UTC\" uses UTC, or fixed offset like \"+07:00\" / \"-05:00\".
    pub timezone: String,
    pub workspace: String,
    pub engine: String,
    pub prompt: String,
    pub auto_worktree: bool,
    pub max_budget_usd: f64,
    pub enabled: bool,
    pub last_run_at: u64,
    pub last_status: String,
    pub history: Vec<RunLog>,
    /// Where runs go: `new` a new chat each run, `thread` one
    /// chat that carries on, `fresh` one chat with a new session each run.
    pub destination: String,
    /// For `thread` while its chat works: `queue` waits for the turn to
    /// end, `steer` hands it to an engine that takes messages mid-turn.
    pub delivery: String,
    /// A shell command run before a timed run; anything but exit 0 skips
    /// the run without spending tokens.
    pub gate_script: String,
    /// The chat `thread` / `fresh` runs go to, once the first one started.
    pub thread_id: String,
    /// The model runs start with ("" for an engine whose model comes from
    /// its own settings); kept when the picker's choice changes later.
    pub model: String,
}

impl Schedule {
    /// One chat for every run (`thread` or `fresh`).
    pub fn one_thread(&self) -> bool {
        matches!(self.destination.as_str(), DEST_THREAD | DEST_FRESH)
    }
}

pub const DEST_NEW: &str = "new";
pub const DEST_THREAD: &str = "thread";
pub const DEST_FRESH: &str = "fresh";
pub const DELIVERY_QUEUE: &str = "queue";
pub const DELIVERY_STEER: &str = "steer";

pub fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join("schedules.json")
}

pub fn load(data_dir: &Path) -> Vec<Schedule> {
    let Ok(raw) = fs::read_to_string(store_path(data_dir)) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str()?.to_string();
            let history = item["history"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|h| RunLog {
                    at: h["at"].as_u64().unwrap_or(0),
                    status: h["status"].as_str().unwrap_or_default().to_string(),
                    summary: h["summary"].as_str().unwrap_or_default().to_string(),
                })
                .collect();
            Some(Schedule {
                id,
                name: item["name"].as_str().unwrap_or("Scheduled Task").to_string(),
                cron: item["cron"].as_str().unwrap_or("0 9 * * *").to_string(),
                timezone: item["timezone"].as_str().unwrap_or_default().to_string(),
                workspace: item["workspace"].as_str().unwrap_or_default().to_string(),
                engine: item["engine"].as_str().unwrap_or("claude").to_string(),
                prompt: item["prompt"].as_str().unwrap_or_default().to_string(),
                auto_worktree: item["autoWorktree"].as_bool().unwrap_or(true),
                max_budget_usd: item["maxBudgetUsd"].as_f64().unwrap_or(2.0),
                enabled: item["enabled"].as_bool().unwrap_or(true),
                last_run_at: item["lastRunAt"].as_u64().unwrap_or(0),
                last_status: item["lastStatus"].as_str().unwrap_or_default().to_string(),
                history,
                destination: one_of(&item["destination"], &[DEST_NEW, DEST_THREAD, DEST_FRESH]),
                delivery: one_of(&item["delivery"], &[DELIVERY_QUEUE, DELIVERY_STEER]),
                gate_script: item["gateScript"].as_str().unwrap_or_default().to_string(),
                thread_id: item["threadId"].as_str().unwrap_or_default().to_string(),
                model: item["model"].as_str().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

pub fn save(data_dir: &Path, list: &[Schedule]) -> Result<(), String> {
    let path = store_path(data_dir);
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let arr: Vec<Value> = list
        .iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "cron": s.cron,
                "timezone": s.timezone,
                "workspace": s.workspace,
                "engine": s.engine,
                "prompt": s.prompt,
                "autoWorktree": s.auto_worktree,
                "maxBudgetUsd": s.max_budget_usd,
                "enabled": s.enabled,
                "lastRunAt": s.last_run_at,
                "lastStatus": s.last_status,
                "history": s.history.iter().map(|h| json!({ "at": h.at, "status": h.status, "summary": h.summary })).collect::<Vec<_>>(),
                "destination": s.destination,
                "delivery": s.delivery,
                "gateScript": s.gate_script,
                "threadId": s.thread_id,
                "model": s.model,
            })
        })
        .collect();
    let bytes = serde_json::to_string_pretty(&arr).map_err(|e| e.to_string())?;
    fs::write(&path, bytes).map_err(|e| format!("write schedules: {e}"))
}

/// `v` when it's one of `allowed`, else the first of them.
pub fn one_of(v: &Value, allowed: &[&str]) -> String {
    v.as_str().filter(|x| allowed.contains(x)).unwrap_or(allowed[0]).to_string()
}

/// Remembers the chat a one-thread schedule's runs go to.
pub fn bind_thread(data_dir: &Path, schedule_id: &str, session: &str) {
    let mut list = load(data_dir);
    let Some(sc) = list.iter_mut().find(|s| s.id == schedule_id) else { return };
    if !sc.one_thread() || sc.thread_id == session {
        return;
    }
    sc.thread_id = session.to_string();
    let _ = save(data_dir, &list);
}

#[derive(Debug, PartialEq)]
pub enum Gate {
    Passed,
    /// The script said no (its exit code, if it had one).
    Skipped(Option<i32>),
    /// The script couldn't run or finish.
    Failed(String),
}

pub const GATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Runs a gate script in `cwd` (`sh -c`, `cmd /c` on Windows), stopping it
/// after `timeout`.
pub fn run_gate(script: &str, cwd: &Path, timeout: std::time::Duration) -> Gate {
    use std::process::{Command, Stdio};
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd.exe");
        c.args(["/d", "/s", "/c", script]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    };
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    let mut child = match cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(c) => c,
        Err(e) => return Gate::Failed(format!("Gate script could not run: {e}")),
    };
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return if status.success() { Gate::Passed } else { Gate::Skipped(status.code()) },
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Gate::Failed(format!("Gate script timed out after {} s.", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(e) => return Gate::Failed(format!("Gate script could not run: {e}")),
        }
    }
}

pub fn validate_cron(expr: &str) -> Result<(), String> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err("Cron expression must have 5 fields (min hour day month weekday), e.g. '0 9 * * 1-5'.".into());
    }
    let bounds = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
    for (f, (lo, hi)) in fields.iter().zip(bounds) {
        if !field_valid(f, lo, hi) {
            return Err(format!("Invalid cron field “{f}” (expected {lo}-{hi})."));
        }
    }
    Ok(())
}

/// Returns true if 5-field cron `expr` matches Unix timestamp `now_secs` in the
/// local machine timezone and has not already run within the same minute.
#[cfg(test)]
pub fn is_due(expr: &str, now_secs: u64, last_run_at: u64) -> bool {
    is_due_with_tz(expr, now_secs, last_run_at, "")
}

/// Returns true if 5-field cron `expr` matches `now_secs` under `timezone`
/// (`""`/`"local"` = local offset, `"UTC"` = 0, `"+HH:MM"`/`"-HH:MM"` = fixed offset).
pub fn is_due_with_tz(expr: &str, now_secs: u64, last_run_at: u64, timezone: &str) -> bool {
    if now_secs / 60 == last_run_at / 60 && last_run_at > 0 {
        return false;
    }
    let offset = resolve_tz_offset_secs(timezone);
    let (min, hour, dom, month, dow) = unix_to_cron_parts_with_offset(now_secs, offset);
    cron_matches(expr, min, hour, dom, month, dow)
}

/// Parses a timezone label (`"UTC"`, `"Z"`, `"+07:00"`, `"-0530"`, `"+7"`) into
/// seconds east of UTC. Returns `None` for empty / `"local"` / unrecognised strings.
pub fn parse_tz_offset_secs(tz: &str) -> Option<i64> {
    let t = tz.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("local") {
        return None;
    }
    if t.eq_ignore_ascii_case("utc") || t.eq_ignore_ascii_case("gmt") || t.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let t = t.strip_prefix("UTC").or_else(|| t.strip_prefix("utc")).unwrap_or(t).trim();
    let (sign, rest) = if let Some(r) = t.strip_prefix('+') {
        (1i64, r)
    } else if let Some(r) = t.strip_prefix('-') {
        (-1i64, r)
    } else {
        return None;
    };
    let (hours, mins) = if let Some((h, m)) = rest.split_once(':') {
        (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
    } else if rest.len() == 4 {
        (rest[..2].parse::<i64>().ok()?, rest[2..].parse::<i64>().ok()?)
    } else if rest.len() <= 2 {
        (rest.parse::<i64>().ok()?, 0)
    } else {
        return None;
    };
    if hours > 14 || mins >= 60 {
        return None;
    }
    Some(sign * (hours * 3600 + mins * 60))
}

/// Detects the machine's current local UTC offset in seconds (cached once per
/// process, zero unsafe code).
pub fn local_utc_offset_secs() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        #[cfg(unix)]
        {
            if let Ok(out) = std::process::Command::new("date").arg("+%z").output() {
                if let Ok(s) = std::str::from_utf8(&out.stdout) {
                    if let Some(secs) = parse_tz_offset_secs(s) {
                        return secs;
                    }
                }
            }
        }
        #[cfg(windows)]
        {
            if let Ok(out) = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-Command", "[int][System.TimeZoneInfo]::Local.GetUtcOffset([DateTime]::Now).TotalSeconds"])
                .output()
            {
                if let Ok(s) = std::str::from_utf8(&out.stdout) {
                    if let Ok(secs) = s.trim().parse::<i64>() {
                        return secs;
                    }
                }
            }
        }
        0
    })
}

pub fn resolve_tz_offset_secs(timezone: &str) -> i64 {
    parse_tz_offset_secs(timezone).unwrap_or_else(local_utc_offset_secs)
}

/// Builds a git-safe worktree name for a scheduled run, e.g. `sched-daily-audit-1700000040`.
pub fn worktree_slug(name: &str, now_secs: u64) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 28 {
            break;
        }
    }
    let clean = slug.trim_matches('-');
    let base = if clean.is_empty() { "task" } else { clean };
    format!("sched-{base}-{now_secs}")
}

/// Records the outcome of a scheduled task execution (`ok`, `failed`,
/// `budget_exceeded`) in `<data_dir>/schedules.json`, retaining up to 20 runs.
pub fn record_completion(data_dir: &Path, schedule_id: &str, status: &str, summary: &str) {
    let mut list = load(data_dir);
    let Some(sc) = list.iter_mut().find(|s| s.id == schedule_id) else { return };
    let now = now_secs();
    sc.last_status = status.to_string();
    let short_summary: String = summary.lines().next().unwrap_or(summary).trim().chars().take(160).collect();
    sc.history.push(RunLog {
        at: now,
        status: status.to_string(),
        summary: if short_summary.is_empty() { sc.name.clone() } else { short_summary },
    });
    if sc.history.len() > 20 {
        let drop_n = sc.history.len() - 20;
        sc.history.drain(0..drop_n);
    }
    let _ = save(data_dir, &list);
}

/// Shows `status` on schedule `schedule_id` without adding a history row:
/// a gate that said no every 15 minutes would push the real runs out.
pub fn set_status(data_dir: &Path, schedule_id: &str, status: &str) {
    let mut list = load(data_dir);
    let Some(sc) = list.iter_mut().find(|s| s.id == schedule_id) else { return };
    sc.last_status = status.to_string();
    let _ = save(data_dir, &list);
}

pub fn cron_matches(expr: &str, min: u32, hour: u32, dom: u32, month: u32, dow: u32) -> bool {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    field_matches(fields[0], min, 0, 59)
        && field_matches(fields[1], hour, 0, 23)
        && field_matches(fields[2], dom, 1, 31)
        && field_matches(fields[3], month, 1, 12)
        && (field_matches(fields[4], dow, 0, 7) || (dow == 0 && field_matches(fields[4], 7, 0, 7)))
}

fn field_valid(field: &str, lo: u32, hi: u32) -> bool {
    field.split(',').all(|part| {
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => (b, s.parse::<u32>().ok().filter(|&n| n > 0)),
            None => (part, Some(1)),
        };
        if step.is_none() {
            return false;
        }
        if base == "*" {
            return true;
        }
        if let Some((a, b)) = base.split_once('-') {
            matches!((a.parse::<u32>(), b.parse::<u32>()), (Ok(x), Ok(y)) if x >= lo && y <= hi && x <= y)
        } else {
            matches!(base.parse::<u32>(), Ok(x) if x >= lo && x <= hi)
        }
    })
}

fn field_matches(field: &str, val: u32, lo: u32, hi: u32) -> bool {
    field.split(',').any(|part| {
        let (base, step) = match part.split_once('/') {
            Some((b, s)) => match s.parse::<u32>() {
                Ok(n) if n > 0 => (b, n),
                _ => return false,
            },
            None => (part, 1),
        };
        if base == "*" {
            return (val - lo).is_multiple_of(step);
        }
        if let Some((a, b)) = base.split_once('-') {
            let (Ok(x), Ok(y)) = (a.parse::<u32>(), b.parse::<u32>()) else { return false };
            val >= x && val <= y && x >= lo && y <= hi && (val - x).is_multiple_of(step)
        } else if let Ok(x) = base.parse::<u32>() {
            val == x && x >= lo && x <= hi
        } else {
            false
        }
    })
}

/// Converts Unix timestamp (seconds) to `(minute, hour, day, month, weekday 0=Sun..6=Sat)` UTC.
#[expect(dead_code, reason = "kept for showing a run time as cron fields")]
pub fn unix_to_cron_parts(secs: u64) -> (u32, u32, u32, u32, u32) {
    unix_to_cron_parts_with_offset(secs, 0)
}

/// Converts Unix timestamp (seconds) shifted by `offset_secs` east of UTC into
/// `(minute, hour, day, month, weekday 0=Sun..6=Sat)`.
pub fn unix_to_cron_parts_with_offset(secs: u64, offset_secs: i64) -> (u32, u32, u32, u32, u32) {
    let shifted = (secs as i64).saturating_add(offset_secs);
    let days = shifted.div_euclid(86_400);
    let rem = shifted.rem_euclid(86_400) as u32;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let dow = ((days + 4).rem_euclid(7)) as u32;
    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dom = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (min, hour, dom, month, dow)
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn to_json(list: &[Schedule]) -> Value {
    Value::Array(
        list.iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "name": s.name,
                    "cron": s.cron,
                    "timezone": s.timezone,
                    "workspace": s.workspace,
                    "engine": s.engine,
                    "prompt": s.prompt,
                    "enabled": s.enabled,
                    "autoWorktree": s.auto_worktree,
                    "maxBudgetUsd": s.max_budget_usd,
                    "lastRunAt": s.last_run_at,
                    "lastStatus": s.last_status,
                    "runs": s.history.len(),
                    "destination": s.destination,
                    "delivery": s.delivery,
                    "gateScript": s.gate_script,
                    "model": s.model,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_evaluates_cron_expressions() {
        assert!(validate_cron("*/15 9-17 * * 1-5").is_ok());
        assert!(validate_cron("bad cron").is_err());
        assert!(validate_cron("60 * * * *").is_err());
        assert!(cron_matches("*/15 9-17 * * 1-5", 30, 10, 8, 12, 2));
        assert!(!cron_matches("*/15 9-17 * * 1-5", 31, 10, 8, 12, 2));
        assert!(!cron_matches("*/15 9-17 * * 1-5", 30, 10, 8, 12, 0));
        // Deduplicates within the same minute
        let t = 1_700_000_040; // exact minute boundary
        assert!(is_due("* * * * *", t, 0));
        assert!(!is_due("* * * * *", t + 10, t));
        assert!(is_due("* * * * *", t + 65, t));
    }

    #[test]
    fn persists_and_reloads_schedules() {
        let dir = std::env::temp_dir().join(format!("makelar-sched-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let list = vec![Schedule {
            id: "s1".into(),
            name: "Daily Dependency Audit".into(),
            cron: "0 9 * * 1-5".into(),
            timezone: "+07:00".into(),
            workspace: "/ws".into(),
            engine: "claude".into(),
            prompt: "Run cargo audit and report findings".into(),
            auto_worktree: true,
            max_budget_usd: 2.0,
            enabled: true,
            last_run_at: 0,
            last_status: String::new(),
            history: Vec::new(),
            destination: DEST_THREAD.into(),
            delivery: DELIVERY_STEER.into(),
            gate_script: "test -f flag".into(),
            thread_id: String::new(),
            model: "gpt-5-codex".into(),
        }];
        save(&dir, &list).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "Daily Dependency Audit");
        assert_eq!(loaded[0].timezone, "+07:00");
        assert_eq!((loaded[0].destination.as_str(), loaded[0].delivery.as_str(), loaded[0].gate_script.as_str()), (DEST_THREAD, DELIVERY_STEER, "test -f flag"));
        bind_thread(&dir, "s1", "sess-1");
        assert_eq!(load(&dir)[0].thread_id, "sess-1");
        assert_eq!(load(&dir)[0].model, "gpt-5-codex");
        record_completion(&dir, "s1", "ok", "All clear\nMore details");
        let after = load(&dir);
        assert_eq!(after[0].last_status, "ok");
        assert_eq!(after[0].history.len(), 1);
        assert_eq!(after[0].history[0].summary, "All clear");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_schedules_go_to_a_new_chat_and_queue() {
        let dir = std::env::temp_dir().join(format!("makelar-sched-old-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(store_path(&dir), r#"[{"id":"a","cron":"0 9 * * *","destination":"elsewhere"}]"#).unwrap();
        let sc = &load(&dir)[0];
        assert_eq!((sc.destination.as_str(), sc.delivery.as_str()), (DEST_NEW, DELIVERY_QUEUE));
        assert!(!sc.one_thread());
        // A new-chat schedule has no chat to remember.
        bind_thread(&dir, "a", "sess");
        assert_eq!(load(&dir)[0].thread_id, "");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn gate_scripts_pass_skip_or_fail() {
        let dir = std::env::temp_dir();
        let t = std::time::Duration::from_secs(5);
        assert_eq!(run_gate("exit 0", &dir, t), Gate::Passed);
        assert_eq!(run_gate("exit 3", &dir, t), Gate::Skipped(Some(3)));
        assert!(matches!(run_gate("sleep 5", &dir, std::time::Duration::from_millis(300)), Gate::Failed(m) if m.contains("timed out")));
    }

    #[test]
    fn evaluates_cron_with_timezone_offset_and_slugs_worktree() {
        assert_eq!(parse_tz_offset_secs("UTC"), Some(0));
        assert_eq!(parse_tz_offset_secs("+07:00"), Some(7 * 3600));
        assert_eq!(parse_tz_offset_secs("-0530"), Some(-(5 * 3600 + 1800)));
        assert_eq!(parse_tz_offset_secs("local"), None);
        // 2026-12-09 02:00:00 UTC == 2026-12-09 09:00:00 +07:00
        let utc_ts: u64 = 1_796_781_600;
        let (m_utc, h_utc, ..) = unix_to_cron_parts_with_offset(utc_ts, 0);
        let (m_wib, h_wib, ..) = unix_to_cron_parts_with_offset(utc_ts, 7 * 3600);
        assert_eq!((m_utc, h_utc), (0, 2));
        assert_eq!((m_wib, h_wib), (0, 9));
        assert!(is_due_with_tz("0 9 * * *", utc_ts, 0, "+07:00"));
        assert!(!is_due_with_tz("0 9 * * *", utc_ts, 0, "UTC"));
        assert_eq!(worktree_slug("Daily Security Audit!", 12345), "sched-daily-security-audit-12345");
    }
}
