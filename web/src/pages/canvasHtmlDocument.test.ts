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

test('the bridge answers capture and full-page export requests', () => {
  const doc = canvasHtmlDocument('<p>hi</p>');
  const bridge = doc.slice(doc.indexOf('<script>(function () {'), doc.indexOf('</script>'));
  assert.ok(bridge.includes("m.op === 'capture'"));
  assert.ok(bridge.includes("m.op === 'export'"));
  assert.ok(bridge.includes('progress: [done, total]'), 'export reports progress before answering');
});
