// The detached Live Canvas window and its link to chat tabs.
//
// The canvas opens as one named window (`zeroclaw-canvas`) so repeated opens
// reuse it. Windows of the same dashboard talk over a BroadcastChannel:
//   - the canvas window announces itself (`open` / `closed`) and answers
//     `ping`, so the sidebar can show that it is open;
//   - a region the user selects in the canvas window travels as `region` to the
//     chat of the agent that owns the canvas, which acknowledges with
//     `region-ack` once it has taken it.
import { useEffect, useState } from 'react';
import { basePath } from './basePath';

export const CANVAS_WINDOW_NAME = 'zeroclaw-canvas';
const CHANNEL_NAME = 'zeroclaw-canvas';
const LAST_CANVAS_KEY = 'zeroclaw.canvas.last';

export type CanvasWindowMessage =
  | { type: 'open'; canvasId: string }
  | { type: 'closed' }
  | { type: 'ping' }
  | { type: 'region'; id: string; canvasId: string; image: Blob; width: number; height: number }
  | { type: 'region-ack'; id: string };

function channel(): BroadcastChannel | null {
  return typeof BroadcastChannel === 'undefined' ? null : new BroadcastChannel(CHANNEL_NAME);
}

/** Post one message to every other window of this dashboard. */
export function postCanvasMessage(message: CanvasWindowMessage): void {
  const ch = channel();
  if (!ch) return;
  ch.postMessage(message);
  ch.close();
}

/** Listen to canvas window messages; returns the unsubscribe function. */
export function onCanvasMessage(handler: (message: CanvasWindowMessage) => void): () => void {
  const ch = channel();
  if (!ch) return () => {};
  ch.onmessage = (event: MessageEvent<CanvasWindowMessage>) => {
    if (event.data && typeof event.data === 'object' && 'type' in event.data) handler(event.data);
  };
  return () => ch.close();
}

export function rememberCanvas(canvasId: string): void {
  try {
    localStorage.setItem(LAST_CANVAS_KEY, canvasId);
  } catch {
    // storage unavailable: the canvas window falls back to `default`.
  }
}

export function lastCanvas(): string | null {
  try {
    return localStorage.getItem(LAST_CANVAS_KEY);
  } catch {
    return null;
  }
}

/** Canvas the sidebar opens for the page at `pathname`: the chat's agent, else the last one. */
export function canvasForPath(pathname: string): string {
  const alias = /^\/agent\/([^/]+)/.exec(pathname)?.[1];
  if (alias) return decodeURIComponent(alias);
  return lastCanvas() || 'default';
}

export function canvasWindowUrl(canvasId: string): string {
  return `${basePath || ''}/canvas?canvas=${encodeURIComponent(canvasId)}`;
}

let openedWindow: Window | null = null;

/**
 * Open the canvas window on `canvasId`, or focus it when it already shows that
 * canvas. Returns false when the browser blocked the window; the caller then
 * navigates in place.
 */
export function openCanvasWindow(canvasId: string): boolean {
  rememberCanvas(canvasId);
  // Reach the named window without navigating it first: when it already
  // shows this canvas (opened from another tab, or before this tab reloaded)
  // it is only focused, so its view is not reloaded.
  const handle = window.open('', CANVAS_WINDOW_NAME);
  if (!handle) return false;
  let shown: string | null = null;
  try {
    const url = new URL(handle.location.href);
    if (url.pathname.endsWith('/canvas')) shown = url.searchParams.get('canvas');
  } catch {
    // a fresh about:blank window
  }
  if (shown !== canvasId) handle.location.href = canvasWindowUrl(canvasId);
  openedWindow = handle;
  handle.focus();
  return true;
}

/** Whether a canvas window of this dashboard is open (any canvas). */
export function useCanvasWindowOpen(): boolean {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const off = onCanvasMessage((message) => {
      if (message.type === 'open') setOpen(true);
      else if (message.type === 'closed') setOpen(false);
    });
    postCanvasMessage({ type: 'ping' });
    // A window that crashed never says `closed`; a handle we opened can tell.
    const timer = setInterval(() => {
      if (openedWindow?.closed) {
        openedWindow = null;
        setOpen(false);
      }
    }, 2000);
    return () => {
      off();
      clearInterval(timer);
    };
  }, []);
  return open;
}

type RegionTaker = (image: File) => void;
const regionTakers = new Map<string, RegionTaker[]>();
let regionListenerOff: (() => void) | null = null;

/**
 * Let a chat take regions sent for `agentAlias`'s canvas. When several chat
 * panes of the same agent are open in this tab, the most recently registered
 * one takes it. Returns the unregister function.
 */
export function takeCanvasRegions(agentAlias: string, take: RegionTaker): () => void {
  const list = regionTakers.get(agentAlias) ?? [];
  list.push(take);
  regionTakers.set(agentAlias, list);
  if (!regionListenerOff) {
    regionListenerOff = onCanvasMessage((message) => {
      if (message.type !== 'region') return;
      const takers = regionTakers.get(message.canvasId);
      const taker = takers?.[takers.length - 1];
      if (!taker) return;
      const type = message.image.type || 'image/jpeg';
      const ext = type === 'image/png' ? 'png' : 'jpg';
      taker(new File([message.image], `canvas-region.${ext}`, { type }));
      postCanvasMessage({ type: 'region-ack', id: message.id });
    });
  }
  return () => {
    const current = regionTakers.get(agentAlias) ?? [];
    const index = current.lastIndexOf(take);
    if (index >= 0) current.splice(index, 1);
    if (current.length === 0) regionTakers.delete(agentAlias);
    if (regionTakers.size === 0 && regionListenerOff) {
      regionListenerOff();
      regionListenerOff = null;
    }
  };
}

/**
 * The Canvas nav entry: open (or focus) the canvas window for the page at
 * `pathname`. When the browser blocks the window, `navigate` opens the canvas
 * in this tab instead, which then explains why.
 */
export function openCanvasFromPage(pathname: string, navigate: (to: string) => void): void {
  const canvasId = canvasForPath(pathname);
  if (!openCanvasWindow(canvasId)) {
    navigate(`/canvas?canvas=${encodeURIComponent(canvasId)}&blocked=1`);
  }
}

/** Nav destination that opens the canvas window instead of navigating. */
export const CANVAS_NAV_PATH = '/canvas';
