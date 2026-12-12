import assert from 'node:assert/strict';
import test from 'node:test';
import { inflateSync } from 'node:zlib';
import {
  createPngWriter,
  dataUrlBytes,
  exportXhtmlPng,
  measureDocument,
  rasterizeXhtml,
  serializeDocument,
} from './canvasRaster.ts';

test('dataUrlBytes counts decoded bytes, padding included', () => {
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AAAA'), 3);
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AAA='), 2);
  assert.equal(dataUrlBytes('data:image/jpeg;base64,AA=='), 1);
});

test('every function the frame bridge embeds is self-contained', () => {
  for (const fn of [serializeDocument, rasterizeXhtml, measureDocument, exportXhtmlPng, createPngWriter]) {
    const source = fn.toString();
    // Re-creating it from its own text must work without any module scope.
    const rebuilt = new Function(`return (${source});`)();
    assert.equal(typeof rebuilt, 'function', fn.name);
    assert.ok(!/\bimport\b|\brequire\(/.test(source), fn.name);
    // The bridge embeds the source inside a template literal and a <script>.
    assert.ok(!source.includes('`') && !source.includes('${'), `${fn.name} has no template syntax`);
    assert.ok(!source.toLowerCase().includes('</script'), fn.name);
  }
});

/** Decode an 8-bit RGB PNG made by createPngWriter: chunk CRCs checked, filters undone. */
function decodePng(bytes: Uint8Array) {
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crcTable[n] = c >>> 0;
  }
  assert.deepEqual([...bytes.subarray(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const types: string[] = [];
  const idat: Uint8Array[] = [];
  let width = 0;
  let height = 0;
  let p = 8;
  while (p < bytes.length) {
    const len = view.getUint32(p);
    const type = String.fromCharCode(...bytes.subarray(p + 4, p + 8));
    let c = 0xffffffff;
    for (let i = p + 4; i < p + 8 + len; i++) c = crcTable[(c ^ bytes[i]!) & 255]! ^ (c >>> 8);
    assert.equal((c ^ 0xffffffff) >>> 0, view.getUint32(p + 8 + len), `${type} CRC`);
    const data = bytes.subarray(p + 8, p + 8 + len);
    if (type === 'IHDR') {
      width = view.getUint32(p + 8);
      height = view.getUint32(p + 12);
      assert.deepEqual([...data.subarray(8)], [8, 2, 0, 0, 0], 'RGB, 8 bits, no interlace');
    }
    if (type === 'IDAT') idat.push(data);
    types.push(type);
    p += 12 + len;
  }
  assert.equal(p, bytes.length);
  assert.equal(types[0], 'IHDR');
  assert.equal(types[types.length - 1], 'IEND');
  const raw = inflateSync(Buffer.concat(idat));
  const rowLen = width * 3 + 1;
  assert.equal(raw.length, rowLen * height);
  const rgb = new Uint8Array(width * height * 3);
  for (let y = 0; y < height; y++) {
    assert.equal(raw[y * rowLen], 1, 'Sub filter');
    for (let x = 0; x < width * 3; x++) {
      const left = x >= 3 ? rgb[y * width * 3 + x - 3]! : 0;
      rgb[y * width * 3 + x] = (raw[y * rowLen + 1 + x]! + left) & 255;
    }
  }
  return { width, height, rgb };
}

test('createPngWriter streams rows into one valid PNG, alpha dropped', async () => {
  const width = 3;
  const height = 4;
  const rgba = (y: number) => {
    const row = new Uint8Array(width * 4);
    for (let x = 0; x < width; x++) row.set([x * 80 + y, 255 - x * 40, (x * y * 37) & 255, 128], x * 4);
    return row;
  };
  const writer = createPngWriter(width, height);
  // Two batches, as two tiles would arrive.
  await writer.write(new Uint8Array([...rgba(0), ...rgba(1), ...rgba(2)]), 3);
  await writer.write(rgba(3), 1);
  const blob = await writer.finish();
  assert.equal(blob.type, 'image/png');
  const png = decodePng(new Uint8Array(await blob.arrayBuffer()));
  assert.equal(png.width, width);
  assert.equal(png.height, height);
  for (let y = 0; y < height; y++) {
    const row = rgba(y);
    for (let x = 0; x < width; x++) {
      assert.deepEqual(
        [...png.rgb.subarray((y * width + x) * 3, (y * width + x) * 3 + 3)],
        [row[x * 4], row[x * 4 + 1], row[x * 4 + 2]],
        `pixel ${x},${y}`,
      );
    }
  }
});

test('createPngWriter refuses too many rows and an unfinished image', async () => {
  const writer = createPngWriter(1, 2);
  await assert.rejects(writer.write(new Uint8Array(12), 3), /more rows/);
  await writer.write(new Uint8Array(4), 1);
  await assert.rejects(writer.finish(), /1 of 2 rows/);
});
