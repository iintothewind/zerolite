import assert from 'node:assert/strict';
import test from 'node:test';
import { canvasHtmlDocument } from './canvasHtmlDocument.ts';

test('canvasHtmlDocument installs CSP first without stripping literal tags or body attributes', () => {
  const sample =
    '<!doctype html><html lang="en"><head><style>.report{color:rgb(12,34,56)}</style></head><body class="report" onload="init()"><textarea><body>example</body></textarea></body></html>';
  const doc = canvasHtmlDocument(sample);

  assert.ok(
    doc.startsWith('<!DOCTYPE html><html><head><meta http-equiv="Content-Security-Policy"'),
    'CSP meta must be emitted first in application-controlled head',
  );
  assert.ok(doc.includes("connect-src 'none'"), 'connect-src must be locked down');
  assert.ok(
    doc.includes('img-src data: blob: https: http:;'),
    'img-src allows http(s) images, including the gateway\'s own static files, for links the server did not inline',
  );
  assert.ok(doc.includes("form-action 'none'"), 'form-action must be locked down');
  assert.ok(
    doc.includes('<textarea><body>example</body></textarea>'),
    'literal tag text inside textarea must survive untouched',
  );
  assert.ok(
    doc.includes('<body class="report" onload="init()">'),
    'body attributes must survive untouched',
  );
});

test('allow_network opens http(s) scripts, styles, fonts and fetch; off keeps them blocked', () => {
  const closed = canvasHtmlDocument('<p>x</p>');
  assert.ok(closed.includes("script-src 'unsafe-inline';"), 'only inline scripts by default');
  assert.ok(closed.includes("connect-src 'none'"), 'fetch blocked by default');
  assert.ok(closed.includes("style-src 'unsafe-inline';"), 'only inline styles by default');
  assert.ok(closed.includes('font-src data:;'), 'only data: fonts by default');
  const open = canvasHtmlDocument('<p>x</p>', { allowNetwork: true });
  assert.ok(open.includes("script-src 'unsafe-inline' https: http:;"), 'script URLs allowed');
  assert.ok(open.includes('connect-src https: http:;'), 'fetch allowed over http(s)');
  assert.ok(open.includes("style-src 'unsafe-inline' https: http:;"), 'stylesheet URLs allowed');
  assert.ok(open.includes('font-src data: https: http:;'), 'web fonts allowed');
  for (const doc of [closed, open]) {
    assert.ok(!doc.includes("'unsafe-eval'"), 'eval stays off either way');
    assert.ok(doc.includes("frame-src 'none'"), 'nested frames stay off either way');
  }
});

test('canvasHtmlDocument runs the bridge after the CSP and before frame content', () => {
  const doc = canvasHtmlDocument('<p id="content">hi</p>');
  const csp = doc.indexOf('Content-Security-Policy');
  const bridge = doc.indexOf('<script>(function () {');
  const content = doc.indexOf('<p id="content">');
  assert.ok(csp > 0 && bridge > csp && content > bridge, 'order: CSP, bridge, content');
  assert.ok(!doc.includes("'unsafe-eval'"), 'the CSP is not widened for eval');
  // The bridge body is plain script that parses on its own.
  const body = doc.slice(bridge + '<script>'.length, doc.indexOf('</script>', bridge));
  assert.doesNotThrow(() => new Function(body));
  assert.ok(!body.toLowerCase().includes('</script'), 'bridge cannot end its own script element');
});

test('the bridge answers capture, full-page export, geometry and outline requests', () => {
  const doc = canvasHtmlDocument('<p>hi</p>');
  const bridge = doc.slice(doc.indexOf('<script>(function () {'), doc.indexOf('</script>'));
  assert.ok(bridge.includes("m.op === 'capture'"));
  assert.ok(bridge.includes("m.op === 'export'"));
  assert.ok(bridge.includes("m.op === 'geometry'"));
  assert.ok(bridge.includes("m.op === 'outline'"));
  assert.ok(bridge.includes('progress: [done, total]'), 'export reports progress before answering');
});

test('the bridge stops a running export on cancel, at its next tile', () => {
  const doc = canvasHtmlDocument('<p>hi</p>');
  const bridge = doc.slice(doc.indexOf('<script>(function () {'), doc.indexOf('</script>'));
  assert.ok(bridge.includes("m.op === 'cancel'"));
  assert.ok(bridge.includes("if (cancelled[m.id]) throw new Error('cancelled');"));
  assert.ok(bridge.includes('delete cancelled[m.id];'), 'a finished request forgets its cancel mark');
});
