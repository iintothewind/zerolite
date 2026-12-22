//! The recalled-memory preambles a conversation has sent, kept beside its
//! history instead of in it.
//!
//! A turn that recalls memory sends its user message with a preamble in
//! front. The history keeps the message as the user wrote it: that is what
//! every store persists and every client replays. But the provider cached
//! the request with the preamble, so the next request has to repeat it byte
//! for byte or the cache ends at that message. The overlay is where the
//! preamble lives between requests: one entry per user message that was sent
//! with one, laid back over the history each time a request is built.
//!
//! An entry names its message by position and confirms it by content. Every
//! change to the history that moves messages tells the overlay how; an entry
//! whose message is no longer where it says is dropped, never moved to a
//! guess. Dropping costs one cache miss at that message and nothing else:
//! the history, which is what gets stored, never held the preamble.

use crate::agent::dispatcher::ToolDispatcher;
use crate::agent::turn::{MemoryPreamble, MemoryPreambleRow};
use sha2::{Digest, Sha256};
use zeroclaw_providers::{ChatMessage, ConversationMessage};

#[derive(Clone, Debug, PartialEq, Eq)]
struct OverlayEntry {
    /// Position of the user message in the history.
    index: usize,
    /// The exact block sent in front of the message.
    preamble: String,
    /// Fingerprints of the memory entries the block was rendered from.
    entries: Vec<u64>,
    /// Digest of the message's own content, to confirm `index`.
    canonical: [u8; 8],
}

/// See the module documentation. Entries ascend by position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryOverlay {
    entries: Vec<OverlayEntry>,
}

fn digest(content: &str) -> [u8; 8] {
    let hash = Sha256::digest(content.as_bytes());
    let mut head = [0u8; 8];
    head.copy_from_slice(&hash[..8]);
    head
}

fn user_message(history: &[ConversationMessage], index: usize) -> Option<&ChatMessage> {
    match history.get(index) {
        Some(ConversationMessage::Chat(message)) if message.role == "user" => Some(message),
        _ => None,
    }
}

impl MemoryOverlay {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The preambles as messages, for a token estimate of what the overlay
    /// adds to a request.
    #[must_use]
    pub fn preamble_messages(&self) -> Vec<ChatMessage> {
        self.entries
            .iter()
            .map(|entry| ChatMessage::user(entry.preamble.clone()))
            .collect()
    }

    /// Record that the user message at `index` was sent with `preamble` in
    /// front. Refused, leaving the overlay as it was, when no user message
    /// is there or the message already has an entry.
    pub fn record(
        &mut self,
        history: &[ConversationMessage],
        index: usize,
        preamble: String,
        entries: Vec<u64>,
    ) -> bool {
        let Some(message) = user_message(history, index) else {
            return false;
        };
        let at = self.entries.partition_point(|entry| entry.index < index);
        if self
            .entries
            .get(at)
            .is_some_and(|entry| entry.index == index)
        {
            return false;
        }
        self.entries.insert(
            at,
            OverlayEntry {
                index,
                preamble,
                entries,
                canonical: digest(&message.content),
            },
        );
        true
    }

    /// The preamble the message at `index` is sent with, if it has one.
    #[must_use]
    pub fn preamble_at(&self, index: usize) -> Option<&str> {
        self.entries
            .binary_search_by_key(&index, |entry| entry.index)
            .ok()
            .map(|at| self.entries[at].preamble.as_str())
    }

    /// Whether the message at `index` has an entry.
    #[must_use]
    pub fn covers(&self, index: usize) -> bool {
        self.entries
            .binary_search_by_key(&index, |entry| entry.index)
            .is_ok()
    }

    /// Replace the whole overlay: the history was rebuilt, and `rows` says
    /// where in it each surviving preamble's message now is.
    pub fn replace(
        &mut self,
        history: &[ConversationMessage],
        rows: impl IntoIterator<Item = (usize, MemoryPreambleRow)>,
    ) {
        self.entries.clear();
        for (index, row) in rows {
            self.record(history, index, row.preamble, row.entries);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Whether a preamble on a message at `start` or later ends with
    /// `suffix`: what a cut at `start` is about to take with it.
    #[must_use]
    pub fn holds_suffix_from(&self, start: usize, suffix: &str) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.index >= start && entry.preamble.ends_with(suffix))
    }

    /// The history was cut at `start`: every message from there on is gone.
    pub fn truncate(&mut self, start: usize) {
        self.entries.retain(|entry| entry.index < start);
    }

    /// The history changed at its front (turns dropped, a breadcrumb or the
    /// system prompt inserted) and its tail is the tail it had when it was
    /// `old_len` long. An entry whose message was dropped leaves with it.
    pub fn realign_to_tail(&mut self, old_len: usize, history: &[ConversationMessage]) {
        let new_len = history.len();
        self.remap(history, |index| {
            (index + new_len)
                .checked_sub(old_len)
                .filter(|&at| at < new_len)
        });
    }

    /// Messages moved: `position` gives each entry's old position its new
    /// one, or `None` when the message is gone. An entry is kept only where
    /// its message is confirmed at the new position.
    pub fn remap(
        &mut self,
        history: &[ConversationMessage],
        position: impl Fn(usize) -> Option<usize>,
    ) {
        self.entries.retain_mut(|entry| {
            let Some(at) = position(entry.index) else {
                return false;
            };
            entry.index = at;
            user_message(history, at)
                .is_some_and(|message| digest(&message.content) == entry.canonical)
        });
        self.entries.sort_by_key(|entry| entry.index);
        self.entries.dedup_by_key(|entry| entry.index);
    }

    /// Messages from `start` on were rewritten in place, none added or
    /// removed. Their entries stay with them.
    pub fn accept_rewrite_from(&mut self, start: usize, history: &[ConversationMessage]) {
        self.entries.retain_mut(|entry| {
            if entry.index < start {
                return true;
            }
            match user_message(history, entry.index) {
                Some(message) => {
                    entry.canonical = digest(&message.content);
                    true
                }
                None => false,
            }
        });
    }

    /// The provider messages of `history` with every preamble back in front
    /// of its message, and where those messages are in the result.
    ///
    /// An entry whose message is not confirmed at its position is dropped
    /// here, with a warning: some change to the history did not tell the
    /// overlay. The request goes out without that preamble.
    pub fn provider_messages(
        &mut self,
        history: &[ConversationMessage],
        dispatcher: &dyn ToolDispatcher,
    ) -> (Vec<ChatMessage>, Option<MemoryPreamble>) {
        if self.entries.is_empty() {
            return (dispatcher.to_provider_messages(history), None);
        }
        let before = self.entries.len();
        self.entries.retain(|entry| {
            user_message(history, entry.index)
                .is_some_and(|message| digest(&message.content) == entry.canonical)
        });

        let mut messages = Vec::with_capacity(history.len());
        let mut rows = Vec::with_capacity(self.entries.len());
        let mut kept = Vec::with_capacity(self.entries.len());
        let mut pending = std::mem::take(&mut self.entries).into_iter().peekable();
        for (index, message) in history.iter().enumerate() {
            let at = messages.len();
            messages.extend(dispatcher.to_provider_messages(std::slice::from_ref(message)));
            let Some(entry) = pending.next_if(|entry| entry.index == index) else {
                continue;
            };
            // A chat message converts to itself. Anything else here means the
            // dispatcher reshaped it, and the preamble has no row to sit on.
            if messages.len() != at + 1 || messages[at].role != "user" {
                continue;
            }
            messages[at].content.insert_str(0, &entry.preamble);
            rows.push(MemoryPreambleRow {
                preamble: entry.preamble.clone(),
                index: at,
                entries: entry.entries.clone(),
            });
            kept.push(entry);
        }
        self.entries = kept;

        if self.entries.len() != before {
            ::zeroclaw_log::record!(
                WARN,
                ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Note)
                    .with_category(::zeroclaw_log::EventCategory::Agent)
                    .with_attrs(::serde_json::json!({
                        "dropped": before - self.entries.len(),
                        "kept": self.entries.len(),
                    })),
                "memory preambles dropped: their messages are no longer where they were sent"
            );
        }
        let memory = (!rows.is_empty()).then_some(MemoryPreamble {
            rows,
            pending_note: None,
        });
        (messages, memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::dispatcher::{NativeToolDispatcher, XmlToolDispatcher};
    use zeroclaw_providers::{ToolCall, ToolResultMessage};

    fn chat(message: ChatMessage) -> ConversationMessage {
        ConversationMessage::Chat(message)
    }

    fn tool_round() -> [ConversationMessage; 2] {
        [
            ConversationMessage::AssistantToolCalls {
                text: None,
                tool_calls: vec![
                    ToolCall {
                        id: "a".into(),
                        name: "shell".into(),
                        arguments: "{}".into(),
                        extra_content: None,
                    },
                    ToolCall {
                        id: "b".into(),
                        name: "shell".into(),
                        arguments: "{}".into(),
                        extra_content: None,
                    },
                ],
                reasoning_content: None,
            },
            ConversationMessage::ToolResults(vec![
                ToolResultMessage {
                    attachments: Vec::new(),
                    tool_call_id: "a".into(),
                    content: "one".into(),
                    tool_name: "shell".into(),
                },
                ToolResultMessage {
                    attachments: Vec::new(),
                    tool_call_id: "b".into(),
                    content: "two".into(),
                    tool_name: "shell".into(),
                },
            ]),
        ]
    }

    /// system, turn one (with a two-call tool round), turn two.
    fn history() -> Vec<ConversationMessage> {
        let [calls, results] = tool_round();
        vec![
            chat(ChatMessage::system("sys")),
            chat(ChatMessage::user("first")),
            calls,
            results,
            chat(ChatMessage::assistant("done")),
            chat(ChatMessage::user("second")),
            chat(ChatMessage::assistant("ok")),
        ]
    }

    #[test]
    fn an_empty_overlay_changes_nothing() {
        let history = history();
        let mut overlay = MemoryOverlay::default();
        let (messages, memory) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(
            messages
                .iter()
                .map(|m| (&m.role, &m.content))
                .collect::<Vec<_>>(),
            NativeToolDispatcher
                .to_provider_messages(&history)
                .iter()
                .map(|m| (&m.role, &m.content))
                .collect::<Vec<_>>()
        );
        assert!(memory.is_none());
    }

    #[test]
    fn preambles_go_back_in_front_of_their_messages_and_nowhere_else() {
        let history = history();
        let mut overlay = MemoryOverlay::default();
        assert!(overlay.record(&history, 1, "[m1]\n\n".into(), vec![1]));
        assert!(overlay.record(&history, 5, "[m2]\n\n".into(), vec![2, 3]));

        // Native tools: the two-result round is two provider rows, so the
        // second turn's user message is row 6, not 5.
        let plain = NativeToolDispatcher.to_provider_messages(&history);
        let (messages, memory) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(messages.len(), plain.len());
        for (row, (with, without)) in messages.iter().zip(&plain).enumerate() {
            assert_eq!(with.role, without.role);
            match row {
                1 => assert_eq!(with.content, "[m1]\n\nfirst"),
                6 => assert_eq!(with.content, "[m2]\n\nsecond"),
                _ => assert_eq!(with.content, without.content),
            }
        }
        let rows = memory.expect("two rows carry a preamble").rows;
        assert_eq!(
            rows.iter()
                .map(|row| (row.index, row.preamble.as_str(), row.entries.clone()))
                .collect::<Vec<_>>(),
            vec![(1, "[m1]\n\n", vec![1]), (6, "[m2]\n\n", vec![2, 3])]
        );

        // Prompt-mode tools render the round as one row.
        let (messages, memory) = overlay.provider_messages(&history, &XmlToolDispatcher);
        assert_eq!(messages[5].content, "[m2]\n\nsecond");
        assert_eq!(
            memory
                .expect("rows")
                .rows
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            vec![1, 5]
        );
        // The history itself never holds a preamble.
        assert!(matches!(&history[1], ConversationMessage::Chat(m) if m.content == "first"));
    }

    #[test]
    fn only_a_user_message_takes_a_preamble_and_only_once() {
        let history = history();
        let mut overlay = MemoryOverlay::default();
        assert!(!overlay.record(&history, 0, "p".into(), vec![]), "system");
        assert!(
            !overlay.record(&history, 3, "p".into(), vec![]),
            "tool results"
        );
        assert!(
            !overlay.record(&history, 4, "p".into(), vec![]),
            "assistant"
        );
        assert!(
            !overlay.record(&history, 99, "p".into(), vec![]),
            "past the end"
        );
        assert!(overlay.record(&history, 5, "p".into(), vec![]));
        assert!(!overlay.record(&history, 5, "q".into(), vec![]), "second");
        assert_eq!(overlay.len(), 1);
        assert!(overlay.covers(5) && !overlay.covers(1));
    }

    #[test]
    fn a_front_trim_keeps_the_entries_of_the_turns_that_stay() {
        let mut history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 1, "[m1]\n\n".into(), vec![1]);
        overlay.record(&history, 5, "[m2]\n\n".into(), vec![2]);

        // Turn one is dropped and a breadcrumb goes in after the system prompt.
        let old_len = history.len();
        history.drain(1..5);
        history.insert(1, chat(ChatMessage::user("[earlier turns were trimmed]")));
        overlay.realign_to_tail(old_len, &history);

        let (messages, memory) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(messages[1].content, "[earlier turns were trimmed]");
        assert_eq!(messages[2].content, "[m2]\n\nsecond");
        assert_eq!(memory.expect("one row").rows.len(), 1);
        assert_eq!(overlay.len(), 1);
    }

    #[test]
    fn inserting_the_system_prompt_shifts_every_entry() {
        let mut history = history();
        history.remove(0);
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 0, "[m1]\n\n".into(), vec![1]);
        overlay.record(&history, 4, "[m2]\n\n".into(), vec![2]);

        let old_len = history.len();
        history.insert(0, chat(ChatMessage::system("sys")));
        overlay.realign_to_tail(old_len, &history);
        assert!(overlay.covers(1) && overlay.covers(5));
    }

    #[test]
    fn dropping_the_tool_rounds_moves_entries_to_their_messages() {
        let mut history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 1, "[m1]\n\n".into(), vec![1]);
        overlay.record(&history, 5, "[m2]\n\n".into(), vec![2]);

        let is_chat: Vec<bool> = history
            .iter()
            .map(|m| matches!(m, ConversationMessage::Chat(_)))
            .collect();
        history.retain(|m| matches!(m, ConversationMessage::Chat(_)));
        overlay.remap(&history, |index| {
            is_chat[index].then(|| is_chat[..index].iter().filter(|kept| **kept).count())
        });

        let (messages, _) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(messages[1].content, "[m1]\n\nfirst");
        assert_eq!(messages[3].content, "[m2]\n\nsecond");
    }

    #[test]
    fn a_cut_history_loses_the_entries_past_the_cut() {
        let history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 1, "[m1]\n\n".into(), vec![1]);
        overlay.record(&history, 5, "[m2]\n\n".into(), vec![2]);
        overlay.truncate(5);
        assert!(overlay.covers(1) && !overlay.covers(5));
        overlay.clear();
        assert!(overlay.is_empty());
    }

    #[test]
    fn an_entry_whose_message_moved_unannounced_is_dropped_not_guessed() {
        let mut history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 1, "[m1]\n\n".into(), vec![1]);
        overlay.record(&history, 5, "[m2]\n\n".into(), vec![2]);

        // Nobody told the overlay: position 5 now holds another message, and
        // an identical "second" sits one further on.
        history.insert(5, chat(ChatMessage::user("an unrelated message")));
        let (messages, memory) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(messages[1].content, "[m1]\n\nfirst");
        assert_eq!(messages[6].content, "an unrelated message");
        assert_eq!(messages[7].content, "second");
        assert_eq!(memory.expect("one row").rows.len(), 1);
        assert_eq!(overlay.len(), 1, "the unconfirmed entry is gone for good");
    }

    #[test]
    fn a_message_rewritten_in_place_keeps_its_preamble() {
        let mut history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 5, "[m2]\n\n".into(), vec![2]);
        history[5] = chat(ChatMessage::user("second, image removed"));
        overlay.accept_rewrite_from(5, &history);
        let (messages, _) = overlay.provider_messages(&history, &NativeToolDispatcher);
        assert_eq!(messages[6].content, "[m2]\n\nsecond, image removed");
    }

    #[test]
    fn a_rebuilt_history_takes_its_rows_from_the_caller() {
        let history = history();
        let mut overlay = MemoryOverlay::default();
        overlay.record(&history, 1, "[old]\n\n".into(), vec![9]);
        let row = |preamble: &str| MemoryPreambleRow {
            preamble: preamble.into(),
            index: 0,
            entries: vec![7],
        };
        // Position 4 is an assistant message: that row is not recorded.
        overlay.replace(&history, [(5, row("[m2]\n\n")), (4, row("[bad]\n\n"))]);
        assert!(overlay.covers(5) && !overlay.covers(1) && !overlay.covers(4));
        assert_eq!(overlay.len(), 1);
    }
}
