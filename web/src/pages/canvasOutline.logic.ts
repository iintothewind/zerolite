// The structure of a canvas frame as laid out: which elements it shows and
// where. The agent's `outline` action gets it as text.

import { mapBox, round, xywh, type FrameGeometry, type SelectionBox } from './canvasSelection.logic.ts';

export interface OutlineItem {
  /** `tag#id.class`, or `tag[n]` (the n-th of its tag in the document, from 1) without an id. */
  sel: string;
  /** Own text, label or value, shortened; '' when there is none. */
  text: string;
  /** Attributes that tell similar elements apart, e.g. `fill=#fff`; may be ''. */
  attrs: string;
  /** Page CSS px. */
  box: SelectionBox;
}

export interface FrameOutline {
  /** Visible elements found; more than `items.length` when the list was cut. */
  total: number;
  /** In document order. */
  items: OutlineItem[];
}

/** Most elements an `outline` lists. */
export const MAX_OUTLINE_ITEMS = 200;

/**
 * List the visible elements of a frame, at most `limit`: when there are more,
 * elements that say something themselves (text, controls, images, shapes, an
 * id) go before plain containers, then larger ones before smaller ones.
 * Self-contained (no imports, no template literals): the html frame bridge
 * embeds it with `toString()`, and the dashboard calls it on same-origin,
 * script-free frames.
 */
export function readFrameOutline(win: Window, limit: number): FrameOutline {
  var doc = win.document;
  var root = doc.body || doc.documentElement;
  var de = doc.documentElement;
  var pageW = Math.max(de.scrollWidth, de.clientWidth);
  var pageH = Math.max(de.scrollHeight, de.clientHeight);
  var skip = /^(script|style|noscript|template|head|meta|link|title|desc|metadata|defs|clippath|mask|pattern|marker|symbol|lineargradient|radialgradient|filter|br|option|optgroup)$/;
  var speaks = /^(input|select|textarea|button|img|image|canvas|video|audio|iframe|svg|path|rect|circle|ellipse|line|polyline|polygon|use|hr)$/;
  var counts: Record<string, number> = {};
  var found: { order: number; rank: number; area: number; item: OutlineItem }[] = [];
  var clean = function (s: string | null | undefined) {
    var t = (s || '').replace(/\s+/g, ' ').trim();
    return t.length > 60 ? t.slice(0, 59) + '\u2026' : t;
  };
  // The n in tag[n] counts every element of the tag, hidden ones too, so that
  // querySelectorAll(tag)[n - 1] is the same element.
  var numbers = new Map<Element, number>();
  doc.querySelectorAll('*').forEach(function (el) {
    var name = el.localName;
    counts[name] = (counts[name] || 0) + 1;
    numbers.set(el, counts[name]!);
  });
  var walk = function (el: Element) {
    var tag = el.localName.toLowerCase();
    if (skip.test(tag)) return;
    var style = win.getComputedStyle(el);
    if (style.display === 'none' || style.opacity === '0') return;
    var r = el.getBoundingClientRect();
    var x = r.left + (win.scrollX || 0);
    var y = r.top + (win.scrollY || 0);
    var seenW = Math.min(pageW, x + r.width) - Math.max(0, x);
    var seenH = Math.min(pageH, y + r.height) - Math.max(0, y);
    // A horizontal or vertical line has one zero side; nothing drawn has two.
    var drawn = (r.width > 0 || r.height > 0) && seenW >= 0 && seenH >= 0;
    if (el !== root && drawn && style.visibility === 'visible') {
      var own = '';
      for (var n = el.firstChild; n; n = n.nextSibling) if (n.nodeType === 3) own += n.nodeValue + ' ';
      var get = function (name: string) {
        return el.getAttribute(name) || '';
      };
      var text = clean(own);
      var attrs: string[] = [];
      if (tag === 'input' || tag === 'select' || tag === 'textarea') {
        var field = el as HTMLInputElement;
        // The property, not the attribute: it is lower case and never made up.
        var type = field.type;
        if (tag === 'input') attrs.push('type=' + type);
        if (get('name')) attrs.push('name=' + clean(get('name')));
        text = type === 'password' ? '' : clean(field.value);
        if (!text) text = clean(get('placeholder'));
      }
      if (!text) text = clean(get('aria-label') || get('alt'));
      var fill = get('fill');
      if (fill && fill !== 'none') attrs.push('fill=' + clean(fill));
      else if (get('stroke')) attrs.push('stroke=' + clean(get('stroke')));
      var speaking = !!text || !!el.id || speaks.test(tag);
      // A container with nothing of its own (no text, id or class) only adds noise.
      if (speaking || el.classList.length > 0 || !el.firstElementChild) {
        var sel = el.localName;
        if (el.id) sel += '#' + clean(el.id);
        for (var c = 0; c < el.classList.length && c < 2; c++) sel += '.' + clean(el.classList[c]);
        if (!el.id) sel += '[' + numbers.get(el) + ']';
        found.push({
          order: found.length,
          rank: speaking ? 0 : 1,
          area: Math.max(seenW, 1) * Math.max(seenH, 1),
          item: { sel: sel, text: text, attrs: attrs.join(' '), box: { x: x, y: y, w: r.width, h: r.height } },
        });
      }
    }
    for (var child = el.firstElementChild; child; child = child.nextElementSibling) walk(child);
  };
  walk(root);
  var kept = found;
  if (found.length > limit) {
    kept = found
      .slice()
      .sort(function (a, b) {
        return a.rank - b.rank || b.area - a.area;
      })
      .slice(0, limit)
      .sort(function (a, b) {
        return a.order - b.order;
      });
  }
  return {
    total: found.length,
    items: kept.map(function (f) {
      return f.item;
    }),
  };
}

/** `box` (page CSS px) in the user units of the frame's SVG. */
export function toSvgUnits(box: SelectionBox, geometry: FrameGeometry): SelectionBox | null {
  if (!geometry.svg) return null;
  const inViewport = { ...box, x: box.x - geometry.scrollX, y: box.y - geometry.scrollY };
  return mapBox(inViewport, geometry.svg.matrix);
}

/** One element as text, without its box: `button#go "Save"`. */
export function outlineLabel(item: OutlineItem): string {
  return item.sel + (item.attrs ? ` ${item.attrs}` : '') + (item.text ? ` ${JSON.stringify(item.text)}` : '');
}

/** How a selected box and an element lie: the element is in the box, crosses
 *  its edge, is beside it, or surrounds it. */
export type BoxRelation = 'inside' | 'touching' | 'near' | 'around';

/** Most elements named per selected box. */
const MAX_NEARBY = 3;
/** How far from the box an element may be and still be named, CSS px. */
const NEAR_DISTANCE = 40;

/**
 * The elements a selected `box` (page CSS px) points at, most telling first:
 * those it holds or crosses, the most covered first; else, or when it only
 * crosses some, the closest ones beside it. An element around the box (a card,
 * the background) is named only when nothing is inside or crossed, and only
 * the smallest one.
 */
export function elementsAt(
  box: SelectionBox,
  items: OutlineItem[],
): { item: OutlineItem; rel: BoxRelation }[] {
  const hit: { item: OutlineItem; rel: BoxRelation; covered: number }[] = [];
  const near: { item: OutlineItem; distance: number }[] = [];
  let around: OutlineItem | null = null;
  for (const item of items) {
    const b = item.box;
    const w = Math.min(box.x + box.w, b.x + b.w) - Math.max(box.x, b.x);
    const h = Math.min(box.y + box.h, b.y + b.h) - Math.max(box.y, b.y);
    if (w < 0 || h < 0) {
      const distance = Math.hypot(Math.max(0, -w), Math.max(0, -h));
      if (distance <= NEAR_DISTANCE) near.push({ item, distance });
    } else if (b.x >= box.x && b.y >= box.y && b.x + b.w <= box.x + box.w && b.y + b.h <= box.y + box.h) {
      hit.push({ item, rel: 'inside', covered: w * h });
    } else if (b.x <= box.x && b.y <= box.y && b.x + b.w >= box.x + box.w && b.y + b.h >= box.y + box.h) {
      if (!around || b.w * b.h <= around.box.w * around.box.h) around = item;
    } else {
      hit.push({ item, rel: 'touching', covered: w * h });
    }
  }
  hit.sort((a, b) => b.covered - a.covered);
  near.sort((a, b) => a.distance - b.distance);
  const out: { item: OutlineItem; rel: BoxRelation }[] = hit.map(({ item, rel }) => ({ item, rel }));
  if (out.length === 0 && around) out.push({ item: around, rel: 'around' });
  if (!hit.some((h) => h.rel === 'inside')) out.push(...near.map(({ item }) => ({ item, rel: 'near' as const })));
  return out.slice(0, MAX_NEARBY);
}

/** The elements at `box` as one line: `touching ellipse[5] fill=red; near p#a "Hi"`. */
export function describeElementsAt(box: SelectionBox, items: OutlineItem[]): string {
  const found = elementsAt(box, items);
  if (found.length === 0) return 'no nearby elements';
  return found.map(({ item, rel }) => `${rel} ${outlineLabel(item)}`).join('; ');
}

/** The text the `outline` action returns: a header, how to read the numbers, a line per element. */
export function describeOutline(outline: FrameOutline, geometry: FrameGeometry): string {
  const { page, svg } = geometry;
  const cut = outline.total > outline.items.length;
  const header =
    `Page ${round(page.width)}x${round(page.height)}` +
    (svg ? (svg.viewBox ? `, viewBox ${svg.viewBox}` : ', svg without viewBox') : '') +
    `, ${outline.total} visible elements` +
    (cut ? `; TRUNCATED to ${outline.items.length}: text, controls and shapes first, then by size` : '');
  if (outline.items.length === 0) return header;
  const legend =
    `element x,y,w,h in page CSS px${svg ? ' (svg: SVG user units)' : ''}; ` +
    'tag[n] is the n-th of that tag; SVG boxes leave out the stroke:';
  const lines = outline.items.map((item) => {
    const units = toSvgUnits(item.box, geometry);
    return `${outlineLabel(item)} ${xywh(item.box)}${units ? ` (svg ${xywh(units)})` : ''}`;
  });
  return [header, legend, ...lines].join('\n');
}
