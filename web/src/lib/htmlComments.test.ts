import assert from 'node:assert/strict';
import { test } from 'node:test';
import { stripHtmlComments as strip } from './htmlComments.ts';

test('inline and whole-line comments are removed', () => {
  assert.equal(strip('a <!-- x --> b'), 'a  b');
  assert.equal(strip('line1\n<!-- note -->\nline2'), 'line1\nline2');
  assert.equal(strip('a <!-- x --> b <!-- y --> c'), 'a  b  c');
});

test('a comment spanning lines is removed with the text around it kept', () => {
  assert.equal(strip('before <!-- one\ntwo\nthree --> after\nnext'), 'before \n after\nnext');
  assert.equal(strip('<!--\nhidden\n-->\n\ntext'), '\ntext');
});

test('an unclosed comment is left as written', () => {
  const s = 'keep <!-- open\nand this';
  assert.equal(strip(s), s);
});

test('comments in code are kept', () => {
  const fenced = '```html\n<!-- in code -->\n```';
  assert.equal(strip(fenced), fenced);
  assert.equal(strip('use `<!-- x -->` here'), 'use `<!-- x -->` here');
});
