# `read_skill` bundle-directory fallback

> **Status: specification.** This page defines how `read_skill` resolves a
> skill name that is not in the agent's own skill set. For the merge rule,
> see `docs/merge_update_rules.md`. Decisions here are precedent: cite them
> as `read-skill-bundle-fallback #N` in merge reports.

## Motivation

Production trace (agent bound to bundles `infra, tech, soft`):

1. The agent runs `find.sh v2ex`, which prints
   `kind=skill name=v2ex_api … # next: file_read ~/.zeroclaw/shared/skills/relax/v2ex_api/SKILL.md`.
2. The agent calls `read_skill{"name":"v2ex_api"}` and gets
   `Unknown skill 'v2ex_api'. Available skills: …`.
3. Only then does it call `file_read`.

The compact skills prompt tells models to "call `read_skill(name)`", and
models apply that to any skill name, including ones `find.sh` found outside
the agent's bundles. Step 2 is a wasted tool round.

## Decision record

- **R1 — Fallback lookup.** When the requested name is not in the agent's
  skill set, `read_skill` looks it up in every configured
  `[skill_bundles.<alias>]` directory, with aliases sorted alphabetically;
  the first directory holding the name wins.
- **R2 — Include/exclude ignored, audit kept.** The fallback loads each
  bundle directory with `load_skills_from_directory`, which applies the
  skill audit but not the bundle's `include`/`exclude` filters. Reason:
  parity with `shared/bin/find.sh`, which scans directories, not bundle
  definitions. Skill files are not an access boundary; `file_read` reaches
  them anyway.
- **R3 — Assigned skills win.** The agent's own set (workspace skills,
  bound bundles, open-skills, plugin skills) is searched first, so
  workspace overrides and bound bundles keep their precedence.
- **R4 — Error lists assigned skills only.** On a miss in both, the error
  stays `Unknown skill '{name}'. Available skills: {assigned}`; bundle-only
  skills are not listed.
- **R5 — Compact prompt omits `<location>`.** In compact mode each
  `<skill>` entry carries only `<name>` and `<description>` (plus tools and
  `always` instructions): `read_skill` takes the name, and `find.sh` prints
  the path when a file is needed, so the path only cost tokens on every
  turn. Full mode keeps `<location>`, since its inlined instructions may
  reference files beside `SKILL.md`.

## Merge notes

- **Code anchors:** `crates/zeroclaw-runtime/src/tools/read_skill.rs`
  (`find_in_bundle_directories`, `ReadSkillTool::execute`, the tool
  description);
  `crates/zeroclaw-runtime/src/skills/mod.rs`
  (`skills_to_prompt_with_mode_and_availability`, R5).
- **Upstream changes to watch:** `ReadSkillTool`,
  `skills::load_skills_for_agent_audited`,
  `zeroclaw_config::skill_bundles::resolve_directory`.
- **Tests that must survive:** `reads_skill_from_unassigned_bundle`,
  `unknown_skill_still_errors_when_absent_from_all_bundles`,
  `assigned_skill_wins_over_unassigned_bundle_copy`,
  `workspace_skill_overrides_bundle_skill`,
  `unknown_skill_lists_available_names`,
  `skills_section_compact_mode_omits_instructions_but_keeps_tools` (R5),
  `prompt_skills_compact_mode_omits_instructions_but_keeps_tools` (R5).
- **Merge 2026-12-16 (upstream `671b530dc`):** #13151 and #13203 (a runtime profile switch
  that turns the built-in skills on or off, and the `read_skill`
  built-in path) left out in full, tests included: the fork ships no
  built-in skill (#9579 `zeroclaw-docs` left out, v0.9.0 D3), so the switch
  would govern nothing. `skills/mod.rs`, `skills/service.rs`, `read_skill.rs`
  and `tools/mod.rs` stay the fork's.
