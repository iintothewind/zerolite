import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { accentColors, accentOptions, accentVars } from './accents.ts';

function luminance(hex: string): number {
  const [r, g, b] = [1, 3, 5].map((i) => {
    const c = parseInt(hex.slice(i, i + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  }) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

test('stored accent names keep working', () => {
  for (const name of ['cyan', 'violet', 'emerald', 'amber', 'rose', 'blue']) {
    assert.ok((accentColors as string[]).includes(name), name);
  }
});

test('bright accents keep their variables', () => {
  assert.deepEqual(accentVars('emerald'), {
    '--pc-accent': '#10b981',
    '--pc-accent-light': '#34d399',
    '--pc-accent-dim': 'rgba(16,185,129,0.3)',
    '--pc-accent-glow': 'rgba(16,185,129,0.1)',
    '--pc-accent-rgb': '16,185,129',
    '--pc-on-accent': '#0b1220',
  });
});

test('deep accents are readable on white and under their own foreground', () => {
  const deep = accentOptions.filter((o) => o.group === 'deep');
  assert.equal(deep.length, 10);
  assert.equal(accentOptions.length, 16);
  for (const { value } of deep) {
    const vars = accentVars(value) as Record<string, string>;
    for (const key of ['--pc-accent', '--pc-accent-light']) {
      assert.ok(contrast(vars[key]!, '#ffffff') >= 4.5, `${value} ${key} on white`);
      assert.ok(contrast(vars[key]!, vars['--pc-on-accent']!) >= 4.5, `${value} ${key} foreground`);
    }
  }
});

test('glass themes in both schemes, each with an opaque base color', () => {
  const themes = JSON.parse(readFileSync(new URL('./themes.json', import.meta.url), 'utf8')) as {
    id: string; scheme: string; effect?: string; vars: Record<string, string>;
  }[];
  const glass = themes.filter((t) => t.effect === 'glass');
  assert.deepEqual(glass.map((t) => t.scheme).sort(), ['dark', 'dark', 'light']);
  for (const t of glass) assert.match(t.vars['--pc-bg-base']!, /^#[0-9a-f]{6}$/, t.id);
});
