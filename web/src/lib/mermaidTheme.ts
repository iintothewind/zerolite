/**
 * Mermaid colors for the chat. Both palettes are copied from the
 * `mermaid_ink` skill in the rasp-config repo (`scripts/mermaid_ink.py`,
 * `PALETTES["ocean"]` and `PALETTES["midnight"]`), so a diagram looks the same
 * in chat as in the images the agent renders there. Keep them in step.
 */
export type MermaidScheme = 'light' | 'dark';

const OCEAN = {
  primaryColor: '#e0f2fe',
  primaryTextColor: '#0c4a6e',
  primaryBorderColor: '#0284c7',
  lineColor: '#475569',
  secondaryColor: '#ccfbf1',
  tertiaryColor: '#f1f5f9',
  clusterBkg: '#f0f9ff',
  clusterBorder: '#7dd3fc',
};

const MIDNIGHT = {
  primaryColor: '#1e293b',
  primaryTextColor: '#e2e8f0',
  primaryBorderColor: '#38bdf8',
  lineColor: '#94a3b8',
  secondaryColor: '#164e63',
  tertiaryColor: '#1e1b4b',
  clusterBkg: '#111c31',
  clusterBorder: '#38bdf8',
};

export function mermaidThemeVariables(scheme: MermaidScheme): Record<string, string> {
  return {
    ...(scheme === 'dark' ? MIDNIGHT : OCEAN),
    // Transparent so the diagram sits on the bubble instead of a white card.
    background: 'transparent',
    fontFamily: 'Segoe UI, Helvetica, Arial, sans-serif',
    fontSize: '14px',
  };
}

/**
 * Config keys a diagram's own `%%{init}%%` directive or frontmatter may not
 * change. Mermaid's default list protects `securityLevel` and the size limits;
 * the theme keys are added because `themeCSS` (and `url()` in theme values)
 * would let diagram text from a fetched page inject CSS that loads external
 * URLs, and because chat diagrams keep the dashboard palette.
 */
export const MERMAID_SECURE_KEYS = [
  'secure',
  'securityLevel',
  'startOnLoad',
  'maxTextSize',
  'suppressErrorRendering',
  'maxEdges',
  'theme',
  'themeVariables',
  'themeCSS',
  'fontFamily',
  'altFontFamily',
  'darkMode',
];

export function mermaidInitConfig(scheme: MermaidScheme) {
  return {
    startOnLoad: false,
    theme: 'base' as const,
    securityLevel: 'strict' as const,
    secure: MERMAID_SECURE_KEYS,
    themeVariables: mermaidThemeVariables(scheme),
  };
}
