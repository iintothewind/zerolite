# ZeroLite feature list

The index a merge agent reads before touching upstream code
(`docs/merge_update_rules.md` §1). Every fork feature maps to exactly one
design doc in `docs/design/`, the only home for design decisions. A feature
not listed here has no recorded decision: treat an upstream change to it as
new semantics and report it.

## Features

| Feature | Design doc | Code anchors | Tests that must survive | Merge watch |
|---|---|---|---|---|
| Context management (water-line vs. send budget, keep-N cascade, calibration, no compaction, no disable switch, operator `/shake`, pause at the context floor) | `docs/design/context-management.md` | `ContextConfig`, `ResolvedRuntime` resolution, `history_trim`, `context_pipeline`/`context_recovery`, `Agent::shake_history` and the note it owes the next message (`history_trim::shake_note_text`, `MemoryPreamble::pending_note`), the context-floor pause in `agent/turn/mod.rs` (`history_trim::context_floor_pause_text`), gateway `shake` frame / `shaken_ws_frame`, web `/shake` (`slashCommands.ts`, `shakeHistory` in `AgentContext.tsx`) | Config schema + history_trim + context tests, `shake_history_keeps_chat_and_drops_tool_rounds`, `tool_round_over_budget_at_the_floor_pauses_the_turn`, `over_budget_at_the_floor_pauses_before_the_first_request`, `shaken_frame_reports_what_was_dropped`, the `/shake` test in `sessionLifecycle.test.ts` | Any upstream budget/trim/compaction change |
| Todo list kept in the context across trims, `/shake`, deleted turns, model switches and restarts; a reminder when it is left behind (`[todo_list] remind_after`) | `docs/design/todo-carry.md` | `crates/zeroclaw-runtime/src/agent/todo_carry.rs`, `Agent::offer_notes` / `restore_todo`, `todo_carry::reminder` (agent, CLI loop, channels), `TodoListConfig`, `carried_todo` in `agent/turn/mod.rs`, `context_recovery.rs`, the overflow recovery in `loop_.rs`, `SessionBackend::recent_tool_calls`, `restore_agent_history` / `stored_todo` in `ws.rs`, `live_context::todo_note_lost` (channels) | `agent::todo_carry` tests, the todo tests at the end of `prefix_stability_tests.rs`, `recent_tool_calls_are_one_tools_newest_first`, `a_todo_list_comes_back_from_the_store_after_a_restart`, `a_deleted_turn_takes_its_shaken_todo_list_with_it`, `a_turn_on_another_route_keeps_the_todo_list`, `a_todo_list_left_behind_is_asked_for_with_the_next_message` (runtime and channels) | Any new trim site, `TodoWrite` name/argument/result-text changes, `MemoryPreamble` changes |
| Context meter & usage estimation | `docs/design/context-meter.md` | `request_token_ceiling`, `effective_context_window` publication (RPC wire: `crates/zeroclaw-rpc-proto/src/types.rs`), `contextBar` | Meter-denominator + estimate-fallback tests | Meter/wire-field changes; the wire `max_context_tokens` is the water-line, not a limit |
| Session search + anchored history reads, approximate fallback for unmatched keywords, chat-only search (`ignore_tool_calls`), duplicate folding, id-only and exact single-message reads | `docs/design/session-search.md` | `crates/zeroclaw-tools/src/sessions.rs` (`session_search`, `ignore_tool_calls`, `around_message_id`, `include_tools`, `include_reasoning`, `char_offset`, `render_history_for_message_id`), `crates/zeroclaw-infra/src/session_fts.rs` (`recall_terms`, `approximate_match_query`, `has_window_terms`, `snippet`), `crates/zeroclaw-infra/src/session_backend.rs` (`MessageMatch`, `MessageQuery::exclude_tools`, `MessageQuery::chat_only`, `MessageHit::duplicates`, `session_key_of_message`), `crates/zeroclaw-infra/src/session_sqlite.rs` (`append_turn`, `load_context`, `set_context_start`, `search_messages_sql`, `search_messages`, `scanned_rows`, `session_key_of_message`), session tool registration in `crates/zeroclaw-runtime/src/tools/mod.rs`, the `requires_unrestricted_principal` marker on `session_search` | Session-search + anchored-read tests; `session_sqlite`/`session_fts` transcript tests; `exact_search_leaves_out_rows_of_excluded_tools`, `approximate_search_ranks_the_closest_row_first`, `chat_only_search_leaves_out_step_and_tool_rows`, `search_folds_rows_repeating_an_earlier_hit`, `approximate_match_query_joins_window_phrases`, `snippet_centres_on_the_span_with_the_most_distinct_terms`, `session_search_falls_back_to_the_closest_messages`, `session_search_ignore_tool_calls_searches_chat_rows_only`, `session_search_folds_identical_messages`; `session_search_is_withheld_from_non_admin_principals`; `session_key_of_message_finds_the_owner`, `history_by_message_id_alone_reads_the_owning_session`, `history_by_message_id_hides_another_agents_message`; `load_around_prepends_the_turns_user_row_and_filters_tool_rows`, `tool_output_is_read_fifty_lines_at_a_time`, `a_long_line_is_paged_by_character` | Sessions-tool or FTS `search()` contract changes; FTS schema / `sessions` columns; `search_messages_sql` ordering and the tool's exact-then-approximate tiering; `search_messages` duplicate folding and scan limit; the `ignore_tool_calls` parameter; ownership scoping and principal withholding must survive |
| Master pair code (gateway recovery credential) | `docs/design/master-pair-code.md` | `GatewayConfig`, `api_pairing`, daemon gateway | `crates/zeroclaw-config/tests/master_pair_code.rs`, paircode-box width test | Pairing-endpoint, daemon-hosting, or config-schema changes — verify **end to end** (page + daemon path), not just unit tests |
| Prompt-cache prefix stability | `docs/design/prompt-cache-prefix.md` | Tool-spec sort, skill/catalog sort + freeze, `llm_request` fingerprint and `prefix_kept` (`agent/prefix_tracker.rs`), recalled-memory preambles kept beside the history (`agent/memory_overlay.rs`), per-conversation in-memory context (`agent/conversation_context.rs`, gateway `restore_conversation`, core `SessionStore::resume_context`, channels `orchestrator/live_context.rs`), CLI session file without preambles, `[conversation_context]`, round-cap summary sent with the turn's tools (`turn/max_iter.rs`), `image_info` pictures kept in the conversation, other tool images as paths, `inspect_image`, no image count limit (`turn/history_append.rs`, `zeroclaw-tools/src/{image_info,inspect_image}.rs`, `ToolResultMessage.attachments`, `zeroclaw-providers/src/multimodal.rs`) | Prompt/catalog ordering tests, `agent/prefix_stability_tests.rs`, channels `orchestrator/prefix_stability.rs`, the gateway and core reconnect tests named in the design doc | Any prompt-construction, registration-order, or catalog-rendering change — a "cosmetic" reorder is a cache regression; any upstream change to `max_images`, image eviction or stale tool images in `multimodal.rs` (removed here) |
| Gateway session robustness | `docs/design/gateway-session.md` | `crates/zeroclaw-gateway/src/`, daemon gateway, `sessions.reasoning_content` (`crates/zeroclaw-infra/src/session_sqlite.rs`) | Gateway session scenario tests | Gateway/session refactors; verify by scenario (disconnect mid-turn, POST after delete) |
| Delegation & turn semantics | `docs/design/delegation-turn.md` | Turn/delegate settlement, peer inbox, empty-completion nudge (`turn/empty_nudge.rs`), `is_semantically_empty_text`, runtime-written turn messages as prompt carriers / runtime rows (R6), buffered streaming for sink-less turns and the max-iteration summary (`turn/provider_call.rs::stream_with_chat_recovery`, `turn/execution.rs::ModelQueryTransport`) (R7), iteration cap as a planned pause with a live progress report (`history_trim::MAX_ITERATION_SUMMARY_PROMPT_SUFFIX`, `turn/max_iter.rs::persist_partial_summary`) (R8) | Turn-cancellation + settlement-recovery + peer-inbox tests + empty-completion nudge tests + R6 machinery tests (incl. `repeated_failure_correction_rides_the_tool_results_carrier`, `repeated_failure_correction_is_machinery_and_not_a_turn_boundary`) + R7 buffered-stream tests (incl. `run_model_query_buffered_stream_outlives_provider_total_timeout`) + R8 live-report tests (`*_live_summary_*`) | Runtime/turn refactors that move turn ownership; upstream changes to `is_semantically_empty_terminal` or the semantic-empty error arm of the turn loop; upstream changes to the `should_consume_provider_stream` gate or to `run_model_query`'s dispatch |
| Web UI fork behavior | `docs/design/webui.md` | `AgentWorkspacePanel` opened over the chat pane (`AgentChat.tsx` `filesOpen`), `web/src/lib/contextBar.ts`, `historyTrimNotice.ts`, `messageMeta.logic.ts`, `todoPlan.logic.ts`, transcript handling, zerocode keymap, gateway CSP `img-src`, composer effort picker (`EffortPicker.tsx`, WS `reasoning` / `effort`), TodoWrite Progress panel (`TodoPanel.tsx`) | `*.test.ts` beside each web logic file; `security_headers` CSP test | Transcript-store, context-bar, branding, or dashboard CSP changes |
| Web chat questions (`ask_user`/`poll` card) and honest reactions | `docs/design/web-ask-user.md` | `crates/zeroclaw-gateway/src/ws_question.rs`, `ws_approval.rs` (`ask`, reaction overrides), `chat_core.rs` `TurnRelay::elicit`, `dashboard_core.rs` `handshake` capabilities, `crates/zeroclaw-runtime/src/rpc/approval_channel.rs` reaction overrides, `Channel::request_text`, `web/src/components/QuestionBanner.tsx`, `web/src/lib/pendingQuestions.logic.ts` | `ws_question`, `ws_approval` question/reaction, `ws.rs` question regressions, `a_scoped_chat_answers_a_question_with_one_of_its_choices`, `ask_user` native-prompt tests, `rpc::approval_channel` reaction test, `pendingQuestions.logic.test.ts`, the question case in `sessionLifecycle.test.ts` | `Channel` trait / `TurnEvent` changes, `ws.rs` approval arms, upstream free-form elicitation ("Phase 2") |
| Provider compatibility shims | `docs/design/provider-compat.md` | `crates/zeroclaw-providers/src/`, `ChatMessage::reasoning_content` (`crates/zeroclaw-api/src/model_provider.rs`), seam sanitizers, media handling, `crates/zeroclaw-tools/src/web_search_tool.rs` (`search_deepseek`), `crates/zeroclaw-providers/src/opencode_session.rs` (`conversation_token`, `pinned_header`) | Per-provider shim tests | Provider refactors that delete/rename a shim or its tests |
| Fork identity & release | `docs/design/fork-identity.md` | `Cargo.toml`, `README.md`, `.github/workflows/`, `docs/releases/`, `dev/cross/`, `scripts/dev/` | Release-workflow assertions (where present) | Version/README/workflow changes; restored upstream automation; a stripped distribution or community asset reappearing (R4) |
| Bounded tool file I/O (windowed file_read under the output budget; file_edit size cap + atomic replace + edited-line location preview; delegate artifact read cap) | `docs/design/bounded-file-io.md` | `crates/zeroclaw-runtime/src/tools/file_read.rs` (`LineWindow`, `with_runtime_result_budget`) and its registration in `crates/zeroclaw-runtime/src/tools/mod.rs`; `crates/zeroclaw-tools/src/file_edit.rs` (`replace_in_file`, `edit_location`); `DelegateTool::read_result_artifact` | file_read window/paging/budget tests, file_edit size-limit + atomic-replace tests, `file_edit_reports_edited_lines_with_context`, `file_edit_caps_preview_of_large_replacement`, `file_edit_deleting_trailing_text_reports_location`, the oversized case in `background_lifecycle_reports_artifact_errors_without_changing_terminal_status` | Upstream changes to file_read's read path or `FileReadTool` construction (#11592 lands in the same function), to file_edit's read/write tail, or to delegate result artifact reads |
| Memory recall for CJK text (per-character FTS index, bigram queries, LIKE fallback scoring, two-character minimum for queries) | `docs/design/memory-cjk-recall.md` | `crates/zeroclaw-memory/src/cjk_fts.rs`; `crates/zeroclaw-memory/src/sqlite.rs` (`open_and_initialize`, `fts5_search_scoped`, `fts5_term_query`, the LIKE fallback in `recall_scoped`, `reindex`); `crates/zeroclaw-tools/src/memory_recall.rs`; `crates/zeroclaw-runtime/src/agent/memory_inject.rs` (`render_memory_context`); `zeroclaw_infra::session_fts::{index_text, recall_terms}` (shared with session search) | `session_fts::tests::recall_terms_*`, `too_short_query_excludes_recent_recall_queries`, `recall_cjk_substring_matches`, `recall_cjk_natural_sentence_matches`, `recall_single_character_query_returns_nothing`, `recall_single_character_query_is_not_embedded`, `recall_pairs_a_letter_with_a_cjk_character`, `recall_cjk_scores_are_distinguishable`, `like_fallback_scores_follow_matched_keyword_share`, `opening_an_upstream_shaped_store_converts_the_index`, `a_new_store_is_recognized_as_current`, `reindex_keeps_cjk_substrings_searchable`, `recall_refuses_a_query_without_a_two_character_term`, `message_without_a_two_character_term_skips_recall`, `noop_embedder_session_recall_admits_durable_global_rows_and_normalizes_scores`, `bm25_mode_session_recall_reaches_global_core_rows`, `like_fallback_session_recall_admits_durable_global_rows_only` | A bare `Connection::open` writing `memories`; a new `'rebuild'` on `memories_fts`; FTS DDL/trigger changes in `init_schema` or the v3 migration; changes to `fts5_term_query` or the LIKE fallback; the `memory_recall` tool's `execute` and the head of `render_memory_context`; `is_cjk` range changes (rebuild both indexes) |
| Tool output spill and honest truncation markers (runtime cut writes the full scrubbed output to a per-agent file readable with file_read; byte/line totals and resume offset in the marker; tool caps state cap + exact or unknown total) | `docs/design/tool-output-spill.md` | `crates/zeroclaw-runtime/src/agent/history.rs` (`truncate_tool_result_with_metadata`); `crates/zeroclaw-runtime/src/agent/tool_output_spill.rs`; `crates/zeroclaw-runtime/src/agent/turn/results_collect.rs` (`collect_tool_results` `spill`) and its call in `turn/mod.rs`; `crates/zeroclaw-config/src/policy.rs` (`tool_output_spill_dir`, `for_agent`); `zeroclaw_api::tool::{tool_cap_note, cap_tool_text}`; `crates/zeroclaw-tools/src/http_decode.rs` (`identity_content_length`) | `truncation_reports_exact_sizes_and_the_resume_line`, `an_over_budget_result_is_readable_through_file_read`, `tool_output_spill::tests::*`, `for_agent_grants_read_on_its_own_tool_output_dir`, `cap_tool_text_cuts_on_a_char_boundary_and_states_the_total`, `identity_content_length_ignores_encoded_bodies`, the shell stdout/stderr cap tests | Upstream changes to tool-result truncation, `collect_tool_results`, `SecurityPolicy::for_agent` roots, or any tool's output-cap marker |
| Shell command denylist (`risk_profiles.<alias>.denied_commands`) | `docs/design/denied-commands.md` | `RiskProfileConfig::denied_commands`, `SecurityPolicy::check_denied_commands`, `denied_command_in` (`crates/zeroclaw-config/src/policy.rs`), `EscalationViolation::DeniedCommandDroppedByChild` | `denied_commands_*` and `denied_wildcard_match_semantics` (policy.rs), `validate_rejects_blank_denied_command` (schema.rs) | Upstream changes to `validate_command_execution_for_shell`, the segment splitter, or the risk-profile schema |
| Search tool subprocess bounds (line-streamed `rg`/`grep` with kill at the result limit, fd backend for `glob_search` with `glob`-parity flags, blocking-pool fallback walk, 30 s deadline on every backend) | `docs/design/search-tools.md` | `crates/zeroclaw-tools/src/search_process.rs` (`run_line_process`); `crates/zeroclaw-tools/src/content_search.rs` (`LineCollector`, `execute_external_search`); `crates/zeroclaw-tools/src/glob_search.rs` (`GlobBackend`, `fd_plan`, `run_fd_glob`, `run_internal_glob`, `accept_entry`) | `run_line_process_*` tests, `line_collector_content_counts_match_lines_only`, `content_search_external_backend_stops_at_max_results`, `glob_search_fd_backend_matches_internal_backend`, `glob_search_fd_backend_stops_at_max_results`, `glob_search_internal_backend_reports_expired_deadline`, `fd_plan_splits_literal_root_and_depth` | Upstream changes to `content_search`/`glob_search` execution paths: keep output streamed and children killed; a reintroduced `Command::output()` or async-worker glob walk is a regression |
| Command-denial reasons (allowlist refusals name the rule that fired and, when one exists, the allowed alternative) | `docs/design/command-denial-reasons.md` | `CommandDenial`, `SecurityPolicy::check_command_allowed_for_grammar`, `check_posix_like_command`, `check_powershell_command`, `args_denial` (`crates/zeroclaw-config/src/policy.rs`) | `command_denial_reasons_distinguish_allowlist_from_argument_form` (policy.rs); every `contains("Command not allowed by security policy")` assertion | Upstream changes to `validate_command_execution_for_shell`, `is_args_safe`, or the POSIX/PowerShell grammar checkers |
| `read_skill` bundle-directory fallback (unbound skills readable by name); compact skills prompt without `<location>` (R5) | `docs/design/read-skill-bundle-fallback.md` | `crates/zeroclaw-runtime/src/tools/read_skill.rs` (`find_in_bundle_directories`, `ReadSkillTool::execute`); `skills/mod.rs` (`skills_to_prompt_with_mode_and_availability`) | `reads_skill_from_unassigned_bundle`, `unknown_skill_still_errors_when_absent_from_all_bundles`, `assigned_skill_wins_over_unassigned_bundle_copy`, `workspace_skill_overrides_bundle_skill`, `unknown_skill_lists_available_names`, `skills_section_compact_mode_omits_instructions_but_keeps_tools`, `prompt_skills_compact_mode_omits_instructions_but_keeps_tools` | Upstream changes to the skills prompt renderer, `ReadSkillTool`, `load_skills_for_agent_audited`, or `skill_bundles::resolve_directory` |
| Live Canvas: detached window, per-agent canvases, eval/screenshot/outline readback over a REST uplink, text-patch `update`, user region → chat, history kept on disk per agent | `docs/design/live-canvas.md` | `crates/zeroclaw-tools/src/canvas.rs` (`CanvasStore::{request, resolve, patch, ensure_loaded, history_meta, frame, remove_frame}`, `decode_screenshot`, `CanvasTool::{with_agent, with_screenshot_dir, register_inliner, load_frame}`), `crates/zeroclaw-tools/src/canvas_archive.rs`, `crates/zeroclaw-gateway/src/canvas.rs` (`handle_canvas_result`, `handle_canvas_history`, `handle_canvas_frame`, `handle_canvas_frame_remove`, `ConfigArchiveResolver`, `event_message`), `canvas_result_router` in `crates/zeroclaw-gateway/src/lib.rs`, canvas registration in `crates/zeroclaw-runtime/src/tools/mod.rs`, `web/src/pages/Canvas.tsx`, `canvasHtmlDocument.ts`, `canvasRaster.ts`, `canvasOutline.logic.ts`, `canvasHistory.logic.ts`, `web/src/lib/canvasWindow.ts`, `/canvas` outside `Layout` in `router.tsx` | `canvas::tests::*` (zeroclaw-tools), gateway `canvas::tests::*`, `canvasHtmlDocument.test.ts`, `canvasRaster.test.ts`, `canvasCapture.browser.test.ts` (`npm run test:canvas-browser`), `canvasOutline.logic.test.ts`, `canvasHistory.logic.test.ts`, `canvas.socket.test.ts`, `canvas_archive::tests::*` | Upstream changes to the canvas tool/store, the canvas routes or body limits, the canvas page, or the html frame CSP; an `eval` that goes back to being a history frame is a regression |
| Chat markdown: one renderer for bubble and tool steps, no raw-HTML parsing, new-tab links, themed code highlighting (incl. scala, dockerfile), KaTeX, lazy Mermaid | `docs/design/chat-markdown.md` | `web/src/components/ChatMarkdown.tsx`, `MermaidBlock.tsx`, `web/src/lib/remarkNoHtml.ts`, `mathDollars.ts`, `htmlComments.ts`, `chatHighlight.ts`, `mermaidTheme.ts` (`MERMAID_SECURE_KEYS`), `data-scheme` in `ThemeContext.applyAll`, `--hl-*` in `index.css`, `zeroclaw-katex-woff2-only` in `web/vite.config.ts`, `AgentChat.tsx` / `ToolCallGroup.tsx` use `ChatMarkdown` | `ChatMarkdown.test.ts`, `mathDollars.test.ts`, `htmlComments.test.ts` | Upstream changes to the chat markdown render in `AgentChat.tsx` or `ToolCallGroup.tsx`: keep `ChatMarkdown`, do not reintroduce a bare `ReactMarkdown` |
| Glass themes (Glass Dark, Glass Navy, Glass Light) and deep accent colors for light themes; no separate theme mode | `docs/design/glass-theme.md` | `web/src/contexts/themes.json` (`glass-*`, `effect`), `web/src/contexts/accents.ts`, `data-effect` / `data-color-theme` in `ThemeContext.applyAll`, the glass block, `--pc-bg-float` and `--pc-on-accent` in `web/src/index.css`, `pc-shell` on page roots, `apps/zerocode/src/generated_themes.rs` | `web/src/contexts/accents.logic.test.ts`, `web/src/contexts/themeStorage.logic.test.ts` | Upstream web changes that add a full-page `bg-pc-base` container, a menu with an inline `--pc-bg-elevated` background, or `text-[#0b1220]` on an accent fill; upstream accent changes in `ThemeContext.tsx` go to `accents.ts`; upstream theme-mode changes are dropped (`glass-theme` R7) |
| Agent temp directory: uploads, channel attachments, ACP/MCP/RPC files, screenshots and tool output under `<temp_dir>/zeroclaw/<agent>/<kind>`, used only when the agent's policy permits it, workspace fallback; dashboard uploads accept images and documents (PDF, Office, OpenDocument, UTF-8 text) by a content whitelist | `docs/design/agent-temp-dir.md` | `crates/zeroclaw-config/src/policy.rs` (`agent_temp_dir`, `prepare_private_dir`, `SecurityPolicy::{agent_file_dir, agent_upload_base}`, `channel_upload_dir`), `Config::channel_workspace_dir`, `classify_upload` in `crates/zeroclaw-gateway/src/api_upload.rs` | `for_agent_grants_only_its_own_tool_output_dir`, `agent_file_dir_uses_a_permitted_private_temp_dir_and_refuses_a_symlink`, `channel_upload_dir_follows_the_recorded_owner`, gateway `api_upload::tests::*` | Upstream writers that join a fixed workspace subdirectory for inbound files; new channels' attachment save sites |
| Tool-name hints (a call to a tool that does not exist is told the closest callable names, on the text-path retry feedback and in the native `Unknown tool` result) and the Qwen3-Coder `<function=…><parameter=…>` tool-call body | `docs/design/tool-name-hints.md` | `crates/zeroclaw-runtime/src/agent/tool_name_hint.rs`; `interpret_chat_response` (`unknown_tool_names`, `InterpretedResponse::unknown_tool_feedback`) in `turn/parse_response.rs`; the `[Tool call parse error]` message in `turn/mod.rs`; `unknown_tool_outcome` + `callable_tool_names` in `agent/tool_execution.rs`; `parse_qwen_function_calls` and `pub fn map_tool_name_alias` in `crates/zeroclaw-tool-call-parser/src/lib.rs` | `tool_name_hint::tests::*`, `text_call_to_an_unknown_tool_feeds_back_the_closest_name`, `qwen_text_call_under_an_alias_runs_on_a_native_tools_provider`, `run_tool_call_loop_names_the_intended_tool_after_a_wrong_name`, `unknown_native_tool_result_names_the_closest_tool`, `parse_tool_calls_handles_qwen_function_parameter_format`, `parse_tool_calls_handles_adjacent_qwen_tool_call_blocks`, `qwen_parameter_values_keep_text_and_admit_json_containers`, `qwen_function_without_closing_tag_is_not_a_call` | Upstream changes to the `<tool_call>` body chain, the known-tool filter, the malformed-protocol retry message, or `unknown_tool_outcome` |
| Tool-call argument streaming: display-only `ToolCallDelta` previews from Anthropic, chat-completions and Responses streams, batched by the runtime, relayed as `tool_call_delta` frames, shown as a tail-only "writing" card in the web chat | `docs/design/tool-call-streaming.md` | `StreamEvent::ToolCallDelta`, `TurnEvent::ToolCallDelta`, `SessionUpdateEvent::ToolCallDelta`; `anthropic.rs` `parse_anthropic_sse_from_reader`, `compatible.rs` `StreamToolCallAccumulator::take_preview`, `openai_codex.rs` `PendingToolCall::take_preview`; `turn/stream_consume.rs` `flush_tool_preview!`; `ws.rs` `tool_call_delta_frame`, `chat_core.rs`; `web/src/lib/toolCallPreview.logic.ts`, `ToolCallPreviewCard.tsx` | `tool_input_streams_as_deltas_before_the_complete_call`, `tool_arguments_stream_as_previews_before_the_complete_call`, `function_call_arguments_stream_as_previews`, `tool_argument_previews_are_batched_and_flushed_before_the_call`, `tool_argument_previews_are_not_sent_without_an_event_sink`, `toolCallPreview.logic.test.ts` | Upstream changes to provider tool-call stream parsing (a re-buffered argument path drops previews silently), to `StreamEvent`/`TurnEvent`/`SessionUpdateEvent`, or to `stream_consume`'s replay flags: a preview must never count as visible output |
| Stream text guard releases a prose bracket while streaming (a bare `{`/`[` candidate that can no longer be JSON, or whose leading JSON value completed as non-protocol, is released and the remainder re-scanned; JSON prefixes, quoted protocol keys, tag and fence candidates stay buffered) | `docs/design/stream-guard-release.md` | `crates/zeroclaw-tool-call-parser/src/stream_guard.rs` (`StreamTextGuard::settled_bare_candidate_boundary`, step 9 of `evaluate_pending`, `rescanning` in `release_through`, `may_open_bracket_tag`, `BARE_CANDIDATE_HOLD_SIGNALS`) | `stream_guard::bare_candidate_release_tests` (zeroclaw-tool-call-parser) | Upstream changes to `StreamTextGuard::{push, evaluate_pending, release_through, finish}` or to `find_incomplete_protocol_candidate_start`: keep the exit, and keep it behind every suppression check |

## Explicitly undecided — not precedent

These entered the tree through the full upstream merge, not through a fork
decision. The maintainer has **not** accepted them as ZeroLite semantics: do
not cite them as precedent, and report any merge that touches them. A fix
cherry-picked inside a cluster (see the pick log) does not make the cluster a
decided feature.

- Upstream context-compression anchor (`#9535` territory, overlapping the
  fork's `#9453` meter work): conflicts with `context-management.md` R6 (no
  summarization) until decided.
- Turn parity over RPC (`#11132`).
- The plugin cluster, including the WASM plugin host in release artifacts.
- The memory cluster, including memory ownership: #11225 (owner kept through
  delegation) and #11266 (owned-session subagent and pipeline memory), which
  entered with the v0.9.0 full merge.
- The OIDC cluster, including dashboard sign-in (#11965, #12233, #12157) and
  zerocode pairing-free OIDC login with saved remote credentials (#12317) and
  their follow-ups.
- Account isolation: principal-unaware tools and SOP execution withheld from
  non-admin principals (#12232), queued session ownership judged by current
  authority (#11234), authority held through session effects (#12239),
  persisted log reads refused to scoped principals (#11326), cron approval and
  authority enforced at the write (#11149).
- Scoped dashboard chat through the core RPC on a shared client, with
  `zeroclaw-rpc-proto` / `zeroclaw-rpc-client` (#12244).
- The runtime composition API: capability-taking turn entry points (#11174).
- The relay-served dashboard (`[relay.dashboard]`, #12270).
- Orphaned remote-session retirement (#11964).
- Config schema version 4 with retired-key migration (#11218) and the
  `[gateway.pairing_dashboard]` pairing limits (#12213).
- The CLI-only build and its install/update path (#11269, #11975, #12111).
  The installer scripts themselves (`install.sh`, `setup.bat`) are stripped
  (`fork-identity.md` R4); the build shape stays undecided.
- The conversation-binding port and channel conversation owner (#11438).
- Cost `warn_at_percent` warnings surfaced as `TurnEvent::BudgetWarning`
  (#11692).
- `relocate` as the default tool-result image policy on OpenAI-compatible
  endpoints (#10502).
- ACP WebChat parity: WebChat policy, accounting and steering over ACP
  (#12651).
- ACP durable session management with its repeatable legacy `gw_*` import
  (#12652); the import is unused by the fork gateway.
  How far the ACP path is from web chat, and what embedding would need, is
  recorded in `docs/design/acp-web-parity.md` (analysis only, no decision).
- Pre-turn tool-elicitation hints behind a default-off flag (#10325).
- OIDC refresh grants: enrollment refresh/revocation requests, sealed grants in
  the certificate ledger, the redeem state machine and the gateway hand-off
  groundwork (#12707 slices 1–3 and 2b, #12986).
- Plugin host-mediated agent wake (`dispatch.wake`, #12440) and the
  observe-only turn-completion WIT world (#12823).
- A foreground delegate's tool calls shown in the parent turn (#11730),
  taken in merge 2026-12-16 (owner decision Q3); its composition with the
  fork's prompt isolation is decided in `delegation-turn.md`, the feature
  itself is not.
- Device OIDC refresh: grant hand-off at enrollment, grants bound to provider
  incarnations, RPC refresh / sign-out / pre-save fencing (#13265, #13286,
  #13378), part of the OIDC cluster.
- The crate extractions of #12697 slices 1d3–1d5 (`zeroclaw-tunnel`;
  `rag` into `zeroclaw-memory`; `cli_input` into `zeroclaw-infra`;
  `verifiable_intent` into `zeroclaw-tools`): structure only.
- Personality files snapshotted per session (#11698). Taken because it is
  consistent with `prompt-cache-prefix.md` R1, but not fork-designed.

## Standing merge decisions

Binding on every merge, on top of `AGENTS.md` (one test command at a time,
`--test-threads=1`, the known shared-state set, no parallel subagents) and
`docs/merge_update_rules.md` (verify per feature by behavior; docs are a
completion criterion). Gateway/channel failures that appear only under
parallel execution are concurrency limits, not flakes to retry away
(`gateway-session.md` R3).

- **Cargo.lock** is resolved per pick against the fork's lock, never copied
  from upstream; only the versions a pick requires change, all other fork
  pins stay.
- **Upstream context-management changes are not taken** (owner decision
  2026-10-27, applied to v0.8.7): a pick that touches context management is
  left unmerged and reported (see `context-management.md`).
- **Removed tests stay removed.** An upstream hunk or a test restore that
  re-adds one is dropped:
  - Tests that need inputs the `zeroclaw-test` image cannot supply (owner
    decision 2026-11-02): the upstream late ToolSearch namespace tests
    (`r5_namespace_tests.rs` `late_tool_search_*`, which need upstream-CI
    fixture receipts) with their test-only `late_tool_search_observer` hooks
    in `tools/mod.rs`, `tools/scoped.rs`, `tools/skill_tool.rs` and
    `skills/mod.rs`, and the `expect`-driven PTY test
    `daemon_feedback_follows_foreground_job_control_transitions`.
  - `acp_session_store::tests::legacy_null_trim_breadcrumb_is_inferred_once_then_recorded`
    (owner decision 2026-11-09): it required inferring a legacy `NULL` trim
    breadcrumb from message text, which contradicts the fork's design
    (provenance is a canonical column, never inferred from text; see
    `trim_breadcrumb_provenance_is_a_canonical_column_not_inferred_from_text`).
  - Detectors and renderer tests of stripped assets (owner decision
    2026-11-18, `fork-identity.md` R4):
    `tests/architecture/{release_workflow,desktop_release,container_release,ci_runner_labels}.rs`
    and the `xtask` generator modules `install_sh`, `setup_bat`, `container`,
    `container_base`, `docker_tags`, `packaging`, `release` with their tests.

## Upstream pick log

One row per decided upstream change outside a full merge. Add a row when a
pick is taken, dropped or left out; a row is precedent for the next merge.

| Merge | Upstream | Outcome | Why / where recorded |
|---|---|---|---|
| v0.8.7 | #11807, #11808, #11809, #11811, #11812, #11814, #11851 | taken | Plugin-host bug/security fixes, on the owner's approval |
| 2026-11-09 | #11848, #12040, #11855 | taken | Later plugin-host fixes, on the owner's approval |
| 2026-11-09 | #11144 (credential-URL scan), #11143 (qdrant time bounds) | taken | Memory hygiene fixes, on the owner's approval |
| 2026-11-09 | #11225 (`c54e002a8`, owner kept through delegation) | dropped | Its production blocks in `agent/agent.rs` (`rebind_memory_tools`) and `tools/delegate.rs` (delegate memory resolution) conflict with fork lines |
| 2026-11-09 | #11266 (`72167d12e`, private subagent/pipeline memory) | dropped | Every conflict block in `agent/agent.rs` (6) and `agent/turn/mod.rs` (12) holds fork lines |
| 2026-11-09 | #11925 (`028c50f5e`, container CA stores) | not taken | Changes Dockerfiles, container CI and their TLS fixtures; the fork publishes no container image, and the Rust side is already on `webpki-roots` 1.0.10 |
| 2026-11-09 | #11901 (gateway connection drain), #11900 (concurrent store open), #11523 (settle turns a killed process left running), #11822 (POSIX command splitting) | taken | Hardening; no fork semantics touched (`gateway-session.md` rows 8–9) |
| 2026-11-09 | #11507 (`fcc23a22f`) | reported, left out | Rewrites the turn loop in `agent/turn/mod.rs` where the fork's in-turn context guard lives, and writes the fork's trim breadcrumb |
| 2026-11-09 | #12114 (X-Forwarded-For rate-limit key), #12177 (MCP tool listing sorted by name, under `prompt-cache-prefix.md` R2), #11559 (bubblewrap rejection reasons), #11656 (configured `firejail_args` applied), #11400 (model cache replaced while a reader holds it, Windows), #11398 (JSONL session rewrite replaced while a reader holds it, Windows) | taken | Class (a) security/Windows fixes |
| v0.9.0 | `c47322131..6c78ba59b`, 203 commits | merged in full except the rows below | Full merge of tag `v0.9.0` (owner decision 2026-11-12, D1): new upstream semantics with no fork precedent enter as undecided (see above) |
| v0.9.0 | #11297 (keep_tool_context_turns tool-context collapse) | left out | Reverted before the merge; standing decision 2026-10-27, `context-management.md` R1/R6/R8, divergence #10 |
| v0.9.0 | #9579 (built-in `zeroclaw-docs` skill) | left out | Reverted before the merge; owner decision 2026-11-12 (D3), `prompt-cache-prefix.md` |
| v0.9.0 | #11507 (repeated tool-failure containment) | taken | Owner decision 2026-11-12 (D4); the mid-turn correction rides the `[Tool results]` carrier, `delegation-turn.md` R6. Supersedes the 2026-11-09 "reported, left out" row |
| v0.9.0 | #11578 (overflow breakdown on `ContextWindowExceeded`) | taken as diagnostics | Owner decision 2026-11-12 (D5); `estimated_tokens` stays the fork's decided number, `context-management.md` §2 |
| v0.9.0 | #11174, #11225, #11266, #11965 (whole), #11925 | taken | Entered with the full merge. Supersede the 2026-11-09 "not taken" / "dropped" rows and the #11965 "TLS hunk only" pick, which recorded pick conflicts or pick value, not refusals |
| v0.9.0 | #11591, #11329, #11141, #12243, #11268, #12365, #12364, #12327, #12328, #12329, #11840, #12370, #12019, #12079, #12380, #11686 (`docs/book` sides); #11832, #11927, #11854, #11833, #11941, #11988, #11976, #11270, #12219, #12161, #12253, #12321, #11967 (workflow sides) | docs-site / workflow sides dropped | `fork-identity.md` R2/R3; code-level parts (doc comments, helper scripts, `deny.toml` / `.cargo/audit.toml` entries) taken |
| v0.9.0 | #12011, #12377, #11841, #11639, #11415, #12084 | version, changelog, README, `CLAUDE.md` sides dropped | `fork-identity.md` R1; fork version stays 1.3.3 |
| v0.9.0 | #11933 (chat header on narrow layouts) | layout hunks skipped | `webui.md` #9; the fork's 320px header stays |
| v0.9.0 | #11863, #11974 | hunks on removed tests dropped | "Removed tests stay removed" (late ToolSearch tests and `late_tool_search_observer` hooks; the PTY job-control test and its helpers) |
| v0.9.0 | #11218 | `context_compression` / `summary_model` hunks skipped | `context-management.md` §1 #9; the retired-key migration itself is taken |
| v0.9.0 | #11801 (drop wall-clock date from channel and agent prompts) | conflict hunks skipped | Locked decision #1: the fork already injects no wall-clock; upstream's strip helpers and per-message timestamp prefix stay out |
| v0.9.0 | #11438 `channel_history_cap` | adapted | Reads the retired `max_history_messages` upstream; the fork returns `MAX_CHANNEL_HISTORY` (`context-management.md` §1 #3) |
| v0.9.0 | #11234/#12239 SQLite overrides (`load_with_timestamps`, `rewrite_messages`, `replace_conversation_state`) | left out | The fork owns the transcript schema (`session-search.md` R3); authorized effects write through the fork writers |
| v0.9.0 | #12213 hand-built gateway/daemon pairing guards | adapted | Guards are built `from_gateway_config(..).with_live_limits(..)` so the master code is carried (`master-pair-code.md` R3) |
| v0.9.0 | #12111 `zeroclaw update --standard` | disabled | `fork-identity.md` R1/R2: self-update stays off on fork builds |
| v0.9.0 | `crates/zeroclaw-runtime/AGENTS.md` exception table (#11980, #11963, #12274, #12295, #12297, #12342 and the rows the fork table lagged) | taken, two rows left out | The manual-compaction row stays removed (`context-management.md` R7); the `zeroclaw-docs` row is left out with #9579 |
| v0.9.0 | #11174 test `skill_review_routes_vision_through_the_turns_binding` | adapted | Collides with fork `dadf41301` (carried-over images keep the selected model); owner ruling 2026-11-12: fork behavior kept, test pins it (`provider-compat.md` #10) |
| v0.9.0 | Upstream checks meeting fork behavior: `builtin_selection_boundary` fixture, `direct_cli_terminal_completion` semantic-empty request count, `runtime-composition-consumer` retained edges, the master-recovery banner line | adapted | Fork `session_search` in the built-in set; one R5 nudge before the semantic-empty failure (`delegation-turn.md` R5); `zeroclaw-context` recorded as a retained runtime edge; banner line `i18n-exempt` |
| 2026-11-18 | Upstream distribution and community assets (containers, package-manager manifests, installers, desktop app, `.github` community config, CI/release/triage scripts, Pi deploy kit) | stripped | Owner decision 2026-11-18, `fork-identity.md` R4; `firmware/` kept as a compile-time input of `zeroclaw-hardware` |
| 2026-12 | `681e181dc..8a44ee787` (477 commits, upstream master 2026-12-10) | merged in full except the rows below | Full merge (owner decision O1, 2026-12-10); new upstream semantics with no fork precedent enter as undecided (see above). Skip log in the merge commit `fd2f41f6b` |
| 2026-12 | #12506 (request-time tool-context collapse, ratio projection) | left out | `context-management.md` §1 #10/#11 |
| 2026-12 | #12488 (delegated task stamped with the current time) | left out | Locked decision "No runtime wall-clock injection", `context-management.md` §1 #12 |
| 2026-12 | #12056 (identity sections first in direct-path prompts) | not taken | Owner decision O2; `prompt-cache-prefix.md` |
| 2026-12 | #12074 (web/WS meter hunks), #12745 (meter cells), #12741 (`agentChatScroll.ts`), #12898/#12908 (`?q=` prefill), #12515 (`displayMessageText`) | left out | `webui.md` merge notes; `context-meter.md` |
| 2026-12 | #12269, #12635 (browser voice in chat) | web side not taken | Owner decision O3: composer voice, voice settings and their web modules removed; gateway endpoints that merged cleanly stay |
| 2026-12 | #12812, #12841 (legacy trim-breadcrumb inference) | left out | Provenance is a canonical column, never inferred from text (removed-test decision 2026-11-09) |
| 2026-12 | #11897 `vector_live` strict-session branch | left out | `memory-cjk-recall.md` R7; its embedding fallback is taken |
| 2026-12 | #12591 Codex default instructions in the shared Responses builder | left out | `provider-compat.md` row 23 |
| 2026-12 | #12471, #12726 (`zeroclaw-buildinfo`) | dropped with the crate | Owner decision O4, `fork-identity.md` R4 |
| 2026-12 | #13131 (max-iteration summary detection) | adapted | Carrier-aware detection, `delegation-turn.md` R6 |
| 2026-12 | #12379 (configured Anthropic `output_config`) | adapted | Per-turn effort wins, `provider-compat.md` row 24 |
| 2026-12 | #13137 (`WebSearchProvider` in `zeroclaw-config`) | adapted | DeepSeek added, `provider-compat.md` row 25 |
| 2026-12 | #11994 (`ShellGrammar`) | adapted | Fork `CommandDenial` API on the grammar, `command-denial-reasons.md`, `denied-commands.md` |
| 2026-12 | #12424, #12949/#12151 | adapted | Directory/encoding refusals and symlink/access checks taken around R1/R5, `bounded-file-io.md` |
| 2026-12 | #12226 (glob_search reports other roots) | adapted | Absolute paths on both backends, `search-tools.md` |
| 2026-12 | #11456, #12398 (`run_shell_command`, memory watchdog, exit label) | adapted | Fork capture body, `tool-output-spill.md` |
| 2026-12 | #13017 (`zeroclaw_infra::truncate`) | adapted | Truncation stays in `agent/history.rs`; the redact move is taken, `tool-output-spill.md` |
| 2026-12 | #12650 (shared `UsageFold`) | adapted | Extended with `last_effective_context_window` for RPC; the gateway keeps its fold (`note_trim`), `context-meter.md` |
| 2026-12 | #12707 slices, #12986, #12440, #12823, #12652, #12651, #10325, #12697 (crate extractions `zeroclaw-i18n`, `-observability`, `-security`, `-service`) | taken as undecided | Entered with the full merge; see "Explicitly undecided" (the crate extractions are structure only) |
| 2026-12 | Open PR #12553 (credential scrub patterns) | ported | Owner decision O5 |
| 2026-12 | Open PR #12387 (firejail `--` before the command) | ported | O5; now in `crates/zeroclaw-security` |
| 2026-12 | Open PR #12937 (no shell startup files; startup files forbidden) | ported | O5; `denied-commands.md` |
| 2026-12 | Open PR #12878 (MCP stdio env cleared to the shell baseline) | ported | O5; the fork spawn keeps `working_dir` |
| 2026-12 | Open PR #13120 (glob_search `~/` and drive-letter patterns gated) | ported | O5; `search-tools.md` |
| 2026-12 | Open PR #12822 (`approved` removed from schedule/cron schemas) | ported | O5; one-time prompt-prefix change, `prompt-cache-prefix.md` |
| 2026-12 | Open PR #12061 (evict poisoned MCP connections; redirects not followed) | ported | O5; the Parallel search redirect test now pins `client_error, http=307` |
| 2026-12 | Open PR #12859 (SQLite retention ages as instants) | ported | O5 |
| 2026-12 | Open PR #12720 (recall time bounds as instants) | ported | O5; time predicates only, `memory-cjk-recall.md` |
| 2026-12 | Open PR #12389 (memory CLI output sanitized) | ported | O5 |
| 2026-12 | Open PR #11767 (quota-exhausted 429 fails fast) | ported | O5 |
| 2026-12 | Open PR #13140 (web_search 429 hint) | ported | O5; DeepSeek route kept |
| 2026-12 | Open PR #13135 (web_fetch per-hop redirect validation) | ported | O5; `cap_tool_text` kept, `tool-output-spill.md` |
| 2026-12 | Open PR #12764 (`models set` refreshes `context_window`) | ported | O5 |
| 2026-12 | Open PR #12241 (deferred lists independent of activation) | ported | O5; fork sort and untrusted tag kept, `prompt-cache-prefix.md` |
| 2026-12 | Open PR #12979 (Stop settles a stale running row; terminal state retry) | ported | O5; fork SQLite writers, `gateway-session.md` |
| 2026-12 | Open PR #12231 (child loops do not inherit `TOOL_PROTOCOL_PROMPTS`) | ported | O5; `delegation-turn.md` |
| 2026-12 | Open PR #13002 (tool trace payloads follow the tool I/O policy) | ported | O5 |
| 2026-12 | Open PR #12220 (reap a returned command's background process group) | ported | O5; new `[shell_tool] reap_background_on_return = true`, `reap_grace_secs = 2`; shell tool only, skill commands not swept |
| 2026-12 | Open PR #12322 (rusqlite 0.41.1, libsqlite3-sys 0.39.1, matrix-sdk 0.20.0) | ported | O5; RUSTSEC-2026-0459 waiver removed; the matrix-sdk waivers (proc-macro-error2, bitmaps, anymap2) dropped because 0.20 no longer resolves them; `zeroclaw-security` bumped with the rest |
| 2026-12-16 | `8a44ee787..671b530dc` (74 commits, upstream master 2026-12-16) | merged in full except the rows below | Plan reviewed 2026-12-16; left-out PRs were reverted on a side branch before the merge, so the merge commit's second parent is upstream `671b530dc` |
| 2026-12-16 | #13174 (generated conversation titles) | left out | Owner decision Q1; `session-search.md` R3, `webui.md` |
| 2026-12-16 | #12886 (`ask_user` / `escalate_to_human` over `request_answer` on `/ws/chat`) | left out | Owner decision Q2; `web-ask-user.md` R1/R4 |
| 2026-12-16 | #11730 (delegate tool calls in the parent turn) | taken, composed | Owner decision Q3; `delegation-turn.md` |
| 2026-12-16 | #13151, #13203 (built-in skills switch) | left out | No built-in skills in the fork (#9579, D3); `read-skill-bundle-fallback.md` |
| 2026-12-16 | #13221 (`/agent/<alias>/new`) | left out | Builds on the left-out `?q=` prefill; `webui.md` |
| 2026-12-16 | #13120, #13135, #13140 | fork ports kept | Already ported (O5); upstream sides of `glob_search.rs` and `web_fetch.rs` dropped as duplicates |
| 2026-12-16 | #13117, #13256, #13189, #13236 | adapted | Beside DeepSeek / ahead of the shared reasoning check, `provider-compat.md` |
| 2026-12-16 | #13146 (summary-compaction exception row) | left out | `context-management.md` R7, row 13 |
| 2026-12-16 | #13302 (v0.9.1), `CHANGELOG-next.md`, docs-site, workflow, installer, packaging sides (#13343, #13409, #13341, #13306, #13245, #13202, #13195, #13194, #12953, #13257, #12870) | dropped | `fork-identity.md` R1–R4 |
