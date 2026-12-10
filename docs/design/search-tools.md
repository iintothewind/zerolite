# Search tool subprocess bounds

> **Status: specification.** This page defines how ZeroLite's
> `content_search` and `glob_search` bound the work of their search
> subprocesses: output is read line by line, the child is killed once the
> result limit is reached, and every backend has a 30 s deadline. For the
> merge rule, see `docs/merge_update_rules.md`. Decisions here are precedent:
> cite them as `search-tools #N` in merge reports.

## Decision record: why this shape

- **R1 — Stop the child at the result limit.** `content_search` reads
  `rg`/`grep` stdout line by line (`run_line_process`) and feeds each line to
  `LineCollector`; once `max_results` is reached the child is killed and
  reaped. The runtime's tool-result truncation runs after the tool returns,
  so it bounds what the model sees but not the tool's memory: before this, a
  broad pattern (`rg e` over 3.3 GB) buffered ~528 MB of stdout plus a lossy
  copy, then kept 1000 lines. The result text is unchanged.
- **R2 — Children never outlive the call.** `run_line_process` spawns with
  `kill_on_drop(true)`, kills on timeout and on early stop, drains stderr to
  EOF in a task (keeping the first 4 KiB for error messages) so a chatty
  child cannot block on a full pipe, and runs with a cleared environment
  (`PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE` only).
- **R3 — `glob_search` never walks on a runtime worker, and has a deadline.**
  With `fdfind` (else `fd`) on `PATH` on a non-Windows host it runs fd
  through `run_line_process`; otherwise the `glob` crate walk runs in
  `spawn_blocking` with a deadline checked per entry and a 30 s timeout on
  the join.
- **R4 — fd returns the same set as the `glob` walk.** The literal leading
  components of the pattern become fd's search root (missing root → no
  matches, as with `glob`), and `--max-depth` is the remaining component
  count unless a component contains `**`. Flags:
  `--glob --full-path` (`*` does not cross `/`), `--hidden --no-ignore`
  (`glob` includes dotfiles and gitignored files), `--follow` (`glob`
  descends symlinked directories), `--case-sensitive` (`glob`'s default),
  `--absolute-path --type f --color never`. Every fd line goes through the
  same `accept_entry` check as the `glob` walk (canonicalize, readable root,
  not a directory, workspace-relative). Exit 2 (usage error) fails the call;
  exit 1 (runtime errors such as unreadable directories) keeps the results,
  as `glob` skips unreadable entries.
- **R5 — Windows uses the internal backend.** fd on Windows would need the
  verbatim-path handling `content_search` carries for grep
  (`strip_verbatim_prefix`, `effective_search_backend`); not worth it.
- **R6 — Known fd differences, accepted.** fd's glob accepts `{a,b}`
  alternation where `glob` treats `{` literally. With more than 1000 matches
  fd returns an unordered-walk subset (sorted on output) instead of the
  alphabetically first 1000; the truncation note still shows, so the agent
  narrows the pattern. A trailing `**` (`sub/**`) matches only directories
  in `glob`, so it returns no files; the fd backend short-circuits it to the
  same empty result rather than listing the subtree.
- **R7 — Review items not adopted.** `--max-filesize`, `--max-count` and
  `--json` were proposed for the external backends and rejected: the early
  stop already bounds output, a file-size cap would silently hide matches in
  large files, `--max-count` changes per-file semantics, and `--json` would
  multiply bytes per line for no change in the result.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `content_search` collects all `rg`/`grep` stdout with `Command::output()`, then keeps `max_results` lines | Streamed through `LineCollector`; child killed at the limit | R1 |
| 2 | Timed-out search child keeps running (`kill_on_drop` false) | Killed and reaped on timeout, early stop, and drop | R2 |
| 3 | `glob_search` walks with the `glob` crate on the async worker, no deadline | fd subprocess, else `spawn_blocking` walk; 30 s deadline either way | R3, R4 |

## Merge notes

- **Verify post-merge by behavior:** a `content_search` with a broad pattern
  over a large tree returns the `showing first N results` note without a
  memory spike; `glob_search` gives identical output on the fd and internal
  backends.
- **Code anchors:** `crates/zeroclaw-tools/src/search_process.rs`
  (`run_line_process`); `crates/zeroclaw-tools/src/content_search.rs`
  (`LineCollector`, `execute_external_search`);
  `crates/zeroclaw-tools/src/glob_search.rs` (`GlobBackend`, `fd_plan`,
  `run_fd_glob`, `run_internal_glob`, `accept_entry`).
- **Tests that must survive:** `run_line_process_stops_and_kills_on_false`,
  `run_line_process_times_out`,
  `run_line_process_reports_exit_code_and_stderr`,
  `run_line_process_strips_crlf`,
  `line_collector_content_counts_match_lines_only`,
  `content_search_external_backend_stops_at_max_results`,
  `glob_search_fd_backend_matches_internal_backend`,
  `glob_search_fd_backend_stops_at_max_results`,
  `glob_search_internal_backend_reports_expired_deadline`,
  `fd_plan_splits_literal_root_and_depth`.
- **Merge 2026-12 (upstream `8a44ee787`):** #12226 ported into
  `accept_entry`: a match under the workspace is reported workspace-relative,
  a match under another readable root (read-only roots, an absolute pattern the
  policy accepts) is reported as its absolute canonical path instead of being
  dropped — identically on both backends
  (`glob_search_reports_read_only_root_files_absolute_on_both_backends`).
  Ported #13120: `~/` and drive-letter patterns are resolved before the
  allowed-root gate, and the resolved pattern feeds both backends.

## Sources

- Code review gist `iintothewind/fd3fa5378cbfd84e326741fe9956ad79`
  (unbounded backend output, blocking `glob_search`).
- Measurements on the production host (aarch64, 2 cores, rg 15.1.0,
  fdfind 10.3.0): `rg e` over 3.3 GB writes 528 MB of stdout in 1.2 s.
- Owner decision: fd parity flags over gitignore-aware results, so both
  backends return the same set.
