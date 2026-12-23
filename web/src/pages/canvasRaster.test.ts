import assert from 'node:assert/strict';
import test from 'node:test';
import { inflateSync } from 'node:zlib';
import {
  areaCrop,
  capturedArea,
  createPngWriter,
  dataUrlBytes,
  exportXhtmlPng,
  findContentBox,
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
  for (const fn of [capturedArea, areaCrop, serializeDocument, rasterizeXhtml, measureDocument, findContentBox, exportXhtmlPng, createPngWriter]) {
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

// ── measureDocument ─────────────────────────────────────────────────────────

function fakePage(page: { width: number; scrollWidth?: number; height: number; viewport: number; overflowX?: string }) {
  const style = { overflowX: page.overflowX || 'visible' };
  const body = { scrollHeight: page.height };
  return {
    documentElement: { clientWidth: page.width, scrollWidth: page.scrollWidth || page.width, scrollHeight: page.height },
    body,
    defaultView: { innerHeight: page.viewport, getComputedStyle: () => style },
  } as unknown as Document;
}

test('measureDocument covers the laid-out page, at least the viewport, up to the cap', () => {
  assert.deepEqual(measureDocument(fakePage({ width: 1200, height: 400, viewport: 900 }), 50000), {
    width: 1200,
    height: 900,
    truncated: false,
  });
  assert.deepEqual(measureDocument(fakePage({ width: 1200, scrollWidth: 1500, height: 3000, viewport: 900 }), 50000), {
    width: 1500,
    height: 3000,
    truncated: false,
  });
  assert.deepEqual(
    measureDocument(fakePage({ width: 1200, scrollWidth: 1500, height: 3000, viewport: 900, overflowX: 'hidden' }), 1000),
    { width: 1200, height: 1000, truncated: true },
  );
});

// ── Fake Image / canvas for the rasterizing functions ──────────────────────

interface DrawCall {
  args: number[];
}

/**
 * Runs `fn` with a fake `Image` (records its SVG) and a fake `document` whose
 * canvases record fills and drawImage calls and read back `pixels` (or zeros).
 */
async function withFakeRaster<T>(
  fn: () => Promise<T>,
  pixels?: (w: number, h: number) => Uint8ClampedArray,
): Promise<{ value: T; svgs: string[]; draws: DrawCall[]; fills: string[] }> {
  const svgs: string[] = [];
  const draws: DrawCall[] = [];
  const fills: string[] = [];
  const g = globalThis as Record<string, unknown>;
  const saved = { Image: g.Image, document: g.document };
  g.Image = class {
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    set src(value: string) {
      svgs.push(decodeURIComponent(value.slice(value.indexOf(',') + 1)));
      queueMicrotask(() => this.onload && this.onload());
    }
  };
  g.document = {
    createElement: () => {
      const canvas = {
        width: 0,
        height: 0,
        toDataURL: () => 'data:image/jpeg;base64,AAAA',
        getContext: () => {
          const ctx = {
            fillStyle: '',
            fillRect() {
              fills.push(ctx.fillStyle);
            },
            drawImage(_image: unknown, ...args: number[]) {
              draws.push({ args });
            },
            getImageData: () => ({
              data: pixels ? pixels(canvas.width, canvas.height) : new Uint8ClampedArray(canvas.width * canvas.height * 4),
            }),
          };
          return ctx;
        },
      };
      return canvas;
    },
  };
  try {
    return { value: await fn(), svgs, draws, fills };
  } finally {
    g.Image = saved.Image;
    g.document = saved.document;
  }
}

/** A w x h RGBA image of `bg` with the rectangle `box` painted `fg`. */
function paint(w: number, h: number, bg: number[], fg: number[], box: { x: number; y: number; w: number; h: number } | null) {
  const px = new Uint8ClampedArray(w * h * 4);
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const inside = box && x >= box.x && x < box.x + box.w && y >= box.y && y < box.y + box.h;
      px.set(inside ? fg : bg, (y * w + x) * 4);
    }
  }
  return px;
}

test('findContentBox trims the edge colour and keeps a margin, inside the page', async () => {
  const run = await withFakeRaster(
    () => findContentBox('<html/>', { width: 400, height: 300 }, 16, '#f1f5f9'),
    (w, h) => paint(w, h, [241, 245, 249, 255], [59, 130, 246, 255], { x: 100, y: 50, w: 120, h: 80 }),
  );
  assert.deepEqual(run.value, { x: 84, y: 34, width: 152, height: 112 });
  // Drawn at the page's own size (vw/vh), onto a canvas filled with the export background.
  assert.match(run.svgs[0]!, /^<svg xmlns="http:\/\/www.w3.org\/2000\/svg" width="400" height="300">/);
  assert.deepEqual(run.fills, ['#f1f5f9']);
  assert.deepEqual(run.draws[0]!.args, [0, 0, 400, 300, 0, 0, 400, 300]);

  const edge = await withFakeRaster(
    () => findContentBox('<html/>', { width: 400, height: 300 }, 16),
    (w, h) => paint(w, h, [0, 0, 0, 0], [255, 0, 0, 255], { x: 0, y: 290, w: 10, h: 10 }),
  );
  assert.deepEqual(edge.value, { x: 0, y: 274, width: 26, height: 26 }, 'clamped to the page');
});

test('a whole-frame screenshot covers the drawn box, or the page when nothing is drawn', () => {
  const area = capturedArea({ x: 307, y: 484, width: 632, height: 632 }, 1246, 1600);
  assert.deepEqual(area, { region: [307, 484, 632, 632], page: [1246, 1600] });
  assert.deepEqual(areaCrop(area), { x: 307, y: 484, w: 632, h: 632 });
  assert.deepEqual(capturedArea(null, 1246.4, 1600), { region: [0, 0, 1246, 1600], page: [1246, 1600] });
});

test('findContentBox returns null for a blank page and samples a big page at low resolution', async () => {
  const blank = await withFakeRaster(
    () => findContentBox('<html/>', { width: 200, height: 100 }, 16, '#ffffff'),
    (w, h) => paint(w, h, [255, 255, 255, 255], [0, 0, 0, 255], null),
  );
  assert.equal(blank.value, null);

  const big = await withFakeRaster(
    () => findContentBox('<html/>', { width: 2000, height: 16000 }, 0),
    (w, h) => paint(w, h, [255, 255, 255, 255], [0, 0, 0, 255], { x: 500, y: 1000, w: 100, h: 100 }),
  );
  // 32 Mpx is sampled at s = 0.5: 1000 x 8000 px, mapped back to page px.
  assert.deepEqual(big.draws[0]!.args, [0, 0, 2000, 16000, 0, 0, 1000, 8000]);
  assert.deepEqual(big.value, { x: 1000, y: 2000, width: 200, height: 200 });
});

test('exportXhtmlPng draws only the area, from one SVG at the layout size', async () => {
  const run = await withFakeRaster(() =>
    exportXhtmlPng(
      '<html/>',
      { x: 84, y: 64, width: 432, height: 392, layoutWidth: 1200, layoutHeight: 1229, scale: 3, background: '#fff' },
      createPngWriter,
    ),
  );
  assert.deepEqual([run.value.width, run.value.height, run.value.tiles], [1296, 1176, 1]);
  assert.equal(run.svgs.length, 1);
  assert.match(run.svgs[0]!, /width="1200" height="1229"><foreignObject x="0" y="0" width="1200" height="1229">/);
  assert.deepEqual(run.draws[0]!.args, [84, 64, 432, 392, 0, 0, 1296, 1176]);
});

test('exportXhtmlPng tiles a tall area on whole CSS px', async () => {
  const run = await withFakeRaster(() =>
    exportXhtmlPng('<html/>', { width: 1000, height: 6000, scale: 3, maxTilePixels: 9000000 }, createPngWriter),
  );
  // 3000 px wide: 3000-row tiles, each a whole 1000 CSS px.
  assert.deepEqual(
    run.draws.map((d) => d.args),
    [
      [0, 0, 1000, 1000, 0, 0, 3000, 3000],
      [0, 1000, 1000, 1000, 0, 0, 3000, 3000],
      [0, 2000, 1000, 1000, 0, 0, 3000, 3000],
      [0, 3000, 1000, 1000, 0, 0, 3000, 3000],
      [0, 4000, 1000, 1000, 0, 0, 3000, 3000],
      [0, 5000, 1000, 1000, 0, 0, 3000, 3000],
    ],
  );
  assert.equal(run.value.tiles, 6);
});

test('exportXhtmlPng raises the scale for a small area, up to the cap', async () => {
  const size = async (width: number, height: number) => {
    const run = await withFakeRaster(() =>
      exportXhtmlPng('<html/>', { width, height, scale: 3, maxScale: 6, minLongEdge: 2400 }, createPngWriter),
    );
    return [run.value.width, run.value.height];
  };
  assert.deepEqual(await size(400, 300), [2400, 1800], '6x reaches 2400 px');
  assert.deepEqual(await size(100, 50), [600, 300], 'capped at 6x');
  assert.deepEqual(await size(1200, 900), [3600, 2700], 'already large: stays 3x');
  assert.deepEqual(await size(500, 200), [2500, 1000], 'whole-number scale: 5x');
});

test('rasterizeXhtml draws a small region larger, within the scale and edge caps', async () => {
  const shot = async (crop: { x: number; y: number; w: number; h: number }, maxEdge = 1600) => {
    const run = await withFakeRaster(() =>
      rasterizeXhtml('<html/>', {
        width: 1500,
        height: 3000,
        crop,
        maxEdge,
        maxBytes: 512 * 1024,
        pixelRatio: 1,
        minLongEdge: 1200,
        maxScale: 4,
      }),
    );
    return { size: [run.value.width, run.value.height], source: run.draws[0]!.args.slice(0, 4) };
  };
  // 600 wide -> 2x to reach 1200; the source rect is the region in page px.
  assert.deepEqual(await shot({ x: 236, y: 1259, w: 600, h: 249 }), { size: [1200, 498], source: [236, 1259, 600, 249] });
  // 100 wide would need 12x: capped at 4x.
  assert.deepEqual((await shot({ x: 0, y: 0, w: 100, h: 50 })).size, [400, 200]);
  // Already large: stays 1x; the edge cap still holds.
  assert.deepEqual((await shot({ x: 0, y: 0, w: 1400, h: 300 })).size, [1400, 300]);
  assert.deepEqual((await shot({ x: 0, y: 0, w: 600, h: 300 }, 1000)).size, [1000, 500]);
});
