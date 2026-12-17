import assert from 'node:assert/strict';
import test from 'node:test';

import {
  FrameCache,
  appendFrameMeta,
  followsNewFrame,
  frameAfterAgent,
  newerFrameCount,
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

test('a new frame replaces the shown one only for a user following the live frame', () => {
  assert.equal(followsNewFrame('b', 'b', false), true);
  assert.equal(followsNewFrame(undefined, undefined, false), true);
  // An earlier frame is on screen: it stays.
  assert.equal(followsNewFrame('a', 'b', false), false);
  // Region selection or an agent request holds the view, even on the live frame.
  assert.equal(followsNewFrame('b', 'b', true), false);
});

test('after the agent the user gets back their frame, or the newest one when following', () => {
  const [a, c] = [meta('a'), meta('c')];
  assert.equal(frameAfterAgent({ frame: a, following: false }, c), a);
  assert.equal(frameAfterAgent({ frame: a, following: true }, c), c);
  // Their frame was removed meanwhile, or nothing was recorded.
  assert.equal(frameAfterAgent({ frame: null, following: false }, c), c);
  assert.equal(frameAfterAgent(null, c), c);
});

test('newer frame count is what the Latest button shows', () => {
  const list = [meta('a'), meta('b'), meta('c')];
  assert.equal(newerFrameCount(list, 'a'), 2);
  assert.equal(newerFrameCount(list, 'c'), 0);
  assert.equal(newerFrameCount(list, 'x'), 0);
  assert.equal(newerFrameCount(list, undefined), 0);
});

test('the frame cache is bounded by count and by memory, least recently used out first', () => {
  const frame = (id: string, chars: number) => ({ frame_id: id, content: 'x'.repeat(chars) });
  const byCount = new FrameCache<ReturnType<typeof frame>>(2, 1 << 20);
  byCount.put(frame('a', 1));
  byCount.put(frame('b', 1));
  assert.ok(byCount.get('a'), 'a is now the most recently used');
  byCount.put(frame('c', 1));
  assert.equal(byCount.get('b'), undefined);
  assert.ok(byCount.get('a'));
  assert.equal(byCount.size, 2);

  // 100 chars take 200 bytes: a 450-byte budget holds two of them.
  const byBytes = new FrameCache<ReturnType<typeof frame>>(20, 450);
  byBytes.put(frame('a', 100));
  byBytes.put(frame('b', 100));
  byBytes.put(frame('c', 100));
  assert.equal(byBytes.size, 2);
  assert.equal(byBytes.bytes, 400);
  assert.equal(byBytes.get('a'), undefined);
  // Putting the same frame again does not count it twice.
  byBytes.put(frame('c', 100));
  assert.equal(byBytes.bytes, 400);
  // One frame over the budget is kept alone.
  byBytes.put(frame('big', 1000));
  assert.equal(byBytes.size, 1);
  assert.equal(byBytes.bytes, 2000);
  byBytes.delete('big');
  assert.equal(byBytes.bytes, 0);
  byBytes.put(frame('d', 1));
  byBytes.clear();
  assert.equal(byBytes.size, 0);
  assert.equal(byBytes.bytes, 0);
});
