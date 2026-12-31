import {
  areaCrop,
  capturedArea,
  createPngWriter,
  exportXhtmlPng,
  findContentBox,
  measureDocument,
  rasterizeXhtml,
  serializeDocument,
  type CapturedArea,
} from './canvasRaster.ts';
import { readFrameOutline } from './canvasOutline.logic.ts';
import { readFrameGeometry } from './canvasSelection.logic.ts';

/** The html frame's CSP. Without network only inline scripts run and
 *  `fetch` is blocked; `[canvas] allow_network` adds http(s) script URLs and
 *  http(s) `fetch`. */
function htmlFrameCsp(allowNetwork: boolean): string {
  const scriptSrc = allowNetwork ? "'unsafe-inline' https: http:" : "'unsafe-inline'";
  const styleSrc = allowNetwork ? "'unsafe-inline' https: http:" : "'unsafe-inline'";
  const fontSrc = allowNetwork ? 'data: https: http:' : 'data:';
  const connectSrc = allowNetwork ? 'https: http:' : "'none'";
  return `<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src ${scriptSrc}; style-src ${styleSrc}; img-src data: blob: https: http:; font-src ${fontSrc}; connect-src ${connectSrc}; form-action 'none'; object-src 'none'; frame-src 'none'; base-uri 'none'">`;
}

/** Marker on every bridge message, both directions. */
export const CANVAS_BRIDGE_TAG = '__zcCanvas';

/** What the dashboard asks an `html` frame to do. */
export type CanvasBridgeOp =
  | { op: 'eval'; expression: string }
  | {
      op: 'capture';
      /** Area to capture in page CSS px (scroll ignored); the page when null. */
      crop: { x: number; y: number; w: number; h: number } | null;
      maxEdge: number;
      maxBytes: number;
      maxHeight: number;
      minLongEdge?: number;
      maxScale?: number;
      /** Without `crop`: trim to the drawn content, keeping this margin (CSS px). */
      margin: number;
    }
  | { op: 'export'; scale: number; maxScale: number; minLongEdge: number; margin: number; maxHeight: number }
  | { op: 'geometry' }
  /** The visible elements, at most `limit`. */
  | { op: 'outline'; limit: number }
  /** Stop the running request `target` (an export); no answer follows. */
  | { op: 'cancel'; target: string };

/** Request the dashboard posts into an `html` frame. */
export type CanvasBridgeRequest = CanvasBridgeOp & { __zcCanvas: 1; id: string };

/** The frame's answer. */
export interface CanvasBridgeReply {
  __zcCanvas: 1;
  id: string;
  /** Absent on progress messages, which come before the answer. */
  ok?: boolean;
  /** `eval`: a string; `capture`: a {@link CanvasCaptureValue};
   *  `export`: a {@link CanvasExportValue};
   *  `geometry`: a `FrameGeometry`; `outline`: a `FrameOutline`. */
  value?: unknown;
  error?: string;
  /** `export` only: tiles done, tiles in all. */
  progress?: [number, number];
}

/** What a `capture` answers with. */
export interface CanvasCaptureValue {
  dataUrl: string;
  /** The part of the page shown, when the request named no `crop`. */
  area?: CapturedArea;
}

/** What an `export` answers with. */
export interface CanvasExportValue {
  blob: Blob;
  width: number;
  height: number;
  /** The page was taller than `maxHeight`; the image stops there. */
  truncated: boolean;
}

// Runs inside the sandboxed frame (opaque origin, scripts allowed). It answers
// only its parent, and only bridge-tagged messages:
//   eval    — runs the expression through an inserted inline <script> (the
//             frame CSP allows inline scripts but not eval()), first as an
//             expression, then as a function body, and replies with the
//             JSON-serialized value;
//   capture — rasterizes the live document into a bounded JPEG: the area
//             asked for, else the drawn part of the page (findContentBox);
//   export  — draws the drawn part of the page (findContentBox) into one
//             full-resolution PNG, posting progress messages before the
//             answer (see canvasRaster.ts);
//   cancel  — stops a running export at its next tile (the dashboard gave
//             the frame to an agent request).
const bridgeSource = `(function () {
  // A WebGL drawing buffer is cleared once the browser has shown it, so reading
  // it later (capture, export) gives blank pixels and no error. Keep it.
  var getContext = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type, attributes) {
    if (!/webgl/.test(type)) return getContext.apply(this, arguments);
    return getContext.call(this, type, Object.assign({}, attributes, { preserveDrawingBuffer: true }));
  };
  var serializeDocument = ${serializeDocument.toString()};
  var rasterize = ${rasterizeXhtml.toString()};
  var measure = ${measureDocument.toString()};
  var exportPng = ${exportXhtmlPng.toString()};
  var findBox = ${findContentBox.toString()};
  var toArea = ${capturedArea.toString()};
  var cropOf = ${areaCrop.toString()};
  var pngWriter = ${createPngWriter.toString()};
  var geometry = ${readFrameGeometry.toString()};
  var outline = ${readFrameOutline.toString()};
  var results = (window.__zcEvalResults = {});
  var cancelled = {};
  function serialize(value) {
    if (value === undefined) return 'undefined';
    if (typeof Node !== 'undefined' && value instanceof Node) {
      return JSON.stringify(value.outerHTML !== undefined ? value.outerHTML : value.textContent);
    }
    try {
      var text = JSON.stringify(value);
      return text === undefined ? String(value) : text;
    } catch (e) {
      return String(value);
    }
  }
  function run(id, body) {
    var syntaxError = null;
    function onError(ev) { syntaxError = ev.message || 'syntax error'; ev.preventDefault(); }
    window.addEventListener('error', onError);
    var script = document.createElement('script');
    script.text = 'window.__zcEvalResults[' + JSON.stringify(id) + '] = (async () => ' + body + ')();';
    (document.head || document.documentElement).appendChild(script);
    script.remove();
    window.removeEventListener('error', onError);
    if (Object.prototype.hasOwnProperty.call(results, id)) {
      var promise = results[id];
      delete results[id];
      return { promise: promise };
    }
    return { error: syntaxError || 'the expression did not run' };
  }
  async function evaluate(id, expression) {
    var attempt = run(id, '(\\n' + expression + '\\n)');
    if (attempt.error) attempt = run(id, '{\\n' + expression + '\\n}');
    if (attempt.error) throw new Error(attempt.error);
    return serialize(await attempt.promise);
  }
  function background() {
    var de = document.documentElement;
    var bg = getComputedStyle(document.body || de).backgroundColor;
    if (!bg || bg === 'transparent' || bg === 'rgba(0, 0, 0, 0)') bg = getComputedStyle(de).backgroundColor;
    if (!bg || bg === 'transparent' || bg === 'rgba(0, 0, 0, 0)') bg = '#ffffff';
    return bg;
  }
  async function capture(m) {
    var de = document.documentElement;
    var width = Math.max(de.clientWidth, window.innerWidth || 0);
    var height = Math.min(Math.max(de.scrollHeight, window.innerHeight || 0), m.maxHeight);
    if (m.crop && m.crop.y >= height) throw new Error('the region starts below the page (' + Math.round(height) + ' CSS px tall)');
    var xhtml = serializeDocument(document);
    var fill = background();
    var area = m.crop ? undefined : toArea(await findBox(xhtml, { width: width, height: height }, m.margin, fill), width, height);
    var out = await rasterize(xhtml, {
      width: width, height: height, crop: m.crop || cropOf(area), background: fill,
      maxEdge: m.maxEdge, maxBytes: m.maxBytes, pixelRatio: window.devicePixelRatio || 1,
      minLongEdge: m.minLongEdge, maxScale: m.maxScale
    });
    return { dataUrl: out.dataUrl, area: area };
  }
  async function exportPage(m, onProgress) {
    var extent = measure(document, m.maxHeight);
    var xhtml = serializeDocument(document);
    var fill = background();
    var box = (await findBox(xhtml, extent, m.margin, fill)) || { x: 0, y: 0, width: extent.width, height: extent.height };
    var out = await exportPng(xhtml, {
      x: box.x, y: box.y, width: box.width, height: box.height,
      layoutWidth: extent.width, layoutHeight: extent.height,
      scale: m.scale, maxScale: m.maxScale, minLongEdge: m.minLongEdge,
      background: fill, onProgress: onProgress
    }, pngWriter);
    return { blob: out.blob, width: out.width, height: out.height, truncated: extent.truncated };
  }
  window.addEventListener('message', async function (ev) {
    if (ev.source !== window.parent) return;
    var m = ev.data;
    if (!m || m.${CANVAS_BRIDGE_TAG} !== 1 || typeof m.id !== 'string') return;
    if (m.op === 'cancel') {
      if (typeof m.target === 'string') cancelled[m.target] = true;
      return;
    }
    function reply(r) { r.${CANVAS_BRIDGE_TAG} = 1; r.id = m.id; window.parent.postMessage(r, '*'); }
    try {
      if (m.op === 'eval') reply({ ok: true, value: await evaluate(m.id, String(m.expression)) });
      else if (m.op === 'capture') reply({ ok: true, value: await capture(m) });
      else if (m.op === 'geometry') reply({ ok: true, value: geometry(window) });
      else if (m.op === 'outline') reply({ ok: true, value: outline(window, m.limit) });
      else if (m.op === 'export') {
        reply({ ok: true, value: await exportPage(m, function (done, total) {
          if (cancelled[m.id]) throw new Error('cancelled');
          window.parent.postMessage({ ${CANVAS_BRIDGE_TAG}: 1, id: m.id, progress: [done, total] }, '*');
        }) });
      }
      else reply({ ok: false, error: 'unknown canvas bridge request' });
    } catch (e) {
      reply({ ok: false, error: String((e && e.message) || e) });
    } finally {
      delete cancelled[m.id];
    }
  });
})();`;

export function canvasHtmlDocument(
  content: string,
  options: { allowNetwork?: boolean } = {},
): string {
  // Install the policy before parsing user HTML. The HTML parser preserves body
  // attributes and literal tag text (e.g. inside <textarea> or scripts) and
  // closes <head> automatically for fragments or full documents. The bridge
  // script runs next, before any frame content, so the frame's own scripts
  // cannot run ahead of it.
  return `<!DOCTYPE html><html><head>${htmlFrameCsp(options.allowNetwork === true)}<script>${bridgeSource}</script>${content}`;
}
