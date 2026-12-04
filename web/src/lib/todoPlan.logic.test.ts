import assert from 'node:assert/strict';
import test from 'node:test';

import {
  latestTodoPlan,
  parseTodoArgs,
  todoLabel,
  todoLayoutForWidth,
  todoProgress,
  type TodoItem,
} from './todoPlan.logic.ts';

const todoWrite = (args: unknown) => ({ toolCall: { name: 'TodoWrite', args } });

test('parseTodoArgs accepts a valid list and drops an empty activeForm', () => {
  assert.deepEqual(
    parseTodoArgs({
      todos: [
        { content: 'Read code', status: 'completed', priority: 'high' },
        { content: 'Write fix', status: 'in_progress', activeForm: 'Writing fix' },
        { content: 'Test', status: 'pending', activeForm: '' },
      ],
    }),
    [
      { content: 'Read code', status: 'completed' },
      { content: 'Write fix', status: 'in_progress', activeForm: 'Writing fix' },
      { content: 'Test', status: 'pending' },
    ],
  );
});

test('parseTodoArgs rejects what the runtime rejects', () => {
  assert.equal(parseTodoArgs({ todos: [{ content: 'a', status: 'done' }] }), null);
  assert.equal(parseTodoArgs({ todos: [{ content: '', status: 'pending' }] }), null);
  assert.equal(parseTodoArgs({ todos: { content: 'a', status: 'pending' } }), null);
  assert.equal(parseTodoArgs('{"todos": [{"content": "a", "status": "pending"}]'), null);
  assert.equal(parseTodoArgs({ todos: [{ content: 'a', status: 'pending' }, 'b'] }), null);
});

test('parseTodoArgs treats a missing priority as valid', () => {
  assert.deepEqual(parseTodoArgs({ todos: [{ content: 'a', status: 'pending' }] }), [
    { content: 'a', status: 'pending' },
  ]);
});

test('latestTodoPlan picks the newest parseable TodoWrite call', () => {
  const older = todoWrite({ todos: [{ content: 'old', status: 'pending' }] });
  const newer = todoWrite({ todos: [{ content: 'new', status: 'in_progress' }] });
  const shell = { toolCall: { name: 'shell', args: { todos: [{ content: 'x', status: 'pending' }] } } };
  assert.deepEqual(latestTodoPlan([older, {}, newer, shell]), [{ content: 'new', status: 'in_progress' }]);
  assert.deepEqual(latestTodoPlan([older, todoWrite({ todos: 'bad' })]), [{ content: 'old', status: 'pending' }]);
  assert.deepEqual(latestTodoPlan([older, todoWrite({ todos: [] })]), []);
  assert.equal(latestTodoPlan([shell, {}]), null);
});

test('todoLabel uses activeForm only for the in-progress item', () => {
  assert.equal(todoLabel({ content: 'Write fix', status: 'in_progress', activeForm: 'Writing fix' }), 'Writing fix');
  assert.equal(todoLabel({ content: 'Write fix', status: 'in_progress' }), 'Write fix');
  assert.equal(todoLabel({ content: 'Write fix', status: 'pending', activeForm: 'Writing fix' }), 'Write fix');
});

test('todoProgress counts completed items and finds the first in-progress one', () => {
  const items: TodoItem[] = [
    { content: 'a', status: 'completed' },
    { content: 'b', status: 'in_progress' },
    { content: 'c', status: 'in_progress' },
    { content: 'd', status: 'completed' },
    { content: 'e', status: 'pending' },
  ];
  const { done, total, current } = todoProgress(items);
  assert.equal(done, 2);
  assert.equal(total, 5);
  assert.equal(current, items[1]);
  assert.equal(todoProgress([{ content: 'a', status: 'pending' }]).current, undefined);
});

test('todoLayoutForWidth follows the sm and lg breakpoints', () => {
  assert.equal(todoLayoutForWidth(639), 'sheet');
  assert.equal(todoLayoutForWidth(640), 'drawer');
  assert.equal(todoLayoutForWidth(1023), 'drawer');
  assert.equal(todoLayoutForWidth(1024), 'sidebar');
});
