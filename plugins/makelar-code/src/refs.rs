//! References typed in the composer: `#12` a pull request,
//! `@thread:<id>` another conversation, `@model:<id>` the model for this
//! message. The composer lists them (`mentions`); sending turns each into
//! context the agent can use.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::history::SessionSummary;

/// A pull request as listed: number, title, address.
pub type Pr = (u64, String, String);

const PR_EVERY: Duration = Duration::from_secs(300);

/// Each repository's pull requests and when they were read.
type PrCache = Mutex<HashMap<PathBuf, (Instant, Vec<Pr>)>>;

fn pr_cache() -> &'static PrCache {
    static CACHE: OnceLock<PrCache> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The repository's open pull requests, as last read (read again on a
/// worker every few minutes; none when `gh`/`glab` can't).
pub fn prs(root: &Path) -> Vec<Pr> {
    let mut c = crate::lock(pr_cache());
    let entry = c.get(root).cloned();
    if entry.as_ref().is_none_or(|(at, _)| at.elapsed() >= PR_EVERY) {
        let keep = entry.as_ref().map(|(_, l)| l.clone()).unwrap_or_default();
        c.insert(root.to_path_buf(), (Instant::now(), keep));
        let root = root.to_path_buf();
        std::thread::spawn(move || {
            let list: Vec<Pr> = crate::scm::list_prs(&root, "").unwrap_or_default().into_iter().map(|p| (p.number, p.title, p.url)).collect();
            crate::lock(pr_cache()).insert(root, (Instant::now(), list));
        });
    }
    entry.map(|(_, l)| l).unwrap_or_default()
}

/// A conversation's handle in `@thread:`: the start of its id.
pub fn thread_handle(id: &str) -> String {
    id.chars().take(8).collect()
}

/// What the composer lists: (trigger, name, detail).
pub fn mention_items(prs: &[Pr], sessions: &[SessionSummary], current: Option<&str>, models: &[(&str, &str)]) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = prs.iter().take(50).map(|(n, title, _)| ("#".into(), n.to_string(), title.clone())).collect();
    for s in sessions.iter().filter(|s| Some(s.id.as_str()) != current).take(30) {
        let title = if s.title.is_empty() { "Untitled conversation" } else { s.title.as_str() };
        out.push(("@".into(), format!("thread:{}", thread_handle(&s.id)), title.to_owned()));
    }
    for (id, label) in models.iter().filter(|(id, _)| *id != "default") {
        out.push(("@".into(), format!("model:{id}"), format!("Switch to {label} from this message on")));
    }
    out
}

/// A skill file's instructions: what follows its YAML front matter.
pub fn skill_body(file: &str) -> String {
    let t = file.trim_start_matches('\u{feff}');
    let body = t
        .strip_prefix("---")
        .and_then(|rest| rest.find("\n---").map(|end| &rest[end + 4..]))
        .map_or(t, |rest| rest.split_once('\n').map_or("", |(_, b)| b));
    body.trim().to_string()
}

/// `draft` with its last `:name` (picked from the list) replaced by
/// `body`; `None` when it isn't there.
pub fn expand_skill(draft: &str, name: &str, body: &str) -> Option<String> {
    let token = format!(":{name}");
    let at = draft.rmatch_indices(&token).map(|(i, _)| i).find(|&i| {
        let before_ok = i == 0 || draft[..i].ends_with(char::is_whitespace);
        let after = &draft[i + token.len()..];
        before_ok && (after.is_empty() || after.starts_with(char::is_whitespace))
    })?;
    let after = draft[at + token.len()..].strip_prefix(' ').unwrap_or(&draft[at + token.len()..]);
    Some(format!("{}{body}{}{after}", &draft[..at], if after.is_empty() { "" } else { "\n" }))
}

/// What sending `text` does with its references: the text with `@model:`
/// taken out, the model asked for, and context about each `#n` and
/// `@thread:` (`thread_text` reads a conversation by id).
pub fn expand(text: &str, prs: &[Pr], sessions: &[SessionSummary], thread_text: &dyn Fn(&SessionSummary) -> Option<String>) -> (String, Option<String>, String) {
    let mut model = None;
    let mut context = Vec::new();
    let mut kept = Vec::new();
    for word in text.split(' ') {
        let bare = word.trim_end_matches(|c: char| ",.;:!?)".contains(c));
        if let Some(m) = bare.strip_prefix("@model:").filter(|m| !m.is_empty()) {
            model = Some(m.to_owned());
            continue;
        }
        if let Some(n) = bare.strip_prefix('#').and_then(|n| n.parse::<u64>().ok()) {
            if let Some((_, title, url)) = prs.iter().find(|p| p.0 == n) {
                context.push(format!("#{n} is pull request “{title}” ({url}); read it with `gh pr view {n}` (or `glab mr view {n}` on GitLab) and its diff with `gh pr diff {n}`."));
            }
        }
        if let Some(h) = bare.strip_prefix("@thread:").filter(|h| !h.is_empty()) {
            if let Some(s) = sessions.iter().find(|s| s.id.starts_with(h)) {
                let body = thread_text(s).unwrap_or_default();
                let body: String = body.chars().take(8_000).collect();
                context.push(format!("<thread id=\"{h}\" title=\"{}\">\n{body}\n</thread>", s.title.replace('"', "'")));
            }
        }
        kept.push(word);
    }
    let text = kept.join(" ").trim().to_owned();
    (text, model, context.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picked_skill_becomes_its_instructions() {
        let file = "---\nname: deploy\ndescription: Ship it\n---\n\nRun the tests, then `make deploy`.\n";
        assert_eq!(skill_body(file), "Run the tests, then `make deploy`.");
        assert_eq!(skill_body("Just text"), "Just text");
        assert_eq!(expand_skill("Please :deploy ", "deploy", "STEPS"), Some("Please STEPS".into()));
        assert_eq!(expand_skill(":deploy now", "deploy", "STEPS"), Some("STEPS\nnow".into()));
        assert_eq!(expand_skill("see a:deploy", "deploy", "STEPS"), None, "only a word of its own");
        assert_eq!(expand_skill(":deployer", "deploy", "STEPS"), None);
    }
    use crate::agent::kind::EngineKind;

    fn sess(id: &str, title: &str) -> SessionSummary {
        SessionSummary { id: id.into(), title: title.into(), timestamp: 1, message_count: 2, path: PathBuf::new(), renamed: false, worktree: None, engine: EngineKind::Claude }
    }

    #[test]
    fn references_list_and_expand() {
        let prs = vec![(12, "Fix login".to_owned(), "https://github.com/a/b/pull/12".to_owned())];
        let sessions = vec![sess("abcdef123456", "Parser work"), sess("zzz", "This one")];
        let items = mention_items(&prs, &sessions, Some("zzz"), &[("default", "Default"), ("claude-opus-5-5", "Opus 5.5")]);
        assert_eq!(items[0], ("#".into(), "12".into(), "Fix login".into()));
        assert!(items.contains(&("@".into(), "thread:abcdef12".into(), "Parser work".into())));
        assert!(items.iter().all(|i| i.1 != "thread:zzz" && i.1 != "model:default"));
        let (text, model, ctx) = expand("Review #12 like @thread:abcdef12, @model:claude-opus-5-5", &prs, &sessions, &|s| Some(format!("talk of {}", s.title)));
        assert_eq!(text, "Review #12 like @thread:abcdef12,");
        assert_eq!(model.as_deref(), Some("claude-opus-5-5"));
        assert!(ctx.contains("gh pr view 12") && ctx.contains("talk of Parser work"));
        let (plain, none, empty) = expand("Fix #999 now", &prs, &sessions, &|_| None);
        assert_eq!((plain.as_str(), none, empty.as_str()), ("Fix #999 now", None, ""));
    }
}
