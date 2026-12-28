//! The side chat (`/btw`): questions about the conversation
//! asked aside, over several turns, while the main engine keeps working.
//! It doesn't join the conversation unless merged in (Merge into Chat):
//! each turn goes to Claude Code in print
//! mode with the conversation so far and the side chat's earlier turns,
//! with read-only tools only, in the chat's folder. The chat's engine
//! doesn't matter, so every engine has it.

use korupsi_plugin_sdk::view::*;

/// One question and its answer (None while it's asked).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Turn {
    pub question: String,
    pub answer: Option<String>,
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SideChat {
    pub open: bool,
    pub turns: Vec<Turn>,
}

/// The tools a side turn may use: reading and searching, nothing that
/// changes the folder or runs commands.
pub const TOOLS: &str = "Read,Grep,Glob";

impl SideChat {
    pub fn busy(&self) -> bool {
        self.turns.last().is_some_and(|t| t.answer.is_none())
    }

    /// Starts a turn; false while the last one is still asked.
    pub fn ask(&mut self, question: &str) -> bool {
        let question = question.trim();
        if question.is_empty() || self.busy() {
            return false;
        }
        self.open = true;
        self.turns.push(Turn { question: question.to_owned(), ..Default::default() });
        true
    }

    /// The answer to the turn being asked (ignored once it was cleared).
    pub fn answered(&mut self, asked: usize, answer: Result<String, String>) {
        let Some(turn) = self.turns.get_mut(asked).filter(|t| t.answer.is_none()) else { return };
        match answer {
            Ok(text) => turn.answer = Some(text),
            Err(e) => {
                turn.failed = true;
                turn.answer = Some(e);
            }
        }
    }

    /// The last answer that didn't fail.
    pub fn last_answer(&self) -> Option<&str> {
        self.turns.iter().rev().find(|t| !t.failed).and_then(|t| t.answer.as_deref())
    }

    /// The side chat as text: the start of a new conversation (Promote).
    pub fn transcript(&self) -> String {
        self.turns
            .iter()
            .filter(|t| !t.failed)
            .filter_map(|t| Some(format!("Q: {}\n\nA: {}", t.question, t.answer.as_deref()?)))
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// What the newest turn sends: the conversation, the earlier side
    /// turns, then the question.
    pub fn prompt(&self, conversation: &str) -> String {
        let Some((last, earlier)) = self.turns.split_last() else { return String::new() };
        let mut out = String::from(
            "You answer side questions about a conversation between a developer and an AI coding agent. \
             You are not that agent: don't continue its task, don't change any file, and don't run commands. \
             You may read and search the files in this folder to answer. Answer briefly and directly.\n\n",
        );
        out.push_str("<conversation>\n");
        out.push_str(if conversation.trim().is_empty() { "(nothing yet)" } else { conversation.trim() });
        out.push_str("\n</conversation>\n\n");
        let earlier: Vec<String> = earlier
            .iter()
            .filter(|t| !t.failed)
            .filter_map(|t| Some(format!("Q: {}\nA: {}", t.question, t.answer.as_deref()?)))
            .collect();
        if !earlier.is_empty() {
            out.push_str("<side_chat_so_far>\n");
            out.push_str(&earlier.join("\n\n"));
            out.push_str("\n</side_chat_so_far>\n\n");
        }
        out.push_str("Question: ");
        out.push_str(&last.question);
        out
    }
}

/// The side chat pane, above the composer.
pub fn view(side: &SideChat) -> Node {
    let busy = side.busy();
    let head = hstack([
        label("Side chat", "bubble.left.and.bubble.right").font("caption").foreground("secondary"),
        text("Doesn't join the conversation · read-only").font("caption").foreground("tertiary"),
        spacer(),
        button("Insert into Chat", "side_insert").icon("text.insert").borderless().font("caption").disabled(side.last_answer().is_none()).help("Quote the last answer in the message box"),
        button("Merge into Chat", "side_merge").icon("arrow.triangle.merge").borderless().font("caption").disabled(side.transcript().is_empty()).help("The whole side chat goes to the agent with your next message"),
        button("Promote to Chat", "side_promote").icon("arrow.up.forward.square").borderless().font("caption").disabled(side.transcript().is_empty()).help("Start a new conversation from this side chat"),
        button("Clear", "side_clear").icon("trash").icon_only().borderless().disabled(side.turns.is_empty()).help("Clear the side chat"),
        button("Close", "side_close").icon("xmark").icon_only().borderless().help("Close the side chat (⌘;)"),
    ])
    .spacing(6.0);
    let mut turns = Vec::new();
    for t in &side.turns {
        turns.push(text(&t.question).font("headline").selectable());
        match (&t.answer, t.failed) {
            (None, _) => turns.push(activity("Looking…")),
            (Some(e), true) => turns.push(text(e).font("caption").foreground("red").selectable()),
            (Some(a), false) => turns.push(markdown(a)),
        }
    }
    let mut rows = vec![head];
    if !turns.is_empty() {
        rows.push(scroll([vstack(turns).spacing(6.0).align("leading")]).height(220.0).id("side-turns"));
    }
    rows.push(
        hstack([
            text_field("side_input", if busy { "Answering…" } else { "Ask aside about this chat or the code…" }).on_submit("side_send").disabled(busy),
            button("Ask", "side_send").prominent().disabled(busy),
        ])
        .spacing(6.0),
    );
    vstack(rows).spacing(6.0).padding(8.0).background("fill").corner_radius(8.0).id("side-chat")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_follow_each_other_and_carry_what_was_said() {
        let mut side = SideChat::default();
        assert!(side.ask("what does parse do?"));
        assert!(side.open && side.busy());
        assert!(!side.ask("and lex?"), "one at a time");
        side.answered(0, Ok("It reads tokens.".into()));
        assert!(side.ask("and lex?"));
        let p = side.prompt("User: fix the parser\n\nAssistant: on it");
        assert!(p.contains("<conversation>\nUser: fix the parser"));
        assert!(p.contains("Q: what does parse do?\nA: It reads tokens."));
        assert!(p.ends_with("Question: and lex?"));
        side.answered(1, Err("Claude took too long.".into()));
        assert_eq!(side.last_answer(), Some("It reads tokens."));
        assert_eq!(side.transcript(), "Q: what does parse do?\n\nA: It reads tokens.");
    }

    #[test]
    fn a_cleared_side_chat_ignores_a_late_answer() {
        let mut side = SideChat::default();
        side.ask("q");
        side.turns.clear();
        side.answered(0, Ok("late".into()));
        assert!(side.turns.is_empty());
    }
}
