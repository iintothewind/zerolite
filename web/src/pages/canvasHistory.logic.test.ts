import assert from 'node:assert/strict';
import test from 'node:test';

import {
  appendFrameMeta,
  copyText,
  formatFrameTime,
  formatFrameTimeFull,
  frameShownAfterRemoval,
  mergeHistory,
  metaOf,
  previewOf,
  removeFrameMeta,
  shortFrameId,
  type FrameMeta,
} from './canvasHistory.logic.ts';

const meta = (id: string): FrameMeta => ({
  frame_id: id,
  content_type: 'html',
  timestamp: '2026-12-16T13:42:52Z',
  preview: id,
});

test('frame time reads yy-MM-dd HH:mm in local time, seconds only in the full form', () => {
  const local = new Date(2026, 11, 6, 9, 5, 7).toISOString();
  assert.equal(formatFrameTime(local), '26-12-06 09:05');
  assert.equal(formatFrameTimeFull(local), '2026-12-06 09:05:07');
  assert.equal(formatFrameTime('not a date'), 'not a date');
});

test('short id is the first 8 characters', () => {
  assert.equal(shortFrameId('49d8da7f-1234-4abc-8def-0123456789ab'), '49d8da7f');
});

test('preview collapses whitespace and stops at 80 characters', () => {
  assert.equal(previewOf('<p>\n   hi   there</p>\n'), '<p> hi there</p>');
  assert.equal(previewOf('x'.repeat(200)).length, 80);
  assert.equal(
    metaOf({ frame_id: 'f', content_type: 'svg', timestamp: 't', content: '<svg/>' }).preview,
    '<svg/>',
  );
});

test('a frame seen twice is listed once, and the list keeps the newest entries', () => {
  const list = appendFrameMeta([meta('a')], meta('b'));
  assert.equal(appendFrameMeta(list, meta('b')), list);
  assert.deepEqual(
    appendFrameMeta([meta('a'), meta('b')], meta('c'), 2).map((m) => m.frame_id),
    ['b', 'c'],
  );
});

test('stored history comes first, then frames that arrived while it loaded', () => {
  const merged = mergeHistory([meta('a'), meta('b')], [meta('b'), meta('c')]);
  assert.deepEqual(
    merged.map((m) => m.frame_id),
    ['a', 'b', 'c'],
  );
});

test('a removed frame leaves the list, and the last one empties it', () => {
  const list = [meta('a'), meta('b'), meta('c')];
  assert.deepEqual(removeFrameMeta(list, 'b', meta('c')).map((m) => m.frame_id), ['a', 'c']);
  assert.deepEqual(removeFrameMeta([meta('a')], 'a', null), []);
});

test('after a removal the live frame is shown unless an older frame is on screen', () => {
  const [a, b, c] = [meta('a'), meta('b'), meta('c')];
  // The live frame c was removed while shown: b, now live, is shown.
  assert.equal(frameShownAfterRemoval(c, 'c', 'c', b), b);
  // An older frame a is on screen and another one was removed: keep a.
  assert.equal(frameShownAfterRemoval(a, 'b', 'c', c), a);
  // The removed frame was the older one on screen: back to the live frame.
  assert.equal(frameShownAfterRemoval(a, 'a', 'c', c), c);
  assert.equal(frameShownAfterRemoval(null, 'c', 'c', b), b);
  assert.equal(frameShownAfterRemoval(c, 'c', 'c', null), null);
});

test('copy uses the clipboard on a secure page', async () => {
  const written: string[] = [];
  const ok = await copyText('id-1', {
    isSecureContext: true,
    clipboard: { writeText: async (text) => void written.push(text) },
    execCopy: () => assert.fail('selection copy not expected'),
  });
  assert.equal(ok, true);
  assert.deepEqual(written, ['id-1']);
});

test('copy over plain http falls back to the selection copy', async () => {
  const copied: string[] = [];
  const ok = await copyText('id-2', {
    isSecureContext: false,
    clipboard: undefined,
    execCopy: (text) => {
      copied.push(text);
      return true;
    },
  });
  assert.equal(ok, true);
  assert.deepEqual(copied, ['id-2']);
});

test('copy reports failure when nothing copied, so the id can be shown instead', async () => {
  const ok = await copyText('id-3', {
    isSecureContext: true,
    clipboard: {
      writeText: async () => {
        throw new Error('denied');
      },
    },
    execCopy: () => false,
  });
  assert.equal(ok, false);
});
