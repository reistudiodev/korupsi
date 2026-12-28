//! The plugin composer's completions (as the macOS app's DeclarativeUI):
//! typing the trigger ("/") first lists the plugin's commands, and "@" at
//! the end lists the workspace's files. ↑↓ pick, Return or Tab inserts,
//! Esc closes. Filtered here, with no round trip to the plugin.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::plugin_view::Row;

/// Files listed for "@" at most (a huge tree stops there).
const MAX_FILES: usize = 20_000;
/// Rows the list shows at most.
const MAX_SHOWN: usize = 50;

/// One row of the list: what it inserts, what it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    /// Replaces the word being typed ("/compact ", "@src/main.rs ").
    pub insert: String,
    pub title: String,
    pub hint: String,
    pub detail: String,
}

/// The shown composer's completions (from its row).
#[derive(Clone, Debug, Default)]
struct Spec {
    id: String,
    trigger: String,
    commands: Vec<(String, String, String)>,
    /// (trigger, name, detail): "#" pull requests, "@thread:…".
    mentions: Vec<(String, String, String)>,
    files: bool,
    ignored: bool,
    expand: Option<(String, String)>,
}

crate::window::window_local! {
    static SPEC: RefCell<Spec> = RefCell::default();
    /// The workspace's files, listed when "@" is typed: (root, with
    /// ignored ones, paths).
    static FILES: RefCell<Option<(PathBuf, bool, Rc<Vec<String>>)>> = const { RefCell::new(None) };
    static SHOWN: RefCell<Vec<Pick>> = const { RefCell::new(Vec::new()) };
}

/// After each render: the composer shown, if any.
pub fn set_composer(row: Option<&Row>) {
    SPEC.with(|s| {
        *s.borrow_mut() = row.map_or_else(Spec::default, |r| Spec {
            id: r.id.clone(),
            trigger: r.trigger.clone(),
            commands: r.commands.clone(),
            mentions: r.mentions.clone(),
            files: r.file_mentions,
            ignored: r.mentions_ignored,
            expand: r.mention_expand.clone(),
        })
    });
}

/// What the list shows for `text` typed in field `id`, kept for `pick`.
pub fn update(id: &str, text: &str, root: &Path) -> Vec<Pick> {
    let picks = SPEC.with(|s| {
        let s = s.borrow();
        if s.id != id {
            return Vec::new();
        }
        let commands = command_matches(text, &s.trigger, &s.commands);
        if !commands.is_empty() {
            return commands;
        }
        let extra = extra_matches(text, &s.mentions);
        if !s.files {
            return extra;
        }
        let Some(query) = mention_query(text) else { return extra };
        // Listed again on each new "@", so new files show up.
        let files = files(root, s.ignored, query.is_empty());
        extra.into_iter().chain(file_matches(query, &files)).take(MAX_SHOWN).collect()
    });
    SHOWN.with(|s| *s.borrow_mut() = picks.clone());
    picks
}

/// Picking the `index`th shown row also asks the plugin to expand it:
/// (composer id, `action:<name>`), for a mention of `mentionExpand`'s trigger.
pub fn expand_action(index: usize) -> Option<(String, String)> {
    let insert = SHOWN.with(|s| s.borrow().get(index).map(|p| p.insert.clone()))?;
    SPEC.with(|s| {
        let s = s.borrow();
        let (trigger, action) = s.expand.as_ref()?;
        let name = insert.trim_end().strip_prefix(trigger.as_str())?;
        s.mentions.iter().any(|m| &m.0 == trigger && m.1 == name).then(|| (s.id.clone(), format!("{action}:{name}")))
    })
}

/// `text` with the word being typed replaced by the `index`th shown pick.
pub fn pick(text: &str, index: usize) -> String {
    let insert = SHOWN.with(|s| s.borrow().get(index).map(|p| p.insert.clone()));
    let Some(insert) = insert else { return text.to_string() };
    clear();
    format!("{}{insert}", &text[..word_start(text)])
}

pub fn clear() {
    SHOWN.with(|s| s.borrow_mut().clear());
}

/// Where the last word starts (after the last space or new line).
fn word_start(text: &str) -> usize {
    text.rfind([' ', '\n']).map_or(0, |i| i + 1)
}

/// Commands for `text`: while the word being typed (the last one, so also
/// mid-sentence) starts with `trigger`; names starting with the query
/// first, then names holding it.
fn command_matches(text: &str, trigger: &str, commands: &[(String, String, String)]) -> Vec<Pick> {
    if trigger.is_empty() {
        return Vec::new();
    }
    let Some(query) = text[word_start(text)..].strip_prefix(trigger) else { return Vec::new() };
    if query.contains(char::is_whitespace) {
        return Vec::new();
    }
    let query = query.to_lowercase();
    let to_pick = |(name, detail, hint): &(String, String, String)| Pick {
        insert: format!("{trigger}{name} "),
        title: format!("{trigger}{name}"),
        hint: hint.clone(),
        detail: detail.clone(),
    };
    let lower = |c: &&(String, String, String)| c.0.to_lowercase();
    let starting = commands.iter().filter(|c| lower(c).starts_with(&query));
    let holding = commands.iter().filter(|c| !lower(c).starts_with(&query) && lower(c).contains(&query));
    starting.chain(holding).map(to_pick).collect()
}

/// The plugin's own mentions for the word being typed: those of its
/// trigger whose name starts with what follows it, then those holding it
/// (in the name or the detail).
fn extra_matches(text: &str, mentions: &[(String, String, String)]) -> Vec<Pick> {
    let word = &text[word_start(text)..];
    let mut by_trigger: Vec<&str> = mentions.iter().map(|m| m.0.as_str()).collect();
    by_trigger.dedup();
    let Some(trigger) = by_trigger.into_iter().find(|t| word.starts_with(*t)) else { return Vec::new() };
    let query = word[trigger.len()..].to_lowercase();
    let mine = mentions.iter().filter(|m| m.0 == trigger);
    let starting = mine.clone().filter(|m| m.1.to_lowercase().starts_with(&query));
    let holding = mine.filter(|m| !m.1.to_lowercase().starts_with(&query) && (m.1.to_lowercase().contains(&query) || m.2.to_lowercase().contains(&query)));
    starting
        .chain(holding)
        .take(MAX_SHOWN)
        .map(|(t, n, d)| Pick { insert: format!("{t}{n} "), title: format!("{t}{n}"), hint: String::new(), detail: d.clone() })
        .collect()
}

/// The mention being typed: the last word, when it starts with "@".
fn mention_query(text: &str) -> Option<&str> {
    text[word_start(text)..].strip_prefix('@')
}

/// Built-in rich `@` context providers.
const RICH_MENTIONS: &[(&str, &str, &str)] = &[
    ("git", "@git ", "Git status and uncommitted diff"),
    ("problems", "@problems ", "Active LSP errors and warnings"),
    ("terminal", "@terminal ", "Recent integrated terminal output"),
    ("symbol:", "@symbol:", "Workspace symbol definition (e.g. @symbol:Editor)"),
    ("web:", "@web:https://", "Fetch a webpage as clean text"),
];

/// Files and rich providers for `query`: matching rich providers first, then
/// filenames starting with `query`, then paths holding it.
fn file_matches(query: &str, files: &[String]) -> Vec<Pick> {
    let query_lower = query.to_lowercase();
    let rich = RICH_MENTIONS
        .iter()
        .filter(|(name, _, _)| query_lower.is_empty() || name.starts_with(&query_lower) || query_lower.starts_with(name))
        .map(|(name, insert, detail)| Pick {
            insert: (*insert).to_string(),
            title: format!("@{name}"),
            hint: "context".into(),
            detail: (*detail).to_string(),
        });
    let name = |p: &str| p.trim_end_matches('/').rsplit('/').next().unwrap_or(p).to_lowercase();
    let starting = files.iter().filter(|p| name(p).starts_with(&query_lower));
    let holding = files.iter().filter(|p| !name(p).starts_with(&query_lower) && p.to_lowercase().contains(&query_lower));
    rich.chain(
        starting
            .chain(holding)
            .map(|p| Pick { insert: format!("@{p} "), title: p.clone(), hint: String::new(), detail: String::new() }),
    )
    .take(MAX_SHOWN)
    .collect()
}

/// The workspace's files and folders (folders end in "/"), relative to
/// `root`; listed again with `fresh`.
fn files(root: &Path, ignored: bool, fresh: bool) -> Rc<Vec<String>> {
    FILES.with(|f| {
        let mut f = f.borrow_mut();
        if let Some((r, i, files)) = f.as_ref() {
            if !fresh && r == root && *i == ignored {
                return files.clone();
            }
        }
        let files = Rc::new(list_files(root, ignored));
        *f = Some((root.to_path_buf(), ignored, files.clone()));
        files
    })
}

fn list_files(root: &Path, ignored: bool) -> Vec<String> {
    let walk = ignore::WalkBuilder::new(root).git_ignore(!ignored).git_global(!ignored).git_exclude(!ignored).ignore(!ignored).build();
    walk.filter_map(Result::ok)
        .filter_map(|e| {
            // Forward slashes on every OS: `@src/main.rs`, as macOS writes it
            // (Claude Code reads both on Windows).
            let rel = e.path().strip_prefix(root).ok()?.to_str()?.replace('\\', "/");
            if rel.is_empty() || rel.starts_with(".git/") || rel == ".git" {
                return None;
            }
            Some(if e.file_type()?.is_dir() { format!("{rel}/") } else { rel })
        })
        .take(MAX_FILES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds() -> Vec<(String, String, String)> {
        ["compact", "clear", "review", "security-review"].iter().map(|n| (n.to_string(), String::new(), String::new())).collect()
    }

    fn titles(p: Vec<Pick>) -> Vec<String> {
        p.into_iter().map(|p| p.title).collect()
    }

    #[test]
    fn commands_list_for_the_word_being_typed() {
        assert_eq!(titles(command_matches("/", "/", &cmds())).len(), 4);
        assert_eq!(titles(command_matches("/c", "/", &cmds())), ["/compact", "/clear", "/security-review"]);
        assert_eq!(titles(command_matches("/rev", "/", &cmds())), ["/review", "/security-review"]);
        assert!(command_matches("/compact now", "/", &cmds()).is_empty());
        assert_eq!(titles(command_matches("hi /c", "/", &cmds())), ["/compact", "/clear", "/security-review"]);
        assert_eq!(titles(command_matches("hi\n/rev", "/", &cmds())), ["/review", "/security-review"]);
        assert!(command_matches("a/b", "/", &cmds()).is_empty());
        assert!(command_matches("/c", "", &cmds()).is_empty());
    }

    #[test]
    fn the_plugins_mentions_list_by_trigger() {
        let m: Vec<(String, String, String)> = [("#", "12", "Fix login"), ("#", "130", "Parser"), ("@", "thread:abc", "Parser work"), ("@", "model:opus", "Opus")]
            .map(|(t, n, d)| (t.to_owned(), n.to_owned(), d.to_owned()))
            .to_vec();
        assert_eq!(titles(extra_matches("see #1", &m)), ["#12", "#130"]);
        assert_eq!(titles(extra_matches("see #pars", &m)), ["#130"], "by its title too");
        assert_eq!(titles(extra_matches("@th", &m)), ["@thread:abc"]);
        assert!(extra_matches("plain", &m).is_empty());
    }

    #[test]
    fn mentions_are_the_last_word() {
        assert_eq!(mention_query("look at @src/ma"), Some("src/ma"));
        assert_eq!(mention_query("@"), Some(""));
        assert_eq!(mention_query("line\n@x"), Some("x"));
        assert_eq!(mention_query("a@b"), None);
        assert_eq!(mention_query("@a done"), None);
    }

    #[test]
    fn files_by_name_first() {
        let files: Vec<String> = ["src/", "src/main.rs", "docs/domain.md", "Cargo.toml"].iter().map(|s| s.to_string()).collect();
        assert_eq!(titles(file_matches("ma", &files)), ["src/main.rs", "docs/domain.md"]);
        assert_eq!(titles(file_matches("src", &files)), ["src/", "src/main.rs"]);
        assert_eq!(file_matches("car", &files)[0].insert, "@Cargo.toml ");
        assert_eq!(file_matches("git", &files)[0].insert, "@git ");
        assert_eq!(file_matches("prob", &files)[0].insert, "@problems ");
        assert_eq!(file_matches("sym", &files)[0].insert, "@symbol:");
    }

    #[test]
    fn a_pick_replaces_the_word_being_typed() {
        SHOWN.with(|s| *s.borrow_mut() = vec![Pick { insert: "@src/main.rs ".into(), title: String::new(), hint: String::new(), detail: String::new() }]);
        assert_eq!(pick("see @ma", 0), "see @src/main.rs ");
        assert_eq!(pick("see @ma", 0), "see @ma", "the list is gone after a pick");
    }
}
