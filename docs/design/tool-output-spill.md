# Tool output spill and honest truncation markers

> **Status: specification.** This page defines what happens to tool output
> that exceeds a budget: the runtime's head/tail cut writes the full output to
> a file the agent can read back, and every cut states exact sizes. For the
> merge rule, see `docs/merge_update_rules.md`. Decisions here are precedent:
> cite them as `tool-output-spill #N` in merge reports.

## Decision record: why this shape

- **R1 — The runtime cut spills, it does not discard.** When
  `truncate_tool_result_with_metadata` drops the middle of a tool result to
  fit `max_tool_result_chars`, `collect_tool_results` writes the full output
  (already credential-scrubbed by `execute_one_tool`) to a file first. The
  marker reads
  `[... E bytes omitted (T bytes, L lines total); full output: PATH — read it with file_read offset=N]`,
  where `N` is the first line the head did not show (`str::lines()`
  numbering, the same as `file_read`). If the spill fails the marker keeps
  the exact sizes without a path, a `tool_output_spill_failed` warning is
  logged, and the turn continues.
- **R2 — The cut is line-aligned and byte-exact.** The head ends on a line end
  and the tail starts on a line start, giving up at most half of either side's
  budget so one huge line still keeps its share. Counts are bytes and say so;
  the old marker called bytes "characters". The tiny-budget overlap branch
  keeps its plain prefix cut with no marker.
- **R3 — Where spills go.** First choice is
  `<temp_dir>/zeroclaw/<alias>/tool-output` (`tool_output_spill_dir`, the
  `tool-output/` kind of the agent temp directory, `agent-temp-dir.md`; the
  alias keeps only `[A-Za-z0-9_-]`, everything else becomes `_`). Fallback is
  `<agent workspace>/tool-output/`, which gets a `.gitignore` of `*`. A
  directory is used only when it is a real directory (not a symlink) owned by
  the daemon's effective uid, set to 0700, and readable under the agent's
  `SecurityPolicy`; files are created `create_new` with mode 0600. A spill
  never points the model at a path `file_read` would refuse.
- **R4 — Each agent reads only its own spills.** `SecurityPolicy::for_agent`
  adds the agent's spill directory to `allowed_roots_read_only`. That root is
  deeper than a `/tmp` `forbidden_paths` entry, so deny-before-allow lets it
  through, and it never covers another agent's directory.
- **R5 — Retention is a 7-day sweep on write.** Before each spill, `.txt`
  files older than 7 days in the chosen directory are removed. Sweep errors
  are ignored.
- **R6 — No knob.** Spill is always on whenever the runtime cuts.
  `max_tool_result_chars = 0` already means no runtime cut, so nothing spills.
- **R7 — Tool caps state the cap and the total.** A tool that cuts its own
  output appends `tool_cap_note` / `cap_tool_text` (`zeroclaw_api::tool`):
  `[<subject> cut at the <cap>-byte tool limit; <total> bytes total]`, or
  `…; source is larger, total unknown]` when the tool stopped reading early
  (HTTP bodies with no identity `Content-Length`, shell streams still open
  after exit). `shell` counts every byte its drain reads, so its total is
  exact. HTTP tools use `identity_content_length` and never reqwest's
  `content_length`.
- **R8 — Out of scope.** A combined lines + bytes limit, and a per-line cap for
  `content_search`.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `truncate_tool_result_with_metadata(output, max_chars)` cuts at char boundaries with `[... N characters truncated ...]` | Takes a `spill` closure; line-aligned cut; byte/line totals and the spill path in the marker | R1, R2 |
| 2 | `collect_tool_results` has no spill parameter | Takes `Option<&ToolOutputSpill>` after `max_tool_result_chars`; `run_tool_call_loop_impl` builds it from `security` and `agent_alias` | R1, R3 |
| 3 | `SecurityPolicy::for_agent` grants no temp-dir root | Adds `tool_output_spill_dir(alias)` to `allowed_roots_read_only` | R4 |
| 4 | Fixed tool markers (`[output truncated at 1MB]`, `[Response truncated due to size limit]`, `[output truncated]`, `[Output truncated: exceeded 1 MB limit]`) in `shell`, `skill_tool`, `skill_http`, `google_workspace`, the coding CLIs, `content_search`, `http_request`, `web_fetch`, `text_browser` | `tool_cap_note` / `cap_tool_text` with the cap and an exact or unknown total | R7 |

## Merge notes

- An upstream tool that adds its own cap should use `cap_tool_text`, not a new
  fixed marker.
- **Verify post-merge by behavior:** an over-budget result's marker names a
  file whose content equals the full output, and `file_read` at the marker's
  offset returns the first omitted line
  (`an_over_budget_result_is_readable_through_file_read`).
- **Merge 2026-12 (upstream `8a44ee787`):** #13017 moved tool-result
  truncation into a new `zeroclaw_infra::truncate`; the fork keeps R1/R2 in
  `agent/history.rs` (`truncate_tool_result_with_metadata(output, max_chars,
  spill)`) and the upstream module is removed (its only consumer was the
  re-export). The shell and skill tools share upstream's
  `run_shell_command`, whose body is the fork capture with `tool_cap_note`
  totals (`run_shell_command_reports_exit_status_and_keeps_exact_cap_totals`);
  its timeout/memory-kill path returns the capped partial output. `gemini_cli`
  was deleted upstream (#12678) and leaves the R7 list. Ported #13135 keeps
  `cap_tool_text` / `identity_content_length` in `web_fetch`.

## Sources

- <https://gist.github.com/7864be3ec48a14fcfbc2515202691776> —
  `zerolite_evaluation.md` § "CR-1 — proposed design".
