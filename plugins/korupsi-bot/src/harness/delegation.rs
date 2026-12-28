//! Chief of Staff inter-bot delegation guards and active-chain tracking.
//!
//! Prevents runaway token spend via:
//! - Hard call-chain depth cap (`max_depth`, default 3)
//! - Explicit cycle rejection (`A → B → A` or self-delegation `A → A`)
//! - Concurrency cap (`max_concurrent`, default 4)

use std::collections::{HashMap, HashSet};

/// Tracks in-flight delegations and enforces safety limits.
#[derive(Debug, Default)]
pub struct DelegationTracker {
    /// Active call chain for any currently running delegated turn:
    /// `bot_id -> [root_caller, ..., bot_id]`.
    active_chains: HashMap<String, Vec<String>>,
    /// Set of bots currently executing any turn (manual or delegated).
    busy_bots: HashSet<String>,
}

impl DelegationTracker {
    pub fn mark_busy(&mut self, bot_id: &str) {
        self.busy_bots.insert(bot_id.to_string());
    }

    pub fn mark_idle(&mut self, bot_id: &str) {
        self.busy_bots.remove(bot_id);
        self.active_chains.remove(bot_id);
    }

    pub fn busy_count(&self) -> usize {
        self.busy_bots.len()
    }

    pub fn is_busy(&self, bot_id: &str) -> bool {
        self.busy_bots.contains(bot_id)
    }

    /// Validates whether `from_bot` may delegate to `to_bot` under the given
    /// limits, returning the new chain on success or a descriptive refusal.
    pub fn validate_delegation(
        &self,
        from_bot: &str,
        to_bot: &str,
        max_depth: usize,
        max_concurrent: usize,
    ) -> Result<Vec<String>, String> {
        if from_bot == to_bot {
            return Err(format!("Bot `{from_bot}` cannot delegate a task to itself."));
        }
        let mut chain = self
            .active_chains
            .get(from_bot)
            .cloned()
            .unwrap_or_else(|| vec![from_bot.to_string()]);

        if chain.iter().any(|id| id == to_bot) {
            return Err(format!(
                "Delegation cycle detected: {} -> {to_bot}. Refused to prevent infinite loops.",
                chain.join(" -> ")
            ));
        }

        // Depth is the number of handoff edges (`chain.len()` after pushing target minus 1).
        if chain.len() > max_depth {
            return Err(format!(
                "Delegation depth limit ({max_depth}) reached along chain: {}.",
                chain.join(" -> ")
            ));
        }

        if self.busy_bots.contains(to_bot) {
            return Err(format!("Target bot `{to_bot}` is currently busy with another turn. Try again shortly."));
        }

        if self.busy_bots.len() >= max_concurrent {
            return Err(format!(
                "Concurrency limit ({max_concurrent} active bots) reached. Wait for an active bot to finish."
            ));
        }

        chain.push(to_bot.to_string());
        Ok(chain)
    }

    /// Registers an accepted delegation so downstream calls know their chain.
    pub fn begin_delegation(&mut self, to_bot: &str, chain: Vec<String>) {
        self.busy_bots.insert(to_bot.to_string());
        self.active_chains.insert(to_bot.to_string(), chain);
    }

    pub fn end_delegation(&mut self, to_bot: &str) {
        self.active_chains.remove(to_bot);
        self.busy_bots.remove(to_bot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_self_delegation_cycles_depth_and_concurrency_caps() {
        let mut t = DelegationTracker::default();
        t.mark_busy("cos");

        // Self-delegation refused.
        assert!(t.validate_delegation("cos", "cos", 3, 4).is_err());

        // Hop 1: cos -> research
        let c1 = t.validate_delegation("cos", "research", 3, 4).unwrap();
        assert_eq!(c1, vec!["cos", "research"]);
        t.begin_delegation("research", c1);

        // Cycle refused: research -> cos
        let cycle_err = t.validate_delegation("research", "cos", 3, 4).unwrap_err();
        assert!(cycle_err.contains("cycle"), "{cycle_err}");

        // Hop 2: research -> reviewer
        let c2 = t.validate_delegation("research", "reviewer", 3, 4).unwrap();
        t.begin_delegation("reviewer", c2);

        // Hop 3: reviewer -> writer
        let c3 = t.validate_delegation("reviewer", "writer", 3, 4).unwrap();
        t.begin_delegation("writer", c3);

        // Depth limit (3) reached on hop 4: writer -> extra (and concurrency 4 also full).
        assert!(t.validate_delegation("writer", "extra", 3, 10).unwrap_err().contains("depth limit"));
        t.end_delegation("writer");
        // Concurrency cap 3 now hit (cos, research, reviewer = 3).
        assert!(t.validate_delegation("cos", "qa", 3, 3).unwrap_err().contains("Concurrency limit"));
    }
}
