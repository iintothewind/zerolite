import assert from 'node:assert/strict';
import test from 'node:test';
import { dataUrlBytes, rasterizeDocument } from './canvasRaster.ts';

test('dataUrlBytes counts decoded bytes, padding included', () => {
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AAAA'), 3);
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AAA='), 2);
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AA=='), 1);
});

test('rasterizeDocument is self-contained, so the frame bridge can embed its source', () => {
  const source = rasterizeDocument.toString();
  // Re-creating it from its own text must work without any module scope.
  const rebuilt = new Function(`return (${source});`)();
  assert.equal(typeof rebuilt, 'function');
  assert.ok(!/\bimport\b|\brequire\(/.test(source));
});
