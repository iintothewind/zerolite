# Web UI fork behavior

> **Status: specification.** This page records the web UI behaviors that
> are ZeroLite's own and must survive upstream web changes. For the merge
> rule, see `docs/merge_update_rules.md`. Decisions here are
> precedent: cite them as `webui #N` in merge reports.

## Decision record: why this shape

- **R1 — The UI must not re-read what the runtime already told it.**
  On `HistoryTrimmed`, the transcript is cut locally instead of
  re-reading the store. A trim notification carries everything the UI
  needs; a re-read is a round trip that can also race the trim.
- **R2 — The meter and the trim notice are one contract.** The context
  bar and the trim notice render from the same published numbers as the
  runtime (see `context-meter.md`): effective window as denominator,
  trim budget as trigger. A UI that renders its own arithmetic will
  disagree with the runtime. Every frame that prices the request goes
  through `contexts/contextMeter.logic.ts`; a handler added anywhere else
  is a second arithmetic, and a trim would then show up in the transcript
  without moving the meter.
- **R3 — Fork identity is visible, not just a version string.** The
  zerolite mark is the web logo and the release names are zerolite's.
  Upstream branding assets must not silently replace them in a merge.
  Dashboard text a user reads says ZeroLite: the tab title, sign-in
  screen, sidebar brand and version tooltip, Canvas window title, ACP
  console default name, the settings font preview, the unsupported-browser
  notice, and every `ZeroClaw` in `web/src/lib/i18n.ts` (all locales).
  Kept as is: wire names (`X-ZeroClaw-CSRF`, `X-ZeroClaw-Override-Drift`),
  the `zeroclaw` command in help text, config-field help generated from
  Rust doc comments (`web/src/lib/api-descriptions.ts`), console logs,
  code comments, and everything the gateway or CLI prints. A merge
  conflict on one of these lines keeps ZeroLite.
- **R4 — Chat images load over plain `http:` too.** Agents link images
  served by LAN / private services (e.g. `http://10.x.x.x:port/...`). The
  dashboard CSP `img-src` therefore admits `http:` beside `https:`; the
  added tracking/exfiltration surface is nil because `https:` already
  admits any host. Local file paths are not rendered (out of scope).
- **R5 — Files opens over the chat pane, not as a page.** The chat's
  Files button shows `AgentWorkspacePanel` over its own pane. A route
  change would unmount the chat, close its socket, and have the gateway
  rebuild the agent from stored chat rows on return, silently dropping
  the live tool rounds; that is `/shake`'s job, made explicit
  (`context-management.md` R10). `/agent/<alias>/workspace` stays as a
  route for links and bookmarks and renders the same panel.

## Behaviors

| # | Behavior | Anchor |
|---|---|---|
| 1 | Transcript cut locally on `HistoryTrimmed`, no store re-read | `fix(web): cut the transcript locally on history_trimmed` |
| 2 | Context bar + trim notice from published runtime numbers | `web/src/lib/contextBar.ts`, `historyTrimNotice.ts` (+ tests) |
| 3 | Transcript-aligned composer stats in the InputBar toolbar | `feat(web): put transcript-aligned composer stats in the InputBar toolbar` |
| 4 | Zerolite mark as web logo; zerolite release names; dashboard text says ZeroLite (R3) | `9548ae163`, `31fb2d06b`, release notes in `docs/releases/`; `web/index.html`, `Layout.tsx`, `SignInScreen.tsx`, `Canvas.tsx`, `AcpConsole.tsx`, `SettingsModal.tsx`, `i18n.ts` |
| 5 | Zerocode keymap: QueueWiden / QueueNarrow | `apps/zerocode/src/keymap/actions.rs` |
| 6 | Dashboard CSP `img-src 'self' data: https: http:` | `crates/zeroclaw-gateway/src/security_headers.rs` (+ `csp_permits_same_origin_dashboard_assets`) |
| 7 | `output_truncated` frame renders an ephemeral notice below the cut reply ("not a context trim"); never persisted | `web/src/lib/outputTruncatedNotice.ts` (+ `.test.ts`), gateway sends it after `done` |
| 8 | Transcript hydrates by turn page (newest 20 turns), `Load earlier turns` prepends older pages and keeps the reader's place; hydrated tool rows fold into the turn group, and a card's output is fetched (`GET …/messages/{id}`) when its group is expanded. The composer row counts the turns on screen, not the session total | `web/src/lib/chatHistoryStorage.logic.ts` (`mapServerMessagesToPersisted`), `messageFlow.logic.ts` (`pendingOutputIds`), `AgentContext.tsx` (`loadEarlierTurns`, `loadToolOutputs`); `sessionLifecycle.test.ts` hydration/paging cases |
| 9 | Mobile shell fits the visible viewport: `dvh` (never `100vh`) heights, no page overscroll, no sideways page/pane scroll (`#root` and chat pane `overflow-x: clip`), pinch/double-tap zoom off (`touch-action: pan-x pan-y`), ≥16px controls on `pointer: coarse`, shell follows `visualViewport` while the keyboard is up and returns to full height shortly after focus leaves every field (some iOS browsers keep reporting the keyboard-up size), transcript follow survives scrollport resizes, chat toolbar/session menu fit 320px | `web/src/index.css` (`html`, `#root`), `web/src/lib/visualViewportFit.ts` (+ `.test.ts`), `Layout.tsx` (`shellRef`), `agentChatScroll.logic.ts` (`lastClientHeight`), `SessionPicker.tsx` |
| 10 | Composer reasoning-effort picker: a chip left of the context ring opens a stepped slider with one node per level the serving model offers. Always shown on the operator chat; `auto` (no effort sent, configured behavior) is always offered and is the default. The gateway publishes `reasoning` `{key, levels, rejected}` on `session_start` and every `done`. The choice lives in page memory only (never persisted) and is sent as `effort` on each WS `message` frame; it resets to `auto` when `key` (the model) changes, the level leaves `levels`, or `rejected` reports that the endpoint refused it for the turn that just ended. Refused levels stay on offer. A backend that silently ignores the parameter cannot be detected (accepted cost). Scoped (through-core) chat has no picker | `web/src/components/EffortPicker.tsx`, `web/src/lib/effort.logic.ts` (`publishReasoning`), `AgentContext.tsx` (`setEffort`), `crates/zeroclaw-gateway/src/ws.rs` (`reasoning_frame`, `message_effort`); tests `effort.logic.test.ts`, `reasoning_levels_are_published_for_the_agents_configured_model` |
| 11 | Every stored bubble and tool card shows its row id as `#id` (hover strip / card header, click copies `#id`; tooltip `id`, `result`, `created`). Hydrated rows carry it from the page; a live turn gets it from `row_ids` on its terminal frame. Unstored bubbles show none. | `web/src/lib/messageMeta.logic.ts` (+ `.test.ts`), `ToolCallCard.tsx`, `AgentChat.tsx` (`MessageItem`), gateway `turn_row_ids` (`crates/zeroclaw-gateway/src/ws.rs`) |
| 12 | TodoWrite Progress panel: the plan is the newest parseable TodoWrite call in the pane's transcript (live and hydrated, no wire state); the pane width picks the container (≥1024 docked sidebar, persisted collapse; 640–1023 drawer; <640 half/full bottom sheet); the TodoWrite card shows done/total and the current activeForm instead of the raw output | `web/src/lib/todoPlan.logic.ts` (+ `.test.ts`), `web/src/components/TodoPanel.tsx`, `ToolCallCard.tsx` |
| 13 | Composer keys: Enter inserts a newline and Ctrl+Enter (Cmd+Enter) sends, on every device. Enter used to send, which on a phone keyboard sent a message after its first line; one rule on desktop and mobile instead of a per-device split. An Enter that confirms an IME composition is left to the IME | `web/src/pages/composerEnter.logic.ts` (+ `.test.ts`), `AgentChat.tsx` (`handleKeyDown`) |

### Composer stats semantics (behavior #3)

The InputBar toolbar row renders `N turns · M steps · cache hit …% · X tok/s`
from a single published `LiveStats` snapshot
(`web/src/lib/sessionStats.logic.ts`):

- **Instantaneous decode speed.** `X tok/s` is the reading of
  `web/src/lib/tokenRate.ts` (`TokenRateMeter`): while text streams, the
  speed over a trailing 3 s window of streamed arrivals. The window's first
  arrival is excluded (its tokens were generated before the window opened,
  which also neutralizes a provider's large first buffered chunk). The meter
  is pure and timer-free.
- **Silence holds.** Prefill, tool execution, and stalls add no arrivals, so
  they never enter the timing and the reading holds instead of decaying. A
  long prefill after the prompt cache expires does not drag the speed down.
- **Usage bills.** `agent_start` opens the first request's span and every
  `tool_result` reopens it. A request's `usage` frame sets the reading to its
  billed decode speed, `output_tokens ÷ (usage arrival − first streamed
  token)`, and clears the `est` flag. A request that streamed no text (a
  tool-only call) or whose span is under 1 s keeps the previous reading.
  Unstreamed reasoning before the first streamed token inflates the billed
  value. After a request's `usage` the meter ignores text until the next span
  opens: that text is post-hoc (a non-streamed answer such as the
  max-iteration summary, or a notice), already billed, and carries no
  arrival timing.
- **Turn starts clean.** `agent_start` blanks the reading; the previous
  turn's speed does not carry over.
- **Publisher.** `chunk`/`thinking` frames feed the meter and never publish.
  A 1 Hz ticker publishes the reading while a turn is active; terminal frames
  (`message`/`done`/`aborted`) publish once and mute it, so the last reading
  stays on screen, dimmed.
- **No placeholder.** Until the meter has evidence (gate: ≥1 s of arrivals in
  the window), the segment is absent — never `0 tok/s`. Formatting:
  `formatRate`, integers at ≥10, one decimal below.
- **Reset with the transcript.** Session switch, `clearAllMessages`,
  `history_trimmed`, and unmount zero the meter. The outgoing conversation's
  speed must not follow into the new one.
- The cumulative `X tok` segment is retired; session totals live in the
  session dashboard.

### Composer meter colors

The composer colors its readings by band (`web/src/lib/meterBands.logic.ts`,
colors `--pc-meter-*` in `web/src/index.css`). A band includes its lower bound,
and the number as displayed (rounded) picks the band.

| Reading | coral | amber | mint | sky | neon |
|---|---|---|---|---|---|
| tok/s | <10 | 10–30 | 30–50 | 50–100 | ≥100 |
| cache hit % | <10 | 10–30 | 30–50 | ≥50 | — |
| context ring % | ≥80 | 60–80 | <30 | 30–60 | — |

- Only the reading is colored; labels and the turn/step counts stay muted.
- No usage yet means no color: `cache hit 0%` and a `0%` ring stay muted, and
  the ring shows no number until the gateway reports a window.
- The dimmed rate after a turn keeps its band color at reduced opacity.
- Light themes use a deeper set, because the dark set has a contrast of only
  1.5–2.7 on their composers, and drop the ring's glow.

## Merge notes

- **Verify post-merge by behavior:** trigger a trim and confirm the
  transcript updates without a store round trip; confirm the context bar
  denominator equals the published effective window (see
  `context-meter.md`); confirm the logo and release names are still
  zerolite's.
- **v0.9.0 notes:** #11933's narrow-layout header classes are skipped (#9);
  #11920's keep-thinking toggle is an icon button in the fork's header icon
  group and in the mobile More menu; #11571's in-flight prompt survives turn
  paging (#8, `chatHydration.logic`); `MainColumn` (the shell column, #12270)
  is `h-dvh` and carries the `shellRef`, and `SignInScreen` is `min-h-dvh`.
  The scoped-chat composer state (`canSend`, operator-only attach, ready
  status) lives in `InputBar.tsx` (#3).
- **Merge 2026-12 (upstream `8a44ee787`):** fork components kept; ported
  into them: #12376 detached turn (the hydration path polls
  `GET /api/sessions/{id}/state` every 2 s while a reloaded session is still
  running and loads the answer when it ends), #11661 + #13020 composer
  refocus after a turn and after a reconnect (`chatInputRefocus.logic.ts`,
  called from `InputBar`), #12375 Escape closes the model picker, #12374
  check icon on the pressed keep-thinking button (header icon group and
  mobile More menu). Skipped: #12074 web/WS meter hunks
  (`applyHistoryTrimToDisplayedBudget`, `contextLimitsFromDoneFrame`,
  `context_input_tokens`; the fork meter fold and `note_trim` already carry
  the post-trim number, R2), #12745 meter cells, #12741 `agentChatScroll.ts`
  (fork `agentChatScroll.logic.ts` owns scroll/follow), #12898/#12908 `?q=`
  prompt prefill, #12515 `displayMessageText` (fork `stripServerTimestamp`;
  the fork row mapping already reads `created_at`), browser voice
  #12269/#12635 (owner decision O3: composer voice, voice settings, their
  modules and i18n keys removed; gateway endpoints that merged cleanly stay).
- **Merge 2026-12-16 (upstream `671b530dc`):** #13221 (`/agent/<alias>/new` fresh-chat links)
  left out: it extends the `?q=` prefill module (`chatUrlPrompt.*`) the fork
  left out with #12898/#12908. #13174 (generated conversation titles,
  `session_title` frame, `SessionPicker` title) left out, owner decision
  2026-12-16 (Q1); see `session-search.md`.
- **Upstream web refactors that touch the transcript store, the context
  bar, or branding assets are semantic changes here.** The web test
  files (`*.test.ts` beside each logic file) are fork tests; they must
  survive the merge. An upstream CSP rewrite that drops `http:` from
  `img-src` conflicts with R4.

## Sources

- Fork commits `92d6f1dc0`, `e7b8e2884`, `9548ae163`, `31fb2d06b`,
  and the zerocode keymap actions.
