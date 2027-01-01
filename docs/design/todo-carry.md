# The todo list stays in the context

> **Status: specification.** This page defines what keeps the model's
> `TodoWrite` list in its context when the rows that hold it are removed. For
> the merge rule, see `docs/merge_update_rules.md`. Decisions here are
> precedent: cite them as `todo-carry #N` in merge reports.

## Decision record: why this shape

- **R1 — An open list never leaves the context.** The list exists only as the
  arguments of the last successful `TodoWrite` call. A trim and `/shake`
  remove the tool rounds of older turns (`context-management.md` R6, R8, R10)
  and that call with them. Whatever removes it puts the list back before the
  next request: the model is never sent a request that lost it.
- **R2 — Carried, not summarized.** The note is rendered from the call's own
  arguments, one `- [status] content` line per item between `<todo_list>`
  tags. No model writes it, no request is spent on it and no history row
  changes, so it is not compaction (`context-management.md` R7). It carries
  the todo list and nothing else: goals, decisions or touched files would be a
  new decision there, not an extension here.
- **R3 — Request context, like a recalled memory.** The note sits in front of
  a user message, in that message's preamble (`prompt-cache-prefix.md` R4):
  repeated byte for byte in every later request, never in the history and
  never in a store. It holds no wall-clock.
- **R4 — Which message.** Removed between turns: the next turn's user message,
  in front of the `/shake` note when both are owed. Removed inside the turn
  loop: the message that opens the newest turn, which no trim removes. The
  rows before that message were just rewritten, so the cache was already lost
  from there.
- **R5 — Owed is computed, not flagged.** The newest list is compared with the
  newest one the context shows, as a call or as a note. They differ: the list
  is put back. Where a list was read is part of the comparison: a removed
  call is not stood in for by an older note with the same items, which the
  model does not take for the current state. So a note is sent once, a later
  `TodoWrite` call ends it, and a deleted turn that carried the note makes it
  owed again with no state to keep in step.
- **R6 — A finished list is dropped.** A list with no open item is not carried,
  unless an older note still in the context claims open items: then the
  finished (or emptied) list is told once over it.
- **R7 — Restart.** ACP sessions restore the plan their store keeps
  (`get_plan`); the gateway reads the session's newest valid `TodoWrite`
  arguments from its tool rows (`SessionBackend::recent_tool_calls`). It
  reads them again when a turn was deleted or another writer added one: the
  list is the one the turns that stay wrote, not a deleted turn's.
- **R9 — Another model.** In the dashboard the next connection takes the list
  over with the conversation's in-memory context. A channel turn on another
  route starts from the transcript, so its message carries the list the
  conversation was last sent (`note_lost_between`).
- **R8 — `TodoWrite` is unchanged.** No read operation and no new name: a list
  that is always in the context needs no read (owner decision 2026-12-31).
  The round-cap report does not ask for an update either, since no call runs
  in that request; the note tells the model that statuses may be behind its
  last report.

- **R10 — A list left behind is asked for.** Once `[todo_list] remind_after`
  tool calls (default 10, `0` never; calls, not turns or rounds) have run
  since an open list was last written or shown, the next user message carries
  the list and a request to update it (owner decision 2027-01-01: a live
  session made 126 calls without an update while the plan panel stood still).
  No request is added and nothing is said inside a running turn. The count is
  taken from the rows in the context, not kept: it starts over from a list
  the reminder, a trim or `/shake` put there.

## Known gaps

- A channel conversation or a non-ACP RPC chat restored after a daemon restart
  has the list only if its stored transcript still holds the call.
- Outside the gateway, or with a session backend that keeps no tool rows, a
  rewritten transcript falls back to the newest list the rest of the context
  shows. One that had been removed before is not recovered.

- Tool rounds that left the context are not counted, so after a trim,
  `/shake` or a restart the reminder comes later than `remind_after` calls
  after the last `TodoWrite`. The note put back then asks for the same
  comparison.
- A reminder is a request to the model. It may still not update the list.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | A `TodoWrite` call leaves the context with its turn's tool rounds | The list is put back in front of a user message | R1 |
| 2 | Every trim site only realigns the memory preambles | Each also calls `todo_carry::latest_in_loop` before and `keep_in_loop` after; a new trim site must do the same | R1, R4 |
