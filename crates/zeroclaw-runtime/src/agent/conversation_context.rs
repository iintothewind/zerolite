//! What a conversation keeps in memory between the agents that serve it.
//!
//! A surface may build a new [`Agent`](crate::agent::Agent) for a
//! conversation that goes on: the gateway builds one per chat socket, so a
//! page reload replaces the agent while the conversation, and the provider's
//! prompt cache for it, live on. A provider's cache is a prefix cache: the
//! new agent's first request is served from it only as far as it repeats,
//! byte for byte, the last request the old agent sent.
//!
//! A session store cannot give the new agent that. It holds the transcript:
//! what was said. What was sent also had the tool rounds in place, the
//! recalled-memory preambles in front of their messages, the trim
//! breadcrumb in its exact wording and the tools the conversation had
//! loaded. So the conversation keeps, here, the state its last agent had
//! ([`ConversationSnapshot`]), and the next agent starts from that instead
//! of from the store.
//!
//! The store stays the authority on what the conversation is. A snapshot is
//! kept under a stamp the surface chooses for the store's state it
//! corresponds to, and is handed out only for that same stamp: once the
//! transcript has moved on without it (another writer, a deleted turn, a
//! new conversation under the same key) it no longer matches and the agent
//! is restored from the store as before.
//!
//! Everything here is in memory only and lost on restart. An entry nothing
//! used for the idle time is dropped, and the least recently used snapshots
//! go first when together they exceed the size limit. A dropped snapshot
//! costs a conversation one cache miss: its next agent starts from the
//! store.

use crate::agent::history_trim::ContextAnchor;
use crate::agent::memory_overlay::MemoryOverlay;
use crate::agent::prefix_tracker::PrefixTracker;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroclaw_providers::ConversationMessage;

/// Default idle time after which a conversation's entry is dropped.
pub const DEFAULT_IDLE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Default limit on the snapshots' combined size.
pub const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 128 * 1024 * 1024;

/// The state an agent had between two turns of a conversation: what the next
/// agent of the conversation needs so that its first request extends the
/// last one this agent sent. Taken with
/// [`Agent::conversation_snapshot`](crate::agent::Agent::conversation_snapshot)
/// and given to
/// [`Agent::resume_conversation`](crate::agent::Agent::resume_conversation).
#[derive(Clone, Debug)]
pub struct ConversationSnapshot {
    /// The whole history, system prompt included. The next agent builds its
    /// own system prompt and takes the rest.
    pub(crate) history: Vec<ConversationMessage>,
    /// The recalled-memory preambles, by position in `history`.
    pub(crate) memory_overlay: MemoryOverlay,
    /// Whether `history` holds the trim breadcrumb.
    pub(crate) breadcrumb: bool,
    /// The provider-measured size of a prefix of `history`, if one is held.
    pub(crate) context_anchor: Option<ContextAnchor>,
    /// The tools the conversation loaded through `tool_search`.
    pub(crate) loaded_tools: Vec<String>,
    /// Whether a `/shake` note is still owed to the next user message.
    pub(crate) shake_note_pending: bool,
    /// The conversation's todo list, which `history` may no longer show.
    pub(crate) todo: Option<crate::agent::todo_carry::TodoList>,
}

/// What a surface keeps for a conversation: its size is what the registry
/// bounds. The gateway and the core keep a [`ConversationSnapshot`]; the
/// channel orchestrator keeps its own form of the same thing.
pub trait KeptContext {
    /// Approximate size in memory: the text it holds.
    fn size_bytes(&self) -> usize;
}

impl KeptContext for ConversationSnapshot {
    fn size_bytes(&self) -> usize {
        ConversationSnapshot::size_bytes(self)
    }
}

impl ConversationSnapshot {
    /// Approximate size in memory: the text it holds.
    #[must_use]
    pub fn size_bytes(&self) -> usize {
        let history: usize = self
            .history
            .iter()
            .map(|message| match message {
                ConversationMessage::Chat(chat) => chat.role.len() + chat.content.len(),
                ConversationMessage::AssistantToolCalls {
                    text,
                    tool_calls,
                    reasoning_content,
                } => {
                    text.as_ref().map_or(0, String::len)
                        + reasoning_content.as_ref().map_or(0, String::len)
                        + tool_calls
                            .iter()
                            .map(|call| call.id.len() + call.name.len() + call.arguments.len())
                            .sum::<usize>()
                }
                ConversationMessage::ToolResults(results) => results
                    .iter()
                    .map(|result| result.tool_call_id.len() + result.content.len())
                    .sum(),
            })
            .sum();
        let memory: usize = self
            .memory_overlay
            .preamble_messages()
            .iter()
            .map(|message| message.content.len())
            .sum();
        let tools: usize = self.loaded_tools.iter().map(String::len).sum();
        let todo = self.todo.as_ref().map_or(0, |list| list.note.len());
        history + memory + tools + todo
    }

    /// Number of messages in the snapshot's history.
    #[must_use]
    pub fn len(&self) -> usize {
        self.history.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.history.is_empty()
    }
}

struct StoredSnapshot<S> {
    stamp: String,
    snapshot: Arc<S>,
    bytes: usize,
}

struct Entry<S> {
    tracker: Arc<PrefixTracker>,
    snapshot: Option<StoredSnapshot<S>>,
    last_used: Instant,
}

/// The in-memory entries of the conversations one surface serves, each
/// holding what that surface keeps for a conversation (`S`).
pub struct ConversationContexts<S = ConversationSnapshot> {
    idle_ttl: Duration,
    max_snapshot_bytes: usize,
    entries: Mutex<HashMap<String, Entry<S>>>,
}

impl<S: KeptContext> Default for ConversationContexts<S> {
    fn default() -> Self {
        Self::new(DEFAULT_IDLE_TTL, DEFAULT_MAX_SNAPSHOT_BYTES)
    }
}

impl<S: KeptContext> ConversationContexts<S> {
    /// An idle time of zero keeps nothing from one use to the next.
    #[must_use]
    pub fn new(idle_ttl: Duration, max_snapshot_bytes: usize) -> Self {
        Self {
            idle_ttl,
            max_snapshot_bytes,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The bounds as the `[conversation_context]` section gives them:
    /// `idle_hours` and `max_mb`.
    pub fn configured(idle_hours: u32, max_mb: u32) -> Self {
        Self::new(
            Duration::from_secs(u64::from(idle_hours) * 3600),
            usize::try_from(max_mb)
                .unwrap_or(usize::MAX)
                .saturating_mul(1024 * 1024),
        )
    }

    /// The conversation's request record, created on first use. Every agent
    /// built for `conversation` gets the same one.
    pub fn prefix_tracker(&self, conversation: &str) -> Arc<PrefixTracker> {
        self.prefix_tracker_at(conversation, Instant::now())
    }

    fn prefix_tracker_at(&self, conversation: &str, now: Instant) -> Arc<PrefixTracker> {
        let mut entries = self.entries.lock();
        Arc::clone(&Self::touch(&mut entries, self.idle_ttl, conversation, now).tracker)
    }

    /// Drop the idle entries, then return `conversation`'s, used now.
    fn touch<'a>(
        entries: &'a mut HashMap<String, Entry<S>>,
        idle_ttl: Duration,
        conversation: &str,
        now: Instant,
    ) -> &'a mut Entry<S> {
        entries.retain(|_, entry| now.duration_since(entry.last_used) < idle_ttl);
        let entry = entries
            .entry(conversation.to_string())
            .or_insert_with(|| Entry {
                tracker: Arc::new(PrefixTracker::new()),
                snapshot: None,
                last_used: now,
            });
        entry.last_used = now;
        entry
    }

    /// Keep `snapshot` as the conversation's state. `stamp` names the state
    /// of the conversation's store it corresponds to, in whatever form the
    /// surface can compare later; it replaces any earlier snapshot.
    pub fn store_snapshot(&self, conversation: &str, stamp: &str, snapshot: S) {
        self.store_snapshot_at(conversation, stamp, snapshot, Instant::now());
    }

    fn store_snapshot_at(&self, conversation: &str, stamp: &str, snapshot: S, now: Instant) {
        let bytes = snapshot.size_bytes();
        let mut entries = self.entries.lock();
        Self::touch(&mut entries, self.idle_ttl, conversation, now).snapshot =
            Some(StoredSnapshot {
                stamp: stamp.to_string(),
                snapshot: Arc::new(snapshot),
                bytes,
            });

        // Over the limit: the least recently used snapshots go first. Their
        // request records stay; those are small.
        let held = |entries: &HashMap<String, Entry<S>>| -> usize {
            entries
                .values()
                .filter_map(|entry| entry.snapshot.as_ref())
                .map(|stored| stored.bytes)
                .sum()
        };
        while held(&entries) > self.max_snapshot_bytes {
            let Some(oldest) = entries
                .iter()
                .filter(|(_, entry)| entry.snapshot.is_some())
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = entries.get_mut(&oldest) {
                entry.snapshot = None;
            }
        }
    }

    /// The conversation's kept state, if it was stored for exactly `stamp`.
    /// Leaves it in place: every agent that opens the conversation at that
    /// state starts from the same snapshot.
    #[must_use]
    pub fn snapshot_at(&self, conversation: &str, stamp: &str) -> Option<Arc<S>> {
        self.snapshot_at_time(conversation, stamp, Instant::now())
    }

    fn snapshot_at_time(&self, conversation: &str, stamp: &str, now: Instant) -> Option<Arc<S>> {
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.last_used) < self.idle_ttl);
        let entry = entries.get_mut(conversation)?;
        let stored = entry
            .snapshot
            .as_ref()
            .filter(|stored| stored.stamp == stamp)?;
        let snapshot = Arc::clone(&stored.snapshot);
        entry.last_used = now;
        Some(snapshot)
    }

    /// The conversation's kept state whatever state of the store it was
    /// stored for: for a surface that checks it against the store itself,
    /// message by message, and keeps what the two share.
    #[must_use]
    pub fn latest_snapshot(&self, conversation: &str) -> Option<Arc<S>> {
        let now = Instant::now();
        let mut entries = self.entries.lock();
        entries.retain(|_, entry| now.duration_since(entry.last_used) < self.idle_ttl);
        let entry = entries.get_mut(conversation)?;
        let snapshot = Arc::clone(&entry.snapshot.as_ref()?.snapshot);
        entry.last_used = now;
        Some(snapshot)
    }

    /// Drop the conversation's kept state and leave its request record: the
    /// state no longer describes what the next request will be built from.
    pub fn drop_snapshot(&self, conversation: &str) {
        if let Some(entry) = self.entries.lock().get_mut(conversation) {
            entry.snapshot = None;
        }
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
    use zeroclaw_providers::ChatMessage;

    fn snapshot(text_bytes: usize) -> ConversationSnapshot {
        ConversationSnapshot {
            history: vec![ConversationMessage::Chat(ChatMessage::user(
                "x".repeat(text_bytes.saturating_sub("user".len())),
            ))],
            memory_overlay: MemoryOverlay::default(),
            breadcrumb: false,
            context_anchor: None,
            loaded_tools: Vec::new(),
            shake_note_pending: false,
            todo: None,
        }
    }

    #[test]
    fn every_agent_of_a_conversation_gets_the_same_tracker() {
        let contexts: ConversationContexts = ConversationContexts::default();
        let first = contexts.prefix_tracker("gw_a");
        let second = contexts.prefix_tracker("gw_a");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &contexts.prefix_tracker("gw_b")));
    }

    #[test]
    fn a_forgotten_conversation_starts_over() {
        let contexts: ConversationContexts = ConversationContexts::default();
        let before = contexts.prefix_tracker("gw_a");
        contexts.store_snapshot("gw_a", "1", snapshot(100));
        contexts.forget("gw_a");
        assert!(!Arc::ptr_eq(&before, &contexts.prefix_tracker("gw_a")));
        assert!(contexts.snapshot_at("gw_a", "1").is_none());
    }

    #[test]
    fn dropping_the_snapshot_keeps_the_request_record() {
        let contexts: ConversationContexts = ConversationContexts::default();
        let before = contexts.prefix_tracker("gw_a");
        contexts.store_snapshot("gw_a", "1", snapshot(100));
        contexts.drop_snapshot("gw_a");
        assert!(contexts.snapshot_at("gw_a", "1").is_none());
        assert!(Arc::ptr_eq(&before, &contexts.prefix_tracker("gw_a")));
        // Nothing to drop is fine.
        contexts.drop_snapshot("gw_unknown");
    }

    #[test]
    fn an_idle_entry_is_dropped_and_a_used_one_is_kept() {
        let contexts: ConversationContexts =
            ConversationContexts::new(Duration::from_secs(60), usize::MAX);
        let start = Instant::now();
        let idle = contexts.prefix_tracker_at("gw_idle", start);
        let used = contexts.prefix_tracker_at("gw_used", start);
        contexts.store_snapshot_at("gw_idle", "1", snapshot(100), start);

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
        assert!(
            contexts
                .snapshot_at_time("gw_idle", "1", much_later)
                .is_none()
        );
        assert!(!Arc::ptr_eq(
            &idle,
            &contexts.prefix_tracker_at("gw_idle", much_later)
        ));
    }

    #[test]
    fn an_idle_time_of_zero_keeps_nothing() {
        let contexts: ConversationContexts = ConversationContexts::new(Duration::ZERO, usize::MAX);
        let now = Instant::now();
        contexts.store_snapshot_at("gw_a", "1", snapshot(100), now);
        assert!(contexts.snapshot_at_time("gw_a", "1", now).is_none());
    }

    #[test]
    fn a_snapshot_is_handed_out_only_for_the_stamp_it_was_stored_under() {
        let contexts: ConversationContexts = ConversationContexts::default();
        assert!(contexts.snapshot_at("gw_a", "7").is_none());
        contexts.store_snapshot("gw_a", "7", snapshot(100));

        let first = contexts.snapshot_at("gw_a", "7").expect("same stamp");
        let again = contexts.snapshot_at("gw_a", "7").expect("still there");
        assert!(Arc::ptr_eq(&first, &again), "reading does not consume it");
        assert!(
            contexts.snapshot_at("gw_a", "8").is_none(),
            "store moved on"
        );
        assert!(
            contexts.snapshot_at("gw_b", "7").is_none(),
            "other conversation"
        );

        // A newer snapshot replaces the older one.
        contexts.store_snapshot("gw_a", "8", snapshot(200));
        assert!(contexts.snapshot_at("gw_a", "7").is_none());
        assert_eq!(
            contexts.snapshot_at("gw_a", "8").expect("new").size_bytes(),
            200
        );
    }

    #[test]
    fn over_the_size_limit_the_least_recently_used_snapshots_go_first() {
        let contexts: ConversationContexts =
            ConversationContexts::new(Duration::from_secs(3600), 250);
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        contexts.store_snapshot_at("gw_a", "1", snapshot(100), at(0));
        contexts.store_snapshot_at("gw_b", "1", snapshot(100), at(1));
        // `gw_a` is read after `gw_b` was stored, so `gw_b` is the older use.
        assert!(contexts.snapshot_at_time("gw_a", "1", at(2)).is_some());

        contexts.store_snapshot_at("gw_c", "1", snapshot(100), at(3));
        assert!(contexts.snapshot_at_time("gw_b", "1", at(4)).is_none());
        assert!(contexts.snapshot_at_time("gw_a", "1", at(4)).is_some());
        assert!(contexts.snapshot_at_time("gw_c", "1", at(4)).is_some());
        // The evicted conversation keeps its request record.
        assert_eq!(contexts.len(), 3);

        // One snapshot larger than the whole limit is not kept at all.
        contexts.store_snapshot_at("gw_d", "1", snapshot(300), at(5));
        assert!(contexts.snapshot_at_time("gw_d", "1", at(6)).is_none());
    }
}
