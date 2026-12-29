/**
 * Accent colors: the one table behind both the applied CSS variables
 * (`ThemeContext`) and the picker in Settings.
 *
 * `bright` accents are tuned for dark surfaces. `deep` accents are for light
 * themes: every deep `color` and `light` value keeps at least 4.5:1 contrast on
 * white, and carries white text on an accent fill (`onAccent`).
 */
export type AccentGroup = 'bright' | 'deep';

interface AccentDef {
  group: AccentGroup;
  color: string;
  light: string;
}

const accentDefs = {
  cyan: { group: 'bright', color: '#22d3ee', light: '#67e8f9' },
  violet: { group: 'bright', color: '#8b5cf6', light: '#a78bfa' },
  emerald: { group: 'bright', color: '#10b981', light: '#34d399' },
  amber: { group: 'bright', color: '#f59e0b', light: '#fbbf24' },
  rose: { group: 'bright', color: '#f43f5e', light: '#fb7185' },
  blue: { group: 'bright', color: '#3b82f6', light: '#60a5fa' },
  ink: { group: 'deep', color: '#14275e', light: '#1e3a8a' },
  indigo: { group: 'deep', color: '#2a2575', light: '#3730a3' },
  plum: { group: 'deep', color: '#4a1772', light: '#6b21a8' },
  wine: { group: 'deep', color: '#6f0d2b', light: '#9f1239' },
  rust: { group: 'deep', color: '#6b240d', light: '#9a3412' },
  bronze: { group: 'deep', color: '#5c3608', light: '#854d0e' },
  forest: { group: 'deep', color: '#0f4526', light: '#166534' },
  pine: { group: 'deep', color: '#0b403c', light: '#115e59' },
  graphite: { group: 'deep', color: '#1e293b', light: '#334155' },
  midnight: { group: 'deep', color: '#010110', light: '#1b1b4b' },
} as const satisfies Record<string, AccentDef>;

export type AccentColor = keyof typeof accentDefs;

export const accentColors = Object.keys(accentDefs) as AccentColor[];

export const accentOptions: { value: AccentColor; color: string; group: AccentGroup }[] =
  accentColors.map((value) => ({
    value,
    color: accentDefs[value].color,
    group: accentDefs[value].group,
  }));

function rgbTriplet(hex: string): string {
  return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(',');
}

/** CSS variables for one accent; they override the color theme's own accent. */
export function accentVars(accent: AccentColor): Record<string, string> {
  const { color, light, group } = accentDefs[accent];
  const rgb = rgbTriplet(color);
  return {
    '--pc-accent': color,
    '--pc-accent-light': light,
    '--pc-accent-dim': `rgba(${rgb},0.3)`,
    '--pc-accent-glow': `rgba(${rgb},0.1)`,
    '--pc-accent-rgb': rgb,
    '--pc-on-accent': group === 'deep' ? '#ffffff' : '#0b1220',
  };
}
