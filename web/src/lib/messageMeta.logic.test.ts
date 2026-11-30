import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { TurnRowId } from '../types/api.ts';
import {
  firstRowIdOfKind,
  lastRowIdOfKind,
  messageTooltip,
  stampToolRowIds,
  storedRowId,
} from './messageMeta.logic.ts';

const rows: TurnRowId[] = [
  { id: 10, kind: 'user' },
  { id: 11, kind: 'tool_call', tool_call_id: 'c1' },
  { id: 12, kind: 'tool_result', tool_call_id: 'c1' },
  { id: 13, kind: 'assistant' },
];

test('tooltip lists id and created time', () => {
  assert.equal(
    messageTooltip({ id: 48213, created: new Date(2025, 10, 29, 12, 34, 56) }),
    'id: #48213\ncreated: 25-11-29 12:34:56',
  );
});

test('tooltip is absent when nothing is known', () => {
  assert.equal(messageTooltip({}), undefined);
});

test('row id 0 names no stored row', () => {
  assert.equal(storedRowId(0), undefined);
  assert.equal(storedRowId(7), 7);
});

test('tool calls get the ids of their stored call and result rows', () => {
  const stamped = stampToolRowIds(
    { steps: [{ thinking: '', text: '', toolCalls: [{ name: 'shell', id: 'c1' }, { name: 'shell', id: 'c2' }] }] },
    rows,
  );
  const [c1, c2] = stamped.steps[0]!.toolCalls;
  assert.equal(c1!.rowId, 11);
  assert.equal(c1!.resultRowId, 12);
  assert.equal(c2!.rowId, undefined);
  assert.equal(c2!.resultRowId, undefined);
});

test('first user and last assistant row of a turn', () => {
  assert.equal(firstRowIdOfKind(rows, 'user'), 10);
  assert.equal(lastRowIdOfKind(rows, 'assistant'), 13);
});
