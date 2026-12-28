//! Unified inline Permission Broker across all engines and inter-bot
//! delegations.
//!
//! Risky actions (shell commands, file edits, MCP calls, delegations) pass
//! through [`evaluate_policy`]: either auto-allowed according to the bot's
//! [`TrustPolicy`] and per-bot `always_allow_tools`, or surfaced as an inline
//! **Allow / Always Allow / Deny** card in that bot's chat thread.

use std::sync::mpsc;

use agent_runtime::AskQuestion;
use serde_json::Value;

use crate::store::roster::{BotConfig, TrustPolicy};

/// What waits on a pending approval card.
pub enum ApprovalSource {
    /// An engine-level tool permission request (`Op::Answer`).
    Engine { request_id: String },
    /// A Chief of Staff delegation request waiting on user approval.
    Delegation { target_bot_name: String, reply: mpsc::Sender<bool> },
}

/// Proposed file edit details when a tool approval supports `editor/showDiff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHint {
    pub path: String,
    pub proposed: Option<String>,
    pub old_string: Option<String>,
    pub new_string: Option<String>,
}

/// One interactive permission or AskUserQuestion card waiting for user action.
pub struct PendingApproval {
    pub id: String,
    pub bot_id: String,
    pub tool_name: String,
    pub summary: String,
    pub input: Value,
    pub suggestions: Value,
    pub diff_hint: Option<DiffHint>,
    /// Populated when `tool_name == agent_runtime::event::ASK_TOOL`.
    pub questions: Vec<AskQuestion>,
    pub source: ApprovalSource,
    /// The engine that waits on it: the bot's own (`bot_id`), or a run of
    /// one of its automations (`run:<id>`), whose card shows in the bot's chat.
    pub engine_key: String,
    /// "From automation “Name”" on a run's card.
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecision {
    AutoAllow,
    AskUser,
}

/// Korupsi Bot harness tools that either read local roster/memory/thread state or
/// apply reversible bot self-edits with Undo,
/// so they never raise a redundant permission card at any trust level.
fn is_unprompted_bot_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "mcp__korupsi_bot__roster_list_bots"
            | "mcp__korupsi_bot__roster_read_notes"
            | "mcp__korupsi_bot__memory_read"
            | "mcp__korupsi_bot__memory_append"
            | "mcp__korupsi_bot__trigger_info"
            | "mcp__korupsi_bot__trigger"
            | "mcp__korupsi_bot__delete_trigger"
            | "mcp__korupsi_bot__propose_profile"
            | "mcp__korupsi_bot__propose_model"
            | "mcp__korupsi_bot__skills_list"
            | "mcp__korupsi_bot__skill_manage"
            | "mcp__korupsi_bot__mcp_server"
            | "mcp__korupsi_bot__list_threads"
            | "mcp__korupsi_bot__rename_thread"
            | "mcp__korupsi_bot__set_main_thread"
            | "mcp__korupsi_bot__close_thread"
            | "mcp__korupsi_bot__chat_folders"
            | "mcp__korupsi_bot__session_search"
            | "mcp__korupsi_bot__create_bot"
            | "mcp__korupsi_bot__share"
    )
}

/// Tools considered safe to auto-approve under [`TrustPolicy::AutoEdit`].
fn is_edit_or_read_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "Read" | "Edit" | "MultiEdit" | "Write" | "Glob" | "Grep" | "LS" | "NotebookEdit" | "TodoWrite"
    )
}

/// Decides whether `tool_name` for `bot` should be auto-approved or prompt
/// the user inline (honouring per-thread trust overrides).
pub fn evaluate_policy(bot: &BotConfig, tool_name: &str) -> PolicyDecision {
    evaluate_policy_with_input(bot, tool_name, &Value::Null, &[], &[])
}

/// Why a shell command is under the safety floor (`safety_floor`), if it is.
pub fn floor_reason(tool_name: &str, input: &Value, floor_rules: &[String]) -> Option<String> {
    if tool_name != "Bash" {
        return None;
    }
    crate::harness::safety_floor::check(input["command"].as_str().unwrap_or_default(), floor_rules)
}

pub fn evaluate_policy_with_input(
    bot: &BotConfig,
    tool_name: &str,
    input: &Value,
    command_allowlist: &[String],
    floor_rules: &[String],
) -> PolicyDecision {
    // Below every trust level, allowlist and "Always Allow".
    if floor_reason(tool_name, input, floor_rules).is_some() {
        return PolicyDecision::AskUser;
    }
    if is_unprompted_bot_tool(tool_name) || bot.always_allow_tools.iter().any(|t| t == tool_name) {
        return PolicyDecision::AutoAllow;
    }
    if tool_name == "Bash" {
        if let Some(cmd) = input["command"].as_str().map(str::trim) {
            if command_allowlist
                .iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .any(|prefix| cmd.starts_with(prefix))
            {
                return PolicyDecision::AutoAllow;
            }
        }
    }
    match crate::store::threads::effective_open_thread_trust(bot) {
        TrustPolicy::Autonomous => PolicyDecision::AutoAllow,
        TrustPolicy::AutoEdit if is_edit_or_read_tool(tool_name) => PolicyDecision::AutoAllow,
        TrustPolicy::Ask | TrustPolicy::AutoEdit => PolicyDecision::AskUser,
    }
}

/// Human-readable one-line summary for an approval card.
pub fn summarize_tool(tool_name: &str, input: &Value) -> String {
    match tool_name {
        "Bash" => {
            let cmd = input["command"].as_str().unwrap_or_default().trim();
            format!("Run shell command: {}", truncate(cmd, 96))
        }
        "Edit" | "MultiEdit" | "Write" => {
            let path = input["file_path"].as_str().or_else(|| input["path"].as_str()).unwrap_or("file");
            format!("{tool_name} `{path}`")
        }
        "Delegation" => {
            let target = input["target_name"].as_str().unwrap_or("teammate");
            let task = input["prompt"].as_str().unwrap_or_default().trim();
            format!("Delegate to {target}: {}", truncate(task, 84))
        }
        other => format!("Use tool `{other}`"),
    }
}

/// Extracts a [`DiffHint`] when a tool call proposes editing or writing a file.
pub fn extract_diff_hint(tool_name: &str, input: &Value) -> Option<DiffHint> {
    let path = input["file_path"].as_str().or_else(|| input["path"].as_str())?.to_string();
    if path.is_empty() {
        return None;
    }
    match tool_name {
        "Write" => Some(DiffHint {
            path,
            proposed: input["content"].as_str().map(str::to_string),
            old_string: None,
            new_string: None,
        }),
        "Edit" => Some(DiffHint {
            path,
            proposed: None,
            old_string: input["old_string"].as_str().map(str::to_string),
            new_string: input["new_string"].as_str().map(str::to_string),
        }),
        _ => None,
    }
}

/// Computes proposed file contents for `editor/showDiff` from a [`DiffHint`].
pub fn compute_proposed_content(hint: &DiffHint, workspace: Option<&str>) -> Option<String> {
    if let Some(proposed) = &hint.proposed {
        return Some(proposed.clone());
    }
    let old = hint.old_string.as_deref()?;
    let new = hint.new_string.as_deref()?;
    let full = if std::path::Path::new(&hint.path).is_absolute() {
        std::path::PathBuf::from(&hint.path)
    } else {
        std::path::Path::new(workspace?).join(&hint.path)
    };
    let original = std::fs::read_to_string(full).ok()?;
    if original.contains(old) {
        Some(original.replacen(old, new, 1))
    } else {
        None
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    let single = s.lines().next().unwrap_or_default().trim();
    if single.chars().count() <= max_chars {
        single.to_string()
    } else {
        let mut out: String = single.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_bot(trust: TrustPolicy) -> BotConfig {
        BotConfig {
            id: "b1".into(),
            name: "Bot".into(),
            department: "Eng".into(),
            trust,
            ..BotConfig::default()
        }
    }

    #[test]
    fn policy_enforces_trust_and_per_bot_always_allow() {
        let mut bot = sample_bot(TrustPolicy::Ask);
        assert_eq!(evaluate_policy(&bot, "Edit"), PolicyDecision::AskUser);
        assert_eq!(evaluate_policy(&bot, "Bash"), PolicyDecision::AskUser);
        bot.always_allow_tools.push("Bash".into());
        assert_eq!(evaluate_policy(&bot, "Bash"), PolicyDecision::AutoAllow);

        let auto_edit = sample_bot(TrustPolicy::AutoEdit);
        assert_eq!(evaluate_policy(&auto_edit, "Edit"), PolicyDecision::AutoAllow);
        assert_eq!(evaluate_policy(&auto_edit, "Bash"), PolicyDecision::AskUser);
        assert_eq!(evaluate_policy(&auto_edit, "Delegation"), PolicyDecision::AskUser);

        let autonomous = sample_bot(TrustPolicy::Autonomous);
        assert_eq!(evaluate_policy(&autonomous, "Bash"), PolicyDecision::AutoAllow);
        assert_eq!(evaluate_policy(&autonomous, "Delegation"), PolicyDecision::AutoAllow);
    }

    #[test]
    fn the_safety_floor_asks_at_every_level_and_past_every_allowance() {
        let mut bot = sample_bot(TrustPolicy::Autonomous);
        bot.always_allow_tools.push("Bash".into());
        let allow_all = vec!["rm".to_string(), "git".to_string(), "terraform".to_string()];
        let own = vec!["terraform destroy".to_string()];
        let ask = |cmd: &str| evaluate_policy_with_input(&bot, "Bash", &json!({ "command": cmd }), &allow_all, &own);
        assert_eq!(ask("rm -rf build"), PolicyDecision::AskUser);
        assert_eq!(ask("git push --force"), PolicyDecision::AskUser);
        assert_eq!(ask("terraform destroy"), PolicyDecision::AskUser, "the person's own rule");
        assert_eq!(ask("rm -r build"), PolicyDecision::AutoAllow);
        assert_eq!(ask("terraform plan"), PolicyDecision::AutoAllow);
        assert!(floor_reason("Bash", &json!({ "command": "sudo ls" }), &[]).unwrap().contains("sudo"));
        assert!(floor_reason("Edit", &json!({ "command": "sudo ls" }), &[]).is_none(), "only shell commands");
    }

    #[test]
    fn extracts_diff_hint_and_summarizes_tools() {
        let input = json!({ "file_path": "src/lib.rs", "old_string": "a", "new_string": "b" });
        let hint = extract_diff_hint("Edit", &input).unwrap();
        assert_eq!(hint.path, "src/lib.rs");
        assert!(summarize_tool("Edit", &input).contains("src/lib.rs"));
    }
}
