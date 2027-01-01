//! Trait abstraction for session persistence backends.

use chrono::{DateTime, Utc};
use zeroclaw_api::model_provider::ChatMessage;

/// One persisted message with the optional `created_at` the backend
/// stamped on it. Backends without a per-row time return `None`.
#[derive(Debug, Clone)]
pub struct TimestampedMessage {
    pub message: ChatMessage,
    pub created_at: Option<DateTime<Utc>>,
}

/// Metadata about a persisted session.
#[derive(Debug, Clone)]
pub struct SessionMetadata {
    /// Session key (e.g. `telegram_user123`).
    pub key: String,
    /// Optional human-readable name (e.g. `eyrie-commander-briefing`).
    pub name: Option<String>,
    /// When the session was first created.
    pub created_at: DateTime<Utc>,
    /// When the last message was appended.
    pub last_activity: DateTime<Utc>,
    /// Total number of messages in the session.
    pub message_count: usize,
    /// Alias of the agent that owned this session (HashMap key in
    /// `config.agents`). `None` for sessions persisted before per-agent
    /// attribution landed, or for backends that don't track it.
    pub agent_alias: Option<String>,
    /// Dotted ChannelRef the session belongs to (`<type>.<alias>`,
    /// e.g. `discord.clamps`). `None` for non-channel sessions (CLI,
    /// internal cron runs) or backends without routing columns.
    pub channel_id: Option<String>,
    /// Platform-side room / thread identifier (Discord channel id,
    /// Matrix room id, Slack thread ts, ...). `None` for direct messages
    /// or backends that don't track it.
    pub room_id: Option<String>,
    /// Inbound sender id verbatim (Discord username, phone number, ...).
    /// Not an FK — sessions can survive deletion of the upstream user.
    pub sender_id: Option<String>,
    /// Stable id of the authenticated principal that created the session
    /// (RFC 7141). `None` for sessions persisted before principal-keying
    /// landed, channel-originated sessions, or backends without the column.
    pub principal_id: Option<String>,
}

/// Structured routing context recorded alongside a session. Mirrors the
/// `ChannelMessage` fields the orchestrator uses to compose
/// `conversation_history_key` so the session row can be queried by
/// channel / room / sender without re-parsing the synthetic key.
#[derive(Debug, Clone, Default)]
pub struct SessionContext<'a> {
    /// `<type>.<alias>` ChannelRef (`discord.clamps`).
    pub channel_id: Option<&'a str>,
    /// Platform-side room / thread id.
    pub room_id: Option<&'a str>,
    /// Inbound sender id (channel-native username, phone, ...).
    pub sender_id: Option<&'a str>,
}

/// Query parameters for listing sessions.
#[derive(Debug, Clone, Default)]
pub struct SessionQuery {
    /// Keyword to search in session messages (FTS5 if available).
    pub keyword: Option<String>,
    /// Maximum number of sessions to return.
    pub limit: Option<usize>,
}

/// What a persisted transcript row is. `User`/`Assistant`/`Runtime` are the
/// chat rows: `load` and `load_context` return exactly these. `Step`,
/// `ToolCall` and `ToolResult` are the tool loop's record; they are read by
/// the dashboard and the session tools and never enter a restored context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKind {
    User,
    Assistant,
    Runtime,
    Step,
    ToolCall,
    ToolResult,
}

impl RowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Runtime => "runtime",
            Self::Step => "step",
            Self::ToolCall => "tool_call",
            Self::ToolResult => "tool_result",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "runtime" => Self::Runtime,
            "step" => Self::Step,
            "tool_call" => Self::ToolCall,
            "tool_result" => Self::ToolResult,
            _ => return None,
        })
    }

    /// Kind for a row written through `append(&ChatMessage)`: "user" → User,
    /// "assistant" → Assistant, anything else (system, tool, unknown) → Runtime.
    pub fn from_role(role: &str) -> Self {
        match role {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            _ => Self::Runtime,
        }
    }

    pub fn is_chat(self) -> bool {
        matches!(self, Self::User | Self::Assistant | Self::Runtime)
    }
}

/// One row a turn adds. `role` is the provider role the row had in the
/// agent's history ("user", "assistant", "tool").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptRow {
    pub kind: RowKind,
    pub role: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
    /// The model's reasoning, on the first row its response wrote; `None` on
    /// that response's other rows and on rows no model wrote.
    pub reasoning_content: Option<String>,
}

/// A persisted row read back. `content` is empty and `content_bytes` is the
/// stored size when the reader asked for tool output to be omitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRow {
    pub message_id: i64,
    /// Dense per-session turn number from 1; 0 when the backend has none.
    pub turn: i64,
    pub kind: RowKind,
    pub role: String,
    pub content: String,
    pub content_bytes: usize,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
    pub reasoning_content: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
}

impl StoredRow {
    /// A row from a backend without row ids or turns (`load()` fallback).
    fn from_chat(message: ChatMessage) -> Self {
        Self {
            message_id: 0,
            turn: 0,
            kind: RowKind::from_role(&message.role),
            content_bytes: message.content.len(),
            role: message.role,
            content: message.content,
            tool_name: None,
            tool_call_id: None,
            reasoning_content: message.reasoning_content,
            created_at: None,
        }
    }
}

/// What `append_turn` wrote. Every field is `None` on a backend without row ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendedTurn {
    pub turn: Option<i64>,
    /// Id of the first row written; rows of one turn get consecutive ids.
    pub first_message_id: Option<i64>,
    pub last_message_id: Option<i64>,
}

/// The newest rows of a session plus how many rows matched the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptTail {
    pub rows: Vec<StoredRow>,
    pub total: usize,
}

/// One full-text hit inside a persisted message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHit {
    /// `sessions.id`, which is also the `sessions_fts` rowid.
    pub message_id: i64,
    /// Session that owns the message.
    pub session_key: String,
    /// Message role (`user`, `assistant`, ...).
    pub role: String,
    /// What the row is.
    pub kind: RowKind,
    /// Turn the row belongs to; 0 when unknown.
    pub turn: i64,
    /// Tool name on `tool_call`/`tool_result` rows.
    pub tool_name: Option<String>,
    /// Excerpt around the match, terms wrapped in `<b>…</b>`.
    pub snippet: String,
    /// Raw `created_at` text from the sessions row.
    pub created_at: String,
    /// Rows after this one in the search order with the same kind, tool name
    /// and content. They are not hits of their own. Counted among the rows
    /// the search read, so a lower bound.
    pub duplicates: usize,
    /// The match is in the row's stored reasoning, not its content; the
    /// snippet is of the reasoning.
    pub in_reasoning: bool,
}

/// How a message search reads its keyword and orders its hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageMatch {
    /// Each whitespace-separated term as written, any term matching, newest
    /// first.
    Exact,
    /// The keyword's two-character terms (`session_fts::recall_terms`), any
    /// term matching, best BM25 rank first.
    Approximate,
}

/// Keyword query for message-level session search.
#[derive(Debug, Clone)]
pub struct MessageQuery {
    /// Keywords matched against message content.
    pub keyword: String,
    /// When set, only messages in this session are returned.
    pub session_key: Option<String>,
    /// Maximum number of message hits, one per distinct message. Backends choose a default when absent.
    pub limit: Option<usize>,
    /// When set with [`Self::owner_channel_ids`], restrict hits to sessions
    /// owned by this agent alias and/or those channel ids. When both this
    /// and `owner_channel_ids` are empty, no ownership filter is applied.
    pub owner_agent_alias: Option<String>,
    /// Channel refs (`<type>.<alias>`) whose sessions are visible alongside
    /// [`Self::owner_agent_alias`].
    pub owner_channel_ids: Vec<String>,
    /// How `keyword` is matched and how hits are ordered.
    pub mode: MessageMatch,
    /// Rows written by these tools (`tool_call` and `tool_result`) are never
    /// returned.
    pub exclude_tools: Vec<String>,
    /// Only chat rows (`RowKind::is_chat`: `user`, `assistant`, `runtime`)
    /// are returned; `step`, `tool_call` and `tool_result` rows are left out.
    pub chat_only: bool,
    /// Match the rows' stored reasoning as well as their content.
    pub include_reasoning: bool,
}

/// Which row kinds a paged message search returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageKindFilter {
    /// Every row kind.
    All,
    /// Chat rows only (`user`, `assistant`, `runtime`).
    ChatOnly,
    /// Tool rows only (`step`, `tool_call`, `tool_result`).
    ToolsOnly,
}

/// Order of a paged message search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageOrder {
    /// Best FTS5 rank first, newest first among equals.
    Relevance,
    /// Highest row id (latest written) first.
    Newest,
    /// Lowest row id (earliest written) first.
    Oldest,
    /// Largest content in bytes first.
    Largest,
}

/// Keyword query for one page of message search results.
#[derive(Debug, Clone)]
pub struct MessagePageQuery {
    /// Keywords matched against message content.
    pub keyword: String,
    /// How `keyword` is matched.
    pub mode: MessageMatch,
    /// Sessions whose metadata agent_alias is one of these, or whose channel_id
    /// is one of `owner_channel_ids`. Both empty: no ownership filter.
    pub owner_agent_aliases: Vec<String>,
    pub owner_channel_ids: Vec<String>,
    /// Which row kinds are returned.
    pub kinds: MessageKindFilter,
    /// Order of the hits.
    pub order: MessageOrder,
    /// Hits per page.
    pub limit: usize,
    /// Hits skipped before the page.
    pub offset: usize,
}

/// One page of message search hits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessagePage {
    pub hits: Vec<MessageHit>,
    /// Whether another page follows.
    pub has_more: bool,
}

/// A caller-owned, synchronous authority hold. Storage knows no runtime policy.
pub trait SessionEffectGuard {}
impl<T> SessionEffectGuard for T {}

pub type SessionEffectAuthorization<'a> =
    dyn Fn(Option<&str>) -> std::io::Result<Box<dyn SessionEffectGuard + 'a>> + 'a;

/// Outcome of a conditional stale-state settlement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleSettlement {
    /// The observed `running` row was cleared.
    Settled,
    /// The row already moved to another turn; nothing was written.
    Superseded,
    /// The backend cannot settle conditionally, so nothing was written.
    Unsupported,
}

/// Trait for session persistence backends shared across async tasks.
pub trait SessionBackend: Send + Sync {
    /// Load all messages for a session. Returns empty vec if session doesn't exist.
    /// Chat-kind rows only; tool rows are read through
    /// `load_turn_page`/`load_tail`/`load_around`.
    fn load(&self, session_key: &str) -> Vec<ChatMessage>;

    /// Like `load`, but distinguishes an unreadable transcript from a genuinely
    /// missing/empty session. `Ok(vec)` is the verified durable transcript
    /// (empty means no session), `Err` means the transcript could not be read
    /// or parsed and must not be treated as empty. The default impl
    /// delegates to `load` and never errors; backends that can detect read
    /// failures (JSONL) override this so callers can fail closed instead of
    /// seeding a new-message-only cache over an existing transcript.
    fn try_load(&self, session_key: &str) -> std::io::Result<Vec<ChatMessage>> {
        Ok(self.load(session_key))
    }

    /// Same as `load`, but each row carries its persisted `created_at`
    /// when the backend has one. The default falls back to `load` without
    /// timestamps.
    fn load_with_timestamps(&self, session_key: &str) -> Vec<TimestampedMessage> {
        self.load(session_key)
            .into_iter()
            .map(|message| TimestampedMessage {
                message,
                created_at: None,
            })
            .collect()
    }

    /// Append a single message to a session.
    fn append(&self, session_key: &str, message: &ChatMessage) -> std::io::Result<()>;

    /// Append one finished turn as a block of rows. `rows` must not be empty
    /// (`Err(InvalidInput)`); `Ok(None)` when the session no longer exists, in
    /// which case nothing is written and no session row is recreated (the same
    /// delete race `replace_conversation_state_if_exists` closes).
    fn append_turn(
        &self,
        session_key: &str,
        rows: &[TranscriptRow],
    ) -> std::io::Result<Option<AppendedTurn>> {
        if rows.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "append_turn needs at least one row",
            ));
        }
        if !self.session_exists(session_key) {
            return Ok(None);
        }
        for row in rows.iter().filter(|row| row.kind.is_chat()) {
            self.append(
                session_key,
                &ChatMessage {
                    role: row.role.clone(),
                    content: row.content.clone(),
                    reasoning_content: None,
                },
            )?;
        }
        Ok(Some(AppendedTurn {
            turn: None,
            first_message_id: None,
            last_message_id: None,
        }))
    }

    /// The rows a restored agent is seeded from: chat-kind rows from the
    /// recorded context start on.
    fn load_context(&self, session_key: &str) -> std::io::Result<Vec<ChatMessage>> {
        self.try_load(session_key)
    }

    /// Record the agent's post-turn context: its newest `retained_chat_rows`
    /// chat-kind rows are the context, older rows stay history only. Also
    /// records `breadcrumb_present` (same fact as
    /// `set_session_trim_breadcrumb`). `Ok(false)` when the session no longer
    /// exists. The default records the breadcrumb only.
    fn set_context_start(
        &self,
        session_key: &str,
        _retained_chat_rows: usize,
        breadcrumb_present: bool,
    ) -> std::io::Result<bool> {
        if !self.session_exists(session_key) {
            return Ok(false);
        }
        self.set_session_trim_breadcrumb(session_key, breadcrumb_present)?;
        Ok(true)
    }

    /// Greatest row id in the session, `None` when empty or when the backend
    /// has no row ids.
    fn last_message_id(&self, _session_key: &str) -> Option<i64> {
        None
    }

    /// The arguments of the session's newest `limit` calls of `tool_name`,
    /// newest first. The default, for a backend that keeps no tool rows, is
    /// none.
    fn recent_tool_calls(
        &self,
        _session_key: &str,
        _tool_name: &str,
        _limit: usize,
    ) -> Vec<String> {
        Vec::new()
    }

    /// The rows of the newest `turns` turns with `turn < before_turn` (every
    /// turn when `before_turn` is `None`), in id order. `tool_result` content
    /// is replaced by "" unless `include_tool_output`. The default returns
    /// every `load()` row (ids/turns 0), paging ignored.
    fn load_turn_page(
        &self,
        session_key: &str,
        _before_turn: Option<i64>,
        _turns: usize,
        _include_tool_output: bool,
    ) -> Vec<StoredRow> {
        self.load(session_key)
            .into_iter()
            .map(StoredRow::from_chat)
            .collect()
    }

    /// One row with its full content.
    fn load_message(&self, _session_key: &str, _message_id: i64) -> Option<StoredRow> {
        None
    }

    /// Session that owns row `message_id`. `None` when no such row exists or the
    /// backend has no row ids.
    fn session_key_of_message(&self, _message_id: i64) -> Option<String> {
        None
    }

    /// The newest `limit` rows (chat kinds only unless `include_tools`) plus
    /// the total count under the same filter.
    fn load_tail(&self, session_key: &str, limit: usize, _include_tools: bool) -> TranscriptTail {
        let messages = self.load(session_key);
        let total = messages.len();
        let rows = messages
            .into_iter()
            .skip(total.saturating_sub(limit))
            .map(StoredRow::from_chat)
            .collect();
        TranscriptTail { rows, total }
    }

    /// Replace the entire transcript for `session_key` with `messages`
    /// (atomic where the backend supports it). Used after durable history
    /// trim so reload/reconnect cannot resurrect dropped turns.
    ///
    /// Returns the number of messages written. Default: clear then append.
    fn replace_messages(
        &self,
        session_key: &str,
        messages: &[ChatMessage],
    ) -> std::io::Result<usize> {
        let _ = self.clear_messages(session_key)?;
        for message in messages {
            self.append(session_key, message)?;
        }
        Ok(messages.len())
    }

    /// Append under the storage mutation boundary, resolving its current owner
    /// there. Retain authorization through commit and the synchronous live-cache
    /// effect. Unsupported stores fail closed; `committed` must not reenter storage.
    fn append_authorized(
        &self,
        _session_key: &str,
        _message: &ChatMessage,
        _authorize: &SessionEffectAuthorization<'_>,
        _committed: &mut dyn FnMut(),
    ) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "guarded session append unsupported",
        ))
    }

    /// Rename an existing row under its mutation lock and current owner lease.
    fn set_session_name_authorized(
        &self,
        _session_key: &str,
        _name: &str,
        _authorize: &SessionEffectAuthorization<'_>,
    ) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "guarded session rename unsupported",
        ))
    }

    /// Remove the last message from a session. Returns `true` if a message was removed.
    fn remove_last(&self, session_key: &str) -> std::io::Result<bool>;

    /// Replace a session's entire durable transcript with `messages`. Used to
    /// keep the canonical stored history in sync with a caller-owned buffer
    /// that trimmed or rewrote turns in place (e.g. history-budget
    /// enforcement), rather than appending on top of a now-stale transcript.
    /// The default clears the session (`clear_messages`) and re-appends
    /// every message through the required `append` primitive, so every
    /// backend gets real replacement semantics — a backend that never
    /// overrides this does not silently drop the caller's authoritative
    /// trimmed history. It is O(n) calls and not atomic; backends with a
    /// native batch/transactional rewrite (JSONL, SQLite) override this.
    fn rewrite_messages(&self, session_key: &str, messages: &[ChatMessage]) -> std::io::Result<()> {
        self.clear_messages(session_key)?;
        for message in messages {
            self.append(session_key, message)?;
        }
        Ok(())
    }

    fn update_last(&self, session_key: &str, message: &ChatMessage) -> std::io::Result<bool> {
        if self.remove_last(session_key)? {
            self.append(session_key, message)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// List all session keys.
    fn list_sessions(&self) -> Vec<String>;

    /// List sessions with metadata.
    fn list_sessions_with_metadata(&self) -> Vec<SessionMetadata> {
        // Default: construct metadata from messages (backends can override for efficiency)
        self.list_sessions()
            .into_iter()
            .map(|key| {
                let messages = self.load(&key);
                SessionMetadata {
                    key,
                    name: None,
                    created_at: Utc::now(),
                    last_activity: Utc::now(),
                    message_count: messages.len(),
                    agent_alias: None,
                    channel_id: None,
                    room_id: None,
                    sender_id: None,
                    principal_id: None,
                }
            })
            .collect()
    }

    /// Compact a session file (remove duplicates/corruption). No-op by default.
    fn compact(&self, _session_key: &str) -> std::io::Result<()> {
        Ok(())
    }

    /// Remove sessions that haven't been active within the given TTL hours.
    fn cleanup_stale(&self, _ttl_hours: u32) -> std::io::Result<usize> {
        Ok(0)
    }

    /// Search sessions by keyword. Default returns empty (backends with FTS override).
    fn search(&self, _query: &SessionQuery) -> Vec<SessionMetadata> {
        Vec::new()
    }

    /// Search individual messages by keyword. Default returns empty
    /// (backends with FTS override). A blank keyword returns empty, never
    /// every row. Rows repeating an earlier hit's kind, tool name and content
    /// are counted in that hit's `duplicates` instead of being returned.
    fn search_messages(&self, _query: &MessageQuery) -> Vec<MessageHit> {
        Vec::new()
    }

    /// One page of message hits. Default returns an empty page (backends
    /// with FTS override). A blank keyword returns an empty page. Rows with
    /// the same kind, tool name and content are folded into one hit (the
    /// newest row) and the others are counted in its `duplicates`;
    /// `offset`/`limit` count folded hits.
    fn search_message_page(&self, _query: &MessagePageQuery) -> MessagePage {
        MessagePage::default()
    }

    /// Window of `before`/`after` rows around `message_id` within
    /// `session_key`, the anchor always included; other tool rows only with
    /// `include_tools`. The `user` row of the anchor's turn is prepended when
    /// it is older than the window, except with `before` and `after` both 0,
    /// which return the anchor alone. Default returns empty: only backends with
    /// stable message ids can honor the anchor.
    fn load_around(
        &self,
        _session_key: &str,
        _message_id: i64,
        _before: usize,
        _after: usize,
        _include_tools: bool,
    ) -> Vec<StoredRow> {
        Vec::new()
    }

    /// Whether `search_messages` and `load_around` answer from stable row ids
    /// (FTS + anchored reads). Only such a backend can hand a trimmed-away row
    /// back to the agent's session tools. Default `false`.
    fn supports_anchored_history(&self) -> bool {
        false
    }

    fn clear_messages(&self, session_key: &str) -> std::io::Result<usize> {
        let mut count = 0;
        while self.remove_last(session_key)? {
            count += 1;
        }
        Ok(count)
    }

    /// Delete all messages for a session. Returns `true` if the session existed.
    fn delete_session(&self, _session_key: &str) -> std::io::Result<bool> {
        Ok(false)
    }

    /// Delete every row of turn `turn` (user row included) from `session_key`.
    /// Returns the number of rows removed; 0 when the session or the turn does
    /// not exist. Backends without turn numbers return `Unsupported`.
    fn delete_turn(&self, _session_key: &str, _turn: i64) -> std::io::Result<usize> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "turn deletion unsupported",
        ))
    }

    fn clear_agent_attribution(&self, _agent_alias: &str) -> std::io::Result<usize> {
        Ok(0)
    }

    fn rename_agent_attribution(&self, _from: &str, _to: &str) -> std::io::Result<usize> {
        Ok(0)
    }

    fn count_agent_attribution(&self, _agent_alias: &str) -> std::io::Result<usize> {
        Ok(0)
    }

    fn session_exists(&self, session_key: &str) -> bool {
        self.get_session_metadata(session_key).is_some()
    }

    /// Set or update the human-readable name for a session.
    fn set_session_name(&self, _session_key: &str, _name: &str) -> std::io::Result<()> {
        Ok(())
    }

    /// Get the human-readable name for a session (if set).
    fn get_session_name(&self, _session_key: &str) -> std::io::Result<Option<String>> {
        Ok(None)
    }

    /// Record the agent alias that owns a session. Called on WebSocket
    /// handshake when the alias is known. No-op for backends that don't
    /// track per-agent attribution.
    fn set_session_agent_alias(
        &self,
        _session_key: &str,
        _agent_alias: &str,
    ) -> std::io::Result<()> {
        Ok(())
    }

    /// Get the agent alias associated with a session, if recorded.
    fn get_session_agent_alias(&self, _session_key: &str) -> std::io::Result<Option<String>> {
        Ok(None)
    }

    /// Record whether this session's persisted transcript currently starts
    /// with the synthetic trim breadcrumb, as one canonical fact alongside
    /// the transcript itself. Callers must not infer this from message text
    /// on restore: a genuine first user turn that happens to equal the
    /// localized breadcrumb string must keep its turn-boundary role, and a
    /// crumb written under another locale must stay classified as synthetic.
    /// No-op for backends that don't track it (the caller falls back to
    /// treating the session as having no breadcrumb).
    fn set_session_trim_breadcrumb(
        &self,
        _session_key: &str,
        _present: bool,
    ) -> std::io::Result<()> {
        Ok(())
    }

    /// Get the recorded breadcrumb provenance for a session. `None` means
    /// the backend doesn't track it or no session-level state exists yet
    /// (callers should assume `false`, not attempt text inference).
    fn get_session_trim_breadcrumb(&self, _session_key: &str) -> std::io::Result<Option<bool>> {
        Ok(None)
    }

    /// Replace a session's durable transcript and its breadcrumb provenance
    /// with the agent's authoritative post-turn state. Callers that own a
    /// trimmed in-memory history must use this instead of appending only the
    /// turn's delta. The default implementation performs two separate writes
    /// (`rewrite_messages` then `set_session_trim_breadcrumb`); they are
    /// serialized under the caller's lock (channel per-sender lock or the
    /// store's mutation guard) so concurrent turns cannot interleave, but the
    /// pair is not crash-atomic. A crash between the two writes can leave
    /// transcript and flag temporarily out of sync, recoverable on the next
    /// trim. Both built-in backends override this with a stronger guarantee:
    /// `SqliteSessionBackend` makes the pair atomic inside one transaction,
    /// and the JSONL `SessionStore` rolls the transcript back to its
    /// pre-replace content when the breadcrumb write fails, so an in-process
    /// failure converges back to the last known-good pair instead of leaving
    /// a new transcript paired with a stale flag (a process crash between the
    /// two file writes can still split them, since JSONL uses two files).
    /// Backends that can provide a transaction should follow SQLite's
    /// example; ones limited to independent writes should follow JSONL's.
    fn replace_conversation_state(
        &self,
        session_key: &str,
        messages: &[ChatMessage],
        breadcrumb_present: bool,
    ) -> std::io::Result<()> {
        self.rewrite_messages(session_key, messages)?;
        self.set_session_trim_breadcrumb(session_key, breadcrumb_present)
    }

    /// Replace the durable transcript and breadcrumb flag only if the session
    /// still exists. Returns `Ok(true)` when the replacement was written and
    /// `Ok(false)` when the session was already deleted, in which case
    /// nothing is written and, in particular, no fresh session row or file is
    /// recreated for the deleted key.
    ///
    /// Post-turn persistence must use this instead of
    /// [`replace_conversation_state`](Self::replace_conversation_state):
    /// a bare existence check followed by a separate replace is a
    /// check-then-act race — a `DELETE /api/sessions/{id}` (or any other
    /// deleter) committing between the two recreates durable state the user
    /// just wiped, since both the SQLite breadcrumb upsert and the JSONL
    /// rewrite recreate their rows/files unconditionally.
    ///
    /// The default implementation is check-then-act and therefore only
    /// best-effort. Backends with a serializing primitive close the race by
    /// overriding it: `SqliteSessionBackend` performs the existence check and
    /// both writes inside one transaction under the connection mutex (which
    /// the deleter also holds), and the JSONL `SessionStore` holds its
    /// mutation guard across the existence probe and both file writes (which
    /// its deleter also holds).
    fn replace_conversation_state_if_exists(
        &self,
        session_key: &str,
        messages: &[ChatMessage],
        breadcrumb_present: bool,
    ) -> std::io::Result<bool> {
        if !self.session_exists(session_key) {
            return Ok(false);
        }
        self.replace_conversation_state(session_key, messages, breadcrumb_present)?;
        Ok(true)
    }

    fn set_session_context(
        &self,
        _session_key: &str,
        _context: SessionContext<'_>,
    ) -> std::io::Result<()> {
        Ok(())
    }

    fn get_session_metadata(&self, session_key: &str) -> Option<SessionMetadata> {
        let messages = self.load(session_key);
        if messages.is_empty() {
            return None;
        }
        Some(SessionMetadata {
            key: session_key.to_string(),
            name: self.get_session_name(session_key).ok().flatten(),
            created_at: Utc::now(),
            last_activity: Utc::now(),
            message_count: messages.len(),
            agent_alias: None,
            channel_id: None,
            room_id: None,
            sender_id: None,
            principal_id: None,
        })
    }

    /// Record the authenticated principal that owns a session (RFC 7141).
    /// Called at `session/new` when the dispatcher has a real (non-sentinel)
    /// principal bound. No-op for backends without the column.
    fn set_session_principal(
        &self,
        _session_key: &str,
        _principal_id: &str,
    ) -> std::io::Result<()> {
        // Fail closed: a backend that cannot record the owner cannot isolate
        // the session after a restart. Callers that need isolation treat this
        // as a failed creation rather than a silently ownerless row.
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this session backend does not record an owning principal",
        ))
    }

    /// Invoke a disclosure effect under the backend's owner-read boundary.
    fn with_session_owner(
        &self,
        _session_key: &str,
        _effect: &mut dyn FnMut(Option<&str>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "guarded session disclosure unsupported",
        ))
    }

    /// Authorize after the backend serialization boundary, retaining the guard
    /// through the exact-owner mutation. Unsupported stores fail closed.
    fn delete_session_authorized(
        &self,
        _session_key: &str,
        _expected_owner: Option<&str>,
        _authorize: &SessionEffectAuthorization<'_>,
    ) -> std::io::Result<bool> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "guarded session deletion unsupported",
        ))
    }

    /// Backends with no state effect still admit against the caller's locked
    /// live incarnation. Persisting implementations must resolve the stored owner
    /// under their mutation lock instead of trusting this fallback identity.
    fn set_session_state_authorized(
        &self,
        _session_key: &str,
        _state: &str,
        _turn_id: Option<&str>,
        live_owner: Option<&str>,
        authorize: &SessionEffectAuthorization<'_>,
    ) -> std::io::Result<()> {
        let _authority = authorize(live_owner)?;
        Ok(())
    }

    /// Delete only a matching stored owner. Backends without ownership support
    /// fail closed without deleting anything.
    fn delete_session_owned(
        &self,
        _session_key: &str,
        _owner_principal_id: &str,
    ) -> std::io::Result<bool> {
        Ok(false)
    }

    /// Set the session state (e.g. "idle", "running", "error").
    /// `turn_id` identifies the current turn (set when running, cleared on idle).
    fn set_session_state(
        &self,
        _session_key: &str,
        _state: &str,
        _turn_id: Option<&str>,
    ) -> std::io::Result<()> {
        Ok(())
    }

    /// Persist a turn's session state, logging failures and retrying a
    /// terminal state (`idle`, `error`) once.
    ///
    /// The terminal write is the only thing that clears a `running` row. When
    /// it is lost — a SQLite connection that stays busy past its timeout, for
    /// example — nothing retries it, nothing logs it, and every client that
    /// reads the state keeps treating the session as busy until the next
    /// start recovers the row. So the failure is logged instead of being
    /// discarded, and a terminal state gets one more attempt.
    fn record_session_state(
        &self,
        session_key: &str,
        state: &str,
        turn_id: Option<&str>,
    ) -> std::io::Result<()> {
        let terminal = matches!(state, "idle" | "error");
        match self.set_session_state(session_key, state, turn_id) {
            Ok(()) => Ok(()),
            Err(first) => {
                log_session_state_failure(session_key, state, &first, terminal);
                if !terminal {
                    return Err(first);
                }
                self.set_session_state(session_key, state, turn_id)
            }
        }
    }

    /// Clear a stored `running` row to `idle` only while it still belongs to the
    /// observed turn.
    ///
    /// A turn writes its own id when it starts, so a row whose id no longer
    /// matches the observed one belongs to a newer turn and must keep its
    /// state. Matching on the turn identity — rather than writing `idle`
    /// unconditionally — is what keeps a Stop request from closing a turn that
    /// was admitted after the stale check. Implementations that cannot express
    /// the condition fail closed rather than clearing an unverified row.
    ///
    /// Returns [`StaleSettlement::Settled`] when the observed row was cleared,
    /// [`StaleSettlement::Superseded`] when it already belongs to another turn,
    /// and [`StaleSettlement::Unsupported`] for backends that cannot express
    /// the condition. A caller must not report a successful abort for anything
    /// but `Settled`.
    fn settle_stale_session_state(
        &self,
        _session_key: &str,
        _observed_turn_id: Option<&str>,
    ) -> std::io::Result<StaleSettlement> {
        Ok(StaleSettlement::Unsupported)
    }

    /// Get the current session state. Returns `None` if the backend doesn't track state.
    fn get_session_state(&self, _session_key: &str) -> std::io::Result<Option<SessionState>> {
        Ok(None)
    }

    /// List sessions currently in "running" state.
    fn list_running_sessions(&self) -> Vec<SessionMetadata> {
        Vec::new()
    }

    /// List sessions stuck in "running" state longer than `threshold_secs`.
    fn list_stuck_sessions(&self, _threshold_secs: u64) -> Vec<SessionMetadata> {
        Vec::new()
    }
}

/// Report a failed session-state write. A lost terminal write leaves the row
/// at `running`, so the state and whether a retry follows belong in the log.
fn log_session_state_failure(session_key: &str, state: &str, error: &std::io::Error, retry: bool) {
    ::zeroclaw_log::record!(
        WARN,
        ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Fail)
            .with_outcome(::zeroclaw_log::EventOutcome::Failure)
            .with_attrs(::serde_json::json!({
                "session_key": session_key,
                "state": state,
                "retry": retry,
                "error": error.to_string(),
            })),
        "session state write failed"
    );
}

/// Session state information.
#[derive(Debug, Clone)]
pub struct SessionState {
    /// Current state: "idle", "running", or "error".
    pub state: String,
    /// Turn ID of the active or last turn.
    pub turn_id: Option<String>,
    /// When the current state was entered.
    pub turn_started_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_metadata_is_constructible() {
        let meta = SessionMetadata {
            key: "test".into(),
            name: None,
            created_at: Utc::now(),
            last_activity: Utc::now(),
            message_count: 5,
            agent_alias: None,
            channel_id: None,
            room_id: None,
            sender_id: None,
            principal_id: None,
        };
        assert_eq!(meta.key, "test");
        assert_eq!(meta.message_count, 5);
    }

    #[test]
    fn session_query_defaults() {
        let q = SessionQuery::default();
        assert!(q.keyword.is_none());
        assert!(q.limit.is_none());
    }

    /// Minimal in-memory backend that relies on the trait default
    /// `replace_messages` (`clear_messages` + append).
    struct StubInMemoryBackend {
        messages: std::sync::Mutex<std::collections::HashMap<String, Vec<ChatMessage>>>,
    }

    impl StubInMemoryBackend {
        fn new() -> Self {
            Self {
                messages: std::sync::Mutex::new(std::collections::HashMap::new()),
            }
        }
    }

    impl SessionBackend for StubInMemoryBackend {
        fn load(&self, session_key: &str) -> Vec<ChatMessage> {
            self.messages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(session_key)
                .cloned()
                .unwrap_or_default()
        }

        fn append(&self, session_key: &str, message: &ChatMessage) -> std::io::Result<()> {
            self.messages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(session_key.to_string())
                .or_default()
                .push(message.clone());
            Ok(())
        }

        fn remove_last(&self, session_key: &str) -> std::io::Result<bool> {
            let mut map = self.messages.lock().unwrap_or_else(|e| e.into_inner());
            let Some(messages) = map.get_mut(session_key) else {
                return Ok(false);
            };
            if messages.is_empty() {
                return Ok(false);
            }
            messages.pop();
            Ok(true)
        }

        fn list_sessions(&self) -> Vec<String> {
            self.messages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .keys()
                .cloned()
                .collect()
        }
    }

    /// A backend whose state writes fail a fixed number of times before one
    /// succeeds, so the retry path can be observed without a real SQLite file.
    struct FlakyStateBackend {
        failures_left: std::sync::Mutex<usize>,
        writes: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }

    impl FlakyStateBackend {
        fn new(failures: usize) -> Self {
            Self {
                failures_left: std::sync::Mutex::new(failures),
                writes: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn write_count(&self) -> usize {
            self.writes.lock().unwrap().len()
        }
    }

    impl SessionBackend for FlakyStateBackend {
        fn load(&self, _session_key: &str) -> Vec<ChatMessage> {
            Vec::new()
        }
        fn append(&self, _session_key: &str, _message: &ChatMessage) -> std::io::Result<()> {
            Ok(())
        }
        fn remove_last(&self, _session_key: &str) -> std::io::Result<bool> {
            Ok(false)
        }
        fn list_sessions(&self) -> Vec<String> {
            Vec::new()
        }
        fn set_session_state(
            &self,
            session_key: &str,
            state: &str,
            turn_id: Option<&str>,
        ) -> std::io::Result<()> {
            self.writes
                .lock()
                .unwrap()
                .push((state.to_string(), turn_id.map(str::to_owned)));
            let mut failures = self.failures_left.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err(std::io::Error::other(format!(
                    "busy writing {state} for {session_key}"
                )));
            }
            Ok(())
        }
    }

    #[test]
    fn default_replace_messages_keeps_only_provided_transcript() {
        let backend = StubInMemoryBackend::new();
        let key = "stub_session";

        backend.append(key, &ChatMessage::user("t1")).unwrap();
        backend.append(key, &ChatMessage::assistant("a1")).unwrap();
        backend.append(key, &ChatMessage::user("t2")).unwrap();
        backend.append(key, &ChatMessage::assistant("a2")).unwrap();

        let kept = vec![ChatMessage::user("t2"), ChatMessage::assistant("a2")];
        assert_eq!(backend.replace_messages(key, &kept).unwrap(), kept.len());

        let loaded = backend.load(key);
        assert_eq!(loaded.len(), kept.len());
        for (actual, expected) in loaded.iter().zip(&kept) {
            assert_eq!(actual.role, expected.role);
            assert_eq!(actual.content, expected.content);
        }
    }

    #[test]
    fn terminal_state_write_is_retried_once_after_a_failure() {
        let backend = FlakyStateBackend::new(1);
        backend
            .record_session_state("gw_retry", "idle", None)
            .expect("the retry succeeds");
        assert_eq!(
            backend.write_count(),
            2,
            "one failed attempt plus one retry"
        );
    }

    #[test]
    fn terminal_state_write_gives_up_after_the_retry() {
        let backend = FlakyStateBackend::new(2);
        assert!(
            backend
                .record_session_state("gw_stuck", "error", Some("turn-1"))
                .is_err(),
            "a terminal write that fails twice must not report success"
        );
        assert_eq!(backend.write_count(), 2, "exactly one retry, not a loop");
    }

    #[test]
    fn running_state_write_is_not_retried() {
        let backend = FlakyStateBackend::new(1);
        assert!(
            backend
                .record_session_state("gw_start", "running", Some("turn-2"))
                .is_err(),
            "a lost running write leaves no stale row to recover"
        );
        assert_eq!(backend.write_count(), 1, "the start path is not retried");
    }
}
