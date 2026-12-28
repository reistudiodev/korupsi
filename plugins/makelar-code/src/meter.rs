//! Cross-engine token & cost meter, append-only `usage.jsonl` persistence, and
//! optional per-session budget warnings.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::events::ModelUsageStats;

/// User-defined per-million-token pricing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CustomPrice {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// Custom model prices and "Map to" aliases persisted in `~/.korupsi/pricing.json`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PricingOverrides {
    pub custom: BTreeMap<String, CustomPrice>,
    pub aliases: BTreeMap<String, String>,
}

impl PricingOverrides {
    fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        if let Some(map) = v["custom"].as_object() {
            for (k, p) in map {
                out.custom.insert(
                    k.clone(),
                    CustomPrice {
                        input: p["input"].as_f64().unwrap_or(0.0),
                        output: p["output"].as_f64().unwrap_or(0.0),
                        cache_read: p["cache_read"].as_f64().unwrap_or(0.0),
                        cache_write: p["cache_write"].as_f64().unwrap_or(0.0),
                    },
                );
            }
        }
        if let Some(map) = v["aliases"].as_object() {
            for (k, to) in map {
                if let Some(s) = to.as_str() {
                    out.aliases.insert(k.clone(), s.to_string());
                }
            }
        }
        out
    }

    fn to_json(&self) -> Value {
        let custom: serde_json::Map<String, Value> = self
            .custom
            .iter()
            .map(|(k, p)| {
                (
                    k.clone(),
                    json!({ "input": p.input, "output": p.output, "cache_read": p.cache_read, "cache_write": p.cache_write }),
                )
            })
            .collect();
        let aliases: serde_json::Map<String, Value> = self
            .aliases
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        json!({ "custom": custom, "aliases": aliases })
    }
}

static OVERRIDES: RwLock<Option<PricingOverrides>> = RwLock::new(None);

pub fn pricing_path() -> PathBuf {
    korupsi_plugin_sdk::home_dir().unwrap_or_default().join(".korupsi").join("pricing.json")
}

pub fn load_overrides() -> PricingOverrides {
    if let Ok(guard) = OVERRIDES.read() {
        if let Some(o) = guard.as_ref() {
            return o.clone();
        }
    }
    let loaded = fs::read_to_string(pricing_path())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map(|v| PricingOverrides::from_json(&v))
        .unwrap_or_default();
    if let Ok(mut guard) = OVERRIDES.write() {
        *guard = Some(loaded.clone());
    }
    loaded
}

pub fn save_overrides(o: &PricingOverrides) -> Result<(), String> {
    let path = pricing_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&o.to_json()).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| e.to_string())?;
    if let Ok(mut guard) = OVERRIDES.write() {
        *guard = Some(o.clone());
    }
    Ok(())
}

/// Resolves a model name through any "Map to" aliases (up to 4 hops to avoid cycles).
pub fn resolve_alias<'a>(model: &'a str, aliases: &'a BTreeMap<String, String>) -> &'a str {
    let mut cur = model;
    for _ in 0..4 {
        let next = aliases
            .get(cur)
            .or_else(|| aliases.iter().find(|(k, _)| k.eq_ignore_ascii_case(cur)).map(|(_, v)| v));
        match next {
            Some(target) if !target.eq_ignore_ascii_case(cur) => cur = target.as_str(),
            _ => break,
        }
    }
    cur
}

/// Per-million-token pricing `(input, output, cache_read, cache_write)` in USD,
/// honoring custom prices and "Map to" aliases first.
pub fn model_pricing_with(model: &str, overrides: &PricingOverrides) -> (f64, f64, f64, f64) {
    let resolved = resolve_alias(model.trim(), &overrides.aliases);
    if let Some(c) = overrides
        .custom
        .get(resolved)
        .or_else(|| overrides.custom.iter().find(|(k, _)| k.eq_ignore_ascii_case(resolved)).map(|(_, v)| v))
    {
        return (c.input, c.output, c.cache_read, c.cache_write);
    }
    let m = resolved.to_ascii_lowercase();
    if m.is_empty() || m.contains("ollama") || m.contains("lmstudio") || m.contains(":latest") || m.contains("local") {
        return (0.0, 0.0, 0.0, 0.0);
    }
    if m.contains("opus") {
        (15.0, 75.0, 1.5, 18.75)
    } else if m.contains("haiku") {
        (0.8, 4.0, 0.08, 1.0)
    } else if m.contains("sonnet") || m.contains("claude") {
        (3.0, 15.0, 0.3, 3.75)
    } else if m.contains("gpt-4o-mini") || m.contains("o3-mini") || m.contains("o4-mini") {
        (0.15, 0.6, 0.075, 0.15)
    } else if m.contains("gpt-5") || m.contains("codex") || m.contains("o3") || m.contains("gpt-4") {
        (2.5, 10.0, 1.25, 2.5)
    } else if m.contains("gemini") && m.contains("flash") {
        (0.15, 0.6, 0.0375, 0.15)
    } else if m.contains("gemini") {
        (1.25, 5.0, 0.3125, 1.25)
    } else if m.contains("deepseek") {
        (0.27, 1.1, 0.07, 0.27)
    } else if m.contains("grok") {
        (3.0, 15.0, 0.75, 3.0)
    } else {
        (1.0, 3.0, 0.25, 1.0)
    }
}

/// Per-million-token pricing `(input, output, cache_read, cache_write)` in USD.
/// Local models (ollama / lmstudio / llama / qwen local) return `(0, 0, 0, 0)`.
pub fn model_pricing_per_million(model: &str) -> (f64, f64, f64, f64) {
    let overrides = load_overrides();
    model_pricing_with(model, &overrides)
}

/// Estimates USD cost for one model call or cumulative stats when the engine
/// reports tokens without an authoritative `cost_usd`.
pub fn estimate_cost_usd(model: &str, input: u64, output: u64, cache_read: u64, cache_write: u64) -> f64 {
    let (pin, pout, pcr, pcw) = model_pricing_per_million(model);
    const M: f64 = 1_000_000.0;
    (input as f64 * pin + output as f64 * pout + cache_read as f64 * pcr + cache_write as f64 * pcw) / M
}

/// Total tokens across all models in a session's usage breakdown.
pub fn session_tokens(stats: &[ModelUsageStats]) -> u64 {
    stats
        .iter()
        .map(|s| s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_creation_tokens + s.thinking_tokens)
        .sum()
}

/// Estimated USD cost across all models in `stats` (using authoritative
/// `cost_usd` when non-zero, otherwise estimating from token counts).
pub fn session_estimated_cost(stats: &[ModelUsageStats]) -> f64 {
    stats
        .iter()
        .map(|s| {
            if s.cost_usd > 0.0 {
                s.cost_usd
            } else {
                estimate_cost_usd(&s.model, s.input_tokens, s.output_tokens, s.cache_read_tokens, s.cache_creation_tokens)
            }
        })
        .sum()
}

/// One finished turn's record in `<data_dir>/usage.jsonl`.
#[derive(Debug, Clone)]
pub struct TurnUsageRecord {
    pub engine: String,
    pub model: String,
    pub workspace: String,
    pub session_id: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
}

pub fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join("usage.jsonl")
}

/// Appends one finished turn to `<data_dir>/usage.jsonl` (best-effort, never
/// fails a turn).
pub fn append_turn(data_dir: &Path, rec: &TurnUsageRecord) {
    if rec.input == 0 && rec.output == 0 && rec.cache_read == 0 && rec.cost_usd <= 0.0 {
        return;
    }
    let path = log_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let line = json!({
        "at": at,
        "engine": rec.engine,
        "model": rec.model,
        "workspace": rec.workspace,
        "sessionId": rec.session_id,
        "input": rec.input,
        "output": rec.output,
        "cacheRead": rec.cache_read,
        "cacheWrite": rec.cache_write,
        "costUsd": rec.cost_usd,
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
    // Export OTLP/HTTP trace span asynchronously when OTEL is configured.
    let (trace_id, span_id) = agent_runtime::otel::new_ids();
    let end_ns = agent_runtime::otel::now_unix_ns();
    agent_runtime::otel::export_turn_span_async(agent_runtime::otel::TurnSpan {
        trace_id,
        span_id,
        name: "agent.turn".into(),
        engine: rec.engine.clone(),
        model: rec.model.clone(),
        session_id: rec.session_id.clone(),
        start_unix_ns: end_ns.saturating_sub(1_000_000),
        end_unix_ns: end_ns,
        input_tokens: rec.input,
        output_tokens: rec.output,
        cache_read_tokens: rec.cache_read,
        cost_usd: rec.cost_usd,
        ok: true,
    });
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsagePeriod {
    pub label: &'static str,
    pub turns: u64,
    pub tokens: u64,
    pub cost_usd: f64,
}

const PERIODS: [(&str, Option<u64>); 3] = [
    ("Last 24 Hours", Some(86_400)),
    ("Last 7 Days", Some(7 * 86_400)),
    ("All Time", None),
];

/// Summarizes recorded multi-engine usage for a workspace (or all workspaces
/// when `workspace` is `None`).
pub fn summarize(data_dir: &Path, workspace: Option<&str>, now_secs: u64) -> Vec<UsagePeriod> {
    let mut out: Vec<UsagePeriod> = PERIODS.iter().map(|(label, _)| UsagePeriod { label, ..Default::default() }).collect();
    let Ok(text) = fs::read_to_string(log_path(data_dir)) else { return out };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(ws) = workspace {
            if v["workspace"].as_str() != Some(ws) {
                continue;
            }
        }
        let at = v["at"].as_u64().unwrap_or(0);
        let age = now_secs.saturating_sub(at);
        let toks = v["input"].as_u64().unwrap_or(0)
            + v["output"].as_u64().unwrap_or(0)
            + v["cacheRead"].as_u64().unwrap_or(0)
            + v["cacheWrite"].as_u64().unwrap_or(0);
        let cost = v["costUsd"].as_f64().unwrap_or(0.0);
        for (slot, (_, span)) in out.iter_mut().zip(PERIODS) {
            if span.is_none_or(|s| age <= s) {
                slot.turns += 1;
                slot.tokens += toks;
                slot.cost_usd += cost;
            }
        }
    }
    out
}

/// A span's totals, for the usage dashboard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub turns: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
}

impl Totals {
    fn add(&mut self, v: &Value) {
        self.turns += 1;
        self.input += v["input"].as_u64().unwrap_or(0);
        self.output += v["output"].as_u64().unwrap_or(0);
        self.cache_read += v["cacheRead"].as_u64().unwrap_or(0);
        self.cache_write += v["cacheWrite"].as_u64().unwrap_or(0);
        self.cost_usd += v["costUsd"].as_f64().unwrap_or(0.0);
    }

    pub fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    /// The share of input read from the prompt cache, 0–100.
    pub fn cache_hit(&self) -> Option<u64> {
        let read_side = self.input + self.cache_read + self.cache_write;
        (read_side > 0).then(|| self.cache_read * 100 / read_side)
    }
}

/// Every engine's recorded turns over time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dashboard {
    /// Last 24 hours, 7, 30 and 90 days.
    pub periods: Vec<(&'static str, Totals)>,
    /// Over the chosen span, per engine and per model, costliest first.
    pub engines: Vec<(String, Totals)>,
    pub models: Vec<(String, Totals)>,
    /// The span's days, oldest first: (day's start in seconds, totals).
    pub days: Vec<(u64, Totals)>,
}

pub const DASHBOARD_PERIODS: [(&str, u64); 4] = [("24 Hours", 1), ("7 Days", 7), ("30 Days", 30), ("90 Days", 90)];

/// The dashboard over `span_days` (one of [`DASHBOARD_PERIODS`]); every
/// workspace when `workspace` is None.
pub fn dashboard(data_dir: &Path, workspace: Option<&str>, now_secs: u64, span_days: u64) -> Dashboard {
    let mut d = Dashboard { periods: DASHBOARD_PERIODS.iter().map(|(l, _)| (*l, Totals::default())).collect(), ..Default::default() };
    let shown_days = span_days.clamp(1, 90).max(if span_days == 1 { 1 } else { 7 }).min(30);
    let today = now_secs - now_secs % 86_400;
    d.days = (0..shown_days).rev().map(|n| (today - n * 86_400, Totals::default())).collect();
    let mut engines: std::collections::BTreeMap<String, Totals> = Default::default();
    let mut models: std::collections::BTreeMap<String, Totals> = Default::default();
    let Ok(text) = fs::read_to_string(log_path(data_dir)) else { return d };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if workspace.is_some_and(|ws| v["workspace"].as_str() != Some(ws)) {
            continue;
        }
        let at = v["at"].as_u64().unwrap_or(0);
        let age = now_secs.saturating_sub(at);
        for ((_, days), (_, t)) in DASHBOARD_PERIODS.iter().zip(d.periods.iter_mut()) {
            if age <= days * 86_400 {
                t.add(&v);
            }
        }
        if age <= span_days * 86_400 {
            engines.entry(v["engine"].as_str().unwrap_or("?").to_owned()).or_default().add(&v);
            models.entry(v["model"].as_str().filter(|m| !m.is_empty()).unwrap_or("(default)").to_owned()).or_default().add(&v);
        }
        if let Some((_, t)) = d.days.iter_mut().find(|(start, _)| at >= *start && at < start + 86_400) {
            t.add(&v);
        }
    }
    let costliest = |m: std::collections::BTreeMap<String, Totals>| {
        let mut v: Vec<(String, Totals)> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cost_usd.total_cmp(&a.1.cost_usd).then(b.1.tokens().cmp(&a.1.tokens())));
        v
    };
    d.engines = costliest(engines);
    d.models = costliest(models);
    d
}

/// One of an engine's limits: its name, the share left (0–100), when it
/// resets (seconds since 1970).
#[derive(Debug, Clone, PartialEq)]
pub struct Limit {
    pub name: String,
    pub left: u8,
    pub resets_at: u64,
}

/// Codex's limits as its last turn reported them: the
/// `rate_limits` it writes into its rollouts. A limit past its reset is
/// whole again.
pub fn parse_codex_limits(line: &str, now: u64) -> Vec<Limit> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let r = if v["payload"]["rate_limits"].is_object() { &v["payload"]["rate_limits"] } else { &v["payload"]["info"]["rate_limits"] };
    ["primary", "secondary"]
        .iter()
        .filter_map(|k| {
            let l = &r[*k];
            let used = l["used_percent"].as_f64()?;
            let minutes = l["window_minutes"].as_u64().unwrap_or(0);
            let resets_at = l["resets_at"].as_u64().unwrap_or(0);
            let name = match minutes {
                300 => "5 hours".to_owned(),
                10_080 => "week".to_owned(),
                m if m >= 60 => format!("{} hours", m / 60),
                m => format!("{m} minutes"),
            };
            let left = if resets_at > 0 && resets_at <= now { 100 } else { (100.0 - used).clamp(0.0, 100.0) as u8 };
            Some(Limit { name, left, resets_at })
        })
        .collect()
}

/// The newest Codex rollout's last report of its limits (read at most every
/// minute).
pub fn codex_limits() -> Vec<Limit> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Vec<Limit>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, l)) = c.as_ref() {
        if at.elapsed() < Duration::from_secs(60) {
            return l.clone();
        }
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let root = korupsi_plugin_sdk::home_dir().unwrap_or_default().join(".codex/sessions");
    // The newest day's folder holds the newest rollout: YYYY/MM/DD sort as text.
    let newest = |dir: &Path| -> Option<PathBuf> { fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).max() };
    let day = newest(&root).and_then(|y| newest(&y)).and_then(|m| newest(&m));
    let file = day.and_then(|d| fs::read_dir(d).ok()).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "jsonl")).max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok()).map(|e| e.path());
    let limits = file
        .and_then(|f| fs::read_to_string(f).ok())
        .and_then(|t| t.lines().rev().find(|l| l.contains("\"rate_limits\"")).map(|l| parse_codex_limits(l, now)))
        .unwrap_or_default();
    *c = Some((Instant::now(), limits.clone()));
    limits
}

/// `values` as a row of block characters, tallest the largest.
pub fn sparkline(values: &[u64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().copied().max().unwrap_or(0);
    values.iter().map(|&v| if max == 0 || v == 0 { ' ' } else { BARS[((v * 7) / max) as usize] }).collect()
}

/// Budget warning options for Settings ▸ General.
pub const BUDGET_OPTIONS: &[(&str, &str)] = &[
    ("0", "Off"),
    ("1", "$1.00 / session"),
    ("5", "$5.00 / session"),
    ("10", "$10.00 / session"),
    ("25", "$25.00 / session"),
    ("50", "$50.00 / session"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_cloud_and_zeroes_local_models() {
        assert_eq!(estimate_cost_usd("ollama/qwen2.5-coder:7b", 100_000, 10_000, 0, 0), 0.0);
        let sonnet = estimate_cost_usd("claude-sonnet-4-5", 1_000_000, 100_000, 0, 0);
        assert!((sonnet - 4.5).abs() < 1e-6);
        let ds = estimate_cost_usd("deepseek-chat", 1_000_000, 1_000_000, 0, 0);
        assert!((ds - 1.37).abs() < 1e-6);
    }

    #[test]
    fn codex_limits_read_from_its_rollout() {
        let line = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":78.0,"window_minutes":300,"resets_at":2000},"secondary":{"used_percent":19.0,"window_minutes":10080,"resets_at":900}}}}"#;
        let l = parse_codex_limits(line, 1000);
        assert_eq!(l, vec![Limit { name: "5 hours".into(), left: 22, resets_at: 2000 }, Limit { name: "week".into(), left: 100, resets_at: 900 }], "the week has reset");
    }

    #[test]
    fn the_dashboard_spans_engines_and_days() {
        let dir = std::env::temp_dir().join(format!("makelar-dash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = 100 * 86_400 + 3_600;
        let line = |age: u64, engine: &str, cost: f64| {
            format!("{}\n", json!({ "at": now - age, "engine": engine, "model": "m", "workspace": "/w", "input": 100, "output": 50, "cacheRead": 300, "cacheWrite": 0, "costUsd": cost }))
        };
        let text = [line(60, "claude", 1.0), line(2 * 86_400, "api", 0.5), line(40 * 86_400, "codex", 2.0)].concat();
        fs::write(log_path(&dir), text).unwrap();
        let d = dashboard(&dir, None, now, 30);
        let turns: Vec<u64> = d.periods.iter().map(|(_, t)| t.turns).collect();
        assert_eq!(turns, [1, 2, 2, 3]);
        assert_eq!(d.engines.iter().map(|(e, _)| e.as_str()).collect::<Vec<_>>(), ["claude", "api"], "costliest first, within 30 days");
        assert_eq!(d.periods[0].1.cache_hit(), Some(75));
        assert_eq!(d.days.len(), 30);
        assert_eq!(d.days.last().unwrap().1.turns, 1, "today");
        assert_eq!(sparkline(&[0, 1, 2, 4]), " ▂▄█");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn logs_and_summarizes_turns_by_workspace() {
        let dir = std::env::temp_dir().join(format!("makelar-meter-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let rec = TurnUsageRecord {
            engine: "api".into(),
            model: "deepseek-chat".into(),
            workspace: "/ws/a".into(),
            session_id: "s1".into(),
            input: 1000,
            output: 500,
            cache_read: 0,
            cache_write: 0,
            cost_usd: 0.002,
        };
        append_turn(&dir, &rec);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let ws_a = summarize(&dir, Some("/ws/a"), now);
        assert_eq!(ws_a[0].turns, 1);
        assert_eq!(ws_a[0].tokens, 1500);
        assert!((ws_a[0].cost_usd - 0.002).abs() < 1e-6);
        let ws_b = summarize(&dir, Some("/ws/b"), now);
        assert_eq!(ws_b[0].turns, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_pricing_and_model_aliases_override_table() {
        let mut o = PricingOverrides::default();
        o.custom.insert("my-custom-llm".into(), CustomPrice { input: 2.0, output: 8.0, cache_read: 0.2, cache_write: 2.0 });
        o.aliases.insert("corp-sonnet".into(), "claude-sonnet-4-5".into());
        o.aliases.insert("corp-custom".into(), "my-custom-llm".into());
        assert_eq!(model_pricing_with("my-custom-llm", &o), (2.0, 8.0, 0.2, 2.0));
        assert_eq!(model_pricing_with("corp-sonnet", &o), (3.0, 15.0, 0.3, 3.75));
        assert_eq!(model_pricing_with("corp-custom", &o), (2.0, 8.0, 0.2, 2.0));
    }
}
