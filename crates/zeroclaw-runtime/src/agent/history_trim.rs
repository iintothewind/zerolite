//! History trimming. When the replayed context exceeds the trim budget, one
//! action runs at every trigger: strip the native tool rounds of every turn
//! but the newest, all at once (what `/shake` does), which keeps every
//! message of the conversation; while still over budget, keep the newest
//! `keep_recent_turns` whole turns; then drop the oldest whole turn one at a
//! time down to the newest turn. A turn is never cut in half, and a turn's
//! tool rows always go together.

use crate::agent::history::estimate_history_tokens;
use zeroclaw_api::model_provider::ConversationMessage;
use zeroclaw_providers::ChatMessage;

/// Fixed tail of the synthetic user-role prompt the max-iteration exit
/// appends to the loop history to ask for a progress report (see
/// `turn/max_iter.rs`). It frames the cap as a planned pause the user decides
/// on, and asks for sources because the report outlives the turn's tool rows
/// (`/shake`, trim). It is runtime scaffolding, not something the user
/// said, so transcript owners that persist the loop history use
/// [`is_max_iteration_summary_prompt`] to keep it out of the stored
/// conversation.
pub const MAX_ITERATION_SUMMARY_PROMPT_SUFFIX: &str = ". This is a planned pause, not a failure \
     and not the end of the task: the user reads your report, then decides whether you go on or \
     change direction. Do not call tools now; a call will not run.\n\
     If you can already answer the user's request, give the answer. Otherwise report progress:\n\
     - what you established, each point with its source (file path, URL, command or id), because \
     tool output may be gone from later context and the next step works from this report;\n\
     - what is unfinished or uncertain;\n\
     - the next step you propose, and any decision you need from the user.\n\
     Write in the user's language, within 1200 Chinese characters or about 750 words. Do not paste \
     long code or retell how you got here.";

/// Opening of the prompt when the turn's own iteration cap was reached; the
/// cap and a closing parenthesis follow it.
pub(crate) const ITERATION_CAP_PROMPT_OPENING: &str =
    "The tool rounds of this turn are used up (limit ";
/// Opening of the prompt when the execution tree's shared budget ran out.
pub(crate) const EXECUTION_TREE_PROMPT_OPENING: &str =
    "The tool rounds shared by this task and its subagents are used up";

/// What the max-iteration exit puts in front of
/// [`MAX_ITERATION_SUMMARY_PROMPT_SUFFIX`].
const MAX_ITERATION_SUMMARY_PROMPT_OPENINGS: &[&str] =
    &[ITERATION_CAP_PROMPT_OPENING, EXECUTION_TREE_PROMPT_OPENING];

/// Whether `content` is the synthetic summary prompt the max-iteration exit
/// appends to the loop history. The exit writes it inside the `[Tool results]`
/// prompt carrier (delegation-turn R6), so the carrier's body is what is
/// matched; a bare string is matched as is.
pub fn is_max_iteration_summary_prompt(content: &str) -> bool {
    let carried = zeroclaw_api::tool_carrier::parse_prompt_tool_carrier(content);
    let body = carried
        .as_ref()
        .map_or(content, |parts| parts.text.as_str());
    body.ends_with(MAX_ITERATION_SUMMARY_PROMPT_SUFFIX)
        && MAX_ITERATION_SUMMARY_PROMPT_OPENINGS
            .iter()
            .any(|opening| body.starts_with(opening))
}

/// Outcome of a trim pass. `trimmed` is true when any row was removed — a
/// whole turn or an older turn's tool rounds — in which case the caller emits
/// a user-visible event and injects a breadcrumb so the loss is never silent.
#[derive(Debug, Clone)]
pub struct TrimResult {
    pub history: Vec<ChatMessage>,
    pub dropped_messages: usize,
    pub dropped_turns: usize,
    pub kept_turns: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub trimmed: bool,
    /// After cascading to `kept_turns == 1`, history still exceeds `budget`.
    pub exceeds_budget: bool,
    /// True when a successful cascade kept fewer turns than `preferred_keep`.
    pub below_preferred_keep: bool,
}

fn is_conversation_system(msg: &ConversationMessage) -> bool {
    matches!(msg, ConversationMessage::Chat(chat) if chat.role == "system")
}

pub(crate) fn is_turn_boundary(msg: &ChatMessage) -> bool {
    msg.role == "user"
        && !msg
            .content
            .starts_with(zeroclaw_api::tool_carrier::TOOL_RESULTS_PREFIX)
}

fn is_system(msg: &ChatMessage) -> bool {
    msg.role == "system"
}

/// Whether a `user`-roled message is machinery the runtime wrote rather than
/// something the operator typed: a prompt-mode `[Tool results]` round, the
/// trim breadcrumb, or a live SOP step context, which like the breadcrumb is
/// machinery AND still a turn boundary. Answering "is this ours" is a
/// different question from [`is_turn_boundary`]'s "does a turn start here",
/// so the two are kept apart: the breadcrumb is machinery AND still a turn
/// boundary, while a tool round is machinery and explicitly not one.
pub fn is_synthetic_user_message(msg: &ChatMessage) -> bool {
    if msg.role != "user" {
        return false;
    }
    let trimmed = msg.content.trim_start();
    trimmed.starts_with(zeroclaw_api::tool_carrier::TOOL_RESULTS_PREFIX)
        || trimmed.starts_with(breadcrumb_text_for(false).as_str())
        || trimmed.starts_with(breadcrumb_text_for(true).as_str())
        || trimmed.starts_with(crate::sop::engine::STEP_CONTEXT_PREFIX)
}

tokio::task_local! {
    /// Set by a surface whose trims leave the dropped rows readable through
    /// the agent's session tools (gateway WS on an anchored backend). Unset
    /// means `false`: the plain breadcrumb.
    static TRIM_ARCHIVE_RECOVERABLE: bool;
}

/// Run `future` with the trim breadcrumb wording chosen for a surface:
/// `recoverable` selects the text that points the model at its session tools.
pub async fn scope_trim_archive_recoverable<F: Future>(recoverable: bool, future: F) -> F::Output {
    TRIM_ARCHIVE_RECOVERABLE.scope(recoverable, future).await
}

#[cfg(test)]
pub(crate) fn sync_scope_trim_archive_recoverable<R>(
    recoverable: bool,
    f: impl FnOnce() -> R,
) -> R {
    TRIM_ARCHIVE_RECOVERABLE.sync_scope(recoverable, f)
}

fn archive_recoverable() -> bool {
    TRIM_ARCHIVE_RECOVERABLE.try_with(|v| *v).unwrap_or(false)
}

/// The closing message of a turn the runtime ends at the context floor: the
/// newest turn alone is over the trim budget and no older row is left to
/// remove (`context-management.md`, "How a trim works"). The wording follows
/// the surface's [`scope_trim_archive_recoverable`], like the breadcrumb.
pub(crate) fn context_floor_pause_text(tokens: u64, budget: usize) -> String {
    crate::i18n::get_required_cli_string_with_args(
        if archive_recoverable() {
            "turn-context-floor-paused-recoverable"
        } else {
            "turn-context-floor-paused"
        },
        &[
            ("tokens", &tokens.to_string()),
            ("budget", &budget.to_string()),
        ],
    )
}

/// The breadcrumb's localized text, kept in one place so the writer, the
/// machinery predicate, and its tests cannot drift apart. `recoverable`
/// selects the wording that names the session tools holding the dropped turns.
fn breadcrumb_text_for(recoverable: bool) -> String {
    breadcrumb_text(recoverable, true)
}

/// The breadcrumb says what the trim did. `omitted`: whole turns went.
/// Otherwise only tool rounds went and every turn is still there, and the
/// text says so, so the model does not guess at questions it cannot see.
fn breadcrumb_text(recoverable: bool, omitted: bool) -> String {
    crate::i18n::get_required_cli_string(match (omitted, recoverable) {
        (true, false) => "history-trim-breadcrumb",
        (true, true) => "history-trim-breadcrumb-recoverable",
        (false, false) => "history-trim-breadcrumb-stripped",
        (false, true) => "history-trim-breadcrumb-stripped-recoverable",
    })
}

fn is_stripped_breadcrumb(content: &str) -> bool {
    content == breadcrumb_text(false, false) || content == breadcrumb_text(true, false)
}

/// What the model is told after a `/shake`, in front of the next user
/// message: the tool rounds above it are gone, by the operator's hand. The
/// wording follows the surface like the breadcrumb's: where the session
/// tools can still read the dropped rounds, it says so. Ends with the blank
/// line that separates it from the message.
pub fn shake_note_text() -> String {
    let note = crate::i18n::get_required_cli_string(if archive_recoverable() {
        "history-shake-note-recoverable"
    } else {
        "history-shake-note"
    });
    format!("{note}\n\n")
}

/// The breadcrumb texts written before a trim could keep a turn without its
/// tool rounds. Stores that keep the breadcrumb as a row still hold them, so
/// they stay recognized; none is written any more.
const LEGACY_BREADCRUMB_TEXTS: &[&str] = &[
    "[earlier turns omitted to fit the context window]",
    "[earlier turns omitted to fit the context window; they are archived, not lost: find them \
     with session_search, then read around a hit with sessions_history (around_message_id)]",
];

/// Whether `content` is exactly one of the trim breadcrumb texts, current or
/// earlier.
pub fn is_trim_breadcrumb(content: &str) -> bool {
    content == breadcrumb_text_for(false)
        || content == breadcrumb_text_for(true)
        || is_stripped_breadcrumb(content)
        || LEGACY_BREADCRUMB_TEXTS.contains(&content)
}

pub(crate) fn count_turns(history: &[ChatMessage]) -> usize {
    history.iter().filter(|m| is_turn_boundary(m)).count()
}

/// Which stage of the trim action a [`TrimStep`] performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrimStepKind {
    /// Remove the native tool rounds of every turn but the newest, keeping
    /// each turn's user message and final assistant answer.
    StripToolRounds,
    /// Keep the newest `keep_recent_turns` whole turns.
    CutToKeep,
    /// Drop the oldest retained whole turn.
    DropOldestTurn,
}

/// One step of the trim action, planned against a history and applied with
/// [`apply_trim_step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrimStep {
    pub kind: TrimStepKind,
    /// Positions in the pre-step history to remove, ascending, non-empty.
    pub removed: Vec<usize>,
    /// Whole turns this step removes (0 for `StripToolRounds`).
    pub dropped_turns: usize,
}

/// Plan the next step of the trim action:
///
/// 1. any turn but the newest (current) one has tool rows → strip them all,
///    in one step: the conversation keeps every message and loses the bulk
///    of its size;
/// 2. else more than `keep_turns` turns → cut to the newest `keep_turns`;
/// 3. else drop the oldest whole turn, down to the newest turn.
///
/// `None` is the floor: only the newest turn remains and it has nothing left
/// to strip. Leading system rows and the owner-recorded breadcrumb (sitting
/// right after them when `crumb_present`) are never removed and never count
/// as turns. Tool rows of a turn go together, so no step orphans a
/// `tool_call_id`.
fn plan_next_trim_step<T>(
    history: &[T],
    keep_turns: usize,
    crumb_present: bool,
    is_system: impl Fn(&T) -> bool,
    is_boundary: impl Fn(&T) -> bool,
    tool_rows_in_turn: impl Fn(&[T], std::ops::Range<usize>) -> Vec<usize>,
) -> Option<TrimStep> {
    let leading_system = history.iter().take_while(|m| is_system(m)).count();
    let body_start = leading_system + usize::from(crumb_present && history.len() > leading_system);
    let boundaries: Vec<usize> = (body_start..history.len())
        .filter(|&i| is_boundary(&history[i]))
        .collect();
    let turns = boundaries.len();
    let keep = keep_turns.max(1);
    let tool_rows: Vec<usize> = (0..turns.saturating_sub(1))
        .flat_map(|t| tool_rows_in_turn(history, boundaries[t]..boundaries[t + 1]))
        .collect();
    if !tool_rows.is_empty() {
        return Some(TrimStep {
            kind: TrimStepKind::StripToolRounds,
            removed: tool_rows,
            dropped_turns: 0,
        });
    }
    if turns > keep {
        return Some(TrimStep {
            kind: TrimStepKind::CutToKeep,
            removed: (body_start..boundaries[turns - keep]).collect(),
            dropped_turns: turns - keep,
        });
    }
    (turns > 1).then(|| TrimStep {
        kind: TrimStepKind::DropOldestTurn,
        removed: (body_start..boundaries[1]).collect(),
        dropped_turns: 1,
    })
}

/// Remove `step.removed` positions from `history` in one pass.
pub(crate) fn apply_trim_step<T>(history: &mut Vec<T>, step: &TrimStep) {
    remove_positions(history, &step.removed);
}

/// Remove the ascending `positions` from `rows` in one pass.
pub(crate) fn remove_positions<T>(rows: &mut Vec<T>, positions: &[usize]) {
    let mut removed = positions.iter().copied().peekable();
    let mut index = 0usize;
    rows.retain(|_| {
        let drop = removed.next_if_eq(&index).is_some();
        index += 1;
        !drop
    });
}

/// Native tool rows of the turn spanning `span` (boundary row excluded):
/// every `tool` row and every assistant row immediately followed by one.
/// A `[Tool results]` user carrier is a chat row and is never one of them:
/// a prompt-mode turn has no `tool` row, so it yields nothing, and a native
/// turn that ended on a runtime-written carrier (the round-cap summary
/// prompt) gives up its native rows and keeps the carrier.
fn chat_tool_rows_in_turn(history: &[ChatMessage], span: std::ops::Range<usize>) -> Vec<usize> {
    (span.start + 1..span.end)
        .filter(|&i| {
            let role = history[i].role.as_str();
            role == "tool"
                || (role == "assistant" && i + 1 < span.end && history[i + 1].role == "tool")
        })
        .collect()
}

/// Durable variant of [`chat_tool_rows_in_turn`]: the `AssistantToolCalls`
/// and `ToolResults` rows of the turn. Never returns a `Chat` row, so the
/// durable chat-row count a session store keys its context start on is
/// unchanged by a strip.
fn conversation_tool_rows_in_turn(
    history: &[ConversationMessage],
    span: std::ops::Range<usize>,
) -> Vec<usize> {
    (span.start + 1..span.end)
        .filter(|&i| {
            matches!(
                history[i],
                ConversationMessage::AssistantToolCalls { .. }
                    | ConversationMessage::ToolResults(_)
            )
        })
        .collect()
}

/// [`plan_next_trim_step`] over provider-facing chat history.
pub(crate) fn plan_next_chat_trim_step(
    history: &[ChatMessage],
    keep_turns: usize,
    crumb_present: bool,
) -> Option<TrimStep> {
    plan_next_trim_step(
        history,
        keep_turns,
        crumb_present,
        is_system,
        is_turn_boundary,
        chat_tool_rows_in_turn,
    )
}

/// Drive the trim action. The caller decided to trim, on a measurement this
/// function cannot see, so the first step applies whatever the history
/// prices at here when it is one of the two deep ones: the tool-round strip,
/// or the keep-N cut where there is nothing to strip. Every later step
/// applies only while the history prices over `budget` or fewer than
/// `min_steps` steps were taken. `budget == 0` is "no fit target": the
/// keep-N cut is then the retention itself and always applies. Returns
/// `(dropped_messages, dropped_turns)`.
///
/// A strip that already fits ends the action with every turn kept. That is
/// a deep cut, not a minimal one: it removes all the tool output there is,
/// so the next trigger finds none and goes on to the keep-N cut.
fn run_trim_cascade<T>(
    history: &mut Vec<T>,
    budget: usize,
    min_steps: usize,
    price: impl Fn(&[T]) -> usize,
    plan: impl Fn(&[T]) -> Option<TrimStep>,
) -> (usize, usize) {
    let mut dropped_messages = 0usize;
    let mut dropped_turns = 0usize;
    let mut steps_taken = 0usize;
    while let Some(step) = plan(history) {
        let deep = matches!(
            step.kind,
            TrimStepKind::StripToolRounds | TrimStepKind::CutToKeep
        );
        let apply = (steps_taken == 0 && deep)
            || (budget == 0 && step.kind == TrimStepKind::CutToKeep)
            || (budget > 0 && price(history) > budget)
            || steps_taken < min_steps;
        if !apply {
            break;
        }
        dropped_messages += step.removed.len();
        dropped_turns += step.dropped_turns;
        apply_trim_step(history, &step);
        steps_taken += 1;
    }
    (dropped_messages, dropped_turns)
}

/// Front breadcrumb injected after the system messages so the model SEES that
/// earlier turns were cut and cannot confabulate dropped work as present.
/// The wording follows the surface's [`scope_trim_archive_recoverable`].
pub fn breadcrumb() -> ChatMessage {
    breadcrumb_for(archive_recoverable())
}

/// The breadcrumb in an explicit wording, for callers that know the surface.
pub fn breadcrumb_for(recoverable: bool) -> ChatMessage {
    ChatMessage::user(breadcrumb_text_for(recoverable).as_str())
}

/// Insert the trim breadcrumb after the leading system messages unless the
/// owner's `crumb_present` record says one is already sitting there. Returns
/// whether a breadcrumb is present after the call, so the caller can store it
/// as the population's authoritative provenance instead of re-inferring it
/// from text later.
pub fn insert_breadcrumb_deduped(history: &mut Vec<ChatMessage>, crumb_present: bool) -> bool {
    place_breadcrumb(history, crumb_present, true)
}

/// Leave the breadcrumb a trim owes: the wording for what the trim did
/// (`omitted`: it dropped whole turns; otherwise it removed tool rounds
/// only). A breadcrumb already there stays, except that one saying no turn
/// was omitted is replaced once a turn is. Returns whether a breadcrumb is
/// present after the call.
pub fn place_breadcrumb(
    history: &mut Vec<ChatMessage>,
    crumb_present: bool,
    omitted: bool,
) -> bool {
    let system_count = history.iter().take_while(|m| is_system(m)).count();
    if crumb_present {
        if omitted
            && let Some(crumb) = history.get_mut(system_count)
            && crumb.role == "user"
            && is_stripped_breadcrumb(&crumb.content)
        {
            crumb.content = breadcrumb_text(archive_recoverable(), true);
        }
        return true;
    }
    history.insert(
        system_count,
        ChatMessage::user(breadcrumb_text(archive_recoverable(), omitted).as_str()),
    );
    true
}

/// Give `into` the breadcrumb `from` holds, word for word: inserted after
/// the leading system messages, or written over the one already there. A
/// request built beside the history carries the history's own breadcrumb,
/// never a second rendering of it.
pub fn mirror_breadcrumb(from: &[ChatMessage], into: &mut Vec<ChatMessage>) {
    let at = from.iter().take_while(|m| is_system(m)).count();
    let Some(crumb) = from
        .get(at)
        .filter(|m| m.role == "user" && is_trim_breadcrumb(&m.content))
    else {
        return;
    };
    let system_count = into.iter().take_while(|m| is_system(m)).count();
    match into.get_mut(system_count) {
        Some(existing) if existing.role == "user" && is_trim_breadcrumb(&existing.content) => {
            existing.content.clone_from(&crumb.content);
        }
        _ => into.insert(system_count, crumb.clone()),
    }
}

// ── Budget-cascade primitives (one budget: trigger and fit target) ───────

/// The provider-measured size of a message population, pinned to the exact
/// route and tool catalog that produced it. Recorded when a provider reports
/// `usage.input_tokens`, and handed across the turn boundary so the next
/// turn's meter starts on this number instead of falling back to a fresh
/// local estimate.
#[derive(Debug, Clone)]
pub struct ContextAnchor {
    /// Route provider name the report came from.
    pub provider_name: String,
    /// Model the provider request was sent to.
    pub model: String,
    /// The whole measured request the provider reported, including the
    /// preamble rows and tool schemas the request carried beyond the durable
    /// rows. Preamble bytes stay inside this number: never re-priced in the
    /// tail, which keeps the meter conservative.
    pub reported_tokens: usize,
    /// Durable history length when the report was captured; the anchored
    /// prefix is `history[..anchored_population_len]`.
    pub anchored_population_len: usize,
    /// Fingerprint of the anchored prefix in row order. The durable ->
    /// provider transform is deterministic, so prefix equality in durable
    /// space pins the provider-space prefix the provider measured.
    pub anchored_prefix_fingerprint: u64,
    /// Tool schema tokens priced into the measured request, so a catalog
    /// change between turns invalidates the anchor.
    pub anchored_tool_schema_tokens: usize,
    /// The local estimator's raw size of the anchored prefix, carried for the
    /// dispatch ratio (`reported / estimate`). Never shown as a meter number.
    pub anchored_prefix_estimate: usize,
}

/// Order-sensitive fingerprint of a message population: role then content, in
/// row order. Two populations hash equal iff every row matches.
pub fn provider_prefix_fingerprint(rows: &[ChatMessage]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for row in rows {
        row.role.hash(&mut hasher);
        row.content.hash(&mut hasher);
    }
    hasher.finish()
}

/// Conservative margin on a raw local estimate published as a pre-send meter
/// number. The estimator is biased low for the tokenizer families that bill
/// these requests, so the number shown before dispatch must sit above what
/// the provider reports. One tenth is the margin: the families in use come in
/// far closer than the 1.24× that once motivated a quarter, and an
/// over-wide margin trims early for no benefit. The margin lives at the
/// consumption sites; the estimator heuristics stay byte-identical.
pub fn conservative_estimate_tokens(raw: usize) -> usize {
    (raw * 11).div_ceil(10)
}

/// Provider-authoritative context size, replacing the bare local estimate
/// wherever a trim decision is made after a billed response.
///
/// A provider reports the prompt size of a request **as it was sent**
/// (`usage.input_tokens` / `prompt_tokens`). That is the occupancy support
/// fact when present. Between that report and the next trim check, the loop
/// appends messages the provider has not billed yet — the assistant reply and
/// the tool results it just produced. Those unbilled rows are priced with the
/// local heuristic.
///
/// Before any provider report exists (first iteration, or a provider that
/// emits no usage), [`ContextCalibration::current`] degrades to the plain
/// whole-history estimate.
#[derive(Debug, Clone, Default)]
pub struct ContextCalibration {
    /// Prompt tokens as reported by the provider for the request sent when the
    /// history had `calibrated_history_len` messages. `None` until a provider
    /// reports usage.
    reported_input_tokens: Option<usize>,
    /// `history.len()` at the moment `reported_input_tokens` was captured.
    calibrated_history_len: usize,
    /// Route identity the report came from; an anchor is only valid for the
    /// exact provider + model that produced it.
    provider_name: Option<String>,
    model: Option<String>,
    /// Fingerprint, tool schema token count, and raw estimator size of the
    /// anchored prefix — see [`ContextAnchor`].
    anchored_prefix_fingerprint: u64,
    anchored_tool_schema_tokens: usize,
    anchored_prefix_estimate: usize,
}

impl ContextCalibration {
    /// A fresh calibration with no provider anchor: every read is the plain
    /// whole-history estimate until [`Self::observe_reported`] lands.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a provider report anchors this calibration.
    #[must_use]
    pub fn is_anchored(&self) -> bool {
        self.reported_input_tokens.is_some()
    }

    /// Record a provider-authoritative prompt size for the current history.
    /// Called each time a response carries `usage.input_tokens`; the reported
    /// value is the full prompt the provider just saw, so the messages present
    /// now are all accounted for and become the new anchor. The route and the
    /// tool schema charge are recorded with it so a later turn can check the
    /// anchor against its own request.
    pub fn observe_reported(
        &mut self,
        reported_input_tokens: usize,
        history: &[ChatMessage],
        provider_name: &str,
        model: &str,
        tool_schema_tokens: usize,
    ) {
        self.reported_input_tokens = Some(reported_input_tokens);
        self.calibrated_history_len = history.len();
        self.provider_name = Some(provider_name.to_string());
        self.model = Some(model.to_string());
        self.anchored_prefix_fingerprint = provider_prefix_fingerprint(history);
        self.anchored_tool_schema_tokens = tool_schema_tokens;
        self.anchored_prefix_estimate = estimate_history_tokens(history);
    }

    /// A calibration seeded from a previous turn's anchor: the turn starts with
    /// the provider's number already in place, so the loop's calibration, the
    /// dispatch ratio, and the meter all read the same measurement from the
    /// first iteration.
    #[must_use]
    pub fn seeded(seed: &ContextAnchor) -> Self {
        Self {
            reported_input_tokens: Some(seed.reported_tokens),
            calibrated_history_len: seed.anchored_population_len,
            provider_name: Some(seed.provider_name.clone()),
            model: Some(seed.model.clone()),
            anchored_prefix_fingerprint: seed.anchored_prefix_fingerprint,
            anchored_tool_schema_tokens: seed.anchored_tool_schema_tokens,
            anchored_prefix_estimate: seed.anchored_prefix_estimate,
        }
    }

    /// The anchor to hand to the next turn. `None` when no provider report has
    /// landed in this calibration.
    #[must_use]
    pub fn cross_turn_anchor(&self) -> Option<ContextAnchor> {
        self.reported_input_tokens.map(|reported| ContextAnchor {
            provider_name: self.provider_name.clone().unwrap_or_default(),
            model: self.model.clone().unwrap_or_default(),
            reported_tokens: reported,
            anchored_population_len: self.calibrated_history_len,
            anchored_prefix_fingerprint: self.anchored_prefix_fingerprint,
            anchored_tool_schema_tokens: self.anchored_tool_schema_tokens,
            anchored_prefix_estimate: self.anchored_prefix_estimate,
        })
    }

    /// Current context size: the authoritative anchor plus the estimated cost
    /// of any messages appended since it was captured. With no anchor yet, the
    /// whole history is estimated locally.
    #[must_use]
    pub fn current(&self, history: &[ChatMessage]) -> usize {
        match self.reported_input_tokens {
            None => estimate_history_tokens(history),
            Some(reported) => {
                let unbilled = history.len().saturating_sub(self.calibrated_history_len);
                let tail = &history[history.len().saturating_sub(unbilled)..];
                reported.saturating_add(estimate_history_tokens(tail))
            }
        }
    }
}

/// Price a population for the fit check: the larger of the per-message sum
/// and the whole-slice estimate. A provider view that prices the whole slice
/// higher than the sum of its messages (framing per call, one-time tool
/// schemas, attachment accounting) must not keep more than actually fits, and
/// a few framing tokens of drift the other way must not make a fitting
/// retention look like an over-budget floor.
fn settled_price<T>(history: &[T], estimate: impl Fn(&[T]) -> usize) -> usize {
    let per_message: usize = history
        .iter()
        .map(|m| estimate(std::slice::from_ref(m)))
        .sum();
    per_message.max(estimate(history))
}

/// Run the trim action against `budget`.
///
/// The action: strip the tool rounds of every turn but the newest; then,
/// while the request still exceeds the budget, keep the newest
/// `preferred_keep` whole turns; then drop the oldest whole turn one at a
/// time down to the newest turn. See [`plan_next_chat_trim_step`] and
/// [`run_trim_cascade`].
///
/// `budget == 0` means "no fit target": the strip and the keep-N cut apply.
/// `min_steps` forces at least that many steps even when the history already
/// fits — context-overflow recovery uses it so the retry is strictly smaller
/// than the rejected request.
pub fn trim_to_fit_with_crumb(
    history: Vec<ChatMessage>,
    preferred_keep: usize,
    budget: usize,
    model_window: usize,
    has_leading_breadcrumb: bool,
    min_steps: usize,
) -> TrimResult {
    let tokens_before = estimate_history_tokens(&history);
    let preferred = preferred_keep.max(1);
    let price = |h: &[ChatMessage]| settled_price(h, estimate_history_tokens);
    let mut history = history;
    let (dropped_messages, dropped_turns) =
        run_trim_cascade(&mut history, budget, min_steps, price, |h| {
            plan_next_chat_trim_step(h, preferred, has_leading_breadcrumb)
        });
    let leading_system = history.iter().take_while(|m| is_system(m)).count();
    let body_start =
        leading_system + usize::from(has_leading_breadcrumb && history.len() > leading_system);
    let kept_turns = count_turns(&history[body_start..]);
    let tokens_after = price(&history);
    // The hard floor is the model's own capacity: a retention that misses the
    // trim budget but still fits the window is a soft floor — the newest turn
    // is dispatched rather than rejected. Only a population the model cannot
    // take is an unsatisfiable floor.
    let exceeds_budget = model_window > 0 && tokens_after > model_window;
    TrimResult {
        history,
        dropped_messages,
        dropped_turns,
        kept_turns,
        tokens_before,
        tokens_after,
        trimmed: dropped_messages > 0,
        exceeds_budget,
        below_preferred_keep: dropped_turns > 0 && !exceeds_budget && kept_turns < preferred,
    }
}

/// Cascade to the trim budget, without a leading synthetic breadcrumb.
pub fn trim_to_fit(
    history: Vec<ChatMessage>,
    preferred_keep: usize,
    budget: usize,
    model_window: usize,
) -> TrimResult {
    trim_to_fit_with_crumb(history, preferred_keep, budget, model_window, false, 0)
}

/// Outcome of trimming durable [`ConversationMessage`] history. Mirrors
/// [`TrimResult`] accounting so Agent / session / UI stay aligned with the
/// provider-facing cascade.
#[derive(Debug, Clone)]
pub struct ConversationTrimResult {
    pub history: Vec<ConversationMessage>,
    pub dropped_messages: usize,
    pub dropped_turns: usize,
    pub kept_turns: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub trimmed: bool,
    pub exceeds_budget: bool,
    pub below_preferred_keep: bool,
}

/// A durable turn boundary: a plain user chat message that is not the
/// synthetic `[Tool results]` continuation row.
fn is_conversation_boundary(message: &ConversationMessage) -> bool {
    matches!(
        message,
        ConversationMessage::Chat(chat)
            if chat.role == "user"
                && !chat
                    .content
                    .starts_with(zeroclaw_api::tool_carrier::TOOL_RESULTS_PREFIX)
    )
}

/// Local token estimate for durable history: the same ~4 chars/token
/// heuristic used for provider-facing history, applied to every text-bearing
/// part of each row.
pub(crate) fn estimate_conversation_tokens(history: &[ConversationMessage]) -> usize {
    fn text_tokens(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        text.len().div_ceil(4)
    }

    history
        .iter()
        .map(|message| match message {
            ConversationMessage::Chat(chat) => text_tokens(&chat.content)
                .saturating_add(text_tokens(
                    chat.reasoning_content.as_deref().unwrap_or_default(),
                ))
                .saturating_add(4),
            ConversationMessage::AssistantToolCalls {
                text,
                tool_calls,
                reasoning_content,
            } => {
                let mut n = 4usize;
                if let Some(t) = text {
                    n = n.saturating_add(text_tokens(t));
                }
                if let Some(r) = reasoning_content {
                    n = n.saturating_add(text_tokens(r));
                }
                for call in tool_calls {
                    n = n
                        .saturating_add(text_tokens(&call.name))
                        .saturating_add(text_tokens(&call.arguments))
                        .saturating_add(4);
                }
                n
            }
            ConversationMessage::ToolResults(results) => results
                .iter()
                .map(|r| text_tokens(&r.content).saturating_add(4))
                .sum(),
        })
        .sum()
}

/// Durable conversation cascade — the same action as [`trim_to_fit`].
pub fn trim_conversation_to_fit(
    history: Vec<ConversationMessage>,
    preferred_keep: usize,
    budget: usize,
    model_window: usize,
) -> ConversationTrimResult {
    trim_conversation_to_fit_with(
        history,
        preferred_keep,
        budget,
        model_window,
        estimate_conversation_tokens,
    )
}

/// Like [`trim_conversation_to_fit`], but sizes history with `estimate`
/// (e.g. provider-view estimate via `to_provider_messages`).
pub fn trim_conversation_to_fit_with(
    history: Vec<ConversationMessage>,
    preferred_keep: usize,
    budget: usize,
    model_window: usize,
    estimate: impl Fn(&[ConversationMessage]) -> usize,
) -> ConversationTrimResult {
    trim_conversation_to_fit_with_crumb(
        history,
        preferred_keep,
        budget,
        model_window,
        estimate,
        false,
    )
}

/// Like [`trim_conversation_to_fit_with`], but treating a leading
/// synthetic breadcrumb as a non-turn: it never consumes a keep-N slot and is
/// never dropped by the cascade.
pub fn trim_conversation_to_fit_with_crumb(
    history: Vec<ConversationMessage>,
    preferred_keep: usize,
    budget: usize,
    model_window: usize,
    estimate: impl Fn(&[ConversationMessage]) -> usize,
    has_leading_breadcrumb: bool,
) -> ConversationTrimResult {
    let tokens_before = estimate(&history);
    let preferred = preferred_keep.max(1);
    let price = |h: &[ConversationMessage]| settled_price(h, &estimate);
    let mut history = history;
    let (dropped_messages, dropped_turns) = run_trim_cascade(&mut history, budget, 0, price, |h| {
        plan_next_trim_step(
            h,
            preferred,
            has_leading_breadcrumb,
            is_conversation_system,
            is_conversation_boundary,
            conversation_tool_rows_in_turn,
        )
    });
    let leading_system = history
        .iter()
        .take_while(|m| is_conversation_system(m))
        .count();
    let body_start =
        leading_system + usize::from(has_leading_breadcrumb && history.len() > leading_system);
    let kept_turns = history[body_start..]
        .iter()
        .filter(|m| is_conversation_boundary(m))
        .count();
    let tokens_after = price(&history);
    // The hard floor is the model's own capacity; see `trim_to_fit_with_crumb`.
    let exceeds_budget = model_window > 0 && tokens_after > model_window;
    ConversationTrimResult {
        history,
        dropped_messages,
        dropped_turns,
        kept_turns,
        tokens_before,
        tokens_after,
        trimmed: dropped_messages > 0,
        exceeds_budget,
        below_preferred_keep: dropped_turns > 0 && !exceeds_budget && kept_turns < preferred,
    }
}

fn warn_below_preferred_keep_inner(
    preferred_keep: usize,
    budget: usize,
    below_preferred_keep: bool,
    kept_turns: usize,
    tokens_after: usize,
) {
    if !below_preferred_keep {
        return;
    }
    ::zeroclaw_log::record!(
        WARN,
        ::zeroclaw_log::Event::new(module_path!(), ::zeroclaw_log::Action::Note)
            .with_category(::zeroclaw_log::EventCategory::Agent)
            .with_attrs(::serde_json::json!({
                "preferred_keep": preferred_keep,
                "kept_turns": kept_turns,
                "trim_budget": budget,
                "tokens_after": tokens_after,
                "error_key": "context_trim_below_preferred_keep",
            })),
        format!(
            "Context trim kept {kept_turns} turn(s), below preferred keep_recent_turns={preferred_keep}, to fit trim budget {budget}"
        )
    );
}

/// Log a warning when the cascade kept fewer turns than the preferred keep.
pub fn warn_if_below_preferred_keep(preferred_keep: usize, budget: usize, result: &TrimResult) {
    warn_below_preferred_keep_inner(
        preferred_keep,
        budget,
        result.below_preferred_keep,
        result.kept_turns,
        result.tokens_after,
    );
}

/// Durable-history variant of [`warn_if_below_preferred_keep`].
pub fn warn_if_conversation_below_preferred_keep(
    preferred_keep: usize,
    budget: usize,
    result: &ConversationTrimResult,
) {
    warn_below_preferred_keep_inner(
        preferred_keep,
        budget,
        result.below_preferred_keep,
        result.kept_turns,
        result.tokens_after,
    );
}

/// Insert the trim breadcrumb into structured history after leading system
/// messages, unless one (of either wording) is already sitting there.
#[cfg(test)]
pub(crate) fn insert_conversation_breadcrumb_deduped(history: &mut Vec<ConversationMessage>) {
    place_conversation_breadcrumb(history, true);
}

/// [`place_breadcrumb`] for structured history.
pub(crate) fn place_conversation_breadcrumb(history: &mut Vec<ConversationMessage>, omitted: bool) {
    let system_count = history
        .iter()
        .take_while(|m| is_conversation_system(m))
        .count();
    if let Some(ConversationMessage::Chat(crumb)) = history.get_mut(system_count)
        && crumb.role == "user"
        && is_trim_breadcrumb(&crumb.content)
    {
        if omitted && is_stripped_breadcrumb(&crumb.content) {
            crumb.content = breadcrumb_text(archive_recoverable(), true);
        }
        return;
    }
    history.insert(
        system_count,
        ConversationMessage::Chat(ChatMessage::user(
            breadcrumb_text(archive_recoverable(), omitted).as_str(),
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroclaw_providers::{ToolCall, ToolResultMessage};

    fn sys(c: &str) -> ChatMessage {
        ChatMessage::system(c)
    }
    fn user(c: &str) -> ChatMessage {
        ChatMessage::user(c)
    }
    fn asst(c: &str) -> ChatMessage {
        ChatMessage::assistant(c)
    }
    fn tool(c: &str) -> ChatMessage {
        ChatMessage::tool(c)
    }

    /// Content of the first retained turn boundary, so a cascade assertion can
    /// name which turn survived instead of counting messages.
    fn first_kept_user_content(result: &TrimResult) -> String {
        result
            .history
            .iter()
            .find(|m| is_turn_boundary(m))
            .expect("kept history must retain at least one turn boundary")
            .content
            .clone()
    }

    #[test]
    fn max_iteration_summary_prompt_is_recognised_and_nothing_else() {
        for exhaustion in [
            "The tool rounds of this turn are used up (limit 10)",
            EXECUTION_TREE_PROMPT_OPENING,
        ] {
            assert!(is_max_iteration_summary_prompt(&format!(
                "{exhaustion}{MAX_ITERATION_SUMMARY_PROMPT_SUFFIX}"
            )));
        }
        assert!(!is_max_iteration_summary_prompt(
            "This is a planned pause, not a failure and not the end of the task."
        ));
        assert!(!is_max_iteration_summary_prompt(&format!(
            "my own words{MAX_ITERATION_SUMMARY_PROMPT_SUFFIX}"
        )));
    }

    #[test]
    fn max_iteration_summary_carrier_is_recognised() {
        use zeroclaw_api::tool_carrier::render_prompt_tool_carrier;
        // The exact row `finish_after_max_iterations` writes: the prompt rides
        // the `[Tool results]` carrier (delegation-turn R6).
        for exhaustion in [
            "The tool rounds of this turn are used up (limit 10)",
            EXECUTION_TREE_PROMPT_OPENING,
        ] {
            let written = render_prompt_tool_carrier(
                &format!("{exhaustion}{MAX_ITERATION_SUMMARY_PROMPT_SUFFIX}"),
                &[],
            );
            assert!(is_max_iteration_summary_prompt(&written), "{written}");
        }
        // A carrier with any other body is an ordinary tool-result row.
        let other = render_prompt_tool_carrier("price: 42", &[]);
        assert!(!is_max_iteration_summary_prompt(&other), "{other}");
        let quoted = render_prompt_tool_carrier(
            &format!("my own words{MAX_ITERATION_SUMMARY_PROMPT_SUFFIX}"),
            &[],
        );
        assert!(!is_max_iteration_summary_prompt(&quoted), "{quoted}");
    }

    /// A declared native tool-result carrier for one image: the envelope the
    /// runtime writes, with the attachment at the fixed position.
    fn image_tool_carrier(target: &str) -> String {
        let attachments = vec![zeroclaw_api::media::RenderedMarker {
            target: target.to_string(),
            kind: zeroclaw_api::media::MarkerKind::Image,
        }];
        serde_json::json!({
            "tool_call_id": "call_image",
            "content": "",
            "attachments": zeroclaw_api::tool_carrier::render_native_attachments(&attachments),
        })
        .to_string()
    }

    fn conversation_system(content: &str) -> ConversationMessage {
        ConversationMessage::Chat(ChatMessage::system(content))
    }

    fn conversation_user(content: &str) -> ConversationMessage {
        ConversationMessage::Chat(ChatMessage::user(content))
    }

    fn conversation_assistant(content: &str) -> ConversationMessage {
        ConversationMessage::Chat(ChatMessage::assistant(content))
    }

    fn push_tool_exchange(history: &mut Vec<ConversationMessage>, index: usize) {
        let id = format!("call-{index}");
        history.push(ConversationMessage::AssistantToolCalls {
            text: Some(format!("calling tool {index}")),
            tool_calls: vec![ToolCall {
                id: id.clone(),
                name: "shell".into(),
                arguments: "{}".into(),
                extra_content: None,
            }],
            reasoning_content: None,
        });
        history.push(ConversationMessage::ToolResults(vec![ToolResultMessage {
            attachments: Vec::new(),
            tool_call_id: id,
            content: format!("result {index}"),
            tool_name: "shell".into(),
        }]));
    }

    fn assert_structural_tool_pairs(history: &[ConversationMessage]) {
        for (index, message) in history.iter().enumerate() {
            match message {
                ConversationMessage::AssistantToolCalls { tool_calls, .. } => {
                    let Some(ConversationMessage::ToolResults(results)) = history.get(index + 1)
                    else {
                        panic!("assistant tool calls must be followed by tool results");
                    };
                    assert_eq!(results.len(), tool_calls.len());
                    assert_eq!(results[0].tool_call_id, tool_calls[0].id);
                }
                ConversationMessage::ToolResults(_) => assert!(matches!(
                    index
                        .checked_sub(1)
                        .and_then(|previous| history.get(previous)),
                    Some(ConversationMessage::AssistantToolCalls { .. })
                )),
                ConversationMessage::Chat(_) => {}
            }
        }
    }

    #[test]
    fn trim_conversation_to_recent_turns_keeps_single_tool_heavy_turn_over_cap() {
        let mut history = vec![conversation_user("run the workflow")];
        for index in 0..31 {
            push_tool_exchange(&mut history, index);
        }
        history.push(conversation_assistant("workflow complete"));
        assert_eq!(history.len(), 64);

        let result = trim_conversation_to_fit_with(
            history,
            50,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(!result.trimmed);
        assert_eq!(result.dropped_messages, 0);
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.kept_turns, 1);
        assert_eq!(result.history.len(), 64);
        assert!(matches!(
            result.history.first(),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "run the workflow"
        ));
        assert!(matches!(
            result.history.last(),
            Some(ConversationMessage::Chat(message))
                if message.role == "assistant" && message.content == "workflow complete"
        ));
        assert_structural_tool_pairs(&result.history);
    }

    #[test]
    fn trim_conversation_to_recent_turns_drops_old_turn_at_one_turn_limit() {
        let mut history = vec![
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_user("new request"),
        ];
        for index in 0..25 {
            push_tool_exchange(&mut history, index);
        }
        history.push(conversation_assistant("new answer"));

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.kept_turns, 1);
        assert!(matches!(
            result.history.first(),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "new request"
        ));
        assert!(matches!(
            result.history.last(),
            Some(ConversationMessage::Chat(message))
                if message.role == "assistant" && message.content == "new answer"
        ));
        assert_structural_tool_pairs(&result.history);
    }

    #[test]
    fn trim_conversation_to_recent_turns_counts_turns_not_tool_rows() {
        let mut history = vec![conversation_system("system")];
        for turn in 0..60 {
            history.push(conversation_user(&format!("request {turn}")));
            for tool in 0..3 {
                push_tool_exchange(&mut history, turn * 10 + tool);
            }
            history.push(conversation_assistant(&format!("answer {turn}")));
        }

        let result =
            trim_conversation_to_fit_with(history, 50, 0, 0, |m: &[ConversationMessage]| {
                crate::agent::history_trim::estimate_conversation_tokens(m)
            });

        assert!(result.trimmed);
        assert_eq!(result.dropped_turns, 10);
        assert_eq!(result.kept_turns, 50);
        assert!(matches!(
            result.history.get(1),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "request 10"
        ));
        assert!(matches!(
            result.history.last(),
            Some(ConversationMessage::Chat(message))
                if message.role == "assistant" && message.content == "answer 59"
        ));
        assert_structural_tool_pairs(&result.history);
    }

    #[test]
    fn trim_conversation_to_recent_turns_zero_cap_preserves_newest_complete_turn() {
        let history = vec![
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_user("new request"),
            conversation_assistant("new answer"),
        ];

        let result = trim_conversation_to_fit_with(
            history,
            0,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 1);
        assert_eq!(result.history.len(), 2);
        assert!(matches!(
            result.history.first(),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "new request"
        ));
    }

    #[test]
    fn trim_conversation_to_recent_turns_excludes_and_normalizes_system_messages() {
        let history = vec![
            conversation_system("primary system"),
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_system("late system"),
            conversation_user("new request"),
            conversation_assistant("new answer"),
        ];

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 3);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 1);
        // Only the LEADING system prefix is non-droppable: tools and skills
        // live there. A system row that sits inside the body belongs to the
        // turn it appears in and falls with it.
        assert_eq!(result.history.len(), 3);
        assert!(matches!(
            &result.history[..],
            [
                ConversationMessage::Chat(first_system),
                ConversationMessage::Chat(user),
                ConversationMessage::Chat(assistant),
            ] if first_system.role == "system"
                && first_system.content == "primary system"
                && user.role == "user"
                && user.content == "new request"
                && assistant.role == "assistant"
                && assistant.content == "new answer"
        ));
    }

    #[test]
    fn trim_conversation_to_recent_turns_under_cap_preserves_late_system_order() {
        let history = vec![
            conversation_user("request"),
            conversation_assistant("answer"),
            conversation_system("late system"),
        ];
        let original = serde_json::to_value(&history).expect("fixture should serialize");

        let result = trim_conversation_to_fit_with(
            history,
            3,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(!result.trimmed);
        assert_eq!(result.dropped_messages, 0);
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.kept_turns, 1);
        assert_eq!(
            serde_json::to_value(&result.history).expect("result should serialize"),
            original,
            "under-cap history must remain shape- and order-identical"
        );
    }

    #[test]
    fn trim_conversation_to_recent_turns_non_system_at_cap_preserves_late_system_order() {
        let history = vec![
            conversation_user("request"),
            conversation_assistant("answer"),
            conversation_system("late system"),
        ];
        let original = serde_json::to_value(&history).expect("fixture should serialize");

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(!result.trimmed);
        assert_eq!(result.dropped_messages, 0);
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.kept_turns, 1);
        assert_eq!(
            serde_json::to_value(&result.history).expect("result should serialize"),
            original,
            "system messages must not create cap pressure or change history order"
        );
    }

    #[test]
    fn trim_conversation_to_recent_turns_leaves_history_without_user_boundary_unchanged() {
        let mut history = vec![conversation_system("system")];
        push_tool_exchange(&mut history, 0);
        history.push(conversation_assistant("done"));
        let original = serde_json::to_value(&history).expect("fixture should serialize");

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(!result.trimmed);
        assert_eq!(result.dropped_messages, 0);
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.kept_turns, 0);
        assert_eq!(
            serde_json::to_value(&result.history).expect("result should serialize"),
            original
        );
        assert_structural_tool_pairs(&result.history);
    }

    #[test]
    fn trim_conversation_to_recent_turns_counts_later_user_matching_breadcrumb() {
        let breadcrumb_content = breadcrumb().content;
        let history = vec![
            conversation_system("system"),
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_user(&breadcrumb_content),
            conversation_assistant("new answer"),
        ];

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 1);
        assert!(matches!(
            &result.history[..],
            [
                ConversationMessage::Chat(system),
                ConversationMessage::Chat(user),
                ConversationMessage::Chat(assistant),
            ] if system.role == "system"
                && user.role == "user"
                && user.content == breadcrumb_content
                && assistant.role == "assistant"
                && assistant.content == "new answer"
        ));
    }

    #[test]
    fn trim_conversation_to_recent_turns_does_not_mistake_first_user_for_breadcrumb() {
        let breadcrumb_content = breadcrumb().content;
        let history = vec![
            conversation_system("system"),
            conversation_user(&breadcrumb_content),
            conversation_assistant("old answer"),
            conversation_user("new request"),
            conversation_assistant("new answer"),
        ];

        let result = trim_conversation_to_fit_with(
            history,
            1,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 1);
        assert!(matches!(
            &result.history[..],
            [
                ConversationMessage::Chat(system),
                ConversationMessage::Chat(user),
                ConversationMessage::Chat(assistant),
            ] if system.role == "system"
                && user.role == "user"
                && user.content == "new request"
                && assistant.role == "assistant"
                && assistant.content == "new answer"
        ));
    }

    #[test]
    fn trim_conversation_to_recent_turns_drops_minimum_oldest_turns_for_turn_cap() {
        let history = vec![
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_user("middle request"),
            conversation_assistant("middle answer"),
            conversation_user("new request"),
            conversation_assistant("new answer"),
        ];

        let result = trim_conversation_to_fit_with(
            history,
            2,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
        );

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 2);
        assert_eq!(result.history.len(), 4);
        assert!(matches!(
            result.history.first(),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "middle request"
        ));
        assert!(matches!(
            result.history.last(),
            Some(ConversationMessage::Chat(message))
                if message.role == "assistant" && message.content == "new answer"
        ));
    }

    #[test]
    fn trim_conversation_to_recent_turns_second_trim_excludes_leading_breadcrumb() {
        let mut history = vec![
            conversation_system("system"),
            ConversationMessage::Chat(breadcrumb()),
            conversation_user("old request"),
            conversation_assistant("old answer"),
            conversation_user("middle request"),
            conversation_assistant("middle answer"),
        ];

        let first = trim_conversation_to_fit_with_crumb(
            history,
            2,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
            true,
        );
        assert!(
            !first.trimmed,
            "a synthetic breadcrumb must not push an exactly-at-cap body over the limit"
        );

        history = first.history;
        history.push(conversation_user("new request"));
        history.push(conversation_assistant("new answer"));
        let second = trim_conversation_to_fit_with_crumb(
            history,
            2,
            usize::MAX,
            0,
            |m: &[ConversationMessage]| crate::agent::history_trim::estimate_conversation_tokens(m),
            true,
        );

        assert!(second.trimmed);
        assert_eq!(second.dropped_messages, 2);
        assert_eq!(second.dropped_turns, 1);
        assert_eq!(second.kept_turns, 2);
        // The leading breadcrumb is not a turn: it survives the trim in place
        // and never consumes a keep-N slot, so the retained set is the system
        // prefix, the crumb, and the two newest whole turns.
        assert_eq!(second.history.len(), 6);
        let breadcrumb_content = breadcrumb().content;
        assert_eq!(
            second
                .history
                .iter()
                .filter(|message| matches!(
                    message,
                    ConversationMessage::Chat(chat)
                        if chat.role == "user" && chat.content == breadcrumb_content
                ))
                .count(),
            1
        );
        assert!(matches!(
            second.history.get(2),
            Some(ConversationMessage::Chat(message))
                if message.role == "user" && message.content == "middle request"
        ));
        assert!(matches!(
            second.history.last(),
            Some(ConversationMessage::Chat(message))
                if message.role == "assistant" && message.content == "new answer"
        ));
    }

    #[test]
    fn under_budget_is_untouched() {
        let h = vec![sys("s"), user("hi"), asst("yo")];
        let n = h.len();
        let r = trim_to_fit_with_crumb(h, 1_000_000, 5, 0, false, 0);
        assert!(!r.trimmed);
        assert_eq!(r.history.len(), n);
        assert_eq!(r.dropped_turns, 0);
    }

    #[test]
    fn zero_budget_is_untouched() {
        let h = vec![sys("s"), user("hi"), asst("yo")];
        let n = h.len();
        let r = trim_to_fit_with_crumb(h, 0, 5, 0, false, 0);
        assert!(!r.trimmed);
        assert_eq!(r.history.len(), n);
    }

    #[test]
    fn drops_oldest_whole_turns_keeps_system() {
        let big = "x".repeat(2000);
        let h = vec![
            sys("system"),
            user(&format!("turn1 {big}")),
            asst("a1"),
            user(&format!("turn2 {big}")),
            asst("a2"),
            user("turn3 short"),
            asst("a3"),
        ];
        let r = trim_to_fit_with_crumb(h, 200, 5, 0, false, 0);
        assert!(r.trimmed);
        assert_eq!(r.history[0].role, "system");
        assert!(r.dropped_turns >= 1);
        assert!(r.kept_turns >= 1);
        // most recent turn survived
        assert!(r.history.iter().any(|m| m.content.contains("turn3 short")));
    }

    #[test]
    fn token_accounting_is_populated_and_coherent() {
        let big = "x".repeat(2000);
        let h = vec![
            sys("system"),
            user(&format!("turn1 {big}")),
            asst("a1"),
            user(&format!("turn2 {big}")),
            asst("a2"),
            user("turn3 short"),
            asst("a3"),
        ];
        let r = trim_to_fit_with_crumb(h, 200, 5, 0, false, 0);
        assert!(r.trimmed);
        // the sick-log fields must reflect a real reduction
        assert!(r.tokens_before > r.tokens_after);
        assert!(r.tokens_before > 200, "before should exceed budget");
        assert!(
            r.tokens_before.saturating_sub(r.tokens_after) > 0,
            "reclaimed must be positive when trimmed"
        );
    }

    #[test]
    fn untouched_reports_equal_before_after() {
        let h = vec![sys("s"), user("hi"), asst("yo")];
        let r = trim_to_fit_with_crumb(h, 1_000_000, 5, 0, false, 0);
        assert!(!r.trimmed);
        assert_eq!(r.tokens_before, r.tokens_after);
    }

    #[test]
    fn never_splits_tool_pair() {
        let big = "y".repeat(2000);
        let h = vec![
            sys("system"),
            user(&format!("turn1 {big}")),
            asst("calling tool"),
            tool("tool_use_1 result"),
            user("[Tool results]\nmore"),
            asst("done1"),
            user("turn2 short"),
            asst("done2"),
        ];
        let r = trim_to_fit_with_crumb(h, 150, 5, 0, false, 0);
        assert!(r.trimmed);
        // a tool row must never appear without its preceding assistant turn-head
        let mut seen_user = false;
        for m in &r.history {
            if is_turn_boundary(m) {
                seen_user = true;
            }
            if m.role == "tool" {
                assert!(seen_user, "tool result kept without its turn head");
            }
        }
    }

    /// Known limit of prefix provenance: the trimmer identifies a prompt-mode
    /// tool-result row as a `user` row whose content starts with
    /// `[Tool results]`, so a genuine user message that happens to begin with
    /// that prefix is grouped with the preceding assistant turn instead of
    /// opening a turn of its own. Every trim path shares `is_turn_boundary`,
    /// so this pins the rule itself rather than one trim entry point.
    #[test]
    fn user_text_matching_tool_results_prefix_is_not_a_turn_boundary() {
        let history = vec![
            sys("system"),
            user("old request"),
            asst("old answer"),
            user("[Tool results]\nthis is literal user text"),
            asst("middle answer"),
            user("new request"),
            asst("new answer"),
        ];

        assert!(
            !is_turn_boundary(&history[3]),
            "a `[Tool results]`-prefixed row must not open a turn of its own"
        );
        assert_eq!(
            count_turns(&history),
            2,
            "the prefix-matching row groups with the preceding turn"
        );
    }

    #[test]
    fn keeps_last_turn_even_if_over_budget() {
        let huge = "z".repeat(10_000);
        let h = vec![
            sys("system"),
            user("old"),
            asst("a"),
            user(&format!("recent {huge}")),
            asst("a2"),
        ];
        let r = trim_to_fit_with_crumb(h, 50, 5, 0, false, 0);
        // last turn alone exceeds budget; option a keeps it rather than nuking.
        assert!(r.kept_turns >= 1);
        assert!(r.history.iter().any(|m| m.content.contains("recent")));
    }

    #[test]
    fn breadcrumb_is_user_role() {
        assert_eq!(breadcrumb().role, "user");
    }

    #[test]
    fn trimmed_history_has_no_orphan_tool_calls() {
        use crate::agent::history_pruner::remove_orphaned_tool_messages;
        let big = "q".repeat(3000);
        let asst_call = |id: &str| {
            asst(
                &serde_json::json!({
                    "content": "",
                    "tool_calls": [{"id": id, "name": "file_read", "arguments": "{}"}]
                })
                .to_string(),
            )
        };
        let tool_res =
            |id: &str| tool(&serde_json::json!({"tool_call_id": id, "content": "ok"}).to_string());
        let h = vec![
            sys("system"),
            user(&format!("turn1 {big}")),
            asst_call("call_1"),
            tool_res("call_1"),
            asst("summary1"),
            user("turn2"),
            asst_call("call_2"),
            tool_res("call_2"),
            asst("summary2"),
        ];
        let r = trim_to_fit_with_crumb(h, 200, 5, 0, false, 0);
        assert!(r.trimmed, "oversized history must trim");
        let mut kept = r.history.clone();
        let swept = remove_orphaned_tool_messages(&mut kept);
        assert_eq!(
            swept.removed, 0,
            "whole-turn trim must leave zero orphan tool messages; the orphan \
             sweep (the anti-400 net) should find nothing to remove"
        );
        assert_eq!(kept.len(), r.history.len(), "no messages removed by sweep");
    }

    #[test]
    fn preserves_kept_tool_call_id_envelope_when_trimming_whole_turns() {
        let old_big = "old ".repeat(2000);
        let envelope = serde_json::json!({
            "tool_call_id": "call_1",
            "content": "raw tool output",
        });
        let h = vec![
            sys("system"),
            user(&format!("old turn {old_big}")),
            asst("old answer"),
            user("recent"),
            asst("calling tool"),
            tool(&envelope.to_string()),
            asst("done"),
        ];

        let r = trim_to_fit_with_crumb(h, 200, 5, 0, false, 0);

        assert!(r.trimmed, "oversized history must drop an old whole turn");
        assert_eq!(r.dropped_turns, 1);
        let kept_tool = r
            .history
            .iter()
            .find(|msg| msg.role == "tool")
            .expect("recent tool result should be kept");
        let kept_envelope: serde_json::Value =
            serde_json::from_str(&kept_tool.content).expect("tool content remains JSON");
        assert_eq!(
            kept_envelope
                .get("tool_call_id")
                .and_then(serde_json::Value::as_str),
            Some("call_1"),
        );
        assert_eq!(
            kept_envelope
                .get("content")
                .and_then(serde_json::Value::as_str),
            Some("raw tool output"),
        );
    }

    #[test]
    fn breadcrumb_inserts_after_leading_system() {
        let big = "w".repeat(3000);
        let h = vec![
            sys("sysA"),
            sys("sysB"),
            user(&format!("old {big}")),
            asst("a"),
            user("recent"),
            asst("a2"),
        ];
        let r = trim_to_fit_with_crumb(h, 120, 5, 0, false, 0);
        assert!(r.trimmed);
        let mut trimmed = r.history;
        let system_count = trimmed.iter().take_while(|m| m.role == "system").count();
        trimmed.insert(system_count, breadcrumb());
        assert_eq!(trimmed[0].role, "system");
        assert_eq!(trimmed[system_count].role, "user");
        assert!(
            trimmed[..system_count].iter().all(|m| m.role == "system"),
            "breadcrumb must sit after every leading system message"
        );
    }

    #[test]
    fn second_budget_trim_excludes_explicit_leading_breadcrumb_from_turn_counts() {
        let old = "old ".repeat(2_000);
        let history = vec![
            sys("system"),
            breadcrumb(),
            user(&old),
            asst("old answer"),
            user("new request"),
            asst("new answer"),
        ];

        let result = trim_to_fit_with_crumb(history, 200, 5, 0, true, 0);

        assert!(result.trimmed);
        assert_eq!(result.dropped_messages, 2);
        assert_eq!(result.dropped_turns, 1);
        assert_eq!(result.kept_turns, 1);
        assert!(result.history.iter().any(|m| m.content == "new request"));
    }

    #[test]
    fn insert_breadcrumb_deduped_does_not_stack() {
        let mut h = vec![sys("system"), user("turn1"), asst("a1")];
        let mut crumb_present = insert_breadcrumb_deduped(&mut h, false);
        let after_first = h.len();
        crumb_present = insert_breadcrumb_deduped(&mut h, crumb_present);
        assert_eq!(
            h.len(),
            after_first,
            "a second trim must not stack another breadcrumb behind the system block"
        );
        let crumbs = h
            .iter()
            .filter(|m| m.role == breadcrumb().role && m.content == breadcrumb().content)
            .count();
        assert_eq!(crumbs, 1);
        assert!(crumb_present);
        // A genuine first user turn equal to the breadcrumb string must not
        // be mistaken for an existing crumb: the OWNER record decides.
        let mut colliding = vec![sys("system"), user(&breadcrumb().content), asst("a1")];
        let inserted = insert_breadcrumb_deduped(&mut colliding, false);
        assert!(
            inserted,
            "the owner record says no crumb exists, so a fresh one is inserted"
        );
        let crumbs = colliding
            .iter()
            .filter(|m| m.role == breadcrumb().role && m.content == breadcrumb().content)
            .count();
        assert_eq!(
            crumbs, 2,
            "the real user turn stays untouched and the synthetic crumb is added"
        );
    }

    #[test]
    fn repeated_interactive_recovery_keeps_one_breadcrumb_and_real_turn_counts() {
        // Mirrors the interactive overflow-recovery sequence in
        // `agent::loop_`: on each provider context-overflow error it must
        // call the crumb-aware trim with the owner's current flag, then
        // insert the breadcrumb only if it isn't already present. A
        // crumb-blind call (the pre-fix bug) would treat an existing
        // synthetic breadcrumb as the oldest real user turn and drop it as
        // though real history had been removed.
        let big = "x".repeat(400);
        let mut history = vec![sys("system")];
        for i in 0..6 {
            history.push(user(&format!("turn {i} {big}")));
            history.push(asst(&format!("reply {i} {big}")));
        }
        let mut crumb_present = false;

        // First overflow: trims some real turns and inserts the crumb.
        let budget_after_first_trim = estimate_history_tokens(&history) / 2;
        let result = trim_to_fit_with_crumb(
            std::mem::take(&mut history),
            5,
            budget_after_first_trim,
            0,
            crumb_present,
            0,
        );
        assert!(result.trimmed, "fixture must overflow the first budget");
        history = result.history;
        crumb_present = insert_breadcrumb_deduped(&mut history, crumb_present);
        assert!(crumb_present);
        let real_turns_after_first = history.iter().filter(|m| is_turn_boundary(m)).count() - /* crumb counts as a user turn boundary */ 1;

        // Second overflow on the already-recovered history: the crumb must
        // not be miscounted as a droppable real turn, and inserting again
        // must not stack a second marker.
        let budget_after_second_trim = estimate_history_tokens(&history) / 2;
        let result = trim_to_fit_with_crumb(
            std::mem::take(&mut history),
            5,
            budget_after_second_trim,
            0,
            crumb_present,
            0,
        );
        history = result.history;
        crumb_present = insert_breadcrumb_deduped(&mut history, crumb_present);
        assert!(crumb_present);

        let crumbs = history
            .iter()
            .filter(|m| m.role == breadcrumb().role && m.content == breadcrumb().content)
            .count();
        assert_eq!(
            crumbs, 1,
            "repeated recovery must never stack a second synthetic breadcrumb"
        );
        assert!(
            result.kept_turns <= real_turns_after_first,
            "the second recovery must not report more kept real turns than existed \
             before it (kept_turns {}, real turns before {real_turns_after_first})",
            result.kept_turns
        );
    }

    #[test]
    fn insert_breadcrumb_deduped_sits_after_leading_system() {
        let mut h = vec![sys("s1"), sys("s2"), user("turn1"), asst("a1")];
        let has_breadcrumb = insert_breadcrumb_deduped(&mut h, false);
        assert_eq!(h[0].role, "system");
        assert_eq!(h[1].role, "system");
        assert_eq!(h[2].role, breadcrumb().role);
        assert_eq!(h[2].content, breadcrumb().content);
        assert!(has_breadcrumb);
    }

    #[test]
    fn five_image_tool_results_in_one_round_are_budgeted_as_images() {
        use crate::agent::history::IMAGE_TOKEN_ESTIMATE;

        let assistant_tool_calls = serde_json::json!({
            "content": "",
            "tool_calls": (0..5)
                .map(|index| {
                    serde_json::json!({
                        "id": format!("call_{index}"),
                        "name": "image_info",
                        "arguments": "{}",
                    })
                })
                .collect::<Vec<_>>(),
        })
        .to_string();

        let image_history = |tool_contents: Vec<String>| {
            vec![
                sys("system"),
                user(&format!("old turn {}", "x".repeat(8_000))),
                asst("old answer"),
                user("new turn"),
                asst(&assistant_tool_calls),
            ]
            .into_iter()
            .chain(tool_contents.into_iter().map(|content| tool(&content)))
            .collect::<Vec<ChatMessage>>()
        };

        // Path targets: five images coming back in one native-tool round as
        // declared carriers, the shape the runtime writes.
        let history = image_history(
            (0..5)
                .map(|index| image_tool_carrier(&format!("/tmp/slide-{index}.png")))
                .collect(),
        );
        assert!(
            estimate_history_tokens(&history) >= 5 * IMAGE_TOKEN_ESTIMATE,
            "five image tool results must be budgeted as five images"
        );

        let result = trim_to_fit(history, 5, 5 * IMAGE_TOKEN_ESTIMATE + 1_000, 0);
        assert!(result.trimmed, "the old text turn must be dropped to fit");
        assert_eq!(result.dropped_turns, 1);
        assert!(
            !result
                .history
                .iter()
                .any(|m| m.content.contains("old turn")),
            "the old turn should be dropped"
        );
        assert!(
            result
                .history
                .iter()
                .any(|m| m.content.contains("new turn")),
            "the newest turn head must survive"
        );
        assert_eq!(
            result.history.iter().filter(|m| m.role == "tool").count(),
            5,
            "the newest round must keep all five image results whole"
        );

        // The same round as ~600 KB data-URI attachments: per-image pricing
        // keeps the history under a 20k budget, where per-byte pricing would
        // see ~150k tokens per result and throw the old turn away.
        let history = image_history(
            (0..5)
                .map(|_| {
                    image_tool_carrier(&format!("data:image/png;base64,{}", "A".repeat(600_000)))
                })
                .collect(),
        );
        let before = history.len();
        let result = trim_to_fit(history, 5, 20_000, 0);
        assert!(
            !result.trimmed,
            "data-URI markers must price like the path form, not like bytes/4"
        );
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.history.len(), before);
        assert!(
            result
                .history
                .iter()
                .any(|m| m.content.contains("old turn")),
            "nothing should be dropped when the estimate fits the budget"
        );
    }

    // Legacy path markers are text under the attachment-identity contract,
    // so a stale legacy carrier is delivered and priced as its bytes: the
    // marker syntax stays in the body and nothing is stripped. Thirty short
    // markers fit the 32k budget by bytes, so a tool round that only ever
    // quoted markers cannot evict a turn that fits.
    #[test]
    fn stale_tool_images_do_not_force_a_trim() {
        let markers: Vec<String> = (0..30)
            .map(|index| format!("[IMAGE:/tmp/stale-{index}.png]"))
            .collect();
        // The latest message is a genuine user turn, so the whole tool run is
        // stale: replay delivers it verbatim, and its price is its bytes.
        let history = vec![
            sys("s"),
            user("u"),
            asst("a"),
            tool(&markers.join("\n")),
            user("v"),
        ];

        assert!(
            settled_price(&history, estimate_history_tokens) <= 32_000,
            "stale tool images are text, not per-image charges, and must not price over the budget"
        );

        // A caller that decided to trim anyway gets the strip of the older
        // turn's tool round and nothing more: no turn is dropped.
        let result = trim_to_fit(history, 5, 32_000, 0);
        assert_eq!(result.dropped_turns, 0);
        assert_eq!(result.kept_turns, 2);
    }

    #[test]
    fn trim_planner_uses_owner_crumb_record_not_text_inference() {
        // The history's first non-system turn IS the exact localized
        // breadcrumb text — but the owner record says it is a REAL user turn.
        // Whole-turn selection must treat it as a turn boundary, never skip
        // it as synthetic, regardless of the active locale's wording.
        let mut h = vec![
            sys("system"),
            user(&breadcrumb().content),
            asst("answer to what looks like a crumb"),
            user("newest request"),
            asst("newest answer"),
        ];
        let step = plan_next_chat_trim_step(&h, 1, false).expect("two turns over keep 1");
        assert_eq!(
            step.removed,
            vec![1, 2],
            "the colliding first turn drops as a whole turn"
        );
        apply_trim_step(&mut h, &step);
        assert!(
            matches!(
                h.get(1),
                Some(m) if m.role == "user" && m.content == "newest request"
            ),
            "the colliding turn is dropped whole and the newest turn survives"
        );
        // With the owner record saying a crumb IS present, selection starts
        // after it even when the crumb slot holds ordinary text.
        let mut with_marker = vec![
            sys("system"),
            user("[synthetic] earlier history was trimmed"),
            user("old request"),
            asst("old answer"),
            user("newest request"),
            asst("newest answer"),
        ];
        let step = plan_next_chat_trim_step(&with_marker, 1, true).expect("two real turns");
        assert_eq!(
            step.removed,
            vec![2, 3],
            "drop starts after the owner-recorded synthetic crumb"
        );
        apply_trim_step(&mut with_marker, &step);
        assert!(matches!(
            with_marker.get(1),
            Some(m) if m.role == "user" && m.content.contains("synthetic")
        ));
        assert!(matches!(
            with_marker.get(2),
            Some(m) if m.role == "user" && m.content == "newest request"
        ));
    }

    // ── Tool-round-first trim ─────────────────────────────────────────

    fn native_call(id: &str) -> ChatMessage {
        asst(
            &serde_json::json!({
                "content": null,
                "tool_calls": [{"id": id, "name": "shell", "arguments": "{}"}]
            })
            .to_string(),
        )
    }

    fn native_result(id: &str) -> ChatMessage {
        tool(&serde_json::json!({"tool_call_id": id, "content": "x".repeat(4000)}).to_string())
    }

    /// `[user tN, tool call, tool result, final answer]`.
    fn tool_round_turn(n: usize) -> Vec<ChatMessage> {
        let id = format!("c{n}");
        vec![
            user(&format!("t{n}")),
            native_call(&id),
            native_result(&id),
            asst(&format!("final{n}")),
        ]
    }

    fn rows(history: &[ChatMessage]) -> Vec<(String, String)> {
        history
            .iter()
            .map(|m| (m.role.clone(), m.content.clone()))
            .collect()
    }

    fn chat_price(history: &[ChatMessage]) -> usize {
        settled_price(history, estimate_history_tokens)
    }

    #[test]
    fn strips_older_tool_rounds_before_dropping_turns() {
        let mut h = vec![sys("system")];
        h.extend(tool_round_turn(1));
        h.push(user("t2"));
        let expected = vec![sys("system"), user("t1"), asst("final1"), user("t2")];
        let budget = chat_price(&expected) + 10;
        assert!(chat_price(&h) > budget, "fixture must start over budget");

        let r = trim_to_fit_with_crumb(h, 5, budget, 0, false, 0);

        assert!(r.trimmed);
        assert_eq!(rows(&r.history), rows(&expected));
        assert_eq!(r.dropped_turns, 0);
        assert_eq!(r.dropped_messages, 2);
        assert_eq!(r.kept_turns, 2);
        assert!(
            !r.below_preferred_keep,
            "a strip-only trim drops no turn, so it never warns below preferred"
        );
    }

    /// The strip takes the tool rounds of every older turn in one step,
    /// even where the oldest turn's alone would have fit the budget: a strip
    /// that stopped at the line would be crossed again by the next turn.
    #[test]
    fn strips_every_older_turn_at_once() {
        let mut h = vec![sys("system")];
        h.extend(tool_round_turn(1));
        h.extend(tool_round_turn(2));
        h.push(user("t3"));
        let mut t1_stripped = vec![sys("system"), user("t1"), asst("final1")];
        t1_stripped.extend(tool_round_turn(2));
        t1_stripped.push(user("t3"));
        let budget = chat_price(&t1_stripped) + 10;
        let all_stripped = vec![
            sys("system"),
            user("t1"),
            asst("final1"),
            user("t2"),
            asst("final2"),
            user("t3"),
        ];

        let r = trim_to_fit_with_crumb(h, 5, budget, 0, false, 0);

        assert_eq!(rows(&r.history), rows(&all_stripped));
        assert_eq!(r.dropped_messages, 4);
        assert_eq!(r.dropped_turns, 0);
        assert_eq!(r.kept_turns, 3);
    }

    /// The point of the order: a conversation longer than `keep_recent_turns`
    /// keeps every turn when removing its tool output is enough.
    #[test]
    fn a_strip_that_fits_keeps_more_turns_than_the_preferred_keep() {
        let mut h = vec![sys("system")];
        for turn in 1..=8 {
            h.extend(tool_round_turn(turn));
        }
        h.push(user("t9"));
        let stripped: Vec<ChatMessage> = std::iter::once(sys("system"))
            .chain(
                (1..=8).flat_map(|turn| [user(&format!("t{turn}")), asst(&format!("final{turn}"))]),
            )
            .chain(std::iter::once(user("t9")))
            .collect();
        let budget = chat_price(&stripped) + 10;

        let r = trim_to_fit_with_crumb(h, 3, budget, 0, false, 0);

        assert_eq!(rows(&r.history), rows(&stripped));
        assert_eq!(r.dropped_turns, 0);
        assert_eq!(r.kept_turns, 9);
        assert!(!r.below_preferred_keep);
    }

    /// When the strip is not enough, the keep-N cut follows, then the
    /// one-turn drops, down to the newest turn.
    #[test]
    fn the_keep_cut_follows_a_strip_that_does_not_fit() {
        let mut h = vec![sys("system")];
        for turn in 1..=8 {
            h.extend(tool_round_turn(turn));
        }
        h.push(user("t9"));
        let kept_three = vec![
            sys("system"),
            user("t7"),
            asst("final7"),
            user("t8"),
            asst("final8"),
            user("t9"),
        ];

        let r = trim_to_fit_with_crumb(h.clone(), 3, chat_price(&kept_three) + 10, 0, false, 0);
        assert_eq!(rows(&r.history), rows(&kept_three));
        assert_eq!(r.dropped_turns, 6);

        let floor = vec![sys("system"), user("t9")];
        let r = trim_to_fit_with_crumb(h, 3, chat_price(&floor) + 1, 0, false, 0);
        assert_eq!(rows(&r.history), rows(&floor));
        assert_eq!(r.kept_turns, 1);
    }

    /// A conversation with no tool rounds trims as before: the keep-N cut is
    /// the first step and applies as soon as the caller decided to trim.
    #[test]
    fn with_nothing_to_strip_the_keep_cut_comes_first() {
        let mut h = vec![sys("system")];
        for turn in 1..=8 {
            h.push(user(&format!("t{turn}")));
            h.push(asst(&format!("final{turn}")));
        }
        let r = trim_to_fit_with_crumb(h, 3, usize::MAX, 0, false, 0);
        assert_eq!(r.dropped_turns, 5);
        assert_eq!(r.kept_turns, 3);
    }

    #[test]
    fn breadcrumbs_written_before_the_strip_came_first_are_still_recognized() {
        for legacy in LEGACY_BREADCRUMB_TEXTS {
            assert!(is_trim_breadcrumb(legacy), "{legacy}");
        }
        assert!(is_trim_breadcrumb(&breadcrumb_for(false).content));
        assert!(is_trim_breadcrumb(&breadcrumb_for(true).content));
        assert!(is_trim_breadcrumb(&breadcrumb_text(false, false)));
        assert!(is_trim_breadcrumb(&breadcrumb_text(true, false)));
    }

    /// The breadcrumb says what the trim did: a trim that removed tool
    /// rounds only says no turn was omitted, and is replaced by the other
    /// wording once a turn is.
    #[test]
    fn the_breadcrumb_says_whether_a_turn_was_omitted() {
        let mut h = vec![sys("system"), user("t1"), asst("a1"), user("t2")];
        assert!(place_breadcrumb(&mut h, false, false));
        assert!(
            h[1].content.contains("No turn was omitted"),
            "{}",
            h[1].content
        );
        assert!(h[1].content.contains("run it"));

        // Another strip-only trim leaves it; a trim that drops a turn
        // replaces it, in place.
        place_breadcrumb(&mut h, true, false);
        assert!(h[1].content.contains("No turn was omitted"));
        place_breadcrumb(&mut h, true, true);
        assert_eq!(h.len(), 5);
        assert!(
            h[1].content.contains("earlier turns were omitted"),
            "{}",
            h[1].content
        );
        assert!(!h[1].content.contains("No turn was omitted"));

        // Never back: the turns stay omitted.
        place_breadcrumb(&mut h, true, false);
        assert!(h[1].content.contains("earlier turns were omitted"));

        let mut c = vec![
            ConversationMessage::Chat(sys("system")),
            ConversationMessage::Chat(user("t1")),
        ];
        place_conversation_breadcrumb(&mut c, false);
        place_conversation_breadcrumb(&mut c, true);
        assert_eq!(c.len(), 3);
        assert!(
            matches!(&c[1], ConversationMessage::Chat(m) if m.content.contains("earlier turns were omitted"))
        );
    }

    #[test]
    fn drops_whole_turns_after_tool_rounds_exhausted() {
        let mut h = vec![sys("system")];
        h.extend(tool_round_turn(1));
        h.extend(tool_round_turn(2));
        h.push(user("t3"));
        let floor = vec![sys("system"), user("t3")];
        let budget = chat_price(&floor) + 10;

        let r = trim_to_fit_with_crumb(h, 5, budget, 0, false, 0);

        assert_eq!(rows(&r.history), rows(&floor));
        assert_eq!(r.dropped_turns, 2);
        assert_eq!(r.kept_turns, 1);
    }

    #[test]
    fn never_strips_newest_turn() {
        let mut h = vec![sys("system")];
        h.extend(tool_round_turn(1));
        let before = rows(&h);

        let r = trim_to_fit_with_crumb(h, 5, 10, 0, false, 0);

        assert!(!r.trimmed);
        assert_eq!(rows(&r.history), before);
    }

    #[test]
    fn prompt_mode_turn_is_not_stripped() {
        let h = vec![
            sys("system"),
            user("t1"),
            asst("calling"),
            user(&format!("[Tool results]\n{}", "x".repeat(4000))),
            asst("final1"),
            user("t2"),
        ];
        let step = plan_next_chat_trim_step(&h, 5, false).expect("two turns");
        assert_eq!(step.kind, TrimStepKind::DropOldestTurn);

        let floor = vec![sys("system"), user("t2")];
        let r = trim_to_fit_with_crumb(h, 5, chat_price(&floor) + 10, 0, false, 0);
        assert_eq!(rows(&r.history), rows(&floor));
        assert_eq!(r.dropped_turns, 1);
    }

    /// A turn stopped at the round cap ends on a runtime-written
    /// `[Tool results]` carrier (the summary prompt). Its native tool rows
    /// are stripped like any other turn's and the carrier stays: such a turn
    /// used to count as prompt-mode, so a conversation of capped turns lost
    /// whole turns while their tool output was still there to remove.
    #[test]
    fn a_turn_stopped_at_the_round_cap_gives_up_its_tool_rows() {
        let summary_prompt =
            user("[Tool results]\n[Tool attachments: 0]\nThe tool rounds of this turn are used up");
        let h = vec![
            sys("system"),
            user("t1"),
            native_call("c1"),
            native_result("c1"),
            summary_prompt.clone(),
            asst("summary1"),
            user("t2"),
        ];
        let step = plan_next_chat_trim_step(&h, 5, false).expect("a strip");
        assert_eq!(step.kind, TrimStepKind::StripToolRounds);
        assert_eq!(step.removed, vec![2, 3]);

        let kept = vec![
            sys("system"),
            user("t1"),
            summary_prompt,
            asst("summary1"),
            user("t2"),
        ];
        let r = trim_to_fit_with_crumb(h, 5, chat_price(&kept) + 200, 0, false, 0);
        assert_eq!(r.dropped_turns, 0);
        let without_crumb: Vec<_> = rows(&r.history)
            .into_iter()
            .filter(|(_, content)| !is_trim_breadcrumb(content))
            .collect();
        assert_eq!(without_crumb, rows(&kept));
    }

    #[test]
    fn conversation_strip_keeps_chat_row_count() {
        let mut history = vec![conversation_system("system"), conversation_user("t1")];
        push_tool_exchange(&mut history, 1);
        history.push(conversation_assistant("final1"));
        history.push(conversation_user("t2"));
        let chat_rows_before = zeroclaw_api::model_provider::durable_chat_messages(&history).len();
        let expected = vec![
            conversation_system("system"),
            conversation_user("t1"),
            conversation_assistant("final1"),
            conversation_user("t2"),
        ];
        let budget = settled_price(&expected, estimate_conversation_tokens);

        let r = trim_conversation_to_fit_with_crumb(
            history,
            5,
            budget,
            0,
            estimate_conversation_tokens,
            false,
        );

        assert!(r.trimmed);
        assert_eq!(r.dropped_turns, 0);
        assert_eq!(r.dropped_messages, 2);
        assert!(!r.history.iter().any(|m| matches!(
            m,
            ConversationMessage::AssistantToolCalls { .. } | ConversationMessage::ToolResults(_)
        )));
        assert_eq!(
            zeroclaw_api::model_provider::durable_chat_messages(&r.history).len(),
            chat_rows_before
        );
    }

    #[test]
    fn min_steps_forces_one_strip_under_budget() {
        let mut h = vec![sys("system")];
        h.extend(tool_round_turn(1));
        h.push(user("t2"));

        let r = trim_to_fit_with_crumb(h, 5, usize::MAX, 0, false, 1);

        assert_eq!(
            rows(&r.history),
            rows(&[sys("system"), user("t1"), asst("final1"), user("t2")])
        );
        assert_eq!(r.dropped_messages, 2);
        assert_eq!(r.dropped_turns, 0);
    }
    // ── §2 post-merge invariants ──────────────────────────────────────

    fn multi_turn_history(turns: usize, body: &str) -> Vec<ChatMessage> {
        let mut h = vec![sys("system")];
        for i in 0..turns {
            h.push(user(&format!("t{i} {body}")));
            h.push(asst(&format!("a{i} {body}")));
        }
        h
    }

    /// §2: the keep-N cascade prefers `keep_recent_turns` newest whole turns
    /// and never splits a turn.
    #[test]
    fn the_cascade_keeps_exactly_the_preferred_whole_turns() {
        let h = multi_turn_history(5, "body");
        let r = trim_to_fit(h, 2, usize::MAX, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 2);
        assert!(!r.exceeds_budget);
        assert!(!r.below_preferred_keep);
        // The two newest turns survive, whole.
        assert!(r.history.iter().any(|m| m.content.contains("t4")));
        assert!(r.history.iter().any(|m| m.content.contains("t3")));
        assert!(!r.history.iter().any(|m| m.content.contains("t2")));
    }

    /// §2: the cascade bottoms out at one turn and reports the unsatisfiable
    /// floor instead of silently claiming the history fits.
    #[test]
    fn the_cascade_floors_at_one_turn_and_reports_exceeds_budget() {
        let h = multi_turn_history(4, &"x".repeat(2_000));
        let r = trim_to_fit(h, 5, 10, 10);
        assert_eq!(r.kept_turns, 1);
        assert!(r.exceeds_budget, "a floor that cannot fit must be reported");
        // The newest turn is never dropped.
        assert!(r.history.iter().any(|m| m.content.contains("t3")));
        assert!(!r.history.iter().any(|m| m.content.contains("t0")));
    }

    /// §"How a trim works": stage 2 must **warn** when the chosen keep is below
    /// preferred. `below_preferred_keep` is asserted at struct level elsewhere;
    /// this pins that the warning actually reaches the log, carrying the numbers
    /// an operator needs to decide whether to raise the window or shrink the
    /// tool surface.
    #[tokio::test]
    async fn a_cascade_below_the_preferred_keep_emits_the_warning() {
        // Five turns of ~1k tokens each. A 2.5k trim budget fits two turns but
        // not the preferred five, so the cascade lands below preferred and
        // still fits — the one combination that warns.
        let history = multi_turn_history(5, &"x".repeat(2_000));
        let preferred = 5;
        let budget = 2_500;
        let result = trim_to_fit(history, preferred, budget, 0);
        assert!(result.trimmed);
        assert!(
            !result.exceeds_budget,
            "a retention that fits must not be reported as a floor"
        );
        assert_eq!(result.kept_turns, 2, "the cascade keeps the largest fit");
        assert!(
            result.below_preferred_keep,
            "kept_turns < preferred is exactly the warn condition"
        );

        // `record!` goes through `tracing`, so the event only reaches the
        // broadcast hook once a subscriber forwards it. Without this the test
        // observes nothing and times out — it passed only when another test in
        // the binary happened to install the subscriber first, which is the
        // same order dependence every other log-asserting runtime test avoids
        // by installing it explicitly.
        zeroclaw_log::try_install_capture_subscriber();
        // The hook is process-wide: a parallel test that calls
        // `subscribe_or_install` replaces the sender and closes this receiver.
        // Re-subscribe and re-emit rather than fail — the warning is idempotent
        // and what is pinned here is its shape, not its delivery count.
        let mut rx = zeroclaw_log::subscribe_or_install();
        while rx.try_recv().is_ok() {}
        warn_if_below_preferred_keep(preferred, budget, &result);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let record = loop {
            if std::time::Instant::now() >= deadline {
                panic!("did not observe the context_trim_below_preferred_keep record in time");
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let step = remaining.min(std::time::Duration::from_millis(50));
            match tokio::time::timeout(step, rx.recv()).await {
                Ok(Ok(value))
                    if value
                        .get("attributes")
                        .and_then(|a| a.get("error_key"))
                        .and_then(|v| v.as_str())
                        == Some("context_trim_below_preferred_keep") =>
                {
                    break value;
                }
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                    rx = zeroclaw_log::subscribe_or_install();
                    while rx.try_recv().is_ok() {}
                    warn_if_below_preferred_keep(preferred, budget, &result);
                }
                Err(_elapsed) => {
                    // The record may have gone to a hook we were not on yet.
                    warn_if_below_preferred_keep(preferred, budget, &result);
                }
            }
        };

        let attrs = record.get("attributes").expect("record carries attributes");
        assert_eq!(
            attrs.get("preferred_keep").and_then(|v| v.as_u64()),
            Some(preferred as u64),
            "the warning must name the preference that could not be honoured"
        );
        assert_eq!(
            attrs.get("kept_turns").and_then(|v| v.as_u64()),
            Some(result.kept_turns as u64)
        );
        assert_eq!(
            attrs.get("trim_budget").and_then(|v| v.as_u64()),
            Some(budget as u64)
        );
    }

    /// §2: `ContextCalibration` anchors the size on the provider's reported
    /// count and prices only the not-yet-billed tail.
    /// §2: the retention path drops whole turns only — no model-written
    /// summary is ever inserted.
    #[test]
    fn the_retention_path_keeps_whole_turns_and_no_summary() {
        let h = multi_turn_history(4, "body");
        let r = trim_to_fit(h, 2, usize::MAX, 0);
        let mut seen_user = false;
        for m in &r.history {
            if m.role == "user" {
                seen_user = true;
            }
            if m.role == "assistant" {
                assert!(seen_user, "an assistant row must follow its turn head");
            }
        }
        // No synthesized summary text: every retained row is one the caller
        // supplied.
        let supplied: Vec<String> = (0..4)
            .flat_map(|i| [format!("t{i} body"), format!("a{i} body")])
            .collect();
        for m in &r.history {
            assert!(
                supplied.contains(&m.content) || m.role == "system",
                "unexpected content in the retained set: {:?}",
                m.content
            );
        }
    }

    #[test]
    fn a_breadcrumb_is_machinery_and_still_a_turn_boundary() {
        // The two predicates answer different questions: this one is about
        // display, `is_turn_boundary` about where a turn starts.
        let crumb = breadcrumb();
        assert!(is_synthetic_user_message(&crumb));
        assert!(is_turn_boundary(&crumb));
        // A tool round is machinery and explicitly *not* a boundary.
        let round = user("[Tool results]\nresult");
        assert!(is_synthetic_user_message(&round));
        assert!(!is_turn_boundary(&round));
    }

    #[test]
    fn budget_cascade_drops_below_preferred_until_fit() {
        let big = "x".repeat(800);
        let h = multi_turn_history(6, &big);
        // Prefer 5; force a budget that only ~2 newest turns can satisfy.
        let keep2 = trim_to_fit(h.clone(), 2, 0, 0);
        let fit = keep2.tokens_after;
        let r = trim_to_fit(h, 5, fit, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 2);
        assert!(r.below_preferred_keep);
        assert!(!r.exceeds_budget);
        assert!(r.tokens_after <= fit);
    }

    #[test]
    fn budget_cascade_never_goes_below_one_turn() {
        let huge = "z".repeat(20_000);
        let h = multi_turn_history(4, &huge);
        let r = trim_to_fit(h, 5, 10, 10);
        assert_eq!(r.kept_turns, 1);
        assert!(r.exceeds_budget);
        assert!(r.history.iter().any(|m| m.content.contains("t3")));
        assert!(!r.history.iter().any(|m| m.content.contains("t0")));
    }

    #[test]
    fn budget_cascade_oversized_single_turn_exceeds() {
        let huge = "z".repeat(20_000);
        let h = vec![sys("s"), user(&format!("only {huge}")), asst("a")];
        let r = trim_to_fit(h, 5, 50, 50);
        assert!(!r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert!(r.exceeds_budget);
    }

    #[test]
    fn budget_cascade_stops_at_preferred_when_under_budget() {
        let h = multi_turn_history(8, "short");
        let after_keep5 = trim_to_fit(h.clone(), 5, 0, 0);
        assert!(after_keep5.trimmed);
        let fit = after_keep5.tokens_after;
        let r = trim_to_fit(h, 5, fit, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 5);
        assert!(!r.exceeds_budget);
        assert!(r.tokens_after <= fit);
    }

    #[test]
    fn calibration_anchors_on_reported_and_prices_the_unbilled_tail() {
        // Provider saw a 1_000-token prompt for a 2-message history.
        let mut hist = vec![sys("base"), user("first")];
        let mut cal = ContextCalibration::new();
        cal.observe_reported(1_000, &hist, "test-provider", "test-model", 0);
        // No growth yet: exactly the authoritative anchor.
        assert_eq!(cal.current(&hist), 1_000);
        // The assistant reply + tool result are unbilled: priced locally and
        // added on top of the anchor, never re-estimating the anchored prefix.
        hist.push(asst("reply body"));
        hist.push(tool("tool output"));
        // The unbilled tail is priced with the public history estimate over
        // just the two new messages, so the expectation matches what
        // `ContextCalibration::current` actually sums.
        let expected = 1_000 + estimate_history_tokens(&[asst("reply body"), tool("tool output")]);
        assert_eq!(cal.current(&hist), expected);
    }

    #[test]
    fn calibration_ignores_the_anchored_prefix_in_the_estimate() {
        // A large anchored prompt dwarfs the local estimate of the same bytes;
        // `current` must trust the anchor, not re-estimate the prefix.
        let big = "x".repeat(400_000); // ~100k tokens by the /4 heuristic
        let mut hist = vec![sys("base"), user(&big)];
        let mut cal = ContextCalibration::new();
        cal.observe_reported(1_000, &hist, "test-provider", "test-model", 0); // provider says the prompt is tiny
        hist.push(asst("ok"));
        let current = cal.current(&hist);
        assert!(
            current < estimate_history_tokens(&hist) / 2,
            "anchored current ({current}) must be far below the naive whole-history estimate ({})",
            estimate_history_tokens(&hist)
        );
    }

    #[test]
    fn calibration_without_anchor_falls_back_to_estimate() {
        let hist = vec![sys("base"), user("hello there"), asst("hi")];
        let cal = ContextCalibration::new();
        assert_eq!(cal.current(&hist), estimate_history_tokens(&hist));
    }

    #[test]
    fn dropped_messages_counts_all_dropped_body_rows() {
        // Dropped turn = user + assistant pair; dropping 2 turns removes 4
        // non-system rows before the kept boundary.
        let h = vec![
            sys("s"),
            user("t1"),
            asst("a1"),
            user("t2"),
            asst("a2"),
            user("t3"),
            asst("a3"),
        ];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.dropped_messages, 4);
    }

    #[test]
    fn exactly_at_keep_is_untouched() {
        // 2 turns, keep 2 → the body already fits, nothing to drop.
        let h = vec![sys("s"), user("t1"), asst("a1"), user("t2"), asst("a2")];
        let r = trim_to_fit(h, 2, 0, 0);
        assert!(!r.trimmed);
    }

    #[test]
    fn keeps_leading_system_after_trim() {
        let h = vec![sys("sysA"), user("t1"), asst("a1"), user("t2"), asst("a2")];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.history[0].role, "system");
        assert_eq!(r.history[0].content, "sysA");
        assert_eq!(first_kept_user_content(&r), "t2");
    }

    #[test]
    fn keeps_most_recent_keep_turns() {
        let h = vec![
            sys("s"),
            user("t1"),
            asst("a1"),
            user("t2"),
            asst("a2"),
            user("t3"),
            asst("a3"),
            user("t4"),
            asst("a4"),
        ];
        let r = trim_to_fit(h, 2, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.dropped_turns, 2);
        assert_eq!(r.kept_turns, 2);
        assert_eq!(first_kept_user_content(&r), "t3");
        assert!(r.history.iter().any(|m| m.content == "t4"));
        assert!(
            !r.history
                .iter()
                .any(|m| m.content == "t1" || m.content == "t2"),
            "dropped turns must be gone"
        );
    }

    #[test]
    fn oversized_retained_turn_is_still_kept_by_design() {
        // keep_recent_turns ignores the budget: one oversized newest turn is
        // retained even though it alone would exceed any provider window.
        let huge = "z".repeat(10_000);
        let h = vec![
            sys("system"),
            user("old"),
            asst("a"),
            user(&format!("recent {huge}")),
            asst("a2"),
        ];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(r.trimmed);
        assert!(r.kept_turns >= 1);
        assert!(r.history.iter().any(|m| m.content.contains("recent")));
    }

    #[test]
    fn reanchor_after_trim_never_double_counts() {
        let mut hist = vec![sys("base"), user("a"), asst("b"), user("c"), asst("d")];
        let mut cal = ContextCalibration::new();
        cal.observe_reported(5_000, &hist, "test-provider", "test-model", 0);
        hist.push(tool("tail"));
        // Trim drops older turns AND the anchor is refreshed to the post-trim
        // reported total with the current length — the sim of a re-anchor.
        hist = vec![sys("base"), user("c"), asst("d"), tool("tail")];
        cal.observe_reported(2_000, &hist, "test-provider", "test-model", 0);
        assert_eq!(cal.current(&hist), 2_000);
    }

    #[test]
    fn single_turn_never_trimmed() {
        let h = vec![sys("s"), user("only"), asst("a")];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(!r.trimmed);
    }

    #[test]
    fn tool_results_pseudo_user_is_not_a_turn_boundary() {
        // A "[Tool results]" user message is a continuation, not a new turn.
        // Real turns are [A, B]; keep 1 must drop A together with its
        // trailing "[Tool results]" tail, keeping only B.
        let h = vec![
            sys("s"),
            user("turnA"),
            asst("calling"),
            user("[Tool results]\nresult of A"),
            asst("doneA"),
            user("turnB"),
            asst("doneB"),
        ];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert_eq!(first_kept_user_content(&r), "turnB");
        assert!(
            !r.history
                .iter()
                .any(|m| m.content.starts_with("[Tool results]")),
            "the dropped turn's tool-results tail must go with it"
        );
    }

    #[test]
    fn trimmed_reports_token_reduction() {
        let big = "x".repeat(2000);
        let h = vec![
            sys("system"),
            user(&format!("t1 {big}")),
            asst("a1"),
            user(&format!("t2 {big}")),
            asst("a2"),
            user("t3 short"),
            asst("a3"),
        ];
        let r = trim_to_fit(h, 1, 0, 0);
        assert!(r.trimmed);
        assert!(r.tokens_before > r.tokens_after);
    }

    #[test]
    fn under_keep_is_untouched() {
        let h = vec![sys("s"), user("t1"), asst("a1"), user("t2"), asst("a2")];
        let n = h.len();
        let r = trim_to_fit(h, 5, 0, 0);
        assert!(!r.trimmed);
        assert_eq!(r.history.len(), n);
        assert_eq!(r.dropped_turns, 0);
    }

    #[test]
    fn zero_keep_normalises_to_one_and_keeps_last_turn() {
        let h = vec![
            sys("s"),
            user("t1"),
            asst("a1"),
            user("t2"),
            asst("a2"),
            user("t3"),
            asst("a3"),
        ];
        let r = trim_to_fit(h, 0, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert_eq!(r.dropped_turns, 2);
        assert_eq!(first_kept_user_content(&r), "t3");
    }

    #[test]
    fn conversation_trim_keeps_tool_structured_turn_intact() {
        let history = vec![
            conversation_system("s"),
            conversation_user("old"),
            conversation_assistant("a1"),
            conversation_user("recent"),
            ConversationMessage::AssistantToolCalls {
                text: Some("calling".into()),
                tool_calls: vec![ToolCall {
                    id: "1".into(),
                    name: "shell".into(),
                    arguments: "{}".into(),
                    extra_content: None,
                }],
                reasoning_content: None,
            },
            ConversationMessage::ToolResults(vec![ToolResultMessage {
                attachments: Vec::new(),
                tool_call_id: "1".into(),
                content: "ok".into(),
                tool_name: "shell".into(),
            }]),
            conversation_assistant("done"),
        ];
        let r = trim_conversation_to_fit(history, 1, 0, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert!(matches!(
            r.history
                .iter()
                .find(|m| matches!(m, ConversationMessage::AssistantToolCalls { .. })),
            Some(ConversationMessage::AssistantToolCalls { .. })
        ));
        assert!(matches!(
            r.history
                .iter()
                .find(|m| matches!(m, ConversationMessage::ToolResults(_))),
            Some(ConversationMessage::ToolResults(_))
        ));
        assert!(!r.history.iter().any(|m| matches!(
            m,
            ConversationMessage::Chat(c) if c.content == "old"
        )));
    }

    #[test]
    fn conversation_trim_under_keep_untouched() {
        let history = vec![
            conversation_system("s"),
            conversation_user("t1"),
            conversation_assistant("a1"),
            conversation_user("t2"),
            conversation_assistant("a2"),
        ];
        let n = history.len();
        let r = trim_conversation_to_fit(history, 5, 0, 0);
        assert!(!r.trimmed);
        assert_eq!(r.history.len(), n);
    }

    #[test]
    fn conversation_budget_cascade_matches_chat_semantics() {
        let big = "y".repeat(600);
        let history = vec![
            conversation_system("s"),
            conversation_user(&format!("t0 {big}")),
            conversation_assistant("a0"),
            conversation_user(&format!("t1 {big}")),
            conversation_assistant("a1"),
            conversation_user(&format!("t2 {big}")),
            conversation_assistant("a2"),
            conversation_user("t3 short"),
            conversation_assistant("a3"),
        ];
        let keep1 = trim_conversation_to_fit(history.clone(), 1, 0, 0);
        let fit = keep1.tokens_after;
        let r = trim_conversation_to_fit(history, 5, fit, 0);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert!(!r.exceeds_budget);
    }

    #[test]
    fn conversation_budget_settlement_drops_further_when_full_estimate_exceeds() {
        // Simulate a non-additive provider-view estimate: the full slice is
        // priced much higher than the sum of single-message probes, so the
        // native cascade would under-drop without the settlement loop.
        let body = "w".repeat(200);
        let history = vec![
            conversation_system("s"),
            conversation_user(&format!("t0 {body}")),
            conversation_assistant("a0"),
            conversation_user(&format!("t1 {body}")),
            conversation_assistant("a1"),
            conversation_user(&format!("t2 {body}")),
            conversation_assistant("a2"),
            conversation_user("t3 short"),
            conversation_assistant("a3"),
        ];
        let inflate = |hist: &[ConversationMessage]| {
            let native = estimate_conversation_tokens(hist);
            if hist.len() <= 2 {
                native
            } else {
                native.saturating_mul(8)
            }
        };
        let keep1 = trim_conversation_to_fit(history.clone(), 1, 0, 0);
        let budget = inflate(&keep1.history).saturating_add(10);
        let r = trim_conversation_to_fit_with(history, 5, budget, 0, inflate);
        assert!(r.trimmed);
        assert_eq!(r.kept_turns, 1);
        assert!(!r.exceeds_budget);
        assert!(r.tokens_after <= budget);
    }

    #[test]
    fn synthetic_covers_both_machinery_carriers() {
        assert!(is_synthetic_user_message(&user(
            "[Tool results]\nresult of A"
        )));
        // Leading whitespace is not what makes it machinery.
        assert!(is_synthetic_user_message(&user(
            "  [Tool results] trailing"
        )));
        assert!(is_synthetic_user_message(&breadcrumb()));
    }

    /// The keep-N *action* under an unbounded fit budget — never a trigger.
    ///
    /// `keep` is a retention preference. Called with `budget = usize::MAX`
    /// the fit check can never fail, so the action retains the newest `keep`
    /// whole turns and drops everything older. That is truncation, and it is
    /// all this function ever does: it is the action a trigger opens, never a
    /// trigger.
    ///
    /// No production trigger calls it this way. The trim budget decides *when*,
    /// and it is a token test, so a transcript under the budget is never
    /// handed here however many turns it holds. What is pinned below is only
    /// that repeated application is stable: the breadcrumb the first pass
    /// inserts is machinery, and if it counted as a turn each pass would drop
    /// one turn *more* than `keep` allows and the transcript would shrink turn
    /// by turn.
    #[test]
    fn the_keep_n_action_truncates_to_keep_and_holds_steady_across_passes() {
        let keep = 5;
        let mut history: Vec<ConversationMessage> = vec![conversation_system("s")];
        for i in 0..keep {
            history.push(conversation_user(&format!("turn {i}")));
            history.push(conversation_assistant(&format!("answer {i}")));
        }

        // A transcript of exactly `keep` turns is already the action's fixed
        // point: there is nothing older to drop.
        let at_capacity = trim_conversation_to_fit_with_crumb(
            history.clone(),
            keep,
            usize::MAX,
            0,
            estimate_conversation_tokens,
            false,
        );
        assert!(
            !at_capacity.trimmed,
            "at `keep` turns there is nothing to drop"
        );

        // One turn older than `keep` is, and the action drops it.
        history.push(conversation_user("turn 5"));
        history.push(conversation_assistant("answer 5"));
        let mut crumb_present = false;
        let first = trim_conversation_to_fit_with_crumb(
            history.clone(),
            keep,
            usize::MAX,
            0,
            estimate_conversation_tokens,
            crumb_present,
        );
        assert!(
            first.trimmed,
            "the action drops the turns older than `keep`"
        );
        assert_eq!(
            first.kept_turns, keep,
            "the action retains exactly `keep` turns"
        );

        // Replay the action's own output plus its breadcrumb, append a turn,
        // apply the action again: the retained count must not drift.
        let mut running = first.history.clone();
        insert_conversation_breadcrumb_deduped(&mut running);
        crumb_present = true;

        for turn in 6..12 {
            running.push(conversation_user(&format!("turn {turn}")));
            running.push(conversation_assistant(&format!("answer {turn}")));

            let pass = trim_conversation_to_fit_with_crumb(
                running.clone(),
                keep,
                usize::MAX,
                0,
                estimate_conversation_tokens,
                crumb_present,
            );
            assert!(pass.trimmed, "the action still truncates at pass {turn}");
            assert_eq!(
                pass.kept_turns, keep,
                "the retained count must not drift down (pass {turn})"
            );
            assert_eq!(
                pass.dropped_turns, 1,
                "one new turn in, exactly one old turn out (pass {turn})"
            );
            running = pass.history;
            // The breadcrumb is deduplicated, so it is never inserted twice.
            insert_conversation_breadcrumb_deduped(&mut running);
        }
    }

    /// The breadcrumb must not be counted as an operator turn. If it were,
    /// every pass would see `keep + 1` boundaries and drop an extra turn,
    /// shrinking the transcript one turn at a time.
    #[test]
    fn the_breadcrumb_does_not_consume_a_keep_slot() {
        let keep = 5;
        let mut history: Vec<ConversationMessage> = vec![conversation_system("s")];
        for i in 0..=keep {
            history.push(conversation_user(&format!("turn {i}")));
            history.push(conversation_assistant(&format!("answer {i}")));
        }
        let result = trim_conversation_to_fit_with_crumb(
            history.clone(),
            keep,
            usize::MAX,
            0,
            estimate_conversation_tokens,
            false,
        );
        let mut kept = result.history.clone();
        insert_conversation_breadcrumb_deduped(&mut kept);

        // Re-trimming the breadcrumbed transcript must see `keep` turns, not
        // `keep + 1`, so it must not trim at all.
        let again = trim_conversation_to_fit_with_crumb(
            kept.clone(),
            keep,
            usize::MAX,
            0,
            estimate_conversation_tokens,
            true,
        );
        assert!(
            !again.trimmed,
            "the breadcrumb is machinery: a transcript of `keep` turns plus a breadcrumb is not over the limit"
        );
    }

    #[test]
    fn synthetic_leaves_operator_turns_alone() {
        assert!(!is_synthetic_user_message(&user("read the build script")));
        assert!(!is_synthetic_user_message(&user("")));
        // Only the prefix makes a tool round machinery; quoting it mid-message
        // is still the operator talking.
        assert!(!is_synthetic_user_message(&user(
            "I said [Tool results] once"
        )));
        // A different role carrying the same text is not a user bubble.
        assert!(!is_synthetic_user_message(&asst(
            "[Tool results]\nresult of A"
        )));
        assert!(!is_synthetic_user_message(&sys("[Tool results]")));
    }

    #[test]
    fn recoverable_scope_selects_the_archive_breadcrumb() {
        let plain = crate::i18n::get_required_cli_string("history-trim-breadcrumb");
        let recoverable =
            crate::i18n::get_required_cli_string("history-trim-breadcrumb-recoverable");
        assert_ne!(plain, recoverable);
        assert_eq!(
            sync_scope_trim_archive_recoverable(true, || breadcrumb().content),
            recoverable
        );
        assert_eq!(breadcrumb().content, plain);
        assert!(is_synthetic_user_message(&user(&plain)));
        assert!(is_synthetic_user_message(&user(&recoverable)));
        assert!(is_trim_breadcrumb(&plain));
        assert!(is_trim_breadcrumb(&recoverable));
        assert!(!is_trim_breadcrumb("hello"));
    }

    #[test]
    fn conversation_dedup_keeps_an_existing_crumb_of_the_other_variant() {
        let plain = breadcrumb_for(false);
        let mut history = vec![
            ConversationMessage::Chat(sys("system")),
            ConversationMessage::Chat(plain.clone()),
            ConversationMessage::Chat(user("u")),
            ConversationMessage::Chat(asst("a")),
        ];
        sync_scope_trim_archive_recoverable(true, || {
            insert_conversation_breadcrumb_deduped(&mut history);
        });
        assert_eq!(history.len(), 4);
        assert!(matches!(
            &history[1],
            ConversationMessage::Chat(c) if c.content == plain.content
        ));
    }
}
