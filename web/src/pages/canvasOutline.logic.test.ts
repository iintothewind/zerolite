import assert from 'node:assert/strict';
import test from 'node:test';
import { describeElementsAt, describeOutline, readFrameOutline, type OutlineItem } from './canvasOutline.logic.ts';
import type { FrameGeometry } from './canvasSelection.logic.ts';

const item = (sel: string, box: [number, number, number, number], text = '', attrs = ''): OutlineItem => ({
  sel,
  text,
  attrs,
  box: { x: box[0], y: box[1], w: box[2], h: box[3] },
});

const page = { width: 1246, height: 1600 };
const plain: FrameGeometry = { scrollX: 0, scrollY: 0, page, svg: null };

test('readFrameOutline can be embedded in the frame bridge', () => {
  const source = readFrameOutline.toString();
  const rebuilt = new Function(`return (${source});`)();
  assert.equal(typeof rebuilt, 'function');
  assert.ok(!source.includes('`') && !source.includes('${'), 'no template syntax');
  assert.ok(!source.toLowerCase().includes('</script'));
});

test('describeOutline writes a header, a legend and a line per element', () => {
  const text = describeOutline(
    { total: 2, items: [item('h1#top', [0, 0, 1246, 40], 'Say "hi"'), item('input[1]', [8, 50, 200, 30], '', 'type=text')] },
    plain,
  );
  const lines = text.split('\n');
  assert.equal(lines[0], 'Page 1246x1600, 2 visible elements');
  assert.match(lines[1]!, /page CSS px;/);
  assert.equal(lines[2], 'h1#top "Say \\"hi\\"" 0,0,1246,40');
  assert.equal(lines[3], 'input[1] type=text 8,50,200,30');
});

test('describeOutline adds SVG user units, taking the scroll off first', () => {
  // The drawing sits at viewport (100, 200), 2 CSS px per unit; page scrolled by 50.
  const geometry: FrameGeometry = {
    scrollX: 0,
    scrollY: 50,
    page,
    svg: { viewBox: '0 0 600 600', matrix: [0.5, 0, 0, 0.5, -50, -100] },
  };
  const text = describeOutline({ total: 1, items: [item('ellipse[5]', [464, 496, 472, 408])] }, geometry);
  assert.match(text, /viewBox 0 0 600 600/);
  assert.match(text, /ellipse\[5\] 464,496,472,408 \(svg 182,123,236,204\)$/);
});

test('describeOutline says when the list was cut, and when it is empty', () => {
  assert.match(describeOutline({ total: 900, items: [item('p[1]', [0, 0, 1, 1])] }, plain), /900 visible elements; TRUNCATED to 1/);
  assert.equal(describeOutline({ total: 0, items: [] }, plain), 'Page 1246x1600, 0 visible elements');
});

const named = (box: [number, number, number, number], items: OutlineItem[]) =>
  describeElementsAt({ x: box[0], y: box[1], w: box[2], h: box[3] }, items);

test('a box on the gap between two parts names both, not the background', () => {
  const cat = [
    item('rect[1]', [0, 0, 600, 600]),
    item('ellipse[1]', [170, 335, 260, 210], '', 'fill=body'),
    item('ellipse[5]', [182, 123, 236, 204], '', 'fill=head'),
  ];
  // The box the user drew overlaps both edges.
  assert.equal(named([201, 291, 234, 74], cat), 'touching ellipse[5] fill=head; touching ellipse[1] fill=body');
  // Drawn inside the 8 px gap.
  assert.equal(
    named([250, 328, 60, 6], cat),
    'around rect[1]; near ellipse[1] fill=body; near ellipse[5] fill=head',
  );
});

test('a box around a button names the button alone, not its card or neighbours', () => {
  const page = [
    item('div.card[1]', [0, 0, 500, 300]),
    item('button#go', [100, 100, 80, 30], 'Save'),
    item('button#no', [200, 100, 80, 30], 'Cancel'),
  ];
  assert.equal(named([95, 95, 90, 40], page), 'inside button#go "Save"');
  assert.equal(named([110, 105, 10, 10], page), 'around button#go "Save"');
  assert.equal(named([900, 900, 50, 50], page), 'no nearby elements');
});

test('at most three elements are named, the most covered first', () => {
  const many = [1, 2, 3, 4].map((n) => item(`p[${n}]`, [0, n * 20, n * 10, 10]));
  assert.equal(named([0, 0, 100, 100], many), 'inside p[4]; inside p[3]; inside p[2]');
});
