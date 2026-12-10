# Command-denial reasons

> **Status: specification.** This page defines the reason text the shell
> allowlist gate returns when it refuses a command. For the merge rule, see
> `docs/merge_update_rules.md`. Decisions here are precedent: cite them as
> `command-denial-reasons #N` in merge reports.

```text
Command not allowed by security policy: `python3` is allowed, but inline code (`-c`) and module execution (`-m`) is blocked; write the code to a script file in the workspace with file_write and run the script by path. Command: python3 -c 'print(1)'
```

## Decision record: why this shape

- **R1 — Stable prefix.** Every allowlist refusal still starts with
  `Command not allowed by security policy`. Callers and tests match on that
  prefix with `contains`; it must not change.
- **R2 — Reason first, command last.** The message is
  `Command not allowed by security policy: {reason}. Command: {command}`.
  Commands can be multi-line (heredocs); a trailing reason could fall out of
  view behind them.
- **R3 — The reason separates "not allowlisted" from "allowed, but this form
  is blocked".** A `NotAllowlisted` refusal says only a configuration change
  can permit the command. An `Argument` refusal names the command as allowed,
  the blocked rule, and a hint toward a permitted form (for `python`/`node`:
  write a script file and run it by path, which the policy already allows).
  The model can switch forms in the second case and should stop retrying in
  the first.
- **R4 — One typed reason per rule.** `CommandDenial` (policy.rs) has one
  variant per gate: `NoShell`, `ReadOnly`, `Empty`, `Unparseable`,
  `ShellExpansion`, `FileRedirect`, `BackgroundAmpersand`,
  `LeadingEnvAssignment`, `NotAllowlisted(base)`,
  `PowerShellDynamicExecutable`, `PowerShellBatchFile`,
  `PowerShellProviderArgument`, `Argument { command, rule, hint }`. Its
  `Display` is the model-facing text. The predicates and their order are the
  upstream ones unchanged; only the return type changed (the combined
  ambiguous-redirection / leading-env-assignment check is split so each
  reports its own reason).
- **R5 — Bool wrappers kept.** `is_command_allowed` and
  `is_command_allowed_for_shell` keep their signatures and return
  `check_command_allowed_for_grammar(..).is_ok()`, so their callers are
  untouched. `is_command_explicitly_allowed_for_shell` is unrelated.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `validate_command_execution_for_shell` returns `Command not allowed by security policy: {command}` | Reason-first message from `check_command_allowed_for_grammar` | R1–R2 |
| 2 | `is_args_safe(..) -> bool` | `args_denial(..) -> Option<CommandDenial>`, same predicates | R3–R4 |
| 3 | `is_posix_like_command_allowed` / `is_simple_powershell_command_allowed` return `bool` | `check_posix_like_command` / `check_powershell_command` return `Result<(), CommandDenial>` | R4 |
| 4 | `is_command_allowed_for_shell` holds the dialect `match` | The match lives in `check_command_allowed_for_grammar`; the bool fn wraps it | R5 |

## Merge notes

- **Upstream changes to a gate predicate** (a new blocked argument, a new
  grammar rule): carry the predicate into the matching `check_*` /
  `args_denial` arm and give it a `CommandDenial` reason; a new
  `args_denial` command needs a `rule` and a `hint`.
- **Merge 2026-12 (upstream `8a44ee787`):** #11994 replaced the shell
  dialect with `ShellGrammar`. The fork entry point is now
  `check_command_allowed_for_grammar(command, shell: ShellGrammar) ->
  Result<(), CommandDenial>` and `check_posix_like_command(command, shell)`;
  the bool wrappers and the reason-first message are unchanged. #12778
  (`allowed_commands` parsed once) is carried into the `check_*` path. Ported
  #12822 changed the approval refusal to `Command requires explicit approval
  from an operator (<risk> operation)`; it is not a `CommandDenial`.
- **Verify post-merge by behavior:** with `allowed_commands = ["python3",
  "git", "ls"]`, `python3 -c 'print(1)'` reports the script-file hint,
  `curl x` reports `` `curl` is not in allowed_commands ``, and
  `python3 script.py` is allowed.
- **Code anchors:** `crates/zeroclaw-config/src/policy.rs` (`CommandDenial`,
  `SecurityPolicy::validate_command_execution_for_shell`,
  `check_command_allowed_for_grammar`, `check_posix_like_command`,
  `check_powershell_command`, `args_denial`).
- **Tests that must survive:**
  `command_denial_reasons_distinguish_allowlist_from_argument_form`
  (policy.rs) and every `contains("Command not allowed by security policy")`
  assertion (policy.rs, `zeroclaw-runtime` `tools/shell.rs`,
  `agent/loop_.rs`).
