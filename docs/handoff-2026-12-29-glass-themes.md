# Handoff: glass themes and deep accents

**For:** whoever picks this branch up on another machine, with no prior context.
**Branch:** `feat/glass-themes-deep-accents`, cut from `zerolite` at `e77ab294f`.
**Status:** the feature is written and passes the web checks. No cargo command
has run on it yet. No pull request is open.
**Spec:** `docs/design/glass-theme.md` (decisions R1–R6). Delete this handoff
once the list under "Left to do" is finished.

## What the branch adds

- Three themes in `web/src/contexts/themes.json`: `glass-dark` and
  `glass-navy` in the dark group, `glass-light` in the light group.
- Nine deep accents (ink, indigo, plum, wine, rust, bronze, forest, pine,
  graphite) in their own group in Settings → Appearance. All 15 accents now
  live in `web/src/contexts/accents.ts`.
- `text-pc-on-accent` replaces the fixed `#0b1220` text on accent fills, which
  was unreadable on a deep accent.
- The same three themes in ZeroCode: `apps/zerocode/src/generated_themes.rs`.

## Left to do

1. **Cargo checks.** One at a time (AGENTS.md), from the repo root:

   ```bash
   docker build -f scripts/dev/test-image.Dockerfile -t zeroclaw-test .
   scripts/dev/test-workspace.sh fmt --all --check
   scripts/dev/test-workspace.sh test -p xtask zerocode_themes
   scripts/dev/test-workspace.sh run -p xtask --bin generate -- installers --check
   scripts/dev/test-workspace.sh test -p zerocode theme
   scripts/dev/reclaim-cargo-disk.sh
   ```

   The third one matters most. `generated_themes.rs` was written by a Python
   copy of `xtask/src/generate/zerocode_themes.rs`, not by the generator. On
   `DRIFT: zerocode-themes`, run the same command without `--check` and commit
   the result. `zerocode` may need system libraries that the image does not
   carry (see the comment in `test-image.Dockerfile`).

2. **Look at the Cron and SOP pages in a glass theme.** They were never seen
   with content: the mocked gateway data was incomplete and both pages showed
   their error boundary. Check them against a real gateway.

3. **Open a pull request** into `zerolite`, if wanted.

## Checked so far

- `npm run typecheck`, `npm test`, `npm run test:permissions` and a Vite
  production build pass in `web/` on the committed tree.
- The Python copy of the generator reproduces all 44 rows of
  `generated_themes.rs` from the committed `themes.json`.
- Screenshots with a mocked gateway: chat, dashboard, settings, menus, command
  palette, logs, tools, config, canvas, and chat at phone width.
- Five existing themes (Operator Dark, Operator Light, Nord Dark, Solarized
  Light, OLED Black) were compared pixel by pixel with `e77ab294f`, one page
  each. The only differences were the random conversation id in the chat header
  and one invisible edge difference (1/255) in Operator Light.

## Known, and not caused by this branch

`npm run test:auth` fails in `scopedAgents.test.ts` and `config.readonly`
with "[bound Route] is not a <Route> component". Unmodified `e77ab294f` fails
the same way. The script stops at the first failure, so run the later files on
their own.

## Traps

- **Image build on the Windows machine.** The `kiri` buildx builder failed twice
  on `rust:1-bookworm` with "could not fetch content descriptor … not found",
  on a different layer each time, while a plain `docker pull rust:1-bookworm`
  worked. A `DOCKER_BUILDKIT=0` build on top of the pulled image was stopped
  before it finished, so that route is untested. Do not pipe the build through
  `tail` without `pipefail`: that hid the first failure.
- **Stale `web/node_modules`.** If `tsc` cannot find `rehype-katex`,
  `remark-math` or `mermaid`, run `npm ci` in `web/`.
- **Blur is deliberately limited** to layers that content passes beneath. On the
  rail, the headers or the composer, `backdrop-filter` would trap the menus
  inside them (R4).

## Open choices for the owner

- Glass Navy was designed around a sky-blue accent, `#8fd0ff`. The accent picked
  in Settings always overrides the theme's own, so that blue never shows. It
  could be added as a 16th accent.
- Deep accents are hard to see on dark themes. The picker labels the group but
  does not restrict it (R5).
