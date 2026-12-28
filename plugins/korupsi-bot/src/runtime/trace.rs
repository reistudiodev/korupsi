//! The trace of one turn ("Steps of this run"): AI steps (one model call each,
//! with its tokens) and the tool uses they asked for (with how long they took),
//! plus the repeated-call watch.
//!
//! Engines differ in what they report: Claude sends tokens per message but no
//! cost, Codex sends one total for the turn, API engines send both. Figures an
//! engine didn't report stay `None` (shown as missing, never as zero), and when
//! the turn ends with a total cost, the AI steps without a cost of their own get
//! an estimated share of it by their tokens.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;

/// Identical calls (same tool, same input) in one turn at which the person is
/// told the bot may be stuck. It only tells; the person has Stop.
pub const REPEAT_NOTICE_AT: [u32; 3] = [5, 10, 20];
/// Distinct calls remembered per turn, so a long turn can't grow the map forever.
const MAX_CALLS_PER_TURN: usize = 256;
/// Steps kept per turn.
const MAX_STEPS: usize = 200;
const CALL_QUOTE_MAX: usize = 80;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StepTokens {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

impl StepTokens {
    pub fn total(&self) -> u64 {
        self.input + self.cached + self.output
    }

    /// Rough relative price: output costs several times input; cache reads a tenth.
    fn weight(&self) -> f64 {
        self.input as f64 + self.cached as f64 * 0.1 + self.output as f64 * 5.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepKind {
    /// One model call. `tokens` is `None` until (unless) the engine reports them.
    Ai { tokens: Option<StepTokens>, cost_usd: Option<f64>, cost_estimated: bool },
    /// One tool use: its one-line summary, and whether it failed.
    Tool { tool_use_id: String, summary: String, failed: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraceStep {
    pub kind: StepKind,
    pub started_ms: u64,
    /// `None` while running, or when the turn ended first.
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RunTrace {
    pub steps: Vec<TraceStep>,
    started: Instant,
    /// The AI step whose tool calls are still coming in (before any of them returned).
    open_ai: Option<usize>,
    repeats: HashMap<String, u32>,
    pub ended_ms: Option<u64>,
}

impl Default for RunTrace {
    fn default() -> Self {
        Self { steps: Vec::new(), started: Instant::now(), open_ai: None, repeats: HashMap::new(), ended_ms: None }
    }
}

/// What a trace sums up to, for the header line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TraceTotals {
    pub ai_steps: usize,
    pub tool_uses: usize,
    pub errors: usize,
    pub tokens: u64,
    pub cost_usd: Option<f64>,
    pub duration_ms: u64,
    /// Some AI step has no token count: figures are a floor, not the total.
    pub partial: bool,
    pub costliest: Option<usize>,
    pub slowest: Option<usize>,
}

impl RunTrace {
    pub fn new() -> Self {
        Self::default()
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn push(&mut self, kind: StepKind) -> Option<usize> {
        if self.steps.len() >= MAX_STEPS {
            return None;
        }
        let started_ms = self.now_ms();
        self.steps.push(TraceStep { kind, started_ms, duration_ms: None });
        Some(self.steps.len() - 1)
    }

    /// A tool use started. Returns a notice for the chat when this exact call
    /// reached a repeat mark.
    pub fn tool_use(&mut self, tool_use_id: &str, name: &str, input: &Value, summary: &str) -> Option<String> {
        // The tool calls of one model call come before its usage: open its AI step now.
        if self.open_ai.is_none() {
            self.open_ai = self.push(StepKind::Ai { tokens: None, cost_usd: None, cost_estimated: false });
        }
        self.push(StepKind::Tool { tool_use_id: tool_use_id.to_string(), summary: summary.to_string(), failed: false });
        self.count_repeat(name, input, summary)
    }

    /// A tool use returned.
    pub fn tool_result(&mut self, tool_use_id: &str, is_error: bool) {
        let now = self.now_ms();
        if let Some(step) = self.steps.iter_mut().rev().find(|s| matches!(&s.kind, StepKind::Tool { tool_use_id: id, .. } if id == tool_use_id)) {
            step.duration_ms = Some(now.saturating_sub(step.started_ms));
            if let StepKind::Tool { failed, .. } = &mut step.kind {
                *failed = is_error;
            }
        }
        // The next tool call belongs to the next model call.
        if let Some(i) = self.open_ai.take() {
            self.close_ai(i, now);
        }
    }

    fn close_ai(&mut self, i: usize, now: u64) {
        if let Some(step) = self.steps.get_mut(i) {
            if step.duration_ms.is_none() {
                step.duration_ms = Some(now.saturating_sub(step.started_ms));
            }
        }
    }

    /// A model call's usage. Fills the open AI step (the one whose tool calls
    /// came first), else starts one (a reply with no tool calls yet). The step
    /// stays open until a tool returns, so the same message's usage sent again
    /// (Claude sends it with each content block) fills the same step.
    pub fn ai_usage(&mut self, tokens: StepTokens, cost_usd: Option<f64>) {
        let i = match self.open_ai {
            Some(i) => i,
            None => match self.push(StepKind::Ai { tokens: None, cost_usd: None, cost_estimated: false }) {
                Some(i) => i,
                None => return,
            },
        };
        self.open_ai = Some(i);
        if let Some(TraceStep { kind: StepKind::Ai { tokens: t, cost_usd: c, .. }, .. }) = self.steps.get_mut(i) {
            *t = Some(tokens);
            *c = cost_usd.filter(|c| *c > 0.0);
        }
    }

    /// The turn ended. `total_cost` is what the engine said the whole turn cost.
    pub fn finish(&mut self, total_cost: Option<f64>) {
        let now = self.now_ms();
        self.ended_ms = Some(now);
        if let Some(i) = self.open_ai.take() {
            self.close_ai(i, now);
        }
        let Some(total) = total_cost.filter(|c| *c > 0.0) else { return };
        let known: f64 = self.ai_costs().filter_map(|(_, c, _)| c).sum();
        let left = (total - known).max(0.0);
        let unpriced: Vec<(usize, f64)> = self
            .steps
            .iter()
            .enumerate()
            .filter_map(|(i, s)| match &s.kind {
                StepKind::Ai { tokens: Some(t), cost_usd: None, .. } => Some((i, t.weight())),
                _ => None,
            })
            .collect();
        let sum: f64 = unpriced.iter().map(|(_, w)| w).sum();
        if left <= 0.0 || sum <= 0.0 {
            return;
        }
        for (i, w) in unpriced {
            if let StepKind::Ai { cost_usd, cost_estimated, .. } = &mut self.steps[i].kind {
                *cost_usd = Some(left * w / sum);
                *cost_estimated = true;
            }
        }
    }

    fn ai_costs(&self) -> impl Iterator<Item = (usize, Option<f64>, Option<&StepTokens>)> {
        self.steps.iter().enumerate().filter_map(|(i, s)| match &s.kind {
            StepKind::Ai { tokens, cost_usd, .. } => Some((i, *cost_usd, tokens.as_ref())),
            StepKind::Tool { .. } => None,
        })
    }

    fn count_repeat(&mut self, name: &str, input: &Value, summary: &str) -> Option<String> {
        // A bare name says nothing about the call (five `Bash` may be five commands).
        let args = match input {
            Value::Null => return None,
            Value::Object(m) if m.is_empty() => return None,
            v => v.to_string(),
        };
        let key = format!("{name}:{args}");
        if !self.repeats.contains_key(&key) && self.repeats.len() >= MAX_CALLS_PER_TURN {
            return None;
        }
        let count = self.repeats.entry(key).or_insert(0);
        *count += 1;
        if !REPEAT_NOTICE_AT.contains(count) {
            return None;
        }
        let shown: String = summary.chars().take(CALL_QUOTE_MAX).collect();
        let more = if summary.chars().count() > CALL_QUOTE_MAX { "…" } else { "" };
        Some(format!("Same call repeated {count}× ({shown}{more}). It may be stuck; press Stop if it isn't getting anywhere."))
    }

    pub fn totals(&self) -> TraceTotals {
        let mut t = TraceTotals { duration_ms: self.ended_ms.unwrap_or_else(|| self.now_ms()), ..TraceTotals::default() };
        let mut cost = 0.0;
        let mut any_cost = false;
        let mut best_cost: Option<(usize, f64)> = None;
        let mut best_time: Option<(usize, u64)> = None;
        for (i, s) in self.steps.iter().enumerate() {
            match &s.kind {
                StepKind::Ai { tokens, cost_usd, .. } => {
                    t.ai_steps += 1;
                    match tokens {
                        Some(tok) => t.tokens += tok.total(),
                        None => t.partial = true,
                    }
                    // Without any cost, the step with the most weighted tokens is the costliest.
                    let rank = cost_usd.or_else(|| tokens.as_ref().map(|x| x.weight() * 1e-9));
                    if let Some(c) = cost_usd {
                        cost += c;
                        any_cost = true;
                    }
                    if let Some(r) = rank.filter(|r| *r > 0.0) {
                        if best_cost.is_none_or(|(_, b)| r > b) {
                            best_cost = Some((i, r));
                        }
                    }
                }
                StepKind::Tool { failed, .. } => {
                    t.tool_uses += 1;
                    if *failed {
                        t.errors += 1;
                    }
                    if let Some(d) = s.duration_ms.filter(|d| *d > 0) {
                        if best_time.is_none_or(|(_, b)| d > b) {
                            best_time = Some((i, d));
                        }
                    }
                }
            }
        }
        t.cost_usd = any_cost.then_some(cost);
        // A mark among one is no mark.
        t.costliest = best_cost.map(|(i, _)| i).filter(|_| t.ai_steps > 1);
        t.slowest = best_time.map(|(i, _)| i).filter(|_| t.tool_uses > 1);
        t
    }
}

/// "1.2 s", "850 ms", "2 min 5 s".
pub fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1_000.0)
    } else {
        format!("{} min {} s", ms / 60_000, (ms % 60_000) / 1_000)
    }
}

/// "12.3k", "850".
pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tok(input: u64, cached: u64, output: u64) -> StepTokens {
        StepTokens { input, cached, output }
    }

    #[test]
    fn tool_calls_before_usage_share_one_ai_step() {
        let mut t = RunTrace::new();
        t.tool_use("t1", "Read", &json!({"file_path": "a"}), "Read a");
        t.tool_use("t2", "Read", &json!({"file_path": "b"}), "Read b");
        t.ai_usage(tok(100, 0, 20), None);
        t.tool_result("t1", false);
        t.tool_result("t2", true);
        t.tool_use("t3", "Bash", &json!({"command": "ls"}), "Run ls");
        t.ai_usage(tok(200, 100, 30), None);
        t.tool_result("t3", false);
        t.ai_usage(tok(300, 200, 50), None); // the final reply…
        t.ai_usage(tok(300, 200, 50), None); // …sent again with its next block
        let kinds: Vec<&str> = t.steps.iter().map(|s| if matches!(s.kind, StepKind::Ai { .. }) { "ai" } else { "tool" }).collect();
        assert_eq!(kinds, ["ai", "tool", "tool", "ai", "tool", "ai"]);
        let totals = t.totals();
        assert_eq!((totals.ai_steps, totals.tool_uses, totals.errors), (3, 3, 1));
        assert_eq!(totals.tokens, 120 + 330 + 550);
        assert!(!totals.partial);
        assert_eq!(totals.costliest, Some(5), "the last call had the most tokens");
        assert_eq!(totals.cost_usd, None, "no engine cost: none shown, not $0");
    }

    #[test]
    fn a_turn_total_is_shared_by_tokens_when_steps_have_no_cost() {
        let mut t = RunTrace::new();
        t.ai_usage(tok(1_000, 0, 0), None);
        t.tool_use("t1", "Read", &json!({"file_path": "a"}), "Read a");
        t.tool_result("t1", false);
        t.ai_usage(tok(3_000, 0, 0), None);
        t.finish(Some(0.4));
        let costs: Vec<f64> = t.ai_costs().filter_map(|(_, c, _)| c).collect();
        assert_eq!(costs.len(), 2);
        assert!((costs[0] - 0.1).abs() < 1e-9 && (costs[1] - 0.3).abs() < 1e-9, "{costs:?}");
        assert!(matches!(t.steps[0].kind, StepKind::Ai { cost_estimated: true, .. }));
        assert!((t.totals().cost_usd.unwrap() - 0.4).abs() < 1e-9);
    }

    #[test]
    fn steps_without_tokens_make_the_trace_partial() {
        let mut t = RunTrace::new();
        t.tool_use("t1", "Read", &json!({"file_path": "a"}), "Read a");
        t.tool_result("t1", false);
        t.finish(None);
        let totals = t.totals();
        assert!(totals.partial);
        assert_eq!(totals.tokens, 0);
    }

    #[test]
    fn the_same_call_is_reported_at_5_10_and_20() {
        let mut t = RunTrace::new();
        let input = json!({"command": "cargo test"});
        let notices: Vec<u32> = (1..=21)
            .filter_map(|i| {
                let id = format!("t{i}");
                let n = t.tool_use(&id, "Bash", &input, "Run cargo test");
                t.tool_result(&id, false);
                n.map(|_| i)
            })
            .collect();
        assert_eq!(notices, [5, 10, 20]);
        // A different input is a different call.
        assert!(t.tool_use("x", "Bash", &json!({"command": "ls"}), "Run ls").is_none());
        // A bare name is never counted.
        for i in 0..6 {
            assert!(t.tool_use(&format!("b{i}"), "Bash", &json!({}), "Bash").is_none());
        }
    }

    #[test]
    fn durations_read_well() {
        assert_eq!(format_duration(850), "850 ms");
        assert_eq!(format_duration(1_240), "1.2 s");
        assert_eq!(format_duration(125_000), "2 min 5 s");
        assert_eq!(format_tokens(12_340), "12.3k");
    }
}
