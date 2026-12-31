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
- **R2: Each agent has its own canvases.** A canvas id names its owner:
  `<alias>` is the agent's own canvas, `<alias>:<name>` another canvas of it
  (`canvas_archive::canvas_owner`). `CanvasTool::with_agent` (wired in
  `all_tools_with_runtime_on_thread`) makes the alias the default
  `canvas_id`, turns any other name into `<alias>:<name>`, refuses another
  agent's `other:<name>`, and limits `list` and the "windows are open on"
  hint to the agent's own canvases. The gateway REST and WebSocket routes
  take the full id, so their owner is the id's prefix. The canvas window
  opens the canvas of the chat page you are on, otherwise the one used last,
  and has a dropdown to switch canvases.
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
  the user to open the Canvas window, and names the canvases that do have a
  window open so it can render to one of those. A viewer that stays silent
  fails with a timeout message (eval: `timeout_secs`, default 10, max 60, plus
  a 3 s margin; screenshot 20 s). The viewer applies the same eval timeout and
  answers "timed out after N ms" itself, so a hung promise is told apart from
  a closed window or a frame that never loaded. The tool never reports success
  it did not get.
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
- **R11: The user can point at places in the canvas; the chat gets their
  coordinates, not pictures.** Select region in the canvas window → drag one
  or more boxes (numbered, each removable, Reset clears them, at most 10;
  they belong to the frame they were drawn on and show only on it; leaving
  region mode drops them) → Send coordinates to chat. The text travels over
  BroadcastChannel (`selection`) to the chat pane of the agent whose canvas
  it is (`takeCanvasSelections`), which appends it to the draft for the user
  to add an instruction to; the window shows whether a chat took it
  (`selection-ack`). Each box is given as x,y,width,height in page CSS px
  (scroll added) and, when the frame's content is one SVG (a direct child of
  `<body>`), in that SVG's user units through the inverse of its screen CTM,
  the numbers an agent edits (`canvasSelection.logic.ts`,
  `readFrameGeometry`, `describeSelection`). The html frame reports its
  geometry over the bridge (`geometry`); script-free frames (svg, markdown,
  text) are sandboxed `allow-same-origin` without `allow-scripts`, so the
  window reads it directly (no script can run in them either way). Selection
  and screenshot are separate: a region used to travel as an image
  attachment, and several in one message were cut by the image count limit
  of that time (conversation 582c8aff) while carrying no position at all. This never blocks the agent.
  The text ends with a hint that the boxes' content is not attached and how
  to see it: `canvas screenshot` takes `region: [x, y, width, height]` in
  page CSS px (the selection's `page` numbers), and the viewer captures only
  that area of the laid-out page, below the fold too (up to 50000 CSS px),
  drawn larger when small (long edge to 1200 px, at most 4x, still within
  the 1600 px / 512 KB screenshot caps; `rasterizeXhtml` `minLongEdge`,
  `maxScale`). Without the hint an agent answered from the whole-page
  screenshot and named the wrong text (conversation e82f1a13); it read the
  right text only after cropping the screenshot itself with PIL. Without
  `region` a screenshot captures what the frame draws (R24).

- **R12: Images are inlined on the server; the model never handles base64.**
  The frame CSP keeps `connect-src 'none'`, and an image pasted as base64
  through model output arrives truncated (seen in production). On `render`
  and `update` of html and svg frames, `canvas_images::ImageInliner` rewrites
  the `src`/`href` of each `<img>` and SVG `<image>`:
  - a local path (absolute, `file://`, or relative to the workspace) is read
    only if the agent's policy lets it read that file;
  - an http(s) URL is downloaded through `WebFetchTool::fetch_image_bytes`, so
    the `web_fetch` allowed/blocked domains, private-host block, DNS pinning
    and per-hop redirect checks apply. No Firecrawl. With `web_fetch`
    disabled, URLs stay links.
  The bytes must sniff as png, jpeg, gif, webp, bmp or svg. Per image ≤ 2 MB,
  frame after inlining ≤ 16 MB. The tool result lists each image with its
  format, pixel size and bytes (`inlined (jpeg 169×300, 6400 bytes)`), so one
  `render` both shows and confirms it; there is no separate `attach_image`. A
  reference that fails stays as written and the result says why; the render
  never fails because of an image.
  Fetched URLs are cached (16 MB) so an `update` does not download them again.
  Markdown and text frames are shown as plain text, so they are not inlined.
- **R13: The authored source and the rendered frame are kept apart.** A frame
  stores the inlined `content` that viewers get and, when it differs, the
  agent's `source` (server-side only, never sent to viewers). `snapshot`
  returns the source, `update` edits it and re-inlines, `list` counts its
  bytes. Changes prepared outside the store lock (update, append, prepend)
  commit only if the canvas still shows the frame they were based on.
  A canvas whose owner is a configured agent keeps its history on disk
  (R18); any other canvas keeps it in memory, 50 frames and at most 32 MB,
  and the current frame always stays.
- **R14: The CSP allows http(s) images as a fallback.** `img-src` adds
  `https:` and `http:` in html, svg and text frames. A link the server did not
  inline still shows, and so do the gateway's own static files (`/logo.png`
  resolves against the dashboard URL). `'self'` is not used: the frame is a
  sandboxed srcdoc with an opaque origin, which `'self'` does not match
  reliably. These images are missing from canvas screenshots (an
  SVG-as-image cannot load external resources), and the user's browser
  contacts that host. Network access from frame scripts stays blocked.
- **R15: Agent ergonomics.** `list` reports every canvas with content or a
  window (title, content type, bytes, frame id, updated time, viewer count).
  `render` takes an optional `title`, kept until another render gives one or
  the canvas is cleared.
  `render` takes `content_path` instead of `content` (read under the agent's
  policy, type from the extension) so a large page is written to a file
  rather than through model output, and `mode=append|prepend` to add inside
  the current `<body>` (html) or root `<svg>` without a snapshot round trip.
  A missing or unknown action lists the valid ones.
- **R16: The user exports the drawn part of the frame as one high-resolution
  PNG, in the browser.** The canvas window's "Export image" button draws the
  frame past the visible area at 3x (more for a small area, below) and
  downloads it; nothing reaches the gateway or the
  agent (the export is for the user, so a server or tool path would only add
  an upload). One canvas cannot hold a long page at 3x (Chrome caps a side at
  about 16384 px, Safari caps the area lower), so `exportXhtmlPng` draws the
  page in tiles of at most 16 Mpx, each drawn at full resolution from the
  page's SVG (below). Tile
  heights are a multiple of the scale, so seams fall on whole CSS pixels.
  `createPngWriter` streams the rows through `CompressionStream('deflate')`
  (zlib, the IDAT format; available on plain-http pages too) into a single
  RGB PNG, so memory holds one tile plus the compressed output and the image
  has no size limit of its own.
  The exported area is always the box around what the page draws, found in
  its pixels (`findContentBox`): the page is drawn once at low resolution (at
  most about 8 Mpx) on the export background, the background is the colour
  most common along the image's edges, and the box covers every pixel that
  differs from it, plus a 16 CSS px margin. Pixels decide, not CSS: an
  earlier element-based rule counted a full-screen wrapper with its own
  background (`min-h-screen bg-…`) as content and kept the blank page. A page
  with nothing drawn exports whole (`measureDocument`: layout width, full
  scroll height, at least the viewport). The page is one SVG at its own
  layout size and each tile draws its slice of the box from it with
  `drawImage` (source rect, scaled): `vw`/`vh` inside a `foreignObject`
  resolve against the SVG's width/height (measured in Chrome), so an SVG at
  3x the size laid a viewport-fitted page out differently and the box no
  longer matched (a poster scaled to fit was cut). Chrome re-renders the
  vector content at the destination size (a 1 px line drawn at 3x is 3 sharp
  px). The box is capped at 50000 CSS px tall (a taller one is cut there and
  the user is told). A small box is drawn at a higher whole-number scale
  until its long edge reaches 2400 px, at most 6x; a box wider than
  16384 / scale CSS px is drawn at a lower scale. html frames export
  through the bridge (`op: 'export'`, with progress messages that also reset
  a 60 s idle timeout); svg, markdown and text frames are laid out in a hidden
  frame sandboxed without `allow-scripts` and exported from the dashboard.
  Measured in Chrome (cropped, one SVG): a 360×220 chart on a 2200×1229 page
  → 2352×1512 (6x), about 0.3 s; a 1080×1350 poster fitted to the viewport →
  3048×3687, about 1.3 s; a 1036×20349 article → 3108×61047, 12 tiles, about
  8.5 s; no step at the seams. (The earlier per-tile SVG took about 4 s for
  1100×40000.)
- **R17: The operator decides whether a page may use the network
  (`[canvas] allow_network`, off by default).** Off: the html frame runs only
  inline scripts and `connect-src 'none'` blocks `fetch`. On: `script-src`
  adds `https: http:` so a page can load a library from a CDN, and
  `connect-src https: http:` lets it call `fetch`; `style-src` and `font-src`
  add `https: http:` too, so a page can link a web font stylesheet (Google
  Fonts css2) and load its fonts (the canvas_viz poster template's Noto
  Serif SC was blocked on both layers before). The gateway reads the
  setting each time it sends a frame (`allow_network` on the WS `frame`
  message), so a config change applies from the next frame. The cost of
  turning it on: with `eval`, an agent can make the viewer's browser request
  any URL that browser reaches, including the viewer's local network, outside
  the `web_fetch` allowlist and private-host block. `img-src`, `frame-src`,
  `form-action` and the lack of `'unsafe-eval'` do not change.
  A canvas frame is an `srcdoc` iframe, and an `srcdoc` document inherits
  its parent page's CSP on top of its own, so the frame CSP alone opens
  nothing: the dashboard header (`script-src 'self' 'unsafe-inline'`,
  `connect-src 'self' ws: wss:`, `style-src 'self' 'unsafe-inline'`,
  `font-src 'self'`) still blocks. With the switch on, the gateway therefore
  serves the `/canvas` page itself with a CSP that adds `https: http:` to
  `script-src`, `style-src` and `connect-src`, and `data: https: http:` to
  `font-src`
  (`security_headers::canvas_page_network_csp`, set in
  `handle_spa_fallback`); every other dashboard page keeps the strict
  header. The header is read when the page loads, so after turning the
  switch on or off the Canvas window must be closed and opened again.
  Found in production (conversation 961b0ec9): a page with
  `<script src="https://unpkg.com/konva…">` rendered blank, and a page with
  p5.js (1 MB) pasted in was refused by the old 256 KB source limit.
  The authored source limit (`content` and `content_path`) is therefore
  10 MB (first 256 KB, then 2 MB), enough to inline a library with the
  network off. `snapshot` returns at most
  the first 256 KB of the source and says how much was cut, so one call
  cannot fill the model's context.

- **R18: Canvas history survives restarts, one SQLite database per agent.**
  The gateway gives the store a `CanvasArchive` (`canvas_archive.rs`,
  `ConfigArchiveResolver` in the gateway's `canvas.rs`). Each configured
  agent's frames go to `<agent workspace>/canvas/canvas.db`
  (`Config::canvas_history_db`), so agents never share a file and deleting an
  agent's workspace deletes its history. What is stored is the authored
  source with its image references, never the inlined images; a stored
  frame is inlined again when shown, through the inliner the agent's tool
  registered (`CanvasTool::register_inliner`). An image whose file is gone
  (a `/tmp` file after a reboot) stays a link and shows broken: accepted.
  The store keeps only the current frame of such a canvas in memory; the
  history is read from the database on demand, and a canvas not in memory is
  loaded on first use (`CanvasStore::ensure_loaded`: tool calls, the canvas
  WebSocket, `GET /api/canvas/{id}`). Writes go through one writer thread,
  never under the store lock; readers first wait for queued writes, so a
  read always sees the writes made before it. WAL with `synchronous=NORMAL`:
  a power cut may lose the last frame. Each agent keeps
  `[canvas] history_frames` frames (default 200), or its own
  `[agents.<alias>] canvas_history_frames`, clamped to 20..=1000, counted
  across all of its canvases, and at most 2 GB of source
  (`MAX_ARCHIVE_BYTES`); the oldest frames go first, on the next write after
  a lower limit, and a canvas whose last frame goes is removed. The 20
  floor: one round of `update` iterations is 30-50 frames, and fewer would
  push every other canvas out. Freed pages go back to the file system
  (`auto_vacuum = INCREMENTAL`, run once 4 MB is free); measured with
  500 KB frames, deleting half of a 500 MB database shrank it to 251 MB in
  0.5 s, and a rolling window of frames keeps the file the same size. A file
  that is not a usable canvas database is renamed `*.db.broken-<time>` and
  replaced by an empty one; the gateway still starts. `clear` deletes the
  canvas's stored frames too.
- **R19: The history list loads the stored history and fetches one frame at
  a time.** `GET /api/canvas/{id}/history` returns each frame's id, content
  type, time, size and an 80-character preview, oldest first, without
  content; `GET /api/canvas/{id}/frames/{frame_id}` returns one frame ready
  to show. The canvas window loads the list when its socket opens (so also
  after a gateway reload) and merges frames that arrived meanwhile
  (`canvasHistory.logic.ts`); up to 1000 entries times a 10 MB frame would
  not fit in one response. Entries and the header read
  `html · 49d8da7f · 26-12-16 13:42` (`yy-MM-dd HH:mm`, local time; the full
  id and the time with seconds are tooltips). Clicking the id in the header
  copies the full id: the async clipboard needs a secure context, and the
  dashboard is usually opened over plain http on a LAN address, so the
  window falls back to a selection copy (`execCommand('copy')`) and, if
  that fails too, shows the id selected for Ctrl+C. Only a user following
  the live frame is moved to a new frame; one looking at an earlier frame,
  or selecting a region, keeps it, and the header offers "Latest (N newer)"
  (`followsNewFrame`). Only the last history click counts: a fetch still
  running for an earlier one is aborted. Fetched frames are cached, at most
  20 and 48 MiB of content, least recently used out first (`FrameCache`);
  rows are memoized, so a new frame does not re-render the whole list.
- **R21: An agent request owns the canvas until it ends.** From the moment
  an `eval` or `screenshot` request arrives until its last one ends (at
  least 400 ms, 1.5 s for a screenshot, so the user sees it), the window
  shows the live frame, does not swap in newer frames, and locks the user
  out: canvas switch, history, select region, export and remove are
  disabled, and a layer over the frame (outside it, so not in a screenshot)
  says the agent is reading or capturing it. A user action running on the
  frame when the request arrives (an export, sending a selection, a box
  being drawn) is stopped, with a notice: the agent's result must come from
  the frame it asked about. An html export is cancelled inside the frame
  too (bridge `cancel`). Afterwards the user gets back the frame they were
  looking at (or picked meanwhile) and its boxes, or the newest frame when
  they were following it (`frameAfterAgent`).
- **R20: The window removes one frame, not the canvas.** The trash button
  removes the frame on screen, in one click (no confirm step):
  `DELETE /api/canvas/{id}/frames/{frame_id}` drops it from memory and from
  the archive (`CanvasStore::remove_frame`). When it was the current frame
  the one before it becomes current, so the agent's next `update` edits
  that one; when it was the last, the canvas is empty and its stored row is
  gone. Every viewer gets a `frame_removed` socket message carrying the
  frame now current (or null) and follows it, unless it is looking at
  another earlier frame. Clearing the whole canvas is left to the agent's
  `clear` action. Without a frame, export, select, history and remove are
  disabled; reconnect is not, because it is the way back after the socket
  drops.
- **R22: The agent goes back to an earlier frame with `load_frame`, then
  `update`.** `update` edits only the current frame, so the user naming an
  earlier frame ("change frame e83e14c5") left the agent no path: it put the
  frame id in `canvas_id`, got the empty canvas `zero:e83e14c5`, and a
  successful "is empty". `load_frame(frame_id)` finds the frame in the
  history (the whole id or a prefix of 4+ characters; without `canvas_id`,
  in all of the agent's own canvases, an ambiguous prefix refused), publishes
  a copy of it as a new current frame (the history is kept, nothing is
  dropped; loading the current frame publishes nothing), and returns its
  source like `snapshot`, so the next `update` can quote it. A separate
  `update_frame` was rejected: restore-then-update covers it, restore alone
  is useful, and the patch path stays single. `snapshot` and `update` on a
  canvas with no frame now fail, naming the agent's canvases with content
  and saying that a frame id is not a canvas id.
- **R23: A selection on an earlier frame says so.** The user can draw
  boxes on any frame of the history, but `screenshot` captures the frame
  the canvas shows now (R21) and `update` edits it, so a selection on an
  earlier frame sent the agent to capture the same coordinates of another
  page, with nothing telling it. `describeSelection` now gets the live
  frame id: when the selected frame is not it, the header says "earlier
  frame; current is <id>" and the last line says to `load_frame` the full
  frame id first, then screenshot the region. The text is kept terse (four
  lines for one box): header, unit legend, one line per box, one action
  line. A screenshot result
  names the frame it captured ("current frame <id>"). Capturing an earlier
  frame without making it current (a `frame_id` on `screenshot`) was not
  taken: it would have to bend R21's lock around a frame the window does
  not show, and a selection on an old frame is usually the start of
  changing it, which needs `load_frame` anyway.
- **R24: A screenshot without `region` is trimmed to what the page draws.**
  A 600x600 drawing in a 1246x1600 window filled about 30% of the image, and
  the agent checked its work on mostly blank pixels. The viewer finds the
  drawn part with `findContentBox`, the pixel rule of the export (R16; a
  box around the visible elements was rejected there, because a full-screen
  wrapper counts as content), keeps a 16 CSS px margin, and enlarges a small
  result like a region (R11). A page with nothing drawn is captured whole.
  The answer carries `area` (`{region, page}`, page CSS px, `CapturedArea`),
  and the tool says "region x,y,w,h of the WxH page", so the agent can map
  the image back to `region` coordinates and still knows where on the page
  the content sits. `region: [0, 0, W, H]` gives the untrimmed page. An
  explicit `region` is captured exactly as asked. A page with a gradient or
  image background has no blank edge to trim and is captured whole.
- **R25: `outline` gives the agent the page's structure as text.** Drawing
  coordinates blind left an 8 px gap between a cat's head and body that only
  the user noticed; the numbers show it at once (head bottom 327, body top
  335). `eval` could list the elements, but only in html frames (R6), and
  that frame was svg. The viewer lists the visible elements of any frame
  (`readFrameOutline`, over the bridge for html, directly for script-free
  frames, like the geometry of R11): `tag#id.class` or `tag[n]`, text, a few
  telling attributes, and the box in page CSS px and in the SVG's user units
  when the frame is one SVG. Definitions (`defs`, gradients), hidden and
  empty elements and anonymous wrappers are left out; a password field's
  value is never sent. At most 200 elements: beyond that, elements with
  text, controls, images, shapes or an id come before plain containers, then
  larger before smaller, and the header says TRUNCATED. Boxes come from
  `getBoundingClientRect`. It is an action of its own, not part of
  `screenshot`, so a capture does not pay its tokens. The server has no
  layout engine, so like a screenshot it needs an open window. A window
  opened before the upgrade answers with an image; the tool then says to
  reload it.
- **R26: A selection names the elements it points at.** With coordinates
  alone the agent had to work out what "region 2" is. Each box line now ends
  with up to three elements from the outline (R25): `inside` the box or
  `touching` its edge, the most covered first; `near` (within 40 CSS px)
  when none is inside, which is how a box drawn on a gap names the parts on
  both sides; `around`, the smallest element that surrounds the box, when
  nothing is inside or crossed (a word in a paragraph). Otherwise "no nearby
  elements". Names only, no element boxes: the text stays one line per box
  (R23), and `outline` gives the numbers (`elementsAt`,
  `describeElementsAt`).
- **R27: The html frame keeps every WebGL drawing buffer.** By default the
  browser clears that buffer once it has shown it. A capture or export runs
  in a message handler, after that, so `toDataURL` returned blank pixels
  without an error. The bridge runs before the frame's scripts and wraps
  `getContext` to set `preserveDrawingBuffer: true`. Reading inside a
  `requestAnimationFrame` callback was rejected: it does not fire in a
  background tab, and a page that draws on demand has nothing in that frame.
  The `<img>` that stands in for a canvas in the serialized page carries the
  canvas's id, class and whole computed style (`serializeDocument`), because
  rules for `canvas` do not match it, rules for `img` do, and the drawing
  buffer is often not the displayed size. `canvasCapture.browser.test.ts`
  checks both in a real browser; it needs a Chromium, so it is not part of
  `npm test`: `CANVAS_TEST_BROWSER=<path> npm run test:canvas-browser`.

## Limits

- Canvases whose owner is not a configured agent (the `default` canvas of a
  tool without an agent, a REST id with an unknown prefix) live in memory
  only: a gateway restart loses them.
- History is written in the background: a crash or power cut can lose the
  last frame or two.
- With several open viewers, each one runs an `eval`, so side effects repeat.
  Only the first answer counts.
- An export shows what a capture shows: images the browser loads from
  http(s) without server inlining, cross-origin fonts, nested frames and video
  come out blank. Many image viewers cannot open a PNG taller than about
  32767 px.
- WebGL (R27): a page that relies on the browser clearing the buffer between
  frames, and never calls `clear` itself, shows trails in the canvas window.
  Keeping the buffer costs a copy per frame. `OffscreenCanvas` and WebGPU
  canvases are not covered.
- Rasterizing SVG `foreignObject` depends on the browser. If a browser taints
  the canvas, the capture fails with a named error.
- A selection is offered to every chat tab of that agent in the browser.
  Within one tab, the newest pane of that agent takes it.
- eval, screenshot and outline need a canvas window showing that canvas. There is no
  headless evaluation: bun or Node have no layout engine, and a headless
  Chromium on the server was deferred.
- Only `<img>` and SVG `<image>` references are inlined; CSS `url()` and
  `srcset` are not.

## Code anchors

`crates/zeroclaw-tools/src/canvas.rs` (`CanvasStore::{request, resolve, patch,
commit_over, list_info, list_all, ensure_loaded, history_meta, frame}`,
`apply_edits`, `combine_sources`, `decode_screenshot`, `CanvasTool`
(`load_frame`, `find_frame`, `no_frame_hint`)),
`crates/zeroclaw-tools/src/canvas_archive.rs`,
`crates/zeroclaw-tools/src/canvas_images.rs`,
`WebFetchTool::fetch_image_bytes` in `crates/zeroclaw-tools/src/web_fetch.rs`, `crates/zeroclaw-gateway/src/canvas.rs`
(`handle_canvas_result`, `handle_canvas_history`, `handle_canvas_frame`,
`ConfigArchiveResolver`, `event_message`), `Config::{canvas_history_frames,
canvas_history_db}`, the `canvas_result_router` in
`crates/zeroclaw-gateway/src/lib.rs`, the canvas registration in
`crates/zeroclaw-runtime/src/tools/mod.rs`, `web/src/pages/Canvas.tsx`,
`canvasHtmlDocument.ts`, `canvasRaster.ts`, `canvasOutline.logic.ts`,
`canvasHistory.logic.ts`, `web/src/lib/canvasWindow.ts`,
the Canvas entry in `Sidebar.tsx` / `CommandPalette.tsx`, and
`canvasSelection.logic.ts`, and `takeCanvasSelections` in `AgentChat.tsx`.
