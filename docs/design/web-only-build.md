# Web-only build and speech provider naming

> **Status: specification.** This page defines which channels the default
> build compiles in and what the speech-to-text providers are called. For the
> merge rule, see `docs/merge_update_rules.md`. Decisions here are precedent:
> cite them as `web-only-build #N` in merge reports.

## Decision record

- **R1 — No chat channel in the default build.** ZeroLite is used from the
  dashboard (owner decision 2027-01-01). The root `default` feature set does
  not list `default-channels`, so Telegram, Discord, email, filesystem and
  webhook channels are not compiled. The release workflow and
  `scripts/dev/build-cli-local.sh` build on the default features and follow.
- **R2 — Compiled out, not deleted.** Channel sources, features and config
  schema stay as upstream has them, which keeps merges cheap. One channel
  comes back with its feature (`--features channel-telegram`), the former
  set with `--features default-channels`.
- **R3 — What stays.** `zeroclaw-channels` remains a dependency: the gateway
  uses its orchestrator for web chat. `channel-acp-server` stays in `default`
  because it is an editor transport. The gateway's own `/webhook` and SOP
  webhook routes are not channels and are unaffected.
- **R4 — The dashboard does not offer what cannot run.** The config section
  list omits Channels when no built-in channel is compiled in and none is
  configured. A channel already in the config keeps the section visible so it
  can be removed. The WASM plugin host alone does not show it; plugin channels
  are then set up in `config.toml`. zerocode gets its list over RPC from the
  runtime crate, which does not know the compiled channels, and still lists
  the section.
- **R5 — ASR providers.** The label for `providers.transcription` is "ASR
  providers", the counterpart of "TTS providers" and the name of the
  `AsrProvider` trait. Only display text changes: the config keys
  `providers.transcription`, `transcription_provider` and `[transcription]`
  keep their upstream names, so no config migration is needed.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `default` includes `default-channels` | `default` includes only `channel-acp-server` | R1, R3 |
| 2 | Channels section always listed | Listed only when a channel is compiled in or configured | R4 |
| 3 | "Transcription providers" label | "ASR providers" label, same config keys | R5 |
