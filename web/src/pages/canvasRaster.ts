// Client-side rasterizer for Live Canvas frames.
//
// `rasterizeDocument` turns a document into a size-bounded JPEG data URI by
// serializing it into an SVG <foreignObject>, loading that as an image and
// drawing it onto a <canvas>. Nothing leaves the browser except the encoded
// image, which the viewer then POSTs through the authenticated result uplink.
//
// The function runs in two places:
//   - in the dashboard page, on a parsed copy of a non-scriptable frame
//     (svg / markdown / text), and
//   - inside a sandboxed `html` frame, through the bridge in
//     `canvasHtmlDocument`, which embeds `rasterizeDocument.toString()`.
// It must therefore stay self-contained: no references to anything outside
// its own body, and only language features every supported browser runs.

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

/** Decoded byte size of a base64 data URI. */
export function dataUrlBytes(dataUrl: string): number {
  const comma = dataUrl.indexOf(',');
  const b64 = comma >= 0 ? dataUrl.slice(comma + 1) : dataUrl;
  const padding = b64.endsWith('==') ? 2 : b64.endsWith('=') ? 1 : 0;
  return Math.floor((b64.length * 3) / 4) - padding;
}

export async function rasterizeDocument(source: Document, opts: RasterOptions): Promise<RasterResult> {
  const width = Math.max(1, Math.round(opts.width));
  const height = Math.max(1, Math.round(opts.height));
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

  const xhtml = new XMLSerializer().serializeToString(root);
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
