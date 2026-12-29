import assert from 'node:assert/strict';
import { test } from 'node:test';
import { storedColorTheme } from './themeStorage.ts';

const schemes: Record<string, 'dark' | 'light'> = {
  'operator-dark': 'dark', 'operator-light': 'light', 'glass-light': 'light', 'nord-dark': 'dark', 'oled-black': 'dark',
};
const resolve = (stored: { theme?: unknown; colorTheme?: unknown }, prefersLight = false) =>
  storedColorTheme(stored, (id) => schemes[id], prefersLight);

test('a record without a mode keeps its color theme', () => {
  assert.equal(resolve({ colorTheme: 'glass-light' }), 'glass-light');
});

test('a dark or light mode never overrides the chosen color theme', () => {
  assert.equal(resolve({ theme: 'dark', colorTheme: 'glass-light' }), 'glass-light');
  assert.equal(resolve({ theme: 'light', colorTheme: 'nord-dark' }), 'nord-dark');
});

test('oled mode becomes the OLED Black theme', () => {
  assert.equal(resolve({ theme: 'oled', colorTheme: 'glass-light' }), 'oled-black');
});

test('system mode becomes the theme it was showing', () => {
  assert.equal(resolve({ theme: 'system', colorTheme: 'nord-dark' }, false), 'nord-dark');
  assert.equal(resolve({ theme: 'system', colorTheme: 'nord-dark' }, true), 'operator-light');
  assert.equal(resolve({ theme: 'system', colorTheme: 'glass-light' }, false), 'operator-dark');
});

test('a missing or unknown color theme falls back by mode', () => {
  assert.equal(resolve({ theme: 'light' }), 'operator-light');
  assert.equal(resolve({ theme: 'light', colorTheme: 'gone' }), 'operator-light');
  assert.equal(resolve({}), 'operator-dark');
});
