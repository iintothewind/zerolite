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

// ── measureDocument on a minimal fake DOM ──────────────────────────────────
// Only what measureDocument reads: tag names, child nodes, boxes, computed
// style, a Range for text, and the scroll/viewport sizes.

type Box = { x: number; y: number; w: number; h: number };
interface FakeNode {
  nodeType: number;
  tagName?: string;
  nodeValue?: string;
  childNodes: FakeNode[];
  box?: Box;
  css: Record<string, string>;
  getBoundingClientRect(): DOMRect;
}

function rect(b: Box | undefined) {
  const r = b || { x: 0, y: 0, w: 0, h: 0 };
  return { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h, width: r.w, height: r.h } as DOMRect;
}

function el(tagName: string, box: Box | undefined, css: Record<string, string>, ...children: FakeNode[]): FakeNode {
  return { nodeType: 1, tagName, childNodes: children, box, css, getBoundingClientRect: () => rect(box) };
}

function text(value: string, box: Box): FakeNode {
  return { nodeType: 3, nodeValue: value, childNodes: [], box, css: {}, getBoundingClientRect: () => rect(box) };
}

function fakeDocument(page: { width: number; height: number; viewport: number; background?: string }, ...content: FakeNode[]) {
  const body = el('body', undefined, { backgroundColor: page.background || 'rgb(255, 255, 255)' }, ...content);
  const root = el('html', undefined, { backgroundColor: 'rgba(0, 0, 0, 0)' }, el('head', undefined, {}), body);
  const defaults: Record<string, string> = {
    display: 'block',
    visibility: 'visible',
    overflowX: 'visible',
    backgroundColor: 'rgba(0, 0, 0, 0)',
    backgroundImage: 'none',
    boxShadow: 'none',
    outlineStyle: 'none',
    outlineWidth: '0px',
  };
  const computed = (node: FakeNode) => {
    const all: Record<string, string> = { ...defaults, ...node.css };
    return {
      ...all,
      getPropertyValue: (name: string) => {
        if (name in all) return all[name]!;
        if (name.endsWith('-style')) return 'none';
        if (name.endsWith('-width')) return '0px';
        return 'rgba(0, 0, 0, 0)';
      },
    };
  };
  const doc = {
    documentElement: Object.assign(root, { clientWidth: page.width, scrollWidth: page.width, scrollHeight: page.height }),
    body: Object.assign(body, { scrollHeight: page.height }),
    defaultView: { scrollX: 0, scrollY: 0, innerHeight: page.viewport, getComputedStyle: computed },
    createRange: () => {
      let node: FakeNode | null = null;
      return {
        selectNodeContents: (n: FakeNode) => {
          node = n;
        },
        getBoundingClientRect: () => rect(node ? node.box : undefined),
      };
    },
  };
  return doc as unknown as Document;
}

test('measureDocument crops to the drawn content with a margin, not the page', () => {
  // A small chart in a full-width, transparent wrapper, on a tall page.
  const doc = fakeDocument(
    { width: 1200, height: 3000, viewport: 900 },
    el(
      'div',
      { x: 0, y: 0, w: 1200, h: 3000 },
      {},
      el('h1', { x: 100, y: 80, w: 300, h: 40 }, {}, text('Title', { x: 100, y: 80, w: 120, h: 40 })),
      el('svg', { x: 100, y: 140, w: 400, h: 300 }, {}),
    ),
  );
  assert.deepEqual(measureDocument(doc, 50000), {
    x: 84,
    y: 64,
    width: 432,
    height: 392,
    layoutWidth: 1200,
    layoutHeight: 456,
    truncated: false,
  });
});

test('measureDocument keeps boxes that paint and ignores the page background', () => {
  const doc = fakeDocument(
    { width: 1000, height: 2000, viewport: 800, background: 'rgb(30, 30, 36)' },
    // Same colour as the page: not content.
    el('section', { x: 0, y: 0, w: 1000, h: 2000 }, { backgroundColor: 'rgb(30, 30, 36)' }),
    // A full-width bar of its own colour: content.
    el('header', { x: 0, y: 0, w: 1000, h: 60 }, { backgroundColor: 'rgb(200, 0, 0)' }),
    // Bordered card.
    el('div', { x: 300, y: 500, w: 200, h: 100 }, {
      'border-top-style': 'solid',
      'border-top-width': '1px',
      'border-top-color': 'rgb(0, 0, 0)',
    }),
    // Hidden and undisplayed content does not count.
    el('p', { x: 0, y: 1800, w: 500, h: 20 }, { visibility: 'hidden' }, text('hidden', { x: 0, y: 1800, w: 60, h: 20 })),
    el('p', { x: 0, y: 1900, w: 500, h: 20 }, { display: 'none' }, text('gone', { x: 0, y: 1900, w: 60, h: 20 })),
    // Whitespace-only text does not count.
    text('   \n  ', { x: 0, y: 1950, w: 10, h: 10 }),
  );
  const extent = measureDocument(doc, 50000);
  assert.deepEqual([extent.x, extent.y, extent.width, extent.height], [0, 0, 1000, 616]);
});

test('measureDocument exports the whole page when nothing is drawn, and caps the height', () => {
  const empty = fakeDocument({ width: 800, height: 600, viewport: 600 });
  assert.deepEqual(measureDocument(empty, 50000), {
    x: 0,
    y: 0,
    width: 800,
    height: 600,
    layoutWidth: 800,
    layoutHeight: 600,
    truncated: false,
  });
  const long = fakeDocument(
    { width: 800, height: 9000, viewport: 600 },
    el('img', { x: 10, y: 100, w: 500, h: 8000 }, {}),
  );
  const extent = measureDocument(long, 1000);
  assert.deepEqual([extent.y, extent.height, extent.layoutHeight, extent.truncated], [84, 1000, 1084, true]);
});

// ── exportXhtmlPng with fake Image / canvas ────────────────────────────────

async function exportWithFakes(opts: Parameters<typeof exportXhtmlPng>[1]) {
  const sources: string[] = [];
  const g = globalThis as Record<string, unknown>;
  const saved = { Image: g.Image, document: g.document };
  g.Image = class {
    onload: (() => void) | null = null;
    onerror: (() => void) | null = null;
    set src(value: string) {
      sources.push(decodeURIComponent(value.slice(value.indexOf(',') + 1)));
      queueMicrotask(() => this.onload && this.onload());
    }
  };
  g.document = {
    createElement: () => {
      const canvas = {
        width: 0,
        height: 0,
        getContext: () => ({
          fillStyle: '',
          fillRect() {},
          drawImage() {},
          getImageData: () => ({ data: new Uint8ClampedArray(canvas.width * canvas.height * 4) }),
        }),
      };
      return canvas;
    },
  };
  try {
    const out = await exportXhtmlPng('<html/>', opts, createPngWriter);
    return { out, sources };
  } finally {
    g.Image = saved.Image;
    g.document = saved.document;
  }
}

test('exportXhtmlPng draws only the area, laid out at the page size', async () => {
  const { out, sources } = await exportWithFakes({
    x: 84,
    y: 64,
    width: 432,
    height: 392,
    layoutWidth: 1200,
    layoutHeight: 456,
    scale: 3,
  });
  assert.deepEqual([out.width, out.height, out.tiles], [1296, 1176, 1]);
  assert.match(sources[0]!, /viewBox="84 64 432 392"/);
  assert.match(sources[0]!, /<foreignObject x="0" y="0" width="1200" height="456">/);
});

test('exportXhtmlPng raises the scale for a small area, up to the cap', async () => {
  const small = await exportWithFakes({
    width: 400,
    height: 300,
    scale: 3,
    maxScale: 6,
    minLongEdge: 2400,
  });
  assert.deepEqual([small.out.width, small.out.height], [2400, 1800], '6x reaches 2400 px');
  const tiny = await exportWithFakes({ width: 100, height: 50, scale: 3, maxScale: 6, minLongEdge: 2400 });
  assert.deepEqual([tiny.out.width, tiny.out.height], [600, 300], 'capped at 6x');
  const large = await exportWithFakes({ width: 1200, height: 900, scale: 3, maxScale: 6, minLongEdge: 2400 });
  assert.deepEqual([large.out.width, large.out.height], [3600, 2700], 'already large: stays 3x');
  const middle = await exportWithFakes({ width: 500, height: 200, scale: 3, maxScale: 6, minLongEdge: 2400 });
  assert.deepEqual([middle.out.width, middle.out.height], [2500, 1000], 'whole-number scale: 5x');
});
