import assert from 'node:assert/strict';
import { test } from 'node:test';
import React, { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';

const fakeWindow = Object.assign(new EventTarget(), {
  location: { protocol: 'https:', host: 'zc.example', hostname: 'zc.example', port: '', pathname: '/', search: '' },
});
// The jiti CLI compiles JSX with the classic runtime, which needs React in scope.
Object.assign(globalThis, { window: fakeWindow, React });

const { default: ChatMarkdown } = await import('./ChatMarkdown.tsx');

const render = (md: string) => renderToStaticMarkup(createElement(ChatMarkdown, null, md));

test('an unclosed line-leading html tag does not swallow what follows', () => {
  for (const tag of ['<pre>', '<script>', '<style>', '<textarea>', '<div>']) {
    const html = render(`${tag}\n\n**after** text\n\n- item`);
    assert.match(html, /<strong>after<\/strong>/, tag);
    assert.match(html, /<li>item<\/li>/, tag);
    assert.ok(!html.includes(`<${tag.slice(1, -1)}`), `${tag} must stay escaped`);
  }
});

test('inline angle brackets, generics and autolinks still work', () => {
  const html = render('Vec<String> and <https://example.com>');
  assert.match(html, /Vec&lt;String&gt;/);
  assert.match(html, /<a [^>]*href="https:\/\/example.com"/);
});

test('links open in a new tab; in-page anchors do not', () => {
  const html = render('[x](https://example.com) and [y](#fn)');
  assert.match(html, /href="https:\/\/example.com"[^>]*target="_blank"[^>]*rel="noopener noreferrer"/);
  assert.doesNotMatch(html, /href="#fn"[^>]*target=/);
});

test('unsafe link schemes become plain text, not an anchor to the chat page', () => {
  const html = render(
    '[ok](https://example.com) [js](javascript:alert(1)) [dt](data:text/html;base64,PGgxPng8L2gxPg==) ' +
      '[img](data:image/svg+xml;base64,PHN2Zy8+) [mail](mailto:a@b.com) [rel](/agent/zero)',
  );
  assert.doesNotMatch(html, /href=""/);
  assert.doesNotMatch(html, /javascript:|data:/);
  for (const text of ['js', 'dt', 'img']) assert.match(html, new RegExp(`<span class="chat-link-blocked">${text}</span>`));
  assert.match(html, /href="https:\/\/example.com"/);
  assert.match(html, /href="mailto:a@b.com"/);
  assert.match(html, /href="\/agent\/zero"/);
});

test('html comments are dropped, also across lines; code keeps them', () => {
  assert.equal(render('before <!-- hidden --> after'), '<p>before  after</p>');
  assert.equal(render('<!--\nmultiline\n-->\n\ntext'), '<p>text</p>');
  assert.match(render('`<!-- kept -->`'), /&lt;!-- kept --&gt;/);
  assert.match(render('open <!-- never closed\n\nstill here'), /still here/);
});

test('code fences get highlight classes, including scala, toml and dockerfile', () => {
  const samples: Record<string, string> = {
    scala: 'object A { def f(x: Int): Int = x + 1 }',
    toml: '[server]\nport = 8080',
    dockerfile: 'FROM rust:1\nRUN cargo build',
    bash: 'echo "hi" | grep h',
    rust: 'fn main() { let x = 1; }',
    yaml: 'a:\n  - b: 1',
  };
  for (const [lang, code] of Object.entries(samples)) {
    const html = render('```' + lang + '\n' + code + '\n```');
    assert.match(html, /class="[^"]*hljs-/, lang);
  }
});

test('math renders with katex and a bad formula does not throw', () => {
  assert.match(render('$E=mc^2$'), /class="katex"/);
  assert.doesNotThrow(() => render('$\\frac{1}{$ and $$\\badmacro$$'));
});

test('prices and shell variables stay text; real inline math still renders', () => {
  for (const s of ['It costs $5 and the other one $10.', 'Set $HOME and $PATH before running.']) {
    const html = render(s);
    assert.doesNotMatch(html, /katex/, s);
    assert.ok(html.includes('$'), s);
  }
  assert.match(render('so $a^2+b^2=c^2$ holds'), /class="katex"/);
});

test('a mermaid fence starts as a plain code block until the diagram is drawn', () => {
  const html = render('```mermaid\ngraph TD; A-->B;\n```');
  assert.match(html, /language-mermaid/);
  assert.doesNotMatch(html, /<svg/);
});
