import assert from 'node:assert/strict';
import { afterEach, beforeEach, mock, test } from 'node:test';
import { fitToVisualViewport } from './visualViewportFit.ts';

const FULL = 700;
const KEYBOARD_UP = 400;
const SETTLED_MS = 1000;

class FakeElement {
  style = { height: '', marginTop: '' };
  isContentEditable = false;
  tag: string;
  constructor(tag: string) {
    this.tag = tag;
  }
  matches(selector: string) {
    return selector.split(', ').includes(this.tag);
  }
  contains() {
    return true;
  }
  scrollIntoView() {}
}

class FakeViewport extends EventTarget {
  scale = 1;
  height = FULL;
  pageTop = 0;
}

class FakeDocument extends EventTarget {
  documentElement = { clientHeight: FULL };
  body = new FakeElement('body');
  activeElement = this.body;
}

const GLOBALS = ['window', 'document', 'HTMLElement'] as const;
const saved = GLOBALS.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));

let vv: FakeViewport;
let doc: FakeDocument;
let shell: FakeElement;
let cleanup: () => void;

function setGlobal(name: string, value: unknown) {
  Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
}

function focus(el: FakeElement) {
  doc.activeElement = el;
  doc.dispatchEvent(new Event('focusin'));
}

function blur() {
  doc.activeElement = doc.body;
  doc.dispatchEvent(new Event('focusout'));
}

function resizeTo(height: number) {
  vv.height = height;
  vv.dispatchEvent(new Event('resize'));
}

beforeEach(() => {
  mock.timers.enable({ apis: ['setTimeout'] });
  vv = new FakeViewport();
  doc = new FakeDocument();
  shell = new FakeElement('div');
  setGlobal('window', { visualViewport: vv });
  setGlobal('document', doc);
  setGlobal('HTMLElement', FakeElement);
  cleanup = fitToVisualViewport(shell as unknown as HTMLElement);
});

afterEach(() => {
  cleanup();
  mock.timers.reset();
  GLOBALS.forEach((name, i) => {
    const descriptor = saved[i];
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else Reflect.deleteProperty(globalThis, name);
  });
});

test('the shell follows the viewport while the keyboard opens and closes', () => {
  assert.equal(shell.style.height, '');
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  assert.equal(shell.style.height, '400px');
  resizeTo(FULL);
  assert.equal(shell.style.height, '');
});

test('blur restores the shell when the viewport never reports the keyboard closing', () => {
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  blur();
  assert.equal(shell.style.height, '400px', 'kept while the keyboard is closing');
  mock.timers.tick(SETTLED_MS);
  assert.equal(shell.style.height, '');
  assert.equal(shell.style.marginTop, '');

  // A late event that still carries the stale size must not shrink it again.
  vv.dispatchEvent(new Event('scroll'));
  assert.equal(shell.style.height, '');
});

test('focusing a field again fits the shell even without a resize event', () => {
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  blur();
  mock.timers.tick(SETTLED_MS);
  focus(new FakeElement('textarea'));
  assert.equal(shell.style.height, '400px');
});

test('moving between fields keeps the shell fitted', () => {
  const editor = new FakeElement('div');
  editor.isContentEditable = true;
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  for (const next of [new FakeElement('input'), editor, new FakeElement('iframe')]) {
    blur();
    focus(next);
    mock.timers.tick(SETTLED_MS);
    assert.equal(shell.style.height, '400px');
  }
});

test('a window blur that leaves the field active keeps the shell fitted', () => {
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  doc.dispatchEvent(new Event('focusout'));
  mock.timers.tick(SETTLED_MS);
  assert.equal(shell.style.height, '400px');
});

test('cleanup clears the styles and detaches every listener', () => {
  focus(new FakeElement('textarea'));
  resizeTo(KEYBOARD_UP);
  cleanup();
  assert.equal(shell.style.height, '');
  focus(new FakeElement('textarea'));
  vv.dispatchEvent(new Event('resize'));
  assert.equal(shell.style.height, '');
});
