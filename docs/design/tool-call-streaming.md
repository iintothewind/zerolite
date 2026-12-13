# Tool-call argument streaming (live preview in the web chat)

> **Status: specification.** This page records how the web chat shows a tool
> call while the model is still writing its arguments. For the merge rule,
> see `docs/merge_update_rules.md`. Decisions here are precedent: cite them as
> `tool-call-streaming RN` in merge reports.

## Problem

Providers stream a native tool call's arguments in pieces (Anthropic
`input_json_delta`, chat-completions `tool_calls[].function.arguments`,
Responses `function_call_arguments.delta`), but every provider used to buffer
them and emit only the complete `StreamEvent::ToolCall`. The `tool_call` frame
reaches the browser later still, when the call is dispatched. So while a
model wrote a large `file_write`, the page showed nothing for as long as the
arguments took to generate.

## Decision record

- **R1 — A preview is display-only.** `StreamEvent::ToolCallDelta` and
  `TurnEvent::ToolCallDelta` carry `(index, name, raw JSON slice)`. Nothing
  parses, dispatches, persists or replays them. The complete
  `StreamEvent::ToolCall` is emitted exactly as before and stays the only
  source of the call.
- **R2 — Providers covered:** Anthropic (`anthropic.rs`), every
  chat-completions endpoint through `compatible.rs` (DeepSeek, OpenRouter,
  llama.cpp, vLLM, other OpenAI-compatible servers), and the Responses parser
  shared by `openai_codex.rs` and `openai.rs`. Other providers emit no
  previews and behave as before. Arguments that arrive before the call's name
  are carried into its first preview. `index` is the call's position among
  the response's previewed calls.
- **R3 — The runtime batches previews.** `stream_consume.rs` holds preview
  text per call and forwards it when it reaches 1 KiB, when 100 ms have passed
  since the last forward, when the next call starts, or when any other stream
  event arrives. The first slice goes at once. Only the event sink
  (`event_tx`: gateway, RPC) receives previews; channel drafts do not.
- **R4 — A preview is not visible output.** It never sets
  `visible_event_output`, `replay_blocking_activity` or
  `forwarded_live_deltas`, so a stream that fails after previews still falls
  back to non-streaming chat. A preview the fallback does not match is cleared
  by the client (R6).
- **R5 — Wire.** The local gateway socket and the RPC relay (`chat_core.rs`,
  through `SessionUpdateEvent::ToolCallDelta`) send the same frame:

  ```json
  {"type":"tool_call_delta","index":0,"name":"file_write","delta":"{\"path\":\"a.rs\",\"content\":\"fn"}
  ```

  Clients that do not preview ignore it (zerocode ignores unknown update
  types). Secrets are not scrubbed from a slice: a secret can be split across
  slices. That exposes nothing new, because the `tool_call` frame already
  carries the unscrubbed arguments.
- **R6 — Client lifecycle** (`web/src/lib/toolCallPreview.logic.ts`). A
  preview grows with each delta. At `usage` it is settled (arguments complete,
  call waiting to run). A named `tool_call` replaces the first preview with
  its name. `done`, `message`, `aborted`, `error`, `turn_start` and `reset`
  clear them all. A settled preview whose call never comes is dropped at the
  next step's first preview or `usage`. Text or thinking frames do not drop
  it, because post-hoc narration can arrive between a step's `usage` and its
  calls.
- **R7 — Bounded rendering.** The card shows the field being written (the
  last string field, e.g. `content`, `new_string`, `command`) under the call's
  `path` when one has arrived, or the raw JSON when the arguments are not an
  object of fields. It shows only the last 4000 characters, pinned to the
  newest line in a fixed-height box, with the size received and the body's
  line count. An escape split between slices is held back until it is
  complete. Text renders as plain text, never markdown or HTML. The card
  follows the `showToolActivity` setting. Preview text also feeds the
  token-rate meter.

## Code anchors

- `crates/zeroclaw-api/src/model_provider.rs` `StreamEvent::ToolCallDelta`;
  `crates/zeroclaw-api/src/agent.rs` `TurnEvent::ToolCallDelta`.
- `anthropic.rs` `parse_anthropic_sse_from_reader` (`tool_call_index`);
  `compatible.rs` `StreamToolCallAccumulator::take_preview`;
  `openai_codex.rs` `PendingToolCall::take_preview`.
- `crates/zeroclaw-runtime/src/agent/turn/stream_consume.rs`
  (`PendingToolPreview`, `flush_tool_preview!`).
- `crates/zeroclaw-gateway/src/ws.rs` `tool_call_delta_frame`; `chat_core.rs`;
  `crates/zeroclaw-rpc-proto/src/types.rs` `SessionUpdateEvent::ToolCallDelta`;
  `crates/zeroclaw-runtime/src/rpc/dispatch.rs`.
- `web/src/lib/toolCallPreview.logic.ts`,
  `web/src/components/ToolCallPreviewCard.tsx`, `AgentContext.tsx`
  (`toolPreviews`, `foldPreviews`), `AgentChat.tsx`.

## Tests

- `anthropic::tests::tool_input_streams_as_deltas_before_the_complete_call`
- `compatible::tests::tool_arguments_stream_as_previews_before_the_complete_call`
- `openai_codex::tests::function_call_arguments_stream_as_previews`
- `stream_consume::tests::tool_argument_previews_are_batched_and_flushed_before_the_call`,
  `tool_argument_previews_are_not_sent_without_an_event_sink`
- `web/src/lib/toolCallPreview.logic.test.ts`
