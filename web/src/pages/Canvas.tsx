import { memo, useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { usePolling } from '@/hooks/usePolling';
import { Monitor, Trash2, History, RefreshCw, Camera, ScanLine, X, Send, AlertTriangle, ImageDown, RotateCcw, Lock, SkipForward } from 'lucide-react';
import { apiFetch } from '@/lib/api';
import { basePath } from '@/lib/basePath';
import { AUTH_EVENTS, getToken } from '@/lib/auth';
import { routeSessionClose } from '@/lib/ws';
import { Badge, Button } from '@/components/ui';
import { t } from '@/lib/i18n';
import { lastCanvas, onCanvasMessage, postCanvasMessage, rememberCanvas } from '@/lib/canvasWindow';
import {
  canvasHtmlDocument,
  type CanvasBridgeOp,
  type CanvasBridgeReply,
  type CanvasBridgeRequest,
  type CanvasCaptureValue,
  type CanvasExportValue,
} from './canvasHtmlDocument';
import {
  areaCrop,
  capturedArea,
  createPngWriter,
  exportXhtmlPng,
  findContentBox,
  measureDocument,
  rasterizeXhtml,
  serializeDocument,
  type CapturedArea,
} from './canvasRaster';
import {
  MAX_OUTLINE_ITEMS,
  describeElementsAt,
  describeOutline,
  readFrameOutline,
  type FrameOutline,
} from './canvasOutline.logic';
import {
  EMPTY_SELECTION,
  MAX_SELECTION_BOXES,
  addBoxOn,
  boxFromDrag,
  boxesOn,
  describeSelection,
  readFrameGeometry,
  removeBoxOn,
  type FrameGeometry,
  type FrameSelection,
  type SelectionBox,
} from './canvasSelection.logic';
import {
  FrameCache,
  appendFrameMeta,
  copyText,
  execCopyIn,
  followsNewFrame,
  formatFrameTime,
  formatFrameTimeFull,
  frameAfterAgent,
  frameShownAfterRemoval,
  mergeHistory,
  metaOf,
  newerFrameCount,
  removeFrameMeta,
  shortFrameId,
  type FrameMeta,
  type ResumePoint,
} from './canvasHistory.logic';

interface CanvasFrame {
  frame_id: string;
  content_type: string;
  content: string;
  timestamp: string;
}

interface CanvasControl {
  request_id: string;
  kind: 'eval' | 'screenshot' | 'outline';
  expression?: string;
  timeout_ms?: number;
  /** screenshot: capture only this area, page CSS px [x, y, width, height]. */
  region?: [number, number, number, number];
}

interface WsCanvasMessage {
  type: string;
  canvas_id: string;
  /** `frame_removed`: the frame now current, null when none is left. */
  frame?: CanvasFrame | null;
  /** `frame_removed`: the removed frame. */
  frame_id?: string;
  /** `[canvas] allow_network` when the gateway sent this frame. */
  allow_network?: boolean;
  request?: CanvasControl;
  missed_frames?: number;
}

// Must match the gateway's screenshot gate (zeroclaw-tools canvas.rs).
const MAX_SCREENSHOT_EDGE = 1600;
const MAX_SCREENSHOT_BYTES = 512 * 1024;
// Tallest html document captured for the agent, CSS px.
const MAX_CAPTURE_HEIGHT = 4000;
/** A region screenshot may lie this far down the page (CSS px). */
const MAX_REGION_PAGE_HEIGHT = 50000;
/** A small capture is drawn larger, up to this long edge and scale. */
const REGION_MIN_LONG_EDGE = 1200;
const REGION_MAX_SCALE = 4;
/** Blank page kept around the content of a whole-frame screenshot, CSS px. */
const SCREENSHOT_MARGIN = 16;
// Used when the agent did not send its own eval timeout (older gateways).
const EVAL_BRIDGE_TIMEOUT_MS = 10000;
const EVAL_BRIDGE_TIMEOUT_MAX_MS = 60000;
const CAPTURE_BRIDGE_TIMEOUT_MS = 18000;
// The lock an agent request puts on the canvas stays up at least this long,
// so the user notices it (and quick evals do not flicker it).
const CAPTURE_PILL_MIN_MS = 1500;
const AGENT_LOCK_MIN_MS = 400;
const SELECTION_ACK_TIMEOUT_MS = 2000;
/** Elements read to name what a selection points at; only a few are sent. */
const SELECTION_OUTLINE_ITEMS = 5000;
// Full-page image export: output pixels per CSS px, and the tallest page drawn.
const EXPORT_SCALE = 3;
/** A small exported area is drawn larger, up to this scale... */
const EXPORT_MAX_SCALE = 6;
/** ...until its long edge reaches this many px. */
const EXPORT_MIN_LONG_EDGE = 2400;
/** Blank page kept around the drawn content, CSS px. */
const EXPORT_MARGIN = 16;
const MAX_EXPORT_HEIGHT = 50000;
// An export may run long; it fails only when no part finishes for this long.
const EXPORT_IDLE_TIMEOUT_MS = 60000;
// Earlier frames fetched for viewing, kept so clicking back and forth is
// instant; bounded by count and by the memory their content takes.
const FRAME_CACHE_SIZE = 20;
const FRAME_CACHE_BYTES = 48 * 1024 * 1024;
// How long "Copied" stays next to the frame id.
const COPIED_MS = 1500;

function initialCanvasId(): string {
  const fromUrl = new URLSearchParams(window.location.search ?? '').get('canvas')?.trim();
  return fromUrl || lastCanvas() || 'default';
}

function popupWasBlocked(): boolean {
  return new URLSearchParams(window.location.search ?? '').get('blocked') === '1';
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function exportFileName(canvasId: string): string {
  const d = new Date();
  const pad = (n: number) => String(n).padStart(2, '0');
  const stamp = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}-${pad(d.getHours())}${pad(d.getMinutes())}${pad(d.getSeconds())}`;
  return `${canvasId.replace(/[^\w.-]+/g, '_') || 'canvas'}-${stamp}.png`;
}

/** The error a user action ends with when an agent request took the canvas. */
function interruptedError(): Error {
  const err = new Error('interrupted by an agent request');
  err.name = 'AbortError';
  return err;
}

function downloadBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = name;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
}

export default function Canvas() {
  const [canvasId, setCanvasId] = useState(initialCanvasId);
  const [currentFrame, setCurrentFrame] = useState<CanvasFrame | null>(null);
  const [allowNetwork, setAllowNetwork] = useState(false);
  const [history, setHistory] = useState<FrameMeta[]>([]);
  const [copied, setCopied] = useState(false);
  const [manualCopy, setManualCopy] = useState<string | null>(null);
  const [connected, setConnected] = useState(false);
  const [lagged, setLagged] = useState(0);
  const [showHistory, setShowHistory] = useState(true);
  const [canvasList, setCanvasList] = useState<string[]>([]);
  const [removing, setRemoving] = useState(false);
  const [notice, setNotice] = useState<{ tone: 'error' | 'ok'; text: string } | null>(null);
  // The agent request holding the canvas: user actions wait until it ends.
  const [agentWork, setAgentWork] = useState<CanvasControl['kind'] | null>(null);
  const [pendingFrameId, setPendingFrameId] = useState<string | null>(null);
  const [exporting, setExporting] = useState<string | null>(null);
  const [blocked, setBlocked] = useState(popupWasBlocked);
  const wsRef = useRef<WebSocket | null>(null);
  const noticeTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);
  // Newest frame from the server: what eval/screenshot act on, even while the
  // user is looking at an earlier frame from history.
  const liveFrameRef = useRef<CanvasFrame | null>(null);
  const displayedFrameRef = useRef<CanvasFrame | null>(null);
  const loadedFrameIdRef = useRef<string | null>(null);
  const loadWaitersRef = useRef<Array<() => void>>([]);
  const [frameCache] = useState(() => new FrameCache<CanvasFrame>(FRAME_CACHE_SIZE, FRAME_CACHE_BYTES));
  // Agent requests running; while any is, the canvas belongs to the agent.
  const agentOpsRef = useRef(0);
  const agentTimersRef = useRef<Set<ReturnType<typeof setTimeout>>>(new Set());
  const resumeRef = useRef<ResumePoint<CanvasFrame> | null>(null);
  // The user's running action on the frame (export, sending a selection).
  const userOpRef = useRef<AbortController | null>(null);
  const historyFetchRef = useRef<AbortController | null>(null);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const canvasIdRef = useRef(canvasId);
  canvasIdRef.current = canvasId;
  displayedFrameRef.current = currentFrame;

  // Region selection state lives up here: new frames and agent requests read it.
  const [regionMode, setRegionMode] = useState(false);
  const [dragStart, setDragStart] = useState<{ x: number; y: number } | null>(null);
  const [dragBox, setDragBox] = useState<SelectionBox | null>(null);
  const [selection, setSelection] = useState<FrameSelection>(EMPTY_SELECTION);
  const [sending, setSending] = useState(false);
  const regionModeRef = useRef(regionMode);
  regionModeRef.current = regionMode;
  const dragStartRef = useRef(dragStart);
  dragStartRef.current = dragStart;
  // Region mode began on the live frame: leaving it goes back to following.
  const regionFollowRef = useRef(false);

  const showNotice = useCallback((tone: 'error' | 'ok', text: string) => {
    setNotice({ tone, text });
    if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
    noticeTimerRef.current = setTimeout(() => setNotice(null), 5000);
  }, []);

  useEffect(() => {
    const agentTimers = agentTimersRef.current;
    return () => {
      if (noticeTimerRef.current) clearTimeout(noticeTimerRef.current);
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      agentTimers.forEach((timer) => clearTimeout(timer));
      agentTimers.clear();
      userOpRef.current?.abort();
      historyFetchRef.current?.abort();
      frameCache.clear();
    };
  }, [frameCache]);

  const rememberFrame = useCallback((frame: CanvasFrame) => frameCache.put(frame), [frameCache]);

  // A frame was removed (here or by another viewer): drop it, and follow the
  // frame now current unless an earlier frame is on screen. Applied twice
  // (the DELETE answer and the socket event) it changes nothing more.
  const applyRemoval = useCallback(
    (frameId: string, current: CanvasFrame | null) => {
      const previousLiveId = liveFrameRef.current?.frame_id;
      frameCache.delete(frameId);
      if (resumeRef.current?.frame?.frame_id === frameId) resumeRef.current.frame = null;
      if (current) {
        liveFrameRef.current = current;
        rememberFrame(current);
      } else {
        liveFrameRef.current = null;
        frameCache.clear();
      }
      setCurrentFrame((shown) => frameShownAfterRemoval(shown, frameId, previousLiveId, current));
      setHistory((prev) => {
        const next = removeFrameMeta(prev, frameId, current);
        return current ? appendFrameMeta(next, metaOf(current)) : next;
      });
    },
    [frameCache, rememberFrame],
  );

  // The stored history of `id` (kept by the gateway across restarts), merged
  // with frames that came over the socket meanwhile.
  const loadHistory = useCallback(async (id: string) => {
    try {
      const data = await apiFetch<{ frames?: FrameMeta[] }>(
        `/api/canvas/${encodeURIComponent(id)}/history`,
      );
      if (canvasIdRef.current !== id) return;
      setHistory((seen) => mergeHistory(Array.isArray(data.frames) ? data.frames : [], seen));
    } catch {
      // The live frames still fill the list.
    }
  }, []);

  // Tell chat tabs this window is open (the sidebar highlights its entry).
  useEffect(() => {
    postCanvasMessage({ type: 'open', canvasId });
    const off = onCanvasMessage((message) => {
      if (message.type === 'ping') postCanvasMessage({ type: 'open', canvasId: canvasIdRef.current });
    });
    const onHide = () => postCanvasMessage({ type: 'closed' });
    window.addEventListener('pagehide', onHide);
    return () => {
      off();
      window.removeEventListener('pagehide', onHide);
    };
  }, [canvasId]);

  useEffect(() => {
    const previous = document.title;
    document.title = `${canvasId} · ${t('canvas.title')} — ZeroLite`;
    return () => {
      document.title = previous;
    };
  }, [canvasId]);

  // ── Frame loading ─────────────────────────────────────────────────────────
  const markLoaded = useCallback(() => {
    loadedFrameIdRef.current = displayedFrameRef.current?.frame_id ?? null;
    const waiters = loadWaitersRef.current;
    loadWaitersRef.current = [];
    waiters.forEach((resolve) => resolve());
  }, []);

  /** Show `frame` (if it is not already shown) and wait until its document loaded. */
  const showLoaded = useCallback(async (frame: CanvasFrame, signal?: AbortSignal): Promise<void> => {
    if (displayedFrameRef.current?.frame_id !== frame.frame_id) setCurrentFrame(frame);
    const deadline = Date.now() + 5000;
    while (loadedFrameIdRef.current !== frame.frame_id) {
      if (signal?.aborted) throw interruptedError();
      if (Date.now() > deadline) throw new Error('the canvas frame did not finish loading');
      await new Promise<void>((resolve) => {
        loadWaitersRef.current.push(resolve);
        setTimeout(resolve, 250);
      });
    }
  }, []);

  // ── Bridge into the html frame ────────────────────────────────────────────
  const bridgeCall = useCallback(
    <T = string,>(
      request: CanvasBridgeOp,
      timeoutMs: number,
      onProgress?: (done: number, total: number) => void,
      signal?: AbortSignal,
    ): Promise<T> => {
      const target = iframeRef.current?.contentWindow;
      if (!target) return Promise.reject(new Error('the canvas frame is not available'));
      if (signal?.aborted) return Promise.reject(interruptedError());
      const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
      return new Promise<T>((resolve, reject) => {
        const settle = () => {
          clearTimeout(timer);
          window.removeEventListener('message', onMessage);
          signal?.removeEventListener('abort', onAbort);
        };
        // The user's action gave way to an agent request: stop it in the frame too.
        const onAbort = () => {
          settle();
          target.postMessage({ __zcCanvas: 1, id: `${id}-cancel`, op: 'cancel', target: id }, '*');
          reject(interruptedError());
        };
        const onTimeout = () => {
          window.removeEventListener('message', onMessage);
          signal?.removeEventListener('abort', onAbort);
          reject(
            new Error(
              onProgress
                ? `the page stopped answering for ${timeoutMs} ms`
                : `timed out after ${timeoutMs} ms with no answer from the page (an awaited promise ` +
                    'never settled, or a script is still running); pass a larger timeout_secs or ' +
                    'race the slow part against a timer',
            ),
          );
        };
        // With progress messages the limit is idle time: each one restarts it.
        let timer = setTimeout(onTimeout, timeoutMs);
        function onMessage(event: MessageEvent) {
          const data = event.data as CanvasBridgeReply | null;
          if (event.source !== target || !data || data.__zcCanvas !== 1 || data.id !== id) return;
          clearTimeout(timer);
          if (data.progress && data.ok === undefined) {
            onProgress?.(data.progress[0], data.progress[1]);
            timer = setTimeout(onTimeout, timeoutMs);
            return;
          }
          settle();
          if (data.ok) resolve((data.value ?? '') as T);
          else reject(new Error(data.error || 'the canvas frame reported an error'));
        }
        window.addEventListener('message', onMessage);
        signal?.addEventListener('abort', onAbort);
        // The sandboxed frame has an opaque origin, so no narrower target fits.
        const message: CanvasBridgeRequest = { __zcCanvas: 1, id, ...request };
        target.postMessage(message, '*');
      });
    },
    [],
  );

  /**
   * Rasterize the shown frame to a JPEG data URI: only `region` ([x, y, width,
   * height] in page CSS px, as a Canvas selection gives it), or without one the
   * drawn part of the page, which `area` then names. Drawn larger when small.
   */
  const captureShown = useCallback(
    async (frame: CanvasFrame, region?: [number, number, number, number]): Promise<CanvasCaptureValue> => {
      const crop = region ? { x: region[0], y: region[1], w: region[2], h: region[3] } : null;
      const enlarge = { minLongEdge: REGION_MIN_LONG_EDGE, maxScale: REGION_MAX_SCALE };
      if (frame.content_type === 'html') {
        return bridgeCall<CanvasCaptureValue>(
          {
            op: 'capture',
            crop,
            margin: SCREENSHOT_MARGIN,
            maxEdge: MAX_SCREENSHOT_EDGE,
            maxBytes: MAX_SCREENSHOT_BYTES,
            maxHeight: region ? MAX_REGION_PAGE_HEIGHT : MAX_CAPTURE_HEIGHT,
            ...enlarge,
          },
          CAPTURE_BRIDGE_TIMEOUT_MS,
        );
      }
      // Non-scriptable frames: rasterize a parsed copy here. It never runs
      // script — an SVG-as-image cannot.
      const iframe = iframeRef.current;
      const srcdoc = iframe?.getAttribute('srcdoc');
      if (!iframe || !srcdoc) throw new Error('the canvas frame is not available');
      const doc = new DOMParser().parseFromString(srcdoc, 'text/html');
      const background =
        getComputedStyle(document.documentElement).getPropertyValue('--pc-bg-base').trim() || '#1e1e24';
      // A region may lie below the fold: lay out the whole page (the live
      // frame shares this origin, so its height can be read).
      let height = iframe.clientHeight;
      if (crop) {
        const live = iframe.contentDocument?.documentElement;
        height = Math.min(Math.max(live?.scrollHeight ?? 0, iframe.clientHeight), MAX_REGION_PAGE_HEIGHT);
        if (crop.y >= height) throw new Error(`the region starts below the page (${height} CSS px tall)`);
      }
      const width = iframe.clientWidth;
      const xhtml = serializeDocument(doc);
      const area = crop
        ? undefined
        : capturedArea(
            await findContentBox(xhtml, { width, height }, SCREENSHOT_MARGIN, background),
            width,
            height,
          );
      const result = await rasterizeXhtml(xhtml, {
        width,
        height,
        crop: area ? areaCrop(area) : crop,
        background,
        maxEdge: MAX_SCREENSHOT_EDGE,
        maxBytes: MAX_SCREENSHOT_BYTES,
        pixelRatio: window.devicePixelRatio || 1,
        ...enlarge,
      });
      return { dataUrl: result.dataUrl, area };
    },
    [bridgeCall],
  );

  /** Draw the drawn part of the shown frame, past the visible area, into one full-resolution PNG. */
  const exportShown = useCallback(
    async (
      frame: CanvasFrame,
      onProgress: (done: number, total: number) => void,
      signal?: AbortSignal,
    ): Promise<CanvasExportValue> => {
      if (frame.content_type === 'html') {
        return bridgeCall<CanvasExportValue>(
          {
            op: 'export',
            scale: EXPORT_SCALE,
            maxScale: EXPORT_MAX_SCALE,
            minLongEdge: EXPORT_MIN_LONG_EDGE,
            margin: EXPORT_MARGIN,
            maxHeight: MAX_EXPORT_HEIGHT,
          },
          EXPORT_IDLE_TIMEOUT_MS,
          onProgress,
          signal,
        );
      }
      const checkAbort = () => {
        if (signal?.aborted) throw interruptedError();
      };
      // Non-scriptable frames: lay out a copy in a hidden frame that runs no
      // script (sandboxed without allow-scripts), so its full size can be read.
      const iframe = iframeRef.current;
      const srcdoc = iframe?.getAttribute('srcdoc');
      if (!iframe || !srcdoc) throw new Error('the canvas frame is not available');
      const probe = document.createElement('iframe');
      probe.setAttribute('sandbox', 'allow-same-origin');
      probe.setAttribute('aria-hidden', 'true');
      probe.tabIndex = -1;
      probe.style.cssText =
        `position:fixed;left:-100000px;top:0;width:${iframe.clientWidth}px;` +
        `height:${iframe.clientHeight}px;border:0;visibility:hidden`;
      try {
        await new Promise<void>((resolve) => {
          probe.onload = () => resolve();
          probe.srcdoc = srcdoc;
          document.body.appendChild(probe);
        });
        checkAbort();
        const doc = probe.contentDocument;
        if (!doc) throw new Error('the canvas frame could not be laid out');
        const extent = measureDocument(doc, MAX_EXPORT_HEIGHT);
        const background =
          getComputedStyle(document.documentElement).getPropertyValue('--pc-bg-base').trim() || '#1e1e24';
        const xhtml = serializeDocument(doc);
        const found = await findContentBox(xhtml, extent, EXPORT_MARGIN, background);
        checkAbort();
        const box = found ?? {
          x: 0,
          y: 0,
          width: extent.width,
          height: extent.height,
        };
        const out = await exportXhtmlPng(
          xhtml,
          {
            x: box.x,
            y: box.y,
            width: box.width,
            height: box.height,
            layoutWidth: extent.width,
            layoutHeight: extent.height,
            scale: EXPORT_SCALE,
            maxScale: EXPORT_MAX_SCALE,
            minLongEdge: EXPORT_MIN_LONG_EDGE,
            background,
            // Throwing here stops the export at the next tile.
            onProgress: (done, total) => {
              checkAbort();
              onProgress(done, total);
            },
          },
          createPngWriter,
        );
        return { blob: out.blob, width: out.width, height: out.height, truncated: extent.truncated };
      } finally {
        probe.remove();
      }
    },
    [bridgeCall],
  );

  /** Where the shown frame is scrolled, how big its page is, and its SVG's units. */
  const frameGeometry = useCallback(
    async (frame: CanvasFrame, signal?: AbortSignal): Promise<FrameGeometry> => {
      if (frame.content_type === 'html') {
        return bridgeCall<FrameGeometry>({ op: 'geometry' }, CAPTURE_BRIDGE_TIMEOUT_MS, undefined, signal);
      }
      // Script-free frames share this origin (sandbox allow-same-origin only).
      const win = iframeRef.current?.contentWindow;
      if (!win) throw new Error('the canvas frame is not available');
      return readFrameGeometry(win);
    },
    [bridgeCall],
  );

  /** The visible elements of the shown frame, at most `limit`. */
  const frameOutline = useCallback(
    async (frame: CanvasFrame, limit: number, signal?: AbortSignal): Promise<FrameOutline> => {
      if (frame.content_type === 'html') {
        return bridgeCall<FrameOutline>({ op: 'outline', limit }, CAPTURE_BRIDGE_TIMEOUT_MS, undefined, signal);
      }
      const win = iframeRef.current?.contentWindow;
      if (!win) throw new Error('the canvas frame is not available');
      return readFrameOutline(win, limit);
    },
    [bridgeCall],
  );

  // ── Agent requests (eval / screenshot / outline) ────────────────────────────────────
  // An agent request takes the canvas: the user's running action on the frame
  // stops (with a notice), user actions are locked, and the live frame is
  // shown until the last request ends; then the user gets back the frame they
  // were looking at, or the newest frame when they were following it.
  const beginAgentOp = useCallback(
    (kind: CanvasControl['kind']) => {
      if (agentOpsRef.current === 0) {
        const shown = displayedFrameRef.current;
        const live = liveFrameRef.current;
        resumeRef.current = {
          frame: shown,
          following: !regionModeRef.current && (!shown || shown.frame_id === live?.frame_id),
        };
        const running = userOpRef.current;
        const drawing = dragStartRef.current !== null;
        userOpRef.current = null;
        running?.abort();
        setDragStart(null);
        setDragBox(null);
        if (running || drawing) showNotice('error', t('canvas.agent_interrupted'));
      }
      agentOpsRef.current += 1;
      setAgentWork(kind);
    },
    [showNotice],
  );

  const endAgentOp = useCallback((kind: CanvasControl['kind'], started: number) => {
    const release = () => {
      agentOpsRef.current = Math.max(0, agentOpsRef.current - 1);
      if (agentOpsRef.current > 0) return;
      const next = frameAfterAgent(resumeRef.current, liveFrameRef.current);
      resumeRef.current = null;
      setAgentWork(null);
      if (next) setCurrentFrame(next);
    };
    const minMs = kind === 'screenshot' ? CAPTURE_PILL_MIN_MS : AGENT_LOCK_MIN_MS;
    const wait = minMs - (Date.now() - started);
    if (wait <= 0) {
      release();
      return;
    }
    const timer = setTimeout(() => {
      agentTimersRef.current.delete(timer);
      release();
    }, wait);
    agentTimersRef.current.add(timer);
  }, []);

  const handleControl = useCallback(
    async (id: string, request: CanvasControl) => {
      let payload: string | undefined;
      let area: CapturedArea | undefined;
      let error: string | undefined;
      const started = Date.now();
      beginAgentOp(request.kind);
      try {
        const live = liveFrameRef.current;
        if (!live) throw new Error('the canvas is empty');
        await showLoaded(live);
        if (request.kind === 'eval') {
          if (live.content_type !== 'html') {
            throw new Error(
              `content_type '${live.content_type}' is not scriptable; use snapshot to read its source`,
            );
          }
          const timeoutMs = Math.min(
            Math.max(request.timeout_ms ?? EVAL_BRIDGE_TIMEOUT_MS, 1000),
            EVAL_BRIDGE_TIMEOUT_MAX_MS,
          );
          payload = await bridgeCall({ op: 'eval', expression: request.expression ?? '' }, timeoutMs);
        } else if (request.kind === 'outline') {
          const outline = await frameOutline(live, MAX_OUTLINE_ITEMS);
          payload = describeOutline(outline, await frameGeometry(live));
        } else {
          ({ dataUrl: payload, area } = await captureShown(live, request.region));
        }
      } catch (err) {
        error = errorText(err);
      } finally {
        endAgentOp(request.kind, started);
      }
      try {
        await apiFetch(`/api/canvas/${encodeURIComponent(id)}/result`, {
          method: 'POST',
          body: JSON.stringify({ request_id: request.request_id, payload, error, area }),
        });
      } catch {
        // 409: another open viewer answered first. Nothing to do either way.
      }
    },
    [beginAgentOp, bridgeCall, captureShown, endAgentOp, frameGeometry, frameOutline, showLoaded],
  );

  // ── Socket ────────────────────────────────────────────────────────────────
  const getWsUrl = useCallback((id: string) => {
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const base = basePath || '';
    return `${proto}//${location.host}${base}/ws/canvas/${encodeURIComponent(id)}`;
  }, []);

  // Canvas the socket stopped for under dashboard sign-in, reconnected once the
  // session is usable again; and the pending reconnect after a gateway reload
  // or a refused upgrade.
  const haltedCanvasRef = useRef<string | null>(null);
  const reloadTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Connect to canvas WebSocket. `retrying` marks the one retry of a socket
  // that never opened.
  const connectWs = useCallback((id: string, retrying = false) => {
    haltedCanvasRef.current = null;
    if (reloadTimerRef.current) clearTimeout(reloadTimerRef.current);
    reloadTimerRef.current = null;
    const previous = wsRef.current;
    wsRef.current = null;
    previous?.close();

    const token = getToken();
    const protocols = token ? ['zeroclaw.v1', `bearer.${token}`] : ['zeroclaw.v1'];
    const ws = new WebSocket(getWsUrl(id), protocols);

    let opened = false;
    ws.onopen = () => {
      opened = true;
      setConnected(true);
      setLagged(0);
      void loadHistory(id);
    };
    ws.onclose = (event: CloseEvent) => {
      setConnected(false);
      // A socket this page replaced or closed on unmount needs nothing more.
      if (wsRef.current !== ws) return;
      if (routeSessionClose(event.code)) {
        haltedCanvasRef.current = id;
      } else if (event.code === 1001) {
        // The gateway reloaded: connect to the new one.
        reloadTimerRef.current = setTimeout(() => connectWs(id), 1000);
      } else if (!opened && !retrying) {
        // Refused before it opened (a gateway in the middle of a reload
        // refuses the upgrade): try once more.
        reloadTimerRef.current = setTimeout(() => connectWs(id, true), 1000);
      }
    };
    ws.onerror = () => setConnected(false);

    ws.onmessage = (event) => {
      if (wsRef.current !== ws) return;
      let msg: WsCanvasMessage;
      try {
        msg = JSON.parse(event.data);
      } catch {
        return;
      }
      if (msg.type === 'frame' && msg.frame) {
        setAllowNetwork(msg.allow_network === true);
        if (msg.frame.content_type === 'clear') {
          liveFrameRef.current = null;
          if (resumeRef.current) resumeRef.current = { frame: null, following: true };
          setCurrentFrame(null);
          setHistory([]);
          frameCache.clear();
        } else {
          const frame = msg.frame;
          const previousLiveId = liveFrameRef.current?.frame_id;
          liveFrameRef.current = frame;
          rememberFrame(frame);
          // Only a user following the live frame is moved to the new one: an
          // earlier frame, a region selection or an agent request keeps the
          // frame on screen (the history list shows the new one).
          const held = regionModeRef.current || agentOpsRef.current > 0;
          if (followsNewFrame(displayedFrameRef.current?.frame_id, previousLiveId, held)) {
            setCurrentFrame(frame);
          }
          setHistory((prev) => appendFrameMeta(prev, metaOf(frame)));
        }
      } else if (msg.type === 'frame_removed' && msg.frame_id) {
        setAllowNetwork(msg.allow_network === true);
        applyRemoval(msg.frame_id, msg.frame ?? null);
      } else if (msg.type === 'control' && msg.request) {
        void handleControl(id, msg.request);
      } else if (msg.type === 'lagged') {
        setLagged((n) => n + (msg.missed_frames ?? 0));
      }
    };

    wsRef.current = ws;
  }, [applyRemoval, frameCache, getWsUrl, handleControl, loadHistory, rememberFrame]);

  useEffect(() => {
    connectWs(canvasId);
    return () => {
      haltedCanvasRef.current = null;
      if (reloadTimerRef.current) clearTimeout(reloadTimerRef.current);
      const ws = wsRef.current;
      wsRef.current = null;
      ws?.close();
    };
  }, [canvasId, connectWs]);

  useEffect(() => {
    const onResumed = () => {
      const id = haltedCanvasRef.current;
      if (id !== null) connectWs(id);
    };
    window.addEventListener(AUTH_EVENTS.resumed, onResumed);
    return () => window.removeEventListener(AUTH_EVENTS.resumed, onResumed);
  }, [connectWs]);

  // Fetch the canvas list every 5s — paused while the tab is hidden.
  usePolling(async (isStale) => {
    try {
      const data = await apiFetch<{ canvases: string[] }>('/api/canvas');
      if (!isStale()) setCanvasList(data.canvases || []);
    } catch {
      // ignore
    }
  }, 5000);

  const canvasOptions = useMemo(
    () => Array.from(new Set([canvasId, ...canvasList])).sort(),
    [canvasId, canvasList],
  );

  // Build srcdoc HTML for the iframe — avoids needing allow-same-origin to
  // access contentDocument.  Content types that don't need scripts get a
  // restrictive CSP meta tag; only the explicit `html` content type can
  // execute scripts inside the opaque-origin sandbox.  Every other content
  // type — including any unrecognised type — renders an inert no-script
  // document, so a previous frame's srcdoc can never remain visible or active
  // across a content_type transition.
  const srcdoc = useMemo(() => {
    if (!currentFrame) return undefined;

    const cs = getComputedStyle(document.documentElement);
    const bgBase = cs.getPropertyValue('--pc-bg-base').trim() || '#1e1e24';
    const textPrimary = cs.getPropertyValue('--pc-text-primary').trim() || '#d4d4d8';
    const textSecondary = cs.getPropertyValue('--pc-text-secondary').trim() || '#a1a1aa';
    const fontMono = cs.getPropertyValue('--pc-font-mono').trim() || 'monospace';
    const fontUi = cs.getPropertyValue('--pc-font-ui').trim() || 'system-ui,sans-serif';

    // CSP that blocks all scripts — used for non-interactive content types
    // and for the inert placeholder.  object-src 'none' is required
    // separately because in the absence of a default-src directive,
    // object-src would otherwise fall back to * and allow <object>,
    // <embed>, and <applet> to load external content from these frames.
    const noScriptCsp =
      '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; img-src data: https: http:; script-src \'none\'; object-src \'none\'">';

    // Inert placeholder document: the deny-by-default fallback for any
    // unrecognised content_type.
    const inertDoc =
      `<!DOCTYPE html><html><head>${noScriptCsp}</head><body style="margin:0;background:${bgBase};"></body></html>`;

    if (currentFrame.content_type === 'svg') {
      // Strip active SVG elements (<script>, <foreignObject>, <animate*>, <set>, <handler>)
      // and event-handler attributes to prevent script execution / HTML embedding.
      const sanitized = currentFrame.content
        .replace(/<(script|foreignObject|iframe|object|embed|handler)\b[^>]*>[\s\S]*?<\/\1\s*>/gi, '')
        .replace(/<(script|foreignObject|iframe|object|embed|handler|animate\w*|set)\b[^>]*\/?>/gi, '')
        .replace(/\bon\w+\s*=\s*("[^"]*"|'[^']*'|[^\s>]*)/gi, '')
        .replace(/\b(?:xlink:)?href\s*=\s*("[\s]*javascript:[^"]*"|'[\s]*javascript:[^']*'|javascript:[^\s>]*)/gi, '');
      return `<!DOCTYPE html><html><head>${noScriptCsp}<style>body{margin:0;display:flex;align-items:center;justify-content:center;min-height:100vh;background:${bgBase};}</style></head><body>${sanitized}</body></html>`;
    }

    if (currentFrame.content_type === 'markdown') {
      const escaped = currentFrame.content
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
      return `<!DOCTYPE html><html><head>${noScriptCsp}<style>body{margin:1rem;font-family:${fontUi};color:${textSecondary};background:${bgBase};line-height:1.6;}pre{white-space:pre-wrap;word-wrap:break-word;}</style></head><body><pre>${escaped}</pre></body></html>`;
    }

    if (currentFrame.content_type === 'text') {
      const escaped = currentFrame.content
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;');
      return `<!DOCTYPE html><html><head>${noScriptCsp}<style>body{margin:1rem;font-family:${fontMono};color:${textPrimary};background:${bgBase};white-space:pre-wrap;}</style></head><body>${escaped}</body></html>`;
    }

    if (currentFrame.content_type === 'html') {
      return canvasHtmlDocument(currentFrame.content, { allowNetwork });
    }

    // Unrecognised content_type — render inert rather than defaulting to
    // scriptable HTML.  Future content types must be added explicitly above.
    return inertDoc;
  }, [currentFrame, allowNetwork]);

  // ── Actions ───────────────────────────────────────────────────────────────
  const switchCanvas = (next: string) => {
    const id = next.trim();
    if (!id || id === canvasId) return;
    setNotice(null);
    setRegionMode(false);
    setSelection(EMPTY_SELECTION);
    historyFetchRef.current?.abort();
    historyFetchRef.current = null;
    setPendingFrameId(null);
    rememberCanvas(id);
    try {
      const url = new URL(window.location.href);
      url.searchParams.set('canvas', id);
      url.searchParams.delete('blocked');
      window.history.replaceState(window.history.state, '', url);
    } catch {
      // no history API (tests): the state change alone is enough.
    }
    liveFrameRef.current = null;
    frameCache.clear();
    setCanvasId(id);
    setCurrentFrame(null);
    setHistory([]);
    setManualCopy(null);
    setLagged(0);
  };

  // Show an earlier frame: the live one, one fetched before, or fetched now.
  // Only the last click counts: a fetch still running for an earlier click is
  // aborted, so a late answer never replaces the frame picked after it.
  const showHistoryFrame = useCallback(
    async (frameId: string) => {
      if (agentOpsRef.current > 0) return;
      historyFetchRef.current?.abort();
      historyFetchRef.current = null;
      setPendingFrameId(null);
      const live = liveFrameRef.current;
      if (live?.frame_id === frameId) {
        setCurrentFrame(live);
        return;
      }
      const cached = frameCache.get(frameId);
      if (cached) {
        setCurrentFrame(cached);
        return;
      }
      const id = canvasIdRef.current;
      const fetchCtl = new AbortController();
      historyFetchRef.current = fetchCtl;
      setPendingFrameId(frameId);
      try {
        const data = await apiFetch<{ frame: CanvasFrame }>(
          `/api/canvas/${encodeURIComponent(id)}/frames/${encodeURIComponent(frameId)}`,
          { signal: fetchCtl.signal },
        );
        if (fetchCtl.signal.aborted || canvasIdRef.current !== id || !data.frame) return;
        rememberFrame(data.frame);
        // An agent request took the canvas meanwhile: show it once it ends.
        if (agentOpsRef.current > 0) resumeRef.current = { frame: data.frame, following: false };
        else setCurrentFrame(data.frame);
      } catch (err) {
        if (!fetchCtl.signal.aborted) showNotice('error', `${t('canvas.frame_load_failed')}${errorText(err)}`);
      } finally {
        if (historyFetchRef.current === fetchCtl) {
          historyFetchRef.current = null;
          setPendingFrameId(null);
        }
      }
    },
    [frameCache, rememberFrame, showNotice],
  );

  const showLatest = () => {
    const live = liveFrameRef.current;
    if (live && agentOpsRef.current === 0) void showHistoryFrame(live.frame_id);
  };

  // Copy the full id of the shown frame; over plain http the clipboard API is
  // missing, so the selection copy is used, and failing that the id is shown
  // selected for Ctrl+C.
  const copyFrameId = async (frameId: string) => {
    const ok = await copyText(frameId, {
      isSecureContext: window.isSecureContext === true,
      clipboard: navigator.clipboard,
      execCopy: execCopyIn(document),
    });
    if (!ok) {
      setManualCopy(frameId);
      return;
    }
    setManualCopy(null);
    setCopied(true);
    if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
    copiedTimerRef.current = setTimeout(() => setCopied(false), COPIED_MS);
  };

  const handleReconnect = () => {
    setNotice(null);
    try {
      connectWs(canvasId);
    } catch (err) {
      showNotice('error', `${t('canvas.reconnect_failed')}${errorText(err)}`);
    }
  };

  // Remove the frame on screen. The frame before it becomes current when it
  // was the current one; the last one leaves the canvas empty.
  const handleRemove = async () => {
    const frame = currentFrame;
    if (!frame || removing || agentOpsRef.current > 0) return;
    setNotice(null);
    setRemoving(true);
    const id = canvasId;
    try {
      await apiFetch(
        `/api/canvas/${encodeURIComponent(id)}/frames/${encodeURIComponent(frame.frame_id)}`,
        { method: 'DELETE' },
      );
      if (canvasIdRef.current !== id) return;
      // The socket event carries the frame now current; until it arrives,
      // show what this page already has.
      const live = liveFrameRef.current;
      if (live && live.frame_id !== frame.frame_id) {
        applyRemoval(frame.frame_id, live);
      }
    } catch (err) {
      showNotice('error', `${t('canvas.remove_failed')}${errorText(err)}`);
    } finally {
      setRemoving(false);
    }
  };

  // ── Region selection ──────────────────────────────────────────────────────
  // The user draws boxes over the frame; Send puts their coordinates (page
  // CSS px, and SVG units for an SVG) into this agent's chat draft as text.
  // The overlay takes the wheel, so the frame cannot scroll while boxes are
  // drawn: viewport boxes and the scroll read at send time stay consistent.
  // Region mode holds the frame on screen (new frames do not replace it).
  const shownFrameId = currentFrame?.frame_id;
  const boxes = boxesOn(selection, shownFrameId);

  const enterRegionMode = () => {
    regionFollowRef.current =
      !!displayedFrameRef.current && displayedFrameRef.current.frame_id === liveFrameRef.current?.frame_id;
    setRegionMode(true);
  };

  // Leaving region mode drops the boxes; a user who started it on the live
  // frame follows the live frame again.
  const exitRegionMode = useCallback(() => {
    setRegionMode(false);
    setDragStart(null);
    setDragBox(null);
    setSelection(EMPTY_SELECTION);
    const live = liveFrameRef.current;
    if (regionFollowRef.current && live && agentOpsRef.current === 0) setCurrentFrame(live);
    regionFollowRef.current = false;
  }, []);

  // Boxes belong to the layout they were drawn on: they show only on their
  // frame; a drag in progress ends when the frame changes.
  useEffect(() => {
    setDragStart(null);
    setDragBox(null);
  }, [shownFrameId]);

  // Esc leaves region selection (but not while the selection is being sent,
  // nor while an agent request holds the canvas).
  useEffect(() => {
    if (!regionMode || sending || agentWork) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      exitRegionMode();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [regionMode, sending, agentWork, exitRegionMode]);

  const pointIn = (event: React.PointerEvent<HTMLDivElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    return {
      x: Math.max(0, Math.min(rect.width, event.clientX - rect.left)),
      y: Math.max(0, Math.min(rect.height, event.clientY - rect.top)),
    };
  };

  const onRegionDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (sending || agentOpsRef.current > 0 || boxes.length >= MAX_SELECTION_BOXES) return;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    const p = pointIn(event);
    setDragStart(p);
    setDragBox({ x: p.x, y: p.y, w: 0, h: 0 });
  };
  const onRegionMove = (event: React.PointerEvent<HTMLDivElement>) => {
    if (!dragStart) return;
    const p = pointIn(event);
    setDragBox({
      x: Math.min(dragStart.x, p.x),
      y: Math.min(dragStart.y, p.y),
      w: Math.abs(p.x - dragStart.x),
      h: Math.abs(p.y - dragStart.y),
    });
  };
  const onRegionUp = (event: React.PointerEvent<HTMLDivElement>) => {
    if (dragStart) {
      const box = boxFromDrag(dragStart, pointIn(event));
      const frameId = displayedFrameRef.current?.frame_id;
      if (box && frameId) setSelection((sel) => addBoxOn(sel, frameId, box));
    }
    setDragStart(null);
    setDragBox(null);
  };
  const removeBox = (index: number) => {
    const frameId = displayedFrameRef.current?.frame_id;
    if (frameId) setSelection((sel) => removeBoxOn(sel, frameId, index));
  };

  const sendSelection = async () => {
    const frame = displayedFrameRef.current;
    if (!frame || boxes.length === 0 || agentOpsRef.current > 0) return;
    const op = new AbortController();
    userOpRef.current = op;
    setSending(true);
    try {
      await showLoaded(frame, op.signal);
      const geometry = await frameGeometry(frame, op.signal);
      const outline = await frameOutline(frame, SELECTION_OUTLINE_ITEMS, op.signal);
      const text = describeSelection(
        canvasId,
        frame,
        boxes,
        geometry,
        liveFrameRef.current?.frame_id,
        (box) => describeElementsAt(box, outline.items),
      );
      if (op.signal.aborted) return;
      const id = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
      const acked = await new Promise<boolean>((resolve) => {
        const finish = (ok: boolean) => {
          clearTimeout(timer);
          off();
          op.signal.removeEventListener('abort', onAbort);
          resolve(ok);
        };
        const onAbort = () => finish(false);
        const timer = setTimeout(() => finish(false), SELECTION_ACK_TIMEOUT_MS);
        const off = onCanvasMessage((message) => {
          if (message.type === 'selection-ack' && message.id === id) finish(true);
        });
        op.signal.addEventListener('abort', onAbort);
        postCanvasMessage({ type: 'selection', id, canvasId, text });
      });
      if (op.signal.aborted) return;
      if (acked) {
        showNotice('ok', t('canvas.region_sent').replace('{agent}', canvasId));
        exitRegionMode();
      } else {
        showNotice('error', t('canvas.region_no_chat').replace('{agent}', canvasId));
      }
    } catch (err) {
      if (!op.signal.aborted) showNotice('error', `${t('canvas.region_failed')}${errorText(err)}`);
    } finally {
      if (userOpRef.current === op) userOpRef.current = null;
      setSending(false);
    }
  };

  const exportImage = async () => {
    const frame = displayedFrameRef.current;
    if (!frame || exporting || agentOpsRef.current > 0) return;
    const op = new AbortController();
    userOpRef.current = op;
    setNotice(null);
    setExporting(t('canvas.exporting').replace('{done}', '0').replace('{total}', '…'));
    try {
      await showLoaded(frame, op.signal);
      const out = await exportShown(
        frame,
        (done, total) =>
          setExporting(t('canvas.exporting').replace('{done}', String(done)).replace('{total}', String(total))),
        op.signal,
      );
      if (op.signal.aborted) return;
      downloadBlob(out.blob, exportFileName(canvasId));
      let text = t('canvas.export_done')
        .replace('{width}', String(out.width))
        .replace('{height}', String(out.height));
      if (out.truncated) text += t('canvas.export_truncated').replace('{max}', String(MAX_EXPORT_HEIGHT));
      showNotice('ok', text);
    } catch (err) {
      if (!op.signal.aborted) showNotice('error', `${t('canvas.export_failed')}${errorText(err)}`);
    } finally {
      if (userOpRef.current === op) userOpRef.current = null;
      setExporting(null);
    }
  };

  const isLive = !!currentFrame && currentFrame.frame_id === liveFrameRef.current?.frame_id;
  const locked = agentWork !== null;
  const newerFrames = useMemo(() => newerFrameCount(history, shownFrameId), [history, shownFrameId]);
  const historyNewestFirst = useMemo(() => [...history].reverse(), [history]);
  const agentWorkText = agentWork === 'screenshot' ? t('canvas.capturing') : t('canvas.agent_reading');

  // ── Render ────────────────────────────────────────────────────────────────
  return (
    <div className="pc-shell h-dvh flex flex-col bg-pc-base text-pc-text">
      <div className="flex items-center gap-2 flex-wrap min-h-10 px-3 py-1.5 border-b border-pc-border bg-pc-surface text-xs">
        <Monitor className="h-4 w-4 text-pc-accent shrink-0" aria-hidden="true" />
        <label htmlFor="canvas-pick" className="text-pc-text-muted">
          {t('canvas.select_canvas')}
        </label>
        <select
          id="canvas-pick"
          value={canvasId}
          onChange={(e) => switchCanvas(e.target.value)}
          disabled={locked}
          className="h-7 px-2 rounded-[var(--radius-md)] font-mono text-xs border border-pc-border bg-pc-input text-pc-text focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-pc-accent/40"
        >
          {canvasOptions.map((id) => (
            <option key={id} value={id}>
              {id}
            </option>
          ))}
        </select>
        <Badge tone={connected ? 'ok' : 'error'}>
          {connected ? t('canvas.connected') : t('canvas.disconnected')}
        </Badge>
        {lagged > 0 && (
          <Badge tone="warn">{t('canvas.lagged').replace('{n}', String(lagged))}</Badge>
        )}
        {agentWork && (
          <span
            role="status"
            title={t('canvas.agent_lock_hint')}
            className="inline-flex items-center gap-1.5 h-6 px-2.5 rounded-full font-medium border border-orange-500/40 bg-orange-500/15 text-orange-300"
          >
            {agentWork === 'screenshot' ? (
              <Camera className="h-3.5 w-3.5" aria-hidden="true" />
            ) : (
              <Lock className="h-3.5 w-3.5" aria-hidden="true" />
            )}
            {agentWorkText}
          </span>
        )}
        <span className="ml-auto text-pc-text-muted">
          {currentFrame && (
            <>
              {currentFrame.content_type}
              {' · '}
              {manualCopy === currentFrame.frame_id ? (
                <input
                  readOnly
                  autoFocus
                  value={currentFrame.frame_id}
                  aria-label={t('canvas.copy_manual')}
                  title={t('canvas.copy_manual')}
                  onFocus={(e) => e.currentTarget.select()}
                  onBlur={() => setManualCopy(null)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape' || e.key === 'Enter') setManualCopy(null);
                  }}
                  className="w-[23rem] max-w-full h-6 px-1 rounded-[var(--radius-sm)] font-mono text-xs border border-pc-accent/40 bg-pc-input text-pc-text"
                />
              ) : (
                <button
                  type="button"
                  onClick={() => void copyFrameId(currentFrame.frame_id)}
                  title={`${currentFrame.frame_id} — ${t('canvas.copy_frame_id')}`}
                  aria-label={t('canvas.copy_frame_id')}
                  className="font-mono text-pc-text-secondary hover:text-pc-accent hover:underline cursor-copy"
                >
                  {shortFrameId(currentFrame.frame_id)}
                </button>
              )}
              {copied && (
                <span role="status" className="ml-1 text-status-success">
                  {t('canvas.copied')}
                </span>
              )}
              {' · '}
              <span title={formatFrameTimeFull(currentFrame.timestamp)}>
                {formatFrameTime(currentFrame.timestamp)}
              </span>
              {!isLive && <span className="ml-2 text-status-warning">{t('canvas.history_frame')}</span>}
              {!isLive && liveFrameRef.current && (
                <button
                  type="button"
                  onClick={showLatest}
                  disabled={locked}
                  title={t('canvas.show_latest')}
                  className="ml-2 inline-flex items-center gap-1 text-pc-accent hover:underline disabled:opacity-50 disabled:no-underline"
                >
                  <SkipForward className="h-3.5 w-3.5" aria-hidden="true" />
                  {t('canvas.latest').replace('{n}', String(newerFrames))}
                </button>
              )}
            </>
          )}
        </span>
        <Button
          variant="ghost"
          size="sm"
          onClick={exportImage}
          disabled={!currentFrame || !!exporting || locked}
          title={t('canvas.export_image_hint')}
        >
          <ImageDown className="h-4 w-4" />
          <span aria-live="polite">{exporting ?? t('canvas.export_image')}</span>
        </Button>
        <Button
          variant={regionMode ? 'primary' : 'ghost'}
          size="sm"
          onClick={() => (regionMode ? exitRegionMode() : enterRegionMode())}
          disabled={!currentFrame || locked}
          aria-pressed={regionMode}
          title={t('canvas.select_region')}
        >
          <ScanLine className="h-4 w-4" />
          <span>{t('canvas.select_region')}</span>
        </Button>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => setShowHistory(!showHistory)}
          disabled={!currentFrame}
          title={t('canvas.toggle_history')}
          aria-label={t('canvas.toggle_history')}
          aria-pressed={showHistory}
        >
          <History className="h-4 w-4" />
        </Button>
        <Button
          variant="ghost"
          size="sm"
          onClick={handleRemove}
          disabled={!currentFrame || removing || locked}
          title={t('canvas.remove_frame')}
          aria-label={t('canvas.remove_frame')}
        >
          <Trash2 className="h-4 w-4" />
        </Button>
        <Button
          variant="ghost"
          size="sm"
          onClick={handleReconnect}
          disabled={connected}
          title={t('canvas.reconnect')}
          aria-label={t('canvas.reconnect')}
        >
          <RefreshCw className="h-4 w-4" />
        </Button>
      </div>

      {blocked && (
        <div
          role="alert"
          className="flex items-start gap-2 mx-3 mt-2 px-3 py-2 rounded-[var(--radius-md)] text-xs border border-status-warning/35 bg-status-warning/10 text-status-warning"
        >
          <AlertTriangle className="h-4 w-4 shrink-0 mt-px" aria-hidden="true" />
          <span className="flex-1">{t('canvas.popup_blocked')}</span>
          <button
            type="button"
            className="underline"
            onClick={() => window.history.back()}
          >
            {t('canvas.back_to_chat')}
          </button>
          <button type="button" aria-label={t('canvas.dismiss')} onClick={() => setBlocked(false)}>
            <X className="h-4 w-4" />
          </button>
        </div>
      )}

      {notice && (
        <div
          role={notice.tone === 'error' ? 'alert' : 'status'}
          className={[
            'mx-3 mt-2 px-3 py-2 rounded-[var(--radius-md)] text-xs border',
            notice.tone === 'error'
              ? 'border-status-error/25 bg-status-error/10 text-status-error'
              : 'border-status-success/25 bg-status-success/10 text-status-success',
          ].join(' ')}
        >
          {notice.text}
        </div>
      )}

      <div className="flex-1 flex min-h-0">
        <div className="relative flex-1 min-w-0 bg-pc-base">
          {currentFrame ? (
            <iframe
              ref={iframeRef}
              /* html runs its own scripts in an opaque origin. Every other type
                 runs none (no allow-scripts, CSP script-src 'none'), so it may
                 share this origin: the selection reads its scroll and SVG units. */
              sandbox={currentFrame.content_type === 'html' ? 'allow-scripts' : 'allow-same-origin'}
              srcDoc={srcdoc}
              onLoad={markLoaded}
              className="w-full h-full border-0"
              title={`${t('canvas.iframe_title_prefix')}${canvasId}`}
              style={{ background: 'var(--pc-bg-base)' }}
            />
          ) : (
            <div className="flex items-center justify-center h-full">
              <div className="text-center max-w-sm px-4">
                <Monitor className="h-12 w-12 mx-auto mb-3 text-pc-text-faint" />
                <p className="text-sm text-pc-text-muted">
                  {t('canvas.waiting_prefix')} <span className="font-mono text-pc-text-secondary">"{canvasId}"</span>
                </p>
                <p className="text-xs mt-1 text-pc-text-faint">{t('canvas.waiting_hint')}</p>
              </div>
            </div>
          )}

          {regionMode && currentFrame && (
            <div
              className="absolute inset-0 cursor-crosshair select-none touch-none bg-slate-900/25"
              onPointerDown={onRegionDown}
              onPointerMove={onRegionMove}
              onPointerUp={onRegionUp}
              aria-label={t('canvas.region_hint')}
            >
              {boxes.map((box, i) => (
                <div
                  key={`${box.x},${box.y},${i}`}
                  className="absolute border-2 border-pc-accent bg-pc-accent/10 pointer-events-none"
                  style={{ left: box.x, top: box.y, width: box.w, height: box.h }}
                >
                  <span className="absolute -top-6 -left-0.5 flex items-center gap-1 px-1.5 py-0.5 rounded text-[11px] font-mono bg-pc-accent text-pc-on-accent pointer-events-auto">
                    {i + 1} · {Math.round(box.w)} × {Math.round(box.h)}
                    <button
                      type="button"
                      onPointerDown={(e) => e.stopPropagation()}
                      onClick={() => removeBox(i)}
                      disabled={sending}
                      className="ml-0.5 rounded hover:bg-slate-900/20"
                      aria-label={t('canvas.region_remove').replace('{n}', String(i + 1))}
                      title={t('canvas.region_remove').replace('{n}', String(i + 1))}
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </span>
                </div>
              ))}
              {dragBox && (
                <div
                  className="absolute border-2 border-dashed border-pc-accent pointer-events-none"
                  style={{ left: dragBox.x, top: dragBox.y, width: dragBox.w, height: dragBox.h }}
                />
              )}
              <div
                className="absolute top-3 left-1/2 -translate-x-1/2 flex items-center gap-1.5 px-2 py-1.5 rounded-[var(--radius-md)] bg-pc-elevated border border-pc-border shadow"
                onPointerDown={(e) => e.stopPropagation()}
              >
                <span className="px-1 text-xs text-pc-text">
                  {boxes.length === 0
                    ? t('canvas.region_hint')
                    : boxes.length >= MAX_SELECTION_BOXES
                      ? t('canvas.region_full').replace('{max}', String(MAX_SELECTION_BOXES))
                      : t('canvas.region_count').replace('{n}', String(boxes.length))}
                </span>
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => setSelection(EMPTY_SELECTION)}
                  disabled={sending || boxes.length === 0}
                >
                  <RotateCcw className="h-4 w-4" />
                  {t('canvas.region_reset')}
                </Button>
                <Button variant="ghost" size="sm" onClick={exitRegionMode} disabled={sending}>
                  <X className="h-4 w-4" />
                  {t('canvas.region_cancel')}
                </Button>
                <Button variant="primary" size="sm" onClick={sendSelection} disabled={sending || boxes.length === 0}>
                  <Send className="h-4 w-4" />
                  {sending ? t('canvas.region_sending') : t('canvas.region_send')}
                </Button>
              </div>
            </div>
          )}

          {agentWork && currentFrame && (
            /* The agent's request owns the frame: block the user until it ends.
               This layer is outside the frame, so it is not in a screenshot. */
            <div
              data-testid="canvas-agent-lock"
              className="absolute inset-0 z-20 flex items-start justify-center pt-6 bg-slate-900/30 cursor-wait"
            >
              <span className="inline-flex items-center gap-2 px-3 py-2 rounded-[var(--radius-md)] text-xs font-medium border border-orange-500/40 bg-pc-elevated text-orange-300 shadow">
                <Lock className="h-4 w-4" aria-hidden="true" />
                {agentWorkText} · {t('canvas.agent_lock_hint')}
              </span>
            </div>
          )}
        </div>

        {showHistory && currentFrame && (
          <aside className="w-64 shrink-0 overflow-y-auto border-l border-pc-border bg-pc-surface">
            <div className="px-3 py-2 border-b border-pc-border text-[11px] font-medium uppercase tracking-wide text-pc-text-faint sticky top-0 bg-pc-surface">
              {t('canvas.frame_history')} ({history.length})
            </div>
            {history.length === 0 ? (
              <p className="p-3 text-xs text-pc-text-muted">{t('canvas.no_frames')}</p>
            ) : (
              /* A disabled fieldset locks every row without re-rendering them. */
              <fieldset disabled={locked} className="m-0 min-w-0 border-0 p-2 space-y-1 disabled:opacity-60">
                {historyNewestFirst.map((frame) => (
                  <HistoryRow
                    key={frame.frame_id}
                    frame={frame}
                    active={currentFrame.frame_id === frame.frame_id}
                    pending={pendingFrameId === frame.frame_id}
                    onPick={showHistoryFrame}
                  />
                ))}
              </fieldset>
            )}
          </aside>
        )}
      </div>
    </div>
  );
}

/** One history entry. Memoized: a new frame re-renders only the rows that changed. */
const HistoryRow = memo(function HistoryRow({
  frame,
  active,
  pending,
  onPick,
}: {
  frame: FrameMeta;
  active: boolean;
  pending: boolean;
  onPick: (frameId: string) => Promise<void>;
}) {
  return (
    <button
      type="button"
      data-frame-id={frame.frame_id}
      onClick={() => void onPick(frame.frame_id)}
      aria-busy={pending || undefined}
      className={[
        'w-full text-left px-2 py-1.5 rounded-[var(--radius-sm)] text-xs transition-colors border disabled:cursor-not-allowed',
        active ? 'bg-pc-accent/10 border-pc-accent/30' : 'border-transparent hover:bg-[var(--pc-hover)]',
        pending ? 'animate-pulse' : '',
      ].join(' ')}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="font-mono truncate">
          <span className="text-pc-accent">{frame.content_type}</span>
          <span className="text-pc-text-muted">{' · '}</span>
          <span className="text-pc-text-secondary" title={frame.frame_id}>
            {shortFrameId(frame.frame_id)}
          </span>
        </span>
        <span className="shrink-0 text-pc-text-muted" title={formatFrameTimeFull(frame.timestamp)}>
          {formatFrameTime(frame.timestamp)}
        </span>
      </div>
      <div className="truncate mt-0.5 text-[0.65rem] text-pc-text-muted">{frame.preview}</div>
    </button>
  );
});
