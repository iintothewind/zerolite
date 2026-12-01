import assert from 'node:assert/strict';
import test from 'node:test';

import { TokenRateMeter, estimateTokens } from './tokenRate.ts';

/** Counts words, the count omp's meter tests use as the tokenizer. */
const words = (text: string) => text.split(/\s+/).filter(Boolean).length;

/** Stream `perDelta` words every 100ms from `from` to `to`. */
function stream(meter: TokenRateMeter, from: number, to: number, perDelta: number) {
  const delta = `${'w '.repeat(perDelta)}`;
  for (let t = from; t < to; t += 100) meter.push(delta, t);
}

/** `assert.closeTo` equivalent: `digits` decimal places, i.e. tolerance `0.5 × 10⁻ᵈ`. */
function closeTo(actual: number | null, expected: number, digits: number) {
  assert.notEqual(actual, null, `expected ${expected}, got null`);
  assert.ok(
    Math.abs((actual as number) - expected) < 0.5 * 10 ** -digits,
    `expected ${actual} to be close to ${expected} (${digits} digits)`,
  );
}

// ── Instantaneous decode-speed meter ────────────────────────────────────────

test('the evidence gate excludes the buffered first chunk', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  // A provider's first buffered chunk: 300 tokens in one delta is not a rate.
  meter.push('w '.repeat(300), 500);
  assert.equal(meter.rate(), null);
  stream(meter, 600, 1500, 6);
  assert.equal(meter.rate(), null, 'a 900ms span is below the gate');
  meter.push('w '.repeat(6), 1500);
  closeTo(meter.rate(), 60, 0);
});

test('a silent prefill does not lower the reading', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 60_000, 70_000, 6);
  closeTo(meter.rate(), 60, 0);
});

test('the reading holds through end, a new span, and silence', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 60_000, 70_000, 6);
  meter.end(undefined, 70_000);
  closeTo(meter.rate(), 60, 0);
  meter.begin(100_000);
  closeTo(meter.rate(), 60, 0);
  assert.equal(meter.billed, false);
  stream(meter, 130_000, 132_000, 12);
  closeTo(meter.rate(), 120, 0);
});

test('the window follows a speed change within 3s', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 0, 10_000, 6);
  stream(meter, 10_000, 13_100, 20);
  closeTo(meter.rate(), 200, 0);
});

test('usage bills decode speed from the first streamed token', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 20_000, 30_000, 6);
  meter.end(1500, 30_000);
  closeTo(meter.rate(), 150, 0);
  assert.equal(meter.billed, true);
  meter.begin(35_000);
  stream(meter, 35_000, 37_000, 6);
  closeTo(meter.rate(), 60, 0);
  assert.equal(meter.billed, false);
});

test('textless or sub-second requests keep the previous reading', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 20_000, 30_000, 6);
  meter.end(1500, 30_000);
  closeTo(meter.rate(), 150, 0);
  meter.begin(40_000);
  meter.end(500, 43_000);
  closeTo(meter.rate(), 150, 0);
  assert.equal(meter.billed, true);
  meter.begin(44_000);
  meter.push('w '.repeat(5), 44_100);
  meter.end(500, 44_400);
  closeTo(meter.rate(), 150, 0);
  assert.equal(meter.billed, true);
});

test('text after a request ends is post-hoc and moves nothing until the next begin', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 0, 10_000, 6);
  meter.end(600, 10_000);
  const settled = meter.rate();
  closeTo(settled, 60, 0);
  // A non-streamed answer delivered after its usage: one delta, no timing.
  meter.push('w '.repeat(2000), 11_000);
  meter.end(undefined, 11_005);
  assert.equal(meter.rate(), settled);
});

test('blanks on reset', () => {
  const meter = new TokenRateMeter(words);
  meter.begin(0);
  stream(meter, 0, 2_000, 6);
  assert.notEqual(meter.rate(), null);
  meter.end(200, 2_000);
  meter.reset();
  assert.equal(meter.rate(), null);
  assert.equal(meter.billed, false);
});

// ── estimateTokens (D4) ─────────────────────────────────────────────────────

test('estimateTokens counts CJK at 1.2 tokens per character', () => {
  assert.equal(estimateTokens('你好世界'), 4 * 1.2);
});

test('estimateTokens counts other non-whitespace at a quarter token per character', () => {
  assert.equal(estimateTokens('abcd'), 1);
});

test('estimateTokens counts whitespace proportionally, never a spurious zero on blank input', () => {
  // `a b c d`: 4 non-whitespace chars (1 token) + 3 spaces (0.75 tokens).
  assert.equal(estimateTokens('a b c d'), 1.75);
  assert.equal(estimateTokens(''), 0);
  assert.equal(estimateTokens('   '), 0.75);
});

test('estimateTokens mixes scripts additively', () => {
  // 4 CJK (4.8) + "abcd" (1) + one space (0.25) = 6.05.
  assert.ok(Math.abs(estimateTokens('你好世界 abcd') - 6.05) < 1e-9);
});

test('estimateTokens covers every CJK block it claims, and stops at the edge', () => {
  // One char per range: U+3040, U+3400, U+FF00, U+4E00.
  assert.equal(estimateTokens('\u3040\u3400\uFF00\u4E00'), 4 * 1.2);
  // One below each range is outside the estimate: U+303F (Kanbun), U+33FF
  // (CJK Compatibility), U+33FF… and U+4E00's predecessor U+4DFF count as
  // ordinary characters, a quarter token each.
  assert.equal(estimateTokens('\u303F\u33FF\u4DFF'), 3 * 0.25);
});
