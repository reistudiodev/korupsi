//! Full-text & CJK conversation transcript search across open and parked
//! threads.

use crate::store::roster::BotConfig;
use crate::store::threads;
use crate::store::transcript::{self, EntryKind};
use crate::store::Store;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHit {
    pub bot_id: String,
    pub bot_name: String,
    pub thread_id: String,
    pub thread_title: String,
    pub entry_id: String,
    pub author: String,
    pub snippet: String,
    pub timestamp_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope<'a> {
    /// Every non-archived bot and all of its threads (sidebar search).
    AllBots,
    /// Only `bot_id`'s open thread + parked threads (`session_search`).
    BotThreads(&'a str),
}

/// Searches message transcripts across `bots` using case-insensitive multi-term
/// matching that works identically for Latin words and CJK / non-spaced scripts.
pub fn search_messages(store: &Store, bots: &[BotConfig], query: &str, scope: SearchScope<'_>, limit: usize) -> Vec<MessageHit> {
    let q = query.trim();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let terms: Vec<String> = split_query_terms(q);
    if terms.is_empty() {
        return Vec::new();
    }

    let mut hits = Vec::new();
    for bot in bots.iter().filter(|b| !b.archived) {
        if let SearchScope::BotThreads(only_id) = scope {
            if bot.id != only_id {
                continue;
            }
        }
        for thread in &bot.threads {
            let path = threads::thread_path(store, bot, &thread.id);
            let entries = transcript::load_from(&path);
            for entry in entries.into_iter().rev() {
                if !matches!(entry.kind, EntryKind::User | EntryKind::Assistant | EntryKind::Notice) {
                    continue;
                }
                if entry.text.trim().is_empty() {
                    continue;
                }
                let lower = entry.text.to_lowercase();
                if terms.iter().all(|t| lower.contains(t.as_str())) {
                    hits.push(MessageHit {
                        bot_id: bot.id.clone(),
                        bot_name: bot.name.clone(),
                        thread_id: thread.id.clone(),
                        thread_title: thread.title.clone(),
                        entry_id: entry.id,
                        author: if entry.author.is_empty() { bot.name.clone() } else { entry.author },
                        snippet: excerpt_around(&entry.text, &terms[0], 110),
                        timestamp_secs: entry.timestamp_secs,
                    });
                }
            }
        }
    }

    hits.sort_by_key(|h| std::cmp::Reverse(h.timestamp_secs));
    hits.truncate(limit);
    hits
}

fn split_query_terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|part| part.trim().to_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

fn excerpt_around(text: &str, needle_lower: &str, max_chars: usize) -> String {
    let clean = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    let lower = clean.to_lowercase();
    let Some(byte_pos) = lower.find(needle_lower) else {
        return clean.chars().take(max_chars).collect();
    };
    let char_pos = lower[..byte_pos].chars().count();
    let total = clean.chars().count();
    if total <= max_chars {
        return clean;
    }
    let start = char_pos.saturating_sub(max_chars / 3);
    let end = (start + max_chars).min(total);
    let slice: String = clean.chars().skip(start).take(end - start).collect();
    match (start > 0, end < total) {
        (true, true) => format!("…{}…", slice.trim()),
        (true, false) => format!("…{}", slice.trim_start()),
        (false, true) => format!("{}…", slice.trim_end()),
        (false, false) => slice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::now_secs;
    use crate::store::roster::{self, BotRole, NewBotInput};
    use crate::store::transcript::TranscriptEntry;
    use agent_runtime::RuntimeKind;

    #[test]
    fn searches_open_and_parked_threads_including_cjk() {
        let dir = std::env::temp_dir().join(format!("kbot-search-{}-{}", std::process::id(), now_secs()));
        let store = Store::new(dir.clone());
        store.init().unwrap();
        let mut b = roster::create_bot(
            &store,
            NewBotInput {
                name: "Analyst".into(),
                title: String::new(),
                department: "Research".into(),
                icon: String::new(),
                role: BotRole::Member,
                engine: RuntimeKind::Claude,
                soul_md: "# Analyst".into(),
                cwd: None,
                skill_ids: Vec::new(),
            },
        )
        .unwrap();
        threads::ensure_threads(&mut b);
        transcript::append_entry(&store, &b.id, &TranscriptEntry::user("u1", "You", "Audit pricing table Q4")).unwrap();
        threads::new_thread(&store, &mut b, None).unwrap();
        transcript::append_entry(&store, &b.id, &TranscriptEntry::assistant("a2", "Analyst", "東京サーバーのレイテンシを確認しました。", true)).unwrap();
        roster::save_bot(&store, &b).unwrap();

        let bots = roster::load_bots(&store);
        let hit_en = search_messages(&store, &bots, "pricing Q4", SearchScope::AllBots, 10);
        assert_eq!(hit_en.len(), 1);
        assert_eq!(hit_en[0].thread_id, "main");

        let hit_cjk = search_messages(&store, &bots, "レイテンシ", SearchScope::BotThreads(&b.id), 10);
        assert_eq!(hit_cjk.len(), 1);
        assert!(hit_cjk[0].snippet.contains("東京サーバー"));

        let _ = std::fs::remove_dir_all(dir);
    }
}
