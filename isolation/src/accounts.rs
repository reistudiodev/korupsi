//! Isolation Mode's own sign-ins, apart from this Mac's: a separate
//! subscription token or API key per engine, kept in this Mac's Keychain
//! and handed only to engines running inside an isolated container. The
//! user signs in once (in the container, through Korupsi); every later
//! container gets the same sign-in, so nobody signs in twice.
//!
//! Code under test runs in the same container as the engine and can read
//! these, as it can read any key handed to an engine there; the Network
//! panel is what keeps them from leaving.

use std::process::Command;

use base64::Engine as _;

use crate::engines::{ContainerTarget, AGY_HOSTS, AGY_IN_CONTAINER, CLAUDE_HOSTS, CLAUDE_IN_CONTAINER, CODEX_HOME, CODEX_HOSTS, CODEX_IN_CONTAINER};

/// How an engine signs in inside the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// Prints a token once the browser step is done (`claude setup-token`).
    Token { env: &'static str, prefix: &'static str },
    /// Leaves its sign-in in files under `root` (`codex login`, agy).
    Files { root: &'static str, check: &'static str },
}

/// An engine the Launch dialog can bring into the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoEngine {
    pub id: &'static str,
    pub label: &'static str,
    /// Its program inside the container.
    pub program: &'static str,
    /// Its sign-in command's arguments; `None` when it only takes a key.
    pub sign_in_args: Option<&'static [&'static str]>,
    pub sign_in: Option<SignIn>,
    /// The environment variable its API key goes in.
    pub key_env: &'static str,
    /// The hosts it talks to (its API and its sign-in): allowed without asking.
    pub hosts: &'static [&'static str],
}

pub const ISO_ENGINES: &[IsoEngine] = &[
    IsoEngine {
        id: "claude",
        label: "Claude Code",
        program: CLAUDE_IN_CONTAINER,
        sign_in_args: Some(&["setup-token"]),
        sign_in: Some(SignIn::Token { env: "CLAUDE_CODE_OAUTH_TOKEN", prefix: "sk-ant-oat" }),
        key_env: "ANTHROPIC_API_KEY",
        hosts: CLAUDE_HOSTS,
    },
    IsoEngine {
        id: "antigravity",
        label: "Antigravity",
        program: AGY_IN_CONTAINER,
        // agy 1.5 asks for a sign-in when it starts signed out.
        sign_in_args: Some(&[]),
        sign_in: Some(SignIn::Files { root: "/tmp/.gemini", check: "antigravity-cli" }),
        key_env: "GEMINI_API_KEY",
        hosts: AGY_HOSTS,
    },
    IsoEngine {
        id: "codex",
        label: "Codex",
        program: CODEX_IN_CONTAINER,
        sign_in_args: Some(&["login", "--device-auth"]),
        sign_in: Some(SignIn::Files { root: CODEX_HOME, check: "auth.json" }),
        key_env: "CODEX_API_KEY",
        hosts: CODEX_HOSTS,
    },
    IsoEngine {
        id: "gemini",
        label: "Gemini CLI",
        program: "/opt/korupsi-engines/bin/gemini",
        sign_in_args: None,
        sign_in: None,
        key_env: "GEMINI_API_KEY",
        hosts: &["generativelanguage.googleapis.com"],
    },
];

#[must_use]
pub fn iso_engine(id: &str) -> Option<&'static IsoEngine> {
    ISO_ENGINES.iter().find(|e| e.id == id)
}

/// What an engine's isolation account holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    None,
    /// Signed in with a subscription (token or sign-in files).
    Subscription,
    ApiKey,
}

fn slot(id: &str, kind: &str) -> String {
    format!("isolation:{id}:{kind}")
}

#[must_use]
pub fn account(id: &str) -> Account {
    if long_get(&slot(id, "signin")).is_some() {
        Account::Subscription
    } else if long_get(&slot(id, "api-key")).is_some() {
        Account::ApiKey
    } else {
        Account::None
    }
}

pub fn save_api_key(id: &str, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() || key.contains(char::is_whitespace) {
        return Err("Paste the key first (one line, no spaces).".into());
    }
    long_set(&slot(id, "api-key"), key)
}

/// Forgets the engine's isolation account (this Mac's own is untouched).
pub fn sign_out(id: &str) {
    long_delete(&slot(id, "signin"));
    long_delete(&slot(id, "api-key"));
}

/// The masked key, for Settings: `sk-ant-…3f2a`.
#[must_use]
pub fn masked_key(id: &str) -> Option<String> {
    let key = long_get(&slot(id, "api-key"))?;
    let head: String = key.chars().take(7).collect();
    let tail: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    Some(format!("{head}…{tail}"))
}

/// The environment `id` gets from its isolation account: its token or its
/// key. Empty with no account (or one kept in files).
#[must_use]
pub fn engine_env(id: &str) -> Vec<(String, String)> {
    let Some(engine) = iso_engine(id) else { return Vec::new() };
    if let (Some(SignIn::Token { env, .. }), Some(token)) = (engine.sign_in, long_get(&slot(id, "signin"))) {
        return vec![(env.to_owned(), token)];
    }
    long_get(&slot(id, "api-key")).map(|key| vec![(engine.key_env.to_owned(), key)]).unwrap_or_default()
}

/// The environment keys `id`'s isolation account replaces: this Mac's own
/// keys for it must not reach the container alongside (Claude Code takes
/// `ANTHROPIC_API_KEY` over a token).
#[must_use]
pub fn shadowed_env(id: &str) -> &'static [&'static str] {
    match id {
        "claude" => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"],
        "codex" => &["CODEX_API_KEY", "OPENAI_API_KEY"],
        "antigravity" | "gemini" => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        _ => &[],
    }
}

/// `cmd` with `id`'s isolation account in its environment (and this Mac's
/// keys for it out), when there is one.
pub fn apply(cmd: &mut Command, id: &str) {
    let env = engine_env(id);
    if env.is_empty() && account(id) == Account::None {
        return;
    }
    for key in shadowed_env(id) {
        cmd.env_remove(key);
    }
    for (key, value) in env {
        cmd.env(key, value);
    }
}

/// Puts `id`'s sign-in files into the container when they aren't there
/// (a new container, or a restart emptied its tmpfs).
pub fn restore_files(target: &ContainerTarget, id: &str) -> Result<(), String> {
    let Some(IsoEngine { sign_in: Some(SignIn::Files { root, check }), .. }) = iso_engine(id) else { return Ok(()) };
    let Some(saved) = long_get(&slot(id, "signin")) else { return Ok(()) };
    let present = target.runtime.exec(&target.id, &["test", "-e", &format!("{root}/{check}")], None).is_ok_and(|o| o.success());
    if present {
        return Ok(());
    }
    let tarball = base64::engine::general_purpose::STANDARD.decode(saved).map_err(|e| e.to_string())?;
    let out = target
        .runtime
        .exec_with_stdin(&target.id, &["sh", "-c", "mkdir -p \"$1\" && tar -xzf - -C \"$1\"", "--", root], None, &tarball)
        .map_err(|e| e.to_string())?;
    out.success().then_some(()).ok_or_else(|| out.stderr_lossy())
}

/// A command to run: (program, args, environment).
pub type CommandSpec = (String, Vec<String>, Vec<(String, String)>);

/// `id`'s sign-in, run inside `target` on a terminal of its own (it draws
/// a terminal UI): the program, its arguments and their environment, for a
/// PTY on this Mac. `None` when it only takes a key.
#[must_use]
pub fn sign_in_command(target: &ContainerTarget, id: &str) -> Option<CommandSpec> {
    let engine = iso_engine(id)?;
    let args = engine.sign_in_args?;
    let mut cmd = Command::new(engine.program);
    cmd.args(args);
    cmd.env("TERM", "xterm-256color");
    let exec = crate::engines::launch_in_container(&cmd, engine.program, target).ok()?;
    let mut argv: Vec<String> = exec.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    // `docker exec -i` → `-it`: the sign-in needs a terminal in there too.
    let at = argv.iter().position(|a| a == "exec")?;
    if argv.get(at + 1).map(String::as_str) == Some("-i") {
        argv[at + 1] = "-it".into();
    }
    let env = exec.get_envs().filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned()))).collect();
    Some((exec.get_program().to_string_lossy().into_owned(), argv, env))
}

/// The sign-in files `id` has in the container now ("size path" lines,
/// logs and caches left out); a sign-in is done when they change.
#[must_use]
pub fn sign_in_files(target: &ContainerTarget, id: &str) -> Vec<String> {
    let Some(IsoEngine { sign_in: Some(SignIn::Files { root, .. }), .. }) = iso_engine(id) else { return Vec::new() };
    let script = format!("cd \"$1\" 2>/dev/null && find . -type f -size -64k -exec wc -c {{}} + | grep -v -E '{NOISE}| total$' | sort");
    target
        .runtime
        .exec(&target.id, &["sh", "-c", &script, "--", root], None)
        .map(|o| o.stdout_lossy().lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

/// Folders of an engine's home that aren't its sign-in.
const NOISE: &str = "/(log|logs|brain|conversations|cache|crashes|implicit|presence|annotations|updater|media_cas|sessions|tmp)/";

/// What a sign-in left behind, to save: the token on the screen, or the
/// sign-in files in the container. `None` while it isn't done.
#[must_use]
pub fn harvest(target: &ContainerTarget, id: &str, screen: &str) -> Option<String> {
    match iso_engine(id)?.sign_in? {
        SignIn::Token { prefix, .. } => find_token(screen, prefix),
        SignIn::Files { root, check } => {
            let there = target.runtime.exec(&target.id, &["test", "-e", &format!("{root}/{check}")], None).is_ok_and(|o| o.success());
            if !there {
                return None;
            }
            // Small files only: logs, conversations and caches stay.
            let script = format!("cd \"$1\" && find . -type f -size -64k | grep -v -E '{NOISE}' | tar -czf - -T -");
            let out = target.runtime.exec(&target.id, &["sh", "-c", &script, "--", root], None).ok()?;
            (out.success() && !out.stdout.is_empty()).then(|| base64::engine::general_purpose::STANDARD.encode(&out.stdout))
        }
    }
}

/// Saves what [`harvest`] found as `id`'s isolation account.
pub fn save_sign_in(id: &str, credential: &str) -> Result<(), String> {
    long_set(&slot(id, "signin"), credential)
}

/// Saves the container's sign-in files again (an engine refreshes its
/// tokens there), before the container goes.
pub fn save_back(target: &ContainerTarget, id: &str) {
    if !matches!(iso_engine(id).and_then(|e| e.sign_in), Some(SignIn::Files { .. })) || account(id) != Account::Subscription {
        return;
    }
    if let Some(credential) = harvest(target, id, "") {
        let _ = save_sign_in(id, &credential);
    }
}

/// The token a sign-in printed (`sk-ant-oat01-…`).
#[must_use]
pub fn find_token(screen: &str, prefix: &str) -> Option<String> {
    let start = screen.find(prefix)?;
    let token: String = screen[start..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
    (token.len() > prefix.len() + 20).then_some(token)
}

/// The sign-in page a sign-in printed (the last one: a screen may repeat it).
#[must_use]
pub fn find_url(screen: &str) -> Option<String> {
    let idx = screen.rfind("https://")?;
    let url: String = screen[idx..].chars().take_while(|c| !c.is_whitespace() && !c.is_control()).collect();
    let url = url.trim_end_matches(['"', '\'', ')', '.', ',']);
    (url.len() > "https://".len() + 3).then(|| url.to_owned())
}

/// Whether the sign-in waits for a code pasted from the browser.
#[must_use]
pub fn wants_code(screen: &str) -> bool {
    let lower = screen.to_ascii_lowercase();
    ["paste code", "paste the code", "authorization code", "enter code", "enter the code"].iter().any(|p| lower.contains(p))
}

// The Keychain line `security -i` reads is cut at 4 KB, and sign-in files
// are bigger: long values go in parts.
const PART: usize = 3000;

fn long_get(account: &str) -> Option<String> {
    let head = agent_backends::keychain::get(account)?;
    let Some(parts) = head.strip_prefix("parts:").and_then(|n| n.parse::<usize>().ok()) else { return Some(head) };
    (0..parts).map(|i| agent_backends::keychain::get(&format!("{account}#{i}"))).collect()
}

fn long_set(account: &str, value: &str) -> Result<(), String> {
    long_delete(account);
    if value.len() <= PART {
        return agent_backends::keychain::set(account, value);
    }
    let parts: Vec<&str> = value.as_bytes().chunks(PART).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    for (i, part) in parts.iter().enumerate() {
        agent_backends::keychain::set(&format!("{account}#{i}"), part)?;
    }
    agent_backends::keychain::set(account, &format!("parts:{}", parts.len()))
}

fn long_delete(account: &str) {
    if let Some(parts) = agent_backends::keychain::get(account).and_then(|h| h.strip_prefix("parts:").and_then(|n| n.parse::<usize>().ok())) {
        for i in 0..parts {
            agent_backends::keychain::delete(&format!("{account}#{i}"));
        }
    }
    agent_backends::keychain::delete(account);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_printed_token_is_found_whole() {
        let screen = "Your OAuth token (valid for 1 year):\n\nsk-ant-oat01-AbC_def-1234567890abcdefghijklmnop\n\nStore this token securely.";
        assert_eq!(find_token(screen, "sk-ant-oat").as_deref(), Some("sk-ant-oat01-AbC_def-1234567890abcdefghijklmnop"));
        assert_eq!(find_token("sk-ant-oat01-", "sk-ant-oat"), None, "a cut-off token isn't one");
    }

    #[test]
    fn the_sign_in_page_and_a_code_prompt_are_seen() {
        let screen = "Browser didn't open? Use the url below to sign in\n\nhttps://claude.ai/oauth/authorize?code=true&state=x\n\nPaste code here if prompted >";
        assert_eq!(find_url(screen).as_deref(), Some("https://claude.ai/oauth/authorize?code=true&state=x"));
        assert!(wants_code(screen));
        assert!(!wants_code("Welcome to the Antigravity CLI"));
    }

    #[test]
    fn every_engine_with_a_sign_in_says_how() {
        for engine in ISO_ENGINES {
            assert_eq!(engine.sign_in.is_some(), engine.sign_in_args.is_some(), "{}", engine.id);
            assert!(!engine.hosts.is_empty(), "{}", engine.id);
        }
    }
}
