//! Tokens, cache hits and cost: per session for the panel, and one line
//! per finished run in `usage.jsonl` (the plugin's data folder), the raw
//! numbers the benchmark compares between phases.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::events::Usage;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: f64,
    /// Dollars the provider's prompt cache saved (see `Usage::cache_saved`).
    pub cache_saved: f64,
    /// Assistant responses (model calls).
    pub responses: u64,
    pub tool_calls: u64,
}

impl Totals {
    fn add(&mut self, u: &Usage) {
        self.input += u.input;
        self.output += u.output;
        self.cache_read += u.cache_read;
        self.cache_write += u.cache_write;
        self.cost += u.cost;
        self.cache_saved += u.cache_saved;
        self.responses += 1;
    }

    /// Share of prompt tokens served from the provider's cache.
    pub fn cache_hit(&self) -> Option<f64> {
        let prompt = self.input + self.cache_read + self.cache_write;
        (prompt > 0).then(|| self.cache_read as f64 / prompt as f64)
    }

    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
}

#[derive(Debug, Default)]
pub struct Meter {
    pub session: Totals,
    run: Totals,
    run_since: Option<Instant>,
    model: String,
    log: Option<PathBuf>,
}

impl Meter {
    pub fn new(log: Option<PathBuf>) -> Self {
        Meter { log, ..Meter::default() }
    }

    pub fn start_run(&mut self) {
        self.run = Totals::default();
        self.run_since = Some(Instant::now());
    }

    pub fn response(&mut self, model: &str, usage: &Usage) {
        self.session.add(usage);
        self.run.add(usage);
        if !model.is_empty() {
            self.model = model.to_string();
        }
    }

    /// Where finished runs are logged, if anywhere.
    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_deref()
    }

    /// The current (or last) run.
    pub fn run(&self) -> &Totals {
        &self.run
    }

    pub fn tool_call(&mut self) {
        self.session.tool_calls += 1;
        self.run.tool_calls += 1;
    }

    /// Closes the run and appends it to the log.
    pub fn end_run(&mut self, aborted: bool) {
        let Some(since) = self.run_since.take() else { return };
        let Some(path) = &self.log else { return };
        let r = &self.run;
        let line = json!({
            "at": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            "model": self.model,
            "aborted": aborted,
            "secs": since.elapsed().as_secs_f64(),
            "responses": r.responses,
            "toolCalls": r.tool_calls,
            "input": r.input,
            "output": r.output,
            "cacheRead": r.cache_read,
            "cacheWrite": r.cache_write,
            "cost": r.cost,
            "cacheSaved": r.cache_saved,
        });
        let written = std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| writeln!(f, "{line}"));
        if let Err(e) = written {
            eprintln!("token-meter: can't write {}: {e}", path.display());
        }
    }

    pub fn reset_session(&mut self) {
        self.session = Totals::default();
    }
}

/// Runs logged in one span of time.
#[derive(Debug, Clone, PartialEq)]
pub struct Period {
    pub label: &'static str,
    pub runs: u64,
    pub totals: Totals,
}

const PERIODS: [(&str, Option<u64>); 4] =
    [("Last 24 Hours", Some(86_400)), ("Last 7 Days", Some(7 * 86_400)), ("Last 30 Days", Some(30 * 86_400)), ("All Time", None)];

/// Sums the runs in a `usage.jsonl` log per period, `now` in Unix seconds.
/// Lines it can't read are skipped; runs logged before `cacheSaved` existed
/// count as saving nothing.
pub fn history(log: &Path, now: u64) -> Vec<Period> {
    let mut periods: Vec<Period> = PERIODS.iter().map(|(label, _)| Period { label, runs: 0, totals: Totals::default() }).collect();
    let Ok(text) = std::fs::read_to_string(log) else { return periods };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        let f = |k: &str| v[k].as_f64().unwrap_or(0.0);
        let run = Totals {
            input: n("input"),
            output: n("output"),
            cache_read: n("cacheRead"),
            cache_write: n("cacheWrite"),
            cost: f("cost"),
            cache_saved: f("cacheSaved"),
            responses: n("responses"),
            tool_calls: n("toolCalls"),
        };
        let age = now.saturating_sub(n("at"));
        for (period, (_, span)) in periods.iter_mut().zip(PERIODS) {
            if span.is_none_or(|s| age < s) {
                period.runs += 1;
                period.totals.merge(&run);
            }
        }
    }
    periods
}

impl Totals {
    fn merge(&mut self, o: &Totals) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.cost += o.cost;
        self.cache_saved += o.cache_saved;
        self.responses += o.responses;
        self.tool_calls += o.tool_calls;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, cache_read: u64) -> Usage {
        Usage { input, output: 10, cache_read, cache_write: 0, cost: 0.001, cache_saved: 0.0 }
    }

    #[test]
    fn sums_responses_and_cache_hit() {
        let mut m = Meter::new(None);
        m.start_run();
        m.response("deepseek-flash", &usage(100, 0));
        m.response("deepseek-flash", &usage(50, 150));
        m.tool_call();
        assert_eq!(m.session.responses, 2);
        assert_eq!(m.session.tool_calls, 1);
        assert_eq!(m.session.tokens(), 100 + 50 + 150 + 20);
        assert_eq!(m.session.cache_hit(), Some(150.0 / 300.0));
    }

    #[test]
    fn no_prompt_tokens_no_ratio() {
        assert_eq!(Totals::default().cache_hit(), None);
    }

    #[test]
    fn writes_one_line_per_run() {
        let path = std::env::temp_dir().join(format!("korupsi-meter-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut m = Meter::new(Some(path.clone()));
        m.start_run();
        m.response("deepseek-flash", &usage(100, 300));
        m.end_run(false);
        m.end_run(false); // no open run: nothing written
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["cacheRead"], 300);
        assert_eq!(v["model"], "deepseek-flash");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn history_sums_runs_per_period() {
        let path = std::env::temp_dir().join(format!("korupsi-history-{}.jsonl", std::process::id()));
        let now = 100 * 86_400;
        let line = |age: u64, cost: f64| json!({"at": now - age, "input": 10, "output": 5, "cacheRead": 90, "cost": cost, "cacheSaved": 0.01, "responses": 2, "toolCalls": 3}).to_string();
        let log = [line(60, 0.001), line(3 * 86_400, 0.002), line(40 * 86_400, 0.004), "not json".to_string()].join("\n");
        std::fs::write(&path, log).unwrap();
        let h = history(&path, now);
        let runs: Vec<u64> = h.iter().map(|p| p.runs).collect();
        assert_eq!(runs, [1, 2, 2, 3]);
        assert!((h[3].totals.cost - 0.007).abs() < 1e-9);
        assert_eq!(h[3].totals.tool_calls, 9);
        assert_eq!(h[0].totals.cache_hit(), Some(0.9));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_log_is_empty_history() {
        let h = history(Path::new("/nonexistent/usage.jsonl"), 0);
        assert!(h.iter().all(|p| p.runs == 0));
    }
}
