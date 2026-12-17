import assert from "node:assert/strict";
import test, { afterEach, beforeEach } from "node:test";
import React, { createElement } from "react";
import { act, create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";

// The Canvas page's own socket under dashboard sign-in: it stops on the
// session close codes and while a re-auth is pending, reconnects once when the
// session is usable again, reconnects after a gateway reload, retries a socket
// that never opened once, and leaves nothing running after a switch or unmount.

class FakeWebSocket {
  static readonly OPEN = 1;
  static instances: FakeWebSocket[] = [];
  readyState = 0;
  onopen: (() => void) | null = null;
  onclose: ((ev: { code: number }) => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;

  constructor(readonly url: string) {
    FakeWebSocket.instances.push(this);
  }

  send(): void {}

  close(): void {
    this.serverClose(1000);
  }

  open(): void {
    this.readyState = 1;
    this.onopen?.();
  }

  serverClose(code: number): void {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.onclose?.({ code });
  }
}

const location = { protocol: "https:", host: "zc.example", hostname: "zc.example", port: "", pathname: "/canvas", search: "" };
const fakeWindow = Object.assign(new EventTarget(), {
  location,
  setTimeout: (fn: () => void, ms: number) => setTimeout(fn, ms),
  clearTimeout: (id: ReturnType<typeof setTimeout>) => clearTimeout(id),
  setInterval: (fn: () => void, ms: number) => setInterval(fn, ms),
  clearInterval: (id: ReturnType<typeof setInterval>) => clearInterval(id),
});
const fakeDocument = Object.assign(new EventTarget(), {
  hidden: false,
  title: "",
  documentElement: {},
});
Object.assign(globalThis, {
  getComputedStyle: () => ({ getPropertyValue: () => "" }),
});
Object.assign(globalThis, {
  window: fakeWindow,
  document: fakeDocument,
  location,
  WebSocket: FakeWebSocket,
  React,
});
(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;
const posted: { url: string; body: string }[] = [];
globalThis.fetch = async (input: RequestInfo | URL, init?: RequestInit) => {
  if (init?.method === "POST") {
    posted.push({ url: String(input), body: String(init.body) });
    return new Response(null, { status: 204 });
  }
  return new Response(JSON.stringify({ canvases: [] }), {
    status: 200,
    headers: { "Content-Type": "application/json" },
  });
};

const auth = await import("../lib/auth.ts");
const { default: Canvas } = await import("./Canvas.tsx");

// Canvas reconnects after 1 s; wait past that to prove a retry, or its absence.
const pastRetry = () => new Promise<void>((resolve) => setTimeout(resolve, 1300));
const sockets = () => FakeWebSocket.instances.length;
const last = () => {
  const socket = FakeWebSocket.instances[FakeWebSocket.instances.length - 1];
  assert.ok(socket);
  return socket;
};

function countEvents() {
  const counts = { sessionEnded: 0, accessLost: 0, reauth: 0 };
  const offs = (Object.keys(counts) as (keyof typeof counts)[]).map((name) => {
    const handler = () => {
      counts[name] += 1;
    };
    fakeWindow.addEventListener(auth.AUTH_EVENTS[name], handler);
    return () => fakeWindow.removeEventListener(auth.AUTH_EVENTS[name], handler);
  });
  return Object.assign(counts, { stop: () => offs.forEach((off) => off()) });
}

let renderer: ReactTestRenderer | null = null;
async function mountCanvas(): Promise<void> {
  await act(async () => {
    renderer = create(createElement(Canvas));
  });
  assert.equal(sockets(), 1);
  assert.match(last().url, /\/ws\/canvas\/default$/);
}

async function openLast(): Promise<void> {
  await act(async () => last().open());
}

async function resume(): Promise<void> {
  await act(async () => {
    fakeWindow.dispatchEvent(new Event(auth.AUTH_EVENTS.resumed));
  });
}

function canvasPicker(): ReactTestInstance {
  assert.ok(renderer);
  return renderer.root.find((n) => n.type === "select" && n.props.id === "canvas-pick");
}

async function switchCanvas(id: string): Promise<void> {
  await act(async () => canvasPicker().props.onChange({ target: { value: id } }));
}

beforeEach(() => {
  FakeWebSocket.instances = [];
  auth.setOidcSession({
    kind: "oidc",
    provider: "oidc.corp",
    principal_id: "principal-a",
    display_name: "Ada",
    admin: true,
    expires_at: 4_102_444_800,
    csrf_token: "csrf-1",
    features: { chat: true, operator_pages: true },
  });
});

afterEach(async () => {
  await act(async () => {
    renderer?.unmount();
  });
  renderer = null;
  auth.markReauthPending(false);
  auth.setOidcSession(null);
});

test("session expiry (4401): no timed retry, one reconnect after re-auth", async () => {
  await mountCanvas();
  await openLast();
  const events = countEvents();
  await act(async () => last().serverClose(4401));
  await pastRetry();
  assert.equal(sockets(), 1);
  assert.equal(events.sessionEnded, 1);
  await resume();
  assert.equal(sockets(), 2);
  assert.match(last().url, /\/ws\/canvas\/default$/);
  await resume();
  await pastRetry();
  assert.equal(sockets(), 2);
  events.stop();
});

test("admin removed (4403): no timed retry, one reconnect once access is back", async () => {
  await mountCanvas();
  await openLast();
  const events = countEvents();
  await act(async () => last().serverClose(4403));
  await pastRetry();
  assert.equal(sockets(), 1);
  assert.equal(events.accessLost, 1);
  await resume();
  assert.equal(sockets(), 2);
  events.stop();
});

test("while a re-auth is pending, a refused upgrade is not retried until the resume", async () => {
  await mountCanvas();
  auth.markReauthPending(true);
  await act(async () => last().serverClose(1006));
  await pastRetry();
  assert.equal(sockets(), 1);
  await resume();
  assert.equal(sockets(), 2);
});

test("a gateway reload (1001) reconnects after a second, with no auth event", async () => {
  await mountCanvas();
  await openLast();
  const events = countEvents();
  await act(async () => last().serverClose(1001));
  assert.equal(sockets(), 1);
  await pastRetry();
  assert.equal(sockets(), 2);
  assert.equal(events.sessionEnded + events.accessLost + events.reauth, 0);
  events.stop();
});

test("a socket that never opened (a refused upgrade) is retried once", async () => {
  await mountCanvas();
  await act(async () => last().serverClose(1006));
  await pastRetry();
  assert.equal(sockets(), 2);
  // The retry is refused too: no third try on a timer.
  await act(async () => last().serverClose(1006));
  await pastRetry();
  assert.equal(sockets(), 2);
});

test("an open socket that drops is left for the Reconnect button, as before", async () => {
  await mountCanvas();
  await openLast();
  await act(async () => last().serverClose(1006));
  await pastRetry();
  assert.equal(sockets(), 1);
});

test("a resume while connected opens no second socket", async () => {
  await mountCanvas();
  await openLast();
  await resume();
  assert.equal(sockets(), 1);
});

test("switching canvas replaces the socket, and the old one's close does nothing", async () => {
  await mountCanvas();
  const first = last();
  await act(async () => first.open());
  const events = countEvents();
  await switchCanvas("other");
  assert.equal(sockets(), 2);
  assert.match(last().url, /\/ws\/canvas\/other$/);
  assert.equal(first.readyState, 3);
  // A late close of the replaced socket starts nothing and tells nobody.
  first.readyState = 1;
  await act(async () => first.serverClose(4401));
  await act(async () => {
    first.readyState = 1;
    first.serverClose(1001);
  });
  await pastRetry();
  assert.equal(sockets(), 2);
  assert.equal(events.sessionEnded, 0);
  events.stop();
});

test("unmount closes the socket and cancels a pending reconnect", async () => {
  await mountCanvas();
  await openLast();
  await act(async () => last().serverClose(1001));
  await act(async () => {
    renderer?.unmount();
  });
  renderer = null;
  await pastRetry();
  assert.equal(sockets(), 1);

  // A socket open at unmount is closed, and a later resume reopens nothing.
  FakeWebSocket.instances = [];
  await mountCanvas();
  const open = last();
  await act(async () => open.open());
  await act(async () => {
    renderer?.unmount();
  });
  renderer = null;
  assert.equal(open.readyState, 3);
  await resume();
  await pastRetry();
  assert.equal(sockets(), 1);
});

test("an eval request on a non-html frame is answered with an explicit error", async () => {
  posted.length = 0;
  await mountCanvas();
  await openLast();
  const frame = {
    frame_id: "f1",
    content_type: "svg",
    content: "<svg/>",
    timestamp: new Date(0).toISOString(),
  };
  await act(async () => {
    last().onmessage?.({ data: JSON.stringify({ type: "frame", canvas_id: "default", frame }) });
  });
  assert.ok(renderer);
  const iframe = renderer.root.find((n) => n.type === "iframe");
  await act(async () => iframe.props.onLoad());
  await act(async () => {
    last().onmessage?.({
      data: JSON.stringify({
        type: "control",
        canvas_id: "default",
        request: { request_id: "r1", kind: "eval", expression: "1" },
      }),
    });
    await new Promise((resolve) => setTimeout(resolve, 50));
  });
  assert.equal(posted.length, 1);
  assert.match(posted[0]!.url, /\/api\/canvas\/default\/result$/);
  const body = JSON.parse(posted[0]!.body);
  assert.equal(body.request_id, "r1");
  assert.equal(body.payload, undefined);
  assert.match(body.error, /not scriptable/);
});

// ── Following new frames, and the lock an agent request puts on the canvas ──

const svgFrame = (id: string) => ({
  frame_id: id,
  content_type: "svg",
  content: `<svg id="${id}"/>`,
  timestamp: new Date(0).toISOString(),
});

async function pushFrame(id: string): Promise<void> {
  await act(async () => {
    last().onmessage?.({ data: JSON.stringify({ type: "frame", canvas_id: "default", frame: svgFrame(id) }) });
  });
}

async function pushEval(requestId: string): Promise<void> {
  await act(async () => {
    last().onmessage?.({
      data: JSON.stringify({
        type: "control",
        canvas_id: "default",
        request: { request_id: requestId, kind: "eval", expression: "1" },
      }),
    });
  });
}

function shownId(): string | null {
  assert.ok(renderer);
  const iframes = renderer.root.findAll((n) => n.type === "iframe");
  if (iframes.length === 0) return null;
  const match = /<svg id="([^"]+)"/.exec(String(iframes[0]!.props.srcDoc));
  return match ? match[1]! : null;
}

async function loadShown(): Promise<void> {
  assert.ok(renderer);
  const iframe = renderer.root.find((n) => n.type === "iframe");
  await act(async () => iframe.props.onLoad());
}

function historyRow(id: string): ReactTestInstance {
  assert.ok(renderer);
  return renderer.root.find((n) => n.type === "button" && n.props["data-frame-id"] === id);
}

async function pick(id: string): Promise<void> {
  await act(async () => {
    historyRow(id).props.onClick();
  });
}

function locked(): boolean {
  assert.ok(renderer);
  return renderer.root.findAll((n) => n.props["data-testid"] === "canvas-agent-lock").length > 0;
}

const wait = (ms: number) => act(async () => {
  await new Promise((resolve) => setTimeout(resolve, ms));
});

test("an earlier frame on screen stays there while new frames arrive", async () => {
  const { t } = await import("../lib/i18n.ts");
  await mountCanvas();
  await openLast();
  await pushFrame("a");
  await pushFrame("b");
  assert.equal(shownId(), "b", "a user on the live frame follows it");
  await pick("a");
  assert.equal(shownId(), "a");
  await pushFrame("c");
  await pushFrame("d");
  assert.equal(shownId(), "a", "new frames do not replace the frame the user picked");
  assert.ok(historyRow("d"), "the new frames are listed");
  assert.ok(renderer);
  const latest = renderer.root.find((n) => n.type === "button" && n.props.title === t("canvas.show_latest"));
  await act(async () => latest.props.onClick());
  assert.equal(shownId(), "d");
  await pushFrame("e");
  assert.equal(shownId(), "e", "after Latest the user follows again");
});

test("an agent request locks the canvas on the live frame, then gives the user's frame back", async () => {
  posted.length = 0;
  await mountCanvas();
  await openLast();
  await pushFrame("a");
  await pushFrame("b");
  await pick("a");
  await pushEval("r1");
  assert.ok(locked(), "the lock layer is up");
  assert.equal(shownId(), "b", "the agent works on the live frame");
  assert.ok(renderer);
  assert.equal(renderer.root.find((n) => n.type === "fieldset").props.disabled, true, "history is locked");
  await pick("a");
  assert.equal(shownId(), "b", "a click during the lock changes nothing");
  await loadShown();
  await pushFrame("c");
  assert.equal(shownId(), "b", "a new frame does not replace the frame the agent works on");
  await wait(50);
  assert.equal(posted.length, 1, "the agent got its answer");
  await wait(500);
  assert.equal(locked(), false);
  assert.equal(shownId(), "a", "the user's frame is back");
});

test("a user following the live frame gets the newest frame once the agent is done", async () => {
  await mountCanvas();
  await openLast();
  await pushFrame("a");
  await loadShown();
  await pushEval("r2");
  assert.ok(locked());
  await pushFrame("b");
  assert.equal(shownId(), "a");
  await wait(550);
  assert.equal(locked(), false);
  assert.equal(shownId(), "b");
});

test("an agent request stops a box being drawn, with a notice; drawn boxes stay", async () => {
  const { t } = await import("../lib/i18n.ts");
  await mountCanvas();
  await openLast();
  await pushFrame("a");
  await loadShown();
  assert.ok(renderer);
  const toggle = renderer.root.find((n) => n.type === "button" && n.props["aria-pressed"] !== undefined
    && n.props.title === t("canvas.select_region"));
  await act(async () => toggle.props.onClick());
  const overlay = () => renderer!.root.find((n) => n.type === "div" && n.props.onPointerDown && n.props.onPointerMove);
  const at = (x: number, y: number) => ({
    clientX: x,
    clientY: y,
    pointerId: 1,
    currentTarget: { getBoundingClientRect: () => ({ left: 0, top: 0, width: 400, height: 300 }), setPointerCapture() {} },
  });
  await act(async () => overlay().props.onPointerDown(at(10, 10)));
  await act(async () => overlay().props.onPointerUp(at(60, 60)));
  await act(async () => overlay().props.onPointerDown(at(100, 100)));
  await act(async () => overlay().props.onPointerMove(at(150, 150)));
  await pushEval("r3");
  const alert = renderer.root.find((n) => n.props.role === "alert");
  assert.match(String(alert.props.children), /stopped/);
  await wait(550);
  assert.equal(locked(), false);
  const boxes = renderer.root.findAll((n) => n.type === "div" && /border-2 border-pc-accent bg-pc-accent/.test(String(n.props.className)));
  assert.equal(boxes.length, 1, "the finished box is kept, the one being drawn is dropped");
});
