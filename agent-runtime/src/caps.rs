//! What an engine can do. The panel shows a feature only when its engine
//! offers it, and ignores actions for one it doesn't: no button that does
//! nothing.

/// Features that need the engine. Panel features (tabs, bookmarks, groups,
/// archive, Focus View, diff review, worktrees of the panel) are not here:
/// every engine gets those.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capabilities {
    /// Permission modes beyond asking (Edit automatically, Plan, Auto…).
    pub modes: bool,
    /// Plan mode's approval card (ExitPlanMode).
    pub plan_approval: bool,
    /// Continue a conversation later (History ▸ open).
    pub resume: bool,
    /// Fork a conversation into a new tab.
    pub fork: bool,
    /// Rewind the conversation (not only the files).
    pub rewind: bool,
    /// The engine writes the transcript to export.
    pub export: bool,
    /// Messages typed mid-turn are queued and steered in; can be withdrawn.
    pub queue: bool,
    /// `/btw` side questions.
    pub side_question: bool,
    /// Background tasks and subagents: their output, Stop.
    pub tasks: bool,
    /// MCP servers: live status, enable/disable, reconnect, sign-in.
    pub mcp_runtime: bool,
    /// Permanent allow/deny rules.
    pub permission_rules: bool,
    /// Sandbox settings.
    pub sandbox: bool,
    /// The Customize screen: plugins, skills, hooks, memory, agents, styles.
    pub customize: bool,
    /// The `/` menu.
    pub slash_commands: bool,
    /// Plan limits, usage credits.
    pub usage_limits: bool,
    /// Signing in to the engine's account from the panel.
    pub login: bool,
    /// Features of the engine maker's account: Remote Control, cloud
    /// sessions, Chrome, Claude Design, fast mode.
    pub remote: bool,
    /// Feedback and ratings sent to the engine's maker.
    pub feedback: bool,
    /// Continue this conversation in Terminal with the engine's CLI.
    pub terminal_handoff: bool,
    /// Effort / thinking levels.
    pub effort: bool,
    /// The model menu (the engine's own models).
    pub models: bool,
    /// An answer can change what runs (a partly accepted edit).
    pub edited_input: bool,
    /// Images in a message.
    pub images: bool,
    /// The engine names the conversation itself.
    pub titles: bool,
    /// API keys, base URLs, saved connections (engines on the user's own provider).
    pub connections: bool,
}

/// A tab is Claude Code's until its engine says otherwise.
impl Default for Capabilities {
    fn default() -> Self {
        Capabilities::claude()
    }
}

impl Capabilities {
    /// Claude Code: everything but connections (it signs in to its account).
    pub fn claude() -> Capabilities {
        Capabilities { connections: false, ..Capabilities::all() }
    }

    pub fn all() -> Capabilities {
        Capabilities {
            modes: true,
            plan_approval: true,
            resume: true,
            fork: true,
            rewind: true,
            export: true,
            queue: true,
            side_question: true,
            tasks: true,
            mcp_runtime: true,
            permission_rules: true,
            sandbox: true,
            customize: true,
            slash_commands: true,
            usage_limits: true,
            login: true,
            remote: true,
            feedback: true,
            terminal_handoff: true,
            effort: true,
            models: true,
            edited_input: true,
            images: true,
            titles: true,
            connections: true,
        }
    }

    pub fn none() -> Capabilities {
        Capabilities {
            modes: false,
            plan_approval: false,
            resume: false,
            fork: false,
            rewind: false,
            export: false,
            queue: false,
            side_question: false,
            tasks: false,
            mcp_runtime: false,
            permission_rules: false,
            sandbox: false,
            customize: false,
            slash_commands: false,
            usage_limits: false,
            login: false,
            remote: false,
            feedback: false,
            terminal_handoff: false,
            effort: false,
            models: false,
            edited_input: false,
            images: false,
            titles: false,
            connections: false,
        }
    }

    /// Whether panel action `action` (`name` or `name:arg`) is something this
    /// engine offers. Actions not tied to a capability are always allowed.
    pub fn allows(&self, action: &str) -> bool {
        let name = action.split(':').next().unwrap_or(action);
        match name {
            "fork" => self.fork,
            "export" => self.export,
            "rewind_conv" | "rewind_both" => self.rewind,
            // Queued messages wait in the panel for an engine that can't
            // queue: Edit and Remove work there too.
            // The Tasks pane lists more than the engine's tasks.
            "toggle_tasks" => true,
            "task_output" | "stop_task" | "background" => self.tasks,
            "mcp_reconnect" | "mcp_toggle" | "mcp_auth" | "mcp_clear_auth" | "mcp_refresh" | "mcp_transport" => self.mcp_runtime,
            "rules_refresh" | "rule_add" | "rule_remove" => self.permission_rules,
            "sandbox_set" | "sandbox_exclude" | "sandbox_fallback" => self.sandbox,
            "toggle_customize" | "open_host_customize" | "customize_section" | "plugin_query" | "plugin_install" | "plugin_act" | "skill_query"
            | "skill_state" | "hook_add" | "hook_remove" | "hook_event" | "memories" | "memory_open" | "memory_auto"
            | "agent_add" | "agent_open" | "style" | "style_add" | "customize_refresh" | "customize_load" => self.customize,
            n if n.starts_with("market_") => self.customize,
            "refresh_usage" | "usage_credits" | "toggle_usage" | "usage" | "open_host_usage" => self.usage_limits,
            n if n.starts_with("auth_") || n == "refresh_auth" => self.login,
            "remote_toggle" | "cloud_open" | "chrome_default" | "fast_mode" => self.remote,
            n if n.starts_with("design_") => self.remote,
            "rate" | "toggle_feedback" | "feedback_send" => self.feedback,
            "open_terminal" => self.terminal_handoff,
            "context_compact" => self.slash_commands,
            "effort" => self.effort,
            "model" => self.models,
            "plan-approve" | "plan-approve-edits" | "plan-keep" | "plan_open" => self.plan_approval,
            "mode" => self.modes,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_code_offers_everything_but_connections() {
        let caps = Capabilities::claude();
        assert!(!caps.connections);
        assert_eq!(Capabilities { connections: true, ..caps }, Capabilities::all());
    }

    #[test]
    fn actions_follow_their_capability() {
        let none = Capabilities::none();
        for action in ["fork", "export", "rewind_conv", "mcp_toggle:github", "rule_add", "plugin_install:x",
            "market_add", "auth_login_claudeai", "remote_toggle", "design_sign_in", "rate:i3:good", "open_terminal",
            "plan-approve:r1", "stop_task:t1"]
        {
            assert!(!none.allows(action), "{action}");
            assert!(Capabilities::all().allows(action), "{action}");
        }
        for panel in ["unqueue:u1", "dequeue:u1", "steer_now:u1", "new", "new_tab", "send", "bookmark:i1", "toggle_focus_view", "review_all", "rewind_code:i2", "archive:s1"] {
            assert!(none.allows(panel), "{panel} is the panel's own");
        }
    }
}
