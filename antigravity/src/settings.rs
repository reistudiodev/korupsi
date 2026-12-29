//! Antigravity settings and permission management.
//!
//! Synchronizes with `~/.gemini/antigravity-cli/settings.json`, using the keys
//! agy itself reads (`agy -p /config` lists them): `agentMode`,
//! `toolPermission`, `useG1Credits`, `queuedMessages`, … and `permissions`.
//! Saving changes only those keys and keeps the rest of the file.

use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SECURITY_MODES: &[(&str, &str)] = &[
    ("full_access", "Full Access"),
    ("sandboxed", "Sandboxed"),
    ("strict", "Strict"),
];

pub const TERMINAL_EXECUTION_POLICIES: &[(&str, &str)] = &[
    ("always_proceed", "Always Run"),
    ("allowlist", "Allowlist Only"),
];

/// `agentMode`: how a conversation starts ("" is agy's Default: asks).
pub const AGENT_MODES: &[(&str, &str)] = &[
    ("auto", "Auto"),
    ("accept-edits", "Accept Edits"),
    ("plan", "Plan"),
    ("", "Ask Every Time"),
];

/// `toolPermission`: what still needs approval.
pub const TOOL_PERMISSIONS: &[(&str, &str)] = &[
    ("always-proceed", "Always Proceed (Turbo)"),
    ("request-review", "Request Review"),
    ("strict", "Strict"),
];

/// `queuedMessages`: a message sent while the agent works.
pub const QUEUED_MESSAGES: &[(&str, &str)] = &[("queue", "Queue"), ("send-immediately", "Send Immediately")];

/// `artifactReviewPolicy`: plans and other artifacts.
pub const ARTIFACT_REVIEW: &[(&str, &str)] = &[("asks-for-review", "Ask for Review"), ("always-proceed", "Always Proceed")];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AntigravitySettings {
    pub agent_mode: String,
    pub tool_permission: String,
    pub queued_messages: String,
    pub artifact_review: String,
    pub non_workspace_access: bool,
    pub terminal_sandbox: bool,
    pub show_thinking: bool,
    /// Derived from `toolPermission` / `enableTerminalSandbox`, for the
    /// Antigravity panel's older picker.
    pub security_mode: String,
    pub terminal_execution: String,
    pub gcp_project_id: String,
    /// `useG1Credits`: AI credits once the quota runs out.
    pub enable_credit_overages: bool,
    pub allow_commands: Vec<String>,
    pub deny_commands: Vec<String>,
    pub read_files: Vec<String>,
    pub write_files: Vec<String>,
    pub mcp_tools: Vec<String>,
    pub read_urls: Vec<String>,
    /// `orchestrator.planner` / `.executor`: the Orchestrator models' two
    /// roles, as model ids with their effort ("gemini-4-neon-high"); empty
    /// for agy's choice.
    pub orchestrator_planner: String,
    pub orchestrator_executor: String,
}

impl Default for AntigravitySettings {
    fn default() -> Self {
        AntigravitySettings {
            agent_mode: "auto".to_string(),
            tool_permission: "request-review".to_string(),
            queued_messages: "queue".to_string(),
            artifact_review: "asks-for-review".to_string(),
            non_workspace_access: false,
            terminal_sandbox: false,
            show_thinking: false,
            security_mode: "strict".to_string(),
            terminal_execution: "always_proceed".to_string(),
            gcp_project_id: String::new(),
            enable_credit_overages: false,
            allow_commands: vec!["*".to_string()],
            deny_commands: Vec::new(),
            read_files: Vec::new(),
            write_files: Vec::new(),
            mcp_tools: vec!["*".to_string()],
            read_urls: Vec::new(),
            orchestrator_planner: String::new(),
            orchestrator_executor: String::new(),
        }
    }
}

impl AntigravitySettings {
    /// Loads agy's settings from `~/.gemini/antigravity-cli/settings.json`,
    /// the file agy reads.
    pub fn load(_workspace: Option<&str>) -> Self {
        let content = std::fs::read_to_string(Self::primary_settings_path());

        let mut settings = AntigravitySettings::default();

        if let Ok(raw) = content {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let text = |key: &str| val.get(key).and_then(Value::as_str).map(str::to_string);
                let flag = |key: &str| val.get(key).and_then(Value::as_bool);
                if let Some(v) = text("agentMode") {
                    settings.agent_mode = v;
                }
                if let Some(v) = text("toolPermission").filter(|v| !v.is_empty()) {
                    settings.tool_permission = v;
                }
                if let Some(v) = text("queuedMessages").filter(|v| !v.is_empty()) {
                    settings.queued_messages = v;
                }
                if let Some(v) = text("artifactReviewPolicy").filter(|v| !v.is_empty()) {
                    settings.artifact_review = v;
                }
                if let Some(v) = text("gcp").or_else(|| text("gcpProjectId")) {
                    settings.gcp_project_id = v;
                }
                if let Some(v) = flag("useG1Credits") {
                    settings.enable_credit_overages = v;
                }
                let role = |key: &str| val.get("orchestrator").and_then(|o| o.get(key)).and_then(Value::as_str).map(str::to_string);
                settings.orchestrator_planner = role("planner").unwrap_or_default();
                settings.orchestrator_executor = role("executor").unwrap_or_default();
                settings.non_workspace_access = flag("allowNonWorkspaceAccess").unwrap_or(false);
                settings.terminal_sandbox = flag("enableTerminalSandbox").unwrap_or(false);
                settings.show_thinking = flag("showThinking").unwrap_or(false);
                settings.security_mode = if settings.terminal_sandbox {
                    "sandboxed"
                } else if settings.tool_permission == "always-proceed" {
                    "full_access"
                } else {
                    "strict"
                }
                .to_string();

                if let Some(perms) = val.get("permissions").and_then(Value::as_object) {
                    if let Some(allow) = perms.get("allow").and_then(Value::as_array) {
                        let mut cmds = Vec::new();
                        let mut reads = Vec::new();
                        let mut writes = Vec::new();
                        let mut mcps = Vec::new();
                        let mut urls = Vec::new();

                        for item in allow.iter().filter_map(Value::as_str) {
                            if let Some(inner) = strip_rule(item, "command(") {
                                cmds.push(inner.to_string());
                            } else if let Some(inner) = strip_rule(item, "read_file(") {
                                reads.push(inner.to_string());
                            } else if let Some(inner) = strip_rule(item, "write_file(") {
                                writes.push(inner.to_string());
                            } else if let Some(inner) = strip_rule(item, "mcp(") {
                                mcps.push(inner.to_string());
                            } else if let Some(inner) = strip_rule(item, "url(") {
                                urls.push(inner.to_string());
                            }
                        }

                        settings.terminal_execution =
                            if cmds.iter().any(|c| c == "*") { "always_proceed" } else { "allowlist" }.to_string();
                        if !cmds.is_empty() {
                            settings.allow_commands = cmds;
                        }
                        if !reads.is_empty() {
                            settings.read_files = reads;
                        }
                        if !writes.is_empty() {
                            settings.write_files = writes;
                        }
                        if !mcps.is_empty() {
                            settings.mcp_tools = mcps;
                        }
                        if !urls.is_empty() {
                            settings.read_urls = urls;
                        }
                    }

                    if let Some(deny) = perms.get("deny").and_then(Value::as_array) {
                        let mut deny_cmds = Vec::new();
                        for item in deny.iter().filter_map(Value::as_str) {
                            if let Some(inner) = strip_rule(item, "command(") {
                                deny_cmds.push(inner.to_string());
                            }
                        }
                        settings.deny_commands = deny_cmds;
                    }
                }
            }
        }

        settings
    }

    /// The Antigravity panel's older Security picker, as agy's own keys.
    pub fn set_security_mode(&mut self, mode: &str) {
        self.security_mode = mode.to_string();
        self.terminal_sandbox = mode == "sandboxed";
        self.tool_permission = if mode == "full_access" { "always-proceed" } else { "strict" }.to_string();
    }

    /// Writes these settings into agy's settings.json, keeping every key
    /// they don't cover (agy's own /config writes the same file).
    pub fn save(&self, _workspace: Option<&str>) -> std::io::Result<()> {
        let mut allow_rules = Vec::new();

        // 1. Terminal commands
        if self.terminal_execution == "always_proceed" {
            allow_rules.push("command(*)".to_string());
        }
        for cmd in &self.allow_commands {
            if cmd != "*" {
                allow_rules.push(format!("command({cmd})"));
            }
        }

        // 2. MCP Tools
        if self.mcp_tools.is_empty() || self.mcp_tools.iter().any(|m| m == "*") {
            allow_rules.push("mcp(*)".to_string());
        }
        for tool in &self.mcp_tools {
            if tool != "*" {
                allow_rules.push(format!("mcp({tool})"));
            }
        }

        // 3. File Access
        for path in &self.read_files {
            allow_rules.push(format!("read_file({path})"));
        }
        for path in &self.write_files {
            allow_rules.push(format!("write_file({path})"));
        }

        // 4. Web URLs
        for url in &self.read_urls {
            allow_rules.push(format!("url({url})"));
        }

        allow_rules.sort();
        allow_rules.dedup();

        let deny_rules: Vec<String> = self.deny_commands.iter().map(|cmd| format!("command({cmd})")).collect();

        let path = Self::primary_settings_path();
        let mut doc = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        self.merge_into(&mut doc, allow_rules, deny_rules);

        let serialized = serde_json::to_string_pretty(&doc).map_err(|e| std::io::Error::other(e.to_string()))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, serialized)
    }

    fn merge_into(&self, doc: &mut Value, allow: Vec<String>, deny: Vec<String>) {
        let Some(obj) = doc.as_object_mut() else { return };
        // Keys earlier versions wrote that agy never read.
        for stale in ["securityMode", "terminalExecution", "gcpProjectId", "enableCreditOverages"] {
            obj.remove(stale);
        }
        obj.insert("agentMode".into(), self.agent_mode.clone().into());
        obj.insert("toolPermission".into(), self.tool_permission.clone().into());
        obj.insert("queuedMessages".into(), self.queued_messages.clone().into());
        obj.insert("artifactReviewPolicy".into(), self.artifact_review.clone().into());
        obj.insert("allowNonWorkspaceAccess".into(), self.non_workspace_access.into());
        obj.insert("enableTerminalSandbox".into(), self.terminal_sandbox.into());
        obj.insert("showThinking".into(), self.show_thinking.into());
        obj.insert("useG1Credits".into(), self.enable_credit_overages.into());
        obj.insert("gcp".into(), self.gcp_project_id.clone().into());
        let mut roles = obj.get("orchestrator").and_then(Value::as_object).cloned().unwrap_or_default();
        for (key, model) in [("planner", &self.orchestrator_planner), ("executor", &self.orchestrator_executor)] {
            if model.is_empty() {
                roles.remove(key);
            } else {
                roles.insert(key.into(), model.clone().into());
            }
        }
        if roles.is_empty() {
            obj.remove("orchestrator");
        } else {
            obj.insert("orchestrator".into(), Value::Object(roles));
        }
        let mut perms = obj.get("permissions").and_then(Value::as_object).cloned().unwrap_or_default();
        perms.insert("allow".into(), allow.into());
        if deny.is_empty() {
            perms.remove("deny");
        } else {
            perms.insert("deny".into(), deny.into());
        }
        obj.insert("permissions".into(), Value::Object(perms));
    }

    /// Pre-populates common Antigravity IDE paths and tools.
    pub fn apply_ide_presets(&mut self) {
        let default_reads = [
            "/opt/homebrew/Cellar/tomcat",
            "/private/tmp",
            "/tmp",
            "~/.agents/skills",
        ];
        for path in default_reads {
            if !self.read_files.iter().any(|p| p == path) {
                self.read_files.push(path.to_string());
            }
        }

        let default_writes = [
            "/tmp",
            "/private/tmp",
        ];
        for path in default_writes {
            if !self.write_files.iter().any(|p| p == path) {
                self.write_files.push(path.to_string());
            }
        }

        let default_mcps = [
            "code-review-graph/build_or_update_graph_tool",
            "code-review-graph/detect_changes",
            "code-review-graph/embed_graph_tool",
            "code-review-graph/get_architecture_overview",
            "code-review-graph/get_architecture_overview_tool",
            "code-review-graph/get_review_context_tool",
            "code-review-graph/list_communities_tool",
            "code-review-graph/list_graph_stats_tool",
            "code-review-graph/list_repos_tool",
            "code-review-graph/query_graph_tool",
            "code-review-graph/semantic_search_nodes",
            "code-review-graph/semantic_search_nodes_tool",
            "stitch/get_screen",
        ];
        for tool in default_mcps {
            if !self.mcp_tools.iter().any(|t| t == tool) {
                self.mcp_tools.push(tool.to_string());
            }
        }

        let default_urls = [
            "docs.api.co.id",
            "docs.docker.com",
            "github.com",
            "raw.githubusercontent.com",
            "supabase.com",
            "vite.dev",
            "localhost",
        ];
        for url in default_urls {
            if !self.read_urls.iter().any(|u| u == url) {
                self.read_urls.push(url.to_string());
            }
        }
    }

    fn primary_settings_path() -> PathBuf {
        if let Some(home) = korupsi_plugin_sdk::home_dir() {
            home.join(".gemini/antigravity-cli/settings.json")
        } else {
            PathBuf::from(".gemini/antigravity-cli/settings.json")
        }
    }
}

fn strip_rule<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.starts_with(prefix) && s.ends_with(')') {
        Some(&s[prefix.len()..s.len() - 1])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_strips_permission_rules() {
        assert_eq!(strip_rule("command(git status)", "command("), Some("git status"));
        assert_eq!(strip_rule("read_file(/tmp/a)", "read_file("), Some("/tmp/a"));
        assert_eq!(strip_rule("write_file(/tmp/b)", "write_file("), Some("/tmp/b"));
        assert_eq!(strip_rule("mcp(tool_a)", "mcp("), Some("tool_a"));
        assert_eq!(strip_rule("invalid_rule", "command("), None);
    }

    #[test]
    fn saving_keeps_agys_other_keys_and_drops_stale_ones() {
        let mut doc = serde_json::json!({ "verbosity": "high", "securityMode": "strict", "permissions": { "ask": ["x"] } });
        let s = AntigravitySettings { tool_permission: "strict".into(), enable_credit_overages: true, ..AntigravitySettings::default() };
        s.merge_into(&mut doc, vec!["mcp(*)".into()], Vec::new());
        assert_eq!(doc["verbosity"], "high");
        assert!(doc.get("securityMode").is_none());
        assert_eq!(doc["toolPermission"], "strict");
        assert_eq!(doc["useG1Credits"], true);
        assert_eq!(doc["permissions"]["ask"][0], "x");
        assert_eq!(doc["permissions"]["allow"][0], "mcp(*)");
    }

    #[test]
    fn the_orchestrator_roles_are_agys_keys() {
        let mut doc = serde_json::json!({ "orchestrator": { "planner": "old", "other": 1 } });
        let mut s = AntigravitySettings { orchestrator_executor: "gemini-4-hydrogen-medium".into(), ..AntigravitySettings::default() };
        s.merge_into(&mut doc, Vec::new(), Vec::new());
        assert_eq!(doc["orchestrator"], serde_json::json!({ "executor": "gemini-4-hydrogen-medium", "other": 1 }));
        s.orchestrator_executor.clear();
        let mut doc = serde_json::json!({ "orchestrator": { "planner": "old" } });
        s.merge_into(&mut doc, Vec::new(), Vec::new());
        assert!(doc.get("orchestrator").is_none(), "agy's own choice again");
    }

    #[test]
    fn applies_ide_presets_cleanly() {
        let mut settings = AntigravitySettings::default();
        settings.apply_ide_presets();

        assert!(settings.mcp_tools.iter().any(|m| m.contains("code-review-graph")));
        assert!(settings.read_urls.iter().any(|u| u == "docs.docker.com"));
        assert!(settings.read_files.iter().any(|p| p.contains("tomcat")));
    }
}
