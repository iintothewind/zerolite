# Stream text guard: releasing a prose bracket while streaming

> **Status: specification.** This page records when the streaming text guard
> releases a candidate that a bare `{` or `[` opened. For the merge rule, see
> `docs/merge_update_rules.md`. Decisions here are precedent: cite them as
> `stream-guard-release RN` in merge reports.

## Problem

`StreamTextGuard` (`crates/zeroclaw-tool-call-parser/src/stream_guard.rs`)
withholds tool-protocol text a model writes into its reply. Tagged and fenced
calls have an opener to recognise. A bare JSON call or tool result has none,
so the guard buffers from any `{` or `[` near the end of a delta
(`find_incomplete_protocol_candidate_start`) and waits for a verdict.

Upstream reaches a verdict for such a candidate only when the whole buffer is
protocol, or is exactly one complete JSON value. Ordinary prose is neither: a
markdown link (`# [Title](url)`), a code brace (`fn main() {`), an index
(`arr[i]`). Every later delta was appended to the same candidate, so the rest
of the reply stayed buffered and reached the client in one piece at finish.
With token-sized deltas almost any bracket triggered it.

## Decision record

- **R1 — A bare-delimiter candidate can only become JSON.** A candidate that
  opens with `{` or `[` and carries no tag opener is buffered for one reason:
  it may be a JSON call or result payload. Once its leading value can no
  longer be JSON, the delimiter was prose.
- **R2 — Not JSON: release through the delimiter.** While the stream runs,
  when the leading value fails with a JSON *syntax* error (not end of input),
  the guard releases the text through the delimiter and re-scans the remainder
  like a fresh chunk (`release_through`), so a later candidate is still found.
- **R3 — Complete non-protocol JSON: release through its end.** When the
  leading value completed, it is judged alone on the checks a candidate that
  is exactly that value already passes (tagged call, parseable call,
  `protocol_suppression_detector`, `complete_non_protocol_json`). If it
  passes, the guard releases through the value's end and re-scans the rest.
  The verdict no longer depends on the value and the prose after it arriving
  in separate deltas.
- **R4 — What stays buffered, as upstream.** A value still arriving (a valid
  JSON prefix). A candidate carrying a quoted protocol key (`"tool…`,
  `"function…`, `"call…`, `"arguments"`, `"parameters"`, `"name"`): a payload
  that turns invalid after its keys arrived, such as an unescaped quote in an
  argument, keeps waiting for the finish judgement. A candidate that carries
  a tag opener or may still be spelling `[TOOL_CALL]`. Tag and fence
  candidates never take this exit.
- **R5 — Finish is unchanged.** The exit applies only while streaming; the
  whole-buffer judgement in `finish` is upstream's.
- **R6 — The re-scan stays iterative.** `release_through` judges the candidate
  its re-scan finds with the exit switched off (`rescanning`); that candidate
  settles on the next push.

## Known limits

- A call written as invalid JSON from its first characters (single-quoted or
  unquoted keys) now streams as text instead of appearing at finish. Upstream
  delivered it at finish too; response parsing reads the full text either way
  and still reports the parse issue.
- A `json`-labelled fence is still buffered until finish (upstream's prefix
  wait). This page does not change it.

## Tests

`stream_guard::bare_candidate_release_tests` in `zeroclaw-tool-call-parser`.
