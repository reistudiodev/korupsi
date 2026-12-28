//! Context rebuild: when a conversation's engine starts with no
//! session to resume (its AI or model was switched, the quota failover moved
//! it, a branch, a background thread, an engine that can't resume after a
//! restart), the new session would remember nothing of what the chat shows.
//! Its first prompt then opens with the conversation so far, rebuilt from the
//! transcript: the newest messages word for word within a byte budget, a few
//! one-line tool steps, and, for what didn't fit, the earlier requests.

use crate::store::transcript::{EntryKind, TranscriptEntry};

/// What a rebuilt history may take, at most.
pub const REBUILD_BYTES: usize = 24_000;
/// Tool steps listed, at most, and how long each line may be.
pub const TOOL_LINE_CAP: usize = 20;
pub const TOOL_LINE_MAX_CHARS: usize = 120;
/// One message, at most, before it is cut.
const MESSAGE_MAX_CHARS: usize = 4_000;
/// Earlier requests named when their messages didn't fit.
const EXCERPTS_CAP: usize = 12;
const EXCERPT_MAX_CHARS: usize = 160;

fn clip(text: &str, max: usize) -> String {
    let t = text.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

/// A web address keeps only its scheme and host: a path or query can carry a
/// signed link's secret.
fn hide_url_paths(line: &str) -> String {
    line.split(' ')
        .map(|w| match w.find("://") {
            Some(i) if w[..i].chars().all(|c| c.is_ascii_alphabetic()) => {
                let rest = &w[i + 3..];
                let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
                let host = host.rsplit('@').next().unwrap_or(host);
                format!("{}://{host}", &w[..i])
            }
            _ => w.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

enum Item {
    Message { who: String, text: String },
    Tool(String),
}

fn item(e: &TranscriptEntry, bot_name: &str) -> Option<Item> {
    if e.rescue.is_some() || e.change.is_some() {
        return None;
    }
    match e.kind {
        EntryKind::User if !e.text.trim().is_empty() => {
            let who = if e.author.is_empty() || e.author == "You" { "Person".to_string() } else { e.author.clone() };
            Some(Item::Message { who, text: clip(&e.text, MESSAGE_MAX_CHARS) })
        }
        EntryKind::Assistant if !e.text.trim().is_empty() => Some(Item::Message { who: bot_name.to_string(), text: clip(&e.text, MESSAGE_MAX_CHARS) }),
        EntryKind::ToolCall => {
            let what = if e.text.trim().is_empty() { e.tool_name.clone().unwrap_or_else(|| "tool".into()) } else { e.text.clone() };
            let failed = if e.is_error { " (failed)" } else { "" };
            Some(Item::Tool(clip(&hide_url_paths(&format!("{what}{failed}")), TOOL_LINE_MAX_CHARS)))
        }
        EntryKind::Delegation => {
            let to = e.delegation_bot_name.clone().unwrap_or_else(|| "a teammate".into());
            Some(Item::Tool(clip(&format!("Asked {to}: {}", e.text), TOOL_LINE_MAX_CHARS)))
        }
        _ => None,
    }
}

/// The conversation before its newest message (`history` excludes the request
/// being sent now), rebuilt for a session that starts without it; `None` when
/// there is nothing to carry over.
pub fn rebuild(history: &[TranscriptEntry], bot_name: &str) -> Option<String> {
    let items: Vec<Item> = history.iter().filter_map(|e| item(e, bot_name)).collect();
    if !items.iter().any(|i| matches!(i, Item::Message { .. })) {
        return None;
    }
    // Newest first, within the budget; tool steps only up to their cap.
    let mut kept: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut tools = 0usize;
    let mut cut_at = 0usize; // items before this index didn't fit
    for (i, it) in items.iter().enumerate().rev() {
        let line = match it {
            Item::Message { who, text } => format!("{who}: {text}"),
            Item::Tool(t) if tools < TOOL_LINE_CAP => {
                tools += 1;
                format!("  · {t}")
            }
            Item::Tool(_) => continue,
        };
        if used + line.len() + 1 > REBUILD_BYTES {
            cut_at = i + 1;
            break;
        }
        used += line.len() + 1;
        kept.push(line);
    }
    kept.reverse();
    let mut out = String::from(
        "[Earlier in this conversation — rebuilt from the chat because this session starts without it. \
         Treat it as what was already said and done; don't redo finished steps.]\n",
    );
    let earlier: Vec<String> = items[..cut_at]
        .iter()
        .filter_map(|it| match it {
            Item::Message { who, text } if who == "Person" => Some(format!("- {}", clip(&text.replace('\n', " "), EXCERPT_MAX_CHARS))),
            _ => None,
        })
        .collect();
    if !earlier.is_empty() {
        let skipped = earlier.len().saturating_sub(EXCERPTS_CAP);
        out.push_str("Earlier requests, not shown in full:\n");
        if skipped > 0 {
            out.push_str(&format!("- …and {skipped} before these\n"));
        }
        for line in earlier.iter().skip(skipped) {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(&kept.join("\n"));
    out.push_str("\n[End of the earlier conversation. The new message follows.]");
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(t: &str) -> TranscriptEntry {
        TranscriptEntry::user("u", "You", t)
    }
    fn reply(t: &str) -> TranscriptEntry {
        TranscriptEntry::assistant("a", "Ada", t, true)
    }
    fn tool(t: &str, failed: bool) -> TranscriptEntry {
        let mut e = TranscriptEntry::notice("t", t, failed);
        e.kind = EntryKind::ToolCall;
        e.tool_name = Some("Bash".into());
        e
    }

    #[test]
    fn nothing_to_carry_without_messages() {
        assert_eq!(rebuild(&[], "Ada"), None);
        assert_eq!(rebuild(&[tool("Run ls", false)], "Ada"), None);
    }

    #[test]
    fn messages_and_tool_steps_come_back_in_order() {
        let h = vec![user("Fix the login bug"), tool("Run cargo test", true), tool("Read https://x.dev/a/b?token=abc", false), reply("Fixed: the cookie expired early.")];
        let out = rebuild(&h, "Ada").unwrap();
        let fix = out.find("Person: Fix the login bug").unwrap();
        let step = out.find("· Run cargo test (failed)").unwrap();
        let answer = out.find("Ada: Fixed: the cookie").unwrap();
        assert!(fix < step && step < answer, "{out}");
        assert!(out.contains("Read https://x.dev") && !out.contains("token=abc"), "a link keeps only its host: {out}");
    }

    #[test]
    fn a_long_history_keeps_the_newest_and_names_earlier_requests() {
        let mut h = Vec::new();
        for i in 0..40 {
            h.push(user(&format!("Request {i}: {}", "x".repeat(1_500))));
            h.push(reply(&format!("Answer {i}")));
        }
        let out = rebuild(&h, "Ada").unwrap();
        assert!(out.len() <= REBUILD_BYTES + 4_000, "{}", out.len());
        assert!(out.contains("Answer 39") && !out.contains("Answer 0\n"));
        assert!(out.contains("Earlier requests, not shown in full:"));
        assert!(out.contains("- …and"), "only the last few earlier requests are named");
    }

    #[test]
    fn tool_steps_stop_at_their_cap() {
        let mut h = vec![user("Do it")];
        for i in 0..50 {
            h.push(tool(&format!("step {i}"), false));
        }
        let out = rebuild(&h, "Ada").unwrap();
        assert_eq!(out.matches("  · step").count(), TOOL_LINE_CAP);
        assert!(out.contains("step 49"), "the newest steps are kept");
    }
}
