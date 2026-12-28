//! Assignment lifecycle states, 3 budgets (`requests`, `executions`, `wakes`),
//! stall & identical-error guards, and `outward` restart reconciliation
//! (Invariants **I1**, **I5**, **I6**, **I7**).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentStatus {
    #[default]
    Queued,
    Running,
    Waiting,
    NeedsInput,
    Resume,
    Completed,
    Failed,
    Cancelled,
}

impl AssignmentStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Three independent execution budgets per root assignment tree (**I6**).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Budgets {
    pub max_requests: u32,
    pub max_executions: u32,
    pub max_wakes: u32,
    #[serde(default)]
    pub used_requests: u32,
    #[serde(default)]
    pub used_executions: u32,
    #[serde(default)]
    pub used_wakes: u32,
}

impl Default for Budgets {
    fn default() -> Self {
        Self {
            max_requests: 24,
            max_executions: 16,
            max_wakes: 12,
            used_requests: 0,
            used_executions: 0,
            used_wakes: 0,
        }
    }
}

impl Budgets {
    pub fn claim_request(&mut self) -> Result<(), String> {
        if self.used_requests >= self.max_requests {
            return Err(format!("Assignment request budget ({}) exhausted.", self.max_requests));
        }
        self.used_requests += 1;
        Ok(())
    }

    pub fn claim_execution(&mut self) -> Result<(), String> {
        if self.used_executions >= self.max_executions {
            return Err(format!("Assignment execution budget ({}) exhausted.", self.max_executions));
        }
        self.used_executions += 1;
        Ok(())
    }

    pub fn claim_wake(&mut self) -> Result<(), String> {
        if self.used_wakes >= self.max_wakes {
            return Err(format!("Assignment wake budget ({}) exhausted.", self.max_wakes));
        }
        self.used_wakes += 1;
        Ok(())
    }
}

/// Guards against no-progress resume loops (2 consecutive resumes without a
/// successful tool call) and 3 identical consecutive errors (**I7**).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StallGuard {
    #[serde(default)]
    pub no_progress_resumes: u8,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub identical_errors: u8,
    #[serde(default)]
    pub last_activity_secs: u64,
}

impl StallGuard {
    pub fn record_resume(&mut self, had_successful_tool: bool) -> Result<(), String> {
        if had_successful_tool {
            self.no_progress_resumes = 0;
            Ok(())
        } else {
            self.no_progress_resumes += 1;
            if self.no_progress_resumes >= 2 {
                Err("Stall guard tripped: 2 consecutive resumes without a successful tool call.".into())
            } else {
                Ok(())
            }
        }
    }

    pub fn record_error(&mut self, fingerprint: &str) -> Result<(), String> {
        let clean = fingerprint.trim();
        if self.last_error.as_deref() == Some(clean) {
            self.identical_errors += 1;
        } else {
            self.last_error = Some(clean.to_string());
            self.identical_errors = 1;
        }
        if self.identical_errors >= 3 {
            Err(format!("Stall guard tripped: error repeated 3 times ({clean})."))
        } else {
            Ok(())
        }
    }
}

/// Detects side-effecting `outward` actions (`git push`, PR creation, external
/// HTTP POSTs, email/publish tools) so interrupted turns never auto-replay (**I5**).
pub fn is_outward_action(tool_name: &str, input: &Value) -> bool {
    let lower_tool = tool_name.to_ascii_lowercase();
    if matches!(
        lower_tool.as_str(),
        "publish_netlify" | "composio_action" | "send_email" | "post_slack"
    ) {
        return true;
    }
    if lower_tool == "bash" {
        if let Some(cmd) = input["command"].as_str() {
            let lc = cmd.to_ascii_lowercase();
            return lc.contains("git push")
                || lc.contains("gh pr create")
                || lc.contains("gh issue create")
                || lc.contains("npm publish")
                || lc.contains("cargo publish")
                || (lc.contains("curl ") && (lc.contains("-x post") || lc.contains("--data")));
        }
    }
    false
}
