//! Quota / rate-limit failover policy, CLI version probing, and update hints.

use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::kind::RuntimeKind;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailoverPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_engine: Option<RuntimeKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    /// Minutes to wait before retrying a rate-limited automation after quota reset.
    #[serde(default = "default_reset_mins")]
    pub retry_after_reset_mins: u32,
}

fn default_reset_mins() -> u32 {
    30
}

/// Detects whether an engine error message indicates an exhausted quota,
/// billing cap, or HTTP 429 rate limit eligible for automatic fallback AI.
pub fn is_quota_or_rate_limit_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "rate limit",
        "rate_limit",
        "ratelimit",
        "429",
        "too many requests",
        "quota exceeded",
        "insufficient_quota",
        "usage limit",
        "credit balance is too low",
        "out of credits",
        "hit your limit",
        "overloaded_error",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

/// Parses a human or API retry hint (e.g. `"retry after 120s"` or `"in 15 minutes"`)
/// into seconds, defaulting to `fallback_secs` when unspecified.
pub fn parse_reset_delay_secs(message: &str, fallback_secs: u64) -> u64 {
    let lower = message.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    for pair in tokens.windows(2) {
        if let Ok(n) = pair[0].parse::<u64>() {
            if matches!(pair[1], "s" | "sec" | "secs" | "second" | "seconds") && (1..=86_400).contains(&n) {
                return n;
            }
            if matches!(pair[1], "m" | "min" | "mins" | "minute" | "minutes") && (1..=1440).contains(&n) {
                return n * 60;
            }
            if matches!(pair[1], "h" | "hr" | "hrs" | "hour" | "hours") && (1..=48).contains(&n) {
                return n * 3600;
            }
        }
    }
    fallback_secs
}

/// Queries `<binary> --version` and returns its trimmed first line.
pub fn probe_cli_version(binary: &Path) -> Option<String> {
    let out = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Returns the standard terminal command to update a built-in CLI runtime.
pub fn update_hint_for(engine_or_preset: &str) -> &'static str {
    match engine_or_preset.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" => "claude update (or npm up -g @anthropic-ai/claude-code)",
        "codex" => "npm up -g @openai/codex",
        "grok" | "makelar" => "grok update",
        "antigravity" | "agy" => "agy update",
        other => crate::acp::find_preset(other).map_or("Check vendor CLI update docs", |p| p.update_hint),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_quota_errors_and_parses_retry_windows() {
        assert!(is_quota_or_rate_limit_error("HTTP 429 Too Many Requests: retry after 45 seconds"));
        assert!(is_quota_or_rate_limit_error("Error: insufficient_quota — credit balance is too low"));
        assert!(!is_quota_or_rate_limit_error("SyntaxError: unexpected token"));
        assert_eq!(parse_reset_delay_secs("Please retry after 45 seconds.", 1800), 45);
        assert_eq!(parse_reset_delay_secs("Resets in 20 minutes", 1800), 1200);
        assert_eq!(parse_reset_delay_secs("Rate limit reached", 1800), 1800);
    }
}
