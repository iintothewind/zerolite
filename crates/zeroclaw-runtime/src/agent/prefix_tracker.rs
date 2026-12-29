//! Per-conversation record of the last provider request, for the
//! `prefix_kept` diagnostic on `llm_request` (prompt-cache-prefix R3).
//!
//! A provider's prompt cache holds a request's prefix. The next request of
//! the same conversation reuses it only as far as the two requests agree, so
//! a request should extend the previous one: every message the previous
//! request carried is still there, unchanged and in place. The tracker keeps
//! one digest per message of the last request and reports how many leading
//! messages the next request kept.
//!
//! The tracker belongs to the conversation, not to the `Agent`: a surface
//! that rebuilds its agent (a gateway socket reconnecting) hands the same
//! tracker to the new agent, so a prefix lost across the rebuild is seen.

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use zeroclaw_providers::ChatMessage;

/// What one request kept of the conversation's previous request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefixObservation {
    /// Leading messages identical, role, content and reasoning, to the previous
    /// request's messages at the same positions.
    pub prefix_kept: usize,
    /// Messages the previous request carried. The prefix is intact when
    /// `prefix_kept >= prev_messages_count`.
    pub prev_messages_count: usize,
}

impl PrefixObservation {
    /// Whether this request extends the previous one.
    #[must_use]
    pub fn intact(&self) -> bool {
        self.prefix_kept >= self.prev_messages_count
    }
}

/// The digests of a conversation's last provider request.
#[derive(Debug, Default)]
pub struct PrefixTracker {
    last: Mutex<Option<Vec<[u8; 8]>>>,
}

impl PrefixTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Compare `messages` with the last observed request and record them as
    /// the new last request. `None` for a conversation's first request.
    pub fn observe(&self, messages: &[ChatMessage]) -> Option<PrefixObservation> {
        let digests: Vec<[u8; 8]> = messages.iter().map(message_digest).collect();
        let mut last = self.last.lock();
        let observation = last.as_ref().map(|previous| PrefixObservation {
            prefix_kept: previous
                .iter()
                .zip(&digests)
                .take_while(|(a, b)| a == b)
                .count(),
            prev_messages_count: previous.len(),
        });
        *last = Some(digests);
        observation
    }
}

/// Role, content and reasoning, length-prefixed so `("a", "bc")` and `("ab", "c")`
/// digest differently.
fn message_digest(message: &ChatMessage) -> [u8; 8] {
    let mut hasher = Sha256::new();
    hasher.update((message.role.len() as u64).to_le_bytes());
    hasher.update(message.role.as_bytes());
    hasher.update((message.content.len() as u64).to_le_bytes());
    hasher.update(message.content.as_bytes());
    if let Some(reasoning) = &message.reasoning_content {
        hasher.update(reasoning.as_bytes());
    }
    let digest = hasher.finalize();
    let mut short = [0u8; 8];
    short.copy_from_slice(&digest[..8]);
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(contents: &[(&str, &str)]) -> Vec<ChatMessage> {
        contents
            .iter()
            .map(|(role, content)| ChatMessage {
                role: (*role).to_string(),
                content: (*content).to_string(),
                reasoning_content: None,
            })
            .collect()
    }

    #[test]
    fn first_request_has_nothing_to_compare_with() {
        let tracker = PrefixTracker::new();
        assert_eq!(
            tracker.observe(&conversation(&[("system", "s"), ("user", "hi")])),
            None
        );
    }

    #[test]
    fn a_request_that_extends_the_previous_one_keeps_all_of_it() {
        let tracker = PrefixTracker::new();
        tracker.observe(&conversation(&[("system", "s"), ("user", "hi")]));
        let seen = tracker
            .observe(&conversation(&[
                ("system", "s"),
                ("user", "hi"),
                ("assistant", "hello"),
                ("user", "more"),
            ]))
            .unwrap();
        assert_eq!(
            seen,
            PrefixObservation {
                prefix_kept: 2,
                prev_messages_count: 2
            }
        );
        assert!(seen.intact());
    }

    #[test]
    fn a_rewritten_earlier_message_is_where_the_prefix_ends() {
        let tracker = PrefixTracker::new();
        tracker.observe(&conversation(&[
            ("system", "s"),
            ("user", "[Memory context]\nm\n[/Memory context]\n\nhi"),
        ]));
        let seen = tracker
            .observe(&conversation(&[
                ("system", "s"),
                ("user", "hi"),
                ("assistant", "hello"),
                ("user", "more"),
            ]))
            .unwrap();
        assert_eq!(seen.prefix_kept, 1);
        assert_eq!(seen.prev_messages_count, 2);
        assert!(!seen.intact());
    }

    #[test]
    fn a_shorter_request_keeps_at_most_its_own_length() {
        let tracker = PrefixTracker::new();
        tracker.observe(&conversation(&[
            ("system", "s"),
            ("user", "a"),
            ("assistant", "b"),
        ]));
        let seen = tracker
            .observe(&conversation(&[("system", "s"), ("user", "a")]))
            .unwrap();
        assert_eq!(seen.prefix_kept, 2);
        assert!(!seen.intact());
    }

    #[test]
    fn role_and_content_boundaries_are_part_of_the_digest() {
        let tracker = PrefixTracker::new();
        tracker.observe(&conversation(&[("a", "bc")]));
        let seen = tracker.observe(&conversation(&[("ab", "c")])).unwrap();
        assert_eq!(seen.prefix_kept, 0);
    }
}
