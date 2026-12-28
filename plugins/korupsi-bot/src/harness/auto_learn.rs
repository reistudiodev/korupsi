//! "Learn skills automatically" (Settings): after a turn of a bot's own chat
//! that took many tool steps, the bot looks back at it in a hidden thread of
//! its own and, when there is a procedure worth keeping, writes a skill
//! draft into the review queue (`skill_draft`)
//! skill review does. Nothing is saved as a skill without the person's review.

use std::sync::Arc;

use super::{lock, Harness};
use crate::store::now_secs;
use crate::store::transcript::EntryKind;

/// Tool steps a turn needs before it's looked back at.
pub const MIN_STEPS: usize = 8;
/// A thread is looked back at most once in this long.
pub const COOLDOWN_SECS: u64 = 60 * 60;
/// How much of the request and the reply the review is shown.
const EXCERPT_CHARS: usize = 3_000;

/// The review's instructions: the turn (request, steps, reply), and what to
/// do with it.
pub fn review_prompt(request: &str, steps: &[String], reply: &str) -> String {
    let steps: String = steps.iter().enumerate().map(|(i, s)| format!("{}. {s}\n", i + 1)).collect();
    format!(
        "You are looking back at a task you just finished in another conversation, to decide whether it holds a \
         procedure worth keeping as a skill. This is a background review: the person doesn't see this conversation.\n\n\
         ## The request\n{}\n\n## The steps you took\n{steps}\n## Your final reply\n{}\n\n\
         ## What to do\n\
         1. Call `skills_list` and skip anything an existing skill already covers.\n\
         2. Only if the steps form a repeatable procedure someone would ask for again (not a one-off fix, not facts \
            about this project), call `skill_draft` once with a lowercase hyphenated `name`, a one-line `description` \
            of when to use it, and a `body` of concrete steps from what actually worked. No secrets, tokens or personal data.\n\
         3. Otherwise call nothing.\n\
         End with one line: the draft's name, or `NO SKILL`.",
        excerpt(request),
        excerpt(reply)
    )
}

fn excerpt(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(EXCERPT_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

impl Harness {
    /// The turn that just ended in bot `bot_id`'s own chat: looked back at in
    /// the background when automatic learning is on and it was tool-heavy.
    pub(crate) fn maybe_auto_learn(self: &Arc<Self>, bot_id: &str) {
        let (thread_id, prompt) = {
            let s = lock(&self.state);
            // Drafts are skill authoring: both switches are needed.
            if !s.config.auto_learn_skills || !s.config.skill_authoring || s.paused_reason(bot_id).is_some() {
                return;
            }
            let (Some(bot), Some(live)) = (s.bot(bot_id), s.live.get(bot_id)) else { return };
            if live.run_steps.len() < MIN_STEPS {
                return;
            }
            let last = |kind: EntryKind| live.transcript.iter().rev().find(|e| e.kind == kind && !e.text.trim().is_empty()).map(|e| e.text.clone());
            let (Some(request), Some(reply)) = (last(EntryKind::User), last(EntryKind::Assistant)) else { return };
            (bot.thread_id.clone(), review_prompt(&request, &live.run_steps, &reply))
        };
        if !self.claim_review(&format!("{bot_id}:{thread_id}"), now_secs()) {
            return;
        }
        let h = Arc::clone(self);
        let bot_id = bot_id.to_string();
        std::thread::spawn(move || {
            let _ = h.run_parallel_thread_with(&bot_id, "Skill review", &prompt, None, None, true);
        });
    }

    /// Whether thread `key` may be reviewed at `now` (then it may not again
    /// for [`COOLDOWN_SECS`]).
    fn claim_review(&self, key: &str, now: u64) -> bool {
        let mut last = lock(&self.learn_reviews);
        if last.get(key).is_some_and(|&at| now.saturating_sub(at) < COOLDOWN_SECS) {
            return false;
        }
        last.insert(key.to_string(), now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_review_sees_the_turn_and_is_told_to_draft_only_a_repeatable_procedure() {
        let steps = vec!["Read Cargo.toml".to_string(), "Run cargo test".to_string()];
        let p = review_prompt("Release the crate", &steps, "Released 1.2.0.");
        assert!(p.contains("Release the crate") && p.contains("1. Read Cargo.toml") && p.contains("2. Run cargo test") && p.contains("Released 1.2.0."));
        assert!(p.contains("skill_draft") && p.contains("skills_list") && p.contains("NO SKILL"));
        let long = "x".repeat(EXCERPT_CHARS * 2);
        assert!(review_prompt(&long, &steps, "ok").len() < long.len() + 2_000);
    }
}
