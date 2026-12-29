# ACP and web chat: capability gap analysis

> **Status: analysis, not a specification.** Nothing on this page is
> implemented or decided. It records a read-only comparison made on
> 2026-12-29 (branch `feat/preserve-thinking`, on top of `466cf2e10`) so the
> work can be scoped later. Line numbers are from that tree. The owner's
> decision on that date: the gap is too wide to close now and the features
> are not needed yet; keep the analysis for later use. Do not cite this page
> as precedent in a merge report.

## Why it was written

ZeroLite may later be embedded in another web application in two ways:

1. A self-built web front end where users ask an agent questions.
2. Automation scripts that submit a job and fetch its result.

ACP was a candidate interface for both. The question was how far the ACP
path is from the web chat the fork is developed on, and what would have to
be added.

## The four conversation interfaces

| Interface | Store | Auth and ownership | Notes |
|---|---|---|---|
| `/ws/chat` (web chat, `crates/zeroclaw-gateway/src/ws.rs`) | `sessions.db` | Pairing token, one operator | Where fork features land |
| ACP: gateway `/acp` (`gateway/src/acp.rs`), `zeroclaw acp` over stdio, `zeroclaw-acp-bridge` | `acp-sessions.db` | Pairing token; sessions carry no owner | Server in `channels/src/orchestrator/acp_server.rs` |
| Core RPC (`zeroclaw-runtime/src/rpc`, `zeroclaw-rpc-proto`): zerocode TUI, signed-in dashboard chat (`gateway/src/chat_core.rs`) | `acp-sessions.db` | Per-principal grants, OIDC | Upstream; listed as undecided in `docs/feature_list.md`. Only its method list was read |
| `POST /webhook` (`gateway/src/lib.rs`) | No transcript | Webhook secret or pairing token | One question, one answer; optional SSE |

The web ACP Console (`web/src/pages/AcpConsole.tsx`) is a test console: new
session, prompt, thoughts, tool calls, permission requests. It cannot list,
load or resume a session.

## What is the same

An ACP session is built with `Agent::from_acp_session_with_capabilities`
(`acp_server.rs:490`) and runs `turn_streamed_with_steering_state`
(`acp_server.rs:2437`), the same agent and turn loop as web chat. So ACP
already has: context trimming, prompt-cache prefix stability, reasoning
replay, tool output spill, bounded file I/O, tool-name hints, command-denial
reasons, the agent temp directory and uploads, Canvas, SOP, cost tracking,
mid-turn steering (`_zeroclaw/session/steer`), cancel, budget warnings
(`_zeroclaw/budget_warning`), trim notices (`_zeroclaw/history_trimmed`) and
plans.

## Gaps

| Area | Web chat | ACP | Evidence |
|---|---|---|---|
| Transcript | Append-only; a trim never deletes history (`gateway-session.md` row 10) | A turn that trimmed replaces the whole stored transcript; trimmed messages leave the store | `acp_server.rs:3399` `replace_transcript` |
| Message ids, full-text index | Stable ids, FTS index | No index; ids change on a rewrite | `acp_session_store.rs:380`, `:2489` |
| History for the client | REST pages with time and id (`/api/sessions/{id}/messages`) | `session/load` replays everything at once: no paging, time or id, and no reasoning | `acp_server.rs:4403` |
| Turn after a disconnect | Keeps running; a reconnect reattaches; state endpoint | The spawned turn finishes and is stored, but there is no method to reattach or to ask whether a turn runs (inferred, not tested) | `acp_server.rs:804`, `acp.rs:116` |
| Usage per model call | `context_usage` frames during the turn | Only totals in the prompt result's `_meta.zeroclaw` | `acp_server.rs:4398`, `:2894` |
| Tool-call argument preview | `tool_call_delta` | Not sent | `acp_server.rs:4399` |
| Free-text `ask_user` | Supported (`web-ask-user.md`) | Choices only, through `elicitation/create` or `session/request_permission` | `acp_channel.rs:309` |
| Image input | Images and documents by upload | `promptCapabilities.image = false`; files arrive as `resource.blob` | `acp_server.rs:929` |
| Effort picker, `/shake` | Yes | No | no match in `acp_server.rs` |
| Session management | List, rename, delete, delete one turn, abort, state | List and rename (both `_zeroclaw/*` extensions), close; no delete | `acp_server.rs:829` |
| Memory, MCP, external channels | On | Off unless `session/new` carries `interactionSurface: "webchat"` | `acp_server.rs:139` |
| Limits | None of this kind | 10 sessions per connection, reaped after 1 h idle (`[acp]`) | `acp_server.rs:109` |
| Session tools | Cannot see ACP sessions | See the agent's ACP and chat sessions; `session_search` does not search ACP | `zeroclaw-tools/src/sessions.rs` `AcpSessionReadView` |

Storage and replay are upstream's design. Most of the rest is fork work that
was wired only to `/ws/chat`.

Reasoning is the one area already aligned (2026-12-29): both stores keep
every response's reasoning and restore only a final answer's
(`gateway-session.md` row 13).

## Why the gap is this wide

ACP ought to be only a different wire format. It is more than that because
the code shared between the interfaces stops at the turn.

- **Shared: the turn.** `Agent` and the turn loop are one implementation,
  which is why everything under "What is the same" needs no work.
- **Not shared: everything around a turn.** How a conversation is stored,
  how its history is served, how turn events become wire frames, what
  happens on a disconnect, and how sessions are listed or deleted are written
  once per interface: `ws.rs` (about 9,800 lines), `acp_server.rs` (about
  11,800) and the core RPC's `dispatch.rs` (about 59,000).
- **The missing layer is a session service** that owns the store, the event
  stream and the session lifecycle, with each interface reduced to protocol
  translation. With it, ACP would be an interface difference only.

Two places show it:

- The stores are two models, not two schemas of one model: append-only rows
  with stable ids and an index, against a transcript that is rewritten on a
  trim. Search, reads by id and reasoning reads each have to be written again
  for ACP.
- Each interface translates `TurnEvent` by hand. ACP's translation ends in
  `_ => return None` (`acp_server.rs:4399`), so an event added for web chat
  (`ToolCallDelta`) compiles and is dropped without notice. Storing reasoning
  on 2026-12-29 hit the same wall: `transcript_rows` lives in the gateway, so
  the ACP store needed its own change.

Not all of it is architecture. Roughly, by rows of the gap table:

| Cause | Share | Examples |
|---|---|---|
| No session service | About a third | Store, history reads, reattach after a disconnect, session delete |
| Events and turn parameters not shared | About a third | Usage events, tool-call preview, free-text questions, effort, `/shake` |
| Limits of the ACP protocol, or deliberate policy | About a third | No usage update or delete in the standard, so both need private extensions; memory off by default for editor clients |

Part of the gap is the fork's own choice. Upstream is building the missing
layer: the core RPC is a single session service, the signed-in dashboard
chat already runs as "the gateway translates, the core runs the turn and
keeps the conversation" (`chat_core.rs`), and ACP's durable sessions follow
the same direction. The fork kept developing on `/ws/chat` and `sessions.db`
and listed those upstream clusters as undecided, to limit merge risk. Each
fork feature added since then widened the distance between the two paths.

What follows for later: before patching ACP item by item, weigh accepting
upstream's core RPC and moving the fork's features onto it. That closes the
gap once but means accepting the OIDC and account-isolation clusters;
item-by-item patches are each small but keep two implementations alive. The
core RPC was not read in depth, so this is a direction to examine, not a
recommendation.

## Isolation when embedding for several end users

This matters more than the feature gaps, and it holds on both paths.

- ACP sessions are created with no owner (`acp_server.rs:1293`) and
  `_zeroclaw/session/list` returns all of them (`:1400`). Any connection that
  holds the token can load any session. The pairing-token mode of `/ws/chat`
  is single-operator as well.
- Session tools are scoped by agent and channel, not by end user
  (`session-search.md` R2). When end users share one agent, the agent in user
  A's conversation can find user B's conversations with `session_search`.
  Long-term memory has the same reach.
- Consequence: the token must never reach a browser. The host application's
  back end has to proxy the connection and keep its own user-to-session map,
  and either give each user an agent or withhold session tools and shared
  memory from the embedded agent.

## The two use cases

**Web front end.** Both `/ws/chat` and ACP can serve it. `/ws/chat` is
complete today but its frame protocol is private and undocumented. ACP is a
standard protocol with request/response pairing and is where upstream is
investing, but needs the first batch below before a front end can rely on
it.

**Scripted jobs.** ACP is a poor fit: a stateful connection that also sends
requests back to the client (permission, elicitation). `POST /webhook`
already gives a synchronous `{response, model}`, SSE streaming,
`X-Idempotency-Key` and `POST /api/sessions/{id}/abort`. What it lacks:

- It keeps no transcript, so a dropped connection loses the result
  (`lib.rs:3998`).
- No job id to submit now and poll later.
- Whether a webhook turn sees earlier turns of the same `X-Session-Id` was
  not traced.

## Options for the ACP store

| Option | What changes | Cost |
|---|---|---|
| Leave it | Only events and methods are added | No search, stable ids or full history |
| Rework the ACP store | Index, stable ids, append-only | Deep edits to a 9,000-line upstream file; a conflict at every merge |
| One store | ACP writes `sessions.db` | Largest change; rewrites upstream's durable sessions |
| Write both (preferred) | The ACP store stays as the context store; each finished turn is also appended to `sessions.db` | Move the gateway's `transcript_rows` to a shared crate and add one write site |

With both written, search, reads by id, reasoning reads and the REST history
endpoints work for ACP sessions without an ACP copy of each. This is a design
judgement; its details were not validated.

A per-call in-memory index for `session_search` over ACP was written and
withdrawn the same day; it avoided schema changes but re-read every
transcript on each search.

## If this is taken up

1. Isolation: scope of session tools and memory for an embedded agent, and
   the proxy contract.
2. ACP, first batch: both stores written, paged history with reasoning,
   session delete, state and reattach for a running turn, usage events
   during a turn.
3. Webhook job semantics: store the transcript when a session id is given;
   result readable afterwards.
4. ACP, second batch: tool-call preview, free-text questions, effort,
   `/shake`, image input.
5. The ACP Console is left as it is.

## Not confirmed

- Core RPC was not read beyond its method list. It already has per-principal
  isolation, paged history (`session/messages`), delete and usage events, so
  it is a third candidate for embedding, but it rests on the OIDC and account
  isolation clusters the fork has not accepted.
- ACP behaviour after a disconnect and the webhook's multi-turn context are
  inferred from structure and comments, not tested.
- Two connections loading the same ACP session at once was not examined.
