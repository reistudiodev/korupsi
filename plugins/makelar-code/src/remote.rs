//! Claude Code's cloud sessions (claude.ai/code). Anthropic's terms keep a
//! Claude sign-in for Claude Code and its own apps: Makelar doesn't read it
//! to call claude.ai, so it can't list them; they open on claude.ai/code,
//! or with Claude Code's own `--teleport`.

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteSession {
    pub id: String,
    pub title: String,
    /// Seconds since 1970.
    pub updated: u64,
    pub status: String,
    /// "owner/name" of its repository, when it has one.
    pub repo: Option<String>,
}

/// Why the list isn't shown here (see the module comment).
pub fn list() -> Result<Vec<RemoteSession>, String> {
    Err("Cloud sessions are on claude.ai/code. To continue one here, run `claude --teleport` in Terminal.".into())
}
