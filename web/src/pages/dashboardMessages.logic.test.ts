import assert from 'node:assert/strict';
import test from 'node:test';

import {
  parseAgentList,
  parseMessageKinds,
  parseMessageSort,
  serializeMessageKinds,
  shortSessionId,
  snippetParts,
} from './dashboardMessages.logic.ts';

test('kinds default to chat and keep canonical order', () => {
  assert.deepEqual(parseMessageKinds(null), ['chat']);
  assert.deepEqual(parseMessageKinds('x'), ['chat']);
  assert.deepEqual(parseMessageKinds('tool,chat,x'), ['chat', 'tool']);
  assert.equal(serializeMessageKinds(['chat']), '');
  assert.equal(serializeMessageKinds(['chat', 'tool']), 'chat,tool');
});

test('sort falls back to relevance', () => {
  assert.equal(parseMessageSort('size'), 'size');
  assert.equal(parseMessageSort('bogus'), 'relevance');
  assert.equal(parseMessageSort(null), 'relevance');
});

test('agent list is trimmed and deduped', () => {
  assert.deepEqual(parseAgentList(' a,,b,a '), ['a', 'b']);
  assert.deepEqual(parseAgentList(null), []);
});

test('long session ids are shortened', () => {
  assert.equal(shortSessionId('0123456789abcdef'), '01234567…');
  assert.equal(shortSessionId('operator-1'), 'operator-1');
});

test('snippet splits into highlighted parts', () => {
  assert.deepEqual(snippetParts('…x <b>苹果</b> y'), [
    { text: '…x ', hit: false },
    { text: '苹果', hit: true },
    { text: ' y', hit: false },
  ]);
  assert.deepEqual(snippetParts('<b>a</b><b>b</b>'), [
    { text: 'a', hit: true },
    { text: 'b', hit: true },
  ]);
});
