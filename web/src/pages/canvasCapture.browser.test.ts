// Captures and exports real pages through the html frame bridge in a real
// browser: a fake canvas cannot show a cleared WebGL drawing buffer or CSS
// layout. Needs a Chromium, so it is not part of `npm test`:
//   CANVAS_TEST_BROWSER=/path/to/chromium npm run test:canvas-browser
import assert from 'node:assert/strict';
import { spawn, type ChildProcess } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test, { after, before } from 'node:test';
import { canvasHtmlDocument, type CanvasBridgeOp } from './canvasHtmlDocument.ts';

const browserPath = process.env.CANVAS_TEST_BROWSER;
const VIEW = { width: 800, height: 600 };

let browser: ChildProcess;
let profile: string;
let socket: WebSocket;
let sessionId: string;
let nextId = 0;
const waiting = new Map<number, { resolve: (v: any) => void; reject: (e: Error) => void }>();

function send(method: string, params: object = {}, session?: string): Promise<any> {
  const id = ++nextId;
  return new Promise((resolve, reject) => {
    waiting.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, method, params, sessionId: session }));
  });
}

async function evaluate(expression: string): Promise<any> {
  const out = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sessionId);
  if (out.exceptionDetails) {
    throw new Error(out.exceptionDetails.exception?.description ?? out.exceptionDetails.text);
  }
  return out.result.value;
}

before(async () => {
  if (!browserPath) throw new Error('set CANVAS_TEST_BROWSER to a Chromium executable');
  profile = mkdtempSync(join(tmpdir(), 'canvas-browser-test-'));
  browser = spawn(
    browserPath,
    [
      '--headless',
      '--no-sandbox',
      '--remote-debugging-port=0',
      '--use-angle=swiftshader',
      '--enable-unsafe-swiftshader',
      `--user-data-dir=${profile}`,
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );
  const url = await new Promise<string>((resolve, reject) => {
    let log = '';
    browser.once('error', reject);
    browser.once('exit', () => reject(new Error(`the browser exited: ${log}`)));
    browser.stderr!.on('data', (chunk) => {
      log += chunk;
      const found = /DevTools listening on (ws:\S+)/.exec(log);
      if (found) resolve(found[1]!);
    });
  });
  socket = new WebSocket(url);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = () => reject(new Error('no DevTools connection'));
  });
  socket.onmessage = (ev) => {
    const m = JSON.parse(String(ev.data));
    const call = waiting.get(m.id);
    if (!call) return;
    waiting.delete(m.id);
    if (m.error) call.reject(new Error(m.error.message));
    else call.resolve(m.result);
  };
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  ({ sessionId } = await send('Target.attachToTarget', { targetId, flatten: true }));
  await send('Emulation.setDeviceMetricsOverride', { ...VIEW, deviceScaleFactor: 1, mobile: false }, sessionId);
});

after(async () => {
  socket?.close();
  if (browser && browser.exitCode === null) {
    const gone = new Promise((resolve) => browser.once('exit', resolve));
    browser.kill();
    await gone;
  }
  if (profile) rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
});

interface Shot {
  /** Page CSS px the image shows; `capture` only. */
  region?: number[];
  width: number;
  height: number;
  /** RGB at the asked points (0..1 of the image). */
  points: number[][];
}

/** Shows `content` as the dashboard does, waits, runs `op` in it and reads pixels of the answer. */
async function shoot(content: string, op: CanvasBridgeOp, points: [number, number][]): Promise<Shot> {
  return evaluate(`(async () => {
    document.body.style.margin = '0';
    document.body.replaceChildren();
    const frame = document.createElement('iframe');
    frame.setAttribute('sandbox', 'allow-scripts');
    frame.style.cssText = 'border:0;display:block;width:${VIEW.width}px;height:${VIEW.height}px';
    frame.srcdoc = ${JSON.stringify(canvasHtmlDocument(content))};
    const loaded = new Promise((r) => (frame.onload = r));
    document.body.append(frame);
    await loaded;
    // Long enough for the browser to composite, and so clear, a drawn frame.
    await new Promise((r) => setTimeout(r, 400));
    const value = await new Promise((resolve, reject) => {
      setTimeout(() => reject(new Error('no answer')), 15000);
      window.addEventListener('message', function on(ev) {
        if (ev.source !== frame.contentWindow || ev.data.progress) return;
        window.removeEventListener('message', on);
        if (ev.data.ok) resolve(ev.data.value);
        else reject(new Error(ev.data.error));
      });
      frame.contentWindow.postMessage({ __zcCanvas: 1, id: 'r', ...${JSON.stringify(op)} }, '*');
    });
    const image = new Image();
    image.src = value.dataUrl || URL.createObjectURL(value.blob);
    await image.decode();
    const canvas = document.createElement('canvas');
    canvas.width = image.width;
    canvas.height = image.height;
    const ctx = canvas.getContext('2d');
    ctx.drawImage(image, 0, 0);
    return {
      region: value.area && value.area.region,
      width: image.width,
      height: image.height,
      points: ${JSON.stringify(points)}.map(([x, y]) =>
        [...ctx.getImageData(Math.floor(x * image.width), Math.floor(y * image.height), 1, 1).data].slice(0, 3)),
    };
  })()`);
}

const capture: CanvasBridgeOp = {
  op: 'capture', crop: null, maxEdge: 1600, maxBytes: 512 * 1024, maxHeight: 16000, margin: 0,
};
const exportPage: CanvasBridgeOp = {
  op: 'export', scale: 1, maxScale: 1, minLongEdge: 1, margin: 0, maxHeight: 50000,
};

function near(actual: number[], expected: number[], what: string) {
  assert.ok(actual.every((v, i) => Math.abs(v - expected[i]!) <= 12), `${what}: got ${actual}, want ${expected}`);
}

/** A WebGL canvas painted red, by a frame loop or just once. */
const webglPage = (loop: boolean, attributes = '') => `
  <body style="margin:0;background:#fff"><canvas id="c" width="200" height="100" style="display:block"></canvas>
  <script>
    const gl = document.getElementById('c').getContext('webgl'${attributes});
    function draw() {
      gl.clearColor(1, 0, 0, 1);
      gl.clear(gl.COLOR_BUFFER_BIT);
      ${loop ? 'requestAnimationFrame(draw);' : ''}
    }
    requestAnimationFrame(draw);
  </script>`;

for (const [name, op] of [['capture', capture], ['export', exportPage]] as const) {
  test(`${name} shows a WebGL canvas that does not keep its drawing buffer`, async () => {
    const pages = {
      'frame loop': webglPage(true),
      'drawn once': webglPage(false),
      'explicit false': webglPage(true, ', { preserveDrawingBuffer: false }'),
    };
    for (const [label, page] of Object.entries(pages)) {
      const shot = await shoot(page, op, [[0.5, 0.5]]);
      assert.deepEqual([shot.width, shot.height], [200, 100], `${label}: trimmed to the canvas`);
      near(shot.points[0]!, [255, 0, 0], label);
    }
  });

  test(`${name} places a canvas sized by the stylesheet as on screen`, async () => {
    // Buffer 60x40, shown at 300x200; left half blue, right half green. The
    // img rules must not reach the canvas's stand-in.
    const page = `
      <style>
        body { margin: 0; background: #fff }
        canvas { position: absolute; border: 10px solid #000; box-sizing: border-box }
        #c { left: 100px; top: 50px }
        .big { width: 300px; height: 200px }
        img { max-width: 40px !important; opacity: 0.2; border-radius: 50% }
      </style>
      <canvas id="c" class="big" width="60" height="40"></canvas>
      <script>
        const ctx = document.getElementById('c').getContext('2d');
        ctx.fillStyle = '#00f'; ctx.fillRect(0, 0, 30, 40);
        ctx.fillStyle = '#0f0'; ctx.fillRect(30, 0, 30, 40);
      </script>`;
    const shot = await shoot(page, op, [[0.01, 0.5], [0.25, 0.5], [0.75, 0.5]]);
    if (shot.region) assert.deepEqual(shot.region, [100, 50, 300, 200]);
    assert.deepEqual([shot.width, shot.height], [300, 200]);
    near(shot.points[0]!, [0, 0, 0], 'border');
    near(shot.points[1]!, [0, 0, 255], 'left half');
    near(shot.points[2]!, [0, 255, 0], 'right half');
  });

  test(`${name} shows an animated canvas as it stands, not at the start of its animation`, async () => {
    const page = `
      <style>
        body { margin: 0; background: #fff }
        @keyframes in { from { opacity: 0 } to { opacity: 1 } }
        .c { display: block; width: 200px; height: 100px; animation: in 0.1s both }
      </style>
      <canvas class="c" width="20" height="10"></canvas>
      <script>
        const ctx = document.querySelector('canvas').getContext('2d');
        ctx.fillStyle = '#f00'; ctx.fillRect(0, 0, 20, 10);
      </script>`;
    const shot = await shoot(page, op, [[0.5, 0.5]]);
    near(shot.points[0]!, [255, 0, 0], 'faded in');
  });
}
