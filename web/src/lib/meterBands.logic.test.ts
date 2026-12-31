import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  cacheHitBand,
  contextBand,
  meterColor,
  rateBand,
  type MeterBand,
} from './meterBands.logic.ts';

function check(band: (n: number) => MeterBand, cases: [number, MeterBand][]) {
  for (const [value, expected] of cases) assert.equal(band(value), expected, `at ${value}`);
}

test('rate bands include their lower bound', () => {
  check(rateBand, [
    [0, 'coral'], [9.9, 'coral'],
    [10, 'amber'], [29, 'amber'],
    [30, 'mint'], [49, 'mint'],
    [50, 'sky'], [99, 'sky'],
    [100, 'neon'], [500, 'neon'],
  ]);
});

test('cache hit uses the rate thresholds and stops at sky', () => {
  check(cacheHitBand, [
    [0, 'coral'], [10, 'amber'], [30, 'mint'], [50, 'sky'], [99, 'sky'], [100, 'sky'],
  ]);
});

test('context bands warn as the window fills', () => {
  check(contextBand, [
    [0, 'mint'], [29, 'mint'],
    [30, 'sky'], [59, 'sky'],
    [60, 'amber'], [79, 'amber'],
    [80, 'coral'], [100, 'coral'],
  ]);
});

test('both schemes define every band color', () => {
  const css = readFileSync(new URL('../index.css', import.meta.url), 'utf8');
  for (const band of ['coral', 'amber', 'mint', 'sky', 'neon'] as const) {
    const name = meterColor(band).slice('var('.length, -1);
    assert.equal(css.split(`${name}:`).length - 1, 2, name);
  }
});
