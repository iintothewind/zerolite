# AGENTS.md

## Principles

1. Follow the user's goal, not the literal request.
2. Prefer simple, maintainable, low-lifecycle-cost solutions.
3. Establish goals, constraints, facts, and acceptance criteria first.
4. Verify important claims; separate facts, inferences, assumptions, and uncertainty.
5. Correct critical false premises before proceeding.
6. Requirements → research → plan → approval → execution. No writes before the approved plan.
7. If new evidence invalidates the plan, stop and revise it.
8. Act directly; explain only when analysis affects the result.
9. Discuss in Chinese; repository artifacts in English.

## Where things are

- Fork features and their decisions: `docs/feature_list.md` → one design
  doc per feature in `docs/design/`.
- Upstream merge (rare, long): `docs/merge_update_rules.md`. Read it before
  touching upstream code; do not deviate from it during a merge.
- Release: `docs/maintainers/build-cli-binaries.md` § Release checklist.
- Local build and deploy: `docs/maintainers/build-cli-local.md`.

## Hard constraints (do not work around these)

- Every `cargo test` / `cargo fmt` / `cargo clippy` run uses this repo's own
  toolchain image, `zeroclaw-test`, built from
  `scripts/dev/test-image.Dockerfile`. Plain `rust:1-bookworm` carries no
  rustfmt or clippy component, so `cargo fmt --check` dies there with
  "'rustfmt' is not installed for the toolchain". Rebuild the image after a
  toolchain bump:
  `docker build -f scripts/dev/test-image.Dockerfile -t zeroclaw-test .`
  Run them through `scripts/dev/test-workspace.sh <cargo args>` (for the
  release gate, `--gate`: it tests the committed tree). Cargo's target dir
  and cargo home depend on the host: native Linux and a WSL repo on ext4
  keep `target-docker/` and `$TMPDIR/zc-cargo-home`; Windows, a WSL repo
  under `/mnt/<drive>` and macOS use the Docker volumes
  `zeroclaw-test-target` / `zeroclaw-cargo-home`, because a bind mount into
  the Docker VM is ~200x slower on small files (`zc_cargo_store`,
  `scripts/dev/lib/host-env.sh`).
- One cargo test command at a time. Test runs share the target dir and
  the cargo lock; parallel runs block each other for hours while producing
  no output. The script refuses a second run.
- Run cargo tests with `-- --test-threads=1`. Known shared-state set —
  failures here under parallelism that pass alone are harness artefacts,
  re-run alone to confirm: `zeroclaw-providers` —
  `openai::tests::responses_model_listing_carries_header_only_profile_and_surfaces_auth_failure`,
  `openai::tests::responses_provider_honors_runtime_proxy_config`,
  `openai::tool_round_policy_tests::native_tool_round_flags_reach_stream_and_chat_wires_without_changing_defaults`,
  `grok_cli::tests::unix_fake_child::fake_child_permission_response_follows_explicit_bypass_policy`;
  `zeroclaw-runtime` —
  `tools::send_message_to_peer::tests::peer_turn_cost_scope_through_execute_boundary_attributes_recipient_and_shares_budget`;
  `zeroclaw-channels` — `orchestrator::tests::compiled_channel_*`.
- NEVER spawn parallel subagents on this repo (provider rate limiting).
  One agent at a time, or do the work inline.
- Local CLI build = Docker cross-compile Linux arm64 →
  `dist/bin/aarch64-unknown-linux-gnu/zeroclaw`
  (`scripts/dev/build-cli-local.sh`), always
  `--features embedded-web,plugins-wasm-cranelift,tools-external`. The host needs only
  Docker: the web build (`cargo web build`) and the compile run in one
  container of `ghcr.io/iintothewind/zeroclaw-cross-aarch64:bookworm`
  (Rust + cross gcc + Node; recipe `dev/cross/Dockerfile`, published by
  `.github/workflows/cross-image.yml`). Do not install rustup/node on the
  host or build `web/dist` there for it.
- Disk reclaim after any cargo/Docker compile or test (mandatory,
  residue only): run `scripts/dev/reclaim-cargo-disk.sh` (Windows:
  `scripts\dev\reclaim-cargo-disk.cmd`) before ending the turn. Clear
  repo `target/`, repo `target-docker/`, repo `target-out/`,
  `%TEMP%\zc-cargo-home`, `%TEMP%\zeroclaw\`, `%TEMP%\zc-*`, and the
  Docker volumes `zeroclaw-test-target`, `zeroclaw-cargo-home`,
  `zeroclaw-build-target`. Deploy only from `dist/bin/<triple>/zeroclaw`. Do not
  blind-`docker system prune -a`; if Docker disk is still tight, prune
  unused `rust:1-bookworm` cross-compile dangling layers only.
- Release gate: a release is cut only after every crate passes on the tagged
  commit. Tests and clippy each run as two commands, so that
  `zeroclaw-channels` is checked as it ships, without the chat channels and
  the ACP server (`docs/design/web-only-build.md` R7):
  - `cargo test --workspace --exclude zeroclaw-channels --no-fail-fast` and
    `cargo test -p zeroclaw-channels --no-default-features --no-fail-fast`,
    zero failures;
  - `cargo clippy --workspace --exclude zeroclaw-channels --all-targets --
    -D warnings` and `cargo clippy -p zeroclaw-channels
    --no-default-features --all-targets -- -D warnings`, zero warnings;
  - `cargo fmt --all --check`, the `--locked` release build, and the
    dashboard checks (`docs/maintainers/build-cli-binaries.md` § Release
    checklist, step 2).

  Testing only the changed crates is not a release check. A failure or
  warning found on the way is fixed and reported, not noted and shipped.
