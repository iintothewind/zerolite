# Agent temp directory: uploads, screenshots, tool output

> **Status: specification.** This page records where the fork writes files
> that users send in and that tools capture, and why. For the merge rule, see
> `docs/merge_update_rules.md`. Decisions here are precedent: cite them as
> `agent-temp-dir RN` in merge reports.

Files that users send in, or that tools capture for the model, are working
material, not workspace content. They go to one per-agent temp directory, so
the workspace holds only what the agent and the operator put there.

## Decision record

- **R1: One root per agent.** `policy::agent_temp_dir(alias)` is
  `<temp_dir>/zeroclaw/<alias>`; every character of the alias outside
  `[A-Za-z0-9_-]` becomes `_`. `<temp_dir>` is `std::env::temp_dir()`:
  `$TMPDIR` or `/tmp` on Linux and macOS, the user's temp folder on Windows
  (`%TMP%`, `%TEMP%`, then the profile). The agent's own scratch files go in
  the root (agent rules, not code).
- **R2: One subdirectory per kind.**
  | Subdirectory | Writers | Before |
  |---|---|---|
  | `uploads/` | dashboard upload (`api_upload.rs`); ACP `resource.blob`, MCP embedded resources and RPC attachments (content-addressed substrate, `agent_upload_base`) | `workspace/webui_uploads`, `workspace/uploads` |
  | `uploads/<channel>/` | Telegram, Discord, Matrix, WeChat, WeCom, QQ, Signal, Slack attachments (`channel_upload_dir`) | `workspace/<channel>_files` |
  | `screenshots/` | `canvas` screenshot, `screenshot`, `browser` auto-named captures | `workspace/canvas_screenshots`, workspace root |
  | `tool-output/` | over-budget tool output (`tool-output-spill.md`) | `<temp_dir>/zeroclaw/tool-output/<alias>` |
  Channels get their own folder because their file naming differs and could
  collide.
- **R3: The operator decides access; the runtime grants nothing new.** A
  writer uses the temp directory only when the agent's `SecurityPolicy` can
  already read it (`SecurityPolicy::agent_file_dir`, `agent_upload_base`),
  for example because the operator put `/tmp` in `allowed_roots`. Otherwise
  it writes to the workspace location it used before. The only automatic
  grant stays the read-only `tool-output/` root from `tool-output-spill R4`.
  Nothing is created under the temp directory for an agent whose policy
  refuses it.
- **R4: The directory must be private.** `prepare_private_dir` creates the
  directory and checks every level from it up to (not including) the shared
  `<temp_dir>/zeroclaw`: a real directory, not a symlink, owned by the
  daemon's effective uid, set to 0700. Any failure falls back to the
  workspace (R3). On Windows the per-user temp folder is already private.
- **R5: Channels find their agent through the workspace.** Channels hold only
  a workspace path. `Config::channel_workspace_dir` resolves the owning agent
  and records it (`set_workspace_upload_owner`) only when that agent's policy
  permits its uploads directory, and forgets it otherwise; the save site asks
  `channel_upload_dir`. This avoids threading the alias through about 25
  channel constructor sites.
- **R6: The agent's policy travels with it.** `SecurityPolicy` carries
  `agent_alias`, set by `for_agent` and `None` elsewhere, so tool writers
  (screenshot, browser, MCP, canvas) need no extra wiring. A policy without
  an alias always uses the fallback.
- **R7: No new cleanup.** `/tmp` is cleared by the system; uploads and
  screenshots are not swept (the canvas no longer keeps only the newest 20).
  `tool-output/` keeps its 7-day sweep, and WeCom keeps its
  `file_retention_days` sweep on its own folder. After a reboot an image
  referenced by an old conversation is missing; the multimodal loader turns
  that into a text note (`image_source_not_found`), not an error. Files
  written before this change stay in the workspace and keep working.
- **R8: Dashboard uploads take documents, by a content whitelist.**
  `POST /api/upload?agent=&name=` decides from the bytes alone; the
  client's MIME type never counts and its file name only supplies a text
  file's extension and the marker's display name.
  - Images the provider can send (PNG, JPEG, GIF, WebP) keep the
    `[IMAGE:<path>]` marker and the `multimodal.max_image_size_mb` limit.
  - Documents get the channels' `[Document: <name>] <path>` marker and a
    20 MB limit: PDF (`%PDF-`), Office Open XML (`[Content_Types].xml` plus
    `word/`, `xl/` or `ppt/`, refused when it carries `vbaProject.bin`),
    OpenDocument (`mimetype` entry), and UTF-8 text without NUL bytes
    (scripts and source code included; saved without the execute bit like
    every upload).
  - Everything else is refused. Executables (ELF, PE, Mach-O, wasm) get
    their own message. Archives, jar/apk, media, UTF-16 text and legacy
    Office files are refused because a whitelist cannot vouch for their
    contents; legacy Office shares its container with Windows installers.
  - The saved name is `zerolite_<uuid>.<ext>`. The display name is the
    last path component with brackets and control characters removed, at
    most 120 characters, so it cannot end the marker early.
  - The agent reads documents with its own tools (`file_read` for text,
    shell tools for PDF and Office); the gateway does not convert them.

## Code anchors

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `tool_output_spill_dir` builds `<temp_dir>/zeroclaw/tool-output/<alias>` | `agent_temp_dir`, `agent_temp_subdir`, `AGENT_TEMP_*`, `prepare_private_dir`, `SecurityPolicy::{agent_file_dir, agent_upload_base}`, `agent_upload_base_for`, `channel_upload_dir` in `crates/zeroclaw-config/src/policy.rs` | R1–R6 |
| 2 | `SecurityPolicy` has no agent alias | `agent_alias: Option<String>`, set in `for_agent` | R6 |
| 3 | `channel_workspace_dir` only resolves the path | Also records or forgets the upload owner | R5 |
| 4 | Writers join a fixed workspace subdirectory | Ask the helpers above, with the old path as fallback | R2, R3 |
| 5 | `/api/upload` accepts provider images only, saved as `webui_<uuid>` | `classify_upload`, `office_extension`, `display_name` in `crates/zeroclaw-gateway/src/api_upload.rs`; `uploadChatFile` in `web/src/lib/api.ts` | R8 |

## Tests that must survive

- `zeroclaw-gateway`: `api_upload::tests::*` (every accepted kind, every
  refused kind, the client name never widening acceptance, display-name
  cleaning).
- `zeroclaw-config`: `for_agent_grants_only_its_own_tool_output_dir`,
  `agent_file_dir_uses_a_permitted_private_temp_dir_and_refuses_a_symlink`,
  `channel_upload_dir_follows_the_recorded_owner`.
