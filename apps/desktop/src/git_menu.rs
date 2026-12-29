//! The Source Control commands, as the macOS app's `GitCommands.all`: the
//! menu bar's Source Control menu, the Source Control view's "⋯" button
//! and the palette ("Git: …") all come from `COMMANDS`, so they always
//! offer the same commands. What each does is in main.rs (`git_command`).

/// One command: its id (what `menu-action("git:<id>")` carries), the
/// submenu it sits in ("" = the top of the menu) and its title.
pub struct GitCommand {
    pub id: &'static str,
    /// Only the tests read it: app.slint writes the menus out by hand.
    #[cfg_attr(not(test), expect(dead_code, reason = "only the tests read the menu name"))]
    pub menu: &'static str,
    pub title: &'static str,
}

const fn c(id: &'static str, menu: &'static str, title: &'static str) -> GitCommand {
    GitCommand { id, menu, title }
}

/// In menu order. Titles ending in "…" ask for something first (a name,
/// a choice or a confirmation).
pub const COMMANDS: &[GitCommand] = &[
    c("pull", "", "Pull"),
    c("push", "", "Push"),
    c("fetch", "", "Fetch"),
    c("checkout", "", "Check Out to…"),
    c("commit", "Commit", "Commit"),
    c("amend", "Commit", "Amend Last Commit"),
    c("undo-commit", "Commit", "Undo Last Commit"),
    c("stage-all", "Changes", "Stage All Changes"),
    c("unstage-all", "Changes", "Unstage All Changes"),
    c("discard-all", "Changes", "Discard All Changes…"),
    c("sync", "Pull, Push", "Sync (Pull, Then Push)"),
    c("pull-rebase", "Pull, Push", "Pull (Rebase)"),
    c("force-push", "Pull, Push", "Push (Force with Lease)…"),
    c("publish", "Pull, Push", "Publish Branch"),
    c("create-branch", "Branch", "Create Branch…"),
    c("create-branch-from", "Branch", "Create Branch From…"),
    c("rename-branch", "Branch", "Rename Branch…"),
    c("delete-branch", "Branch", "Delete Branch…"),
    c("checkout-detached", "Branch", "Check Out Detached…"),
    c("merge", "Branch", "Merge Branch…"),
    c("rebase", "Branch", "Rebase Branch…"),
    c("add-remote", "Remote", "Add Remote…"),
    c("remove-remote", "Remote", "Remove Remote…"),
    c("stash", "Stash", "Stash"),
    c("stash-untracked", "Stash", "Stash (Include Untracked)"),
    c("apply-latest-stash", "Stash", "Apply Latest Stash"),
    c("apply-stash", "Stash", "Apply Stash…"),
    c("pop-latest-stash", "Stash", "Pop Latest Stash"),
    c("pop-stash", "Stash", "Pop Stash…"),
    c("drop-stash", "Stash", "Drop Stash…"),
    c("create-tag", "Tags", "Create Tag…"),
    c("delete-tag", "Tags", "Delete Tag…"),
    c("push-tags", "Tags", "Push Tags"),
    c("output", "", "Show Git Output"),
];

pub fn title(id: &str) -> &'static str {
    COMMANDS.iter().find(|c| c.id == id).map_or("", |c| c.title)
}

/// What a picker lists for a command that needs a choice: branches,
/// stashes, remotes, tags; None for the others.
pub fn picks(id: &str) -> Option<Pick> {
    Some(match id {
        "checkout" | "delete-branch" | "merge" | "rebase" => Pick::Branches,
        "create-branch-from" | "checkout-detached" => Pick::Refs,
        "apply-stash" | "pop-stash" | "drop-stash" => Pick::Stashes,
        "remove-remote" => Pick::Remotes,
        "delete-tag" => Pick::Tags,
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
pub enum Pick {
    Branches,
    /// Branches, then tags.
    Refs,
    Stashes,
    Remotes,
    Tags,
}

/// The commands that talk to a remote (they can take a while).
pub fn is_network(id: &str) -> bool {
    matches!(id, "pull" | "push" | "fetch" | "sync" | "pull-rebase" | "force-push" | "publish" | "push-tags")
}

/// The Git Output log: every command run from the UI and what it said,
/// newest last, at most `LOG_LINES` entries.
pub struct Log {
    entries: std::collections::VecDeque<String>,
}

const LOG_LINES: usize = 500;

impl Log {
    pub const fn new() -> Self {
        Self { entries: std::collections::VecDeque::new() }
    }

    pub fn add(&mut self, title: &str, result: &Result<String, String>) {
        let when = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (h, m, s) = ((when / 3600) % 24, (when / 60) % 60, when % 60);
        let body = match result {
            Ok(text) if text.trim().is_empty() => "done".to_owned(),
            Ok(text) => text.trim().to_owned(),
            Err(e) => format!("failed: {}", e.trim()),
        };
        self.entries.push_back(format!("[{h:02}:{m:02}:{s:02} UTC] {title}\n{body}\n"));
        while self.entries.len() > LOG_LINES {
            self.entries.pop_front();
        }
    }

    pub fn text(&self) -> String {
        if self.entries.is_empty() {
            return "No Git commands have run yet.\n".into();
        }
        self.entries.iter().map(String::as_str).collect::<Vec<_>>().join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_titled() {
        let mut ids: Vec<_> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), COMMANDS.len());
        assert_eq!(title("pull-rebase"), "Pull (Rebase)");
        assert_eq!(title("nope"), "");
        // Every command that picks something says so with "…".
        for c in COMMANDS {
            if picks(c.id).is_some() {
                assert!(c.title.ends_with('…'), "{}", c.id);
            }
        }
    }

    /// The menu bar's Source Control menu (written out in app.slint) has
    /// every command, in its submenu.
    #[test]
    fn the_menu_bar_lists_every_command() {
        let ui = include_str!("../ui/app.slint");
        for c in COMMANDS {
            let item = format!("title: \"{}\"; activated => {{ root.menu-action(\"git:{}\"); }}", c.title, c.id);
            let at = ui.find(&item).unwrap_or_else(|| panic!("{} is not in the menu bar", c.id));
            if !c.menu.is_empty() {
                // The submenu opened last before the item is its own.
                let menu = ui[..at].rfind("Menu {").unwrap();
                assert!(ui[menu..].trim_start_matches("Menu {").trim_start().starts_with(&format!("title: \"{}\";", c.menu)), "{} is not under {}", c.id, c.menu);
            }
        }
    }

    #[test]
    fn the_log_keeps_results_in_order() {
        let mut log = Log::new();
        assert!(log.text().contains("No Git"));
        log.add("Pull", &Ok(String::new()));
        log.add("Push", &Err("rejected".into()));
        let text = log.text();
        assert!(text.find("Pull").unwrap() < text.find("Push").unwrap());
        assert!(text.contains("failed: rejected") && text.contains("done"));
    }
}
