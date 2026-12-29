# Prompt-cache prefix stability

> **Status: specification.** This page defines ZeroLite's prefix-stability
> rules: the parts of the prompt that must be byte-stable within a session
> so provider prompt caching survives across turns. It is the mechanism
> behind `context-management.md` R1. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as
> `prompt-cache-prefix #N` in merge reports.

## Decision record: why this shape

- **R1 — Cache hits are worth more than prompt elegance.** On local
  inference, re-prefill dominates turn latency. Any change that reorders,
  re-renders, or re-injects prompt content mid-session silently converts
  cached turns into full re-prefills.
- **R2 — Order must be deterministic, not discovery-ordered.** Tool
  specs, skills, and deferred catalog entries are sorted (tool specs by
  name; skills by name; deferred stubs by prefixed name) and frozen for
  the session, so the catalog text is a stable cacheable prefix.
- **R3 — The prefix is fingerprinted, not assumed.** The system and tools
  prefix is fingerprinted on `llm_request` events (`system_sha256`,
  `tools_sha256`), and so is the message list: `prefix_kept` is the number
  of leading messages identical to the conversation's previous request and
  `prev_messages_count` is how many that request carried. The prefix is
  intact when `prefix_kept >= prev_messages_count`; anything less names the
  message where the cache ends. Both are absent on a conversation's first
  request. The record belongs to the conversation, not to the agent, so a
  prefix lost when a surface rebuilds its agent is seen too.
- **R4 — A request extends the previous one.** Every message a request
  carried is in the next request, unchanged and in place. This is a rule
  about what is *sent*, and it outranks keeping the sent form equal to the
  stored form. Its one standing case is recalled memory: a turn that
  recalls memory sends its user message with a `[Memory context]` preamble
  in front, and every later request repeats that preamble in front of that
  message. The preamble lives beside the history, never in it
  (`MemoryOverlay`): the history, every session store and every client
  replay hold the message as the user wrote it. A memory entry is rendered
  into a conversation once; a later turn that recalls it again does not
  repeat it. Measured before this rule: every turn after a recall fell back
  to the provider's earliest checkpoint, because the preamble was sent with
  the turn and stripped from the next request.
- **R5 — The conversation's context outlives the agent that built it.** A
  surface may rebuild its agent while the conversation goes on (the gateway
  builds one per chat socket; the core retires idle sessions). What no
  store keeps — tool rounds on the gateway path, recalled-memory preambles,
  the breadcrumb's wording, the loaded deferred tools, the usage anchor —
  is kept in memory per conversation (`ConversationContexts`) and the next
  agent starts from it, so a page reload, a client restart or a retired
  session costs no cache miss. The store stays the authority on what the
  conversation is: the gateway stamps the kept context with the
  transcript's watermark and uses it only at that watermark; the core
  restores from its store first and takes the kept context only when the
  restored history is, message for message, the one it was taken from.
  When the gateway's transcript moved past what is held (a turn was
  deleted, another writer appended rows), the held history is checked
  against it message by message and kept up to the first turn that no
  longer agrees (`Agent::keep_history_shared_with`), for the open socket
  and for the one that opens next: the prefix is lost from where the
  conversation itself changed, not from its start. A context that cannot
  be checked (the two sides disagree on the trim breadcrumb) is dropped
  and logged, at the cost of one miss.
  A final answer's reasoning is part of the sent prefix
  (`provider-compat.md` row 27). These comparisons leave it out, because a
  store may not keep it, and the kept context gives it back.
  Nothing of it is written to disk: a process restart costs each
  conversation one miss, by decision (owner, 2026-12-18), because the
  recalled-memory preambles must not enter a persisted history.
- **R6 — A channel conversation is sent as it was last sent, not as its
  transcript reads.** A channel turn used to rebuild its request from the
  transcript cache, which holds each message without what the turn put
  around it: the `[turn-context]` line, recalled memory, the
  tool-elicitation hint, the tool rounds older than
  `keep_tool_context_turns`, the reply as the model wrote it (the
  transcript holds the delivered, sanitized one), and anything past the
  cache's 50 rows. Each of these rewrote the previous request. Now every
  row a completed turn sent is kept in both forms (`LiveContext`: as sent,
  and as the transcript holds it), per conversation and route, in the same
  registry as R5. The next turn sends the kept rows and appends only what
  the transcript gained since. The transcript stays the authority: the
  kept rows are used only while the transcript still ends with them, row
  for row; a `/new`, a rollback, a trim's write-back that failed or a
  writer the turn did not see drops them, at one miss. An inline image is
  collapsed to its placeholder when its turn ends, so that turn's message
  is rewritten once and then stable. The transcript, the session store
  and the delivered reply are unchanged.
- **R7 — The interactive CLI keeps recalled memory out of its session
  file.** The REPL's history is the request, so its preambles stay on
  their messages across turns (one `MemoryPreamble` for the session, so a
  memory is recalled once), and the session file is written from a copy
  without them.

- **R8 — The summary after the round cap is one more request of the same
  turn.** When a turn uses up `max_tool_iterations` (it counts model
  requests, not tool calls), the loop asks for a summary. That request
  carries the tool definitions the turn's last request carried and is logged
  as an `llm_request` like the others. Tools render at the head of the
  prompt, so sending it without them made the provider read the whole
  conversation again (seen live: 28979 tokens, none reused). The summary
  prompt still asks for text only. A reply that holds tool calls and no text
  is not asked for again: the cap exists so that nothing more runs and the
  turn ends, and both hold without a summary. Each such call gets a result
  saying it was not run, and the turn ends on the stop notice, so the next
  turn extends this request too and the model can see what it still has to
  do.
- **R9 — An image enters the conversation once and stays; nothing counts
  images.** `image_info(path)` puts the picture into the conversation: the
  serving model sees the pixels in that tool result, appended at the end,
  and every later request sends the same result again
  (`ToolResultMessage.attachments` keeps the declaration for the replay). It
  names a copy of the file, stored under a content hash in the agent's temp
  directory, so a later change of the file at that path does not change the
  history. The copies are not cleaned up. An image any other tool produces
  (screenshot, canvas, generated or MCP image) is written into the result
  text as `Image file: <path> (…call image_info…)` when the round is
  appended (`turn/history_append.rs`), and the model looks when it needs to.
  The hint names `inspect_image` when `image_info` is excluded or the model
  has no vision, and no tool when neither is available. The declaration a
  tool makes is unchanged, so channel delivery of produced images is
  unaffected.
  There is no limit on the number of images. An image is charged 1,600
  tokens in the context estimate and leaves with its message: by the context
  trim or `/shake`. The former `[multimodal] max_images` took the oldest
  images out of messages the provider had cached (seen live: prefix kept 7
  of 29, 26 of 92, 63 of 137); it is a retired key, dropped when a config is
  loaded. Tool images were also taken out when their turn ended; they are
  not any more. `max_image_turns` (default 0, off) still removes old user
  images for whoever sets it, at one cache miss each time.
  A model without vision gets the metadata and a line saying the picture is
  not shown; a tool image never moves a turn to the vision route.
  Limits: the declaration lives in the in-memory context only. An agent
  rebuilt in the same process takes it back from there
  (`adopt_conversation_context`); after a process restart the stored result
  is text and the model looks again. A turn the provider refused loses its
  tool pictures like its uploads (`turn/media_degrade.rs`).
  Every request uploads every image it holds, and a provider's own limit on
  image count or request size is not handled. One request decodes at most
  256 MiB of images it has not validated before (`ValidatedImages` in
  `multimodal.rs` remembers up to 4,096 validated ones per process); past
  that the oldest are skipped. An image validated earlier is not charged
  again, so a long conversation does not reach the limit by growing. It can
  still be reached when many large images arrive in one request, or when a
  new process replays a history that holds many.
- **R10 — `inspect_image` asks about an image without holding it.**
  `inspect_image(path, question)` sends the image and the question in a
  request of their own (no tools, no conversation) and returns text. It
  takes no room in the conversation, at the price that the model reads an
  answer instead of seeing the picture, which proved less accurate than
  `image_info` (owner decision 2026-12-21: `image_info` is the default). Both
  tools are registered; `excluded_tools` in the agent's risk profile picks
  one. The request goes to the agent's own model when it accepts images,
  else to `[multimodal] vision_model_provider`; with neither, the tool tells
  the model to call `ask_user` with one choice per configured model that
  declares vision and a last choice to type another one, and accepts the
  answer (`family.alias` or a configured model name) as `model_provider`.
  A configured vision route that cannot serve (unknown entry, no vision,
  provider not buildable) is named in that error with the reason.
  Known limit: the request is independent in what it sends, not in where it
  runs. When it goes to the same single-slot backend as the conversation
  (a local engine with one KV slot, `total_slots: 1` on `/props`), the
  backend's one cached prefix is replaced by the image request, and the
  next conversation request re-reads its whole prompt even though
  `prefix_kept` shows the sent prefix intact (seen live on a local Strata
  engine: 8 of 44 requests, each right after an `inspect_image`, each
  re-reading 42K to 83K tokens, 19 to 23 s at about 3.7K tok/s). A request
  fingerprint cannot show this; `cached_input_tokens` of 0 on a request
  whose `prefix_kept >= prev_messages_count` does. It is accepted, not
  fixed, for a single-slot backend. A backend that keeps more than one
  cached prefix (several slots with enough context each, a conversation
  cache with room to park the conversation, a hosted API that caches by
  prefix hash) leaves the conversation's cache alone, and then the tool
  needs no change. With a conversation cache, parking can still be refused
  for free RAM (Strata: the park size plus `--conversation-cache-min-free-mib`,
  default 2560 MiB, must fit in the RAM available; the engine log says
  `skip parking (physical RAM admission …)`). The parked-conversation count
  is a second limit: Strata's default is 4 (`--conversation-cache-slots`),
  and a short image request takes one of them and can push a long
  conversation out of RAM (to its SSD tier, or out entirely) even with a
  large `--conversation-cache-mib`. A deployment that serves `inspect_image`
  from the conversation's engine should raise the slot count and set
  `--conversation-cache-min-tokens` above the image request's size
  (about 1K image tokens plus the question) so that request is not parked.
  Applied on 2026-12-21 to the two local Strata engines behind the load
  balancer (12 slots, minimum 4000 tokens); whether that removes the
  `cached_input_tokens` 0 cases is not yet verified.
  Which backend the image request reaches depends on the gateway in front of
  the backends, and that setting lives outside this repository and changes.
  When analysing a cache loss, check the gateway's current settings (whether
  it pins a conversation to one backend, and by what key: an affinity
  header, the client address or the API key) and whether this request
  carries the same key as the conversation's requests; read the current
  provider code for the second. The effects:
  - Same backend as the conversation: with enough parked-conversation room
    the conversation's cache survives; without it the image request replaces
    it.
  - Another backend: the conversation's cache is untouched, and the other
    backend's own parked conversations take the pressure.
  - No pinning: the backend varies request to request, so the loss shows up
    only on some `inspect_image` calls.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | Tool specs, skills, and catalogs in discovery/insertion order | Sorted and session-frozen: tool specs sorted, skills name-sorted, deferred MCP stubs sorted by `prefixed_name` | R2 |
| 2 | No prefix fingerprint on request events | System + tools prefix fingerprinted on `llm_request` events | R3 |
| 3 | A recalled-memory preamble is sent with its turn and stripped from the history afterwards | The preamble stays in front of its message in every later request, held beside the history and out of every store | R4 |
| 4 | A new agent for a conversation is restored from the session store | It starts from the conversation's in-memory context when that still fits the store | R5 |
| 5 | A channel turn's request is rebuilt from the transcript cache | It continues the rows the conversation was last sent while the transcript still ends with them | R6 |
| 6 | The interactive CLI passes no memory state between turns and saves the history as sent | One memory state per session; the session file holds no preamble | R7 |
| 7 | The summary request after the round cap carries no tool definitions | It carries the turn's tool definitions; a reply that is only tool calls ends the turn, the calls answered as not run | R8 |
| 8 | A tool's image attachment is sent as pixels for the turn that produced it and stripped afterwards; `[multimodal] max_images` evicts the oldest images | Only `image_info` shows pixels, and they stay in every later request; other tools' images are paths; no image count limit | R9 |

## Merge notes

- **Verify post-merge by behavior:** run two identical turns and
  confirm the provider-reported cached input is non-zero on the second;
  reorder a tool registration and confirm the rendered prompt prefix is
  unchanged.
- **Upstream changes to prompt construction, tool registration order,
  skill injection, or catalog rendering are semantic changes here even
  when they look cosmetic.** A "harmless" reorder is a cache regression.
  If a change is covered by R1–R3, apply the fork behavior (precedent
  lane); if it introduces a new prefix-affecting mechanism, report it.
- **Code anchors:** tool-spec name sort —
  `crates/zeroclaw-runtime/src/agent/turn/tool_specs.rs` (test
  `tool_specs_follow_name_order_not_registration_order`); skill name sort —
  `crates/zeroclaw-runtime/src/skills/mod.rs`; prefix fingerprint
  (`system_sha256`, `tools_sha256` on `llm_request`) —
  `crates/zeroclaw-runtime/src/agent/turn/provider_call.rs`; message-prefix
  record (`prefix_kept`) — `agent/prefix_tracker.rs`; preambles —
  `agent/memory_overlay.rs`, `Agent::provider_messages_with_memory`; kept
  context — `agent/conversation_context.rs`,
  `Agent::conversation_snapshot` / `resume_conversation` /
  `adopt_conversation_context`, gateway `restore_conversation` /
  `remember_conversation` (`crates/zeroclaw-gateway/src/ws.rs`), core
  `SessionStore::remember_context` / `resume_context`
  (`crates/zeroclaw-runtime/src/rpc/session.rs`); channels —
  `crates/zeroclaw-channels/src/orchestrator/live_context.rs` (`turn_rows`,
  `settle`, `Settled::keep`) and `keep_live_context` in `orchestrator/mod.rs`;
  CLI — `interactive_memory` in `agent/loop_.rs`,
  `turn::without_memory_preambles`; memory rows after a trim that reports
  no row numbers — `turn::realign_memory_rows`.
- **No send-path log.** `crates/zeroclaw-context/src/log.rs`
  (`AppendOnlyLog`) exists but no crate depends on `zeroclaw-context`: the
  provider send path does not go through it, and earlier text here that
  said it did was wrong. R4 and R5 hold by construction of the history and
  are pinned by the tests below, not by a reconciling log.
- **Kept-context bounds:** `[conversation_context] idle_hours` (default 24;
  `0` keeps none) and `max_mb` (default 128, least recently used first).
  The gateway, the core and each agent's channels keep their own contexts
  under these limits. Read at start.
- **Known single misses under R6**, each logged or visible as
  `prefix_kept < prev_messages_count`: a changed system prompt, a turn on
  another route, two turns of one conversation that overlap, the turn after
  an inline image, a process restart.
- **Tests that pin R9:** `agent/prefix_stability_tests.rs`
  (`a_picture_the_model_looked_at_stays_in_every_later_request`,
  `a_tool_picture_is_a_path_in_every_request`), the unit tests of
  `turn/history_append.rs`, `image_info.rs`
  `a_changed_file_leaves_the_earlier_result_on_its_own_copy`, and
  `multimodal.rs` `images_over_many_turns_never_change_an_earlier_message`,
  `images_already_validated_do_not_use_the_decode_budget`.
- **Tests that pin R4/R5:** `agent/prefix_stability_tests.rs` (a request
  extends the previous one through recall, trim, `/shake`, prompt-mode
  tools and a resumed agent); gateway `a_new_socket_on_the_conversation_extends_the_last_request`,
  `a_new_socket_keeps_the_context_the_transcript_still_agrees_with`,
  `a_deleted_turn_keeps_the_context_before_it_on_the_open_socket`,
  `a_deleted_turn_keeps_the_context_before_it_for_the_next_socket`,
  `conversations_used_in_turn_each_extend_their_own_last_request`,
  `a_detached_turn_leaves_its_context_to_the_sockets_after_it`,
  `a_shake_holds_for_the_socket_that_opens_next`,
  `with_no_idle_time_nothing_is_kept_between_sockets`; core
  `a_rehydrated_session_takes_back_what_its_last_agent_held`; channels
  `orchestrator/prefix_stability.rs` (plain turns, recall, native and
  prompt-mode tool rounds, past the cache bound, a failed turn, an overheard
  message, a withheld reply, `/new`, another route, a trim, and
  `with_nothing_kept_a_turn_is_rebuilt_from_the_transcript` as the
  measurement of what R6 buys) and the `live_context` unit tests; CLI
  `memory_rows_are_found_again_after_a_trim_that_reports_no_rows`.
- **Verify on a live server:** every `llm_request` of a conversation after
  its first has `prefix_kept >= prev_messages_count`, across a page reload
  too; the provider-reported cached input follows the previous request's
  size. To see the messages themselves, set
  `observability.log_llm_request_payload = "full"` for the test and remove
  it afterwards.
- **Placement:** this lives in `zeroclaw-runtime` (the overlay and the kept
  context are agent state), which upstream reserves for existing
  functionality. The fork keeps its context features there (`/shake`, the
  fingerprint); an upstream move of agent state out of the crate moves
  these with it.
- **Merge 2026-12 (upstream `8a44ee787`):**
  - #12056 (identity sections first in direct-path prompts) not taken (owner
    decision O2): the fork prompt layout and `lean_bootstrap` order stay.
  - #11698 (personality snapshot through `ensure_system_prompt`) taken: the
    snapshot is built once per session, consistent with R1. It entered with
    the merge and is listed as undecided in `feature_list.md`.
  - #12950 deferred-tool `trust="untrusted-external"` tag and #12007 policy
    filter taken on top of the R2 `prefixed_name` sort in
    `build_deferred_tools_section_filtered`.
  - #12241 ported: the deferred MCP and built-in discovery lists depend only
    on the admitted catalog and access policy; activating or pre-activating a
    tool no longer removes it from the list, so it no longer rewrites the
    system prompt. Pinned by
    `activation_adds_request_specs_without_changing_discovery_prompt`.
  - #12822 ported: `approved` left the `schedule` / `cron_*` schemas, a
    one-time change of the tool-schema prefix accepted with the port.

## Sources

- Fork commits `c978692be` (sort tool specs so the prompt-cache prefix is
  stable), `ec124f5f7` (fingerprint system and tools prefix on
  `llm_request`), `a4029fe3e` (added `AppendOnlyLog`; never wired into the
  send path, see Merge notes).
- Live measurement 2026-12-18 on a hybrid-model checkpoint cache: with the
  preamble stripped from the next request, every turn after a recall reused
  only the system-prompt checkpoint (9627 of ~10000 prompt tokens came from
  it, turn after turn); the turn after one with no recall reused the whole
  previous prompt.
- Locked decisions in `context-management.md` (no wall-clock injection,
  session-frozen name-sorted catalogs, compact skills).
- Upstream #12177 (MCP tool names sorted on listing) — consistent with R2
  (name-sorted catalogs); taken 2026-11-09.
- Upstream #9579 (built-in `zeroclaw-docs` skill) — not taken (owner decision
  2026-11-12, reverted before the v0.9.0 merge): it adds a prompt entry that
  points at version-pinned upstream docs and changes the skills section when
  `read_skill` availability changes.
