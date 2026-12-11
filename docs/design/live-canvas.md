# Live Canvas: detached window, readback, targeted updates

> **Status: specification.** This page records how the fork's Live Canvas
> works and why. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as `live-canvas RN` in merge reports.

The canvas is for design work with the user: the agent pushes an artifact
(HTML, SVG, Markdown, text), the user watches it in a separate window while
chatting, the agent changes parts of it and checks what was actually
rendered.

## Decision record: why this shape

- **R1: The canvas lives in its own browser window, not on a dashboard page.**
  `/canvas` is routed outside `Layout` (`web/src/router/router.tsx`,
  `StandalonePage`). The sidebar and command-palette Canvas entries call
  `openCanvasFromPage` (`web/src/lib/canvasWindow.ts`), which opens or focuses
  the named window `zeroclaw-canvas`. They never navigate away from the chat.
  The entry stays highlighted while that window is open (BroadcastChannel
  `open`/`closed`/`ping`). When the browser blocks the pop-up, the canvas
  opens in the same tab with a banner that says why.
- **R2: Each agent has its own canvas by default.** `CanvasTool` uses the
  agent alias as its default `canvas_id` (`with_default_canvas`, wired in
  `all_tools_with_runtime_on_thread`). The canvas window opens the canvas of
  the chat page you are on, otherwise the one used last, and has a dropdown
  to switch canvases.
- **R3: Control traffic is not part of the frame history.** `eval` and
  `screenshot` are `CanvasEvent::Control` broadcasts. They never touch
  `current` or `history`. Upstream pushed `eval` as a frame, which blanked
  the viewer and never returned a result.
- **R4: Viewers answer through one authenticated REST uplink.** The endpoint
  is `POST /api/canvas/{id}/result` `{request_id, payload, error}`, with
  `require_auth`, on its own 1 MiB sub-router: the gateway's 64 KB
  control-plane limit would refuse a screenshot. The WebSocket stays
  broadcast-only. The first valid answer wins (204). Later or unknown answers
  get 409. A malformed screenshot gets 400 and the request keeps waiting
  for another answer.
- **R5: No viewer means an immediate, named failure.** `CanvasStore::request`
  refuses when the canvas has no subscriber. The tool tells the agent to ask
  the user to open the Canvas window. A viewer that stays silent fails with
  a timeout message (eval 10 s, screenshot 20 s). The tool never reports
  success it did not get.
- **R6: eval runs only in `html` frames, without widening the CSP.** The
  frame CSP allows inline scripts but not `eval()`. The bridge in
  `canvasHtmlDocument` runs the expression by inserting an inline `<script>`:
  first as an expression, then as a function body. Its result comes back
  JSON-serialized. Other content types answer "not scriptable".
- **R7: Screenshots are rasterized in the user's browser.** There is no
  server-side or headless browser, so the feature works on a host without a
  desktop. The rasterizer is `web/src/pages/canvasRaster.ts`, using SVG
  `foreignObject` → `<img>` → `<canvas>` → JPEG. `html` frames run it
  inside the frame, through the bridge, so live DOM state is captured. Other
  frames run it on a parsed copy in the dashboard, where no script runs.
  `rasterizeDocument` must stay self-contained, because the bridge embeds its
  source. Bounds: long edge ≤ 1600 px, ≤ 512 KB decoded. The viewer shrinks
  the image to fit. The gateway (`decode_screenshot`) re-checks the type,
  size and header dimensions.
- **R8: A screenshot reaches the model as a workspace file.** The tool saves
  it to `/tmp/zeroclaw/<agent>/screenshots/` when the agent's policy permits
  it, otherwise `<workspace>/canvas_screenshots/` (`agent-temp-dir.md`; no
  pruning), and declares it
  with `ToolResult::with_attachment` (`MarkerKind::Image`), the same contract
  as `image_info`. The multimodal budget applies unchanged.
- **R9: Capture is visible.** The canvas window shows "Agent is capturing
  this canvas" for at least 1.5 s per capture. There is no config switch.
  To turn the feature off, exclude the `canvas` tool.
- **R10: Targeted updates are server-side text patches, not a DOM op log.**
  `update` takes `edits: [{old_text, new_text}]`. Each `old_text` must occur
  exactly once in the current frame source, and edits apply all or nothing
  (`CanvasStore::patch`). The result is an ordinary full frame, so history,
  snapshot, late joiners and multi-viewer convergence need nothing new. This
  saves model tokens. It does not preserve in-frame interactive state, because
  the frame reloads. A selector-based op log would preserve state, but it was
  rejected for its replay and consistency cost.
- **R11: The user can send a region to the chat.** Select region in the canvas
  window → drag → Send to chat. The crop travels over BroadcastChannel
  (`region`) to the chat pane of the agent whose canvas it is
  (`takeCanvasRegions`). That chat uploads it as an image attachment through
  the normal upload path. The window shows whether a chat took it
  (`region-ack`). This never blocks the agent. The agent's own `screenshot`
  always captures the whole frame.

## Limits

- The canvas store lives in memory: a gateway restart loses all canvases.
- With several open viewers, each one runs an `eval`, so side effects repeat.
  Only the first answer counts.
- Rasterizing SVG `foreignObject` depends on the browser. If a browser taints
  the canvas, the capture fails with a named error.
- A region is offered to every chat tab of that agent in the browser. Within
  one tab, the newest pane of that agent takes it.

## Code anchors

`crates/zeroclaw-tools/src/canvas.rs` (`CanvasStore::{request, resolve, patch}`,
`decode_screenshot`, `CanvasTool`), `crates/zeroclaw-gateway/src/canvas.rs`
(`handle_canvas_result`, `event_message`), the `canvas_result_router` in
`crates/zeroclaw-gateway/src/lib.rs`, the canvas registration in
`crates/zeroclaw-runtime/src/tools/mod.rs`, `web/src/pages/Canvas.tsx`,
`canvasHtmlDocument.ts`, `canvasRaster.ts`, `web/src/lib/canvasWindow.ts`,
the Canvas entry in `Sidebar.tsx` / `CommandPalette.tsx`, and
`takeCanvasRegions` in `AgentChat.tsx`.
