import assert from 'node:assert/strict';
import test from 'node:test';

import { composerEnterAction, type ComposerEnterKey } from './composerEnter.logic.ts';

const enter: ComposerEnterKey = { key: 'Enter', ctrlKey: false, metaKey: false, composing: false };

test('Enter is a newline and Ctrl/Cmd+Enter sends', () => {
  assert.equal(composerEnterAction(enter), 'default');
  assert.equal(composerEnterAction({ ...enter, ctrlKey: true }), 'send');
  assert.equal(composerEnterAction({ ...enter, metaKey: true }), 'send');
});

test('an IME composition and other keys are left alone', () => {
  assert.equal(composerEnterAction({ ...enter, composing: true }), 'default');
  assert.equal(composerEnterAction({ ...enter, composing: true, ctrlKey: true }), 'default');
  assert.equal(composerEnterAction({ ...enter, key: 'a', ctrlKey: true }), 'default');
});
