//! Setup suggestions: a new bot's
//! empty chat offers a few jobs it could do; picking one runs `/setup` with
//! it. The fast helper model writes them for this bot (its name, title,
//! department, and what the person's other bots do, never their names);
//! renaming the bot writes them again. Without the helper, or when its
//! answer doesn't pass the checks, fixed ones fitting its department show.

use std::sync::Arc;

use serde_json::Value;

use super::helper_tools::fast_model;
use super::{lock, Harness};

const OPTION_MAX_CHARS: usize = 80;
const MAX_OPTIONS: usize = 5;
const MIN_OPTIONS: usize = 3;

const SYSTEM: &str = "You suggest what a newly created AI assistant could help its person with. Reply with a JSON array of 5 short \
options only, no prose: each an imperative job of at most 9 words that fits the assistant's name, title and department and doesn't \
repeat what the person's other assistants already do. No names of people or companies, no links, no numbers, no health details.";

/// Jobs that fit a department or title, when nothing personal can be written.
pub fn fixed_suggestions(title: &str, department: &str) -> Vec<String> {
    let t = format!("{title} {department}").to_lowercase();
    let pick: &[&str] = if ["research", "analyst", "insight"].iter().any(|k| t.contains(k)) {
        &["Research a topic and summarize what matters", "Track competitors and report changes", "Check facts and cite the sources", "Turn notes into a clear brief"]
    } else if ["engineer", "dev", "code", "software", "qa"].iter().any(|k| t.contains(k)) {
        &["Review my pull requests", "Fix failing tests in my project", "Explain how a part of the code works", "Write docs for a module"]
    } else if ["market", "content", "social", "writer", "editor"].iter().any(|k| t.contains(k)) {
        &["Draft posts for this week", "Edit my drafts for clarity", "Plan a content calendar", "Write a newsletter from my notes"]
    } else if ["sales", "growth", "account"].iter().any(|k| t.contains(k)) {
        &["Draft follow-up emails to leads", "Prepare notes before a sales call", "Summarize where each deal stands", "Research a prospect's company"]
    } else if ["support", "customer", "success", "help"].iter().any(|k| t.contains(k)) {
        &["Draft replies to support questions", "Sort incoming issues by urgency", "Keep an FAQ up to date", "Summarize common complaints weekly"]
    } else if ["ops", "operation", "admin", "finance", "assistant", "chief"].iter().any(|k| t.contains(k)) {
        &["Plan my week and keep a to-do list", "Draft emails I need to send", "Prepare an agenda for my meetings", "Keep my project notes organized"]
    } else if ["design", "ux", "ui", "brand"].iter().any(|k| t.contains(k)) {
        &["Review a design and suggest improvements", "Write UX copy for a screen", "Collect references for a new idea", "Turn feedback into design tasks"]
    } else {
        &["Research a topic and summarize it", "Draft emails and documents", "Plan my week and keep a to-do list", "Keep an eye on a project folder"]
    };
    pick.iter().map(|s| (*s).to_string()).collect()
}

/// The last JSON array of strings in a reply (fences and prose ignored), kept
/// to options that pass every check: one line, short, no links, emails or
/// digits. `None` (the fixed ones stay) when fewer than three pass.
pub fn clean_options(reply: &str) -> Option<Vec<String>> {
    let end = reply.rfind(']')?;
    let start = reply[..end].rfind('[')?;
    let arr: Vec<Value> = serde_json::from_str(&reply[start..=end]).ok()?;
    let mut out: Vec<String> = Vec::new();
    for v in arr {
        let Some(s) = v.as_str().map(|s| s.trim().trim_end_matches('.').to_string()) else { continue };
        let lower = s.to_lowercase();
        let ok = !s.is_empty()
            && s.chars().count() <= OPTION_MAX_CHARS
            && !s.contains('\n')
            && !s.chars().any(|c| c.is_ascii_digit())
            && !lower.contains("http")
            && !lower.contains("www.")
            && !s.contains('@')
            && !out.iter().any(|o| o.eq_ignore_ascii_case(&s));
        if ok {
            out.push(s);
        }
    }
    (out.len() >= MIN_OPTIONS).then(|| out.into_iter().take(MAX_OPTIONS).collect())
}

fn prompt(name: &str, title: &str, department: &str, others: &[String]) -> String {
    let others = if others.is_empty() { "none yet".to_string() } else { others.join("; ") };
    format!("Assistant name: {name}\nTitle: {title}\nDepartment: {department}\nWhat the person's other assistants do: {others}")
}

impl Harness {
    /// Writes setup suggestions for `bot_id` in the background when its chat
    /// is still empty and none were written for its current name.
    pub(crate) fn maybe_suggest_setup(self: &Arc<Self>, bot_id: &str) {
        let Some((base, key, model)) = fast_model() else { return };
        let job = {
            let mut s = lock(&self.state);
            let Some(bot) = s.bot(bot_id).cloned() else { return };
            let empty = s.live.get(bot_id).is_none_or(|l| l.transcript.is_empty());
            let done = s.setup_suggestions.get(bot_id).is_some_and(|(name, _)| *name == bot.name);
            if !empty || done || !s.setup_suggesting.insert(bot_id.to_string()) {
                return;
            }
            let others: Vec<String> = s
                .bots
                .iter()
                .filter(|b| b.id != bot.id && !b.archived && !b.title.trim().is_empty())
                .map(|b| b.title.clone())
                .take(12)
                .collect();
            (bot.name.clone(), prompt(&bot.name, &bot.title, &bot.department, &others))
        };
        let (name, user) = job;
        let (h, bot_id) = (Arc::clone(self), bot_id.to_string());
        std::thread::spawn(move || {
            let reply = agent_runtime::openai_compat::complete(base, Some(&key), model, SYSTEM, &user, 200, 6_000).ok();
            let mut s = lock(&h.state);
            s.setup_suggesting.remove(&bot_id);
            if let Some(options) = reply.as_deref().and_then(clean_options) {
                s.setup_suggestions.insert(bot_id, (name, options));
                drop(s);
                h.render_now();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_options_that_pass_the_checks_are_kept() {
        let reply = "Sure! Here you go:\n```json\n[\"Draft replies to support tickets.\", \"Call 555-0100 daily\", \"Visit https://x.dev\", \"Sort issues by urgency\", \"Write an FAQ\", \"sort issues by urgency\"]\n```";
        assert_eq!(clean_options(reply).unwrap(), ["Draft replies to support tickets", "Sort issues by urgency", "Write an FAQ"]);
        assert_eq!(clean_options("[\"One\", \"Two\"]"), None, "fewer than three: the fixed ones stay");
        assert_eq!(clean_options("no list here"), None);
    }

    #[test]
    fn fixed_ones_fit_the_department() {
        assert!(fixed_suggestions("", "Engineering")[0].contains("pull requests"));
        assert!(fixed_suggestions("Fact checker", "Research")[0].starts_with("Research"));
        assert_eq!(fixed_suggestions("", "Misc").len(), 4);
    }
}
