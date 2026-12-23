//! Fixtures shared by the turn characterization tests: this crate's
//! `agent::turn_characterization` and the channel orchestrator's
//! `orchestrator::turn_characterization`, which reaches them through the
//! `test-util` feature.
//!
//! A scripted model provider, a probe tool that counts its executions, and a
//! memory that records every recall request. None of them reaches a network
//! or a storage backend, so a turn driven through them sees only what its
//! [`Script`] answers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use zeroclaw_api::attribution::{Attributable, MemoryKind, ModelProviderKind, ProviderKind, Role};
use zeroclaw_api::model_provider::{ChatRequest, ChatResponse, ModelProvider, ToolCall};
use zeroclaw_api::tool::{Tool, ToolResult};
use zeroclaw_memory::{Memory, MemoryCategory, MemoryEntry};

/// The probe tool's name.
pub const PROBE: &str = "char_probe";
/// The probe tool's registry description.
pub const PROBE_DESCRIPTION: &str = "char probe registry description";
/// The scripted provider's plain reply.
pub const REPLY: &str = "char reply";
/// The scripted provider's answer to a request for a final summary.
pub const SUMMARY: &str = "char final summary";

// ── Scripted provider ───────────────────────────────────────────────────────

/// How the provider answers each tool-loop request.
#[derive(Clone, Copy)]
pub enum Script {
    Reply,
    /// Two identical text-protocol probe calls in the first response, then a
    /// reply.
    DoubleProbe,
    /// A fresh text-protocol probe call on every request; the max-iteration
    /// summary prompt gets [`SUMMARY`].
    ProbeForever,
    /// Native tool calling: a fresh native probe call whenever the request
    /// offers tools, and [`SUMMARY`] when it offers none. The only script for
    /// which the provider reports native tool support.
    NativeProbeWhileOffered,
    /// A reply after this many seconds.
    Slow(u64),
}

/// One tool-loop request as the provider received it.
pub struct Request {
    /// (role, content) of each message.
    pub messages: Vec<(String, String)>,
    /// Names of the native tool specs offered; `None` when it offered none.
    pub tools: Option<Vec<String>>,
}

/// Every tool-loop request the provider received, in order.
pub type Sent = Arc<Mutex<Vec<Request>>>;

/// Answers each tool-loop request from its [`Script`] and records it in
/// `sent`.
pub struct ScriptedProvider {
    pub script: Script,
    pub sent: Sent,
}

impl Attributable for ScriptedProvider {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
    }
    fn alias(&self) -> &str {
        "char"
    }
}

#[async_trait]
impl ModelProvider for ScriptedProvider {
    /// Not a tool-loop request, so not recorded. Only the channel turn's
    /// reply-intent precheck calls this; it always votes to reply, so every
    /// channel turn reaches the tool loop.
    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<String> {
        Ok("REPLY".into())
    }

    fn supports_native_tools(&self) -> bool {
        matches!(self.script, Script::NativeProbeWhileOffered)
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<ChatResponse> {
        let messages: Vec<(String, String)> = request
            .messages
            .iter()
            .map(|message| (message.role.clone(), message.content.clone()))
            .collect();
        let summary_prompt = messages.last().is_some_and(|(_, content)| {
            content.contains(crate::agent::history_trim::MAX_ITERATION_SUMMARY_PROMPT_SUFFIX)
        });
        let tools: Option<Vec<String>> = request
            .tools
            .map(|specs| specs.iter().map(|spec| spec.name.clone()).collect());
        let tools_offered = tools.is_some();
        let index = {
            let mut sent = self.sent.lock();
            sent.push(Request { messages, tools });
            sent.len()
        };
        let text_probe = |n: usize| {
            format!("<tool_call>{{\"name\":\"{PROBE}\",\"arguments\":{{\"n\":{n}}}}}</tool_call>")
        };
        let (text, tool_calls) = match self.script {
            Script::DoubleProbe if index == 1 => (
                Some(format!("{}\n{}", text_probe(1), text_probe(1))),
                Vec::new(),
            ),
            Script::ProbeForever if summary_prompt => (Some(SUMMARY.into()), Vec::new()),
            Script::ProbeForever => (Some(text_probe(index)), Vec::new()),
            Script::NativeProbeWhileOffered if tools_offered => (
                None,
                vec![ToolCall {
                    id: format!("char-call-{index}"),
                    name: PROBE.into(),
                    arguments: format!("{{\"n\":{index}}}"),
                    extra_content: None,
                }],
            ),
            Script::NativeProbeWhileOffered => (Some(SUMMARY.into()), Vec::new()),
            Script::Slow(secs) => {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                (Some(REPLY.into()), Vec::new())
            }
            Script::Reply | Script::DoubleProbe => (Some(REPLY.into()), Vec::new()),
        };
        Ok(ChatResponse {
            text,
            tool_calls,
            usage: None,
            reasoning_content: None,
        })
    }
}

// ── Probe tool ──────────────────────────────────────────────────────────────

/// Counts its executions. No hand-written description table names it.
pub struct ProbeTool(pub Arc<AtomicUsize>);

zeroclaw_api::mock_tool_attribution!(ProbeTool);

#[async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &str {
        PROBE
    }
    fn description(&self) -> &str {
        PROBE_DESCRIPTION
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {"n": {"type": "integer"}}})
    }
    async fn execute(&self, _args: serde_json::Value) -> anyhow::Result<ToolResult> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ToolResult::ok("probe ran"))
    }
}

// ── Recall-recording memory ─────────────────────────────────────────────────

/// The `(session scope, limit)` of each recall request, in order.
pub type Recalls = Arc<Mutex<Vec<(Option<String>, usize)>>>;

/// Records the session scope and `limit` of every recall request and returns
/// nothing, so it sees what the caller asks for, not what a storage backend
/// would fetch.
pub struct RecallLog(pub Recalls);

impl Attributable for RecallLog {
    fn role(&self) -> Role {
        Role::Memory(MemoryKind::InMemory)
    }
    fn alias(&self) -> &str {
        "char-recall"
    }
}

#[async_trait]
impl Memory for RecallLog {
    fn name(&self) -> &str {
        "char-recall"
    }
    async fn store(
        &self,
        _key: &str,
        _content: &str,
        _category: MemoryCategory,
        _session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall(
        &self,
        _query: &str,
        limit: usize,
        session_id: Option<&str>,
        _since: Option<&str>,
        _until: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.0.lock().push((session_id.map(str::to_string), limit));
        Ok(Vec::new())
    }
    async fn get(&self, _key: &str) -> anyhow::Result<Option<MemoryEntry>> {
        Ok(None)
    }
    async fn list(
        &self,
        _category: Option<&MemoryCategory>,
        _session_id: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        Ok(Vec::new())
    }
    async fn forget(&self, _key: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn forget_for_agent(&self, _key: &str, _agent_id: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    async fn count(&self) -> anyhow::Result<usize> {
        Ok(0)
    }
    async fn health_check(&self) -> bool {
        true
    }
    async fn store_with_agent(
        &self,
        _key: &str,
        _content: &str,
        _category: MemoryCategory,
        _session_id: Option<&str>,
        _namespace: Option<&str>,
        _importance: Option<f64>,
        _agent_id: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall_for_agents(
        &self,
        _allowed_agent_ids: &[&str],
        _query: &str,
        limit: usize,
        session_id: Option<&str>,
        _since: Option<&str>,
        _until: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.0.lock().push((session_id.map(str::to_string), limit));
        Ok(Vec::new())
    }
}

// ── Keyword memory ────────────────────────────────────────

/// Recalls every stored fact whose trigger word the query contains.
#[derive(Default)]
pub struct KeywordMemory {
    /// (trigger, key, content)
    facts: Mutex<Vec<(String, String, String)>>,
}

impl KeywordMemory {
    pub fn with(facts: &[(&str, &str, &str)]) -> Arc<Self> {
        let memory = Self::default();
        for (trigger, key, content) in facts {
            memory.learn(trigger, key, content);
        }
        Arc::new(memory)
    }

    pub fn learn(&self, trigger: &str, key: &str, content: &str) {
        let mut facts = self.facts.lock();
        facts.retain(|(_, known, _)| known != key);
        facts.push((trigger.into(), key.into(), content.into()));
    }
}

#[async_trait]
impl Memory for KeywordMemory {
    fn name(&self) -> &str {
        "keyword-fixture"
    }
    async fn store(
        &self,
        _: &str,
        _: &str,
        _: MemoryCategory,
        _: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall(
        &self,
        query: &str,
        _: usize,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        Ok(self
            .facts
            .lock()
            .iter()
            .filter(|(trigger, _, _)| query.contains(trigger.as_str()))
            .map(|(_, key, content)| MemoryEntry {
                principal_id: None,
                id: key.clone(),
                key: key.clone(),
                content: content.clone(),
                category: MemoryCategory::Core,
                timestamp: "2026-01-02T03:04:05Z".into(),
                session_id: None,
                score: None,
                namespace: "default".into(),
                importance: None,
                superseded_by: None,
                kind: None,
                pinned: false,
                tenant_id: None,
                agent_alias: None,
                agent_id: None,
            })
            .collect())
    }
    async fn get(&self, _: &str) -> anyhow::Result<Option<MemoryEntry>> {
        Ok(None)
    }
    async fn list(
        &self,
        _: Option<&MemoryCategory>,
        _: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        Ok(vec![])
    }
    async fn forget(&self, _: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
    async fn forget_for_agent(&self, _: &str, _: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
    async fn count(&self) -> anyhow::Result<usize> {
        Ok(self.facts.lock().len())
    }
    async fn health_check(&self) -> bool {
        true
    }
    async fn store_with_agent(
        &self,
        _: &str,
        _: &str,
        _: MemoryCategory,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<f64>,
        _: Option<&str>,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn recall_for_agents(
        &self,
        _: &[&str],
        query: &str,
        limit: usize,
        session_id: Option<&str>,
        since: Option<&str>,
        until: Option<&str>,
    ) -> anyhow::Result<Vec<MemoryEntry>> {
        self.recall(query, limit, session_id, since, until).await
    }
}

impl Attributable for KeywordMemory {
    fn role(&self) -> Role {
        Role::Memory(MemoryKind::InMemory)
    }
    fn alias(&self) -> &str {
        "KeywordMemory"
    }
}
