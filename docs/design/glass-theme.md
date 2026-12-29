# Glass themes and accent groups

> **Status: specification.** How the dashboard's glass themes and deep accents
> work, and why. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as `glass-theme RN` in merge reports.

## Decision record

- **R1: Glass is a color theme with an effect, not a separate setting.**
  `glass-dark`, `glass-navy` and `glass-light` are ordinary entries of
  `web/src/contexts/themes.json` with `"effect": "glass"`. Glass needs a
  colored page behind it, so "any palette × glass" would look flat on most
  palettes. `ThemeContext.applyAll` writes `data-effect` and
  `data-color-theme` on `<html>` and removes `data-effect` for every other
  theme; every glass rule in `web/src/index.css` hangs on that attribute, so
  other themes are untouched.
- **R2: `--pc-bg-base` stays an opaque `#rrggbb`.** Surface, elevated, input,
  sidebar and code backgrounds are translucent; the base is not. Dialogs and
  full-pane overlays paint with it, `Canvas.tsx` reads it as a color, and the
  ZeroCode theme generator accepts only `#rrggbb`. The page gradient is a fixed
  `body::before`, and the outer containers that would cover it carry the
  `pc-shell` class, which glass makes transparent. A new full-page container
  with `bg-pc-base` needs `pc-shell` too.
- **R3: What floats over content uses `--pc-bg-float`.** It equals
  `--pc-bg-elevated` in every flat theme and is about 86% opaque in glass.
  Menus positioned with `absolute`/`fixed`/`sticky` plus `bg-pc-elevated` or
  `bg-pc-surface` are matched in CSS, and so is a dialog panel that is a direct
  child of a `fixed inset-0` overlay; a menu with an inline background names
  the variable. The mobile drawer is opaque: it lies on a black scrim.
- **R4: Blur only where content passes beneath.** The rail, the headers and
  the composer sit beside the scroll area, over a smooth gradient: blur there
  shows nothing, costs a layer, and makes the element the containing block of
  the menus inside it. Message bubbles are translucent without blur, so a long
  transcript stays cheap to scroll. `prefers-reduced-transparency` turns blur
  off and makes floating layers opaque.
- **R5: Accents live in one table and one list.**
  `web/src/contexts/accents.ts` feeds both the CSS variables and the Settings
  picker, which shows all 16 under "Accent Color" without group labels.
  `bright` accents suit dark surfaces; the ten `deep` ones suit light themes
  and keep at least 4.5:1 contrast on white. The group only decides the text
  color on an accent fill (R6). The chosen accent overrides the theme's own.
- **R6: Text on an accent fill is `text-pc-on-accent`.** It was a fixed
  `#0b1220`, unreadable on a deep accent. The variable is white for deep
  accents and `#0b1220` for the others.
- **R7: The color theme is the only theme setting.** There was also a theme
  mode (system, dark, light, OLED). It could contradict the chosen theme: in
  OLED mode, or in system mode with the opposite scheme, picking a theme
  changed nothing on screen. Every theme already has a scheme, and OLED Black
  is itself a theme. `web/src/contexts/themeStorage.ts` turns a stored mode
  into the theme it was showing, once. The dashboard no longer follows the
  operating system's light or dark setting.

## Adding a glass theme

1. Add the entry to `themes.json` with `"effect": "glass"`, an opaque
   `--pc-bg-base`, and `tui.selection_bg` as `#rrggbb` (the generator cannot
   derive it from a translucent elevated background).
2. Add `--pc-<id>-page` in `index.css` (also the Settings preview) and a
   `:root[data-color-theme="<id>"]` block for its float, solid and edge colors.
3. Add the id to `ColorThemeId`, and run `cargo generate installers`, which
   rewrites `apps/zerocode/src/generated_themes.rs`.
