// Region selection in the canvas window: the user draws boxes over the frame,
// and the chat receives their coordinates as text (no image). Boxes are drawn
// in the frame's viewport (CSS px from the iframe's top-left); the text gives
// them in page CSS px (scroll added) and, when the frame's content is one SVG,
// in that SVG's user units (its viewBox), which is what an agent edits.

/** A box in CSS px. */
export interface SelectionBox {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** What the frame reports so viewport boxes can be placed on the page. */
export interface FrameGeometry {
  scrollX: number;
  scrollY: number;
  /** The page's laid-out size in CSS px. */
  page: { width: number; height: number };
  /**
   * The SVG that is a direct child of `<body>` (an svg frame, or an html page
   * that is one SVG): its viewBox and the inverse of its screen CTM, which maps
   * a viewport point to its user units. `null` when there is none.
   */
  svg: { viewBox: string | null; matrix: [number, number, number, number, number, number] } | null;
}

/** Most boxes one selection holds. */
export const MAX_SELECTION_BOXES = 10;

/**
 * The boxes of a selection, with the frame they were drawn on: they belong to
 * that frame's layout, so another frame on screen shows none of them, and
 * they come back when that frame is shown again (after an agent request took
 * the canvas for a moment).
 */
export interface FrameSelection {
  frameId: string | null;
  boxes: SelectionBox[];
}

export const EMPTY_SELECTION: FrameSelection = { frameId: null, boxes: [] };

/** The boxes drawn on `frameId`. */
export function boxesOn(selection: FrameSelection, frameId: string | null | undefined): SelectionBox[] {
  return frameId != null && selection.frameId === frameId ? selection.boxes : [];
}

/** `box` added on `frameId`; boxes of another frame are dropped. */
export function addBoxOn(selection: FrameSelection, frameId: string, box: SelectionBox): FrameSelection {
  const boxes = boxesOn(selection, frameId);
  if (boxes.length >= MAX_SELECTION_BOXES) return selection;
  return { frameId, boxes: [...boxes, box] };
}

/** The selection without box `index` of `frameId`. */
export function removeBoxOn(selection: FrameSelection, frameId: string, index: number): FrameSelection {
  return { frameId, boxes: boxesOn(selection, frameId).filter((_, i) => i !== index) };
}

/** Smallest box side the window keeps, in CSS px (a click is not a box). */
export const MIN_SELECTION_SIDE = 8;

/**
 * Read a frame's geometry from its window. Self-contained (no imports, no
 * template literals): the html frame bridge embeds it with `toString()`, and
 * the dashboard calls it on same-origin, script-free frames.
 */
export function readFrameGeometry(win: Window): FrameGeometry {
  var doc = win.document;
  var de = doc.documentElement;
  var svg: SVGSVGElement | null = null;
  for (var el = doc.body ? doc.body.firstElementChild : null; el; el = el.nextElementSibling) {
    if (el.localName === 'svg') {
      svg = el as SVGSVGElement;
      break;
    }
  }
  var mapping: FrameGeometry['svg'] = null;
  var ctm = svg && svg.getScreenCTM ? svg.getScreenCTM() : null;
  if (svg && ctm) {
    var inv = ctm.inverse();
    mapping = { viewBox: svg.getAttribute('viewBox'), matrix: [inv.a, inv.b, inv.c, inv.d, inv.e, inv.f] };
  }
  return {
    scrollX: win.scrollX || 0,
    scrollY: win.scrollY || 0,
    page: { width: Math.max(de.scrollWidth, de.clientWidth), height: Math.max(de.scrollHeight, de.clientHeight) },
    svg: mapping,
  };
}

/** The bounding box of `box` after the affine map `m` ([a, b, c, d, e, f]). */
export function mapBox(box: SelectionBox, m: [number, number, number, number, number, number]): SelectionBox {
  const [a, b, c, d, e, f] = m;
  const corners = [
    [box.x, box.y],
    [box.x + box.w, box.y],
    [box.x, box.y + box.h],
    [box.x + box.w, box.y + box.h],
  ].map(([x, y]) => [a * x! + c * y! + e, b * x! + d * y! + f]);
  const xs = corners.map((p) => p[0]!);
  const ys = corners.map((p) => p[1]!);
  const x = Math.min(...xs);
  const y = Math.min(...ys);
  return { x, y, w: Math.max(...xs) - x, h: Math.max(...ys) - y };
}

function round(n: number): number {
  // One decimal for small user units (a 0-10 viewBox), whole numbers otherwise.
  const r = Math.abs(n) < 100 ? Math.round(n * 10) / 10 : Math.round(n);
  return Object.is(r, -0) ? 0 : r;
}

function xywh(box: SelectionBox): string {
  return [box.x, box.y, box.w, box.h].map(round).join(',');
}

/**
 * The text the chat receives for a selection: a header naming the canvas and
 * frame, how to read the numbers, then one line per box.
 */
export function describeSelection(
  canvasId: string,
  frame: { frame_id: string; content_type: string },
  boxes: SelectionBox[],
  geometry: FrameGeometry,
): string {
  const { page, svg } = geometry;
  const header =
    `[Canvas selection] canvas "${canvasId}", frame ${frame.frame_id.slice(0, 8)} (${frame.content_type}), ` +
    `page ${round(page.width)}x${round(page.height)} CSS px` +
    (svg ? (svg.viewBox ? `, svg viewBox ${svg.viewBox}` : ', svg without viewBox') : '');
  const legend =
    'Each box is x,y,width,height: page = CSS px from the top-left of the page' +
    (svg ? '; svg = the SVG\'s own user units (the coordinates in its source)' : '') +
    '.';
  const lines = boxes.map((box, i) => {
    const onPage = { x: box.x + geometry.scrollX, y: box.y + geometry.scrollY, w: box.w, h: box.h };
    return `${i + 1}: page ${xywh(onPage)}` + (svg ? ` · svg ${xywh(mapBox(box, svg.matrix))}` : '');
  });
  const hint =
    "The boxes' content is not attached. To see a box, call canvas screenshot with region " +
    '[x,y,width,height] set to its page numbers.';
  return [header, legend, ...lines, hint].join('\n');
}

/** A finished drag as a box, or `null` when it is too small to be one. */
export function boxFromDrag(
  start: { x: number; y: number },
  end: { x: number; y: number },
): SelectionBox | null {
  const box = {
    x: Math.min(start.x, end.x),
    y: Math.min(start.y, end.y),
    w: Math.abs(end.x - start.x),
    h: Math.abs(end.y - start.y),
  };
  return box.w >= MIN_SELECTION_SIDE && box.h >= MIN_SELECTION_SIDE ? box : null;
}
