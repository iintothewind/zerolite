# Web-only build and speech provider naming

> **Status: specification.** This page defines which channels and agent
> transports the default build compiles in and what the speech-to-text
> providers are called. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as `web-only-build #N` in merge reports.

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
- **R3 — No ACP server in the default build.** ACP lets an editor or another
  program drive an agent; web chat (`/ws/chat`), `zeroclaw agent` and zerocode
  do not use it (owner decision 2027-01-01). `channel-acp-server` and
  `acp-bridge` are not in `default`, and the gateway's `acp` module and
  `/acp` route are compiled only with its own `channel-acp-server` feature,
  which the root feature forwards. Without it `zeroclaw acp` exits with an
  error that names the feature. The dashboard drops the ACP Console from
  sidebar, command palette and router; `AcpConsole.tsx` and `lib/acp.ts` stay
  in the tree. To restore all of it, build with
  `--features channel-acp-server,acp-bridge` and re-add the page's route, lazy
  import and nav entries.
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
- **R6 — What stays.** `zeroclaw-channels` remains a dependency: the gateway
  uses its orchestrator for web chat. `acp-sessions.db` also stays, because
  zerocode and signed-in dashboard chat store their sessions there. The
  gateway's own `/webhook` and SOP webhook routes are not channels and are
  unaffected.
- **R7 — The release gate tests what ships.** `zeroclaw-channels` turns its
  chat channels on by its own default features, so the gate runs it apart
  from the workspace with `--no-default-features`; the commands are in
  `AGENTS.md`. Code that is not compiled in is therefore not tested for a
  release and can break unnoticed, for example in an upstream merge. Before a
  channel or ACP is turned back on, or when its code changes, run its tests
  with its feature: `-p zeroclaw-channels --features channel-telegram`, or for
  ACP `-p zeroclaw-gateway --features channel-acp-server` and
  `-p zeroclaw --features channel-acp-server`.

## Where upstream conflicts

| # | Upstream | ZeroLite (this page) | Grounded in |
|---|---|---|---|
| 1 | `default` includes `default-channels` and `acp-bridge` | `default` includes neither, nor `channel-acp-server` | R1, R3 |
| 2 | Channels section always listed | Listed only when a channel is compiled in or configured | R4 |
| 3 | "Transcription providers" label | "ASR providers" label, same config keys | R5 |
| 4 | Gateway always depends on `channel-acp-server` and serves `/acp`; ACP Console in the dashboard nav | Feature-gated; no nav entry or route | R3 |
