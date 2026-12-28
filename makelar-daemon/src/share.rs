//! Clean `/share` transcript exporter (Markdown & standalone HTML) with
//! automatic secret redaction from `korupsi-vault` + common token patterns,
//! plus optional GitHub Gist upload.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use korupsi_vault::Vault;
use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareMessage {
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareFormat {
    Markdown,
    Html,
}

fn secret_regexes() -> &'static [Regex] {
    static PATS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATS.get_or_init(|| {
        [
            // OpenAI / Anthropic / DeepSeek / OpenRouter style keys
            r"sk-(?:ant-|proj-|or-v1-)?[A-Za-z0-9_\-]{16,}",
            // GitHub PATs
            r"gh[pousr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            // Google API keys
            r"AIza[0-9A-Za-z\-_]{30,}",
            // Slack tokens
            r"xox[baprs]-[0-9A-Za-z\-]{12,}",
            // AWS Access Key IDs
            r"AKIA[0-9A-Z]{16}",
            // Bearer authorization headers
            r"(?i)Bearer\s+[A-Za-z0-9\-._~+/]+=*",
            // PEM private key blocks
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
        ]
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect()
    })
}

/// Scrubs both `korupsi-vault` stored secrets and common credential patterns.
pub fn redact_secrets(input: &str, vault: Option<&Vault>) -> String {
    let mut out = match vault {
        Some(v) => v.scrub(input),
        None => input.to_string(),
    };
    for re in secret_regexes() {
        out = re.replace_all(&out, "[REDACTED]").into_owned();
    }
    out
}

pub fn render_markdown(title: &str, messages: &[ShareMessage], vault: Option<&Vault>) -> String {
    let mut out = format!("# {}\n\n_Exported safely via Makelar `/share` (secrets auto-redacted)._\n\n", redact_secrets(title, vault));
    for m in messages {
        let heading = match m.role.as_str() {
            "user" => "## User",
            "assistant" => "## Assistant",
            other => other,
        };
        out.push_str(heading);
        out.push_str("\n\n");
        out.push_str(&redact_secrets(&m.text, vault));
        out.push_str("\n\n---\n\n");
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn render_html(title: &str, messages: &[ShareMessage], vault: Option<&Vault>) -> String {
    let clean_title = html_escape(&redact_secrets(title, vault));
    let mut body = String::new();
    for m in messages {
        let cls = if m.role == "user" { "msg user" } else { "msg assistant" };
        let clean_text = html_escape(&redact_secrets(&m.text, vault));
        body.push_str(&format!(
            "<section class=\"{cls}\"><div class=\"role\">{}</div><pre>{clean_text}</pre></section>\n",
            html_escape(&m.role)
        ));
    }
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'">
<title>{clean_title}</title>
<style>
body{{margin:0 auto;max-width:860px;padding:28px 20px;font:14px/1.6 -apple-system,system-ui,sans-serif;background:#0d1117;color:#e6edf3}}
h1{{font-size:20px;margin:0 0 6px}}
.meta{{color:#8b949e;font-size:12px;margin-bottom:20px}}
.msg{{background:#161b22;border:1px solid #30363d;border-radius:10px;padding:14px 16px;margin-bottom:12px}}
.msg.user{{border-left:3px solid #58a6ff}}
.msg.assistant{{border-left:3px solid #3fb950}}
.role{{font-size:11px;text-transform:uppercase;letter-spacing:.06em;color:#8b949e;margin-bottom:6px;font-weight:700}}
pre{{margin:0;white-space:pre-wrap;word-break:break-word;font-family:inherit}}
</style></head>
<body><h1>{clean_title}</h1><div class="meta">Exported safely via Makelar /share · Secrets auto-redacted</div>{body}</body></html>"#
    )
}

/// Writes a redacted share file into `<out_dir>/<slug>.(md|html)`.
pub fn write_share_file(
    out_dir: &Path,
    title: &str,
    messages: &[ShareMessage],
    format: ShareFormat,
    vault: Option<&Vault>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("create share dir: {e}"))?;
    let slug: String = title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .take(40)
        .collect();
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "session" } else { slug };
    let ext = match format {
        ShareFormat::Markdown => "md",
        ShareFormat::Html => "html",
    };
    let path = out_dir.join(format!("{slug}-{}.{ext}", crate::protocol::now_secs()));
    let content = match format {
        ShareFormat::Markdown => render_markdown(title, messages, vault),
        ShareFormat::Html => render_html(title, messages, vault),
    };
    fs::write(&path, content).map_err(|e| format!("write share file: {e}"))?;
    Ok(path)
}

/// Uploads an already-redacted share file as a secret GitHub Gist via `gh`.
pub fn upload_secret_gist(file: &Path, description: &str) -> Result<String, String> {
    let out = Command::new("gh")
        .args(["gist", "create", "--desc", description])
        .arg(file)
        .output()
        .map_err(|e| format!("failed to run `gh`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`gh gist create` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_redacts_vault_secrets_and_token_patterns() {
        let dir = std::env::temp_dir().join(format!("makelar-share-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let vault = Vault::open_local(&dir, "test-share");
        vault.set("MY_DB_PASS", "super-secret-prod-password-999").expect("set vault");

        let msgs = vec![
            ShareMessage {
                role: "user".into(),
                text: "Use pass super-secret-prod-password-999 and sk-ant-abcdefghijklmnopqrstuvwx".into(),
            },
            ShareMessage {
                role: "assistant".into(),
                text: "Also saw ghp_1234567890abcdefghij123456 and Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc".into(),
            },
        ];

        let md = render_markdown("Debug Session", &msgs, Some(&vault));
        assert!(!md.contains("super-secret-prod-password-999"));
        assert!(!md.contains("sk-ant-abcdefghijklmnopqrstuvwx"));
        assert!(!md.contains("ghp_1234567890abcdefghij123456"));
        assert!(!md.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(md.contains("[REDACTED]"));

        let html_path = write_share_file(&dir.join("shares"), "Debug Session", &msgs, ShareFormat::Html, Some(&vault)).expect("write html");
        let html = fs::read_to_string(&html_path).expect("read html");
        assert!(html.contains("<!doctype html>"));
        assert!(!html.contains("super-secret-prod-password-999"));
        assert!(html.contains("[REDACTED]"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn guest_session_expires_after_24h_and_queues_messages_for_approval() {
        let mut g = GuestSession::new("s1", "tok-1", 1_000);
        assert!(!g.is_expired(1_000 + 3600));
        assert!(g.is_expired(1_000 + GUEST_TTL_SECS + 1));
        let mid = g.enqueue_message("Alex", "Can we add a test?");
        assert_eq!(g.pending.len(), 1);
        let approved = g.approve_message(&mid).expect("approved");
        assert_eq!(approved.author, "Alex");
        assert!(g.pending.is_empty());
    }
}

/// 24-hour TTL for live guest links.
pub const GUEST_TTL_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct GuestMessage {
    pub id: String,
    pub author: String,
    pub text: String,
}

/// Live read-only guest session with an approval queue for guest messages.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GuestSession {
    pub session_id: String,
    pub token: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub pending: Vec<GuestMessage>,
    next_msg: u64,
    /// The conversation's transcript (a Claude Code `.jsonl`) the page
    /// shows, and its title.
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub title: String,
    /// Pending messages the chat was already told about.
    #[serde(default)]
    pub announced: Vec<String>,
}

impl GuestSession {
    pub fn new(session_id: impl Into<String>, token: impl Into<String>, now_secs: u64) -> Self {
        Self {
            session_id: session_id.into(),
            token: token.into(),
            created_at: now_secs,
            expires_at: now_secs + GUEST_TTL_SECS,
            pending: Vec::new(),
            next_msg: 1,
            transcript: String::new(),
            title: String::new(),
            announced: Vec::new(),
        }
    }

    pub fn is_expired(&self, now_secs: u64) -> bool {
        now_secs > self.expires_at
    }

    pub fn enqueue_message(&mut self, author: impl Into<String>, text: impl Into<String>) -> String {
        let id = format!("guest-{}", self.next_msg);
        self.next_msg += 1;
        self.pending.push(GuestMessage { id: id.clone(), author: author.into(), text: text.into() });
        id
    }

    pub fn approve_message(&mut self, id: &str) -> Option<GuestMessage> {
        let pos = self.pending.iter().position(|m| m.id == id)?;
        Some(self.pending.remove(pos))
    }

    pub fn reject_message(&mut self, id: &str) -> bool {
        let before = self.pending.len();
        self.pending.retain(|m| m.id != id);
        self.pending.len() != before
    }
}

/// Guest messages waiting, at most (a flood waits for the host's answer).
pub const GUEST_PENDING_MAX: usize = 20;
/// The longest guest message.
pub const GUEST_MESSAGE_MAX: usize = 2000;

fn guests_file(daemon_dir: &Path) -> PathBuf {
    daemon_dir.join("guests.json")
}

/// The live guest links (expired ones dropped).
pub fn load_guests(daemon_dir: &Path, now_secs: u64) -> Vec<GuestSession> {
    let list: Vec<GuestSession> = fs::read(guests_file(daemon_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    list.into_iter().filter(|g| !g.is_expired(now_secs)).collect()
}

pub fn save_guests(daemon_dir: &Path, list: &[GuestSession]) -> Result<(), String> {
    fs::create_dir_all(daemon_dir).map_err(|e| e.to_string())?;
    let path = guests_file(daemon_dir);
    fs::write(&path, serde_json::to_vec_pretty(list).unwrap_or_default()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Changes the guest links under one read-modify-write.
pub fn update_guests<T>(daemon_dir: &Path, now_secs: u64, f: impl FnOnce(&mut Vec<GuestSession>) -> T) -> Result<T, String> {
    let mut list = load_guests(daemon_dir, now_secs);
    let out = f(&mut list);
    save_guests(daemon_dir, &list)?;
    Ok(out)
}

/// A new guest link to conversation `session_id` (its transcript at
/// `transcript`), replacing an earlier one to it.
pub fn create_guest(daemon_dir: &Path, session_id: &str, transcript: &str, title: &str, now_secs: u64) -> Result<GuestSession, String> {
    let mut g = GuestSession::new(session_id, crate::protocol::generate_token()?, now_secs);
    g.transcript = transcript.to_owned();
    g.title = title.to_owned();
    let made = g.clone();
    update_guests(daemon_dir, now_secs, |list| {
        list.retain(|x| x.session_id != session_id);
        list.push(g);
    })?;
    Ok(made)
}

/// The guest link with `token` (constant-time compare), if live.
pub fn guest_by_token(daemon_dir: &Path, token: &str, now_secs: u64) -> Option<GuestSession> {
    load_guests(daemon_dir, now_secs).into_iter().find(|g| crate::protocol::verify_token(&g.token, token))
}

/// A Claude Code transcript's messages as a guest sees them: what the user
/// asked and what the agent answered (tool calls and thinking left out),
/// with secrets redacted.
pub fn transcript_messages(path: &Path) -> Vec<ShareMessage> {
    let Ok(text) = fs::read_to_string(path) else { return Vec::new() };
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| {
            let role = v["type"].as_str().filter(|t| matches!(*t, "user" | "assistant"))?;
            let content = &v["message"]["content"];
            let body = match content.as_str() {
                Some(s) => s.to_owned(),
                None => content.as_array()?.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
            };
            let body = body.trim();
            // Tool results come as "user" lines without text; meta lines too.
            (!body.is_empty() && v["isMeta"] != true).then(|| ShareMessage { role: role.to_owned(), text: redact_secrets(body, None) })
        })
        .collect()
}

#[cfg(test)]
mod guest_tests {
    use super::*;

    #[test]
    fn guest_links_live_for_a_day_and_read_the_transcript() {
        let dir = std::env::temp_dir().join(format!("makelar_guests_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let t = dir.join("s1.jsonl");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &t,
            [
                r#"{"type":"user","message":{"content":"Fix the login, key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hm"},{"type":"text","text":"Done."}]}}"#,
                r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        let g = create_guest(&dir, "s1", &t.to_string_lossy(), "Login", 1_000).unwrap();
        assert_eq!(guest_by_token(&dir, &g.token, 2_000).map(|g| g.title), Some("Login".into()));
        assert!(guest_by_token(&dir, "nope", 2_000).is_none());
        assert!(guest_by_token(&dir, &g.token, 1_000 + GUEST_TTL_SECS + 1).is_none(), "a day later it's gone");
        let again = create_guest(&dir, "s1", &t.to_string_lossy(), "Login", 1_500).unwrap();
        assert_eq!(load_guests(&dir, 2_000).len(), 1, "one link per chat");
        assert_ne!(again.token, g.token);
        let msgs = transcript_messages(&t);
        assert_eq!(msgs.len(), 2);
        assert!(!msgs[0].text.contains("sk-ant-api03"), "{}", msgs[0].text);
        assert_eq!(msgs[1].text, "Done.");
        fs::remove_dir_all(&dir).unwrap();
    }
}
