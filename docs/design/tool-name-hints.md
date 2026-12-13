# Tool-name hints and the Qwen tool-call body

> **Status: specification.** This page defines what the model is told when it
> calls a tool that does not exist, and the Qwen3-Coder tool-call body the
> text parser accepts. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as `tool-name-hints #N` in merge
> reports.

```text
[Tool call parse error]
Your previous response called a tool that does not exist, so nothing ran.
`web_search` is not an available tool. Did you mean `web_search_tool`? Call it again with that name.
```

## Why

Conversation 6e3225e1 (agent `zero`, local strata engine,
`qwen4_35b_a3b_q4kxl`, native tools): the model called `web_search`; the
tool is `web_search_tool`. Strata only converts `<tool_call>` blocks naming a
declared tool into native `tool_calls`, so it returned the call as text in the
Qwen3-Coder form (`<tool_call><function=web_search><parameter=query>…`). The
text parser did not read that form, the retry feedback was a generic "could
not parse", and the model repeated `web_search` until
`provider exhausted malformed tool-protocol retries` ended the turn. Native
calls under a wrong name got only `Unknown tool: X`. Either way the model was
never told which name to use.

## Decision record

- **R1 — The harness names the intended tool.** A call to a name that is not
  callable is answered with the closest callable names
  (`tool_name_hint::suggest_tool_names`): the parser's alias
  (`map_tool_name_alias`), then a name with the namespace prefix dropped,
  then names that contain it or that it contains (4+ characters), then names
  within a few edits (1–3, by length). At most 3. With no candidate the hint
  lists every callable tool, or, above 40, points at the declared list.
- **R2 — Only callable tools are suggested.** The candidate set is what this
  dispatch could run: on the text path the iteration's `tool_specs`, on the
  native path the registry plus activated tools, both minus
  `excluded_tools`. A hint never points at a refused tool.
- **R3 — Text path: the retry feedback carries the hint.**
  `interpret_chat_response` keeps the names of parsed calls it drops for not
  being known tools. When the response is rejected (`parse_issue`), the
  `[Tool call parse error]` feedback says nothing ran and gives one hint line
  per name. A response that is rejected for any other reason keeps the
  generic text. A response whose other calls run is not rejected; its
  unknown calls are still dropped silently (unchanged).
- **R4 — Native path: `Unknown tool: X` gains the hint when a name is
  close.** The tool result `output` is `Unknown tool: X` followed by the hint
  line, only when R1 finds a candidate; otherwise it stays the bare
  `Unknown tool: X`. A native request already declares every tool, so listing
  them adds nothing. `error_reason` and the observer event always keep the
  bare text, so callers matching it are unaffected.
- **R5 — The text parser reads the Qwen3-Coder body.** Inside `<tool_call>`,
  `<function=NAME><parameter=KEY>VALUE</parameter></function>` is a call; it is
  tried before the JSON scan, so an object-valued parameter is not mistaken
  for a call object. Several functions in one body and adjacent
  `</tool_call><tool_call>` blocks are each a call. The name goes through
  `map_tool_name_alias`. A value stays a string unless the whole value is a
  JSON object or array (no schema here: `2025` must stay text); objects and
  arrays are then typed by `recover_structured_arguments` as for any text
  call. A `<function=…>` without `</function>` is not a call.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `map_tool_name_alias` is private | `pub` | R1 |
| 2 | `parse_response.rs` filters unknown text calls and forgets them | Kept in `unknown_tool_names`; `InterpretedResponse::unknown_tool_feedback` | R3 |
| 3 | `turn/mod.rs` sends one fixed `[Tool call parse error]` text | Hint text when `unknown_tool_feedback` is set | R3 |
| 4 | `unknown_tool_outcome` output is `Unknown tool: X` | Output adds the hint when a close name exists (`unknown_tool_suggestion`); `callable_tool_names(dispatch)` feeds it | R2, R4 |
| 5 | `<tool_call>` body chain: JSON → file_write → XML pairs → GLM | Qwen `<function=…>` first | R5 |

## Merge notes

- Upstream changes to the `<tool_call>` body chain in
  `parse_tool_calls_from_text`, to the known-tool filter in
  `interpret_chat_response`, to the malformed-protocol retry message, or to
  `unknown_tool_outcome`: keep the hook points above.
- An upstream Qwen/`<function=…>` parser replaces R5 if it covers the same
  cases (alias, adjacent blocks, no number guessing); keep the tests.
