import assert from 'node:assert/strict';
import test from 'node:test';

import {
  PREVIEW_TAIL_CHARS,
  formatReceived,
  parsePartialArgs,
  previewView,
  reducePreviews,
  type PreviewFrame,
  type ToolCallPreview,
} from './toolCallPreview.logic.ts';

const fold = (frames: PreviewFrame[], start: ToolCallPreview[] = []) =>
  frames.reduce<ToolCallPreview[]>((previews, frame) => reducePreviews(previews, frame), start);

const delta = (index: number, name: string, d: string): PreviewFrame => ({
  type: 'delta', index, name, delta: d,
});

test('deltas grow one preview per call, ordered by index', () => {
  const previews = fold([
    delta(1, 'shell', '{"command":'),
    delta(0, 'file_write', '{"path":"a"'),
    delta(1, 'shell', '"ls"}'),
  ]);
  assert.deepEqual(previews, [
    { index: 0, name: 'file_write', raw: '{"path":"a"', settled: false },
    { index: 1, name: 'shell', raw: '{"command":"ls"}', settled: false },
  ]);
});

test('a settled preview waits for its call and the call replaces it', () => {
  const settled = fold([
    delta(0, 'file_write', '{}'),
    delta(1, 'shell', '{}'),
    { type: 'settle' },
  ]);
  assert.ok(settled.every((p) => p.settled));
  const afterFirst = reducePreviews(settled, { type: 'call', name: 'file_write' });
  assert.deepEqual(afterFirst.map((p) => p.name), ['shell']);
  assert.deepEqual(reducePreviews(afterFirst, { type: 'call', name: 'shell' }), []);
  // A call with no preview (a provider that does not stream arguments).
  assert.deepEqual(reducePreviews(afterFirst, { type: 'call', name: 'web_fetch' }), afterFirst);
});

test('a stale settled preview goes when the next step shows', () => {
  const stale = fold([delta(0, 'file_write', '{}'), { type: 'settle' }]);
  // The next step's first preview reuses index 0 without merging into it.
  assert.deepEqual(fold([delta(0, 'shell', '{')], stale), [
    { index: 0, name: 'shell', raw: '{', settled: false },
  ]);
  // The next step's usage drops it while settling that step's own previews.
  assert.deepEqual(
    fold([delta(0, 'shell', '{'), { type: 'settle' }], stale).map((p) => p.name),
    ['shell'],
  );
  // A step without previews (non-streaming fallback) keeps it for its call.
  assert.deepEqual(fold([{ type: 'settle' }], stale), stale);
});

test('the end of the turn clears every preview', () => {
  assert.deepEqual(fold([delta(0, 'shell', '{'), { type: 'clear' }]), []);
});

test('partial arguments yield their complete and in-progress fields', () => {
  assert.deepEqual(parsePartialArgs(''), []);
  assert.deepEqual(parsePartialArgs('["x"]'), null);
  assert.deepEqual(parsePartialArgs('{"pa'), []);
  assert.deepEqual(parsePartialArgs('{"path": "src/a.rs", "content": "fn main() {\\n    pri'), [
    { key: 'path', value: 'src/a.rs', isString: true, complete: true },
    { key: 'content', value: 'fn main() {\n    pri', isString: true, complete: false },
  ]);
  assert.deepEqual(parsePartialArgs('{"n": 12, "o": {"a": [1, "}"]}, "s": "x"}'), [
    { key: 'n', value: '12', isString: false, complete: true },
    { key: 'o', value: '{"a": [1, "}"]}', isString: false, complete: true },
    { key: 's', value: 'x', isString: true, complete: true },
  ]);
});

test('an escape cut between slices is held back, not shown half-decoded', () => {
  const [cut] = parsePartialArgs('{"c":"a\\')!;
  assert.equal(cut!.value, 'a');
  const [unicode] = parsePartialArgs('{"c":"\\u4e2')!;
  assert.equal(unicode!.value, '');
  const [done] = parsePartialArgs('{"c":"\\u4e2d\\"\\\\\\t"')!;
  assert.equal(done!.value, '中"\\\t');
  assert.equal(done!.complete, true);
});

test('the view shows the field being written under the path it targets', () => {
  const view = previewView('{"path":"src/a.rs","content":"line 1\\nline 2');
  assert.equal(view.subject, 'src/a.rs');
  assert.equal(view.bodyKey, 'content');
  assert.equal(view.tail, 'line 1\nline 2');
  assert.equal(view.lines, 2);
  assert.equal(view.clipped, false);

  const edit = previewView('{"path":"a","old_string":"x","new_string":"y');
  assert.equal(edit.bodyKey, 'new_string');
  assert.equal(edit.tail, 'y');

  const raw = previewView('{"items":[1,2');
  assert.equal(raw.bodyKey, undefined);
  assert.equal(raw.tail, '{"items":[1,2');
});

test('a long body keeps only its tail while counting all of it', () => {
  const body = 'x\n'.repeat(PREVIEW_TAIL_CHARS);
  const raw = `{"content":"${body.split('\n').join('\\n')}`;
  const view = previewView(raw);
  assert.equal(view.clipped, true);
  assert.equal(view.tail.length, PREVIEW_TAIL_CHARS);
  assert.equal(view.lines, PREVIEW_TAIL_CHARS + 1);
  assert.equal(view.receivedChars, raw.length);
});

test('received sizes read as B, KB, MB', () => {
  assert.equal(formatReceived(512), '512 B');
  assert.equal(formatReceived(49_357), '48.2 KB');
  assert.equal(formatReceived(3 * 1024 * 1024), '3.0 MB');
});
