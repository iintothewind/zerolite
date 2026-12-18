import assert from 'node:assert/strict';
import { test } from 'node:test';
import { escapeNonMathDollars as fix } from './mathDollars.ts';

test('prices and shell variables become literal dollars', () => {
  assert.equal(fix('It costs $5 and the other one $10.'), 'It costs \\$5 and the other one \\$10.');
  assert.equal(fix('Set $HOME and $PATH before running.'), 'Set \\$HOME and \\$PATH before running.');
  assert.equal(fix('Price: $3.50 per unit, total $7.'), 'Price: \\$3.50 per unit, total \\$7.');
  assert.equal(fix('only one $ here'), 'only one \\$ here');
  assert.equal(fix('from $5 to $10'), 'from \\$5 to \\$10');
});

test('variables without spaces around them (Chinese text, bold) stay text', () => {
  assert.equal(fix('用 $HOME、$PATH'), '用 \\$HOME、\\$PATH');
  assert.equal(fix('变量$HOME和$PATH'), '变量\\$HOME和\\$PATH');
  assert.equal(fix('**$HOME** and **$PATH**'), '**\\$HOME** and **\\$PATH**');
  assert.equal(fix('${HOME}和${PATH}'), '\\${HOME}和\\${PATH}');
});

test('inline math next to Chinese text still works', () => {
  assert.equal(fix('其中$x$是变量'), '其中$x$是变量');
  assert.equal(fix('面积为$\\pi r^2$。'), '面积为$\\pi r^2$。');
});

test('real inline math is left alone', () => {
  for (const s of ['$x$', 'where $a^2+b^2=c^2$ holds', 'both $x$ and $y_1$.', '$\\{a\\}$ set', '$x$, then']) {
    assert.equal(fix(s), s);
  }
});

test('a closing dollar followed by a digit is not a closer', () => {
  assert.equal(fix('$x$5'), '\\$x\\$5');
});

test('display math, code and autolinks are untouched', () => {
  const block = '$$\n\\int_0^1 $x$ \\, dx\n$$';
  assert.equal(fix(block), block);
  assert.equal(fix('inline $$E = mc^2$$ ok'), 'inline $$E = mc^2$$ ok');
  const fenced = '```bash\necho $HOME $PATH\n```\nafter $5';
  assert.equal(fix(fenced), '```bash\necho $HOME $PATH\n```\nafter \\$5');
  assert.equal(fix('run `echo $HOME` now, $5'), 'run `echo $HOME` now, \\$5');
  assert.equal(fix('see <https://x.io/a$b> and $5'), 'see <https://x.io/a$b> and \\$5');
  const indented = 'para\n\n    echo $HOME\n    echo $PATH\n\nafter $5';
  assert.equal(fix(indented), 'para\n\n    echo $HOME\n    echo $PATH\n\nafter \\$5');
});

test('nested list text is still fixed, not taken for indented code', () => {
  assert.equal(fix('- item\n\n    - costs $5'), '- item\n\n    - costs \\$5');
});

test('already escaped dollars and dollar-free text pass through', () => {
  assert.equal(fix('a \\$5 b'), 'a \\$5 b');
  const plain = 'no dollars here';
  assert.equal(fix(plain), plain);
});
