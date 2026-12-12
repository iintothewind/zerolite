// Client-side rasterizer for Live Canvas frames.
//
// A frame becomes an image in two steps: `serializeDocument` turns the live
// document into XHTML, and that XHTML is drawn through an SVG <foreignObject>
// onto a <canvas>:
//   - `rasterizeXhtml` makes the size-bounded JPEG the agent's `screenshot`
//     and the region tool use;
//   - `exportXhtmlPng` makes the user's full-page export: every tile drawn at
//     `scale`, streamed through `createPngWriter` into one PNG, so the result
//     is not bound by the browser's canvas size limit.
// Nothing leaves the browser except the encoded image.
//
// These functions run in two places:
//   - in the dashboard page, on a copy of a non-scriptable frame
//     (svg / markdown / text), and
//   - inside a sandboxed `html` frame, through the bridge in
//     `canvasHtmlDocument`, which embeds each function's `toString()`.
// Each must therefore stay self-contained: no reference to anything outside
// its own body (a production build renames module-level names), and only
// language features every supported browser runs. Where one needs another, the
// caller passes it in.

export interface RasterCrop {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface RasterOptions {
  /** Layout width of the document, CSS px. */
  width: number;
  /** Layout height to capture, CSS px. */
  height: number;
  /** Area to keep, in document CSS px; the whole capture when absent. */
  crop?: RasterCrop | null;
  /** Fill behind the content (JPEG has no alpha). */
  background?: string;
  /** Longest output edge, px. */
  maxEdge: number;
  /** Largest decoded image size, bytes. */
  maxBytes: number;
  /** Upper bound for the output pixel ratio. */
  pixelRatio?: number;
}

export interface RasterResult {
  dataUrl: string;
  width: number;
  height: number;
}

export interface ExportOptions {
  /** Layout width of the document, CSS px. */
  width: number;
  /** Layout height to export, CSS px. */
  height: number;
  /** Output pixels per CSS px. */
  scale: number;
  /** Fill behind the content. */
  background?: string;
  /** Largest tile, in pixels; keeps every tile inside every browser's canvas limits. */
  maxTilePixels?: number;
  onProgress?: (done: number, total: number) => void;
}

export interface ExportResult {
  blob: Blob;
  width: number;
  height: number;
  tiles: number;
}

export interface PngWriter {
  /** Append `rows` rows of RGBA pixels (alpha is dropped). */
  write(rgba: Uint8ClampedArray | Uint8Array, rows: number): Promise<void>;
  finish(): Promise<Blob>;
}

export interface DocumentExtent {
  /** CSS px. */
  width: number;
  /** CSS px, after the cap. */
  height: number;
  /** The content is taller than the cap. */
  truncated: boolean;
}

/** Decoded byte size of a base64 data URI. */
export function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(',');
  const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
  const padding = b64.endsWith('==') ? 2 : b64.endsWith('=') ? 1 : 0;
  return Math.floor((b64.length * 3) / 4) - padding;
}

/**
 * The area an export should cover. Height is the full scroll height (up to
 * `maxHeight`). Width fits the content: a fixed-width poster exports at its own
 * width, a full-width page at the viewport width, and content past the right
 * edge counts only when the page can scroll there. The right margin mirrors
 * the left one.
 */
export function measureDocument(doc: Document, maxHeight: number): DocumentExtent {
  const de = doc.documentElement;
  const view = doc.defaultView;
  const body = doc.body || de;
  const clipsX = (el: Element) => {
    const o = view ? view.getComputedStyle(el).overflowX : 'visible';
    return o === 'hidden' || o === 'clip';
  };
  const scrollX = view ? view.scrollX : 0;
  const outer = clipsX(de) || clipsX(body) ? de.clientWidth : Math.max(de.scrollWidth, de.clientWidth);
  let minLeft = Infinity;
  let maxRight = 0;
  for (let i = 0; i < body.children.length; i++) {
    const el = body.children[i]!;
    const tag = el.tagName.toLowerCase();
    if (tag === 'script' || tag === 'style') continue;
    const r = el.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) continue;
    minLeft = Math.min(minLeft, r.left + scrollX);
    maxRight = Math.max(maxRight, r.right + scrollX);
  }
  const fitted = maxRight > 0 ? Math.ceil(maxRight + Math.max(0, minLeft)) : outer;
  const width = Math.max(1, outer > 0 ? Math.min(outer, fitted) : fitted);
  const full = Math.max(de.scrollHeight, body.scrollHeight, view ? view.innerHeight : 0);
  return { width, height: Math.max(1, Math.min(full, maxHeight)), truncated: full > maxHeight };
}

/**
 * The live document as standalone XHTML: form values and canvas pixels are
 * copied into the markup, scripts and nested browsing contexts are dropped.
 */
export function serializeDocument(source: Document): string {
  const root = source.documentElement.cloneNode(true) as HTMLElement;

  // Live state the markup does not carry: form values and canvas pixels.
  const live = source.documentElement.querySelectorAll('input, textarea, select, canvas');
  const copies = root.querySelectorAll('input, textarea, select, canvas');
  for (let i = 0; i < live.length && i < copies.length; i++) {
    const from = live[i] as HTMLElement;
    const to = copies[i] as HTMLElement;
    const tag = from.tagName.toLowerCase();
    if (tag === 'input') {
      const input = from as HTMLInputElement;
      if (input.type === 'checkbox' || input.type === 'radio') {
        if (input.checked) to.setAttribute('checked', '');
        else to.removeAttribute('checked');
      } else {
        to.setAttribute('value', input.value);
      }
    } else if (tag === 'textarea') {
      to.textContent = (from as HTMLTextAreaElement).value;
    } else if (tag === 'select') {
      const options = (to as HTMLSelectElement).querySelectorAll('option');
      const selected = (from as HTMLSelectElement).selectedIndex;
      options.forEach((option, j) => {
        if (j === selected) option.setAttribute('selected', '');
        else option.removeAttribute('selected');
      });
    } else if (tag === 'canvas') {
      try {
        const pixels = (from as HTMLCanvasElement).toDataURL('image/png');
        const img = source.createElement('img');
        img.setAttribute('src', pixels);
        img.setAttribute('style', to.getAttribute('style') || '');
        img.setAttribute('width', String((from as HTMLCanvasElement).width));
        img.setAttribute('height', String((from as HTMLCanvasElement).height));
        to.replaceWith(img);
      } catch {
        // A tainted canvas stays blank in the capture.
      }
    }
  }
  root.querySelectorAll('script, meta[http-equiv], iframe, object, embed').forEach((n) => n.remove());
  return new XMLSerializer().serializeToString(root);
}

/** Draw serialized XHTML into a size-bounded JPEG data URI. */
export async function rasterizeXhtml(xhtml: string, opts: RasterOptions): Promise<RasterResult> {
  const width = Math.max(1, Math.round(opts.width));
  const height = Math.max(1, Math.round(opts.height));
  const svg =
    '<svg xmlns="http://www.w3.org/2000/svg" width="' + width + '" height="' + height + '">' +
    '<foreignObject x="0" y="0" width="100%" height="100%">' + xhtml + '</foreignObject></svg>';

  const image = new Image();
  await new Promise<void>((resolve, reject) => {
    image.onload = () => resolve();
    image.onerror = () => reject(new Error('the frame could not be rasterized'));
    image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
  });

  const raw = opts.crop || { x: 0, y: 0, w: width, h: height };
  const cx = Math.max(0, Math.min(width - 1, Math.round(raw.x)));
  const cy = Math.max(0, Math.min(height - 1, Math.round(raw.y)));
  const cw = Math.max(1, Math.min(width - cx, Math.round(raw.w)));
  const ch = Math.max(1, Math.min(height - cy, Math.round(raw.h)));

  const ratio = Math.max(1, Math.min(opts.pixelRatio || 1, 2));
  let scale = Math.min(ratio, opts.maxEdge / Math.max(cw, ch));
  const bytesOf = (url: string) => {
    const b64 = url.slice(url.indexOf(',') + 1);
    return Math.floor((b64.length * 3) / 4);
  };
  for (let attempt = 0; attempt < 6; attempt++) {
    const outW = Math.max(1, Math.min(opts.maxEdge, Math.round(cw * scale)));
    const outH = Math.max(1, Math.min(opts.maxEdge, Math.round(ch * scale)));
    const canvas = document.createElement('canvas');
    canvas.width = outW;
    canvas.height = outH;
    const ctx = canvas.getContext('2d');
    if (!ctx) throw new Error('no 2d canvas available');
    ctx.fillStyle = opts.background || '#ffffff';
    ctx.fillRect(0, 0, outW, outH);
    ctx.drawImage(image, cx, cy, cw, ch, 0, 0, outW, outH);
    const qualities = [0.85, 0.7, 0.55];
    for (let q = 0; q < qualities.length; q++) {
      let url: string;
      try {
        url = canvas.toDataURL('image/jpeg', qualities[q]);
      } catch {
        throw new Error('the browser refused to export the rasterized frame');
      }
      if (bytesOf(url) <= opts.maxBytes) return { dataUrl: url, width: outW, height: outH };
    }
    scale *= 0.7;
  }
  throw new Error('the capture could not be encoded under the size limit');
}

/**
 * A streaming 8-bit RGB PNG encoder: rows go through
 * `CompressionStream('deflate')` (zlib, which is what IDAT holds) as they
 * arrive, so memory holds the compressed output plus one batch of rows.
 */
export function createPngWriter(width: number, height: number): PngWriter {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  const chunk = (type: string, data: Uint8Array): Uint8Array => {
    const out = new Uint8Array(12 + data.length);
    const view = new DataView(out.buffer);
    view.setUint32(0, data.length);
    for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
    out.set(data, 8);
    let c = 0xffffffff;
    for (let i = 4; i < 8 + data.length; i++) c = table[(c ^ out[i]!) & 255]! ^ (c >>> 8);
    view.setUint32(8 + data.length, (c ^ 0xffffffff) >>> 0);
    return out;
  };
  const header = new Uint8Array(13);
  const hv = new DataView(header.buffer);
  hv.setUint32(0, width);
  hv.setUint32(4, height);
  header[8] = 8; // bit depth
  header[9] = 2; // truecolor RGB
  const parts: Uint8Array[] = [new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]), chunk('IHDR', header)];
  const stream = new CompressionStream('deflate');
  const writer = stream.writable.getWriter();
  const reader = stream.readable.getReader();
  const pump = (async () => {
    for (;;) {
      const next = await reader.read();
      if (next.done) break;
      parts.push(chunk('IDAT', next.value));
    }
  })();
  let written = 0;
  return {
    async write(rgba, rows) {
      if (written + rows > height) throw new Error('more rows than the image holds');
      const rowLen = width * 3 + 1;
      const raw = new Uint8Array(rowLen * rows);
      for (let y = 0; y < rows; y++) {
        const o = y * rowLen;
        const s = y * width * 4;
        raw[o] = 1; // "Sub" filter: each byte minus the same channel of the pixel to its left
        raw[o + 1] = rgba[s]!;
        raw[o + 2] = rgba[s + 1]!;
        raw[o + 3] = rgba[s + 2]!;
        for (let x = 1; x < width; x++) {
          const si = s + x * 4;
          const di = o + 1 + x * 3;
          raw[di] = (rgba[si]! - rgba[si - 4]!) & 255;
          raw[di + 1] = (rgba[si + 1]! - rgba[si - 3]!) & 255;
          raw[di + 2] = (rgba[si + 2]! - rgba[si - 2]!) & 255;
        }
      }
      written += rows;
      await writer.write(raw);
    },
    async finish() {
      if (written !== height) throw new Error('the image has ' + written + ' of ' + height + ' rows');
      await writer.close();
      await pump;
      parts.push(chunk('IEND', new Uint8Array(0)));
      return new Blob(parts as BlobPart[], { type: 'image/png' });
    },
  };
}

/**
 * Draw serialized XHTML at `scale` into one lossless PNG. Each tile is its own
 * SVG whose intrinsic size is the tile's pixel size and whose viewBox is the
 * tile's slice of the page, so the browser renders the vector content at full
 * resolution for that slice only. Tiles are whole CSS pixels tall, so every
 * seam falls on an integer page offset.
 */
export async function exportXhtmlPng(
  xhtml: string,
  opts: ExportOptions,
  makeWriter: (width: number, height: number) => PngWriter,
): Promise<ExportResult> {
  const width = Math.max(1, Math.round(opts.width));
  const height = Math.max(1, Math.round(opts.height));
  // A very wide page is drawn at a lower scale, so a row still fits a canvas.
  const scale = Math.min(opts.scale, 16384 / width);
  const outW = Math.round(width * scale);
  const outH = Math.round(height * scale);
  let tileH = Math.max(1, Math.min(8192, Math.floor((opts.maxTilePixels || 16000000) / outW)));
  const step = Math.max(1, Math.round(scale));
  if (tileH > step) tileH -= tileH % step;
  const tiles = Math.ceil(outH / tileH);
  const png = makeWriter(outW, outH);

  for (let t = 0; t < tiles; t++) {
    const py = t * tileH;
    const ph = Math.min(tileH, outH - py);
    const svg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="' + outW + '" height="' + ph +
      '" viewBox="0 ' + py / scale + ' ' + width + ' ' + ph / scale + '" preserveAspectRatio="none">' +
      '<foreignObject x="0" y="0" width="' + width + '" height="' + height + '">' + xhtml + '</foreignObject></svg>';
    const image = new Image();
    await new Promise<void>((resolve, reject) => {
      image.onload = () => resolve();
      image.onerror = () => reject(new Error('part ' + (t + 1) + ' of the page could not be rasterized'));
      image.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg);
    });
    const canvas = document.createElement('canvas');
    canvas.width = outW;
    canvas.height = ph;
    const ctx = canvas.getContext('2d', { willReadFrequently: true });
    if (!ctx) throw new Error('no 2d canvas available');
    ctx.fillStyle = opts.background || '#ffffff';
    ctx.fillRect(0, 0, outW, ph);
    ctx.drawImage(image, 0, 0, outW, ph);
    let pixels: Uint8ClampedArray;
    try {
      pixels = ctx.getImageData(0, 0, outW, ph).data;
    } catch {
      throw new Error('the browser refused to read back the rasterized page');
    }
    // Release the tile before encoding the next one.
    canvas.width = 0;
    canvas.height = 0;
    await png.write(pixels, ph);
    if (opts.onProgress) opts.onProgress(t + 1, tiles);
  }
  return { blob: await png.finish(), width: outW, height: outH, tiles };
}
