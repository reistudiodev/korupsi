//! Warm-cache idle compaction: a long Claude Code chat left
//! idle gets `/compact` shortly before its prompt cache expires, so the
//! compaction reads the conversation from the cache instead of paying for
//! all of it again when you come back. Off by default
//! (`makelarCode.idleCompaction`): each one is a call to Claude.

/// Below this a cold re-read is cheap: compacting mostly loses context.
pub const MIN_CONTEXT_TOKENS: u64 = 200_000;
/// Start this long before the cache expires: time for the session to
/// resume and the compaction to reach Claude while the cache is warm.
pub const LEAD_SECS: u64 = 120;

/// What the chat looks like now.
#[derive(Clone, Debug, Default)]
pub struct Chat {
    pub claude: bool,
    pub running: bool,
    pub waiting_on_user: bool,
    pub queued: bool,
    pub context_tokens: u64,
    /// When Claude was last called (epoch seconds) and how long the cache
    /// it wrote lives (seconds; the last one seen in the chat).
    pub last_call_at: Option<u64>,
    pub cache_ttl: Option<u64>,
    /// The `last_call_at` a compaction was already sent for.
    pub compacted_for: Option<u64>,
}

/// The idle spell's window (start, end) in epoch seconds, or `None` when
/// this chat shouldn't be compacted.
pub fn window(c: &Chat) -> Option<(u64, u64)> {
    if !c.claude || c.running || c.waiting_on_user || c.queued || c.context_tokens < MIN_CONTEXT_TOKENS {
        return None;
    }
    let at = c.last_call_at?;
    if c.compacted_for == Some(at) {
        return None; // one compaction per idle spell
    }
    let end = at + c.cache_ttl?;
    Some((end.saturating_sub(LEAD_SECS).max(at), end))
}

/// Whether to send `/compact` now.
pub fn due(c: &Chat, now: u64) -> bool {
    window(c).is_some_and(|(start, end)| now >= start && now < end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_chat() -> Chat {
        Chat { claude: true, context_tokens: 250_000, last_call_at: Some(1_000), cache_ttl: Some(3600), ..Chat::default() }
    }

    #[test]
    fn compacts_two_minutes_before_the_cache_expires() {
        let c = long_chat();
        assert_eq!(window(&c), Some((1_000 + 3600 - 120, 1_000 + 3600)));
        assert!(!due(&c, 1_000 + 3000));
        assert!(due(&c, 1_000 + 3500));
        assert!(!due(&c, 1_000 + 3600), "too late: the cache is cold");
    }

    #[test]
    fn a_five_minute_cache_compacts_after_three() {
        let c = Chat { cache_ttl: Some(300), ..long_chat() };
        assert!(!due(&c, 1_000 + 170));
        assert!(due(&c, 1_000 + 185));
    }

    #[test]
    fn leaves_short_busy_or_other_chats_alone() {
        let now = 1_000 + 3500;
        assert!(!due(&Chat { context_tokens: 150_000, ..long_chat() }, now));
        assert!(!due(&Chat { claude: false, ..long_chat() }, now));
        assert!(!due(&Chat { running: true, ..long_chat() }, now));
        assert!(!due(&Chat { waiting_on_user: true, ..long_chat() }, now));
        assert!(!due(&Chat { queued: true, ..long_chat() }, now));
        assert!(!due(&Chat { cache_ttl: None, ..long_chat() }, now), "unknown cache lifetime");
        assert!(!due(&Chat { compacted_for: Some(1_000), ..long_chat() }, now), "once per idle spell");
        // A new call after the compaction starts a new spell.
        assert!(due(&Chat { compacted_for: Some(900), ..long_chat() }, now));
    }
}
