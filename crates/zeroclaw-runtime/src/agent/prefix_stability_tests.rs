//! Each provider request of a conversation extends the one before it.
//!
//! A provider's prompt cache is a prefix cache: a request is served from it
//! only as far as it repeats the previous request byte for byte. These tests
//! drive whole turns and compare what the provider was sent, request by
//! request, in the cases that used to rewrite an earlier message: memory
//! recalled onto the user message of a turn.
//!
//! They also pin the other half of the contract: the recalled-memory
//! preamble is request context only. It never reaches the agent's history,
//! which is what every store persists.

use super::*;
use crate::agent::turn_fixtures::KeywordMemory;
use async_trait::async_trait;
use parking_lot::Mutex as PlMutex;
use zeroclaw_memory::MEMORY_CONTEXT_OPEN;

type Requests = Arc<PlMutex<Vec<Vec<ChatMessage>>>>;
/// The tool names each request offered, `None` for a request without tools.
type RequestTools = Arc<PlMutex<Vec<Option<Vec<String>>>>>;

/// Answers from a script and records every request's messages.
struct RecordingProvider {
    responses: PlMutex<Vec<zeroclaw_providers::ChatResponse>>,
    requests: Requests,
    request_tools: RequestTools,
    /// Declares native tool calling and vision, as a provider that is sent
    /// tool definitions and pictures does.
    wire: bool,
}

#[async_trait]
impl ModelProvider for RecordingProvider {
    fn supports_native_tools(&self) -> bool {
        self.wire
    }

    fn supports_vision(&self) -> bool {
        self.wire
    }

    fn has_stable_request_identity(&self, _model: &str) -> bool {
        true
    }

    async fn chat_with_system(
        &self,
        _system_prompt: Option<&str>,
        _message: &str,
        _model: &str,
        _temperature: Option<f64>,
    ) -> Result<String> {
        Ok("ok".into())
    }

    async fn chat(
        &self,
        request: ChatRequest<'_>,
        _model: &str,
        _temperature: Option<f64>,
    ) -> Result<zeroclaw_providers::ChatResponse> {
        self.requests.lock().push(request.messages.to_vec());
        self.request_tools.lock().push(
            request
                .tools
                .map(|tools| tools.iter().map(|tool| tool.name.clone()).collect()),
        );
        let mut responses = self.responses.lock();
        if responses.is_empty() {
            return Ok(text("done"));
        }
        Ok(responses.remove(0))
    }
}

impl ::zeroclaw_api::attribution::Attributable for RecordingProvider {
    fn role(&self) -> ::zeroclaw_api::attribution::Role {
        ::zeroclaw_api::attribution::Role::Provider(
            ::zeroclaw_api::attribution::ProviderKind::Model(
                ::zeroclaw_api::attribution::ModelProviderKind::Custom,
            ),
        )
    }
    fn alias(&self) -> &str {
        "RecordingProvider"
    }
}

fn text(reply: &str) -> zeroclaw_providers::ChatResponse {
    zeroclaw_providers::ChatResponse {
        text: Some(reply.into()),
        tool_calls: vec![],
        usage: None,
        reasoning_content: None,
    }
}

fn tool_call(id: &str) -> zeroclaw_providers::ChatResponse {
    zeroclaw_providers::ChatResponse {
        text: Some(String::new()),
        tool_calls: vec![zeroclaw_providers::ToolCall {
            id: id.into(),
            name: "probe".into(),
            arguments: "{}".into(),
            extra_content: None,
        }],
        usage: None,
        reasoning_content: None,
    }
}

/// A tool the scripted tool calls can run.
struct ProbeTool;

#[async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &str {
        "probe"
    }
    fn description(&self) -> &str {
        "returns a fixed line"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    async fn execute(&self, _args: serde_json::Value) -> Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult {
            success: true,
            output: "probe output".into(),
            error: None,
        })
    }
}
zeroclaw_api::mock_tool_attribution!(ProbeTool);

/// A real 1x1 PNG: image preparation drops bytes it cannot decode.
const ONE_PIXEL_PNG: [u8; 69] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0xC9, 0xFE, 0x92, 0xEF, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

/// A tool whose result carries a picture, as a screenshot tool's does.
struct ShotTool {
    path: std::path::PathBuf,
}

#[async_trait]
impl Tool for ShotTool {
    fn name(&self) -> &str {
        "shot"
    }
    fn description(&self) -> &str {
        "returns a picture"
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    async fn execute(&self, _args: serde_json::Value) -> Result<crate::tools::ToolResult> {
        Ok(crate::tools::ToolResult::ok("captured").with_attachment(
            zeroclaw_api::media::RenderedMarker {
                target: self.path.display().to_string(),
                kind: zeroclaw_api::media::MarkerKind::Image,
            },
        ))
    }
}
zeroclaw_api::mock_tool_attribution!(ShotTool);

struct Fixture {
    agent: Agent,
    requests: Requests,
    request_tools: RequestTools,
}

/// How the fixture's agent speaks tools: the provider's own tool calls, or
/// the prompt-mode protocol in message text.
#[derive(Clone, Copy)]
enum Tools {
    Native,
    Prompt,
    /// Native, on a provider that declares it: requests carry the tool
    /// definitions and tool-result pictures.
    Wire,
}

fn fixture_with(
    memory: Arc<KeywordMemory>,
    responses: Vec<zeroclaw_providers::ChatResponse>,
    tools: Tools,
    mut resolved: zeroclaw_config::schema::ResolvedRuntime,
) -> Fixture {
    // The agent picks its dispatcher per turn from this setting, so it is
    // what decides how the history is rendered into a request.
    let dispatcher: Box<dyn ToolDispatcher> = match tools {
        Tools::Native | Tools::Wire => {
            resolved.tool_dispatcher = "native".into();
            Box::new(NativeToolDispatcher)
        }
        Tools::Prompt => {
            resolved.tool_dispatcher = "xml".into();
            Box::new(XmlToolDispatcher)
        }
    };
    let requests: Requests = Arc::default();
    let request_tools: RequestTools = Arc::default();
    let observer: Arc<dyn Observer> = Arc::from(crate::observability::NoopObserver {});
    let agent = Agent::builder()
        .model_provider(Box::new(RecordingProvider {
            responses: PlMutex::new(responses),
            requests: requests.clone(),
            request_tools: request_tools.clone(),
            wire: matches!(tools, Tools::Wire),
        }))
        .tools(crate::tools::scoped::ScopedToolRegistry::from_raw_for_test(
            vec![Box::new(ProbeTool)],
        ))
        .memory(memory)
        .observer(observer)
        .tool_dispatcher(dispatcher)
        .workspace_dir(std::path::PathBuf::from("/tmp"))
        .model_name("test-model".into())
        .temperature(Some(0.0))
        .config(zeroclaw_config::schema::AliasedAgentConfig {
            resolved,
            ..zeroclaw_config::schema::AliasedAgentConfig::default()
        })
        .build()
        .expect("agent builder should succeed");
    Fixture {
        agent,
        requests,
        request_tools,
    }
}

fn fixture(
    memory: Arc<KeywordMemory>,
    responses: Vec<zeroclaw_providers::ChatResponse>,
) -> Fixture {
    fixture_with(
        memory,
        responses,
        Tools::Native,
        zeroclaw_config::schema::ResolvedRuntime::default(),
    )
}

/// The three facts the tests recall, by trigger word.
fn facts() -> Arc<KeywordMemory> {
    KeywordMemory::with(&[
        ("deploy", "deploy_target", "production runs on host alpha"),
        (
            "backup",
            "backup_window",
            "backups run at three in the morning",
        ),
        (
            "alpha",
            "alpha_owner",
            "host alpha belongs to the platform team",
        ),
    ])
}

async fn streamed(agent: &mut Agent, message: &str) {
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel::<TurnEvent>(1024);
    agent
        .turn_streamed(message, event_tx, None)
        .await
        .expect("streamed turn should succeed");
    while event_rx.try_recv().is_ok() {}
}

/// `next` repeats `previous` message for message and goes on with the reply
/// `previous` got.
#[track_caller]
fn assert_extends(previous: &[ChatMessage], next: &[ChatMessage]) {
    assert!(
        next.len() > previous.len(),
        "the next request must be longer: {} then {}",
        previous.len(),
        next.len()
    );
    for (index, (before, after)) in previous.iter().zip(next).enumerate() {
        assert_eq!(
            (before.role.as_str(), before.content.as_str()),
            (after.role.as_str(), after.content.as_str()),
            "message {index} of the previous request was rewritten"
        );
    }
    assert_eq!(
        next[previous.len()].role,
        "assistant",
        "the previous request's reply comes next"
    );
}

#[track_caller]
fn assert_every_request_extends_the_one_before(requests: &Requests) {
    let requests = requests.lock();
    assert!(requests.len() > 1, "more than one request is needed");
    for pair in requests.windows(2) {
        assert_extends(&pair[0], &pair[1]);
    }
}

/// The user messages of a request that carry a memory preamble, as
/// (text after the preamble, preamble).
fn preambled(request: &[ChatMessage]) -> Vec<(String, String)> {
    request
        .iter()
        .filter(|message| message.role == "user")
        .filter_map(|message| {
            let close = zeroclaw_memory::MEMORY_CONTEXT_CLOSE;
            let end = message
                .content
                .starts_with(MEMORY_CONTEXT_OPEN)
                .then(|| message.content.find(close))
                .flatten()?
                + close.len();
            let text = message.content[end..].trim_start_matches('\n');
            Some((text.to_string(), message.content[..end].to_string()))
        })
        .collect()
}

fn holds_a_preamble(message: &ConversationMessage) -> bool {
    match message {
        ConversationMessage::Chat(chat) => chat.content.contains(MEMORY_CONTEXT_OPEN),
        ConversationMessage::AssistantToolCalls { text, .. } => text
            .as_deref()
            .is_some_and(|text| text.contains(MEMORY_CONTEXT_OPEN)),
        ConversationMessage::ToolResults(results) => results
            .iter()
            .any(|result| result.content.contains(MEMORY_CONTEXT_OPEN)),
    }
}

#[track_caller]
fn assert_history_holds_no_preamble(agent: &Agent) {
    for (index, message) in agent.history.iter().enumerate() {
        assert!(
            !holds_a_preamble(message),
            "history message {index} holds a memory preamble"
        );
    }
    // What the stores read: the chat projection and the retained snapshot.
    for message in zeroclaw_api::model_provider::durable_chat_messages(&agent.history) {
        assert!(!message.content.contains(MEMORY_CONTEXT_OPEN));
    }
    assert!(
        !agent
            .retained_context_snapshot()
            .retained_messages
            .iter()
            .any(holds_a_preamble),
        "the retained snapshot holds a memory preamble"
    );
}

#[tokio::test]
async fn every_request_extends_the_previous_one_across_turns_that_recall_memory() {
    let mut fx = fixture(
        facts(),
        vec![
            text("one"),
            // Turn two runs a tool round before it answers.
            tool_call("call-1"),
            text("two"),
            text("three"),
            text("four"),
        ],
    );

    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("when is the backup").await.unwrap();
    fx.agent.turn("nothing to recall here").await.unwrap();
    fx.agent.turn("who owns alpha").await.unwrap();

    assert_every_request_extends_the_one_before(&fx.requests);
    let requests = fx.requests.lock();
    assert_eq!(requests.len(), 5, "four turns, one with a tool round");
    // The last request still carries all three preambles, each in front of
    // the message it was recalled for.
    let carried = preambled(requests.last().unwrap());
    assert_eq!(
        carried
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>(),
        vec!["where do we deploy", "when is the backup", "who owns alpha"]
    );
    assert!(carried[0].1.contains("deploy_target"));
    assert!(carried[1].1.contains("backup_window"));
    assert!(carried[2].1.contains("alpha_owner"));
    drop(requests);

    assert_history_holds_no_preamble(&fx.agent);
    assert_eq!(fx.agent.memory_overlay().len(), 3);
}

#[tokio::test]
async fn every_request_extends_the_previous_one_on_the_streamed_path() {
    let mut fx = fixture(
        facts(),
        vec![
            text("one"),
            tool_call("call-1"),
            text("two"),
            text("three"),
            text("four"),
        ],
    );

    streamed(&mut fx.agent, "where do we deploy").await;
    streamed(&mut fx.agent, "when is the backup").await;
    streamed(&mut fx.agent, "nothing to recall here").await;
    streamed(&mut fx.agent, "who owns alpha").await;

    assert_every_request_extends_the_one_before(&fx.requests);
    let requests = fx.requests.lock();
    assert_eq!(requests.len(), 5);
    assert_eq!(preambled(requests.last().unwrap()).len(), 3);
    drop(requests);

    assert_history_holds_no_preamble(&fx.agent);
    assert_eq!(fx.agent.memory_overlay().len(), 3);
}

#[tokio::test]
async fn every_request_extends_the_previous_one_with_prompt_mode_tools() {
    let xml_call = zeroclaw_providers::ChatResponse {
        text: Some("<tool_call>{\"name\": \"probe\", \"arguments\": {}}</tool_call>".to_string()),
        tool_calls: vec![],
        usage: None,
        reasoning_content: None,
    };
    let mut fx = fixture_with(
        facts(),
        vec![text("one"), xml_call, text("two"), text("three")],
        Tools::Prompt,
        zeroclaw_config::schema::ResolvedRuntime::default(),
    );

    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("when is the backup").await.unwrap();
    fx.agent.turn("who owns alpha").await.unwrap();

    assert_every_request_extends_the_one_before(&fx.requests);
    let requests = fx.requests.lock();
    assert_eq!(requests.len(), 4, "three turns, one with a tool round");
    // The tool-result carrier is a user message too; it takes no preamble.
    assert_eq!(preambled(requests.last().unwrap()).len(), 3);
    drop(requests);
    assert_history_holds_no_preamble(&fx.agent);
}

#[tokio::test]
async fn a_memory_the_conversation_already_carries_is_not_recalled_again() {
    let memory = facts();
    let mut fx = fixture(memory.clone(), vec![]);

    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("is the deploy done").await.unwrap();
    // A turn that recalls the carried fact and a new one renders the new one.
    fx.agent.turn("deploy and backup status").await.unwrap();

    assert_every_request_extends_the_one_before(&fx.requests);
    {
        let requests = fx.requests.lock();
        let carried = preambled(requests.last().unwrap());
        assert_eq!(
            carried
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<Vec<_>>(),
            vec!["where do we deploy", "deploy and backup status"],
            "the second turn recalled only what the first already carries"
        );
        assert!(carried[0].1.contains("deploy_target"));
        assert!(carried[1].1.contains("backup_window"));
        assert!(
            !carried[1].1.contains("deploy_target"),
            "the carried fact is not rendered a second time"
        );
    }

    // A fact rewritten since it was sent is new again.
    memory.learn("deploy", "deploy_target", "production moved to host beta");
    fx.agent.turn("deploy once more").await.unwrap();
    assert_every_request_extends_the_one_before(&fx.requests);
    let requests = fx.requests.lock();
    let carried = preambled(requests.last().unwrap());
    assert_eq!(carried.len(), 3);
    assert!(carried[2].1.contains("host beta"));
    drop(requests);
    assert_history_holds_no_preamble(&fx.agent);
}

#[tokio::test]
async fn dropping_the_tool_rounds_keeps_every_preamble_on_its_message() {
    let mut fx = fixture(
        facts(),
        vec![text("one"), tool_call("call-1"), text("two"), text("three")],
    );
    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("when is the backup").await.unwrap();

    let report = fx.agent.shake_history();
    assert_eq!(report.removed, 2, "one tool round: the call and its result");
    fx.agent.turn("who owns alpha").await.unwrap();

    let requests = fx.requests.lock();
    let last = requests.last().unwrap();
    assert!(
        last.iter().all(|message| message.role != "tool"),
        "the tool round is gone from the request"
    );
    assert_eq!(
        preambled(last)
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>(),
        vec![
            "where do we deploy".to_string(),
            "when is the backup".to_string(),
            // The first message after the shake says what was dropped.
            format!(
                "{}who owns alpha",
                crate::agent::history_trim::shake_note_text()
            ),
        ]
    );
    // Up to the dropped round, the request still repeats the previous one.
    let before = &requests[requests.len() - 2];
    let shared = before
        .iter()
        .zip(last)
        .take_while(|(a, b)| a.role == b.role && a.content == b.content)
        .count();
    assert_eq!(
        before[shared].role, "assistant",
        "the first difference is the dropped tool call, not a user message"
    );
    drop(requests);
    assert_history_holds_no_preamble(&fx.agent);
}

/// After a `/shake` the model is told what was dropped, once, in front of
/// the next message it gets, behind what that turn recalls. The message is
/// sent that way from then on, and the note reaches no history and no
/// store. A shake that drops nothing owes nothing.
#[tokio::test]
async fn a_shake_is_told_in_front_of_the_next_message_and_stays_there() {
    let note = crate::agent::history_trim::shake_note_text();
    let mut fx = fixture(
        facts(),
        vec![
            tool_call("call-1"),
            text("one"),
            text("two"),
            text("three"),
            text("four"),
        ],
    );
    fx.agent.turn("where do we deploy").await.unwrap();
    assert!(!fx.agent.shake_note_pending());
    assert_eq!(fx.agent.shake_history().removed, 2);
    assert!(fx.agent.shake_note_pending());
    fx.agent.turn("when is the backup").await.unwrap();
    assert!(!fx.agent.shake_note_pending(), "told once");
    fx.agent.turn("anything else").await.unwrap();
    assert_eq!(fx.agent.shake_history().removed, 0);
    assert!(
        !fx.agent.shake_note_pending(),
        "nothing dropped, nothing told"
    );
    fx.agent.turn("and now").await.unwrap();

    let requests = fx.requests.lock();
    let [.., told, second, third] = requests.as_slice() else {
        panic!("five requests expected, got {}", requests.len());
    };
    let asked = told.iter().rev().find(|m| m.role == "user").unwrap();
    assert!(
        asked.content.starts_with(MEMORY_CONTEXT_OPEN)
            && asked
                .content
                .ends_with(&format!("{note}when is the backup")),
        "recalled memory, then the note, then the message: {}",
        asked.content
    );
    assert_extends(told, second);
    assert_extends(second, third);
    assert_eq!(
        third
            .iter()
            .filter(|message| message.content.contains(note.trim_end()))
            .count(),
        1,
        "one message carries the note"
    );
    drop(requests);

    let in_history = |message: &ConversationMessage| match message {
        ConversationMessage::Chat(chat) => chat.content.contains(note.trim_end()),
        _ => false,
    };
    assert!(!fx.agent.history.iter().any(in_history));
    assert!(
        !fx.agent
            .retained_context_snapshot()
            .retained_messages
            .iter()
            .any(in_history),
        "the retained snapshot holds the note"
    );
    assert_history_holds_no_preamble(&fx.agent);
}

/// The note a shake owes is the conversation's: the agent that resumes it
/// delivers it.
#[tokio::test]
async fn a_resumed_agent_delivers_the_note_the_last_one_owed() {
    let note = crate::agent::history_trim::shake_note_text();
    let mut fx = fixture(facts(), vec![tool_call("call-1"), text("one")]);
    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.shake_history();
    let snapshot = fx.agent.conversation_snapshot();

    let mut next = fixture(facts(), vec![text("two"), text("three")]);
    next.agent.resume_conversation(&snapshot);
    assert!(next.agent.shake_note_pending());
    next.agent.turn("anything else").await.unwrap();
    assert!(!next.agent.shake_note_pending());
    next.agent.turn("and now").await.unwrap();

    let requests = next.requests.lock();
    let asked = requests[0].iter().rev().find(|m| m.role == "user").unwrap();
    assert_eq!(asked.content, format!("{note}anything else"));
    assert_extends(&requests[0], &requests[1]);
}

#[tokio::test]
async fn clearing_the_history_clears_what_the_conversation_carries() {
    let mut fx = fixture(facts(), vec![]);
    fx.agent.turn("where do we deploy").await.unwrap();
    assert_eq!(fx.agent.memory_overlay().len(), 1);

    fx.agent.clear_history();
    assert!(fx.agent.memory_overlay().is_empty());

    // A new conversation recalls the fact afresh.
    fx.agent.turn("where do we deploy").await.unwrap();
    let requests = fx.requests.lock();
    let last = requests.last().unwrap();
    assert_eq!(
        last.iter().filter(|message| message.role == "user").count(),
        1
    );
    assert_eq!(preambled(last).len(), 1);
}

/// A trim before the request drops the oldest turns. The turns that stay
/// keep their preambles on their messages, the dropped turns' preambles go
/// with them, the request after the trim extends it again, and nothing
/// reaches the history.
#[tokio::test]
async fn a_trim_keeps_the_preambles_of_the_turns_that_stay() {
    const WINDOW: usize = 40_000;
    let mut resolved = zeroclaw_config::schema::ResolvedRuntime {
        model_context_window: WINDOW,
        ..Default::default()
    };
    // 30%: the budget sits at 12k. A trim keeps the newest three turns,
    // the one being sent among them.
    resolved.context.trim_threshold_percent = 30;
    resolved.context.keep_recent_turns = Some(3);

    // Every turn is ~2k tokens and recalls a fact of its own, so whichever
    // turn the budget fires on, the turns kept before it carry a preamble.
    let padding = "x".repeat(4_000);
    let memory = Arc::new(KeywordMemory::default());
    let prompt = |turn: usize| format!("topic-{turn:02}- question {padding}");
    for turn in 0..30 {
        memory.learn(
            &format!("topic-{turn:02}-"),
            &format!("fact_{turn:02}"),
            &format!("the answer to question {turn:02}"),
        );
    }
    let replies = (0..40)
        .map(|index| text(&format!("reply {index} {padding}")))
        .collect::<Vec<_>>();
    let mut fx = fixture_with(memory, replies, Tools::Native, resolved);

    let mut turn = 0usize;
    while !fx.agent.history_has_trim_breadcrumb {
        assert!(turn < 30, "the budget must be crossed within thirty turns");
        fx.agent.turn(&prompt(turn)).await.unwrap();
        turn += 1;
    }
    let trimming = turn - 1;
    assert!(trimming >= 3, "at least one turn was dropped");
    assert_every_request_extends_the_one_before(&Arc::new(PlMutex::new(
        fx.requests.lock()[..trimming].to_vec(),
    )));

    // The turns the trim kept, oldest first, by their number.
    let kept: Vec<usize> = fx
        .agent
        .history
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::Chat(chat) if chat.role == "user" => chat
                .content
                .strip_prefix("topic-")
                .and_then(|rest| rest[..2].parse().ok()),
            _ => None,
        })
        .collect();
    assert!(
        kept.len() >= 2 && kept.last() == Some(&trimming),
        "the trim kept the turn being sent and at least one before it: {kept:?}"
    );
    assert!(kept[0] > 0, "and dropped the oldest");

    // The request the trim was made for carries, in front of each kept
    // turn's message, the preamble that turn was sent with, and no other.
    let trimmed_request = fx.requests.lock()[trimming].clone();
    let carried = preambled(&trimmed_request);
    assert_eq!(
        carried
            .iter()
            .map(|(text, _)| text.clone())
            .collect::<Vec<_>>(),
        kept.iter().map(|turn| prompt(*turn)).collect::<Vec<_>>()
    );
    for (turn, (_, preamble)) in kept.iter().zip(&carried) {
        let expected = format!("fact_{turn:02}");
        assert!(preamble.contains(&expected), "{preamble} lacks {expected}");
    }
    assert!(
        !trimmed_request
            .iter()
            .any(|message| message.content.contains("fact_00")),
        "a dropped turn's preamble went with it"
    );
    assert_eq!(fx.agent.memory_overlay().len(), kept.len());
    assert_history_holds_no_preamble(&fx.agent);

    // From the trimmed request on, each request extends the last again.
    fx.agent.turn("anything else").await.unwrap();
    assert_extends(&trimmed_request, fx.requests.lock().last().unwrap());
    assert_history_holds_no_preamble(&fx.agent);
}

/// The loop's own trim, inside a turn: the loop works on rows that carry the
/// earlier turns' preambles, drops whole turns, and hands back what is left.
/// The history taken from it holds no preamble, and the preambles of the
/// turns that stayed are still carried.
#[tokio::test]
async fn a_trim_inside_the_loop_hands_back_a_history_without_preambles() {
    const WINDOW: usize = 40_000;
    let mut resolved = zeroclaw_config::schema::ResolvedRuntime {
        model_context_window: WINDOW,
        ..Default::default()
    };
    // The budget sits at the window: only the loop's own cascade can fire.
    resolved.context.trim_threshold_percent = 100;

    let padding = "x".repeat(20_000);
    let mut fx = fixture_with(
        facts(),
        vec![
            text(&format!("one {padding}")),
            text(&format!("two {padding}")),
            text(&format!("three {padding}")),
        ],
        Tools::Native,
        resolved,
    );
    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("when is the backup").await.unwrap();
    fx.agent.turn("who owns alpha").await.unwrap();
    assert!(!fx.agent.history_has_trim_breadcrumb);
    assert_eq!(fx.agent.memory_overlay().len(), 3);

    let before = crate::agent::history::estimate_history_tokens(
        &fx.agent
            .tool_dispatcher
            .to_provider_messages(&fx.agent.history),
    );
    assert!(before < WINDOW, "the fixture starts under the window");
    // One tool round whose reply alone pushes the next request past the
    // window, so the loop has to drop a turn before it dispatches again.
    let reply = "y".repeat(4 * (WINDOW + 3_000 - before));
    fx.agent.model_provider = Box::new(RecordingProvider {
        responses: PlMutex::new(vec![
            zeroclaw_providers::ChatResponse {
                text: Some(reply),
                ..tool_call("trim-loop-call")
            },
            text("four"),
        ]),
        requests: fx.requests.clone(),
        request_tools: Arc::default(),
        wire: false,
    });
    fx.agent.turn("a turn that overflows").await.unwrap();

    assert!(fx.agent.history_has_trim_breadcrumb, "the loop trimmed");
    assert_history_holds_no_preamble(&fx.agent);
    let kept_users: Vec<String> = fx
        .agent
        .history
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::Chat(chat) if chat.role == "user" => Some(chat.content.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !kept_users.iter().any(|text| text == "where do we deploy"),
        "the oldest turn was dropped"
    );

    // The next request carries a preamble exactly for the recalling turns
    // that are still in the history.
    fx.agent.turn("and now").await.unwrap();
    let requests = fx.requests.lock();
    let carried: Vec<String> = preambled(requests.last().unwrap())
        .into_iter()
        .map(|(text, _)| text)
        .collect();
    let expected: Vec<String> = kept_users
        .iter()
        .filter(|text| ["when is the backup", "who owns alpha"].contains(&text.as_str()))
        .cloned()
        .collect();
    assert!(
        !expected.is_empty(),
        "the loop's trim kept a recalling turn: {kept_users:?}"
    );
    assert_eq!(carried, expected);
    assert_eq!(fx.agent.memory_overlay().len(), expected.len());
}

/// What a conversation carries can be handed to the next agent that serves
/// it: resumed from the snapshot of the agent before it, that agent's first
/// request extends the last request the conversation sent, tool round and
/// recalled memory included.
#[tokio::test]
async fn an_agent_that_resumes_the_conversation_extends_its_last_request() {
    let mut fx = fixture(facts(), vec![text("one"), tool_call("call-1"), text("two")]);
    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.turn("when is the backup").await.unwrap();
    let snapshot = fx.agent.conversation_snapshot();
    assert_eq!(snapshot.len(), fx.agent.history.len());
    assert!(snapshot.size_bytes() > 0);

    let mut next = fixture(facts(), vec![text("three")]);
    next.agent.resume_conversation(&snapshot);
    assert_eq!(
        next.agent.memory_overlay().len(),
        fx.agent.memory_overlay().len()
    );
    assert_history_holds_no_preamble(&next.agent);
    next.agent.turn("who owns alpha").await.unwrap();

    let before = fx.requests.lock();
    let after = next.requests.lock();
    let last = before.last().unwrap();
    assert!(
        last.iter().any(|message| message.role == "tool"),
        "the conversation's last request carried a tool round: {last:#?}"
    );
    assert_eq!(preambled(last).len(), 2);
    assert_extends(last, after.first().unwrap());
}

/// A durable store keeps a result's text and not the picture it declared. An
/// agent restored from it takes the picture back from the in-memory context.
#[tokio::test]
async fn an_agent_restored_from_the_store_takes_the_pictures_back() {
    let mut fx = fixture(facts(), vec![tool_call("call-1"), text("one")]);
    fx.agent.turn("where do we deploy").await.unwrap();
    let declare = |history: &mut [ConversationMessage], pictures: &[&str]| {
        for message in history {
            if let ConversationMessage::ToolResults(results) = message {
                results[0].attachments = pictures
                    .iter()
                    .map(|target| zeroclaw_api::media::RenderedMarker {
                        target: target.to_string(),
                        kind: zeroclaw_api::media::MarkerKind::Image,
                    })
                    .collect();
            }
        }
    };
    let mut snapshot = fx.agent.conversation_snapshot();
    declare(&mut snapshot.history, &["/tmp/copy.png"]);
    let mut stored = snapshot.history.clone();
    declare(&mut stored, &[]);

    let mut next = fixture(facts(), Vec::new());
    next.agent.seed_conversation_history(stored);
    assert!(next.agent.adopt_conversation_context(&snapshot));

    assert_eq!(next.agent.memory_overlay().len(), 1);
    assert_eq!(
        serde_json::to_value(&next.agent.history[1..]).unwrap(),
        serde_json::to_value(&snapshot.history[1..]).unwrap()
    );
}

/// A final answer's reasoning is in the next request, and stays with the
/// history whether the conversation goes on from memory or from the store.
#[tokio::test]
async fn a_final_answer_keeps_its_reasoning() {
    let reasoned = |reply: &str, reasoning: &str| zeroclaw_providers::ChatResponse {
        reasoning_content: Some(reasoning.into()),
        ..text(reply)
    };
    let reasoning_of = |rows: &[ChatMessage], reply: &str| {
        rows.iter()
            .find(|row| row.role == "assistant" && row.content == reply)
            .expect("the reply is in the rows")
            .reasoning_content
            .clone()
    };
    let mut fx = fixture(facts(), vec![reasoned("one", "because"), text("two")]);
    fx.agent.turn("first").await.unwrap();
    let snapshot = fx.agent.conversation_snapshot();
    let stored = stored_rows(&fx.agent);
    assert_eq!(reasoning_of(&stored, "one").as_deref(), Some("because"));
    fx.agent.turn("second").await.unwrap();
    let last = fx.requests.lock().last().unwrap().clone();
    assert_eq!(reasoning_of(&last, "one").as_deref(), Some("because"));

    // After a restart: the store's rows alone.
    let mut restarted = fixture(facts(), vec![text("two")]);
    restarted.agent.seed_history(&stored);
    restarted.agent.turn("second").await.unwrap();
    let first = restarted.requests.lock().first().unwrap().clone();
    assert_eq!(reasoning_of(&first, "one").as_deref(), Some("because"));

    // A store that kept no reasoning is still the same conversation.
    let bare: Vec<ChatMessage> = stored
        .iter()
        .map(|row| row.clone().with_reasoning(None))
        .collect();
    let mut adopting = fixture(facts(), Vec::new());
    adopting.agent.seed_history(&bare);
    assert!(adopting.agent.adopt_conversation_context(&snapshot));
    assert_eq!(
        reasoning_of(&stored_rows(&adopting.agent), "one").as_deref(),
        Some("because")
    );
    let mut resumed = fixture(facts(), Vec::new());
    resumed.agent.resume_conversation(&snapshot);
    let report = resumed
        .agent
        .keep_history_shared_with(&bare, false)
        .expect("no breadcrumb on either side");
    assert_eq!((report.dropped, report.appended), (0, 0));
    assert_eq!(
        reasoning_of(&stored_rows(&resumed.agent), "one").as_deref(),
        Some("because")
    );
}

/// Resuming replaces what the agent held, and the system prompt is the
/// resuming agent's own: a snapshot's system message is never taken over,
/// and a snapshot without one resumes the same way.
#[tokio::test]
async fn resuming_replaces_the_history_and_keeps_the_agents_own_system_prompt() {
    let mut fx = fixture(facts(), vec![text("one"), text("two")]);
    fx.agent.turn("where do we deploy").await.unwrap();
    fx.agent.set_history_has_trim_breadcrumb(true);
    let snapshot = fx.agent.conversation_snapshot();
    let conversation: Vec<ConversationMessage> = fx.agent.history[1..].to_vec();

    let mut with_other_prompt = snapshot.clone();
    with_other_prompt.history[0] =
        ConversationMessage::Chat(ChatMessage::system("another agent's prompt"));
    let mut without_prompt = snapshot.clone();
    without_prompt.history.remove(0);
    // The overlay's positions are the snapshot's own.
    let mut shifted = fx.agent.memory_overlay().clone();
    shifted.remap(&without_prompt.history, |index| index.checked_sub(1));
    without_prompt.memory_overlay = shifted;

    for snapshot in [&snapshot, &with_other_prompt, &without_prompt] {
        let mut next = fixture(facts(), vec![text("three"), text("four")]);
        // Something to replace.
        next.agent.turn("unrelated").await.unwrap();
        next.agent.resume_conversation(snapshot);

        assert!(next.agent.history_has_trim_breadcrumb());
        let system = match &next.agent.history[0] {
            ConversationMessage::Chat(chat) if chat.role == "system" => chat.content.clone(),
            other => panic!("no system prompt in front: {other:?}"),
        };
        assert_ne!(system, "another agent's prompt");
        assert_eq!(
            serde_json::to_value(&next.agent.history[1..]).unwrap(),
            serde_json::to_value(&conversation).unwrap()
        );
        assert_eq!(next.agent.memory_overlay().len(), 1);

        next.agent.turn("when is the backup").await.unwrap();
        let before = fx.requests.lock();
        let after = next.requests.lock();
        assert_extends(before.last().unwrap(), after.last().unwrap());
    }
}

/// The chat rows a store would hold for the agent's history.
fn stored_rows(agent: &Agent) -> Vec<ChatMessage> {
    zeroclaw_providers::durable_chat_messages(&agent.history)
}

/// A store that lost the newest turn: the history keeps every turn before
/// it as it was sent, tool round and recalled memory included, so the next
/// request repeats the one sent before the deleted turn.
#[tokio::test]
async fn a_turn_the_store_dropped_costs_the_prefix_only_from_that_turn() {
    let mut fx = fixture(
        facts(),
        vec![
            tool_call("c1"),
            text("the probe says ok"),
            text("second reply"),
            text("third reply"),
            text("fourth reply"),
        ],
    );
    fx.agent.turn("how do we deploy").await.unwrap();
    fx.agent.turn("second").await.unwrap();
    let before_deleted = fx.requests.lock().last().unwrap().clone();
    fx.agent.turn("third").await.unwrap();

    let mut transcript = stored_rows(&fx.agent);
    transcript.truncate(transcript.len() - 2);
    let report = fx
        .agent
        .keep_history_shared_with(&transcript, false)
        .expect("no breadcrumb on either side");
    assert_eq!((report.dropped, report.appended), (2, 0));
    assert_eq!(read(&stored_rows(&fx.agent)), read(&transcript));

    fx.agent.turn("fourth").await.unwrap();
    let after = fx.requests.lock().last().unwrap().clone();
    assert_extends(&before_deleted, &after);
    assert!(
        !after
            .iter()
            .any(|message| message.content.ends_with("third"))
    );
    assert_history_holds_no_preamble(&fx.agent);
}

/// A turn deleted from the middle: everything before it stays as sent, and
/// the turns after it come back from the store, as the store holds them.
#[tokio::test]
async fn a_turn_dropped_from_the_middle_is_cut_with_its_tool_round() {
    let mut fx = fixture(
        facts(),
        vec![
            text("first reply"),
            tool_call("c1"),
            text("the probe says ok"),
            text("third reply"),
        ],
    );
    fx.agent.turn("first").await.unwrap();
    let first_len = fx.agent.history.len();
    fx.agent.turn("how do we deploy").await.unwrap();
    fx.agent.turn("third").await.unwrap();

    let mut transcript = stored_rows(&fx.agent);
    transcript.drain(2..4);
    let report = fx
        .agent
        .keep_history_shared_with(&transcript, false)
        .expect("no breadcrumb on either side");
    assert_eq!(report.kept, first_len);
    assert_eq!(report.appended, 2);
    assert_eq!(read(&stored_rows(&fx.agent)), read(&transcript));
    assert!(
        fx.agent
            .history
            .iter()
            .all(|message| matches!(message, ConversationMessage::Chat(_))),
        "the deleted turn took its tool round with it"
    );
}

/// Rows the store gained are appended; a history that already is the
/// transcript is left alone; sides that disagree on the breadcrumb are not
/// reconciled.
#[tokio::test]
async fn a_history_the_transcript_extends_is_kept_whole() {
    let mut fx = fixture(facts(), vec![text("first reply")]);
    fx.agent.turn("first").await.unwrap();
    let len = fx.agent.history.len();

    let mut transcript = stored_rows(&fx.agent);
    let same = fx
        .agent
        .keep_history_shared_with(&transcript, false)
        .unwrap();
    assert_eq!((same.kept, same.dropped, same.appended), (len, 0, 0));

    transcript.push(ChatMessage::user("appended by another writer"));
    transcript.push(ChatMessage::assistant("and answered"));
    let grown = fx
        .agent
        .keep_history_shared_with(&transcript, false)
        .unwrap();
    assert_eq!((grown.kept, grown.dropped, grown.appended), (len, 0, 2));
    assert_eq!(read(&stored_rows(&fx.agent)), read(&transcript));

    assert!(
        fx.agent
            .keep_history_shared_with(&transcript, true)
            .is_none()
    );
}

fn read(rows: &[ChatMessage]) -> Vec<(&str, &str)> {
    rows.iter()
        .map(|row| (row.role.as_str(), row.content.as_str()))
        .collect()
}

/// A tool call whose arguments carry `padding`: the tool round is the bulk
/// of its turn, as tool output is of a real one.
fn bulky_tool_call(id: &str, padding: &str) -> zeroclaw_providers::ChatResponse {
    zeroclaw_providers::ChatResponse {
        text: Some(String::new()),
        tool_calls: vec![zeroclaw_providers::ToolCall {
            id: id.into(),
            name: "probe".into(),
            arguments: format!("{{\"pad\":\"{padding}\"}}"),
            extra_content: None,
        }],
        usage: None,
        reasoning_content: None,
    }
}

/// A conversation whose size is its tool rounds crosses the budget with more
/// turns than `keep_recent_turns`. The trim removes the tool rounds of the
/// earlier turns and keeps every turn's messages; the breadcrumb says so; and
/// the request after the trim extends the trimmed one again.
#[tokio::test]
async fn a_trim_keeps_every_turn_when_dropping_tool_rounds_is_enough() {
    const WINDOW: usize = 40_000;
    let mut resolved = zeroclaw_config::schema::ResolvedRuntime {
        model_context_window: WINDOW,
        ..Default::default()
    };
    resolved.context.trim_threshold_percent = 30;
    resolved.context.keep_recent_turns = Some(3);

    let padding = "x".repeat(6_000);
    let replies = (0..30)
        .flat_map(|turn| {
            [
                bulky_tool_call(&format!("c{turn}"), &padding),
                text(&format!("answer {turn}")),
            ]
        })
        .collect::<Vec<_>>();
    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        replies,
        Tools::Native,
        resolved,
    );

    let mut turn = 0usize;
    while !fx.agent.history_has_trim_breadcrumb {
        assert!(turn < 30, "the budget must be crossed within thirty turns");
        fx.agent.turn(&format!("question {turn}")).await.unwrap();
        turn += 1;
    }
    assert!(
        turn > 4,
        "more turns than keep_recent_turns were sent: {turn}"
    );

    // Every question and every answer is still there.
    let chat: Vec<&str> = fx
        .agent
        .history
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::Chat(chat) if chat.role != "system" => Some(chat.content.as_str()),
            _ => None,
        })
        .collect();
    for sent in 0..turn {
        assert!(
            chat.contains(&format!("question {sent}").as_str()),
            "question {sent} is kept"
        );
        assert!(
            chat.contains(&format!("answer {sent}").as_str()),
            "answer {sent} is kept"
        );
    }
    assert!(
        crate::agent::history_trim::is_trim_breadcrumb(chat[0])
            && chat[0].contains("No turn was omitted"),
        "the breadcrumb tells the model its tool output went: {}",
        chat[0]
    );
    // Only the turn that was running kept its tool round.
    let tool_rounds = fx
        .agent
        .history
        .iter()
        .filter(|message| matches!(message, ConversationMessage::AssistantToolCalls { .. }))
        .count();
    assert!(tool_rounds <= 1, "{tool_rounds} tool rounds left");

    let requests_before = fx.requests.lock().len();
    fx.agent.turn("one more").await.unwrap();
    fx.agent.turn("and another").await.unwrap();
    let requests = fx.requests.lock().clone();
    assert!(
        fx.agent.history.iter().any(|message| matches!(
            message,
            ConversationMessage::Chat(chat) if chat.role == "user" && chat.content == "question 0"
        )),
        "no turn was dropped by the turns that followed"
    );
    // From the request the trim rewrote onward, each request extends the
    // one before: the breadcrumb the trim left is the one that stays.
    let trimmed_at = requests
        .iter()
        .position(|request| {
            request
                .get(1)
                .is_some_and(|m| crate::agent::history_trim::is_trim_breadcrumb(&m.content))
        })
        .expect("a request carries the breadcrumb");
    assert!(trimmed_at < requests_before);
    for index in trimmed_at + 1..requests.len() {
        assert_extends(&requests[index - 1], &requests[index]);
    }
}

/// The note a `/shake` owes is delivered on the next message. If that turn
/// is then deleted, the note went with it while the tool rounds are still
/// gone: the message after it carries the note again.
#[tokio::test]
async fn a_shake_note_on_a_deleted_turn_is_owed_again() {
    let mut fx = fixture(
        Arc::new(KeywordMemory::default()),
        vec![
            tool_call("c1"),
            text("the probe says ok"),
            text("told once"),
            text("told again"),
        ],
    );
    fx.agent.turn("run the probe").await.unwrap();
    assert!(fx.agent.shake_history().removed > 0);
    let note = crate::agent::history_trim::shake_note_text();

    fx.agent
        .turn("is the tool output still there")
        .await
        .unwrap();
    let told = fx.requests.lock().last().unwrap().clone();
    assert!(told.last().unwrap().content.starts_with(note.as_str()));
    assert!(!fx.agent.shake_note_pending());

    let mut transcript = stored_rows(&fx.agent);
    transcript.truncate(transcript.len() - 2);
    fx.agent
        .keep_history_shared_with(&transcript, false)
        .unwrap();
    assert!(fx.agent.shake_note_pending(), "the note went with the turn");

    fx.agent.turn("is it still there").await.unwrap();
    let again = fx.requests.lock().last().unwrap().clone();
    assert!(
        again.last().unwrap().content.starts_with(note.as_str()),
        "the next message tells the model again: {}",
        again.last().unwrap().content
    );
    assert!(!fx.agent.shake_note_pending());
}

/// A turn that runs out of tool rounds closes with a summary request. That
/// request repeats the last one, tool definitions included: they render at
/// the head of the prompt, so a summary sent without them shares no prefix
/// with the turn and the provider reads the whole conversation again (seen
/// live: 0 of 28979 tokens reused).
#[tokio::test]
async fn the_summary_after_the_last_tool_round_extends_the_turn() {
    let resolved = zeroclaw_config::schema::ResolvedRuntime {
        max_tool_iterations: 2,
        ..Default::default()
    };
    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        vec![
            tool_call("c1"),
            tool_call("c2"),
            text("this is where it stands"),
            text("carrying on"),
        ],
        Tools::Wire,
        resolved,
    );

    streamed(&mut fx.agent, "probe until you are stopped").await;
    {
        let requests = fx.requests.lock();
        let tools = fx.request_tools.lock();
        assert_eq!(requests.len(), 3, "two tool rounds and the summary");
        assert_extends(&requests[1], &requests[2]);
        assert_eq!(tools[1], Some(vec!["probe".to_string()]));
        assert_eq!(
            tools[2], tools[1],
            "the summary offers what the turn offered"
        );
    }

    // The summary is part of the conversation the next turn continues.
    streamed(&mut fx.agent, "go on").await;
    let requests = fx.requests.lock();
    assert_extends(&requests[2], &requests[3]);
}

/// Asked for text with the tools still on offer, a model may call one
/// anyway. Nothing runs it and nothing is asked again: the call is answered
/// as not run, the turn ends on the stop notice, and the next turn extends
/// the summary request.
#[tokio::test]
async fn a_summary_answered_with_a_tool_call_ends_the_turn_without_another_request() {
    let resolved = zeroclaw_config::schema::ResolvedRuntime {
        max_tool_iterations: 1,
        ..Default::default()
    };
    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        vec![tool_call("c1"), tool_call("c2"), text("carrying on")],
        Tools::Wire,
        resolved,
    );

    streamed(&mut fx.agent, "probe until you are stopped").await;
    assert_eq!(fx.requests.lock().len(), 2, "the summary is asked once");
    assert!(
        matches!(
            fx.agent.history.last(),
            Some(ConversationMessage::Chat(chat))
                if chat.role == "assistant" && chat.content.contains("maximum tool iterations")
        ),
        "the turn ends on the stop notice"
    );
    let not_run = fx
        .agent
        .history
        .iter()
        .filter_map(|message| match message {
            ConversationMessage::ToolResults(results) => Some(results),
            _ => None,
        })
        .flatten()
        .find(|result| result.tool_call_id == "c2")
        .expect("the call made in place of the summary has a result");
    assert!(not_run.content.starts_with("Not run:"));

    streamed(&mut fx.agent, "carry on").await;
    let requests = fx.requests.lock();
    let tools = fx.request_tools.lock();
    assert_eq!(requests.len(), 3);
    assert!(
        tools.iter().all(Option::is_some),
        "every request keeps the tools"
    );
    assert_extends(&requests[0], &requests[1]);
    assert_extends(&requests[1], &requests[2]);
}

/// A picture a tool produced reaches the model as a path in the result
/// text, never as pixels, unless the model asks `image_info` to show it.
#[tokio::test]
async fn a_tool_picture_is_a_path_in_every_request() {
    let temp = tempfile::tempdir().unwrap();
    let picture = temp.path().join("shot.png");
    std::fs::write(&picture, ONE_PIXEL_PNG).unwrap();

    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        vec![
            zeroclaw_providers::ChatResponse {
                tool_calls: vec![zeroclaw_providers::ToolCall {
                    id: "s1".into(),
                    name: "shot".into(),
                    arguments: "{}".into(),
                    extra_content: None,
                }],
                ..tool_call("s1")
            },
            text("that is the picture"),
            text("still the same picture"),
            text("and again"),
        ],
        Tools::Wire,
        zeroclaw_config::schema::ResolvedRuntime::default(),
    );
    fx.agent.tools = crate::tools::scoped::ScopedToolRegistry::from_raw_for_test(vec![
        Box::new(ProbeTool),
        Box::new(ShotTool { path: picture }),
    ]);

    streamed(&mut fx.agent, "take a picture").await;
    streamed(&mut fx.agent, "what does it show").await;
    streamed(&mut fx.agent, "anything else").await;

    let requests = fx.requests.lock();
    assert_eq!(requests.len(), 4);
    for request in requests.iter() {
        assert!(
            !request
                .iter()
                .any(|message| message.content.contains("data:image")),
            "no request carries the picture's pixels"
        );
    }
    assert!(
        requests[1]
            .iter()
            .any(|message| message.role == "tool" && message.content.contains("shot.png")),
        "the result names the file"
    );
    for index in 1..requests.len() {
        assert_extends(&requests[index - 1], &requests[index]);
    }
}

/// What `image_info` showed stays in the result that showed it: every later
/// request, over any number of pictures and turns, sends it again as it was,
/// also after the file at that path changed.
#[tokio::test]
async fn a_picture_the_model_looked_at_stays_in_every_later_request() {
    const TURNS: usize = 6;
    let temp = tempfile::tempdir().unwrap();
    let picture = temp.path().join("chart.png");

    let mut responses = Vec::new();
    for turn in 0..TURNS {
        let mut call = tool_call(&format!("look-{turn}"));
        call.tool_calls[0].name = "image_info".into();
        call.tool_calls[0].arguments = r#"{"path":"chart.png"}"#.into();
        responses.push(call);
        responses.push(text(&format!("seen {turn}")));
    }
    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        responses,
        Tools::Wire,
        zeroclaw_config::schema::ResolvedRuntime::default(),
    );
    let security = Arc::new(zeroclaw_config::policy::SecurityPolicy {
        workspace_dir: temp.path().to_path_buf(),
        ..Default::default()
    });
    fx.agent.tools = crate::tools::scoped::ScopedToolRegistry::from_raw_for_test(vec![Box::new(
        crate::tools::ImageInfoTool::new(security),
    )]);

    for turn in 0..TURNS {
        // Another picture at the same path: bytes after the end of a PNG are
        // not part of the image, but the file is a different one.
        let mut bytes = ONE_PIXEL_PNG.to_vec();
        bytes.resize(bytes.len() + turn, 0);
        std::fs::write(&picture, bytes).unwrap();
        streamed(&mut fx.agent, &format!("look at chart {turn}")).await;
    }

    let requests = fx.requests.lock();
    assert_eq!(requests.len(), 2 * TURNS);
    for (index, request) in requests.iter().enumerate() {
        let shown = request
            .iter()
            .filter(|message| message.role == "tool" && message.content.contains("data:image"))
            .count();
        assert_eq!(shown, index.div_ceil(2), "request {index}");
    }
    for index in 1..requests.len() {
        assert_extends(&requests[index - 1], &requests[index]);
    }
}

/// The loop trims in the middle of a turn and drops a whole turn. The
/// requests the same turn sends after that extend the trimmed one: seen
/// live, the request right after such a trim kept 2 of 67 messages.
async fn requests_after_a_trim_inside_a_turn(tools: Tools, streamed_path: bool) {
    const WINDOW: usize = 40_000;
    let mut resolved = zeroclaw_config::schema::ResolvedRuntime {
        model_context_window: WINDOW,
        ..Default::default()
    };
    // The budget sits at the window: only the loop's own cascade can fire.
    resolved.context.trim_threshold_percent = 100;

    let padding = "x".repeat(20_000);
    let mut fx = fixture_with(
        facts(),
        // Every earlier turn has a tool round of its own, so the trim first
        // strips those and then drops a turn.
        vec![
            tool_call("early-1"),
            text(&format!("one {padding}")),
            tool_call("early-2"),
            text(&format!("two {padding}")),
            tool_call("early-3"),
            text(&format!("three {padding}")),
        ],
        tools,
        resolved,
    );
    let wire = matches!(tools, Tools::Wire);
    for message in ["where do we deploy", "when is the backup", "who owns alpha"] {
        if streamed_path {
            streamed(&mut fx.agent, message).await;
        } else {
            fx.agent.turn(message).await.unwrap();
        }
    }
    assert!(!fx.agent.history_has_trim_breadcrumb);

    let before = crate::agent::history::estimate_history_tokens(
        &fx.agent
            .tool_dispatcher
            .to_provider_messages(&fx.agent.history),
    );
    assert!(before < WINDOW, "the fixture starts under the window");
    let reply = "y".repeat(4 * (WINDOW + 3_000 - before));
    fx.agent.model_provider = Box::new(RecordingProvider {
        responses: PlMutex::new(vec![
            zeroclaw_providers::ChatResponse {
                text: Some(reply),
                ..tool_call("round-1")
            },
            tool_call("round-2"),
            tool_call("round-3"),
            text("four"),
        ]),
        requests: fx.requests.clone(),
        request_tools: Arc::default(),
        wire,
    });
    let first_of_turn = fx.requests.lock().len();
    if streamed_path {
        streamed(&mut fx.agent, "a turn that overflows").await;
    } else {
        fx.agent.turn("a turn that overflows").await.unwrap();
    }
    assert!(fx.agent.history_has_trim_breadcrumb, "the loop trimmed");

    let requests = fx.requests.lock();
    assert_eq!(
        requests.len(),
        first_of_turn + 4,
        "four requests in the turn"
    );
    // The second request of the turn is the trimmed one.
    assert!(
        requests[first_of_turn + 1].len() < requests[first_of_turn].len() + 2,
        "the second request dropped a turn"
    );
    assert_extends(&requests[first_of_turn + 1], &requests[first_of_turn + 2]);
    assert_extends(&requests[first_of_turn + 2], &requests[first_of_turn + 3]);
}

#[tokio::test]
async fn requests_after_a_trim_inside_a_turn_extend_it() {
    requests_after_a_trim_inside_a_turn(Tools::Native, false).await;
}

#[tokio::test]
async fn requests_after_a_trim_inside_a_streamed_turn_extend_it() {
    requests_after_a_trim_inside_a_turn(Tools::Wire, true).await;
}

// ── The todo list stays in the context (`docs/design/todo-carry.md`) ─────

fn todo_list(items: &[(&str, &str)]) -> Vec<zeroclaw_api::plan::PlanEntry> {
    crate::tools::todo_write::parse_entries(&todo_arguments(items)).unwrap()
}

fn todo_arguments(items: &[(&str, &str)]) -> serde_json::Value {
    serde_json::json!({
        "todos": items
            .iter()
            .map(|(status, content)| serde_json::json!({"status": status, "content": content}))
            .collect::<Vec<_>>()
    })
}

fn todo_note(items: &[(&str, &str)]) -> String {
    crate::agent::todo_carry::TodoList::from_entries(&todo_list(items)).note
}

fn todo_call(id: &str, items: &[(&str, &str)]) -> zeroclaw_providers::ChatResponse {
    let mut response = tool_call(id);
    response.tool_calls[0].name = "TodoWrite".into();
    response.tool_calls[0].arguments = todo_arguments(items).to_string();
    response
}

/// [`fixture_with`], without memory, whose agent also has `TodoWrite`.
fn todo_fixture(
    responses: Vec<zeroclaw_providers::ChatResponse>,
    resolved: zeroclaw_config::schema::ResolvedRuntime,
) -> Fixture {
    let mut fx = fixture_with(
        Arc::new(KeywordMemory::default()),
        responses,
        Tools::Native,
        resolved,
    );
    fx.agent.tools = crate::tools::scoped::ScopedToolRegistry::from_raw_for_test(vec![
        Box::new(ProbeTool),
        Box::new(crate::tools::TodoWriteTool::new()),
    ]);
    fx
}

fn last_user_message(requests: &Requests) -> String {
    let requests = requests.lock();
    let request = requests.last().unwrap();
    let asked = request.iter().rev().find(|m| m.role == "user").unwrap();
    asked.content.clone()
}

const OPEN_ITEMS: &[(&str, &str)] = &[("completed", "read"), ("in_progress", "fix")];
const DONE_ITEMS: &[(&str, &str)] = &[("completed", "read"), ("completed", "fix")];

/// A `/shake` takes the `TodoWrite` call; the next message brings the list
/// back, once, and every request after that repeats it where it is.
#[tokio::test]
async fn a_shaken_todo_list_comes_back_with_the_next_message_and_stays() {
    let shake = crate::agent::history_trim::shake_note_text();
    let note = todo_note(OPEN_ITEMS);
    let mut fx = todo_fixture(
        vec![todo_call("t1", OPEN_ITEMS), text("one")],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.turn("still there").await.unwrap();
    assert_eq!(last_user_message(&fx.requests), "still there");

    fx.agent.shake_history();
    fx.agent.turn("go on").await.unwrap();
    assert_eq!(
        last_user_message(&fx.requests),
        format!("{note}{shake}go on")
    );
    assert!(!fx.agent.shake_note_pending());

    fx.agent.turn("and on").await.unwrap();
    assert_eq!(last_user_message(&fx.requests), "and on");
    let requests = fx.requests.lock();
    let [.., told, next] = requests.as_slice() else {
        panic!("two requests expected");
    };
    assert_extends(told, next);
    drop(requests);
    assert!(!fx.agent.history.iter().any(|message| matches!(
        message,
        ConversationMessage::Chat(chat) if chat.content.contains(note.trim_end())
    )));
}

/// A finished list is not brought back, except over a note that still says
/// items are open.
#[tokio::test]
async fn a_finished_todo_list_is_told_only_over_an_older_note() {
    let mut fx = todo_fixture(
        vec![todo_call("t1", DONE_ITEMS), text("one")],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.shake_history();
    fx.agent.turn("go on").await.unwrap();
    assert!(!last_user_message(&fx.requests).contains("<todo_list>"));

    let mut fx = todo_fixture(
        vec![
            todo_call("t1", OPEN_ITEMS),
            text("one"),
            todo_call("t2", DONE_ITEMS),
            text("two"),
        ],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.shake_history();
    fx.agent.turn("finish it").await.unwrap();
    fx.agent.shake_history();
    // A second shake finds only the older note: it must not take its place.
    fx.agent.shake_history();
    fx.agent.turn("what is left").await.unwrap();
    assert!(last_user_message(&fx.requests).starts_with(&todo_note(DONE_ITEMS)));
    fx.agent.turn("thanks").await.unwrap();
    assert_eq!(last_user_message(&fx.requests), "thanks");
}

/// The loop's own trim takes the call in the middle of a turn: the request
/// that follows already has the list, in front of that turn's message.
#[tokio::test]
async fn a_trim_inside_the_loop_keeps_the_todo_list_in_the_very_next_request() {
    const WINDOW: usize = 40_000;
    let mut resolved = zeroclaw_config::schema::ResolvedRuntime {
        model_context_window: WINDOW,
        ..Default::default()
    };
    resolved.context.trim_threshold_percent = 100;
    let padding = "x".repeat(20_000);
    let mut fx = todo_fixture(
        vec![
            todo_call("t1", OPEN_ITEMS),
            text(&format!("one {padding}")),
            text(&format!("two {padding}")),
            text(&format!("three {padding}")),
        ],
        resolved,
    );
    for message in ["first", "second", "third"] {
        fx.agent.turn(message).await.unwrap();
    }
    assert!(!fx.agent.history_has_trim_breadcrumb);
    let before = crate::agent::history::estimate_history_tokens(
        &fx.agent
            .tool_dispatcher
            .to_provider_messages(&fx.agent.history),
    );
    let reply = "y".repeat(4 * (WINDOW + 3_000 - before));
    fx.agent.model_provider = Box::new(RecordingProvider {
        responses: PlMutex::new(vec![
            zeroclaw_providers::ChatResponse {
                text: Some(reply),
                ..tool_call("overflow")
            },
            text("four"),
        ]),
        requests: fx.requests.clone(),
        request_tools: Arc::default(),
        wire: false,
    });
    fx.agent.turn("overflows").await.unwrap();
    assert!(fx.agent.history_has_trim_breadcrumb, "the loop trimmed");

    let expected = format!("{}overflows", todo_note(OPEN_ITEMS));
    let trimmed = fx.requests.lock().last().unwrap().clone();
    assert!(
        !trimmed.iter().any(|m| m.content.contains("\"t1\"")),
        "the TodoWrite call is gone"
    );
    assert_eq!(
        trimmed.iter().filter(|m| m.content == expected).count(),
        1,
        "the list is in front of the running turn's message"
    );

    fx.agent.turn("and now").await.unwrap();
    assert_eq!(last_user_message(&fx.requests), "and now");
    assert_extends(&trimmed, fx.requests.lock().last().unwrap());
}

/// The list is the conversation's: the next agent has it, and so does one
/// whose history came from a store that kept the list beside it.
#[tokio::test]
async fn a_todo_list_outlives_the_agent_and_a_restart() {
    let note = todo_note(OPEN_ITEMS);
    let mut fx = todo_fixture(
        vec![todo_call("t1", OPEN_ITEMS), text("one")],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.shake_history();

    let mut next = todo_fixture(vec![], Default::default());
    next.agent
        .resume_conversation(&fx.agent.conversation_snapshot());
    next.agent.turn("go on").await.unwrap();
    assert!(last_user_message(&next.requests).starts_with(&note));

    let mut restarted = todo_fixture(vec![], Default::default());
    restarted.agent.seed_history(&stored_rows(&fx.agent));
    restarted.agent.restore_todo(&todo_list(OPEN_ITEMS));
    restarted.agent.turn("go on").await.unwrap();
    assert_eq!(
        last_user_message(&restarted.requests),
        format!("{note}go on")
    );
}

/// A deleted turn takes the note it carried along: the list is owed again.
/// A list that turn itself wrote goes with it.
#[tokio::test]
async fn a_deleted_turn_gives_back_the_todo_list_it_carried() {
    let note = todo_note(OPEN_ITEMS);
    let mut fx = todo_fixture(
        vec![
            todo_call("t1", OPEN_ITEMS),
            text("one"),
            text("two"),
            text("three"),
            todo_call("t2", &[("pending", "other")]),
            text("four"),
        ],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.shake_history();
    fx.agent.turn("carried").await.unwrap();

    let mut transcript = stored_rows(&fx.agent);
    transcript.truncate(transcript.len() - 2);
    fx.agent
        .keep_history_shared_with(&transcript, false)
        .unwrap();
    fx.agent.turn("again").await.unwrap();
    assert!(last_user_message(&fx.requests).starts_with(&note));

    fx.agent.turn("change the list").await.unwrap();
    let mut transcript = stored_rows(&fx.agent);
    transcript.truncate(transcript.len() - 2);
    fx.agent
        .keep_history_shared_with(&transcript, false)
        .unwrap();
    fx.agent.turn("and now").await.unwrap();
    assert_eq!(
        last_user_message(&fx.requests),
        "and now",
        "the note in front of \"again\" shows the list"
    );
}

/// Seen live: a turn that carried the list stays, the next ones are deleted
/// and asked again, and the call they make writes the very same list. Once
/// that call is shaken the old note does not stand in for it.
#[tokio::test]
async fn an_older_note_with_the_same_list_does_not_stand_in_for_a_shaken_call() {
    let note = todo_note(OPEN_ITEMS);
    let mut fx = todo_fixture(
        vec![
            todo_call("t1", OPEN_ITEMS),
            text("one"),
            text("two"),
            todo_call("t2", OPEN_ITEMS),
            text("three"),
        ],
        Default::default(),
    );
    fx.agent.turn("start").await.unwrap();
    fx.agent.shake_history();
    fx.agent.turn("carried").await.unwrap();
    assert!(last_user_message(&fx.requests).starts_with(&note));
    fx.agent.turn("write it again").await.unwrap();
    fx.agent.shake_history();
    fx.agent.turn("list it").await.unwrap();
    assert!(
        last_user_message(&fx.requests).starts_with(&note),
        "{}",
        last_user_message(&fx.requests)
    );
    fx.agent.turn("and now").await.unwrap();
    assert_eq!(last_user_message(&fx.requests), "and now");
}

/// Seen live: 126 tool calls after the last `TodoWrite`. The next message
/// asks for the update, once per `remind_after` calls, and a list the model
/// updates is not asked for.
#[tokio::test]
async fn a_todo_list_left_behind_is_asked_for_with_the_next_message() {
    for streamed in [false, true] {
        let mut fx = todo_fixture(
            vec![
                todo_call("t1", OPEN_ITEMS),
                tool_call("c1"),
                text("one"),
                tool_call("c2"),
                text("two"),
                text("three"),
                text("four"),
                tool_call("c3"),
                tool_call("c4"),
                todo_call("t2", OPEN_ITEMS),
                text("five"),
                text("six"),
            ],
            Default::default(),
        );
        fx.agent.todo_remind_after = 2;
        let ask = async |fx: &mut Fixture, message: &str| {
            if streamed {
                let (events, mut sink) = tokio::sync::mpsc::channel(256);
                let drain =
                    zeroclaw_spawn::spawn!(async move { while sink.recv().await.is_some() {} });
                fx.agent
                    .turn_streamed(message, events, None)
                    .await
                    .map_err(|error| format!("{error:?}"))
                    .unwrap();
                drain.await.unwrap();
            } else {
                fx.agent.turn(message).await.unwrap();
            }
            last_user_message(&fx.requests)
        };
        ask(&mut fx, "start").await;
        assert_eq!(ask(&mut fx, "one call so far").await, "one call so far");
        let asked = ask(&mut fx, "two calls").await;
        assert!(asked.starts_with(&todo_note(OPEN_ITEMS)), "{asked}");
        assert!(asked.contains("2 tool calls have run"), "{asked}");
        assert!(asked.ends_with("two calls"), "{asked}");
        let told = fx.requests.lock().last().unwrap().clone();
        assert_eq!(ask(&mut fx, "asked once").await, "asked once");
        assert_extends(&told, fx.requests.lock().last().unwrap());
        ask(&mut fx, "work and update").await;
        assert_eq!(ask(&mut fx, "up to date").await, "up to date");
        assert!(!fx.agent.history.iter().any(|message| matches!(
            message,
            ConversationMessage::Chat(chat) if chat.content.contains("<todo_list>")
        )));
    }
}
