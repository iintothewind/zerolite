# Shell command denylist

> **Status: specification.** This page defines
> `risk_profiles.<alias>.denied_commands`: a per-risk-profile list of shell
> commands that are refused even when `allowed_commands` permits them. For the
> merge rule, see `docs/merge_update_rules.md`. Decisions here are precedent:
> cite them as `denied-commands #N` in merge reports.

```toml
[risk_profiles.yolo]
denied_commands = ["docker pull*", "apt*", "pip*"]
```

## Decision record: why this shape

- **R1 — One enforcement point, ahead of every allow path.**
  `SecurityPolicy::validate_command_execution_for_shell` calls
  `check_denied_commands` right after the no-shell check, before Windows path
  confinement and the allowlist. Every runtime shell path (shell tool, skill
  tool, cron) goes through it. A match wins over `allowed_commands` (including
  `"*"`), over the yolo escape hatch (`"*"` + `block_high_risk_commands =
  false`), over `approved = true`, and over any autonomy level.
  `is_command_allowed*` is not changed.
- **R2 — Matched line.** Each simple command is rendered as
  `<executable basename> <args…>`, joined by single spaces and ASCII-lowercased
  (quotes, leading `VAR=x` assignments and redirections removed by the
  existing normalizer; `.exe`/`.cmd`/`.bat` stripped on Windows dialects).
  Matching is case-insensitive and cannot be made case-sensitive.
- **R3 — Wildcards and the word-prefix rule.** `*` matches any run of
  characters, spaces included; `?` one character. An entry also matches when
  it covers a leading whole-word prefix (`p` or `p + " *"`), so `docker pull`
  blocks `docker pull nginx`, and `docker` blocks every docker command but not
  `dockerd`.
- **R4 — Look-through.** Segments come from the existing splitter (`;`, `|`,
  `||`, `&&`, newline, and under POSIX `$(…)`, backticks, `<(…)`, `>(…)`,
  `( … )`); PowerShell uses its bounded pipeline grammar. Wrappers (`sudo`,
  `doas`, `env`, `command`, `exec`, `nohup`, `nice`, `ionice`, `time`,
  `timeout`, `stdbuf`, `xargs`, `setsid`, `busybox`) are looked through by
  checking every trailing suffix of the command instead of modelling each
  wrapper's options; accepted false positive: a later argument that itself
  matches (`xargs grep pip` under `pip*`). `sh`/`bash`/… `-c <script>`, `eval
  …`, and (WindowsCmd) `cmd /c|/k …` are re-parsed, up to nesting depth 4;
  deeper nesting is refused.
- **R5 — Fail closed only when configured.** An input the splitter or the
  PowerShell grammar cannot read is refused when the list is non-empty; an
  empty list changes nothing.
- **R6 — Children keep parent entries.** `ensure_no_escalation_beyond`
  requires every parent entry to appear in the child's list (trimmed,
  case-insensitive), the same direction as `forbidden_paths`
  (`EscalationViolation::DeniedCommandDroppedByChild`).
- **R7 — Best effort, not a boundary.** Commands launched from scripts on
  disk or from interpreters (`python -c "subprocess…"`) are not seen. The list
  stops the model's direct use and its common retries.
- **R8 — Validation.** `Config::validate` rejects blank entries
  (`risk_profiles.<alias>.denied_commands[i] is empty`).

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `validate_command_execution_for_shell` starts with path confinement and the allowlist | Denylist check first | R1 |
| 2 | `RiskProfileConfig` has no `denied_commands` | Field after `allowed_commands`; presets set it empty | R2–R3 |
| 3 | Exhaustive `SecurityPolicy` literals (`Default`, `from_profiles`) | Carry `denied_commands` | R1 |
| 4 | `EscalationViolation` | Extra `DeniedCommandDroppedByChild` variant + Display arm | R6 |

## Merge notes

- **Verify post-merge by behavior:** under a yolo profile with
  `denied_commands = ["docker pull*"]`, `docker pull x` and
  `bash -c "docker pull x"` are refused and `docker ps` runs.
- **Code anchors:** `crates/zeroclaw-config/src/schema.rs`
  (`RiskProfileConfig::denied_commands`, `Config::validate` risk-profile
  loop); `crates/zeroclaw-config/src/policy.rs`
  (`SecurityPolicy::check_denied_commands`, `denied_command_in`,
  `denied_command_in_words`, `denied_simple_command`, `wildcard_match`,
  `EscalationViolation::DeniedCommandDroppedByChild`);
  `crates/zeroclaw-config/src/presets.rs`.
- **Tests that must survive:** `denied_commands_block_direct_and_wrapped_forms`,
  `denied_commands_leave_other_commands_allowed`,
  `denied_commands_plain_entries_match_whole_word_prefixes`,
  `denied_commands_empty_list_changes_nothing`,
  `denied_commands_win_over_explicit_allow_and_approval`,
  `denied_commands_refuse_excessive_nesting`,
  `denied_wildcard_match_semantics`,
  `denied_commands_child_must_keep_parent_entries` (policy.rs);
  `validate_rejects_blank_denied_command` (schema.rs).
- **Merge 2026-12 (upstream `8a44ee787`):** the denylist splits segments
  with upstream's `ShellGrammar` (#11994):
  `denied_command_in(…, shell: impl Into<ShellGrammar>, …)`, the same
  splitter the allowlist uses. Ported #12937 adds the shell startup files
  (`~/.bashrc`, `~/.profile`, `~/.zshenv`, …) to the default
  `forbidden_paths` and runs bash as `--noprofile --norc -c`, zsh as `-f -c`.
- The system prompt's mention of `forbidden_commands`
  (`agent/system_prompt.rs`) is left as is (prompt-cache prefix).
