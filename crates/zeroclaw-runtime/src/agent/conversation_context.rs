//! What a conversation keeps in memory between the agents that serve it.
//!
//! A surface may build a new [`Agent`](crate::agent::Agent) for a
//! conversation that goes on: the gateway builds one per chat socket, so a
//! page reload replaces the agent while the conversation, and the provider's
//! prompt cache for it, live on. Whatever the next request needs in order to
//! extend the previous one byte for byte therefore belongs to the
//! conversation, not to the agent. This registry holds it, one entry per
//! conversation, in memory only: a process restart starts every
//! conversation's entry afresh.
//!
//! An entry that nothing used for the registry's idle time is dropped. A
//! dropped entry costs a conversation nothing but the state it held: its
//! next agent starts as a first agent would.

use crate::agent::prefix_tracker::PrefixTracker;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default idle time after which a conversation's entry is dropped.
pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

struct Entry {
    tracker: Arc<PrefixTracker>,
    last_used: Instant,
}

/// The in-memory entries of the conversations one surface serves.
pub struct ConversationContexts {
    idle_ttl: Duration,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Default for ConversationContexts {
    fn default() -> Self {
        Self::new(DEFAULT_IDLE_TTL)
    }
}

impl ConversationContexts {
    #[must_use]
    pub fn new(idle_ttl: Duration) -> Self {
        Self {
            idle_ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The conversation's request record, created on first use. Every agent
    /// built for `conversation` gets the same one.
    pub fn prefix_tracker(&self, conversation: &str) -> Arc<PrefixTracker> {
        self.prefix_tracker_at(conversation, Instant::now())
    }

    fn prefix_tracker_at(&self, conversation: &str, now: Instant) -> Arc<PrefixTracker> {
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.last_used) < self.idle_ttl);
        let entry = entries
            .entry(conversation.to_string())
            .or_insert_with(|| Entry {
                tracker: Arc::new(PrefixTracker::new()),
                last_used: now,
            });
        entry.last_used = now;
        Arc::clone(&entry.tracker)
    }

    /// Drop the conversation's entry: it was deleted or started over, so
    /// nothing a later conversation under the same key sends continues it.
    pub fn forget(&self, conversation: &str) {
        self.entries.lock().remove(conversation);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_of_a_conversation_gets_the_same_tracker() {
        let contexts = ConversationContexts::default();
        let first = contexts.prefix_tracker("gw_a");
        let second = contexts.prefix_tracker("gw_a");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &contexts.prefix_tracker("gw_b")));
    }

    #[test]
    fn a_forgotten_conversation_starts_over() {
        let contexts = ConversationContexts::default();
        let before = contexts.prefix_tracker("gw_a");
        contexts.forget("gw_a");
        assert!(!Arc::ptr_eq(&before, &contexts.prefix_tracker("gw_a")));
    }

    #[test]
    fn an_idle_entry_is_dropped_and_a_used_one_is_kept() {
        let contexts = ConversationContexts::new(Duration::from_secs(60));
        let start = Instant::now();
        let idle = contexts.prefix_tracker_at("gw_idle", start);
        let used = contexts.prefix_tracker_at("gw_used", start);

        let later = start + Duration::from_secs(45);
        assert!(Arc::ptr_eq(
            &used,
            &contexts.prefix_tracker_at("gw_used", later)
        ));

        // 75 s after `gw_idle` was last used, 30 s after `gw_used` was.
        let much_later = start + Duration::from_secs(75);
        assert!(Arc::ptr_eq(
            &used,
            &contexts.prefix_tracker_at("gw_used", much_later)
        ));
        assert_eq!(contexts.len(), 1);
        assert!(!Arc::ptr_eq(
            &idle,
            &contexts.prefix_tracker_at("gw_idle", much_later)
        ));
    }
}
