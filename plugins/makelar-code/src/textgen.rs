//! A cheap one-shot text generator: short texts the panel
//! writes for itself (a commit message, a PR, a chat title, a branch name,
//! the next prompt it suggests), one turn, no tools. By default Claude Code
//! in print mode with a small model; `makelarCode.textGen.provider` can send
//! it to Makelar's API connection (OpenAI, Anthropic, OpenRouter…) or a
//! local Ollama instead.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::claude::Install;

/// The model asked for when the caller has no preference.
pub const FAST_MODEL: &str = "haiku";

/// Where the short texts are written (`makelarCode.textGen.provider`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Provider {
    /// Claude Code in print mode (`claude -p`).
    #[default]
    Claude,
    /// Makelar's API connection in use (Settings ▸ Makelar ▸ Connection).
    Connection,
    /// A local Ollama server.
    Ollama,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Claude, Provider::Connection, Provider::Ollama];

    pub fn id(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Connection => "connection",
            Provider::Ollama => "ollama",
        }
    }

    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == id.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Claude => "Claude Code (small model)",
            Provider::Connection => "Makelar's API connection",
            Provider::Ollama => "Ollama (local)",
        }
    }

    /// The model used when none is set.
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Claude => FAST_MODEL,
            // The connection's own model.
            Provider::Connection => "",
            Provider::Ollama => OLLAMA_MODEL,
        }
    }
}

const OLLAMA_URL: &str = "http://127.0.0.1:11434/v1";
const OLLAMA_MODEL: &str = "qwen2.5-coder:7b";

/// `makelarCode.textGen.*`: the generator and the style each text is
/// written in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    pub provider: Provider,
    /// Empty: the provider's default.
    pub model: String,
    /// Instructions added to what each text is asked with.
    pub title_style: String,
    pub commit_style: String,
    pub pr_style: String,
    pub branch_style: String,
    /// Chats on engines that don't title themselves get an AI title after
    /// their first turn.
    pub auto_titles: bool,
}

impl Config {
    pub fn model(&self) -> &str {
        let m = self.model.trim();
        if m.is_empty() { self.provider.default_model() } else { m }
    }
}

/// What a generator call needs besides its prompt: Claude Code (when
/// found) and Makelar's data folder (its connection), the workspace (its
/// settings).
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub install: Option<Install>,
    pub makelar_data: Option<PathBuf>,
    pub workspace: Option<String>,
}

/// Asks the configured generator once for at most `max_tokens`: Claude Code
/// in `cwd` (a scratch folder when None), or one chat completion.
pub fn generate(config: &Config, env: &Env, cwd: Option<&Path>, prompt: &str, max_tokens: u32, timeout: Duration) -> Result<String, String> {
    let model = config.model();
    match config.provider {
        Provider::Claude => {
            let install = env.install.clone().map_or_else(crate::claude::locate, Ok).map_err(|_| "Claude Code isn't installed: install it, or pick another text generator in Settings ▸ General.".to_string())?;
            let cwd = cwd.filter(|d| d.is_dir()).map(Path::to_path_buf).unwrap_or_else(scratch_dir);
            claude_once(&install, &cwd, model, prompt, timeout)
        }
        Provider::Connection => {
            let settings = agent_backends::settings::Settings::load(env.makelar_data.as_deref(), env.workspace.as_deref());
            let endpoint = crate::engine::runtime::api_endpoint(&settings)?;
            let model = if model.is_empty() { endpoint.model.as_str() } else { model };
            complete(&endpoint.base_url, endpoint.key.as_deref(), model, prompt, max_tokens, timeout)
        }
        Provider::Ollama => complete(OLLAMA_URL, None, model, prompt, max_tokens, timeout),
    }
}

/// One chat completion, the answer cleaned as Claude's is.
fn complete(base_url: &str, key: Option<&str>, model: &str, prompt: &str, max_tokens: u32, timeout: Duration) -> Result<String, String> {
    const SYSTEM: &str = "You write short texts for a developer tool. Reply with only the text asked for.";
    let ms = timeout.as_millis().min(u64::MAX as u128) as u64;
    let text = agent_runtime::openai_compat::complete(base_url, key, model, SYSTEM, prompt, max_tokens, ms).map_err(|e| format!("The text generator didn't answer: {e}"))?;
    let text = clean(&text);
    if text.is_empty() {
        return Err("The text generator didn't answer.".into());
    }
    Ok(text)
}

/// `request` with the user's style instructions, when they set some.
fn styled(request: String, style: &str) -> String {
    let style = style.trim();
    if style.is_empty() { request } else { format!("{request}\n\nFollow these instructions too: {style}") }
}

/// Asks Claude Code once: `prompt` on stdin, its answer trimmed (code
/// fences and quotes dropped). `cwd` is where it runs; nothing is saved to
/// the history. Gives up after `timeout`.
pub fn claude_once(install: &Install, cwd: &Path, model: &str, prompt: &str, timeout: Duration) -> Result<String, String> {
    claude_once_with(install, cwd, model, prompt, timeout, "")
}

/// As [`claude_once`], with only `tools` available ("Read,Grep"; "" for
/// none).
pub fn claude_once_with(install: &Install, cwd: &Path, model: &str, prompt: &str, timeout: Duration, tools: &str) -> Result<String, String> {
    claude_run(install, cwd, model, prompt, timeout, &["--tools", tools], None)
}

/// Claude Code in print mode with `extra` arguments (tools, permission
/// mode); stops early when `cancel` is set.
pub fn claude_run(
    install: &Install,
    cwd: &Path,
    model: &str,
    prompt: &str,
    timeout: Duration,
    extra: &[&str],
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String, String> {
    let mut cmd = Command::new(&install.binary);
    cmd.args(["-p", "--output-format", "text", "--no-session-persistence"]).args(extra).current_dir(cwd);
    if !model.is_empty() && model != "default" {
        cmd.args(["--model", model]);
    }
    if let Some(path) = install.path_env.as_deref() {
        cmd.env("PATH", path);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start Claude: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
    }
    // Read both pipes off this thread so a full pipe can't stall the child.
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut out = String::new();
            if let Some(mut r) = r {
                let _ = r.read_to_string(&mut out);
            }
            out
        })
    };
    let stdout = pipe(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let stderr = pipe(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Claude took too long.".into());
        }
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Stopped.".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let text = clean(&stdout.join().unwrap_or_default());
    if !status.success() || text.is_empty() {
        let err = stderr.join().unwrap_or_default().trim().to_string();
        return Err(if err.is_empty() { "Claude didn't answer.".into() } else { err });
    }
    Ok(text)
}

/// The answer without the fences or quotes a model wraps it in.
pub fn clean(text: &str) -> String {
    let t = text.trim();
    let t = t.strip_prefix("```").map_or(t, |rest| rest.split_once('\n').map_or(rest, |(_, body)| body));
    let t = t.strip_suffix("```").unwrap_or(t).trim();
    let quoted = t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('“') && t.ends_with('”')));
    let t = if quoted { t.trim_start_matches(['"', '“']).trim_end_matches(['"', '”']) } else { t };
    t.trim_matches('`').trim().to_string()
}

/// A scratch folder to run in: no project's files or instructions.
pub fn scratch_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("korupsi-textgen");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

// ── Suggested next prompt ─────────────────────────────────

/// What the suggestion is asked from: the last request and the reply,
/// the reply cut to its end (where the next step usually is).
pub fn next_prompt_request(last_user: &str, reply: &str) -> String {
    let tail: String = {
        let chars: Vec<char> = reply.trim().chars().collect();
        chars[chars.len().saturating_sub(1500)..].iter().collect()
    };
    let user: String = last_user.trim().chars().take(600).collect();
    format!(
        "Below is the end of a conversation between a developer and an AI coding agent. \
         Predict the single next message the developer is most likely to send. \
         Reply with only that message: at most 12 words, in the developer's language, no quotes, no explanation. \
         If there is no obvious next step, reply exactly NONE.\n\n\
         <developer>\n{user}\n</developer>\n\n<agent>\n{tail}\n</agent>"
    )
}

/// The suggestion from the model's answer: one short line, or none.
pub fn next_prompt_answer(answer: &str) -> Option<String> {
    let line = clean(answer).lines().map(str::trim).find(|l| !l.is_empty())?.to_string();
    let none = line.trim_end_matches('.').eq_ignore_ascii_case("none");
    (!none && line.chars().count() <= 120).then_some(line)
}

// ── Chat titles (A10) ─────────────────────────────────────────────────────

/// What a chat title is asked from: its first message.
pub fn title_request(first: &str, style: &str) -> String {
    let first: String = first.trim().chars().take(1500).collect();
    styled(
        format!(
            "Write a title for a conversation with an AI coding agent that starts with the message below. \
             At most 6 words, in the message's language, no quotes, no trailing period. Reply with the title alone.\n\n\
             <message>\n{first}\n</message>"
        ),
        style,
    )
}

/// The title from the answer: its first line, kept short.
pub fn title_answer(answer: &str) -> Option<String> {
    let line = clean(answer).lines().map(str::trim).find(|l| !l.is_empty())?.trim_end_matches('.').trim().to_string();
    let line = line.strip_prefix("Title:").map_or(line.as_str(), str::trim).to_string();
    (!line.is_empty()).then(|| line.chars().take(80).collect())
}

// ── Branch names (C14) ───────────────────────────────────────────────────

/// What a worktree's name (its folder and branch) is asked from: the task.
pub fn branch_request(task: &str, style: &str) -> String {
    let task: String = task.trim().chars().take(1500).collect();
    styled(
        format!(
            "Name a git branch for the task below: 2 to 5 lowercase English words joined by hyphens, \
             e.g. fix-parser-crash or add-dark-mode. No prefix, no slashes. Reply with the name alone.\n\n\
             <task>\n{task}\n</task>"
        ),
        style,
    )
}

/// The name from the answer, as a slug: letters, digits and hyphens, at
/// most 40 characters; None when nothing is left.
pub fn branch_answer(answer: &str) -> Option<String> {
    let line = clean(answer).lines().map(str::trim).find(|l| !l.is_empty())?.to_lowercase();
    let mut slug = String::new();
    for c in line.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    (!slug.is_empty()).then_some(slug)
}

// ── Commit messages and pull requests (M2) ───────────────────────────────

const COMMIT_PROMPT: &str = "Write a git commit message for the diff below. Imperative mood, a summary line under 72 characters, then a blank line and a short body only if the change needs explaining. Reply with the message alone: no code fences, no preamble.";

/// What a commit message is asked from: the diff (cut to 60 000 characters).
pub fn commit_request(diff: &str, style: &str) -> String {
    let diff: String = diff.chars().take(60_000).collect();
    format!("{}\n\n{diff}", styled(COMMIT_PROMPT.to_string(), style))
}

/// What a pull request is asked from: its commits and diff stat.
pub fn pr_request(branch: &str, base: &str, commits: &str, stat: &str, style: &str) -> String {
    let commits: String = commits.chars().take(8000).collect();
    let stat: String = stat.chars().take(4000).collect();
    styled(
        format!(
            "Write a pull request for branch {branch} into {base}. The first line is the title (under 72 characters, no prefix like \"Title:\"), \
             then a blank line, then a Markdown body: a short summary of what changed and why, and a list of the main changes. \
             Reply with the pull request alone.\n\n<commits>\n{commits}\n</commits>\n\n<diffstat>\n{stat}\n</diffstat>"
        ),
        style,
    )
}

/// `(title, body)` from the answer; None without a title.
pub fn pr_answer(answer: &str) -> Option<(String, String)> {
    let text = clean(answer);
    let mut lines = text.lines();
    let title = lines.by_ref().map(str::trim).find(|l| !l.is_empty())?;
    let title = title.trim_start_matches('#').trim();
    let title = title.strip_prefix("Title:").map_or(title, str::trim).to_string();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    (!title.is_empty()).then_some((title, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_lose_their_wrapping() {
        assert_eq!(clean("```\nfix: typo\n```"), "fix: typo");
        assert_eq!(clean("\"Run the tests\""), "Run the tests");
        assert_eq!(clean("  `ok`  "), "ok");
    }

    #[test]
    fn a_suggestion_is_one_short_line_or_none() {
        assert_eq!(next_prompt_answer("Run the tests\n"), Some("Run the tests".into()));
        assert_eq!(next_prompt_answer("NONE"), None);
        assert_eq!(next_prompt_answer("None."), None);
        assert_eq!(next_prompt_answer(&"x".repeat(200)), None);
        let asked = next_prompt_request("add a flag", &"y".repeat(3000));
        assert!(asked.contains("add a flag") && asked.contains(&format!("<agent>\n{}\n</agent>", "y".repeat(1500))));
    }

    #[test]
    fn providers_round_trip_and_default_their_model() {
        for p in Provider::ALL {
            assert_eq!(Provider::from_id(p.id()), Some(p));
        }
        assert_eq!(Provider::from_id("nope"), None);
        let config = Config::default();
        assert_eq!((config.provider, config.model()), (Provider::Claude, FAST_MODEL));
        let ollama = Config { provider: Provider::Ollama, model: "  ".into(), ..Config::default() };
        assert_eq!(ollama.model(), OLLAMA_MODEL);
        let set = Config { model: "sonnet".into(), ..Config::default() };
        assert_eq!(set.model(), "sonnet");
    }

    #[test]
    fn styles_are_added_only_when_set() {
        assert!(!title_request("fix it", "").contains("Follow these"));
        assert!(title_request("fix it", "Use Indonesian").ends_with("Follow these instructions too: Use Indonesian"));
        let commit = commit_request("diff --git a b", "Conventional Commits");
        assert!(commit.contains("Conventional Commits") && commit.ends_with("diff --git a b"));
    }

    #[test]
    fn titles_are_one_short_line() {
        assert_eq!(title_answer("\"Fix the parser crash.\"\n"), Some("Fix the parser crash".into()));
        assert_eq!(title_answer("Title: Dark mode"), Some("Dark mode".into()));
        assert_eq!(title_answer("  \n"), None);
        assert_eq!(title_answer(&"x".repeat(200)).map(|t| t.chars().count()), Some(80));
    }

    #[test]
    fn branch_names_become_slugs() {
        assert_eq!(branch_answer("fix-parser-crash"), Some("fix-parser-crash".into()));
        assert_eq!(branch_answer("`Add Dark Mode`"), Some("add-dark-mode".into()));
        assert_eq!(branch_answer("feature/new_api!"), Some("feature-new-api".into()));
        assert_eq!(branch_answer("—"), None);
        assert!(branch_answer(&"word-".repeat(20)).is_some_and(|b| b.len() <= 40 && !b.ends_with('-')));
    }

    #[test]
    fn a_pull_request_splits_into_title_and_body() {
        assert_eq!(pr_answer("Add dark mode\n\n## Summary\n- theme"), Some(("Add dark mode".into(), "## Summary\n- theme".into())));
        assert_eq!(pr_answer("# Title: Fix crash"), Some(("Fix crash".into(), String::new())));
        assert_eq!(pr_answer(""), None);
        assert!(pr_request("wt-x", "main", "- a", "1 file", "").contains("<commits>\n- a\n</commits>"));
    }
}
