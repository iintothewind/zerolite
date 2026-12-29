import { createContext, useState, useEffect, useCallback, type ReactNode } from 'react';
import { accentColors, accentVars, type AccentColor } from './accents';
import { colorThemeMap, type ColorThemeId } from './colorThemes';
import { DEFAULT_DARK_THEME, storedColorTheme } from './themeStorage';

// ── Types ────────────────────────────────────────────────────────────────────

export type UiFont = 'system' | 'inter' | 'segoe' | 'sf';
export type MonoFont = 'jetbrains' | 'fira' | 'cascadia' | 'system-mono';

/**
 * Font stacks. The four Latin families are self-hosted (`assets/fonts/`), so
 * every option that can exist here resolves without a network call — the CSP is
 * `font-src 'self'`, and Segoe UI / SF Pro Text are OS-proprietary faces no CDN
 * serves anyway (they resolve natively on their own platform, and fall through
 * elsewhere).
 *
 * The CJK families are named explicitly and are *not* bundled: Inter, JetBrains
 * Mono, Fira Code and Cascadia Code carry no CJK glyphs, so Chinese text always
 * resolves here, and naming the platform faces keeps it out of the generic
 * fallback (Windows' generic `monospace` CJK is a Song-style face, which is what
 * made Chinese in code blocks look foreign). In the mono stacks the CJK faces
 * are sans on purpose: a Chinese comment should sit next to the code, not in a
 * different type genre.
 */
const CJK_SANS = '"PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", "Noto Sans CJK SC", "Source Han Sans SC"';

export const uiFontStacks: Record<UiFont, string> = {
  system: `system-ui, -apple-system, BlinkMacSystemFont, "Segoe UI", ${CJK_SANS}, sans-serif`,
  inter: `"Inter", system-ui, ${CJK_SANS}, sans-serif`,
  segoe: `"Segoe UI", system-ui, ${CJK_SANS}, sans-serif`,
  sf: `-apple-system, BlinkMacSystemFont, "SF Pro Text", ${CJK_SANS}, sans-serif`,
};

export const monoFontStacks: Record<MonoFont, string> = {
  jetbrains: `"JetBrains Mono", "Fira Code", "Cascadia Code", ${CJK_SANS}, monospace`,
  fira: `"Fira Code", "JetBrains Mono", "Cascadia Code", ${CJK_SANS}, monospace`,
  cascadia: `"Cascadia Code", "JetBrains Mono", "Fira Code", ${CJK_SANS}, monospace`,
  'system-mono': `ui-monospace, "SF Mono", "Cascadia Code", "Fira Code", ${CJK_SANS}, monospace`,
};

export interface ThemeContextValue {
  accent: AccentColor;
  colorTheme: ColorThemeId;
  uiFont: UiFont;
  monoFont: MonoFont;
  uiFontSize: number;
  monoFontSize: number;
  /** Scheme of the current color theme. */
  resolvedTheme: 'dark' | 'light';
  setAccent: (a: AccentColor) => void;
  setColorTheme: (c: ColorThemeId) => void;
  setUiFont: (f: UiFont) => void;
  setMonoFont: (f: MonoFont) => void;
  setUiFontSize: (size: number) => void;
  setMonoFontSize: (size: number) => void;
}

export const ThemeContext = createContext<ThemeContextValue>({
  accent: 'cyan',
  colorTheme: 'operator-dark',
  uiFont: 'system',
  monoFont: 'jetbrains',
  uiFontSize: 15,
  monoFontSize: 14,
  resolvedTheme: 'dark',
  setAccent: () => {},
  setColorTheme: () => {},
  setUiFont: () => {},
  setMonoFont: () => {},
  setUiFontSize: () => {},
  setMonoFontSize: () => {},
});

// Fonts are self-hosted and declared once in `assets/fonts/fonts.css`; a
// picker change only swaps the CSS variable, so nothing here fetches. The
// previous loader injected a `fonts.googleapis.com` stylesheet that the
// dashboard's own CSP (`style-src 'self'`) blocked on every page — dead code
// and a console error, and for Segoe UI / SF Pro Text it was dead anyway
// because Google serves neither family.

// ── Locale storage ───────────────────────────────────────────────────────────

export const LOCALE_STORAGE_KEY = 'zeroclaw-locale';

export function loadLocale(): string {
  return localStorage.getItem(LOCALE_STORAGE_KEY) ?? 'en';
}

export function saveLocale(locale: string) {
  localStorage.setItem(LOCALE_STORAGE_KEY, locale);
}

// ── Theme storage ────────────────────────────────────────────────────────────

const STORAGE_KEY = 'zeroclaw-theme';

interface StoredTheme {
  accent: AccentColor;
  colorTheme: ColorThemeId;
  uiFont: UiFont;
  monoFont: MonoFont;
  uiFontSize: number;
  monoFontSize: number;
}

const DEFAULTS: StoredTheme = {
  accent: 'cyan',
  colorTheme: 'operator-dark',
  uiFont: 'system',
  monoFont: 'jetbrains',
  uiFontSize: 15,
  monoFontSize: 14,
};

function loadStored(): StoredTheme {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      const accentValid = accentColors.includes(parsed.accent);
      const uiFont: UiFont = uiFontStacks[parsed.uiFont as UiFont] ? parsed.uiFont as UiFont : DEFAULTS.uiFont;
      const monoFont: MonoFont = monoFontStacks[parsed.monoFont as MonoFont] ? parsed.monoFont as MonoFont : DEFAULTS.monoFont;
      const uiFontSize = Number.isFinite(parsed.uiFontSize) ? Math.min(20, Math.max(12, Number(parsed.uiFontSize))) : DEFAULTS.uiFontSize;
      const monoFontSize = Number.isFinite(parsed.monoFontSize) ? Math.min(20, Math.max(12, Number(parsed.monoFontSize))) : DEFAULTS.monoFontSize;

      const colorTheme = storedColorTheme(
        parsed,
        (id) => colorThemeMap[id as ColorThemeId]?.scheme,
        window.matchMedia('(prefers-color-scheme: light)').matches,
      );
      const accent: AccentColor = accentValid ? parsed.accent : DEFAULTS.accent;

      const next: StoredTheme = { accent, colorTheme, uiFont, monoFont, uiFontSize, monoFontSize };
      // Settle a record from before the theme mode was removed, once.
      if ('theme' in parsed) localStorage.setItem(STORAGE_KEY, JSON.stringify(next));
      return next;
    }
  } catch { /* ignore corrupt storage */ }
  return DEFAULTS;
}

// ── Provider ─────────────────────────────────────────────────────────────────

function applyVars(vars: Record<string, string>) {
  const root = document.documentElement;
  for (const [k, v] of Object.entries(vars)) {
    if (k === '--color-scheme') {
      root.style.colorScheme = v as 'light' | 'dark';
    } else {
      root.style.setProperty(k, v);
    }
  }
}

function fontVars(uiFont: UiFont, monoFont: MonoFont, uiFontSize: number, monoFontSize: number) {
  return {
    '--pc-font-ui': uiFontStacks[uiFont],
    '--pc-font-mono': monoFontStacks[monoFont],
    '--pc-font-size': `${uiFontSize}px`,
    '--pc-font-size-mono': `${monoFontSize}px`,
  };
}

export function ThemeProvider({ children }: { children: ReactNode }) {
  const [stored] = useState(loadStored);
  const [accent, setAccentState] = useState<AccentColor>(stored.accent);
  const [colorTheme, setColorThemeState] = useState<ColorThemeId>(stored.colorTheme);
  const [uiFont, setUiFontState] = useState<UiFont>(stored.uiFont);
  const [monoFont, setMonoFontState] = useState<MonoFont>(stored.monoFont);
  const [uiFontSize, setUiFontSizeState] = useState<number>(stored.uiFontSize);
  const [monoFontSize, setMonoFontSizeState] = useState<number>(stored.monoFontSize);

  const persist = useCallback((s: StoredTheme) => {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(s));
  }, []);

  const applyAll = useCallback((s: StoredTheme) => {
    const ct = colorThemeMap[s.colorTheme];
    const themeVars = ct?.vars ?? colorThemeMap[DEFAULT_DARK_THEME].vars;
    // Lets plain CSS (code highlighting) pick a light or dark palette.
    document.documentElement.dataset.scheme = ct?.scheme ?? 'dark';
    document.documentElement.dataset.colorTheme = s.colorTheme;
    // Selects the glass material rules in index.css; absent for flat themes.
    if (ct?.effect) document.documentElement.dataset.effect = ct.effect;
    else delete document.documentElement.dataset.effect;
    applyVars({
      ...themeVars,
      ...accentVars(s.accent),
      ...fontVars(s.uiFont, s.monoFont, s.uiFontSize, s.monoFontSize),
    });
  }, []);

  const setAccent = useCallback((a: AccentColor) => {
    setAccentState(a);
    const next: StoredTheme = { accent: a, colorTheme, uiFont, monoFont, uiFontSize, monoFontSize };
    applyAll(next);
    persist(next);
  }, [colorTheme, uiFont, monoFont, uiFontSize, monoFontSize, applyAll, persist]);

  const setColorTheme = useCallback((c: ColorThemeId) => {
    setColorThemeState(c);
    const next: StoredTheme = { accent, colorTheme: c, uiFont, monoFont, uiFontSize, monoFontSize };
    applyAll(next);
    persist(next);
  }, [accent, uiFont, monoFont, uiFontSize, monoFontSize, applyAll, persist]);

  const setUiFont = useCallback((f: UiFont) => {
    setUiFontState(f);
    const next: StoredTheme = { accent, colorTheme, uiFont: f, monoFont, uiFontSize, monoFontSize };
    applyAll(next);
    persist(next);
  }, [accent, colorTheme, applyAll, persist, monoFont, uiFontSize, monoFontSize]);

  const setMonoFont = useCallback((f: MonoFont) => {
    setMonoFontState(f);
    const next: StoredTheme = { accent, colorTheme, uiFont, monoFont: f, uiFontSize, monoFontSize };
    applyAll(next);
    persist(next);
  }, [accent, colorTheme, applyAll, persist, uiFont, uiFontSize, monoFontSize]);

  const setUiFontSize = useCallback((size: number) => {
    const clamped = Math.min(20, Math.max(12, size));
    setUiFontSizeState(clamped);
    const next: StoredTheme = { accent, colorTheme, uiFont, monoFont, uiFontSize: clamped, monoFontSize };
    applyAll(next);
    persist(next);
  }, [accent, colorTheme, applyAll, persist, uiFont, monoFont, monoFontSize]);

  const setMonoFontSize = useCallback((size: number) => {
    const clamped = Math.min(20, Math.max(12, size));
    setMonoFontSizeState(clamped);
    const next: StoredTheme = { accent, colorTheme, uiFont, monoFont, uiFontSize, monoFontSize: clamped };
    applyAll(next);
    persist(next);
  }, [accent, colorTheme, applyAll, persist, uiFont, monoFont, uiFontSize]);

  useEffect(() => {
    applyAll({ accent, colorTheme, uiFont, monoFont, uiFontSize, monoFontSize });
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  const resolvedTheme = colorThemeMap[colorTheme].scheme;

  const value: ThemeContextValue = {
    accent, colorTheme, uiFont, monoFont, uiFontSize, monoFontSize,
    resolvedTheme, setAccent, setColorTheme, setUiFont, setMonoFont, setUiFontSize, setMonoFontSize,
  };

  return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
}
