# Context management

> **Status: specification.** The code conforms to this page, not the other way
> round. Where upstream ZeroClaw differs, upstream is the one that is different
> — cite `§1 #N` or `R1–R11` in merge reports.

## 1. Decision record: why these semantics

ZeroLite's context management is an independent design, not a modified copy of
upstream's. Eleven reasons; a change that cannot answer them has not made its
case.

- **R1 — Cache economics come first.** Replaying the prefix is the dominant cost
  of a turn: every changed byte forces a re-prefill. Everything below is
  subordinate to keeping that prefix byte-stable — including the rule that no
  wall-clock or other per-turn noise enters it.
- **R2 — The window belongs to the model, not the config file.** The model can
  change mid-session (routing, a fallback, a user switch), so the budget is
  derived from the effective window (a percentage, a reserve) and re-derives
  with it.
- **R3 — One decision, one knob.** Two settings that can change the same outcome
  make incoherent combinations representable. One table, one job per field.
- **R4 — Fail loud.** A trim that did not happen must not look like one that
  did, and a request that cannot fit must fail where the cause is known. No
  disable switch, no silent no-op.
- **R5 — The provider's reported size is ground truth.** Sizing anchors on
  `usage.input_tokens` and prices only the unbilled tail locally; no local
  estimate is used raw — every pre-send number is `estimate × 11/10`
  (`context-meter.md` R5). A reported/estimated ratio is never multiplied into a
  bound: that carries the estimator's bias into the dispatch upper bound.
- **R6 — Retention by removing rows, never rewriting.** No row is rewritten or
  summarized. A trim first removes the tool rounds (assistant tool-call rows
  and their results) of every turn but the newest, all at once; a stripped
  turn keeps its user message and final answer. Only when that is not enough
  are whole turns dropped. Summarization rewrites the record: it breaks the prefix (R1), inserts
  model-written text as if it were fact, costs a call, and compounds its errors
  invisibly.
- **R7 — No context compaction, in any form.** No summarization pass, no
  mid-turn compaction, no provider hook, no key that enables one. R6 forbids the
  rewriting; R7 records the mechanism as *absent*, so an upstream change that
  adds one is a new subsystem, not a restored default. Vocabulary: a shrinking
  history is a **trim**, its action is **removing rows** (older tool rounds,
  then whole turns), and no `compact_*` name exists for retention.
- **R8 — One action, deep at each stage.** Every trigger runs the same
  action: strip the tool rounds of every turn but the newest, in one step;
  while the retained set still exceeds the budget, keep the newest
  `keep_recent_turns` whole turns; then drop one more whole turn at a time,
  down to the newest. Tool output is the bulk of a context and the first
  thing a later turn can do without, so the conversation's messages are kept
  for as long as removing tool output alone fits the budget (owner decision
  2026-12-18, replacing the 2026-11-30 order that cut to `keep_recent_turns`
  first and stripped only what was kept). No minimal cut, no per-dispatch
  nibble, no "shrink to a fraction of the current size" recovery: a minimal
  cut leaves the population just under the line, so the next turn crosses it
  again and rewrites the prefix under R1. The strip is not one: it removes
  all the tool output there is, so a trigger that follows it finds nothing
  to strip and goes on to the keep-N cut. The worst case is two trims close
  together, never one per turn.
- **R9 — One number.** The trim budget is both the trigger and the fit target.
  An "engage here, fit there" pair lets a trim stop above the value that
  triggers the next one, and makes the retained population a function of a
  relationship no operator can see.
- **R10 — The operator can strip tool rounds on demand: web `/shake`.**
  Between turns, `/shake` sends a `shake` frame; the gateway calls
  `Agent::shake_history`, which removes every `AssistantToolCalls` and
  `ToolResults` message from the live history and keeps the system prompt
  and every chat message (user messages, final answers, the trim
  breadcrumb), unchanged and in order. It answers `shaken` with the count
  removed and the local estimate before and after; the calibration anchor
  is dropped, as after a trim. It is a removal of rows (R6), the same one
  R8 applies to older turns, done for every turn at once because the
  operator asked, not because a budget fired (divergence #10 is about
  automatic stripping). It costs one prompt-cache miss on the next
  request. The session store is not touched: its context never held tool
  rounds, so the 1:1 mapping of the agent's chat messages onto stored chat
  rows holds, and the tool rows stay readable through the session tools.
  The shaken history is the conversation's from then on: the socket that
  opens next starts from it (`prompt-cache-prefix.md` R5), and a history
  rebuilt because another writer moved the transcript is shaken again. Only
  a process restart brings nothing back but the stored chat rows, which is
  the same history. The model is told: a shake that removed anything owes
  the next turn's user message a note (`history-shake-note`, or the
  `-recoverable` wording where the session tools can read the dropped
  rounds), sent in front of that message and behind what the turn recalls.
  The answers that stay cite tool output that is gone, and without the
  note the model reads them as claims with nothing behind them, or assumes
  it never ran the tools. The note is request context, held with the
  recalled-memory preambles (`prompt-cache-prefix.md` R4): it stays in
  front of that one message in every later request, moves with it through
  a trim, and is never in the history or a store (owner decision
  2026-12-18: in memory only). So it does not survive a process restart,
  and a history restored from the store after one carries no note although
  its tool rounds are gone as well. A shake that removed nothing owes
  nothing. Chat messages are never
  removed: dropping one would break that mapping, so prompt-mode tool
  rounds (`native_tools = false`, carried as `[Tool results]` chat
  messages) are left in place.
  An open `TodoWrite` list among the removed rounds is put back in front of
  a user message, after a shake and after a trim alike (`todo-carry.md`).
- **R11 — A turn that fills the budget by itself is paused, not sent.**
  When the in-turn guard finds a request over the trim budget and the trim
  has nothing left to remove (only the newest turn remains), the runtime
  ends the turn: it writes one closing assistant message
  (`turn-context-floor-paused`, or the `-recoverable` wording where the
  session tools can read the turn's tool rounds back, naming
  `sessions_history`) and sends nothing more to the model, not even a
  request for a report, because any request carries the same oversized
  turn (owner decision 2026-12-30). The next turn makes this one an older
  turn, so the trim's first stage strips its tool rounds and the context
  falls back under the budget; the model reads back what it needs. It
  holds for a first request too, where the turn is only the user's
  message. Observed cause: trimmed down to the newest turn at 105k tokens
  against a 98k budget, a turn ran four more tool rounds, each sent as a
  "soft floor", until the request reached the 131k window and failed,
  leaving no closing message. There is no pause when the system prompt
  and tool definitions alone reach the budget: no later turn is smaller,
  so the request is sent as before and the remediation is logged
  (`context_floor_exceeds_budget`). A budget that is not set (`0`) has no pause:
  the guard then measures against the model window alone. The round-cap
  summary (`delegation-turn.md` R8) is not this guard and still sends its
  one request when it fits the window.

Divergences, decision by decision (`#N` is the merge-report citation):

| # | Upstream | ZeroLite | Grounded in |
|---|---|---|---|
| 1 | One absolute `context_token_budget` for both trigger and fit | One number, but **derived from the window**: `min(window × percent/100, window − reserve)`; it travels with the model | R2, R3, R9 |
| 2 | `trim_to_recent_turns(budget)`: keep whatever fits | One action at every trigger, the in-turn guard and recovery included: strip the older turns' tool rounds, then `keep_recent_turns`, then one turn at a time | R1, R8 |
| 3 | Five layered knobs combined by a `min()` chain | One table, `[runtime_profiles.<alias>.context]`, four fields | R3 |
| 4 | `max_context_tokens = 0` disables proactive trimming | No disable switch; trimming is always on | R4 |
| 5 | The model window cannot be clamped by the operator | `request_token_ceiling` clamps it, and the clamped window is the meter denominator | honesty of the meter |
| 6 | No output-reserve concept | `reserve_tokens` bounds the budget from above | a trim must leave room for the reply |
| 7 | Ratio-scaled `trim_to_reported_budget`; the proactive trigger sizes from the estimate alone | `ContextCalibration` anchors on the report; only the tail is estimated, and the anchored size feeds trigger and trim | R5 |
| 8 | An un-fittable floor is a silent no-op | A floor the **model window** cannot take is a hard failure: an error, and no `HistoryTrimmed` | R4 |
| 9 | `context_compression.*` rewrites history into a summary | Removed entirely | R6, R7, R1 |
| 10 | Older turns' tool context is collapsed when a request is built (`keep_tool_context_turns`, #11297), so the sent prefix is rewritten every turn | Not taken as a per-request collapse: tool rounds are removed only when a trim fires, as its first stage, for every turn but the newest (owner decision 2026-12-18); `keep_tool_context_turns` stays the channel-cache switch: it decides which tool rounds the channel transcript holds, not what a conversation with a kept context is sent (`prompt-cache-prefix.md` R6) | R1, R6, R8 |
| 11 | Request-time collapse of older turns' tool context plus a ratio-scaled projection of the provider-facing size (#12506) | Not taken: same ground as #10 (the sent prefix stays append-only) and #7 (the calibration anchor, not a ratio, sizes the request); merge 2026-12 | R1, R5, R6 |
| 12 | The delegated task text is stamped with the current date and time (#12488) | Not taken: the delegate receives the task text only (locked decision "No runtime wall-clock injection"); merge 2026-12 | R1 |
| 13 | Turn-end summary compaction (#13123) gets an exception row in `crates/zeroclaw-runtime/AGENTS.md` (#13146) | Row not taken; #13123 itself is not upstream yet and would be a new subsystem under R7; merge 2026-12-16 | R6, R7 |
| 14 | `[CURRENT DATE & TIME: …]` user-message prefix and its `strip_user_message_timestamp` helper (`agent/prompt.rs`, brought along by #13174) | Not taken: the fork injects no wall-clock, so there is nothing to strip; merge 2026-12-16 | R1 |
| 15 | A newest turn over the budget but inside the window is dispatched, round after round | The turn loop ends the turn on a pause message and sends nothing (owner decision 2026-12-30) | R4, R11 |

**`[runtime_profiles.<alias>.context]` is the only place context policy is
configured.** A knob that exists upstream and not here was rejected, not
overlooked.

## 2. Merge guideline

Two lanes, decided by whether ZeroLite has decided the question before:

- **A prior decision covers it → apply it directly.** Decisions in §1, in "Locked
  prompt / catalog decisions", or in any recorded fork decision are precedent.
  The upstream change does not enter; do not "adapt" fork code to upstream
  semantics, and do not re-introduce an upstream knob under a fork name. One line
  in the merge report (commit, file, `skipped per §1 #N`) is the procedure.
- **No prior decision covers it → report it.** New semantics (a knob, a retention
  mechanism, a failure behavior) is not the merge agent's to accept. Report the
  commit, the semantics, and what adopting it would change; the maintainer
  decides, the outcome is written into §1, and it becomes precedent. Unclear
  whether a decision covers it? Treat it as new and report — silence is not a
  decision.

What counts as semantics: the config surface and each field's meaning; the
trigger and the fit target; the retention policy; failure behavior at the floor;
how size is measured; and every locked decision. The surface to watch (paths as
of writing; the semantics are the invariant):
`crates/zeroclaw-config/src/scattered_types.rs` (`ContextConfig`),
`.../schema.rs` (resolution, validation), `.../context_window.rs`,
`crates/zeroclaw-runtime/src/agent/history.rs` (estimates),
`.../agent/history_trim.rs`, `.../agent/turn/context*.rs`. Anything touching no
semantics — bugs, providers, channels, security, performance, even inside the
same files — merges freely.

**Post-merge check.** A surviving type, table or test proves nothing; this has
already happened once: `ContextConfig` still parsed and its unit tests passed
while no runtime code read it. Verify the resolution path is consumed, and that:
`[context]` is the only effective surface; one budget is both trigger and fit
target; `keep_recent_turns` is the only retention rule, cascading to a floor of
one, pausing the turn there when it is over the budget (R11) and hard-failing
when it is over the window; trimming cannot be disabled; size is anchored by
`ContextCalibration`; no summarization exists in the retention path.

**Diagnostics are not semantics.** The overflow error carries a breakdown
(#11578: raw estimate, system and tool-schema shares). `estimated_tokens` on
`ContextWindowExceeded` is the fork's decided number — the anchored size plus
the margined tail, or the margined estimate (R5) — and the raw shares are
reported beside it, never in its place
(`breakdown_reports_raw_shares_and_never_changes_the_decided_total`).

**Schema version 4.** The v4 migration (#11218) retires upstream's
agent-inline knobs and leaves `[runtime_profiles.<alias>.context]`,
`lean_bootstrap` and `gateway.master_pair_code` untouched
(`v3_to_v4_migration_keeps_the_context_table_and_the_master_pair_code`).

**An action must not survive a merge as a trigger.** The v0.8.6 merge
(`1f379c6de`) swapped the post-loop re-sync for an upstream `Agent::trim_history`
— keep-N with no trigger test — on the turn's success path. It compiled, no test
went red, and the only symptom was a trim notice on *every* turn. A function that
drops turns is an **action**; each call site must be a trigger that can name its
evidence — the budget was crossed, the loop dropped turns, or a provider rejected
the request.

## The effective window and the budget

Everything trims against one number, the **effective context window**, resolved
first-match-wins: explicit `[providers.<id>].context_window`; the built-in
per-model table (a conservative lower bound, so an unconfigured provider never
falls back to a stub); `32_000` as "not configured", not as capacity.

```text
effective_context_window = model_window.min(request_token_ceiling)   # None ⇒ no clamp
trim_budget              = max(1, min(window × trim_threshold_percent / 100,
                                       window − reserve_tokens))      # reserve omitted when unset
```

The window is the meter denominator and the base the budget derives from. The
budget is one number with two jobs: crossing it triggers a trim, and a trim
drives the retained population down to it (R9). The model window stays the hard
capacity behind it.

## Configuration

```toml
[runtime_profiles.coder.context]
request_token_ceiling = 100_000    # optional ceiling on request input tokens
trim_threshold_percent = 80        # default 80
reserve_tokens = 16_384            # output headroom, optional
keep_recent_turns = 5              # default 5 (clamped 1..=10)
```

| Field | Meaning |
|---|---|
| `request_token_ceiling` | Clamps the effective window (`model_window.min(ceiling)`), and therefore the meter denominator. A **ceiling**, never a trigger. |
| `trim_threshold_percent` | Percentage of the window in the budget. `1..=100`; `0` or `>100` is a hard config error. |
| `reserve_tokens` | Output headroom; bounds the budget from above (`budget ≤ window − reserve`). At most 50% of the window — beyond that it strands the window, a hard error. |
| `keep_recent_turns` | Whole turns retained when a trim fires. Clamped, not validated: `0→1`, `>10→10`, `None→5`. |

Validation is loud: `trim_threshold_percent` and `reserve_tokens` are hard errors
when out of range, never silent clamps. An unset budget cannot happen in
practice (`percent ∈ 1..=100` plus `.max(1)`); the `0` case exists only for stub
routes that resolve no budget, where callers measure against the model window.

## How a trim works

One trigger (replayed tokens `> trim_budget`) and one action, at every site:

| Stage | Behavior | Stop when |
|---|---|---|
| 1. Strip | Remove the native tool rounds of every turn but the newest, in **one step** (a prompt-mode turn has no native rows, so it gives up none; a native turn that ended on the round-cap summary prompt, itself a `[Tool results]` row, is stripped like any other and keeps that row). Always taken when a trigger fired and there is something to strip | retained ≤ `trim_budget`: every turn is kept |
| 2. Retention | Keep the newest `keep_recent_turns` whole turns, plus the non-droppable system/tools prefix, in **one cut**. Taken first when there was nothing to strip | retained ≤ `trim_budget` |
| 3. Cascade | Drop **one more** whole turn at a time, re-measuring between drops; warn when the keep is below preferred | retained ≤ `trim_budget`, or `kept_turns == 1` |
| 4. Pause | In the turn loop, the floor (system prefix + newest turn) still exceeds `trim_budget` but fits the model window | the turn ends on the runtime's pause message; no request is sent (R11) |
| 5. Floor | The floor still exceeds the **model window** | hard failure: error only, no `HistoryTrimmed` |

A turn's user message and answer are never separated (a strip removes only its
tool rounds), and the newest turn is never stripped or
dropped. An oversized newest turn that still fits the window is a *soft floor*:
the turn loop pauses on it (R11); the round-cap summary and the trims that
run outside the loop (turn start, post-response, overflow recovery) leave it
in place for the loop's guard to judge. Trimming is always on (R4), and "replayed context" means
the messages **plus the tool definitions** the request carries; pricing only the
messages put the effective trigger a whole catalog above the configured
percentage.

**Breadcrumb wording.** A trim leaves one synthetic user message after the
system prompt. The plain text (`history-trim-breadcrumb`) is used everywhere
except where the trimmed rows stay readable by the agent itself: the gateway WS
on a backend with `SessionBackend::supports_anchored_history` (SQLite), while
the agent holds both `session_search` and `sessions_history`. There the
recoverable text (`history-trim-breadcrumb-recoverable`) tells the model the
turns are archived and names those tools; the gateway selects it with
`history_trim::scope_trim_archive_recoverable` around the turn and on restore.
Channels and RPC Chat delete trimmed rows (`replace_conversation_state`), so
they keep the plain text. Each has two wordings, chosen by what the trim did
(`place_breadcrumb`): one that removed tool rounds only says that no turn was
omitted (`history-trim-breadcrumb-stripped*`), and is replaced in place once a
turn is dropped; the other says turns were omitted. A single wording for both
left the model guessing at questions it could not see (seen live). All of
them say that the earlier answers came from real tool runs and that a request
needing a tool must run it: with the tool rounds gone, the history reads as
questions answered without tools, and a model imitates that. A request built
beside the history copies the history's breadcrumb (`mirror_breadcrumb`),
never renders its own. A restore from a store that records only that a
breadcrumb exists uses the turns-omitted wording.
Detection matches either text, and the two texts written before 1.4.6
(stores that keep the crumb as a row still hold them), so an existing crumb is
never rewritten into the other wording. The crumb sits right after the system
prompt and changes only when a trim fires, which already re-prefills everything
after the system prompt, so the longer wording adds no cache cost (R1).

**Capacity is compared in the same conservative units as the budget.** The
number weighed against the window is the pre-send number (R5), so a population
whose margined size exceeds the window fails closed even when the raw estimate
fits it exactly. The raw estimator is known to under-count, a typed capacity
error is diagnosable, and a mid-reply stall is not; the cost is availability, and
it is accepted.

## What the guard measures

Size is a local **script-aware** estimate, not bytes: Latin ≈4 chars/token,
CJK/kana/Hangul ≈1 char/token (they tokenize near 1:1 with common BPE
families), ~4 framing tokens per message and a per-image charge. It
over-counts CJK-heavy text against real BPE merges, so the number is a
trigger and a progress indicator, never a bill. The provider corrects it:
after an accepted response, `ContextCalibration` records `usage.input_tokens`
plus the fingerprint of the rows it covers, and the next turn prices
`reported + margin(tail)`. The anchor is cleared by a trim, a history
replacement inside it, a model/provider switch, a config-generation change and
a tool-catalog change; it is not persisted, so a restored session starts on
the local estimate. Details and labels: `context-meter.md`.

The **in-turn guard** re-measures before every dispatch and prices the same way:
`reported + margin(tail)` when the route's report applies and the population is
still a superset of the rows it measured, else `margin(estimate)`. It never
scales the whole population — or the meter — by a ratio: that prices a growing
tail with the estimator's own bias, which is how a multi-step turn reaches the
window while the guard still reports "fits".

Any test asserting that the tool schemas are priced must use a provider that
advertises native tool calling; otherwise the dispatcher writes the descriptions
into the system prompt and the assertion passes with the schema term zeroed.

## When the provider reports no usage

| Decision point | Evidence | Is the estimate the trigger? |
|---|---|---|
| Pre-send, before a request leaves | the population about to be sent | **yes** — no report for it can exist yet, so the local estimate (with its margin) is the only evidence |
| Post-response, after a reply lands | `usage.input_tokens` for the request just sent | **no** — without a report the estimate is not a measurement of what was billed |

On the post-response path with no report the runtime does **not** trim
proactively; it only acts as an overflow guard when the estimate cannot fit the
budget the next turn will be held to, and it skips the guard when only one whole
turn remains (trimming could not make the request smaller). With a report, the
pre-send budget triggers, the reported count anchors, and the same budget decides
what fits.

## The meter

The numerator is a display value with four update points, each overwriting the
previous:

| When | Frame | Label |
|---|---|---|
| A trim fires | `history_trimmed` → `tokens_after` | `estimate` |
| A turn starts, after the budget decision | `context_usage` → `input_tokens` | `estimate`, or `calibrated` when an anchor prices it |
| A provider call returns | `usage` → `input_tokens` | `provider`, or `estimate` when the provider is silent |
| The turn ends | `done` → `last_input_tokens` | `provider`, or the trim's post-trim estimate when a trim followed the last call |

The client folds all four in one place, `web/src/contexts/contextMeter.logic.ts`
(tested beside it). The trim row has a deadline: it lands *before* the request is
dispatched, which is why the runtime publishes the re-read post-trim estimate on
`context_usage`, and a test asserts the two numbers are equal.

The route snapshot — `max_context_tokens` (`context_token_budget` on RPC),
`model_context_window`, `effective_context_window` — rides on **all four** frames,
not only on `done`. A turn can switch models mid-flight (a tool asks for another
route) and keep running, so the ring must adopt the new route's `limit` and
`trim budget` from the first post-switch frame; otherwise it shows the previous
route's numbers until the turn ends while the guard has been budgeting against
the new one. A frame that carries none of the three (an older daemon) means "no
route information here", not "no window": the client keeps the snapshot it has.
`history_trimmed`'s `token_budget` is the one exception in kind — it quotes
whichever budget the guard that fired measured against (the model window for the
hard-limit path), which is a figure, not a knob. Non-negotiable:

- **`context_usage` is not `usage`.** `usage` means "a call completed" and closes
  a client step; the assembled estimate means "a request is about to go out".
  Folding the latter would invent a step that never happened.
- **Ordering, not identity, keeps a stale estimate from overwriting a newer
  measurement.** Frames carry no turn id; what holds is "serialized turns (the
  per-session actor queue), one connection, in order". Running two turns on one
  session concurrently, or replaying frames after a reconnect, would break it and
  needs `turn_id` plus a per-turn monotonic client guard first.
- **A trim's post-trim number survives `done`.** The gateway's
  `UsageFold::note_trim` replaces the accepted-input snapshot with
  `tokens_after`; a later accepted `usage` (a request sent *after* the trim) is
  newer information about the same population and wins. "`done` wins" therefore
  has this one exception.

## Cache-economics feedback

Sends keep the longest byte-stable prefix (an append-only log rewrites only the
tail past the first divergent message). Cacheable prefix length is logged at
`DEBUG`, and provider-reported cache hits surface as
`zeroclaw_tokens_cached_input_total` (labels `model_provider`, `model`) and the
span attribute `zeroclaw.usage.cached_input_tokens`; providers that do not report
the field stay at zero. The action's shape is part of this: one strip of
all older tool rounds, then one cut to `keep_recent_turns`, not the
smallest cut that clears the budget (R8).

## Troubleshooting

- **Denominator too small** — `request_token_ceiling` is clamping the window.
- **Denominator is `32,000`** — no provider `context_window` and no per-model
  table entry: set the provider window or fix the model id.
- **Trimming earlier than the percentage** — `reserve_tokens` bounds the budget
  from above.
- **Config refuses to load** — `trim_threshold_percent` must be `1..=100` and
  `reserve_tokens` at most 50% of the window; both are hard errors, not clamps.

## Locked prompt / catalog decisions

Intentional; do not "fix" without an ADR.

- **No runtime wall-clock injection** into the system prompt, channel preamble,
  channel history turns, or embedded-agent turns — the prefix stays byte-stable
  (R1). Put calendar/timezone guidance in `AGENTS.md` or load it with a tool.
  Display-only strip helpers may still recognise legacy
  `[CURRENT DATE & TIME: …]` prefixes. This also covers delegated task text
  (upstream #12488 not taken, merge 2026-12; pinned by
  `delegated_task_reaches_the_model_without_a_timestamp`).
- **`HEARTBEAT.md` is load-on-use** — not part of the interactive prompt; the
  heartbeat engine reads it when enabled and skips a missing file. Startup does
  not seed it.
- **Skills and Deferred catalogs are session-frozen and name-sorted** (skills by
  name, deferred MCP stubs by `prefixed_name`), so catalog order does not depend
  on discovery order.
- **Compact skills** — summaries stay in the system prompt; full bodies load via
  `read_skill` into history, never re-inlined into the prefix.
- **Deferred: multi-breakpoint / Project Context physical split** — one Project
  Context block until that design lands.
