# Delegation and turn semantics

> **Status: specification.** This page records ZeroLite's agent turn and
> delegation behaviors. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as
> `delegation-turn #N` in merge reports.

## Decision record: why this shape

- **R1 — A caller must be able to see its delegates.** Nested background
  delegates stay visible to their caller, and foreground subagent tasks
  are inspectable. A delegation that disappears from the caller's view
  cannot be steered, cancelled, or accounted for.
- **R2 — Cancellation propagates to the whole subtree.** Cancelling a
  turn cancels its parallel and agentic delegate children with it. Orphan
  delegates that outlive their turn are a resource and correctness bug,
  not an acceptable leftover.
- **R3 — Settlement survives worker exit.** A delegate settlement is
  recovered after its worker exits instead of being lost with the worker.
  Turn accounting must not depend on the worker staying alive.
- **R4 — Peer turns are durable, not in-memory gossip.** Peer-agent inbox
  turns persist, with a bounded lifecycle, so a peer turn is not lost to a
  restart and cannot grow unbounded.
- **R5 — An empty final reply is not a finished turn.** A terminal
  response without tool calls whose text is empty, whitespace, think-only,
  or a lone `.` filler is rejected and never persisted. Provider retry
  policy runs first; once exhausted, the turn loop appends one
  continuation nudge per empty streak (at most 3 per turn), carried as a
  `[Tool results]` prompt carrier at the history tail so it stays runtime
  machinery and keeps the request prefix cache-stable. A second
  consecutive empty reply fails the turn with the explicit semantic-empty
  error. Observed cause: a local model that writes `.` beside every tool
  call ended turns silently whenever the tool call was missing.
  A *stream* that ends empty in the turn loop is not retried on the same
  provider entry before the nudge (R7): that retry is a non-streaming replay.
- **R6 — A message the runtime writes into a turn is never an operator
  turn.** Text the runtime appends in the `user` role mid-turn — the R5
  nudge, the max-iteration / execution-tree summary prompt, the
  `[Tool call parse error]` feedback, the repeated tool-failure correction
  (#11507) — rides a `[Tool results]` prompt
  carrier (`render_prompt_tool_carrier(text, &[])`): the gateway stores it
  as a `runtime` row the dashboard hides, and trim, vision routing and
  provider truncation do not count it as a turn boundary, so `kept_turns`
  matches the user bubbles the dashboard counts. A live SOP step context is
  the exception in shape, not in rule: it stays a plain `user` message and a
  turn boundary (a long SOP run trims on it) and is classified as machinery
  by its `[SOP: ` prefix. Observed cause: after a reload the summary prompt
  rendered as a user bubble and split one turn into a tool group and a
  detached answer.
- **R7 — A long, active generation is never cut by a total request
  timeout.** Every turn consumes the provider stream when the provider
  streams, whether or not it has a live sink (subagents, cron, peer and
  single-shot turns have none), and so does the max-iteration /
  execution-tree summary (`ModelQueryTransport::BufferedStream`, or
  `LiveStream` when the turn has a live sink, R8). A stream
  has only an idle timeout (`max(300 s, timeout_secs)`); non-streaming
  `chat` carries `timeout_secs` (default 120 s) as a total deadline and
  remains only the recovery path after a recoverable stream failure. The
  per-step `pacing.step_timeout_secs` bounds streamed steps too. Observed
  cause: a 45k-token prefill plus a few thousand reasoning tokens took
  longer than 120 s, so the summary and every `spawn_subagent` iteration
  failed three times on `timed out`.
  A stream that ends cleanly with reasoning only (no answer text, no tool
  call) is not a stream failure: in the turn loop the entry that streamed
  it is never replayed through `chat`
  (`StreamCallSpec::semantic_empty_returns_to_caller`,
  `reliable.rs::mark_stream_recovery_semantic_empty_without_replay`).
  Another candidate may still recover the call; with none it ends in the
  semantic-empty error and the R5 nudge asks again over a stream. The
  one-shot summary has no nudge behind it and keeps the single `chat`
  replay.
  Observed cause: a local model reasoned for 224 s and stopped without an
  answer; the invisible `chat` replay hit the 120 s deadline, the client's
  thinking box froze, and the turn failed as a provider timeout.
- **R8 — The iteration cap is a planned pause that ends in a progress
  report.** A low `max_tool_iterations` is a way of working: it spreads tool
  use over several turns, so more of it survives as chat messages. `/shake`
  and trim remove tool rounds and keep the closing message, so that message
  is what the next step works from. The prompt therefore says that the user
  decides what comes next, and asks for findings with their sources, open
  points and a proposed next step, within 1200 Chinese characters or about
  750 words (owner decision 2026-12-23); a request that can already be
  answered gets its answer. The length is asked for, not enforced with
  `max_tokens`, which would cut the text. The error exits keep "exceeded
  maximum tool iterations". With a live sink the report is shown while it is
  generated, through the loop's own text guards, and only the unsent rest
  and the stop notice follow. A cancel, a step timeout or a broken stream
  keeps the shown text with its marker. The price: once something was shown,
  a broken stream is not replayed through `chat`. Observed cause: a
  7,400-token summary took 143 s with nothing on screen.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | Delegates tracked per-worker; nested background delegates may be invisible to the caller | Nested background delegates remain visible to their caller; foreground subagent tasks inspectable in zerocode | R1 |
| 2 | Turn cancellation does not reliably reach parallel/agentic delegate children | Cancellation propagates to the whole delegate subtree with the turn | R2 |
| 3 | Delegate settlement tied to worker lifetime | Settlement recovered after worker exit | R3 |
| 4 | Peer inbox turns transient or unbounded | Peer-agent inbox turns persisted with a bounded lifecycle | R4 |
| 5 | Semantic-empty is empty/whitespace/think-only text; exhaustion fails the turn (#9421) | A lone `.` is semantic-empty too; exhaustion gets one bounded continuation nudge per empty streak (≤3 per turn) before the explicit failure | R5 |
| 6 | Summary prompt and parser feedback are plain `user` messages; a live SOP step context is stored as an operator row | Summary prompt and parser feedback ride the `[Tool results]` prompt carrier; a live SOP step context is stored as a `runtime` row and stays a turn boundary | R6 |
| 7 | The repeated tool-failure correction (#11507) is appended as a `system` row mid-turn | It rides the `[Tool results]` prompt carrier; the closing message stays an assistant row (owner decision 2026-11-12) | R6 |
| 8 | Turns without a live sink, and the max-iteration summary, use one non-streaming `chat` call | They consume the provider stream into a buffer and fall back to `chat` only on a recoverable stream failure; `step_timeout_secs` also bounds streamed steps | R7 |
| 9 | The max-iteration summary is asked for as a "best answer" after an exceeded limit, and shown only when complete | The prompt calls it a planned pause and asks for a short sourced progress report; the report is shown while it is generated, and a cut one keeps the shown text | R8 |

## Merge notes

- **Verify post-merge by scenario, not by diff:** cancel a turn with a
  live parallel delegate and confirm the child stops; kill a worker
  mid-settlement and confirm the settlement is recovered; restart with a
  pending peer turn and confirm it is still there and bounded.
- **Upstream runtime/turn refactors are semantic changes here even when
  they are framed as cleanups.** If a refactor moves turn ownership, it
  must preserve R1–R7 or be reported as new semantics.
- **Code anchors:** `crates/zeroclaw-runtime/src/agent/` (turn, delegate
  settlement, peer inbox), `crates/zeroclaw-tools/src/` (peer send);
  R5: `zeroclaw-api/src/model_provider.rs::is_semantically_empty_text`,
  `agent/turn/empty_nudge.rs`, and its two call sites in
  `agent/turn/mod.rs` (`empty_completion_nudge.admit` in the `Err` arm of
  the provider call, `record_tool_round` after the terminal-response
  block).
- **R5 tests:** `lone_period_filler_is_semantically_empty_only_without_tool_calls`
  (zeroclaw-api); `a_filler_only_stream_is_rejected_but_filler_beside_a_tool_call_is_kept`,
  `empty_nudge::tests::*`,
  `run_tool_call_loop_nudges_after_filler_only_reply_then_completes`,
  `run_tool_call_loop_fails_semantic_empty_when_nudge_is_answered_with_filler`
  (zeroclaw-runtime).
- **R6 code anchors:** `agent/turn/max_iter.rs` (`summary_prompt`); the
  `[Tool call parse error]` block and the `repetition_disposition` correction
  in `agent/turn/mod.rs`;
  `agent/history_trim.rs::is_synthetic_user_message`;
  `sop/engine.rs::STEP_CONTEXT_PREFIX`.
- **R6 tests:** `safety_net_graceful_summary_persists_assistant_summary`,
  `run_tool_call_loop_retries_malformed_tool_protocol_without_leaking_json`,
  `a_step_context_is_runtime_machinery_and_still_a_turn_boundary`,
  `repeated_failure_correction_rides_the_tool_results_carrier`,
  `repeated_failure_correction_is_machinery_and_not_a_turn_boundary`
  (zeroclaw-runtime).
- **R7 code anchors:** the `should_consume_provider_stream` gate in
  `agent/turn/mod.rs` (no sink condition);
  `agent/turn/provider_call.rs::stream_with_chat_recovery` and the
  `step_timeout_secs` arm of `call_provider`'s streaming branch;
  `agent/turn/execution.rs::ModelQueryTransport` and its
  `BufferedStream` use in `agent/turn/max_iter.rs`.
- **R8 code anchors:** `history_trim::MAX_ITERATION_SUMMARY_PROMPT_SUFFIX`
  and the two `*_PROMPT_OPENING` constants;
  `turn/max_iter.rs::{CompletionLimit::report_prompt, persist_partial_summary}`;
  `turn/execution.rs::{ModelQueryTransport::LiveStream, LiveDelivery}`.
- **R8 tests:** `graceful_summary_streams_live_and_then_sends_only_the_stop_reason`,
  `graceful_summary_without_a_sink_still_streams_into_a_buffer`,
  `live_summary_arrives_in_pieces_and_is_not_repeated`,
  `live_summary_withholds_tool_protocol`,
  `broken_live_summary_keeps_what_was_shown`,
  `cancelled_live_summary_keeps_what_was_shown`,
  `timed_out_live_summary_keeps_what_was_shown` (zeroclaw-runtime).
- **R7 tests:** `run_model_query_buffered_stream_outlives_provider_total_timeout`,
  `run_model_query_buffered_stream_falls_back_to_chat_and_meters_it`,
  `streaming_call_honors_step_timeout`,
  `run_tool_call_loop_consumes_provider_stream_without_sinks`,
  `run_tool_call_loop_nudges_over_a_stream_after_a_think_only_stream`,
  `completed_empty_stream_returns_semantic_empty_without_a_chat_replay`
  (zeroclaw-runtime),
  `semantic_stream_recovery_without_replay_skips_only_the_failed_entry`
  (zeroclaw-providers); the others
  (zeroclaw-runtime). Local OpenAI-compatible fixtures answer
  `"stream": true` through `test_support::chat_completion_sse`.
- **Merge 2026-12 (upstream `8a44ee787`):** #13131's max-iteration summary
  detection is taken **carrier-aware**: `history_trim::is_max_iteration_summary_prompt`
  reads the body of a `[Tool results]` carrier
  (`parse_prompt_tool_carrier`) before upstream's suffix/opening match, and
  `max_iter.rs` builds the carrier text from upstream's
  `MAX_ITERATION_SUMMARY_PROMPT_SUFFIX`. Channels therefore drop the R6
  summary prompt before persisting (tests
  `max_iteration_summary_carrier_is_recognised`,
  `orchestrator/tests/max_iteration_history.rs`). Upstream's
  `graceful_summary_sends_the_collapsed_view_of_older_turns` is dropped with
  #12506 (`context-management.md` §1 #11). Ported #12231: a tool's own
  turn loop (delegate, subagent) and a cross-agent SOP step run outside the
  parent's `TOOL_PROTOCOL_PROMPTS` scope.
- **Merge 2026-12-16 (upstream `671b530dc`):** #11730 (a foreground delegate's tool calls shown in
  the parent turn) taken, owner decision 2026-12-16 (Q3). In
  `tool_execution.rs` the tool future runs inside both scopes:
  `without_tool_protocol_prompts(scope_parent_turn_events(..))`, so the child
  sees the parent's event sink and never the parent's prompts. Test:
  `tools_see_the_parent_event_sink_but_not_the_parent_protocol_prompts`.

## Sources

- Fork commits `176e5b534` (nested background delegates visible to
  caller), `101746055` (recover delegate settlement after worker exit),
  `124e58ee3` (cancel turn parallel and agentic delegate children),
  `6274772bd` (persist peer-agent inbox turns), `5f1ec801f` (inspect
  foreground subagent tasks).
- Upstream `zeroclaw-labs/zeroclaw#9421` (semantic-empty terminal
  completion: retry + fallback, then fail).
- Fork: empty-completion nudge (R5).
