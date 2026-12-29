import type { ColorThemeId } from './colorThemes';

// "Operator Console" supplies the default dark and light palettes; the other
// themes remain selectable.
export const DEFAULT_DARK_THEME: ColorThemeId = 'operator-dark';
export const DEFAULT_LIGHT_THEME: ColorThemeId = 'operator-light';

type Scheme = 'dark' | 'light';

/**
 * The color theme a stored setting stands for.
 *
 * Earlier versions also stored a theme mode (`theme`: system, dark, light or
 * oled) that could override the chosen color theme. The mode is gone, so this
 * returns the theme such a record was showing.
 */
export function storedColorTheme(
  stored: { theme?: unknown; colorTheme?: unknown },
  schemeOf: (id: string) => Scheme | undefined,
  prefersLight: boolean,
): ColorThemeId {
  const { theme: mode, colorTheme } = stored;
  if (mode === 'oled') return 'oled-black';
  const scheme = typeof colorTheme === 'string' ? schemeOf(colorTheme) : undefined;
  if (mode === 'system') {
    const wanted: Scheme = prefersLight ? 'light' : 'dark';
    if (scheme !== wanted) return prefersLight ? DEFAULT_LIGHT_THEME : DEFAULT_DARK_THEME;
  }
  if (scheme) return colorTheme as ColorThemeId;
  return mode === 'light' ? DEFAULT_LIGHT_THEME : DEFAULT_DARK_THEME;
}
