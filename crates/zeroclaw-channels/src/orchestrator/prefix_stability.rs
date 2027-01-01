//! Each provider request of a channel conversation extends the one before it.
//!
//! A provider's prompt cache is a prefix cache: a request is served from it
//! only as far as it repeats the previous request byte for byte
//! (`docs/design/prompt-cache-prefix.md`). These tests drive whole channel
//! turns through `process_channel_message` and compare what the provider was
//! sent, request by request.
//!
//! They also pin the other half of the contract: what a turn adds to its
//! user message for the request (the turn context, recalled memory) is
//! request context only. It never reaches the conversation's transcript.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;
use zeroclaw_api::attribution::{Attributable, ChannelKind, ModelProviderKind, ProviderKind, Role};
use zeroclaw_api::channel::{Channel, ChannelMessage, SendMessage};
use zeroclaw_api::model_provider::{ChatRequest, ChatResponse, ModelProvider, ToolCall};
use zeroclaw_config::schema::{
    AliasedAgentConfig, Config, ModelProviderConfig, OpenAIModelProviderConfig, RiskProfileConfig,
    RuntimeProfileConfig,
};
use zeroclaw_memory::{MEMORY_CONTEXT_OPEN, Memory};
use zeroclaw_providers::ChatMessage;
use zeroclaw_runtime::agent::conversation_context::ConversationContexts;
use zeroclaw_runtime::agent::turn_fixtures::{KeywordMemory, PROBE, ProbeTool};
use zeroclaw_runtime::observability::NoopObserver;

use super::{ChannelRuntimeContext, process_channel_message};

const AGENT: &str = "test-agent";
const CHANNEL: &str = "prefix-channel";
const ROOM: &str = "prefix-room";
const PROVIDER_REF: &str = "openai.prefix";
const TURN_CONTEXT: &str = "[turn-context]";

type Requests = Arc<Mutex<Vec<Vec<ChatMessage>>>>;

/// Answers from a queue, then with a plain reply, and records every
/// tool-loop request's messages.
struct QueueProvider {
    responses: Mutex<VecDeque<anyhow::Result<ChatResponse>>>,
    requests: Requests,
    native_tools: bool,
}

impl Attributable for QueueProvider {
    fn role(&self) -> Role {
        Role::Provider(ProviderKind::Model(ModelProviderKind::Custom))
    }
    fn alias(&self) -> &str {
        "prefix"
    }
}

#[async_trait]
impl ModelProvider for QueueProvider {
    /// The reply-intent precheck: always votes to reply. Not recorded.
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
        self.native_tools
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _model: &str,
        _temperature: Option<f64>,
    ) -> anyhow::Result<ChatResponse> {
        self.requests.lock().push(request.messages.to_vec());
        let next = self.responses.lock().pop_front();
        next.unwrap_or_else(|| Ok(text("plain reply")))
    }
}

fn text(reply: &str) -> ChatResponse {
    ChatResponse {
        text: Some(reply.into()),
        tool_calls: Vec::new(),
        usage: None,
        reasoning_content: None,
    }
}

fn native_probe(id: &str) -> ChatResponse {
    ChatResponse {
        text: None,
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: PROBE.into(),
            arguments: "{\"n\":1}".into(),
            extra_content: None,
        }],
        usage: None,
        reasoning_content: None,
    }
}

fn text_probe() -> ChatResponse {
    text(&format!(
        "<tool_call>{{\"name\":\"{PROBE}\",\"arguments\":{{\"n\":1}}}}</tool_call>"
    ))
}

#[derive(Default)]
struct QuietChannel;

impl Attributable for QuietChannel {
    fn role(&self) -> Role {
        Role::Channel(ChannelKind::Webhook)
    }
    fn alias(&self) -> &str {
        "prefix"
    }
}

#[async_trait]
impl Channel for QuietChannel {
    fn name(&self) -> &str {
        CHANNEL
    }
    async fn send(&self, _message: &SendMessage) -> anyhow::Result<()> {
        Ok(())
    }
    async fn listen(&self, _tx: tokio::sync::mpsc::Sender<ChannelMessage>) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Harness {
    _root: tempfile::TempDir,
    ctx: Arc<ChannelRuntimeContext>,
    requests: Requests,
    turns: Mutex<usize>,
}

impl Harness {
    fn new(responses: Vec<ChatResponse>, native_tools: bool, memory: Arc<dyn Memory>) -> Self {
        Self::build(
            responses.into_iter().map(Ok).collect(),
            native_tools,
            memory,
            RuntimeProfileConfig::default(),
        )
    }

    fn build(
        responses: Vec<anyhow::Result<ChatResponse>>,
        native_tools: bool,
        memory: Arc<dyn Memory>,
        profile: RuntimeProfileConfig,
    ) -> Self {
        let root = tempfile::TempDir::new().expect("temp root");
        let mut config = Config {
            data_dir: root.path().join("data"),
            config_path: root.path().join("config.toml"),
            ..Default::default()
        };
        config.memory.backend = "none".into();
        config.memory.auto_save = false;
        config.plugins.enabled = false;
        config.plugins.auto_discover = false;
        config.risk_profiles.insert(
            "prefix".into(),
            RiskProfileConfig {
                auto_approve: vec![PROBE.into()],
                ..Default::default()
            },
        );
        config.runtime_profiles.insert("prefix".into(), profile);
        config.providers.models.openai.insert(
            "prefix".into(),
            OpenAIModelProviderConfig {
                base: ModelProviderConfig {
                    model: Some("prefix-model".into()),
                    uri: Some("http://127.0.0.1:9".into()),
                    api_key: Some("prefix-key".into()),
                    ..Default::default()
                },
            },
        );
        config.agents.insert(
            AGENT.into(),
            AliasedAgentConfig {
                model_provider: PROVIDER_REF.into(),
                risk_profile: "prefix".into(),
                runtime_profile: "prefix".into(),
                ..Default::default()
            },
        );
        std::fs::create_dir_all(config.agent_workspace_dir(AGENT)).expect("agent workspace");
        let agent_cfg = config.resolved_agent_config(AGENT).expect("agent resolves");
        let requests = Requests::default();
        let base = super::tests::test_runtime_ctx_with_observer_and_tools(
            Arc::new(QuietChannel) as Arc<dyn Channel>,
            Arc::new(QueueProvider {
                responses: Mutex::new(responses.into()),
                requests: Arc::clone(&requests),
                native_tools,
            }),
            config.clone(),
            agent_cfg,
            PROVIDER_REF,
            None,
            Arc::new(NoopObserver),
            vec![Box::new(ProbeTool(Arc::default()))],
        );
        let ctx = Arc::new(ChannelRuntimeContext {
            workspace_dir: Arc::new(config.agent_workspace_dir(AGENT)),
            memory,
            max_tool_iterations: config.effective_max_tool_iterations(AGENT),
            pacing: config.pacing.clone(),
            ..(*base).clone()
        });
        Self {
            _root: root,
            ctx,
            requests,
            turns: Mutex::new(0),
        }
    }

    fn plain() -> Self {
        Self::new(Vec::new(), false, Arc::new(super::tests::NoopMemory))
    }

    fn replying(responses: Vec<anyhow::Result<ChatResponse>>) -> Self {
        Self::build(
            responses,
            false,
            Arc::new(super::tests::NoopMemory),
            RuntimeProfileConfig::default(),
        )
    }

    /// The same conversation with nothing kept between its turns.
    fn keeping_nothing(mut self) -> Self {
        let ctx = Arc::new(ChannelRuntimeContext {
            live_contexts: Arc::new(ConversationContexts::new(Duration::ZERO, 0)),
            ..(*self.ctx).clone()
        });
        self.ctx = ctx;
        self
    }

    fn request(&self, index: usize) -> Vec<ChatMessage> {
        self.requests.lock()[index].clone()
    }

    fn message(&self, content: &str) -> ChannelMessage {
        let n = {
            let mut turns = self.turns.lock();
            *turns += 1;
            *turns
        };
        ChannelMessage {
            id: format!("prefix-{n}"),
            sender: "prefix-sender".into(),
            reply_target: ROOM.into(),
            content: content.into(),
            channel: CHANNEL.into(),
            timestamp: 1,
            ..Default::default()
        }
    }

    async fn turn(&self, content: &str) {
        let message = self.message(content);
        Box::pin(process_channel_message(
            Arc::clone(&self.ctx),
            message,
            CancellationToken::new(),
        ))
        .await;
    }

    fn history_key(&self) -> String {
        super::runtime_conversation_history_key(self.ctx.as_ref(), &self.message("key"))
    }

    /// The conversation's transcript as the cache holds it.
    fn transcript(&self) -> Vec<ChatMessage> {
        let key = self.history_key();
        self.ctx
            .conversation_histories
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(&key)
            .cloned()
            .unwrap_or_default()
    }
}

/// `next` repeats `previous` message for message and goes on with the reply
/// `previous` got.
#[track_caller]
fn assert_extends(index: usize, previous: &[ChatMessage], next: &[ChatMessage]) {
    assert!(
        next.len() > previous.len(),
        "request {index} must be longer than the one before: {} then {}",
        previous.len(),
        next.len()
    );
    for (at, (before, after)) in previous.iter().zip(next).enumerate() {
        assert_eq!(
            (before.role.as_str(), before.content.as_str()),
            (after.role.as_str(), after.content.as_str()),
            "request {index} rewrote message {at} of the {} the request before it sent",
            previous.len()
        );
    }
    assert_eq!(
        next[previous.len()].role,
        "assistant",
        "request {index}: the reply to the request before comes next"
    );
}

#[track_caller]
fn assert_every_request_extends_the_one_before(requests: &Requests) {
    let requests = requests.lock();
    assert!(requests.len() > 1, "more than one request is needed");
    for (index, pair) in requests.windows(2).enumerate() {
        assert_extends(index + 1, &pair[0], &pair[1]);
    }
}

#[track_caller]
fn assert_transcript_is_clean(transcript: &[ChatMessage]) {
    assert!(!transcript.is_empty(), "the turns left a transcript");
    for row in transcript {
        assert!(
            !row.content.contains(TURN_CONTEXT) && !row.content.contains(MEMORY_CONTEXT_OPEN),
            "request context reached the transcript: {:?}",
            row.content
        );
    }
}

fn facts() -> Arc<KeywordMemory> {
    KeywordMemory::with(&[
        ("deploy", "deploy_target", "production runs on host alpha"),
        (
            "backup",
            "backup_window",
            "backups run at three in the morning",
        ),
    ])
}

/// The turn context names the message it came with, so it differs on every
/// turn; the message it was sent on must go on carrying it.
#[tokio::test]
async fn every_request_extends_the_one_before_across_plain_turns() {
    let h = Harness::plain();
    h.turn("first").await;
    h.turn("second").await;
    h.turn("third").await;

    assert_eq!(h.requests.lock().len(), 3, "one request per turn");
    assert!(
        h.requests.lock()[0]
            .last()
            .is_some_and(|m| m.content.contains(TURN_CONTEXT)),
        "the harness message is sent with a turn context"
    );
    assert_every_request_extends_the_one_before(&h.requests);
    assert_transcript_is_clean(&h.transcript());
}

#[tokio::test]
async fn every_request_extends_the_one_before_across_turns_that_recall_memory() {
    let h = Harness::new(Vec::new(), false, facts());
    h.turn("how do we deploy").await;
    h.turn("nothing to recall here").await;
    h.turn("when is the backup").await;
    h.turn("thanks").await;

    let recalled = h
        .requests
        .lock()
        .iter()
        .filter(|request| {
            request
                .last()
                .is_some_and(|m| m.content.contains(MEMORY_CONTEXT_OPEN))
        })
        .count();
    assert_eq!(recalled, 2, "two of the turns recalled a memory");
    assert_every_request_extends_the_one_before(&h.requests);
    assert_transcript_is_clean(&h.transcript());
}

#[tokio::test]
async fn every_request_extends_the_one_before_with_native_tool_rounds() {
    let h = Harness::new(
        vec![native_probe("call-1"), text("used the probe")],
        true,
        Arc::new(super::tests::NoopMemory),
    );
    h.turn("probe it").await;
    h.turn("and now").await;
    h.turn("and then").await;

    assert_eq!(
        h.requests.lock().len(),
        4,
        "a tool round, then three replies"
    );
    assert_every_request_extends_the_one_before(&h.requests);
    assert_transcript_is_clean(&h.transcript());
}

#[tokio::test]
async fn every_request_extends_the_one_before_with_prompt_mode_tool_rounds() {
    let h = Harness::new(
        vec![text_probe(), text("used the probe")],
        false,
        Arc::new(super::tests::NoopMemory),
    );
    h.turn("probe it").await;
    h.turn("and now").await;
    h.turn("and then").await;

    assert_eq!(
        h.requests.lock().len(),
        4,
        "a tool round, then three replies"
    );
    assert_every_request_extends_the_one_before(&h.requests);
    assert_transcript_is_clean(&h.transcript());
}

/// The transcript cache holds a bounded number of rows and drops from its
/// front. A conversation longer than that must still extend its requests.
#[tokio::test]
async fn every_request_extends_the_one_before_past_the_transcript_cache_bound() {
    let h = Harness::plain();
    let turns = super::MAX_CHANNEL_HISTORY / 2 + 4;
    for n in 0..turns {
        h.turn(&format!("message {n}")).await;
    }

    assert_eq!(h.requests.lock().len(), turns, "one request per turn");
    assert_every_request_extends_the_one_before(&h.requests);
}

/// Where `next` first differs from `previous`, if it does within it.
fn first_rewritten(previous: &[ChatMessage], next: &[ChatMessage]) -> Option<usize> {
    previous
        .iter()
        .zip(next)
        .position(|(before, after)| before.role != after.role || before.content != after.content)
}

/// What keeping the context buys. With nothing kept, each turn is built from
/// the transcript, which holds the earlier messages without the turn context
/// they were sent with: the request stops repeating the one before at the
/// first user message.
#[tokio::test]
async fn with_nothing_kept_a_turn_is_rebuilt_from_the_transcript() {
    let h = Harness::plain().keeping_nothing();
    h.turn("first").await;
    h.turn("second").await;

    let (first, second) = (h.request(0), h.request(1));
    assert_eq!(
        first_rewritten(&first, &second),
        Some(1),
        "the system prompt repeats; the first user message does not"
    );
    assert!(first[1].content.contains(TURN_CONTEXT));
    assert!(!second[1].content.contains(TURN_CONTEXT));
}

/// A turn that fails leaves the conversation's context as it was: the next
/// turn still repeats everything the last completed turn was sent.
#[tokio::test]
async fn a_failed_turn_leaves_the_kept_context_for_the_next_one() {
    let h = Harness::replying(vec![
        Ok(text("reply one")),
        Err(anyhow::Error::msg("provider is down")),
    ]);
    h.turn("first").await;
    h.turn("second").await;
    h.turn("third").await;

    let requests = h.requests.lock().clone();
    let completed = &requests[0];
    let after_failure = requests.last().expect("a request for the third turn");
    assert!(requests.len() >= 3, "the failed turn reached the provider");
    assert_eq!(first_rewritten(completed, after_failure), None);
    assert_eq!(after_failure[completed.len()].content, "reply one");
    assert!(
        after_failure
            .last()
            .is_some_and(|m| m.content.contains("third")),
        "the turn's own message comes last"
    );
    assert_transcript_is_clean(&h.transcript());
}

/// A message the agent only overheard, between two turns, follows what the
/// conversation was last sent.
#[tokio::test]
async fn a_message_nobody_answered_follows_the_kept_rows() {
    let h = Harness::plain();
    h.turn("first").await;
    let overheard = h.message("overheard in the room");
    super::record_passive_context(h.ctx.as_ref(), &overheard, &h.history_key());
    h.turn("second").await;

    assert_every_request_extends_the_one_before(&h.requests);
    assert!(
        h.request(1)
            .iter()
            .any(|m| m.content.contains("overheard in the room")),
        "the overheard message reaches the model"
    );
    assert_transcript_is_clean(&h.transcript());
}

/// A reply the turn withholds is still what the model wrote: the next
/// request repeats it, while the transcript holds the marker.
#[tokio::test]
async fn a_withheld_reply_is_kept_as_the_model_wrote_it() {
    let h = Harness::replying(vec![Ok(text("NO_REPLY"))]);
    h.turn("first").await;
    h.turn("second").await;

    assert_every_request_extends_the_one_before(&h.requests);
    assert_eq!(h.request(1)[2].content, "NO_REPLY");
    assert!(
        h.transcript().iter().all(|row| row.content != "NO_REPLY"),
        "the transcript holds the marker, not the sentinel"
    );
}

/// A memory the conversation already carries is not recalled onto a later
/// message again.
#[tokio::test]
async fn a_memory_the_conversation_carries_is_not_recalled_again() {
    let h = Harness::new(Vec::new(), false, facts());
    h.turn("how do we deploy").await;
    h.turn("deploy it again").await;

    assert_every_request_extends_the_one_before(&h.requests);
    let second = h.request(1);
    assert!(second[1].content.contains(MEMORY_CONTEXT_OPEN));
    assert!(
        !second
            .last()
            .is_some_and(|m| m.content.contains(MEMORY_CONTEXT_OPEN)),
        "the second message recalls nothing new"
    );
}

/// `/new` starts the conversation over: nothing of the old one is sent.
#[tokio::test]
async fn a_new_session_sends_nothing_of_the_old_one() {
    let h = Harness::plain();
    h.turn("first").await;
    super::mark_sender_for_new_session(h.ctx.as_ref(), &h.history_key());
    h.turn("second").await;

    let second = h.request(1);
    assert_eq!(second.len(), 2, "the system prompt and the new message");
    assert!(second[1].content.contains("second"));
}

/// A context is kept for the route its requests went to. A turn on another
/// route starts from the transcript.
#[tokio::test]
async fn a_turn_on_another_route_starts_from_the_transcript() {
    let h = Harness::plain();
    h.turn("first").await;
    let key = h.history_key();
    let route = |model: &str| super::ChannelRouteSelection {
        model_provider: h.ctx.model_provider_ref.to_string(),
        model: model.into(),
        automatic: true,
        api_key: None,
    };
    let same = super::live_context_stamp(&route(h.ctx.model.as_str()));
    let other = super::live_context_stamp(&route("another-model"));
    assert!(h.ctx.live_contexts.snapshot_at(&key, &same).is_some());
    assert!(h.ctx.live_contexts.snapshot_at(&key, &other).is_none());
}

/// The transcript a turn on another route starts from does not hold the todo
/// list the conversation was last sent, so its message carries it.
#[tokio::test]
async fn a_turn_on_another_route_keeps_the_todo_list() {
    let h = Harness::plain();
    h.turn("first").await;
    let key = h.history_key();
    let mut sent = (*h.ctx.live_contexts.latest_snapshot(&key).unwrap()).clone();
    let arguments = r#"{"todos":[{"content":"ship it","status":"in_progress"}]}"#;
    let round = [
        ChatMessage::assistant(
            serde_json::json!({"content": "", "tool_calls": [
                {"id": "t1", "name": "TodoWrite", "arguments": arguments}
            ]})
            .to_string(),
        ),
        ChatMessage::tool(
            serde_json::json!({"tool_call_id": "t1", "content": "1 todos tracked (0 done)"})
                .to_string(),
        ),
    ];
    let reply = sent.rows.len() - 1;
    sent.rows.splice(
        reply..reply,
        round.map(|sent| super::live_context::LiveRow {
            sent,
            transcript: Vec::new(),
        }),
    );
    h.ctx
        .live_contexts
        .store_snapshot(&key, "another route", sent);
    h.turn("second").await;
    h.turn("third").await;

    let second = h.request(1);
    let asked = &second.last().unwrap().content;
    assert!(asked.contains("- [in_progress] ship it\n"), "{asked}");
    assert_extends(2, &second, &h.request(2));
    assert!(
        !h.request(2).last().unwrap().content.contains("ship it"),
        "the note is sent once"
    );
    assert_transcript_is_clean(&h.transcript());
    assert!(!h.transcript().iter().any(|m| m.content.contains("ship it")));
}

/// Ten tool calls after the list was written, the next message asks for the
/// update (`todo_list.remind_after`), and the one after it does not.
#[tokio::test]
async fn a_todo_list_left_behind_is_asked_for_with_the_next_message() {
    let h = Harness::plain();
    h.turn("first").await;
    let key = h.history_key();
    let route = super::live_context_stamp(&super::ChannelRouteSelection {
        model_provider: h.ctx.model_provider_ref.to_string(),
        model: h.ctx.model.to_string(),
        automatic: true,
        api_key: None,
    });
    let mut sent = (*h.ctx.live_contexts.snapshot_at(&key, &route).unwrap()).clone();
    let round = |id: usize, name: &str, arguments: &str, output: &str| {
        [
            ChatMessage::assistant(
                serde_json::json!({"content": "", "tool_calls": [
                    {"id": id.to_string(), "name": name, "arguments": arguments}
                ]})
                .to_string(),
            ),
            ChatMessage::tool(
                serde_json::json!({"tool_call_id": id.to_string(), "content": output}).to_string(),
            ),
        ]
    };
    let list = r#"{"todos":[{"content":"ship it","status":"in_progress"}]}"#;
    let mut rows = round(0, "TodoWrite", list, "1 todos tracked (0 done)").to_vec();
    rows.extend((1..=10).flat_map(|id| round(id, "probe", "{}", "ok")));
    let reply = sent.rows.len() - 1;
    sent.rows.splice(
        reply..reply,
        rows.into_iter().map(|sent| super::live_context::LiveRow {
            sent,
            transcript: Vec::new(),
        }),
    );
    h.ctx.live_contexts.store_snapshot(&key, &route, sent);
    h.turn("second").await;
    h.turn("third").await;

    let second = h.request(1);
    let asked = &second.last().unwrap().content;
    assert!(
        asked.contains("10 tool calls have run") && asked.contains("- [in_progress] ship it\n"),
        "{asked}"
    );
    assert_extends(2, &second, &h.request(2));
    assert!(
        !h.request(2)
            .last()
            .unwrap()
            .content
            .contains("tool calls have run")
    );
    assert_transcript_is_clean(&h.transcript());
}

/// A trim inside a turn drops the oldest turns. The request after it repeats
/// the trimmed one, and the transcript the trim wrote back is clean.
#[tokio::test]
async fn the_request_after_a_trim_extends_the_trimmed_one() {
    let padding = "x".repeat(4_000);
    let memory = Arc::new(KeywordMemory::default());
    for turn in 0..30 {
        memory.learn(
            &format!("topic-{turn:02}-"),
            &format!("fact_{turn:02}"),
            &format!("the answer to question {turn:02}"),
        );
    }
    let replies = (0..40)
        .map(|index| Ok(text(&format!("reply {index} {padding}"))))
        .collect();
    let mut profile = RuntimeProfileConfig::default();
    profile.context.request_token_ceiling = Some(40_000);
    profile.context.trim_threshold_percent = 30;
    profile.context.keep_recent_turns = Some(3);
    let h = Harness::build(replies, false, memory, profile);

    let crumb = zeroclaw_runtime::agent::history_trim::breadcrumb();
    let trimmed_at = |h: &Harness| {
        h.requests
            .lock()
            .iter()
            .position(|request| request.iter().any(|m| m.content == crumb.content))
    };
    let mut turn = 0usize;
    while trimmed_at(&h).is_none() {
        assert!(turn < 30, "the budget must be crossed within thirty turns");
        h.turn(&format!("topic-{turn:02}- question {padding}"))
            .await;
        turn += 1;
    }
    let trimming = trimmed_at(&h).expect("a trimmed request");
    assert!(trimming >= 3, "turns were sent before the trim");
    for index in 1..trimming {
        assert_extends(index, &h.request(index - 1), &h.request(index));
    }
    let trimmed = h.request(trimming);
    assert!(
        trimmed
            .iter()
            .filter(|m| m.role == "user" && m.content.contains(MEMORY_CONTEXT_OPEN))
            .count()
            >= 2,
        "the turns the trim kept still carry what they recalled"
    );
    assert_transcript_is_clean(&h.transcript());

    h.turn("anything else").await;
    assert_extends(trimming + 1, &trimmed, &h.request(trimming + 1));
    assert_transcript_is_clean(&h.transcript());
}
