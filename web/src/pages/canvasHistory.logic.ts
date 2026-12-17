// Canvas frame history list: what each entry shows, and how entries from the
// gateway's stored history and the live socket are combined.

/** One history entry, without the frame content (GET /api/canvas/:id/history). */
export interface FrameMeta {
  frame_id: string;
  content_type: string;
  timestamp: string;
  bytes?: number;
  preview: string;
}

/** Most entries the list keeps (the gateway keeps at most 1000 per agent). */
export const MAX_HISTORY_ENTRIES = 1000;

const PREVIEW_CHARS = 80;

const pad = (n: number) => String(n).padStart(2, '0');

/** `yy-MM-dd HH:mm` in local time; the raw text when it is not a date. */
export function formatFrameTime(timestamp: string): string {
  const d = new Date(timestamp);
  if (Number.isNaN(d.getTime())) return timestamp;
  return `${pad(d.getFullYear() % 100)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** `yyyy-MM-dd HH:mm:ss` in local time, for a tooltip. */
export function formatFrameTimeFull(timestamp: string): string {
  const d = new Date(timestamp);
  if (Number.isNaN(d.getTime())) return timestamp;
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** The first 8 characters of a frame id, as the list shows it. */
export function shortFrameId(frameId: string): string {
  return frameId.substring(0, 8);
}

/** The start of `content`, whitespace collapsed (as the gateway builds it). */
export function previewOf(content: string): string {
  return Array.from(content.trim().split(/\s+/).join(' ')).slice(0, PREVIEW_CHARS).join('');
}

/** The list entry of a frame received over the socket. */
export function metaOf(frame: { frame_id: string; content_type: string; timestamp: string; content: string }): FrameMeta {
  return {
    frame_id: frame.frame_id,
    content_type: frame.content_type,
    timestamp: frame.timestamp,
    preview: previewOf(frame.content),
  };
}

/** `list` with `entry` appended unless it is already there; oldest first, capped. */
export function appendFrameMeta(list: FrameMeta[], entry: FrameMeta, max = MAX_HISTORY_ENTRIES): FrameMeta[] {
  if (list.some((m) => m.frame_id === entry.frame_id)) return list;
  const next = [...list, entry];
  return next.length > max ? next.slice(next.length - max) : next;
}

/**
 * The stored history, then the entries seen on the socket that it does not
 * have yet (frames that arrived while the history was loading).
 */
export function mergeHistory(stored: FrameMeta[], seen: FrameMeta[], max = MAX_HISTORY_ENTRIES): FrameMeta[] {
  const ids = new Set(stored.map((m) => m.frame_id));
  const merged = [...stored, ...seen.filter((m) => !ids.has(m.frame_id))];
  return merged.length > max ? merged.slice(merged.length - max) : merged;
}

/**
 * The history after a frame was removed: without it, and empty when the
 * canvas has no frame left (`current` null).
 */
export function removeFrameMeta(list: FrameMeta[], frameId: string, current: { frame_id: string } | null): FrameMeta[] {
  if (!current) return [];
  return list.filter((m) => m.frame_id !== frameId);
}

/**
 * Which frame to show after `removedId` was removed and `current` became the
 * live frame: the new live frame when the removed or the old live frame was
 * on screen, else the earlier frame the user is looking at.
 */
export function frameShownAfterRemoval<F extends { frame_id: string }>(
  shown: F | null,
  removedId: string,
  previousLiveId: string | undefined,
  current: F | null,
): F | null {
  if (!current) return null;
  if (!shown || shown.frame_id === removedId || shown.frame_id === previousLiveId) return current;
  return shown;
}

interface CopyEnv {
  isSecureContext: boolean;
  clipboard?: { writeText(text: string): Promise<void> };
  /** Copy through a selected, hidden textarea; true when the browser copied. */
  execCopy: (text: string) => boolean;
}

/**
 * Copy `text`: the async clipboard where the page is a secure context, else
 * (plain http on a LAN address) the older selection copy. False when neither
 * copied, so the caller can show the text for a manual copy.
 */
export async function copyText(text: string, env: CopyEnv): Promise<boolean> {
  if (env.isSecureContext && env.clipboard) {
    try {
      await env.clipboard.writeText(text);
      return true;
    } catch {
      // fall through to the selection copy
    }
  }
  try {
    return env.execCopy(text);
  } catch {
    return false;
  }
}

/** The selection copy for [`copyText`] in a browser document. */
export function execCopyIn(doc: Document): (text: string) => boolean {
  return (text: string) => {
    const area = doc.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.top = '-1000px';
    area.style.opacity = '0';
    doc.body.appendChild(area);
    area.select();
    try {
      return doc.execCommand('copy');
    } finally {
      area.remove();
    }
  };
}
