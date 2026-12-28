//! About me: one profile
//! of the person that every bot reads. The person writes it; bots add facts
//! they learn about the person from chats, each as a dated line naming the
//! bot ("- 2026-12-07 · learned by Ada · Prefers short answers"). What the
//! person asks a bot to forget is remembered as they named it: a learned fact
//! that mentions it is dropped, and never added again until they ask to
//! remember it.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{atomic_write, Store};

/// About me in every prompt, at most.
pub const MAX_PROMPT_BYTES: usize = 3_000;
/// A learned fact, at most.
const MAX_FACT_CHARS: usize = 200;
/// About me's whole file, at most: past it no fact is learned.
const MAX_FILE_BYTES: usize = 12_000;

fn path(store: &Store) -> PathBuf {
    store.root().join("about-me.md")
}

fn forgotten_path(store: &Store) -> PathBuf {
    store.root().join("about-me-forgotten.json")
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Forgotten {
    #[serde(default)]
    terms: Vec<String>,
}

pub fn read(store: &Store) -> String {
    fs::read_to_string(path(store)).unwrap_or_default()
}

pub fn write(store: &Store, text: &str) -> Result<(), String> {
    atomic_write(&path(store), text.trim_end().as_bytes())
}

fn forgotten(store: &Store) -> Vec<String> {
    fs::read_to_string(forgotten_path(store)).ok().and_then(|t| serde_json::from_str::<Forgotten>(&t).ok()).map(|f| f.terms).unwrap_or_default()
}

fn save_forgotten(store: &Store, terms: Vec<String>) -> Result<(), String> {
    let json = serde_json::to_string_pretty(&Forgotten { terms }).map_err(|e| e.to_string())?;
    atomic_write(&forgotten_path(store), json.as_bytes())
}

/// A line a bot learned (not one the person typed).
pub fn is_learned(line: &str) -> bool {
    let l = line.trim_start();
    l.starts_with("- ") && l.contains(" · learned by ") && l.chars().nth(2).is_some_and(|c| c.is_ascii_digit())
}

/// The fact of a learned line ("Prefers short answers").
pub fn learned_fact(line: &str) -> &str {
    line.splitn(3, " · ").nth(2).unwrap_or(line).trim()
}

fn mentions(fact: &str, term: &str) -> bool {
    fact.to_lowercase().contains(&term.to_lowercase())
}

/// A bot learned `fact` about the person. Not added when a forgotten term is
/// in it, when About me already says it, or when About me is full.
pub fn learn(store: &Store, bot_name: &str, fact: &str) -> Result<String, String> {
    let fact: String = fact.split_whitespace().collect::<Vec<_>>().join(" ");
    if fact.is_empty() {
        return Err("Give the fact to remember about the person.".into());
    }
    if fact.chars().count() > MAX_FACT_CHARS {
        return Err(format!("Keep it to one short fact ({MAX_FACT_CHARS} characters at most)."));
    }
    if let Some(term) = forgotten(store).into_iter().find(|t| mentions(&fact, t)) {
        return Ok(format!("Not added: the person asked to forget \"{term}\"."));
    }
    let text = read(store);
    if text.lines().any(|l| learned_fact(l).eq_ignore_ascii_case(&fact) || l.trim().trim_start_matches("- ").eq_ignore_ascii_case(&fact)) {
        return Ok("About me already says that.".into());
    }
    if text.len() + fact.len() > MAX_FILE_BYTES {
        return Err("About me is full; the person can tidy it in Settings → About Me.".into());
    }
    let date = chrono::Local::now().format("%Y-%m-%d");
    let line = format!("- {date} · learned by {} · {fact}", bot_name.replace('·', "-"));
    let new_text = if text.trim().is_empty() { line } else { format!("{}\n{line}", text.trim_end()) };
    write(store, &new_text)?;
    Ok("Added to About me; every bot reads it now.".into())
}

/// The person asked to forget `term`: learned lines that mention it go, and
/// no bot learns one again. Their own lines stay (they edit those).
pub fn forget(store: &Store, term: &str) -> Result<usize, String> {
    let term = term.trim();
    if term.is_empty() {
        return Err("Name what to forget.".into());
    }
    let text = read(store);
    let kept: Vec<&str> = text.lines().filter(|l| !(is_learned(l) && mentions(learned_fact(l), term))).collect();
    let removed = text.lines().count() - kept.len();
    write(store, &kept.join("\n"))?;
    let mut terms = forgotten(store);
    if !terms.iter().any(|t| t.eq_ignore_ascii_case(term)) {
        terms.push(term.to_string());
    }
    save_forgotten(store, terms)?;
    Ok(removed)
}

/// The person asked to remember `term` again: it stops blocking facts.
pub fn unforget(store: &Store, term: &str) -> Result<(), String> {
    let terms: Vec<String> = forgotten(store).into_iter().filter(|t| !t.eq_ignore_ascii_case(term.trim())).collect();
    save_forgotten(store, terms)
}

pub fn forgotten_terms(store: &Store) -> Vec<String> {
    forgotten(store)
}

/// About me for a bot's prompt, cut to [`MAX_PROMPT_BYTES`].
pub fn prompt_block(store: &Store) -> String {
    let text = read(store);
    if text.trim().is_empty() {
        return String::new();
    }
    let mut body = String::new();
    for line in text.lines() {
        if body.len() + line.len() + 1 > MAX_PROMPT_BYTES {
            body.push_str("…\n");
            break;
        }
        body.push_str(line);
        body.push('\n');
    }
    format!(
        "\n## About the Person (About me, shared by every bot)\n\
         What the person wrote about themselves, and facts bots learned (dated lines). Use it; don't repeat it back.\n{body}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(tag: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kbot-aboutme-{tag}-{}-{}", std::process::id(), super::super::now_secs()));
        (Store::new(dir.clone()), dir)
    }

    #[test]
    fn learned_facts_are_dated_named_and_not_repeated() {
        let (store, dir) = store("learn");
        write(&store, "I run a bakery in Bandung.").unwrap();
        assert!(learn(&store, "Ada", "Prefers short answers").unwrap().starts_with("Added"));
        assert!(learn(&store, "Bo", "prefers short answers").unwrap().contains("already"));
        let text = read(&store);
        assert!(text.starts_with("I run a bakery in Bandung.\n- "), "{text}");
        let line = text.lines().nth(1).unwrap();
        assert!(is_learned(line) && line.contains("learned by Ada") && learned_fact(line) == "Prefers short answers");
        assert!(!is_learned("I run a bakery in Bandung."));
        assert!(prompt_block(&store).contains("About the Person"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_forgotten_term_removes_learned_lines_and_blocks_them_until_remembered() {
        let (store, dir) = store("forget");
        write(&store, "My daughter is named Sari.").unwrap();
        learn(&store, "Ada", "Daughter Sari has piano on Tuesdays").unwrap();
        learn(&store, "Ada", "Likes dark mode").unwrap();
        assert_eq!(forget(&store, "Sari").unwrap(), 1);
        let text = read(&store);
        assert!(text.contains("My daughter is named Sari."), "the person's own line stays");
        assert!(!text.contains("piano") && text.contains("Likes dark mode"));
        assert!(learn(&store, "Bo", "Sari starts school in July").unwrap().starts_with("Not added"));
        unforget(&store, "sari").unwrap();
        assert!(learn(&store, "Bo", "Sari starts school in July").unwrap().starts_with("Added"));
        let _ = fs::remove_dir_all(dir);
    }
}
