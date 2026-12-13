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
  /** Left edge of the exported area, document CSS px (default 0). */
  x?: number;
  /** Top edge of the exported area, document CSS px (default 0). */
  y?: number;
  /** Width of the exported area, CSS px. */
  width: number;
  /** Height of the exported area, CSS px. */
  height: number;
  /** Layout width of the document, CSS px (default `x + width`). */
  layoutWidth?: number;
  /** Layout height of the document, CSS px (default `y + height`). */
  layoutHeight?: number;
  /** Output pixels per CSS px. */
  scale: number;
  /** A small area is drawn at a higher scale until its long edge reaches this many px. */
  minLongEdge?: number;
  /** Upper bound for that raised scale. */
  maxScale?: number;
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
  /** Left edge of the content box, document CSS px. */
  x: number;
  /** Top edge of the content box, document CSS px. */
  y: number;
  /** CSS px. */
  width: number;
  /** CSS px, after the cap. */
  height: number;
  /** Width the document is laid out at, CSS px. */
  layoutWidth: number;
  /** Height of the document to lay out, CSS px: down to the bottom of the box. */
  layoutHeight: number;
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
 * The area an export should cover: the box around what the page actually
 * draws, with a 16 CSS px margin, inside the laid-out document. Drawn means
 * non-blank text, replaced and graphic elements (img, svg, canvas, video,
 * form controls, hr), and elements with a visible box of their own (a
 * background unlike the page's, a background image, a border, a shadow or an
 * outline). The html/body background is the page, not content. A page with
 * nothing drawn exports whole. Height is capped at `maxHeight`.
 */
export function measureDocument(doc: Document, maxHeight: number): DocumentExtent {
  const de = doc.documentElement;
  const view = doc.defaultView;
  const body = doc.body || de;
  const MARGIN = 16;
  const style = (el: Element) => (view ? view.getComputedStyle(el) : null);
  const clipsX = (el: Element) => {
    const s = style(el);
    const o = s ? s.overflowX : 'visible';
    return o === 'hidden' || o === 'clip';
  };
  const scrollX = view ? view.scrollX : 0;
  const scrollY = view ? view.scrollY : 0;
  const layoutWidth = Math.max(
    1,
    clipsX(de) || clipsX(body) ? de.clientWidth : Math.max(de.scrollWidth, de.clientWidth),
  );
  const fullHeight = Math.max(1, de.scrollHeight, body.scrollHeight, view ? view.innerHeight : 0);

  const clear = (c: string | null | undefined) =>
    !c || c === 'transparent' || /^rgba\(.*,\s*0(\.0*)?\)$/.test(c);
  const bodyStyle = style(body);
  const rootStyle = style(de);
  let pageBackground = bodyStyle ? bodyStyle.backgroundColor : '';
  if (clear(pageBackground)) pageBackground = rootStyle ? rootStyle.backgroundColor : '';
  if (clear(pageBackground)) pageBackground = '';
  const borderShows = (s: CSSStyleDeclaration, side: string) =>
    s.getPropertyValue('border-' + side + '-style') !== 'none' &&
    s.getPropertyValue('border-' + side + '-style') !== 'hidden' &&
    parseFloat(s.getPropertyValue('border-' + side + '-width')) > 0 &&
    !clear(s.getPropertyValue('border-' + side + '-color'));
  const paintsBox = (s: CSSStyleDeclaration) =>
    (!clear(s.backgroundColor) && s.backgroundColor !== pageBackground) ||
    (!!s.backgroundImage && s.backgroundImage !== 'none') ||
    borderShows(s, 'top') ||
    borderShows(s, 'right') ||
    borderShows(s, 'bottom') ||
    borderShows(s, 'left') ||
    (!!s.boxShadow && s.boxShadow !== 'none') ||
    (!!s.outlineStyle && s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) > 0);
  const graphic = /^(img|svg|canvas|video|picture|input|textarea|select|button|hr|meter|progress)$/;
  const skipped = /^(head|script|style|template|noscript|iframe|object|embed)$/;

  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  const add = (r: { left: number; top: number; right: number; bottom: number; width: number; height: number }) => {
    if (r.width <= 0 && r.height <= 0) return;
    left = Math.min(left, r.left + scrollX);
    top = Math.min(top, r.top + scrollY);
    right = Math.max(right, r.right + scrollX);
    bottom = Math.max(bottom, r.bottom + scrollY);
  };
  const range = doc.createRange();
  const walk = (el: Element) => {
    const tag = el.tagName.toLowerCase();
    if (skipped.test(tag)) return;
    const s = style(el);
    if (s && s.display === 'none') return;
    const visible = !s || (s.visibility !== 'hidden' && s.visibility !== 'collapse');
    if (el !== de && el !== body) {
      if (graphic.test(tag)) {
        if (visible) add(el.getBoundingClientRect());
        return;
      }
      if (visible && s && paintsBox(s)) add(el.getBoundingClientRect());
    }
    const children = el.childNodes;
    for (let i = 0; i < children.length; i++) {
      const child = children[i]!;
      if (child.nodeType === 1) walk(child as Element);
      else if (child.nodeType === 3 && visible && /\S/.test(child.nodeValue || '')) {
        range.selectNodeContents(child);
        add(range.getBoundingClientRect());
      }
    }
  };
  walk(de);

  let x = 0;
  let y = 0;
  let width = layoutWidth;
  let fullBottom = fullHeight;
  if (right > left && bottom > top) {
    x = Math.max(0, Math.floor(left - MARGIN));
    y = Math.max(0, Math.floor(top - MARGIN));
    const r = Math.min(layoutWidth, Math.ceil(right + MARGIN));
    fullBottom = Math.min(fullHeight, Math.ceil(bottom + MARGIN));
    if (r > x && fullBottom > y) {
      width = r - x;
    } else {
      x = 0;
      y = 0;
      fullBottom = fullHeight;
    }
  }
  const height = Math.max(1, Math.min(fullBottom - y, maxHeight));
  return {
    x: x,
    y: y,
    width: Math.max(1, width),
    height: height,
    layoutWidth: layoutWidth,
    layoutHeight: y + height,
    truncated: fullBottom - y > maxHeight,
  };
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
 * Draw the area `x, y, width, height` of serialized XHTML, laid out at
 * `layoutWidth` x `layoutHeight`, at `scale` (raised for a small area, see
 * `minLongEdge`) into one lossless PNG. Each tile is its own
 * SVG whose intrinsic size is the tile's pixel size and whose viewBox is the
 * tile's slice of the area, so the browser renders the vector content at full
 * resolution for that slice only. Tiles are whole CSS pixels tall, so every
 * seam falls on an integer page offset.
 */
export async function exportXhtmlPng(
  xhtml: string,
  opts: ExportOptions,
  makeWriter: (width: number, height: number) => PngWriter,
): Promise<ExportResult> {
  const x = Math.round(opts.x || 0);
  const y = Math.round(opts.y || 0);
  const width = Math.max(1, Math.round(opts.width));
  const height = Math.max(1, Math.round(opts.height));
  const layoutWidth = Math.max(x + width, Math.round(opts.layoutWidth || 0));
  const layoutHeight = Math.max(y + height, Math.round(opts.layoutHeight || 0));
  // A small area is drawn larger, up to maxScale, so it stays legible. The
  // raised scale is a whole number so tile seams stay on whole CSS px.
  const raised = opts.minLongEdge ? Math.ceil(opts.minLongEdge / Math.max(width, height)) : 0;
  const wanted = Math.max(opts.scale, Math.min(raised, opts.maxScale || opts.scale));
  // A very wide page is drawn at a lower scale, so a row still fits a canvas.
  const scale = Math.min(wanted, 16384 / width);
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
      '" viewBox="' + x + ' ' + (y + py / scale) + ' ' + width + ' ' + ph / scale + '" preserveAspectRatio="none">' +
      '<foreignObject x="0" y="0" width="' + layoutWidth + '" height="' + layoutHeight + '">' + xhtml + '</foreignObject></svg>';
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
