import assert from 'node:assert/strict';
import test from 'node:test';

import {
  EMPTY_SELECTION,
  MAX_SELECTION_BOXES,
  addBoxOn,
  boxFromDrag,
  boxesOn,
  describeSelection,
  mapBox,
  readFrameGeometry,
  removeBoxOn,
} from './canvasSelection.logic.ts';

const frame = { frame_id: '1d78f3ed-d66b-4389-8ff1-502f95d08943', content_type: 'svg' };

test('mapBox maps the corners and keeps their bounding box', () => {
  // Scale 800/1246, offset: what a 100%-wide 800-unit SVG gives.
  const s = 800 / 1246;
  assert.deepEqual(mapBox({ x: 0, y: 0, w: 1246, h: 100 }, [s, 0, 0, s, 0, 0]), { x: 0, y: 0, w: 800, h: 100 * s });
  // A 90 degree rotation turns width into height.
  assert.deepEqual(mapBox({ x: 10, y: 20, w: 30, h: 40 }, [0, 1, -1, 0, 0, 0]), { x: -60, y: 10, w: 40, h: 30 });
});

test('describeSelection lists every box in page px and svg units', () => {
  const text = describeSelection('zero', frame, [
    { x: 175, y: 128, w: 150, h: 109 },
    { x: 874, y: 140, w: 137, h: 100 },
  ], {
    scrollX: 0,
    scrollY: 500,
    page: { width: 1246, height: 1435 },
    // Viewport px -> svg units: half size, shifted (10, 20).
    svg: { viewBox: '0 0 800 600', matrix: [0.5, 0, 0, 0.5, 10, 20] },
  });
  assert.equal(
    text,
    [
      '[Canvas selection] canvas "zero", frame 1d78f3ed (svg), page 1246x1435, viewBox 0 0 800 600',
      'Boxes, x,y,w,h in page CSS px (svg: SVG user units):',
      '1: 175,628,150,109 (svg 97.5,84,75,54.5)',
      '2: 874,640,137,100 (svg 447,90,68.5,50)',
      'To see a box: canvas screenshot region=[x,y,w,h].',
    ].join('\n'),
  );
});

test('describeSelection without an SVG gives page px only', () => {
  const text = describeSelection('zero', { ...frame, content_type: 'html' }, [{ x: 1.4, y: 2.6, w: 300.2, h: 40 }], {
    scrollX: 20,
    scrollY: 0,
    page: { width: 1300, height: 900 },
    svg: null,
  });
  assert.equal(
    text,
    [
      '[Canvas selection] canvas "zero", frame 1d78f3ed (html), page 1300x900',
      'Boxes, x,y,w,h in page CSS px:',
      '1: 21.4,2.6,300,40',
      'To see a box: canvas screenshot region=[x,y,w,h].',
    ].join('\n'),
  );
});

test('describeSelection on an earlier frame says so and points at load_frame', () => {
  const geometry = { scrollX: 0, scrollY: 0, page: { width: 1300, height: 900 }, svg: null };
  const html = { ...frame, content_type: 'html' };
  const box = [{ x: 10, y: 20, w: 30, h: 40 }];
  const text = describeSelection('zero', html, box, geometry, 'f9d6e049-0000-4000-8000-000000000000');
  assert.equal(
    text,
    [
      '[Canvas selection] canvas "zero", frame 1d78f3ed (html, earlier frame; current is f9d6e049), page 1300x900',
      'Boxes, x,y,w,h in page CSS px:',
      '1: 10,20,30,40',
      'To see or change it: canvas load_frame frame_id="1d78f3ed-d66b-4389-8ff1-502f95d08943", then screenshot region=[x,y,w,h].',
    ].join('\n'),
  );
  // The live frame itself, or no live frame known: the plain wording.
  for (const live of [frame.frame_id, null, undefined]) {
    const plain = describeSelection('zero', html, box, geometry, live);
    assert.ok(!plain.includes('earlier frame'));
    assert.ok(plain.endsWith('To see a box: canvas screenshot region=[x,y,w,h].'));
  }
});

test('boxFromDrag normalises the direction and drops a click', () => {
  assert.deepEqual(boxFromDrag({ x: 100, y: 80 }, { x: 40, y: 20 }), { x: 40, y: 20, w: 60, h: 60 });
  assert.equal(boxFromDrag({ x: 10, y: 10 }, { x: 15, y: 40 }), null);
});

test('readFrameGeometry reads scroll, page size and the body SVG', () => {
  const svg = {
    localName: 'svg',
    nextElementSibling: null,
    getAttribute: (name: string) => (name === 'viewBox' ? '0 0 800 600' : null),
    getScreenCTM: () => ({ inverse: () => ({ a: 0.5, b: 0, c: 0, d: 0.5, e: -10, f: 4 }) }),
  };
  const div = { localName: 'div', nextElementSibling: svg };
  const win = {
    scrollX: 0,
    scrollY: 120,
    document: {
      documentElement: { scrollWidth: 1246, clientWidth: 1246, scrollHeight: 1435, clientHeight: 900 },
      body: { firstElementChild: div },
    },
  } as unknown as Window;
  assert.deepEqual(readFrameGeometry(win), {
    scrollX: 0,
    scrollY: 120,
    page: { width: 1246, height: 1435 },
    svg: { viewBox: '0 0 800 600', matrix: [0.5, 0, 0, 0.5, -10, 4] },
  });
  const plain = { ...win, document: { ...win.document, body: { firstElementChild: { localName: 'div', nextElementSibling: null } } } } as unknown as Window;
  assert.equal(readFrameGeometry(plain).svg, null);
});

test('readFrameGeometry is self-contained, so the frame bridge can embed it', () => {
  const source = readFrameGeometry.toString();
  assert.equal(typeof new Function(`return (${source});`)(), 'function');
  assert.ok(!source.includes('`') && !source.includes('${'), 'no template literals');
  assert.ok(!/\bimport\b|\brequire\(/.test(source), 'no imports');
});

test('boxes belong to the frame they were drawn on and come back with it', () => {
  const box = { x: 1, y: 2, w: 30, h: 40 };
  const sel = addBoxOn(addBoxOn(EMPTY_SELECTION, 'a', box), 'a', { ...box, x: 50 });
  assert.equal(boxesOn(sel, 'a').length, 2);
  // Another frame on screen (an agent request showed the live frame): none shown, none lost.
  assert.deepEqual(boxesOn(sel, 'b'), []);
  assert.equal(boxesOn(sel, 'a').length, 2);
  assert.deepEqual(boxesOn(sel, undefined), []);
  // Drawing on another frame starts that frame's selection.
  assert.deepEqual(addBoxOn(sel, 'b', box), { frameId: 'b', boxes: [box] });
  assert.deepEqual(boxesOn(removeBoxOn(sel, 'a', 0), 'a'), [{ ...box, x: 50 }]);
});

test('a selection holds at most MAX_SELECTION_BOXES boxes', () => {
  let sel = EMPTY_SELECTION;
  for (let i = 0; i < MAX_SELECTION_BOXES + 3; i++) sel = addBoxOn(sel, 'a', { x: i, y: 0, w: 10, h: 10 });
  assert.equal(boxesOn(sel, 'a').length, MAX_SELECTION_BOXES);
});

test('describeSelection ends each box line with the elements at it, asked in page px', () => {
  const asked: unknown[] = [];
  const text = describeSelection(
    'zero',
    { frame_id: '0123456789', content_type: 'html' },
    [{ x: 10, y: 20, w: 30, h: 40 }],
    { scrollX: 0, scrollY: 100, page: { width: 800, height: 2000 }, svg: null },
    null,
    (box) => {
      asked.push(box);
      return 'inside button#go "Save"';
    },
  );
  assert.deepEqual(asked, [{ x: 10, y: 120, w: 30, h: 40 }]);
  assert.match(text, /^1: 10,120,30,40: inside button#go "Save"$/m);
});
