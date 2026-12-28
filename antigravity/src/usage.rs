//! What's left of the account's quota and AI credits, as agy reports them:
//! `agy -p /quota` and `agy -p /credits` print one tab-separated record per
//! line.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::agy::Install;

/// How long one `agy -p /…` may take.
const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub struct UsageLimit {
    /// "Gemini Models", "Claude and GPT models".
    pub group: String,
    /// "Weekly Limit Remaining", "Five Hour Limit Remaining".
    pub title: String,
    pub remaining_pct: u8,
    /// Unix seconds of the full refresh; None when nothing is used.
    pub resets_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Usage {
    pub limits: Vec<UsageLimit>,
    /// "0", as agy prints the remaining credits.
    pub credits: Option<String>,
    pub upgrade_url: Option<String>,
}

impl UsageLimit {
    /// The line under the limit, worded as Antigravity's own Settings.
    pub fn description(&self, now: u64) -> String {
        let Some(at) = self.resets_at.filter(|at| *at > now) else {
            return String::new();
        };
        let window = if self.title.to_lowercase().contains("five") { "5-hour" } else { "weekly" };
        let left = duration_words(at - now);
        if self.remaining_pct == 0 {
            format!("You have hit your {window} limit, it refreshes in {left}.")
        } else {
            format!("You have used some of your {window} limit, it will fully refresh in {left}.")
        }
    }
}

/// Reads the quota and the credits from agy.
pub fn fetch(install: &Install) -> Result<Usage, String> {
    let quota = run(install, "/quota")?;
    let limits = parse_quota(&quota);
    if limits.is_empty() {
        return Err(first_line(&quota).unwrap_or("agy reported no quota.").to_string());
    }
    let (credits, upgrade_url) = run(install, "/credits").map(|t| parse_credits(&t)).unwrap_or_default();
    Ok(Usage { limits, credits, upgrade_url })
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn run(install: &Install, command: &str) -> Result<String, String> {
    let mut cmd = Command::new(&install.program);
    cmd.args(["-p", command]).current_dir(std::env::temp_dir()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(p) = &install.path_env {
        cmd.env("PATH", p);
    }
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't run agy: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("agy took too long to report its quota.".into());
            }
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|l| !l.is_empty())
}

/// `group \t title \t 66% \t 2026-12-03T13:40:08Z` per line.
pub fn parse_quota(text: &str) -> Vec<UsageLimit> {
    text.lines()
        .filter_map(|line| {
            let mut cols = line.split('\t').map(str::trim);
            let (group, title, pct) = (cols.next()?, cols.next()?, cols.next()?);
            let remaining_pct = pct.trim_end_matches('%').parse::<u8>().ok()?.min(100);
            let resets_at = cols.next().and_then(parse_rfc3339).filter(|t| *t > 0);
            Some(UsageLimit { group: group.into(), title: title.into(), remaining_pct, resets_at })
        })
        .collect()
}

/// `Remaining credits \t 0` and `Upgrade \t https://…`.
pub fn parse_credits(text: &str) -> (Option<String>, Option<String>) {
    let mut credits = None;
    let mut url = None;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('\t') {
            let value = value.trim().to_string();
            match key.trim().to_lowercase().as_str() {
                "remaining credits" => credits = Some(value),
                "upgrade" if value.starts_with("https://") => url = Some(value),
                _ => {}
            }
        }
    }
    (credits, url)
}

/// `YYYY-MM-DDTHH:MM:SSZ` to Unix seconds (UTC only, as agy prints).
fn parse_rfc3339(s: &str) -> Option<u64> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;
    let d: Vec<i64> = date.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let t: Vec<i64> = time.split(':').map(|p| p.split('.').next().unwrap_or(p).parse().ok()).collect::<Option<_>>()?;
    let [y, m, day] = d[..] else { return None };
    let [h, min, sec] = t[..] else { return None };
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    u64::try_from(days * 86400 + h * 3600 + min * 60 + sec).ok()
}

/// "3 days, 15 hours", "3 hours, 43 minutes", "12 minutes".
fn duration_words(secs: u64) -> String {
    let plural = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    let (days, hours, minutes) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if days > 0 {
        if hours > 0 { format!("{}, {}", plural(days, "day"), plural(hours, "hour")) } else { plural(days, "day") }
    } else if hours > 0 {
        if minutes > 0 { format!("{}, {}", plural(hours, "hour"), plural(minutes, "minute")) } else { plural(hours, "hour") }
    } else {
        plural(minutes.max(1), "minute")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUOTA: &str = "Gemini Models\tWeekly Limit Remaining\t66%\t2026-12-03T13:40:08Z\n\
Gemini Models\tFive Hour Limit Remaining\t99%\t2026-11-30T01:35:03Z\n\
Claude and GPT models\tWeekly Limit Remaining\t100%\t1970-01-01T00:00:00Z\n";

    #[test]
    fn reads_agys_quota_lines() {
        let limits = parse_quota(QUOTA);
        assert_eq!(limits.len(), 3);
        assert_eq!(limits[0].group, "Gemini Models");
        assert_eq!(limits[0].remaining_pct, 66);
        assert_eq!(limits[0].resets_at, Some(1796305208));
        assert_eq!(limits[2].resets_at, None, "1970 means nothing to refresh");
    }

    #[test]
    fn words_the_refresh_as_antigravity_does() {
        let limit = &parse_quota(QUOTA)[0];
        let now = limit.resets_at.unwrap() - (3 * 86400 + 15 * 3600 + 120);
        assert_eq!(limit.description(now), "You have used some of your weekly limit, it will fully refresh in 3 days, 15 hours.");
        assert_eq!(parse_quota(QUOTA)[2].description(now), "");
    }

    #[test]
    fn reads_credits() {
        let (credits, url) = parse_credits("Remaining credits\t0\nUpgrade\thttps://antigravity.google/g1-upgrade\n");
        assert_eq!(credits.as_deref(), Some("0"));
        assert_eq!(url.as_deref(), Some("https://antigravity.google/g1-upgrade"));
    }
}
