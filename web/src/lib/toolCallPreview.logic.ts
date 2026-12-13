/** Live previews of tool calls whose arguments the model is still writing.
 *
 *  The gateway sends `tool_call_delta` frames (index, name, the next slice of
 *  the raw argument JSON) while a response streams. They are display-only: the
 *  authoritative call arrives later as `tool_call`, or never when the response
 *  fails or is cut. This module owns the preview list and turns the partial
 *  JSON into something readable. Pure: no React, no DOM, so the Node test
 *  runner can import it.
 *
 *  Lifecycle (`reducePreviews`):
 *  - `delta`    appends to the open preview at that index, or opens one.
 *  - `settle`   (`usage`) the response is complete: its previews stop growing
 *               and wait for their `tool_call` frames, which arrive one at a
 *               time as the calls run.
 *  - `call`     a `tool_call` arrived: its card takes over, so the first
 *               preview with that name goes.
 *  - `clear`    the turn ended (done, aborted, error, reset).
 *
 *  A settled preview whose call never comes (a fallback response chose other
 *  calls) is dropped once the next step shows it is stale: at that step's
 *  first preview or its `usage`. Every call of the earlier step has been
 *  announced by then. Text or thinking frames do not count, because post-hoc
 *  narration can arrive between a step's `usage` and its calls.
 */

export interface ToolCallPreview {
  /** Position of the call within the response being written. */
  index: number;
  name: string;
  /** Raw argument JSON received so far. */
  raw: string;
  /** The response finished; the arguments are complete. */
  settled: boolean;
}

export type PreviewFrame =
  | { type: 'delta'; index: number; name: string; delta: string }
  | { type: 'settle' }
  | { type: 'call'; name: string }
  | { type: 'clear' };

export function reducePreviews(
  previews: readonly ToolCallPreview[],
  frame: PreviewFrame,
): ToolCallPreview[] {
  switch (frame.type) {
    case 'delta': {
      const open = previews.filter((p) => !p.settled);
      const at = open.findIndex((p) => p.index === frame.index);
      if (at === -1) {
        return [...open, { index: frame.index, name: frame.name, raw: frame.delta, settled: false }]
          .sort((a, b) => a.index - b.index);
      }
      const next = [...open];
      next[at] = { ...open[at]!, raw: open[at]!.raw + frame.delta };
      return next;
    }
    case 'settle':
      return previews.some((p) => !p.settled)
        ? previews.filter((p) => !p.settled).map((p) => ({ ...p, settled: true }))
        : [...previews];
    case 'call': {
      const at = previews.findIndex((p) => p.name === frame.name);
      return at === -1 ? [...previews] : previews.filter((_, i) => i !== at);
    }
    case 'clear':
      return [];
  }
}

/** One top-level field of a partial argument object. */
export interface PreviewField {
  key: string;
  /** Decoded text for a string value; the raw JSON text otherwise. */
  value: string;
  isString: boolean;
  /** The value's end has arrived. */
  complete: boolean;
}

/** Read the top-level fields of a JSON object that may be cut anywhere.
 *  Returns `null` when the text is not (the start of) an object. A field whose
 *  key is still arriving is left out; the last field may be incomplete. */
export function parsePartialArgs(raw: string): PreviewField[] | null {
  let i = skipWs(raw, 0);
  if (i >= raw.length) return [];
  if (raw[i] !== '{') return null;
  i += 1;
  const fields: PreviewField[] = [];
  for (;;) {
    i = skipWs(raw, i);
    if (raw[i] === ',') i = skipWs(raw, i + 1);
    if (i >= raw.length || raw[i] === '}') return fields;
    if (raw[i] !== '"') return fields;
    const key = readString(raw, i);
    if (!key.complete) return fields;
    i = skipWs(raw, key.end);
    if (raw[i] !== ':') return fields;
    i = skipWs(raw, i + 1);
    if (i >= raw.length) return fields;
    if (raw[i] === '"') {
      const value = readString(raw, i);
      fields.push({ key: key.text, value: value.text, isString: true, complete: value.complete });
      if (!value.complete) return fields;
      i = value.end;
    } else {
      const end = scanValue(raw, i);
      fields.push({
        key: key.text,
        value: raw.slice(i, end.end).trim(),
        isString: false,
        complete: end.complete,
      });
      if (!end.complete) return fields;
      i = end.end;
    }
  }
}

function skipWs(s: string, i: number): number {
  while (i < s.length && (s[i] === ' ' || s[i] === '\n' || s[i] === '\r' || s[i] === '\t')) i += 1;
  return i;
}

const SIMPLE_ESCAPES: Record<string, string> = {
  '"': '"', '\\': '\\', '/': '/', b: '\b', f: '\f', n: '\n', r: '\r', t: '\t',
};

/** Decode the JSON string starting at the quote at `start`. An escape cut in
 *  the middle is dropped rather than shown half-decoded; the next slice
 *  completes it. */
function readString(s: string, start: number): { text: string; end: number; complete: boolean } {
  let out = '';
  let i = start + 1;
  let runStart = i;
  while (i < s.length) {
    const c = s[i]!;
    if (c === '"') {
      out += s.slice(runStart, i);
      return { text: out, end: i + 1, complete: true };
    }
    if (c !== '\\') {
      i += 1;
      continue;
    }
    out += s.slice(runStart, i);
    const e = s[i + 1];
    if (e === undefined) return { text: out, end: s.length, complete: false };
    if (e === 'u') {
      const hex = s.slice(i + 2, i + 6);
      if (hex.length < 4) return { text: out, end: s.length, complete: false };
      out += String.fromCharCode(Number.parseInt(hex, 16) || 0xfffd);
      i += 6;
    } else {
      out += SIMPLE_ESCAPES[e] ?? e;
      i += 2;
    }
    runStart = i;
  }
  out += s.slice(runStart, i);
  return { text: out, end: s.length, complete: false };
}

/** Find the end of a non-string value (number, literal, object, array). */
function scanValue(s: string, start: number): { end: number; complete: boolean } {
  let depth = 0;
  let i = start;
  while (i < s.length) {
    const c = s[i]!;
    if (c === '"') {
      const str = readString(s, i);
      if (!str.complete) return { end: s.length, complete: false };
      i = str.end;
      continue;
    }
    if (c === '{' || c === '[') depth += 1;
    else if (c === '}' || c === ']') {
      if (depth === 0) return { end: i, complete: true };
      depth -= 1;
    } else if (c === ',' && depth === 0) {
      return { end: i, complete: true };
    }
    i += 1;
  }
  return { end: s.length, complete: false };
}

/** Characters of the body shown in a preview: its tail only, so the cost of
 *  rendering stays flat however long the argument grows. */
export const PREVIEW_TAIL_CHARS = 4000;

export interface PreviewView {
  /** A short subject for the header, e.g. the `path` being written. */
  subject?: string;
  /** Which field the body shows; absent when it shows the raw JSON. */
  bodyKey?: string;
  /** The tail of the body text. */
  tail: string;
  /** Something before `tail` was left out. */
  clipped: boolean;
  /** Size of the raw arguments received so far. */
  receivedChars: number;
  /** Lines in the whole body, not only the tail. */
  lines: number;
}

const SUBJECT_KEYS = ['path', 'file_path', 'url', 'name'];

/** What a preview card shows: a subject (the path, when one has arrived) and
 *  the tail of the field being written — for `file_write` its `content`, for
 *  `shell` its `command`. Falls back to the raw JSON when the arguments are not
 *  an object of fields. */
export function previewView(raw: string): PreviewView {
  const fields = parsePartialArgs(raw);
  const subjectField = fields?.find(
    (f) => f.isString && f.complete && SUBJECT_KEYS.includes(f.key) && f.value.length <= 300,
  );
  const body = fields
    ? [...fields].reverse().find((f) => f !== subjectField && f.isString)
    : undefined;
  const text = body ? body.value : raw;
  const clipped = text.length > PREVIEW_TAIL_CHARS;
  return {
    subject: subjectField?.value,
    bodyKey: body?.key,
    tail: clipped ? text.slice(text.length - PREVIEW_TAIL_CHARS) : text,
    clipped,
    receivedChars: raw.length,
    lines: text.length === 0 ? 0 : countLines(text),
  };
}

function countLines(text: string): number {
  let n = 1;
  for (let i = text.indexOf('\n'); i !== -1; i = text.indexOf('\n', i + 1)) n += 1;
  return n;
}

/** `48.2 KB`-style size for the preview header. */
export function formatReceived(chars: number): string {
  if (chars < 1024) return `${chars} B`;
  if (chars < 1024 * 1024) return `${(chars / 1024).toFixed(1)} KB`;
  return `${(chars / (1024 * 1024)).toFixed(1)} MB`;
}
