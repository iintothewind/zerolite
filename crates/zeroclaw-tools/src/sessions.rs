//! Session inspection, history access, and the deprecated legacy append tool.

use async_trait::async_trait;
use serde_json::json;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::{Arc, OnceLock};
use zeroclaw_api::tool::{Tool, ToolOutput, ToolResult};
use zeroclaw_config::policy::SecurityPolicy;
use zeroclaw_config::policy::ToolOperation;
use zeroclaw_infra::acp_session_store::{
    AcpSessionAccess, AcpSessionData, AcpSessionStore, AcpSessionSummary,
};
use zeroclaw_infra::session_backend::{
    MessageMatch, MessageQuery, RowKind, SessionBackend, StoredRow,
};

static SESSIONS_SEND_DESCRIPTION: OnceLock<String> = OnceLock::new();

/// Agent-scoped access to the durable ACP session store.
///
/// The handle is attached by ACP server and RPC ACP Agent construction. Each tool
/// execution still verifies that the task-local session key names a live ACP
/// session owned by `agent_alias`; construction for an alias alone is not an
/// ACP invocation grant.
/// Listing exposes live sessions only. History may read a killed target's
/// retained transcript when it belongs to the same agent; this does not revive it.
#[derive(Clone)]
pub struct AcpSessionReadView {
    store: Arc<AcpSessionStore>,
    agent_alias: Arc<str>,
}

enum AcpTargetAccess {
    Inactive,
    Owned,
    Foreign,
    Missing,
}

impl AcpSessionReadView {
    pub fn new(store: Arc<AcpSessionStore>, agent_alias: impl Into<String>) -> Self {
        Self {
            store,
            agent_alias: Arc::from(agent_alias.into()),
        }
    }

    fn is_active(&self) -> anyhow::Result<bool> {
        let Some(current_key) = current_session_key() else {
            return Ok(false);
        };
        self.store
            .is_live_session_for_agent(&current_key, &self.agent_alias)
    }

    fn active_summaries(&self) -> anyhow::Result<Option<Vec<AcpSessionSummary>>> {
        let Some(current_key) = current_session_key() else {
            return Ok(None);
        };
        let summaries = self.store.list_live_sessions_by_agent(&self.agent_alias)?;
        if summaries
            .iter()
            .any(|summary| summary.session_uuid == current_key)
        {
            Ok(Some(summaries))
        } else {
            Ok(None)
        }
    }

    fn classify_target(&self, session_id: &str) -> anyhow::Result<AcpTargetAccess> {
        if !self.is_active()? {
            return Ok(AcpTargetAccess::Inactive);
        }
        Ok(
            match self
                .store
                .classify_session_for_agent(session_id, &self.agent_alias)?
            {
                AcpSessionAccess::Owned => AcpTargetAccess::Owned,
                AcpSessionAccess::Foreign => AcpTargetAccess::Foreign,
                AcpSessionAccess::Missing => AcpTargetAccess::Missing,
            },
        )
    }

    fn load_owned(&self, session_id: &str) -> anyhow::Result<Option<AcpSessionData>> {
        self.store
            .load_session_for_agent(session_id, &self.agent_alias)
    }

    fn all_session_ids(&self) -> anyhow::Result<std::collections::BTreeSet<String>> {
        Ok(self.store.list_session_ids()?.into_iter().collect())
    }
}

fn current_session_key() -> Option<String> {
    zeroclaw_api::TOOL_LOOP_SESSION_KEY
        .try_with(Clone::clone)
        .ok()
        .flatten()
}

fn tool_msg_with_args(key: &str, args: &[(&str, &str)]) -> String {
    crate::i18n::get_required_tool_string_with_args(key, args)
}

fn tool_msg(key: &str) -> String {
    crate::i18n::get_required_tool_string(key)
}

fn session_history_header(session_id: &str, shown: usize, total: usize) -> String {
    let shown = shown.to_string();
    let total = total.to_string();
    tool_msg_with_args(
        "tool-sessions-history-header",
        &[
            ("session_id", session_id),
            ("shown", &shown),
            ("total", &total),
        ],
    )
}

fn acp_send_unsupported() -> String {
    tool_msg_with_args(
        "tool-sessions-send-error-acp-unsupported",
        &[
            ("tool", "sessions_send"),
            ("channel", "ACP"),
            ("product", "Code"),
        ],
    )
}

/// Validate that a session ID is non-empty and contains at least one
/// alphanumeric character (prevents blank keys after sanitization).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionValidationError {
    Empty,
    NoAlphanumeric,
}

impl SessionValidationError {
    fn message(self) -> &'static str {
        match self {
            Self::Empty | Self::NoAlphanumeric => {
                "Invalid 'session_id': must be non-empty and contain at least one alphanumeric character."
            }
        }
    }

    fn into_tool_result(self) -> ToolResult {
        ToolResult {
            success: false,
            output: ToolOutput::default(),
            error: Some(self.message().into()),
        }
    }
}

fn validate_session_id(session_id: &str) -> Result<(), SessionValidationError> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err(SessionValidationError::Empty);
    }
    if !trimmed.chars().any(|c| c.is_alphanumeric()) {
        return Err(SessionValidationError::NoAlphanumeric);
    }
    Ok(())
}

fn resolve_existing_session_key(backend: &dyn SessionBackend, session_id: &str) -> Option<String> {
    let requested = session_id.trim();
    let sessions = backend.list_sessions();
    if sessions.iter().any(|key| key == requested) {
        return Some(requested.to_string());
    }
    if !requested.starts_with("gw_") {
        let gateway_key = format!("gw_{requested}");
        if sessions.iter().any(|key| key == &gateway_key) {
            return Some(gateway_key);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOwnershipScope {
    agent_alias: String,
    channel_ids: BTreeSet<String>,
}

impl SessionOwnershipScope {
    pub fn for_agent(agent_alias: impl Into<String>) -> Self {
        Self {
            agent_alias: agent_alias.into(),
            channel_ids: BTreeSet::new(),
        }
    }

    pub fn with_channels<I, S>(agent_alias: impl Into<String>, channel_ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            agent_alias: agent_alias.into(),
            channel_ids: channel_ids.into_iter().map(Into::into).collect(),
        }
    }

    fn authorize(&self, backend: &dyn SessionBackend, session_id: &str) -> Result<String, String> {
        let Some(session_key) = resolve_existing_session_key(backend, session_id) else {
            return Ok(session_id.trim().to_string());
        };

        let Some(metadata) = backend.get_session_metadata(&session_key) else {
            return Err(format!(
                "Session '{session_id}' exists but has no ownership metadata; refusing session operation from agent '{}'.",
                self.agent_alias
            ));
        };

        if let Some(owner) = metadata.agent_alias.as_deref() {
            if owner == self.agent_alias {
                return Ok(session_key);
            }
            return Err(format!(
                "Session '{session_id}' is owned by agent '{owner}', not '{}'.",
                self.agent_alias
            ));
        }

        if let Some(channel_id) = metadata.channel_id.as_deref() {
            if self.channel_ids.contains(channel_id) {
                return Ok(session_key);
            }
            return Err(format!(
                "Session '{session_id}' belongs to channel '{channel_id}', which is not owned by agent '{}'.",
                self.agent_alias
            ));
        }

        Err(format!(
            "Session '{session_id}' has no agent or channel ownership metadata; refusing session operation from agent '{}'.",
            self.agent_alias
        ))
    }

    fn message_owner_filter(&self) -> (Option<String>, Vec<String>) {
        (
            Some(self.agent_alias.clone()),
            self.channel_ids.iter().cloned().collect(),
        )
    }
}

// ── SessionsListTool ────────────────────────────────────────────────

/// Lists active sessions with their channel, last activity time, and message count.
pub struct SessionsListTool {
    backend: Arc<dyn SessionBackend>,
    acp_sessions: Option<AcpSessionReadView>,
}

impl SessionsListTool {
    pub fn new(backend: Arc<dyn SessionBackend>) -> Self {
        Self {
            backend,
            acp_sessions: None,
        }
    }

    pub fn with_acp_sessions(
        backend: Arc<dyn SessionBackend>,
        acp_sessions: AcpSessionReadView,
    ) -> Self {
        Self {
            backend,
            acp_sessions: Some(acp_sessions),
        }
    }
}

#[async_trait]
impl Tool for SessionsListTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // Lists sessions other than the caller's own with no ownership check.
        true
    }

    fn name(&self) -> &str {
        "sessions_list"
    }

    fn description(&self) -> &str {
        "List all active conversation sessions with their channel, last activity time, and message count."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "limit": {
                    "type": "integer",
                    "description": "Max sessions to return (default: 50)"
                }
            }
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let limit = args
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map_or(50, |v| v as usize);

        let mut metadata: Vec<SessionListEntry> = self
            .backend
            .list_sessions_with_metadata()
            .into_iter()
            .map(|meta| SessionListEntry {
                channel: meta.key.split("__").next().unwrap_or(&meta.key).to_string(),
                key: meta.key,
                last_activity: meta.last_activity,
                message_count: meta.message_count,
            })
            .collect();

        if let Some(view) = &self.acp_sessions
            && let Some(acp_sessions) = view.active_summaries()?
        {
            let acp_ids = view.all_session_ids()?;
            metadata.retain(|entry| !acp_ids.contains(&entry.key));
            metadata.extend(acp_sessions.into_iter().map(|summary| SessionListEntry {
                key: summary.session_uuid,
                channel: "acp".to_string(),
                last_activity: summary.last_activity,
                message_count: summary.message_count,
            }));
            metadata.sort_by_key(|entry| std::cmp::Reverse(entry.last_activity));
        }

        if metadata.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: "No active sessions found.".into(),
                error: None,
            });
        }

        let capped: Vec<_> = metadata.into_iter().take(limit).collect();
        let mut output = format!("Found {} session(s):\n", capped.len());
        for meta in &capped {
            let _ = writeln!(
                output,
                "- {}: channel={}, messages={}, last_activity={}",
                meta.key, meta.channel, meta.message_count, meta.last_activity
            );
        }

        Ok(ToolResult {
            success: true,
            output: output.into(),
            error: None,
        })
    }
}

struct SessionListEntry {
    key: String,
    channel: String,
    last_activity: chrono::DateTime<chrono::Utc>,
    message_count: usize,
}

// ── SessionSearchTool ───────────────────────────────────────────────

/// Searches persisted message content and returns message ids with snippets.
pub struct SessionSearchTool {
    backend: Arc<dyn SessionBackend>,
    security: Arc<SecurityPolicy>,
    ownership_scope: Option<SessionOwnershipScope>,
}

impl SessionSearchTool {
    pub fn new(backend: Arc<dyn SessionBackend>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            security,
            ownership_scope: None,
        }
    }

    pub fn for_agent(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
    ) -> Self {
        Self {
            backend,
            security,
            ownership_scope: Some(ownership_scope),
        }
    }

    pub fn with_acp_sessions(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
        _acp_sessions: AcpSessionReadView,
    ) -> Self {
        Self::for_agent(backend, security, ownership_scope)
    }
}

#[async_trait]
impl Tool for SessionSearchTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // ZeroLite (session-search R2): ownership scoping is by agent/channel,
        // not by principal, so a non-admin principal must not reach it.
        true
    }

    fn name(&self) -> &str {
        "session_search"
    }

    fn description(&self) -> &str {
        "Search message content in this agent's own conversation sessions by keyword. Returns matching message IDs with their session key, turn, kind and a text snippet. Messages with the same text are returned once, with duplicates=N for the rest. Tool calls and tool results are searched too unless ignore_tool_calls is true; read around a hit with sessions_history (include_tools: true shows the tool rows). The model's stored reasoning (thinking) is searched too only when include_reasoning is true."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Keywords to search for in session message content"
                },
                "limit": {
                    "type": "integer",
                    "description": "Max message hits to return (default: 20)"
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional: restrict search to one session ID"
                },
                "ignore_tool_calls": {
                    "type": "boolean",
                    "description": "Search chat messages only: leave out tool calls, tool results and the assistant's notes between them (default: false)"
                },
                "include_reasoning": {
                    "type": "boolean",
                    "description": "Search the model's stored reasoning (thinking) as well as message content (default: false). Such a hit is marked in=reasoning; read it in full with sessions_history (around_message_id, include_reasoning=true, and include_tools=true for a step or tool_call)."
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Err(error) = self
            .security
            .enforce_tool_operation(ToolOperation::Read, "session_search")
        {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(error),
            });
        }

        let query = args
            .get("query")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if query.trim().is_empty() {
            return Ok(parameter_error("Invalid 'query': must be non-empty."));
        }

        let session_key = match args.get("session_id").and_then(|value| value.as_str()) {
            Some(session_id) => {
                if let Err(error) = validate_session_id(session_id) {
                    return Ok(error.into_tool_result());
                }
                if let Some(scope) = &self.ownership_scope {
                    match scope.authorize(self.backend.as_ref(), session_id) {
                        Ok(key) => Some(key),
                        Err(error) => return Ok(parameter_error(error)),
                    }
                } else {
                    Some(session_id.to_string())
                }
            }
            None => None,
        };

        let limit = args
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map_or(20, |value| value as usize);
        // A non-boolean is refused, not read as false: a model that sends
        // "True" would otherwise get tool rows back without being told.
        let flag = |name: &str| match args.get(name) {
            None | Some(serde_json::Value::Null) => Ok(false),
            Some(serde_json::Value::Bool(value)) => Ok(*value),
            Some(_) => Err(parameter_error(format!(
                "Invalid '{name}': must be a boolean (true or false), not a string or number."
            ))),
        };
        let ignore_tool_calls = match flag("ignore_tool_calls") {
            Ok(value) => value,
            Err(error) => return Ok(error),
        };
        let include_reasoning = match flag("include_reasoning") {
            Ok(value) => value,
            Err(error) => return Ok(error),
        };

        let (owner_agent_alias, owner_channel_ids) = self
            .ownership_scope
            .as_ref()
            .map(SessionOwnershipScope::message_owner_filter)
            .unwrap_or((None, Vec::new()));

        let search = |mode: MessageMatch| {
            self.backend.search_messages(&MessageQuery {
                keyword: query.to_string(),
                session_key: session_key.clone(),
                limit: Some(limit),
                owner_agent_alias: owner_agent_alias.clone(),
                owner_channel_ids: owner_channel_ids.clone(),
                mode,
                // This tool's own calls and results repeat the query and its
                // hits; they are never hits themselves.
                exclude_tools: vec![self.name().to_string()],
                chat_only: ignore_tool_calls,
                include_reasoning,
            })
        };
        let mut hits = search(MessageMatch::Exact);
        let exact = !hits.is_empty();
        if !exact && zeroclaw_infra::session_fts::has_window_terms(query) {
            hits = search(MessageMatch::Approximate);
        }
        if hits.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: "No matching messages found.".into(),
                error: None,
            });
        }

        let mut output = if exact {
            format!("Found {} message(s):\n", hits.len())
        } else {
            format!(
                "No exact match. {} closest message(s) by shared two-character terms, best first:\n",
                hits.len()
            )
        };
        for hit in &hits {
            let _ = write!(
                output,
                "- message_id={} session_key={} turn={} kind={} role={} tool={} created_at={}",
                hit.message_id,
                hit.session_key,
                hit.turn,
                hit.kind.as_str(),
                hit.role,
                hit.tool_name.as_deref().unwrap_or("-"),
                hit.created_at,
            );
            if hit.duplicates > 0 {
                let _ = write!(output, " duplicates={}", hit.duplicates);
            }
            if hit.in_reasoning {
                let _ = write!(output, " in=reasoning");
            }
            let _ = writeln!(output, " snippet={}", one_line(&hit.snippet));
        }

        Ok(ToolResult {
            success: true,
            output: output.into(),
            error: None,
        })
    }
}

fn parameter_error(message: impl Into<String>) -> ToolResult {
    ToolResult {
        success: false,
        output: ToolOutput::default(),
        error: Some(message.into()),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn optional_message_id(args: &serde_json::Value) -> Result<Option<i64>, ToolResult> {
    match args.get("around_message_id") {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .or_else(|| {
                value
                    .as_str()
                    .and_then(|text| text.trim().trim_start_matches('#').parse().ok())
            })
            .map(Some)
            .ok_or_else(|| {
                parameter_error(
                    "Invalid 'around_message_id': must be a message id such as 48213 or #48213.",
                )
            }),
    }
}

// ── SessionsHistoryTool ─────────────────────────────────────────────

/// Reads the message history of a specific session by ID.
pub struct SessionsHistoryTool {
    backend: Arc<dyn SessionBackend>,
    security: Arc<SecurityPolicy>,
    acp_sessions: Option<AcpSessionReadView>,
    ownership_scope: Option<SessionOwnershipScope>,
}

impl SessionsHistoryTool {
    pub fn new(backend: Arc<dyn SessionBackend>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            security,
            acp_sessions: None,
            ownership_scope: None,
        }
    }

    pub fn for_agent(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
    ) -> Self {
        Self {
            backend,
            security,
            acp_sessions: None,
            ownership_scope: Some(ownership_scope),
        }
    }

    pub fn with_acp_sessions(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
        acp_sessions: AcpSessionReadView,
    ) -> Self {
        Self {
            backend,
            security,
            acp_sessions: Some(acp_sessions),
            ownership_scope: Some(ownership_scope),
        }
    }

    /// Read around `message_id` in whichever session owns it. A message of a
    /// session outside the ownership scope reads exactly like a missing one.
    fn render_history_for_message_id(
        &self,
        message_id: i64,
        include_tools: bool,
        lines: LineWindow,
        args: &serde_json::Value,
    ) -> ToolResult {
        let not_found = || {
            parameter_error(format!(
                "Message #{message_id} not found in this agent's sessions."
            ))
        };
        let Some(key) = self.backend.session_key_of_message(message_id) else {
            return not_found();
        };
        let key = match &self.ownership_scope {
            Some(scope) => match scope.authorize(self.backend.as_ref(), &key) {
                Ok(key) => key,
                Err(_) => return not_found(),
            },
            None => key,
        };
        render_anchored_history(
            self.backend.as_ref(),
            &key,
            &key,
            message_id,
            include_tools,
            lines,
            args,
        )
    }
}

#[async_trait]
impl Tool for SessionsHistoryTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // Reads sessions other than the caller's own with no ownership check.
        true
    }

    fn name(&self) -> &str {
        "sessions_history"
    }

    fn description(&self) -> &str {
        "Read the message history of one of this agent's own sessions. Returns the last N messages of session_id, or the messages around around_message_id when that anchor is set; an anchored read starts with the user message of the anchor's turn, unless before and after are both 0, which returns exactly that one message. A message id (shown as #12345 in the web chat, returned by session_search) is unique across all sessions, so around_message_id alone is enough: omit session_id and the owning session is found from the id. Tool calls and tool results are left out unless include_tools is true; their bodies are shown 50 lines at a time (line_offset / line_limit), 2000 characters of each line (char_offset). The model's stored reasoning (thinking) is left out unless include_reasoning is true."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "The session ID to read history from (e.g. telegram__user123). Required unless around_message_id is set."
                },
                "limit": {
                    "type": "integer",
                    "description": "Max messages to return, from most recent (default: 20). Ignored when around_message_id is set."
                },
                "around_message_id": {
                    "type": "integer",
                    "description": "Message ID to anchor the read at (from session_search, or the #id shown in the web chat; a leading # is accepted). Returns messages around it instead of the last N. On its own, it finds the message in any of this agent's sessions."
                },
                "before": {
                    "type": "integer",
                    "description": "Messages before the anchor to include (default: 5). Set before and after both to 0 to get exactly the anchor message."
                },
                "after": {
                    "type": "integer",
                    "description": "Messages after the anchor to include (default: 5). Set before and after both to 0 to get exactly the anchor message."
                },
                "include_tools": {
                    "type": "boolean",
                    "description": "Include tool calls and tool results (default: false). The anchor message is always included."
                },
                "include_reasoning": {
                    "type": "boolean",
                    "description": "Show the stored reasoning (thinking) of each model response as a [reasoning] line under the first message that response wrote, cut like tool output (default: false). The reasoning of a response that called tools is on its text or first tool call: set include_tools=true too. Messages stored before reasoning was kept have none."
                },
                "line_offset": {
                    "type": "integer",
                    "description": "First line (0-based) to show of each tool call's arguments and each tool result's output (default: 0). A cut output ends with the line_offset that continues it; to page one output, read it alone: around_message_id=<its id>, before=0, after=0, include_tools=true."
                },
                "line_limit": {
                    "type": "integer",
                    "description": "Max lines to show of each tool call's arguments and each tool result's output (default: 50). Each line is cut at 2000 characters (see char_offset). Chat messages are never cut."
                },
                "char_offset": {
                    "type": "integer",
                    "description": "First character (0-based) to show of each shown line of a tool call's arguments or a tool result's output (default: 0). A cut line ends with the line_offset, line_limit and char_offset that continue it."
                }
            },
            "required": []
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Err(error) = self
            .security
            .enforce_tool_operation(ToolOperation::Read, "sessions_history")
        {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(error),
            });
        }

        let around_message_id = match optional_message_id(&args) {
            Ok(message_id) => message_id,
            Err(error) => return Ok(error),
        };
        let include_tools = args
            .get("include_tools")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let lines = LineWindow::from_args(&args);

        let session_id = match (
            args.get("session_id").and_then(serde_json::Value::as_str),
            around_message_id,
        ) {
            (None, None) => {
                return Ok(parameter_error(
                    "Missing 'session_id': pass session_id, or around_message_id alone to read around a message id.",
                ));
            }
            (None, Some(message_id)) => {
                return Ok(self.render_history_for_message_id(
                    message_id,
                    include_tools,
                    lines,
                    &args,
                ));
            }
            (Some(session_id), _) => session_id,
        };

        if let Err(error) = validate_session_id(session_id) {
            return Ok(error.into_tool_result());
        }

        let limit = args
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .map_or(20, |v| v as usize);

        let mut require_existing_chat_session = false;
        if let Some(view) = &self.acp_sessions {
            match view.classify_target(session_id)? {
                AcpTargetAccess::Owned => {
                    if around_message_id.is_some() {
                        return Ok(parameter_error(
                            "around_message_id is not supported for ACP sessions, which have no persisted message id.",
                        ));
                    }
                    let Some(session) = view.load_owned(session_id)? else {
                        return Ok(session_not_found(session_id));
                    };
                    return Ok(render_acp_history(&session, limit, lines));
                }
                AcpTargetAccess::Foreign => return Ok(session_not_found(session_id)),
                AcpTargetAccess::Inactive => {}
                AcpTargetAccess::Missing => require_existing_chat_session = true,
            }
        }

        let resolved_session_id = if require_existing_chat_session {
            let Some(session_key) = resolve_existing_session_key(self.backend.as_ref(), session_id)
            else {
                return Ok(session_not_found(session_id));
            };
            session_key
        } else {
            session_id.to_string()
        };
        let resolved_session_id = if let Some(scope) = &self.ownership_scope {
            match scope.authorize(self.backend.as_ref(), &resolved_session_id) {
                Ok(key) => key,
                Err(error) => return Ok(parameter_error(error)),
            }
        } else {
            resolved_session_id
        };
        if let Some(message_id) = around_message_id {
            return Ok(render_anchored_history(
                self.backend.as_ref(),
                session_id,
                &resolved_session_id,
                message_id,
                include_tools,
                lines,
                &args,
            ));
        }
        let tail = self
            .backend
            .load_tail(&resolved_session_id, limit, include_tools);

        if tail.rows.is_empty() {
            return Ok(ToolResult {
                success: true,
                output: format!("No messages found for session '{session_id}'.").into(),
                error: None,
            });
        }

        let mut output = format!(
            "{}\n",
            session_history_header(session_id, tail.rows.len(), tail.total)
        );
        for row in &tail.rows {
            let _ = writeln!(output, "{}", render_row(row, lines));
        }

        Ok(ToolResult {
            success: true,
            output: output.into(),
            error: None,
        })
    }
}

fn render_anchored_history(
    backend: &dyn SessionBackend,
    session_id: &str,
    resolved_session_id: &str,
    message_id: i64,
    include_tools: bool,
    lines: LineWindow,
    args: &serde_json::Value,
) -> ToolResult {
    let before = args
        .get("before")
        .and_then(serde_json::Value::as_u64)
        .map_or(5, |value| value as usize);
    let after = args
        .get("after")
        .and_then(serde_json::Value::as_u64)
        .map_or(5, |value| value as usize);
    let window = backend.load_around(
        resolved_session_id,
        message_id,
        before,
        after,
        include_tools,
    );
    if window.is_empty() {
        return ToolResult {
            success: true,
            output: format!(
                "No messages found around message {message_id} in session '{session_id}'."
            )
            .into(),
            error: None,
        };
    }

    let mut output = format!(
        "{}\n",
        session_history_header(session_id, window.len(), window.len())
    );
    for row in &window {
        let _ = writeln!(output, "[{}] {}", row.message_id, render_row(row, lines));
    }
    ToolResult {
        success: true,
        output: output.into(),
        error: None,
    }
}

/// One transcript row as a history line, without its id. A tool row's body
/// (call arguments, result output) is cut to `lines`; chat rows are whole.
/// The row's reasoning follows on its own line when `lines` asks for it.
fn render_row(row: &StoredRow, lines: LineWindow) -> String {
    let tool = || row.tool_name.as_deref().unwrap_or("?");
    let body = match row.kind {
        RowKind::User | RowKind::Assistant | RowKind::Runtime => {
            format!("[{}] {}", row.role, row.content)
        }
        RowKind::Step => format!("[assistant] {}", row.content),
        RowKind::ToolCall => format!("[tool_call {}] {}", tool(), lines.apply(&row.content)),
        RowKind::ToolResult => {
            format!("[tool_result {}] {}", tool(), lines.apply(&row.content))
        }
    };
    match lines.reasoning(row.reasoning_content.as_deref()) {
        Some(reasoning) => format!("{body}\n{reasoning}"),
        None => body,
    }
}

/// Lines of a tool row's body shown when the caller does not say.
const TOOL_LINE_LIMIT: usize = 50;
/// Most characters shown of one line of a tool row's body.
const TOOL_LINE_MAX_CHARS: usize = 2000;

/// Which lines of each tool row's body a history read shows
/// (`line_offset` / `line_limit`), and from which character of each line
/// (`char_offset`). Tool output can be megabytes; a read returns one window
/// of it and says how to get the next.
#[derive(Debug, Clone, Copy)]
struct LineWindow {
    offset: usize,
    limit: usize,
    char_offset: usize,
    /// Whether stored reasoning is shown, cut like a tool row's body
    /// (`include_reasoning`).
    show_reasoning: bool,
}

impl LineWindow {
    fn from_args(args: &serde_json::Value) -> Self {
        let read = |name: &str| args.get(name).and_then(serde_json::Value::as_u64);
        Self {
            offset: read("line_offset").map_or(0, |value| value as usize),
            limit: read("line_limit").map_or(TOOL_LINE_LIMIT, |value| (value as usize).max(1)),
            char_offset: read("char_offset").map_or(0, |value| value as usize),
            show_reasoning: args
                .get("include_reasoning")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// The `[reasoning]` line of a message, when asked for and stored.
    fn reasoning(self, reasoning: Option<&str>) -> Option<String> {
        reasoning
            .filter(|text| self.show_reasoning && !text.trim().is_empty())
            .map(|text| format!("[reasoning] {}", self.apply(text)))
    }

    /// `body` cut to this window, each line to `TOOL_LINE_MAX_CHARS` from
    /// `char_offset` on. A cut is always marked: a shortened line with how
    /// many characters were dropped and the arguments that continue it, a
    /// line with nothing at `char_offset` with its length, a partial
    /// window with its line range, the total, and the `line_offset` that
    /// continues it.
    fn apply(self, body: &str) -> String {
        let total = body.lines().count();
        if total == 0 {
            return String::new();
        }
        if self.offset >= total {
            return format!(
                "… [no lines at line_offset={}; {total} lines in total]",
                self.offset
            );
        }
        let end = self.offset.saturating_add(self.limit).min(total);
        let mut out = String::new();
        for (index, line) in body
            .lines()
            .skip(self.offset)
            .take(end - self.offset)
            .enumerate()
        {
            if index > 0 {
                out.push('\n');
            }
            let shown = match line.char_indices().nth(self.char_offset) {
                Some((start, _)) => &line[start..],
                None if self.char_offset == 0 => line,
                None => {
                    let _ = write!(
                        out,
                        "… [no chars at char_offset={}; {} chars in this line]",
                        self.char_offset,
                        line.chars().count()
                    );
                    continue;
                }
            };
            match shown.char_indices().nth(TOOL_LINE_MAX_CHARS) {
                Some((cut, _)) => {
                    out.push_str(&shown[..cut]);
                    let _ = write!(
                        out,
                        "… [+{} chars; line_offset={}, line_limit=1, char_offset={} to continue]",
                        shown[cut..].chars().count(),
                        self.offset + index,
                        self.char_offset.saturating_add(TOOL_LINE_MAX_CHARS)
                    );
                }
                None => out.push_str(shown),
            }
        }
        if end < total {
            let _ = write!(
                out,
                "\n… [lines {}-{end} of {total}; line_offset={end} to continue]",
                self.offset + 1
            );
        } else if self.offset > 0 {
            let _ = write!(out, "\n… [lines {}-{end} of {total}]", self.offset + 1);
        }
        out
    }
}

fn render_acp_history(session: &AcpSessionData, limit: usize, lines: LineWindow) -> ToolResult {
    let start = session.messages.len().saturating_sub(limit);
    let tail = &session.messages[start..];
    let mut output = format!(
        "{}\n",
        session_history_header(&session.session_uuid, tail.len(), session.messages.len())
    );
    for message in tail {
        match message {
            zeroclaw_api::model_provider::ConversationMessage::Chat(chat) => {
                let _ = writeln!(output, "[{}] {}", chat.role, chat.content);
                if let Some(reasoning) = lines.reasoning(chat.reasoning_content.as_deref()) {
                    let _ = writeln!(output, "{reasoning}");
                }
            }
            zeroclaw_api::model_provider::ConversationMessage::AssistantToolCalls {
                text,
                tool_calls,
                reasoning_content,
            } => {
                if let Some(text) = text.as_deref().filter(|text| !text.is_empty()) {
                    let _ = writeln!(output, "[assistant] {text}");
                }
                for call in tool_calls {
                    let _ = writeln!(output, "[assistant tool_call] {}", call.name);
                }
                if let Some(reasoning) = lines.reasoning(reasoning_content.as_deref()) {
                    let _ = writeln!(output, "{reasoning}");
                }
            }
            zeroclaw_api::model_provider::ConversationMessage::ToolResults(results) => {
                for result in results {
                    let _ = writeln!(
                        output,
                        "[tool {}] {}",
                        result.tool_name,
                        lines.apply(&result.content)
                    );
                }
            }
        }
    }
    ToolResult {
        success: true,
        output: output.into(),
        error: None,
    }
}

fn session_not_found(session_id: &str) -> ToolResult {
    ToolResult {
        success: false,
        output: ToolOutput::default(),
        error: Some(format!(
            "Session '{session_id}' not found. Use sessions_list or sessions_current to choose an existing session. Gateway dashboard sessions are stored as 'gw_<session_id>'."
        )),
    }
}

// ── SessionsSendTool ────────────────────────────────────────────────

/// Deprecated compatibility tool that appends content to Chat session history.
pub struct SessionsSendTool {
    backend: Arc<dyn SessionBackend>,
    security: Arc<SecurityPolicy>,
    acp_sessions: Option<AcpSessionReadView>,
}

impl SessionsSendTool {
    pub fn new(backend: Arc<dyn SessionBackend>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            security,
            acp_sessions: None,
        }
    }

    pub fn with_acp_sessions(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        acp_sessions: AcpSessionReadView,
    ) -> Self {
        Self {
            backend,
            security,
            acp_sessions: Some(acp_sessions),
        }
    }
}

#[async_trait]
impl Tool for SessionsSendTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // Appends to sessions other than the caller's own with no ownership check.
        true
    }

    fn name(&self) -> &str {
        "sessions_send"
    }

    fn description(&self) -> &str {
        SESSIONS_SEND_DESCRIPTION
            .get_or_init(|| tool_msg("tool-sessions-send"))
            .as_str()
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": tool_msg("tool-sessions-send-param-session-id")
                },
                "message": {
                    "type": "string",
                    "description": tool_msg("tool-sessions-send-param-message")
                }
            },
            "required": ["session_id", "message"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Err(error) = self
            .security
            .enforce_tool_operation(ToolOperation::Act, "sessions_send")
        {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(error),
            });
        }

        let session_id = args
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Reject)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"param": "session_id"})),
                    "sessions: missing session_id parameter"
                );
                anyhow::Error::msg("Missing 'session_id' parameter")
            })?;

        if let Err(error) = validate_session_id(session_id) {
            return Ok(error.into_tool_result());
        }

        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Reject)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"param": "message"})),
                    "sessions: missing message parameter"
                );
                anyhow::Error::msg("Missing 'message' parameter")
            })?;

        if message.trim().is_empty() {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some("Message content must not be empty.".into()),
            });
        }

        if let Some(view) = &self.acp_sessions {
            match view.classify_target(session_id)? {
                AcpTargetAccess::Owned => {
                    return Ok(ToolResult {
                        success: false,
                        output: ToolOutput::default(),
                        error: Some(acp_send_unsupported()),
                    });
                }
                AcpTargetAccess::Foreign => return Ok(session_not_found(session_id)),
                AcpTargetAccess::Inactive | AcpTargetAccess::Missing => {}
            }
        }

        let Some(target_session_key) =
            resolve_existing_session_key(self.backend.as_ref(), session_id)
        else {
            return Ok(session_not_found(session_id));
        };

        let chat_msg = zeroclaw_api::model_provider::ChatMessage::user(message);

        match self.backend.append(&target_session_key, &chat_msg) {
            Ok(()) => {
                let output = if target_session_key == session_id.trim() {
                    tool_msg_with_args(
                        "tool-sessions-send-output-appended",
                        &[("session_id", &target_session_key)],
                    )
                } else {
                    tool_msg_with_args(
                        "tool-sessions-send-output-appended-alias",
                        &[
                            ("session_id", &target_session_key),
                            ("requested_id", session_id),
                        ],
                    )
                };
                Ok(ToolResult {
                    success: true,
                    output: output.into(),
                    error: None,
                })
            }
            Err(e) => Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(tool_msg_with_args(
                    "tool-sessions-send-error-append",
                    &[("error", &e.to_string())],
                )),
            }),
        }
    }
}

// ── SessionsCurrentTool ────────────────────────────────────────────

/// Returns the session key and metadata for the currently active session.
/// Reads the session key from the `TOOL_LOOP_SESSION_KEY` task-local,
/// which is scoped around gateway and channel agent turns.
pub struct SessionsCurrentTool {
    backend: Arc<dyn SessionBackend>,
    acp_sessions: Option<AcpSessionReadView>,
}

impl SessionsCurrentTool {
    pub fn new(backend: Arc<dyn SessionBackend>) -> Self {
        Self {
            backend,
            acp_sessions: None,
        }
    }

    pub fn with_acp_sessions(
        backend: Arc<dyn SessionBackend>,
        acp_sessions: AcpSessionReadView,
    ) -> Self {
        Self {
            backend,
            acp_sessions: Some(acp_sessions),
        }
    }
}

#[async_trait]
impl Tool for SessionsCurrentTool {
    fn name(&self) -> &str {
        "sessions_current"
    }

    fn description(&self) -> &str {
        "Return the session key and metadata for the session this agent is currently running in."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
        let session_key = current_session_key();

        let Some(key) = session_key else {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(
                    "No active session context. This tool is only available during a gateway session.".into(),
                ),
            });
        };

        let mut output = format!("Current session: {key}\n");
        if let Some(view) = &self.acp_sessions
            && view.is_active()?
        {
            let channel =
                tool_msg_with_args("tool-sessions-current-channel", &[("channel", "acp")]);
            let _ = writeln!(output, "{channel}");
            return Ok(ToolResult {
                success: true,
                output: output.into(),
                error: None,
            });
        }
        if let Some(meta) = self.backend.get_session_metadata(&key) {
            if let Some(name) = meta.name.filter(|name| !name.is_empty()) {
                let _ = writeln!(output, "Name: {name}");
            }
            if meta.message_count > 0 {
                let _ = writeln!(output, "Messages: {}", meta.message_count);
            }
        }

        Ok(ToolResult {
            success: true,
            output: output.into(),
            error: None,
        })
    }
}

// ── SessionResetTool ────────────────────────────────────────────────

/// Resets a session by clearing its message history. The session key
/// remains valid for new messages. Useful for cleaning up stale
/// conversations without deleting the session entry itself.
pub struct SessionResetTool {
    backend: Arc<dyn SessionBackend>,
    security: Arc<SecurityPolicy>,
    ownership_scope: Option<SessionOwnershipScope>,
}

impl SessionResetTool {
    pub fn new(backend: Arc<dyn SessionBackend>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            security,
            ownership_scope: None,
        }
    }

    pub fn for_agent(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
    ) -> Self {
        Self {
            backend,
            security,
            ownership_scope: Some(ownership_scope),
        }
    }
}

#[async_trait]
impl Tool for SessionResetTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // Resets a session by id with no ownership check.
        true
    }

    fn name(&self) -> &str {
        "sessions_reset"
    }

    fn description(&self) -> &str {
        "Reset a session by clearing all its messages. The session can still receive new messages after reset."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "The session ID to reset (e.g. telegram__user123)"
                }
            },
            "required": ["session_id"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Err(error) = self
            .security
            .enforce_tool_operation(ToolOperation::Act, "sessions_reset")
        {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(error),
            });
        }

        let session_id = args
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Reject)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"param": "session_id"})),
                    "sessions: missing session_id parameter"
                );
                anyhow::Error::msg("Missing 'session_id' parameter")
            })?;

        if let Err(error) = validate_session_id(session_id) {
            return Ok(error.into_tool_result());
        }

        let target_session_key = match &self.ownership_scope {
            Some(scope) => match scope.authorize(self.backend.as_ref(), session_id) {
                Ok(key) => key,
                Err(error) => {
                    return Ok(ToolResult {
                        success: false,
                        output: ToolOutput::default(),
                        error: Some(error),
                    });
                }
            },
            None => resolve_existing_session_key(self.backend.as_ref(), session_id)
                .unwrap_or_else(|| session_id.trim().to_string()),
        };

        match self.backend.clear_messages(&target_session_key) {
            Ok(0) => Ok(ToolResult {
                success: true,
                output: format!("Session '{target_session_key}' is already empty.").into(),
                error: None,
            }),
            Ok(count) => Ok(ToolResult {
                success: true,
                output: format!("Session '{target_session_key}' reset ({count} messages cleared).")
                    .into(),
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!("Failed to reset session: {e}")),
            }),
        }
    }
}

// ── SessionDeleteTool ──────────────────────────────────────────────

/// Permanently deletes a session and all its messages. The session key
/// becomes invalid and must be recreated for new conversations.
pub struct SessionDeleteTool {
    backend: Arc<dyn SessionBackend>,
    security: Arc<SecurityPolicy>,
    ownership_scope: Option<SessionOwnershipScope>,
}

impl SessionDeleteTool {
    pub fn new(backend: Arc<dyn SessionBackend>, security: Arc<SecurityPolicy>) -> Self {
        Self {
            backend,
            security,
            ownership_scope: None,
        }
    }

    pub fn for_agent(
        backend: Arc<dyn SessionBackend>,
        security: Arc<SecurityPolicy>,
        ownership_scope: SessionOwnershipScope,
    ) -> Self {
        Self {
            backend,
            security,
            ownership_scope: Some(ownership_scope),
        }
    }
}

#[async_trait]
impl Tool for SessionDeleteTool {
    fn requires_unrestricted_principal(&self) -> bool {
        // Deletes a session by id with no ownership check.
        true
    }

    fn name(&self) -> &str {
        "sessions_delete"
    }

    fn description(&self) -> &str {
        "Permanently delete a session and all its messages. This cannot be undone."
    }

    fn parameters_schema(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": {
                    "type": "string",
                    "description": "The session ID to delete (e.g. telegram__user123)"
                }
            },
            "required": ["session_id"]
        })
    }

    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        if let Err(error) = self
            .security
            .enforce_tool_operation(ToolOperation::Act, "sessions_delete")
        {
            return Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(error),
            });
        }

        let session_id = args
            .get("session_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ::zeroclaw_log::record!(
                    WARN,
                    ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Reject)
                        .with_outcome(::zeroclaw_log::EventOutcome::Failure)
                        .with_attrs(::serde_json::json!({"param": "session_id"})),
                    "sessions: missing session_id parameter"
                );
                anyhow::Error::msg("Missing 'session_id' parameter")
            })?;

        if let Err(error) = validate_session_id(session_id) {
            return Ok(error.into_tool_result());
        }

        let target_session_key = match &self.ownership_scope {
            Some(scope) => match scope.authorize(self.backend.as_ref(), session_id) {
                Ok(key) => key,
                Err(error) => {
                    return Ok(ToolResult {
                        success: false,
                        output: ToolOutput::default(),
                        error: Some(error),
                    });
                }
            },
            None => resolve_existing_session_key(self.backend.as_ref(), session_id)
                .unwrap_or_else(|| session_id.trim().to_string()),
        };

        let existed = !self.backend.load(&target_session_key).is_empty();

        match self.backend.delete_session(&target_session_key) {
            Ok(true) => Ok(ToolResult {
                success: true,
                output: format!("Session '{target_session_key}' deleted.").into(),
                error: None,
            }),
            Ok(false) if !existed => Ok(ToolResult {
                success: true,
                output: format!(
                    "Session '{target_session_key}' not found (may have already been deleted)."
                )
                .into(),
                error: None,
            }),
            Ok(false) => Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!(
                    "Session '{target_session_key}' exists but could not be deleted \
                     — the storage backend may not support this operation."
                )),
            }),
            Err(e) => Ok(ToolResult {
                success: false,
                output: ToolOutput::default(),
                error: Some(format!("Failed to delete session: {e}")),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tempfile::TempDir;
    use zeroclaw_api::model_provider::ChatMessage;
    use zeroclaw_infra::session_backend::SessionMetadata;
    use zeroclaw_infra::session_store::SessionStore;

    fn test_security() -> Arc<SecurityPolicy> {
        Arc::new(SecurityPolicy::default())
    }

    fn test_backend() -> (TempDir, Arc<dyn SessionBackend>) {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path()).unwrap();
        (tmp, Arc::new(store))
    }

    fn seeded_backend() -> (TempDir, Arc<dyn SessionBackend>) {
        let tmp = TempDir::new().unwrap();
        let store = SessionStore::new(tmp.path()).unwrap();
        store
            .append("telegram__alice", &ChatMessage::user("Hello from Alice"))
            .unwrap();
        store
            .append(
                "telegram__alice",
                &ChatMessage::assistant("Hi Alice, how can I help?"),
            )
            .unwrap();
        store
            .append("discord__bob", &ChatMessage::user("Hey from Bob"))
            .unwrap();
        (tmp, Arc::new(store))
    }

    struct AnchorBackend {
        window_for: i64,
        hits: Vec<zeroclaw_infra::session_backend::MessageHit>,
        expect_owner: Option<String>,
    }

    impl AnchorBackend {
        fn empty() -> Self {
            Self {
                window_for: 7,
                hits: Vec::new(),
                expect_owner: None,
            }
        }
    }

    impl SessionBackend for AnchorBackend {
        fn load(&self, _key: &str) -> Vec<ChatMessage> {
            vec![ChatMessage::user("tail only")]
        }

        fn append(&self, _key: &str, _msg: &ChatMessage) -> std::io::Result<()> {
            Ok(())
        }

        fn remove_last(&self, _key: &str) -> std::io::Result<bool> {
            Ok(false)
        }

        fn list_sessions(&self) -> Vec<String> {
            vec!["telegram__alice".into()]
        }

        fn search_messages(
            &self,
            query: &zeroclaw_infra::session_backend::MessageQuery,
        ) -> Vec<zeroclaw_infra::session_backend::MessageHit> {
            assert!(
                !query.keyword.trim().is_empty(),
                "blank query must not reach the backend"
            );
            if let Some(expected) = &self.expect_owner {
                assert_eq!(query.owner_agent_alias.as_deref(), Some(expected.as_str()));
                assert!(query.owner_channel_ids.contains(&"telegram.default".into()));
            }
            self.hits.clone()
        }

        fn load_around(
            &self,
            session_key: &str,
            message_id: i64,
            _before: usize,
            _after: usize,
            _include_tools: bool,
        ) -> Vec<StoredRow> {
            let row = |message_id, kind, role: &str, content: &str| StoredRow {
                message_id,
                turn: 1,
                kind,
                role: role.into(),
                content: content.into(),
                content_bytes: content.len(),
                tool_name: None,
                tool_call_id: None,
                reasoning_content: None,
                created_at: None,
            };
            if session_key == "telegram__alice" && message_id == self.window_for {
                vec![
                    row(6, RowKind::User, "user", "before anchor"),
                    row(7, RowKind::Assistant, "assistant", "the anchor"),
                    row(8, RowKind::User, "user", "after anchor"),
                ]
            } else {
                Vec::new()
            }
        }
    }

    struct MetadataBackend {
        inner: Arc<dyn SessionBackend>,
        metadata: Mutex<HashMap<String, SessionMetadata>>,
    }

    impl MetadataBackend {
        fn new(inner: Arc<dyn SessionBackend>, metadata: Vec<SessionMetadata>) -> Self {
            Self {
                inner,
                metadata: Mutex::new(
                    metadata
                        .into_iter()
                        .map(|entry| (entry.key.clone(), entry))
                        .collect(),
                ),
            }
        }
    }

    impl SessionBackend for MetadataBackend {
        fn load(&self, key: &str) -> Vec<ChatMessage> {
            self.inner.load(key)
        }

        fn append(&self, key: &str, msg: &ChatMessage) -> std::io::Result<()> {
            self.inner.append(key, msg)
        }

        fn remove_last(&self, key: &str) -> std::io::Result<bool> {
            self.inner.remove_last(key)
        }

        fn list_sessions(&self) -> Vec<String> {
            self.inner.list_sessions()
        }

        fn list_sessions_with_metadata(&self) -> Vec<SessionMetadata> {
            self.metadata.lock().unwrap().values().cloned().collect()
        }

        fn clear_messages(&self, session_key: &str) -> std::io::Result<usize> {
            self.inner.clear_messages(session_key)
        }

        fn delete_session(&self, session_key: &str) -> std::io::Result<bool> {
            let deleted = self.inner.delete_session(session_key)?;
            if deleted {
                self.metadata.lock().unwrap().remove(session_key);
            }
            Ok(deleted)
        }

        fn get_session_metadata(&self, session_key: &str) -> Option<SessionMetadata> {
            self.metadata
                .lock()
                .unwrap()
                .get(session_key)
                .cloned()
                .or_else(|| self.inner.get_session_metadata(session_key))
        }

        fn session_exists(&self, session_key: &str) -> bool {
            self.metadata.lock().unwrap().contains_key(session_key)
                || self.inner.session_exists(session_key)
        }
    }

    fn session_metadata(
        key: &str,
        agent_alias: Option<&str>,
        channel_id: Option<&str>,
        message_count: usize,
    ) -> SessionMetadata {
        SessionMetadata {
            key: key.to_string(),
            name: None,
            created_at: Utc::now(),
            last_activity: Utc::now(),
            message_count,
            agent_alias: agent_alias.map(str::to_string),
            channel_id: channel_id.map(str::to_string),
            room_id: None,
            sender_id: None,
            principal_id: None,
        }
    }

    fn seeded_metadata_backend(
        metadata: Vec<SessionMetadata>,
    ) -> (TempDir, Arc<dyn SessionBackend>) {
        let (tmp, inner) = seeded_backend();
        (tmp, Arc::new(MetadataBackend::new(inner, metadata)))
    }

    // ── Session ID validation tests ─────────────────────────────────

    #[test]
    fn validate_session_id_rejects_empty() {
        assert_eq!(validate_session_id(""), Err(SessionValidationError::Empty));
    }

    #[test]
    fn validate_session_id_rejects_whitespace_only() {
        assert_eq!(
            validate_session_id("   "),
            Err(SessionValidationError::Empty)
        );
    }

    #[test]
    fn validate_session_id_rejects_non_alphanumeric() {
        assert_eq!(
            validate_session_id("///"),
            Err(SessionValidationError::NoAlphanumeric)
        );
    }

    #[test]
    fn validate_session_id_accepts_valid_id() {
        assert_eq!(validate_session_id("test_session_id"), Ok(()));
    }

    #[test]
    fn validation_error_message_starts_with_invalid() {
        assert!(
            SessionValidationError::Empty
                .message()
                .starts_with("Invalid")
        );
        assert!(
            SessionValidationError::NoAlphanumeric
                .message()
                .starts_with("Invalid")
        );
    }

    // ── SessionsListTool tests ──────────────────────────────────────

    #[tokio::test]
    async fn list_empty_sessions() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsListTool::new(backend);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No active sessions"));
    }

    #[tokio::test]
    async fn list_sessions_shows_all() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsListTool::new(backend);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("2 session(s)"));
        assert!(result.output.contains("telegram__alice"));
        assert!(result.output.contains("discord__bob"));
    }

    #[tokio::test]
    async fn list_sessions_respects_limit() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsListTool::new(backend);
        let result = tool.execute(json!({"limit": 1})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("1 session(s)"));
    }

    #[tokio::test]
    async fn list_sessions_extracts_channel() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsListTool::new(backend);
        let result = tool.execute(json!({})).await.unwrap();
        assert!(result.output.contains("channel=telegram"));
        assert!(result.output.contains("channel=discord"));
    }

    #[test]
    fn list_tool_name_and_schema() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsListTool::new(backend);
        assert_eq!(tool.name(), "sessions_list");
        assert!(tool.parameters_schema()["properties"]["limit"].is_object());
    }

    // ── SessionsHistoryTool tests ───────────────────────────────────

    #[tokio::test]
    async fn history_empty_session() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "nonexistent"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("No messages found"));
    }

    #[tokio::test]
    async fn history_returns_messages() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("showing 2/2 messages"));
        assert!(result.output.contains("\n[user] Hello from Alice\n"));
        assert!(result.output.contains("[assistant] Hi Alice"));
    }

    #[tokio::test]
    async fn history_respects_limit() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "telegram__alice", "limit": 1}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("showing 1/2 messages"));
        // Should show only the last message
        assert!(result.output.contains("[assistant]"));
        assert!(!result.output.contains("[user] Hello from Alice"));
    }

    #[tokio::test]
    async fn history_without_session_or_message_id_is_a_parameter_error() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|error| error.starts_with("Missing 'session_id'")),
            "{:?}",
            result.error
        );
    }

    #[tokio::test]
    async fn history_rejects_empty_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool.execute(json!({"session_id": "   "})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[test]
    fn history_tool_name_and_schema() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsHistoryTool::new(backend, test_security());
        assert_eq!(tool.name(), "sessions_history");
        let schema = tool.parameters_schema();
        assert!(schema["properties"]["session_id"].is_object());
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session_id"))
        );
        assert!(schema["properties"]["around_message_id"].is_object());
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("around_message_id"))
        );
    }

    #[tokio::test]
    async fn history_around_message_id_returns_window() {
        let backend = Arc::new(AnchorBackend {
            window_for: 7,
            hits: Vec::new(),
            expect_owner: None,
        });
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "around_message_id": 7,
                "before": 1,
                "after": 1,
                "limit": 1
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("[6] [user] before anchor"));
        assert!(result.output.contains("[7] [assistant] the anchor"));
        assert!(result.output.contains("[8] [user] after anchor"));
        assert!(!result.output.contains("tail only"));
    }

    #[tokio::test]
    async fn history_around_unknown_message_is_empty() {
        let backend = Arc::new(AnchorBackend {
            window_for: 7,
            hits: Vec::new(),
            expect_owner: None,
        });
        let tool = SessionsHistoryTool::new(backend, test_security());
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "around_message_id": 99
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(
            result
                .output
                .contains("No messages found around message 99 in session 'telegram__alice'")
        );
    }

    #[tokio::test]
    async fn anchored_read_includes_the_turns_user_row_and_tool_rows_on_request() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let key = "telegram__alice";
        backend.set_session_agent_alias(key, "rowan").unwrap();
        let row = |kind, role: &str, content: &str, tool: bool| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: tool.then(|| "shell".to_string()),
            tool_call_id: tool.then(|| "call_1".to_string()),
            reasoning_content: None,
        };
        let appended = backend
            .append_turn(
                key,
                &[
                    row(RowKind::User, "user", "list the files", false),
                    row(RowKind::ToolCall, "assistant", "{\"command\":\"ls\"}", true),
                    row(RowKind::ToolResult, "tool", "a.txt b.txt", true),
                    row(RowKind::Assistant, "assistant", "two files", false),
                ],
            )
            .unwrap()
            .unwrap();
        let anchor = appended.last_message_id.unwrap();
        let tool = SessionsHistoryTool::new(Arc::new(backend), test_security());

        let plain = tool
            .execute(
                json!({"session_id": key, "around_message_id": anchor, "before": 1, "after": 0}),
            )
            .await
            .unwrap();
        assert!(plain.success);
        let lines: Vec<&str> = plain.output.lines().skip(1).collect();
        assert_eq!(lines.len(), 2, "{}", plain.output);
        assert!(
            lines[0].ends_with("[user] list the files"),
            "{}",
            plain.output
        );
        assert_eq!(lines[1], format!("[{anchor}] [assistant] two files"));

        let with_tools = tool
            .execute(json!({
                "session_id": key,
                "around_message_id": anchor,
                "before": 1,
                "after": 0,
                "include_tools": true
            }))
            .await
            .unwrap();
        assert!(
            with_tools
                .output
                .contains("] [tool_result shell] a.txt b.txt"),
            "{}",
            with_tools.output
        );
        assert!(with_tools.output.contains("[user] list the files"));
    }

    #[tokio::test]
    async fn stored_reasoning_is_shown_only_on_request() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let key = "telegram__alice";
        backend.set_session_agent_alias(key, "rowan").unwrap();
        let row = |kind, role: &str, content: &str, reasoning: Option<&str>| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: (kind == RowKind::ToolCall).then(|| "shell".to_string()),
            tool_call_id: (kind == RowKind::ToolCall).then(|| "call_1".to_string()),
            reasoning_content: reasoning.map(str::to_string),
        };
        let long: String = (1..=60).map(|n| format!("thought {n}\n")).collect();
        let appended = backend
            .append_turn(
                key,
                &[
                    row(RowKind::User, "user", "list the files", None),
                    row(RowKind::ToolCall, "assistant", "{}", Some("need ls")),
                    row(RowKind::Assistant, "assistant", "two files", Some(&long)),
                ],
            )
            .unwrap()
            .unwrap();
        let answer = appended.last_message_id.unwrap();
        let backend: Arc<dyn SessionBackend> = Arc::new(backend);
        let search = SessionSearchTool::new(backend.clone(), test_security());
        let find = |args: serde_json::Value| {
            let search = &search;
            async move { search.execute(args).await.unwrap() }
        };
        let silent = find(json!({"query": "thought"})).await;
        assert!(silent.output.contains("No matching messages found."));
        let found = find(json!({"query": "thought", "include_reasoning": true})).await;
        assert!(
            found.output.contains(&format!("message_id={answer} "))
                && found.output.contains(" in=reasoning snippet="),
            "{}",
            found.output
        );
        let refused = find(json!({"query": "thought", "include_reasoning": "True"})).await;
        assert!(refused.error.unwrap().contains("'include_reasoning'"));

        let tool = SessionsHistoryTool::new(backend, test_security());
        let read = |args: serde_json::Value| {
            let tool = &tool;
            async move { tool.execute(args).await.unwrap().output.to_string() }
        };

        let default = read(json!({"session_id": key, "include_tools": true})).await;
        assert!(!default.contains("[reasoning]"), "{default}");

        let chat = read(json!({"session_id": key, "include_reasoning": true})).await;
        assert!(
            chat.contains("[assistant] two files\n[reasoning] thought 1\n"),
            "{chat}"
        );
        assert!(chat.contains("thought 50\n… [lines 1-50 of 60; line_offset=50 to continue]"));
        assert!(!chat.contains("need ls"), "{chat}");

        let full = read(json!({
            "session_id": key, "include_tools": true, "include_reasoning": true
        }))
        .await;
        assert!(
            full.contains("[tool_call shell] {}\n[reasoning] need ls\n"),
            "{full}"
        );

        let rest = read(json!({
            "around_message_id": answer, "before": 0, "after": 0,
            "include_reasoning": true, "line_offset": 50
        }))
        .await;
        assert!(
            rest.contains(&format!(
                "[{answer}] [assistant] two files\n[reasoning] thought 51\n"
            )),
            "{rest}"
        );
        assert!(rest.contains("thought 60"));
    }

    #[test]
    fn acp_history_shows_reasoning_only_on_request() {
        use zeroclaw_api::model_provider::ConversationMessage;

        let tmp = TempDir::new().unwrap();
        let store = AcpSessionStore::new(tmp.path()).unwrap();
        store.create_session("s", "alpha", "/tmp/p", None).unwrap();
        store
            .append_turn(
                "s",
                &[
                    ConversationMessage::Chat(ChatMessage::user("q")),
                    ConversationMessage::Chat(
                        ChatMessage::assistant("a").with_reasoning(Some("why".into())),
                    ),
                ],
            )
            .unwrap();
        let session = store.load_session("s").unwrap().unwrap();
        let read = |args: serde_json::Value| {
            render_acp_history(&session, 20, LineWindow::from_args(&args))
                .output
                .to_string()
        };
        assert!(!read(json!({})).contains("[reasoning]"));
        assert!(
            read(json!({"include_reasoning": true})).contains("[assistant] a\n[reasoning] why\n")
        );
    }

    /// Two one-turn sessions, `telegram__alice` owned by `rowan` and
    /// `telegram__bob` owned by `bob_owner`; returns bob's answer row id.
    fn two_owner_backend(
        tmp: &TempDir,
        bob_owner: &str,
    ) -> (zeroclaw_infra::session_sqlite::SqliteSessionBackend, i64) {
        use zeroclaw_infra::session_backend::TranscriptRow;

        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let row = |kind, role: &str, content: &str| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: None,
            tool_call_id: None,
            reasoning_content: None,
        };
        let mut bob_answer = 0;
        for (key, owner, answer) in [
            ("telegram__alice", "rowan", "alice answer"),
            ("telegram__bob", bob_owner, "bob answer"),
        ] {
            backend.set_session_agent_alias(key, owner).unwrap();
            let appended = backend
                .append_turn(
                    key,
                    &[
                        row(RowKind::User, "user", "question"),
                        row(RowKind::Assistant, "assistant", answer),
                    ],
                )
                .unwrap()
                .unwrap();
            bob_answer = appended.last_message_id.unwrap();
        }
        (backend, bob_answer)
    }

    #[tokio::test]
    async fn history_by_message_id_alone_reads_the_owning_session() {
        let tmp = TempDir::new().unwrap();
        let (backend, id) = two_owner_backend(&tmp, "rowan");
        let tool = SessionsHistoryTool::for_agent(
            Arc::new(backend),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"around_message_id": id}))
            .await
            .unwrap();

        assert!(result.success, "{:?}", result.error);
        assert!(result.output.contains("telegram__bob"), "{}", result.output);
        assert!(
            result
                .output
                .contains(&format!("[{id}] [assistant] bob answer")),
            "{}",
            result.output
        );
    }

    #[tokio::test]
    async fn history_by_message_id_hides_another_agents_message() {
        let tmp = TempDir::new().unwrap();
        let (backend, id) = two_owner_backend(&tmp, "other");
        let tool = SessionsHistoryTool::for_agent(
            Arc::new(backend),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let foreign = tool
            .execute(json!({"around_message_id": id}))
            .await
            .unwrap();
        assert!(!foreign.success);
        assert_eq!(
            foreign.error,
            Some(format!("Message #{id} not found in this agent's sessions."))
        );

        let missing = id + 1000;
        let unknown = tool
            .execute(json!({"around_message_id": missing}))
            .await
            .unwrap();
        assert!(!unknown.success);
        assert_eq!(
            unknown.error,
            Some(format!(
                "Message #{missing} not found in this agent's sessions."
            ))
        );
    }

    #[tokio::test]
    async fn around_message_id_accepts_a_hash_prefixed_string() {
        let tmp = TempDir::new().unwrap();
        let (backend, id) = two_owner_backend(&tmp, "rowan");
        let tool = SessionsHistoryTool::new(Arc::new(backend), test_security());

        let numeric = tool
            .execute(json!({"session_id": "telegram__bob", "around_message_id": id}))
            .await
            .unwrap();
        let hashed = tool
            .execute(json!({"session_id": "telegram__bob", "around_message_id": format!("#{id}")}))
            .await
            .unwrap();

        assert!(hashed.success, "{:?}", hashed.error);
        assert_eq!(hashed.output, numeric.output);
        assert!(hashed.output.contains("bob answer"));
    }

    #[tokio::test]
    async fn tool_output_is_read_fifty_lines_at_a_time() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let key = "telegram__alice";
        backend.set_session_agent_alias(key, "rowan").unwrap();
        let long_line = "x".repeat(2500);
        let listing: String = (1..=120).map(|n| format!("line {n}\n")).collect();
        let chat: String = (1..=60).map(|n| format!("chat {n}\n")).collect();
        let row = |kind, role: &str, content: &str, tool: bool| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: tool.then(|| "shell".to_string()),
            tool_call_id: tool.then(|| "call_1".to_string()),
            reasoning_content: None,
        };
        backend
            .append_turn(
                key,
                &[
                    row(RowKind::User, "user", &chat, false),
                    row(RowKind::ToolCall, "assistant", "{\"command\":\"ls\"}", true),
                    row(RowKind::ToolResult, "tool", &listing, true),
                    row(RowKind::ToolResult, "tool", &long_line, true),
                    row(RowKind::Assistant, "assistant", "done", false),
                ],
            )
            .unwrap()
            .unwrap();
        let rows = backend.load_turn_page(key, None, 1, true);
        let listing_id = rows[2].message_id;
        let tool = SessionsHistoryTool::new(Arc::new(backend), test_security());

        let first = tool
            .execute(json!({"session_id": key, "include_tools": true}))
            .await
            .unwrap()
            .output
            .to_string();
        // The chat row is whole; the tool output stops after 50 lines and says
        // how to continue.
        assert!(first.contains("[user] chat 1\n"), "{first}");
        assert!(first.contains("chat 60\n"));
        assert!(!first.contains("line 51\n"));
        assert!(first.contains("[tool_result shell] line 1\nline 2\n"));
        assert!(first.contains("line 50\n… [lines 1-50 of 120; line_offset=50 to continue]\n"));
        // A single long line is cut at 2000 characters, with the remainder counted.
        assert!(first.contains(&format!(
            "{}… [+500 chars; line_offset=0, line_limit=1, char_offset=2000 to continue]\n",
            "x".repeat(2000)
        )));
        assert!(!first.contains(&"x".repeat(2001)));
        // Short bodies carry no marker.
        assert!(first.contains("[tool_call shell] {\"command\":\"ls\"}\n"));

        let page = |line_offset: u64, line_limit: Option<u64>| {
            let mut args = json!({
                "session_id": key,
                "around_message_id": listing_id,
                "before": 0,
                "after": 0,
                "include_tools": true,
                "line_offset": line_offset
            });
            if let Some(limit) = line_limit {
                args["line_limit"] = json!(limit);
            }
            let tool = &tool;
            async move { tool.execute(args).await.unwrap().output.to_string() }
        };

        let second = page(50, None).await;
        assert!(second.contains(&format!("[{listing_id}] [tool_result shell] line 51\n")));
        assert!(
            second.contains("line 100\n… [lines 51-100 of 120; line_offset=100 to continue]\n")
        );
        assert!(!second.contains("line 50\n"));

        let last = page(100, None).await;
        assert!(
            last.contains("line 120\n… [lines 101-120 of 120]\n"),
            "{last}"
        );

        let narrow = page(118, Some(1)).await;
        assert!(
            narrow.contains(
                "shell] line 119\n… [lines 119-119 of 120; line_offset=119 to continue]\n"
            )
        );

        let past = page(500, None).await;
        assert!(past.contains("… [no lines at line_offset=500; 120 lines in total]"));
        // Paging one output returns that row alone, without the turn's question.
        assert!(!past.contains("[user]"), "{past}");
    }

    #[test]
    fn a_long_line_is_paged_by_character() {
        let long = format!(
            "{}{}{}",
            "一".repeat(2000),
            "二".repeat(2000),
            "三".repeat(10)
        );
        let body = format!("short\n{long}\nend");
        let page = |args: serde_json::Value| LineWindow::from_args(&args).apply(&body);

        // The marker names the arguments that continue the line it cuts.
        assert_eq!(
            page(json!({})),
            format!(
                "short\n{}… [+2010 chars; line_offset=1, line_limit=1, char_offset=2000 to continue]\nend",
                "一".repeat(2000)
            )
        );
        let second = page(json!({"line_offset": 1, "line_limit": 1, "char_offset": 2000}));
        assert!(
            second.starts_with(&format!(
                "{}… [+10 chars; line_offset=1, line_limit=1, char_offset=4000 to continue]\n",
                "二".repeat(2000)
            )),
            "{second}"
        );
        let last = page(json!({"line_offset": 1, "line_limit": 1, "char_offset": 4000}));
        assert!(
            last.starts_with(&format!("{}\n… [lines 2-2 of 3", "三".repeat(10))),
            "{last}"
        );
        let past = page(json!({"line_limit": 1, "char_offset": 5}));
        assert!(
            past.starts_with("… [no chars at char_offset=5; 5 chars in this line]\n"),
            "{past}"
        );
    }

    // ── SessionSearchTool tests ─────────────────────────────────────

    #[test]
    fn session_search_schema_requires_query() {
        let tool = SessionSearchTool::new(Arc::new(AnchorBackend::empty()), test_security());
        assert_eq!(tool.name(), "session_search");
        let schema = tool.parameters_schema();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("query"))
        );
    }

    #[tokio::test]
    async fn session_search_blank_query_is_rejected() {
        let tool = SessionSearchTool::new(Arc::new(AnchorBackend::empty()), test_security());
        let result = tool.execute(json!({"query": "   "})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("query"));
    }

    #[tokio::test]
    async fn session_search_rejects_a_non_boolean_ignore_tool_calls() {
        let tool = SessionSearchTool::new(Arc::new(AnchorBackend::empty()), test_security());
        for value in [json!("True"), json!("true"), json!(1)] {
            let result = tool
                .execute(json!({"query": "budget", "ignore_tool_calls": value}))
                .await
                .unwrap();
            assert!(!result.success, "{value}");
            assert!(
                result
                    .error
                    .unwrap()
                    .contains("'ignore_tool_calls': must be a boolean"),
                "{value}"
            );
        }
    }

    #[tokio::test]
    async fn session_search_formats_stub_hits() {
        let tool = SessionSearchTool::new(
            Arc::new(AnchorBackend {
                window_for: 7,
                hits: vec![zeroclaw_infra::session_backend::MessageHit {
                    message_id: 7,
                    session_key: "telegram__alice".into(),
                    role: "tool".into(),
                    kind: RowKind::ToolResult,
                    turn: 3,
                    tool_name: Some("shell".into()),
                    snippet: "hello <b>world</b>\nnext".into(),
                    created_at: "2026-01-01T00:00:00Z".into(),
                    duplicates: 0,
                    in_reasoning: false,
                }],
                expect_owner: None,
            }),
            test_security(),
        );
        let result = tool
            .execute(json!({"query": "world", "session_id": "telegram__alice"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains(
            "message_id=7 session_key=telegram__alice turn=3 kind=tool_result role=tool tool=shell created_at=2026-01-01T00:00:00Z snippet=hello <b>world</b> next"
        ));
    }

    #[tokio::test]
    async fn session_search_falls_back_to_the_closest_messages() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        const ANCHOR: &str = "我们上周六去斯坦利公园散步，顺便讨论了量子纠缠低温实验的预算。";
        const QUESTION: &str = "我上次是不是说过要去斯坦利公园散步";

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        for text in [ANCHOR, "上次的会议改期了", "是不是该出发了", "要去超市买菜"]
        {
            backend.append("s", &ChatMessage::user(text)).unwrap();
        }
        let row = |kind, role: &str, content: &str, tool: bool| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: tool.then(|| "session_search".to_string()),
            tool_call_id: tool.then(|| "call_1".to_string()),
            reasoning_content: None,
        };
        let call = format!("{{\"query\":\"{QUESTION}\"}}");
        backend
            .append_turn(
                "s",
                &[
                    row(RowKind::User, "user", "再找一次", false),
                    row(RowKind::ToolCall, "assistant", &call, true),
                    row(
                        RowKind::ToolResult,
                        "tool",
                        "No matching messages found.",
                        true,
                    ),
                ],
            )
            .unwrap()
            .unwrap();
        let tool = SessionSearchTool::new(Arc::new(backend), test_security());

        let result = tool.execute(json!({"query": QUESTION})).await.unwrap();
        assert!(result.success);
        assert!(
            result.output.starts_with(
                "No exact match. 4 closest message(s) by shared two-character terms, best first:"
            ),
            "{}",
            result.output
        );
        let best = result.output.lines().nth(1).unwrap();
        assert!(best.contains("<b>公园</b><b>散步</b>"), "{best}");
        assert!(
            !result.output.contains("tool=session_search"),
            "{}",
            result.output
        );

        let result = tool.execute(json!({"query": "斯坦利公园"})).await.unwrap();
        assert!(
            result.output.starts_with("Found 1 message(s):"),
            "{}",
            result.output
        );

        let result = tool.execute(json!({"query": "zzqqxx"})).await.unwrap();
        assert_eq!(result.output, "No matching messages found.");
    }

    #[tokio::test]
    async fn session_search_ignore_tool_calls_searches_chat_rows_only() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        const ANCHOR: &str = "我们上周六去斯坦利公园散步，顺便讨论了量子纠缠低温实验的预算。";
        const QUESTION: &str = "我上次是不是说过要去斯坦利公园散步";

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let row = |kind, role: &str, content: &str, tool: Option<&str>| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: tool.map(str::to_string),
            tool_call_id: tool.map(|_| "call_1".to_string()),
            reasoning_content: None,
        };
        backend.append("s", &ChatMessage::user(ANCHOR)).unwrap();
        let document = format!("文档：{QUESTION}，这是变更请求的正文。");
        backend
            .append_turn(
                "s",
                &[
                    row(RowKind::User, "user", "读一下那份文档", None),
                    row(RowKind::Step, "assistant", "先看看斯坦利公园那份文档", None),
                    row(
                        RowKind::ToolCall,
                        "assistant",
                        r#"{"url":"https://example.com/cr"}"#,
                        Some("web_fetch"),
                    ),
                    row(RowKind::ToolResult, "tool", &document, Some("web_fetch")),
                    row(RowKind::Assistant, "assistant", "读完了", None),
                ],
            )
            .unwrap()
            .unwrap();
        let tool = SessionSearchTool::new(Arc::new(backend), test_security());

        let output = tool
            .execute(json!({"query": QUESTION}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(output.starts_with("Found 1 message(s):"), "{output}");
        assert!(output.contains("kind=tool_result"), "{output}");

        let output = tool
            .execute(json!({"query": QUESTION, "ignore_tool_calls": true}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(
            output.starts_with(
                "No exact match. 1 closest message(s) by shared two-character terms, best first:"
            ),
            "{output}"
        );
        assert!(output.contains("kind=user"), "{output}");
        assert!(!output.contains("kind=tool_"), "{output}");
        assert!(!output.contains("kind=step"), "{output}");

        let output = tool
            .execute(json!({"query": "文档"}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(output.starts_with("Found 3 message(s):"), "{output}");

        let output = tool
            .execute(json!({"query": "文档", "ignore_tool_calls": true}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(output.starts_with("Found 1 message(s):"), "{output}");
        assert!(output.contains("kind=user"), "{output}");

        let output = tool
            .execute(json!({"query": "example", "ignore_tool_calls": true}))
            .await
            .unwrap()
            .output
            .to_string();
        assert_eq!(output, "No matching messages found.");
    }

    #[tokio::test]
    async fn session_search_folds_identical_messages() {
        use zeroclaw_infra::session_backend::TranscriptRow;

        const MEM: &str = "Found 1 memories: - [daily] probe: 我们上周六去斯坦利公园散步。";
        const Q: &str = "上周六我们是不是去了公园";

        let tmp = TempDir::new().unwrap();
        let backend = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path())
            .expect("sqlite backend");
        let row = |kind, role: &str, content: &str, tool: Option<&str>| TranscriptRow {
            kind,
            role: role.into(),
            content: content.into(),
            tool_name: tool.map(str::to_string),
            tool_call_id: tool.map(|_| "call_1".to_string()),
            reasoning_content: None,
        };
        backend
            .append("s", &ChatMessage::user("先存一条记忆"))
            .unwrap();
        backend
            .append_turn(
                "s",
                &[
                    row(RowKind::User, "user", "再查几次", None),
                    row(RowKind::ToolResult, "tool", MEM, Some("memory_recall")),
                    row(RowKind::ToolResult, "tool", MEM, Some("memory_recall")),
                    row(RowKind::ToolResult, "tool", MEM, Some("memory_recall")),
                    row(RowKind::Assistant, "assistant", "上周六的事我记下了", None),
                ],
            )
            .unwrap()
            .unwrap();
        let tool = SessionSearchTool::new(Arc::new(backend), test_security());

        let output = tool
            .execute(json!({"query": Q}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(
            output.starts_with(
                "No exact match. 2 closest message(s) by shared two-character terms, best first:"
            ),
            "{output}"
        );
        assert_eq!(output.matches("kind=tool_result").count(), 1, "{output}");
        assert!(output.contains(" duplicates=2 snippet="), "{output}");
        let answer = output
            .lines()
            .find(|line| line.contains("kind=assistant"))
            .unwrap();
        assert!(!answer.contains("duplicates="), "{output}");

        let output = tool
            .execute(json!({"query": "memories"}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(output.starts_with("Found 1 message(s):"), "{output}");
        assert!(output.contains(" duplicates=2 snippet="), "{output}");

        let output = tool
            .execute(json!({"query": Q, "ignore_tool_calls": true}))
            .await
            .unwrap()
            .output
            .to_string();
        assert!(
            output.starts_with(
                "No exact match. 1 closest message(s) by shared two-character terms, best first:"
            ),
            "{output}"
        );
        assert!(output.contains("kind=assistant"), "{output}");
    }

    #[tokio::test]
    async fn session_search_for_agent_passes_owner_filter() {
        let backend = Arc::new(AnchorBackend {
            window_for: 7,
            hits: Vec::new(),
            expect_owner: Some("rowan".into()),
        });
        let tool = SessionSearchTool::for_agent(
            backend,
            test_security(),
            SessionOwnershipScope::with_channels("rowan", ["telegram.default"]),
        );
        let result = tool.execute(json!({"query": "anything"})).await.unwrap();
        assert!(result.success);
        assert!(result.output.contains("No matching messages found."));
    }

    #[tokio::test]
    async fn history_for_agent_rejects_foreign_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            Some("sable"),
            None,
            2,
        )]);
        let tool = SessionsHistoryTool::for_agent(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "around_message_id": 1
            }))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("owned by agent 'sable'"));
    }

    // ── SessionsSendTool tests ──────────────────────────────────────

    #[tokio::test]
    async fn send_appends_message_to_existing_session() {
        let (_tmp, backend) = test_backend();
        backend
            .append("telegram__alice", &ChatMessage::user("Hello from Alice"))
            .unwrap();
        let tool = SessionsSendTool::new(backend.clone(), test_security());
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "message": "Hello from another agent"
            }))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("Legacy content appended"));
        assert!(result.output.contains("ordinary 'user' message"));
        assert!(result.output.contains("No notification, live delivery"));
        assert!(result.output.contains("send_message_to_peer"));

        // Verify message was appended
        let messages = backend.load("telegram__alice");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].role, "user");
        assert_eq!(messages[1].content, "Hello from another agent");
    }

    #[tokio::test]
    async fn send_to_existing_session() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionsSendTool::new(backend.clone(), test_security());
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "message": "Inter-agent message"
            }))
            .await
            .unwrap();
        assert!(result.success);

        let messages = backend.load("telegram__alice");
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].content, "Inter-agent message");
    }

    #[tokio::test]
    async fn send_to_gateway_session_accepts_dashboard_session_id() {
        let (_tmp, backend) = test_backend();
        backend
            .append(
                "gw_operator-1",
                &ChatMessage::assistant("Existing dashboard message"),
            )
            .unwrap();
        let tool = SessionsSendTool::new(backend.clone(), test_security());

        let result = tool
            .execute(json!({
                "session_id": "operator-1",
                "message": "Wake up"
            }))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("gw_operator-1"));

        let gateway_messages = backend.load("gw_operator-1");
        assert_eq!(gateway_messages.len(), 2);
        assert_eq!(gateway_messages[1].role, "user");
        assert_eq!(gateway_messages[1].content, "Wake up");
        assert!(backend.load("operator-1").is_empty());
    }

    #[tokio::test]
    async fn send_rejects_unknown_session() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend.clone(), test_security());

        let result = tool
            .execute(json!({
                "session_id": "operator-1",
                "message": "Wake up"
            }))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("not found")
        );
        assert!(backend.load("operator-1").is_empty());
        assert!(backend.load("gw_operator-1").is_empty());
    }

    #[tokio::test]
    async fn send_rejects_empty_message() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        let result = tool
            .execute(json!({
                "session_id": "telegram__alice",
                "message": "   "
            }))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("empty"));
    }

    #[tokio::test]
    async fn send_rejects_empty_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        let result = tool
            .execute(json!({
                "session_id": "",
                "message": "hello"
            }))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[tokio::test]
    async fn send_rejects_non_alphanumeric_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        let result = tool
            .execute(json!({
                "session_id": "///",
                "message": "hello"
            }))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[tokio::test]
    async fn send_missing_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        let result = tool.execute(json!({"message": "hi"})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("session_id"));
    }

    #[tokio::test]
    async fn send_missing_message() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        let result = tool.execute(json!({"session_id": "telegram__alice"})).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("message"));
    }

    #[test]
    fn send_tool_name_and_schema() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsSendTool::new(backend, test_security());
        assert_eq!(tool.name(), "sessions_send");
        let description = tool.description();
        assert!(description.contains("Deprecated legacy compatibility tool"));
        assert!(description.contains("does not notify or run the session"));
        assert!(description.contains("send_message_to_peer"));
        let schema = tool.parameters_schema();
        assert!(
            schema["properties"]["message"]["description"]
                .as_str()
                .unwrap()
                .contains("does not notify or run the session")
        );
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session_id"))
        );
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("message"))
        );
    }

    // ── SessionsCurrentTool tests ──────────────────────────────────

    #[tokio::test]
    async fn sessions_current_returns_key_when_scoped() {
        let (tmp, backend) = test_backend();
        let _ = tmp;
        backend
            .append("gw_test-123", &ChatMessage::user("hello"))
            .unwrap();

        let tool = SessionsCurrentTool::new(backend);
        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some("gw_test-123".into()), tool.execute(json!({})))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("gw_test-123"));
        assert!(result.output.contains("Messages: 1"));
    }

    #[tokio::test]
    async fn sessions_current_fails_without_scope() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsCurrentTool::new(backend);

        let result = tool.execute(json!({})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("No active session context"));
    }

    #[tokio::test]
    async fn sessions_current_includes_name() {
        let tmp = TempDir::new().unwrap();
        let sqlite = zeroclaw_infra::session_sqlite::SqliteSessionBackend::new(tmp.path()).unwrap();
        let backend: Arc<dyn SessionBackend> = Arc::new(sqlite);
        backend
            .append("gw_named", &ChatMessage::user("hi"))
            .unwrap();
        backend.set_session_name("gw_named", "My Chat").unwrap();

        let tool = SessionsCurrentTool::new(backend);
        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some("gw_named".into()), tool.execute(json!({})))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("My Chat"));
    }

    #[tokio::test]
    async fn sessions_current_unknown_key_still_succeeds() {
        let (_tmp, backend) = test_backend();
        let tool = SessionsCurrentTool::new(backend);

        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some("gw_unknown".into()), tool.execute(json!({})))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("gw_unknown"));
        assert!(!result.output.contains("Messages:"));
    }

    // ── SessionResetTool tests ─────────────────────────────────────

    #[tokio::test]
    async fn reset_clears_messages() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionResetTool::new(backend.clone(), test_security());
        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("2 messages cleared"));

        // Verify messages are gone
        let messages = backend.load("telegram__alice");
        assert!(messages.is_empty());
    }

    #[tokio::test]
    async fn reset_empty_session_is_noop() {
        let (_tmp, backend) = test_backend();
        let tool = SessionResetTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "nonexistent"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("already empty"));
    }

    #[tokio::test]
    async fn reset_does_not_affect_other_sessions() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionResetTool::new(backend.clone(), test_security());
        tool.execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        // Bob's session should be untouched
        let bob_msgs = backend.load("discord__bob");
        assert_eq!(bob_msgs.len(), 1);
    }

    #[tokio::test]
    async fn reset_scoped_allows_own_agent_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            Some("rowan"),
            None,
            2,
        )]);
        let tool = SessionResetTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("2 messages cleared"));
        assert!(backend.load("telegram__alice").is_empty());
    }

    #[tokio::test]
    async fn reset_scoped_denies_other_agent_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            Some("sable"),
            None,
            2,
        )]);
        let tool = SessionResetTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap().contains("owned by agent 'sable'"));
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn reset_scoped_allows_owned_channel_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            None,
            Some("telegram.default"),
            2,
        )]);
        let tool = SessionResetTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::with_channels("rowan", ["telegram.default"]),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(backend.load("telegram__alice").is_empty());
    }

    #[tokio::test]
    async fn reset_scoped_denies_unowned_channel_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            None,
            Some("telegram.default"),
            2,
        )]);
        let tool = SessionResetTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::with_channels("rowan", ["discord.default"]),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap().contains("not owned by agent 'rowan'"));
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn reset_scoped_denies_legacy_unattributed_session() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionResetTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .unwrap()
                .contains("no agent or channel ownership metadata")
        );
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn reset_rejects_empty_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionResetTool::new(backend, test_security());
        let result = tool.execute(json!({"session_id": ""})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[test]
    fn reset_tool_name_and_schema() {
        let (_tmp, backend) = test_backend();
        let tool = SessionResetTool::new(backend, test_security());
        assert_eq!(tool.name(), "sessions_reset");
        let schema = tool.parameters_schema();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session_id"))
        );
    }

    // ── SessionDeleteTool tests ────────────────────────────────────

    #[tokio::test]
    async fn delete_removes_session() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionDeleteTool::new(backend.clone(), test_security());
        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("deleted"));

        // Verify session is gone
        let messages = backend.load("telegram__alice");
        assert!(messages.is_empty());
    }

    #[tokio::test]
    async fn delete_nonexistent_session_succeeds() {
        let (_tmp, backend) = test_backend();
        let tool = SessionDeleteTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "nonexistent"}))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("not found"));
    }

    #[tokio::test]
    async fn delete_does_not_affect_other_sessions() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionDeleteTool::new(backend.clone(), test_security());
        tool.execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        // Bob's session should be untouched
        let bob_msgs = backend.load("discord__bob");
        assert_eq!(bob_msgs.len(), 1);
    }

    #[tokio::test]
    async fn delete_scoped_allows_own_agent_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            Some("rowan"),
            None,
            2,
        )]);
        let tool = SessionDeleteTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(result.output.contains("deleted"));
        assert!(backend.load("telegram__alice").is_empty());
    }

    #[tokio::test]
    async fn delete_scoped_denies_other_agent_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            Some("sable"),
            None,
            2,
        )]);
        let tool = SessionDeleteTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap().contains("owned by agent 'sable'"));
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn delete_scoped_allows_owned_channel_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            None,
            Some("telegram.default"),
            2,
        )]);
        let tool = SessionDeleteTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::with_channels("rowan", ["telegram.default"]),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(result.success);
        assert!(backend.load("telegram__alice").is_empty());
    }

    #[tokio::test]
    async fn delete_scoped_denies_unowned_channel_session() {
        let (_tmp, backend) = seeded_metadata_backend(vec![session_metadata(
            "telegram__alice",
            None,
            Some("telegram.default"),
            2,
        )]);
        let tool = SessionDeleteTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::with_channels("rowan", ["discord.default"]),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(result.error.unwrap().contains("not owned by agent 'rowan'"));
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn delete_scoped_denies_legacy_unattributed_session() {
        let (_tmp, backend) = seeded_backend();
        let tool = SessionDeleteTool::for_agent(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
        );

        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();

        assert!(!result.success);
        assert!(
            result
                .error
                .unwrap()
                .contains("no agent or channel ownership metadata")
        );
        assert_eq!(backend.load("telegram__alice").len(), 2);
    }

    #[tokio::test]
    async fn delete_rejects_empty_session_id() {
        let (_tmp, backend) = test_backend();
        let tool = SessionDeleteTool::new(backend, test_security());
        let result = tool.execute(json!({"session_id": "   "})).await.unwrap();
        assert!(!result.success);
        assert!(result.error.is_some());
    }

    #[test]
    fn delete_tool_name_and_schema() {
        let (_tmp, backend) = test_backend();
        let tool = SessionDeleteTool::new(backend, test_security());
        assert_eq!(tool.name(), "sessions_delete");
        let schema = tool.parameters_schema();
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("session_id"))
        );
    }

    // ── NoOpDeleteBackend (test helper) ────────────────────────────

    /// Delegates everything except delete_session, which uses the trait
    /// default (returns Ok(false) without deleting anything).
    /// Coupled to SessionBackend's default — if that default changes,
    /// this wrapper's behavior changes too.
    struct NoOpDeleteBackend(Arc<dyn SessionBackend>);

    impl SessionBackend for NoOpDeleteBackend {
        fn load(&self, key: &str) -> Vec<ChatMessage> {
            self.0.load(key)
        }
        fn append(&self, key: &str, msg: &ChatMessage) -> std::io::Result<()> {
            self.0.append(key, msg)
        }
        fn remove_last(&self, key: &str) -> std::io::Result<bool> {
            self.0.remove_last(key)
        }
        fn list_sessions(&self) -> Vec<String> {
            self.0.list_sessions()
        }
    }

    #[tokio::test]
    async fn delete_detects_noop_backend() {
        let (_tmp, inner) = seeded_backend();
        let backend: Arc<dyn SessionBackend> = Arc::new(NoOpDeleteBackend(inner));
        let tool = SessionDeleteTool::new(backend, test_security());
        let result = tool
            .execute(json!({"session_id": "telegram__alice"}))
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("could not be deleted"));
    }

    fn acp_fixture() -> (
        TempDir,
        Arc<AcpSessionStore>,
        AcpSessionReadView,
        String,
        String,
        String,
    ) {
        let tmp = TempDir::new().unwrap();
        let store = Arc::new(AcpSessionStore::new(tmp.path()).unwrap());
        let current = "11111111-1111-4111-8111-111111111111".to_string();
        let other = "22222222-2222-4222-8222-222222222222".to_string();
        let foreign = "foreign-acp-session".to_string();
        store
            .create_session(&current, "rowan", "/current", None)
            .unwrap();
        store
            .append_turn(
                &current,
                &[zeroclaw_api::model_provider::ConversationMessage::Chat(
                    ChatMessage::user("current prompt"),
                )],
            )
            .unwrap();
        store
            .create_session(&other, "rowan", "/other", None)
            .unwrap();
        store
            .append_turn(
                &other,
                &[zeroclaw_api::model_provider::ConversationMessage::Chat(
                    ChatMessage::assistant("other answer"),
                )],
            )
            .unwrap();
        store
            .create_session(&foreign, "sable", "/foreign", None)
            .unwrap();
        let view = AcpSessionReadView::new(store.clone(), "rowan");
        (tmp, store, view, current, other, foreign)
    }

    #[test]
    fn acp_session_output_fluent_keys_interpolate_protocol_values() {
        let header = session_history_header("session-alpha", 37, 89);
        assert!(header.contains("session-alpha"));
        assert!(header.contains("37"));
        assert!(header.contains("89"));
        assert!(!header.contains("{tool-sessions-history-header}"));

        let channel = tool_msg_with_args("tool-sessions-current-channel", &[("channel", "acp")]);
        assert!(channel.contains("acp"));
        assert!(!channel.contains("{tool-sessions-current-channel}"));

        let unsupported = acp_send_unsupported();
        assert!(unsupported.contains("sessions_send"));
        assert!(unsupported.contains("ACP"));
        assert!(unsupported.contains("Code"));
        assert!(!unsupported.contains("{tool-sessions-send-error-acp-unsupported}"));
    }

    #[tokio::test]
    async fn acp_current_list_and_history_share_owned_session_view() {
        let (_acp_tmp, _store, view, current, other, _foreign) = acp_fixture();
        let (_chat_tmp, backend) = test_backend();
        let current_tool = SessionsCurrentTool::with_acp_sessions(backend.clone(), view.clone());
        let list_tool = SessionsListTool::with_acp_sessions(backend.clone(), view.clone());
        let history_tool = SessionsHistoryTool::with_acp_sessions(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view,
        );

        zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), async {
                let current_result = current_tool.execute(json!({})).await.unwrap();
                assert!(current_result.success);
                assert!(current_result.output.contains(&current));
                let channel =
                    tool_msg_with_args("tool-sessions-current-channel", &[("channel", "acp")]);
                assert!(current_result.output.contains(&channel));

                let list_result = list_tool.execute(json!({})).await.unwrap();
                assert!(list_result.success);
                assert!(list_result.output.contains(&current));
                assert!(list_result.output.contains(&other));

                let current_history = history_tool
                    .execute(json!({"session_id": current}))
                    .await
                    .unwrap();
                assert!(current_history.success);
                assert!(
                    current_history
                        .output
                        .starts_with(&session_history_header(&current, 1, 1))
                );
                assert!(current_history.output.contains("current prompt"));

                let other_history = history_tool
                    .execute(json!({"session_id": other}))
                    .await
                    .unwrap();
                assert!(other_history.success);
                assert!(
                    other_history
                        .output
                        .starts_with(&session_history_header(&other, 1, 1))
                );
                assert!(other_history.output.contains("other answer"));
            })
            .await;
    }

    #[tokio::test]
    async fn history_around_message_id_rejects_owned_acp_session() {
        let (_acp_tmp, _store, view, current, _other, _foreign) = acp_fixture();
        let (_chat_tmp, backend) = test_backend();
        let history = SessionsHistoryTool::with_acp_sessions(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view,
        );

        zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), async {
                let result = history
                    .execute(json!({"session_id": current, "around_message_id": 1}))
                    .await
                    .unwrap();
                assert!(!result.success);
                assert!(result.error.unwrap().contains("ACP"));
            })
            .await;
    }

    #[tokio::test]
    async fn killed_acp_targets_are_hidden_from_list_but_owned_history_remains_readable() {
        let (_acp_tmp, store, view, current, other, foreign) = acp_fixture();
        store
            .append_turn(
                &foreign,
                &[zeroclaw_api::model_provider::ConversationMessage::Chat(
                    ChatMessage::assistant("foreign retained answer"),
                )],
            )
            .unwrap();
        assert!(store.mark_session_killed(&other).unwrap());
        assert!(store.mark_session_killed(&foreign).unwrap());
        let (_chat_tmp, backend) = test_backend();
        let list = SessionsListTool::with_acp_sessions(backend.clone(), view.clone());
        let history = SessionsHistoryTool::with_acp_sessions(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view,
        );

        zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), async {
                let listed = list.execute(json!({})).await.unwrap();
                assert!(listed.success);
                assert!(listed.output.contains(&current));
                assert!(!listed.output.contains(&other));
                assert!(!listed.output.contains(&foreign));

                let owned = history.execute(json!({"session_id": other})).await.unwrap();
                assert!(owned.success);
                assert!(owned.output.contains("other answer"));

                let denied = history
                    .execute(json!({"session_id": foreign}))
                    .await
                    .unwrap();
                let missing = history
                    .execute(json!({"session_id": "missing-acp-session"}))
                    .await
                    .unwrap();
                assert!(!denied.success);
                assert!(!missing.success);
                assert!(!denied.output.contains("foreign retained answer"));
                assert_eq!(
                    denied.error.unwrap().replace(&foreign, "<id>"),
                    missing
                        .error
                        .unwrap()
                        .replace("missing-acp-session", "<id>")
                );
            })
            .await;

        assert!(store.is_session_killed(&other).unwrap());
        assert!(store.is_session_killed(&foreign).unwrap());
    }

    #[tokio::test]
    async fn acp_list_unions_before_sorting_and_limit() {
        let (_acp_tmp, _store, view, current, _other, _foreign) = acp_fixture();
        let (_chat_tmp, inner) = test_backend();
        let old_chat = SessionMetadata {
            key: "telegram__old".into(),
            name: None,
            created_at: Utc::now() - chrono::Duration::days(2),
            last_activity: Utc::now() - chrono::Duration::days(1),
            message_count: 1,
            agent_alias: Some("rowan".into()),
            channel_id: Some("telegram.default".into()),
            room_id: None,
            sender_id: None,
            principal_id: None,
        };
        let backend: Arc<dyn SessionBackend> =
            Arc::new(MetadataBackend::new(inner, vec![old_chat]));
        let tool = SessionsListTool::with_acp_sessions(backend, view);

        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), tool.execute(json!({"limit": 1})))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("channel=acp"));
        assert!(!result.output.contains("telegram__old"));
    }

    #[tokio::test]
    async fn non_acp_invocation_for_same_alias_remains_chat_only() {
        let (_acp_tmp, _store, view, current, _other, _foreign) = acp_fixture();
        let (_chat_tmp, backend) = seeded_backend();
        let tool = SessionsListTool::with_acp_sessions(backend, view);

        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some("telegram__alice".into()), tool.execute(json!({})))
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("telegram__alice"));
        assert!(!result.output.contains(&current));
    }

    #[tokio::test]
    async fn foreign_acp_uuid_is_indistinguishable_from_unknown_and_send_is_unsupported() {
        let (_acp_tmp, store, view, current, _other, foreign) = acp_fixture();
        let (_chat_tmp, backend) = test_backend();
        let history = SessionsHistoryTool::with_acp_sessions(
            backend.clone(),
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view.clone(),
        );
        let send = SessionsSendTool::with_acp_sessions(backend, test_security(), view);
        let unknown = "missing-acp-session";

        zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), async {
                let foreign_result = history
                    .execute(json!({"session_id": foreign}))
                    .await
                    .unwrap();
                let unknown_result = history
                    .execute(json!({"session_id": unknown}))
                    .await
                    .unwrap();
                assert!(!foreign_result.success);
                assert!(!unknown_result.success);
                assert_eq!(
                    foreign_result.error.unwrap().replace(&foreign, "<id>"),
                    unknown_result.error.unwrap().replace(unknown, "<id>")
                );

                let foreign_send = send
                    .execute(json!({"session_id": foreign, "message": "hello"}))
                    .await
                    .unwrap();
                let unknown_send = send
                    .execute(json!({"session_id": unknown, "message": "hello"}))
                    .await
                    .unwrap();
                assert!(!foreign_send.success);
                assert!(!unknown_send.success);
                assert_eq!(
                    foreign_send.error.unwrap().replace(&foreign, "<id>"),
                    unknown_send.error.unwrap().replace(unknown, "<id>")
                );

                let send_result = send
                    .execute(json!({"session_id": current, "message": "hello"}))
                    .await
                    .unwrap();
                assert!(!send_result.success);
                assert_eq!(send_result.error.unwrap(), acp_send_unsupported());
            })
            .await;

        assert_eq!(
            store
                .load_session_for_agent(&current, "rowan")
                .unwrap()
                .unwrap()
                .messages
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn uuid_shaped_chat_key_falls_back_only_when_absent_from_acp_store() {
        let (_acp_tmp, _store, view, current, _other, _foreign) = acp_fixture();
        let (_chat_tmp, inner) = test_backend();
        let chat_uuid = "44444444-4444-4444-8444-444444444444";
        inner
            .append(chat_uuid, &ChatMessage::user("uuid chat message"))
            .unwrap();
        let backend: Arc<dyn SessionBackend> = Arc::new(MetadataBackend::new(
            inner,
            vec![session_metadata(chat_uuid, Some("rowan"), None, 1)],
        ));
        let history = SessionsHistoryTool::with_acp_sessions(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view,
        );

        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(
                Some(current),
                history.execute(json!({"session_id": chat_uuid})),
            )
            .await
            .unwrap();
        assert!(result.success);
        assert!(result.output.contains("uuid chat message"));
    }

    #[tokio::test]
    async fn same_key_collision_prefers_owned_acp_and_is_listed_once() {
        let (_acp_tmp, _store, view, current, _other, _foreign) = acp_fixture();
        let (_chat_tmp, backend) = test_backend();
        backend
            .append(&current, &ChatMessage::user("colliding chat message"))
            .unwrap();
        let list = SessionsListTool::with_acp_sessions(backend.clone(), view.clone());
        let history = SessionsHistoryTool::with_acp_sessions(
            backend,
            test_security(),
            SessionOwnershipScope::for_agent("rowan"),
            view,
        );

        zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current.clone()), async {
                let listed = list.execute(json!({})).await.unwrap();
                assert_eq!(listed.output.matches(&current).count(), 1);

                let result = history
                    .execute(json!({"session_id": current}))
                    .await
                    .unwrap();
                assert!(result.success);
                assert!(result.output.contains("current prompt"));
                assert!(!result.output.contains("colliding chat message"));
            })
            .await;
    }

    #[tokio::test]
    async fn foreign_acp_collision_hides_chat_session_during_owned_acp_turn() {
        let (_acp_tmp, _store, view, current, _other, foreign) = acp_fixture();
        let (_chat_tmp, backend) = test_backend();
        backend
            .append(
                &foreign,
                &ChatMessage::user("colliding foreign chat message"),
            )
            .unwrap();
        let list = SessionsListTool::with_acp_sessions(backend, view);

        let result = zeroclaw_api::TOOL_LOOP_SESSION_KEY
            .scope(Some(current), list.execute(json!({})))
            .await
            .unwrap();

        assert!(result.success);
        assert!(!result.output.contains(&foreign));
        assert!(!result.output.contains("colliding foreign chat message"));
    }
}
