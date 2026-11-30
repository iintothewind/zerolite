/** Display and correlation helpers for stored message ids (`sessions.id`) and
 *  bubble timestamps. Pure: no React, no path aliases, so the Node test runner
 *  loads it directly. */
import type { SessionRowKind, TurnRowId } from '../types/api.ts';
import type { TurnSegments } from './turnSegments.ts';

/** Format bubble timestamps as `yy-MM-dd HH:mm:ss` (local time). */
export function formatMsgTime(d: Date): string {
  const pad = (n: number) => String(n).padStart(2, '0');
  const yy = String(d.getFullYear()).slice(-2);
  return `${yy}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** The id as the chat shows and copies it: `#48213`. */
export function formatMessageId(id: number): string {
  return `#${id}`;
}

/** A row id that names a stored row, else `undefined`. Backends without row
 *  ids (JSONL) report 0. */
export function storedRowId(id: number | null | undefined): number | undefined {
  return typeof id === 'number' && Number.isInteger(id) && id > 0 ? id : undefined;
}

/** Hover tooltip: `id: #N`, `result: #M`, `created: …`, each line only when
 *  known; `undefined` when none is. */
export function messageTooltip(meta: { id?: number; resultId?: number; created?: Date }): string | undefined {
  const lines: string[] = [];
  if (meta.id !== undefined) lines.push(`id: ${formatMessageId(meta.id)}`);
  if (meta.resultId !== undefined) lines.push(`result: ${formatMessageId(meta.resultId)}`);
  if (meta.created !== undefined) lines.push(`created: ${formatMsgTime(meta.created)}`);
  return lines.length > 0 ? lines.join('\n') : undefined;
}

export function firstRowIdOfKind(rows: readonly TurnRowId[], kind: SessionRowKind): number | undefined {
  return rows.find((row) => row.kind === kind)?.id;
}

export function lastRowIdOfKind(rows: readonly TurnRowId[], kind: SessionRowKind): number | undefined {
  for (let i = rows.length - 1; i >= 0; i--) {
    if (rows[i]!.kind === kind) return rows[i]!.id;
  }
  return undefined;
}

/** Stamp each tool call of a live trajectory with the ids of its stored call
 *  and result rows, matched on `tool_call_id`. Unmatched calls are left as
 *  they are. */
export function stampToolRowIds(segments: TurnSegments, rows: readonly TurnRowId[]): TurnSegments {
  if (rows.length === 0) return segments;
  const rowIdOf = (kind: SessionRowKind, callId: string) =>
    rows.find((row) => row.kind === kind && row.tool_call_id === callId)?.id;
  return {
    ...segments,
    steps: segments.steps.map((step) => ({
      ...step,
      toolCalls: step.toolCalls.map((call) => {
        if (call.id === undefined) return call;
        const rowId = rowIdOf('tool_call', call.id);
        const resultRowId = rowIdOf('tool_result', call.id);
        if (rowId === undefined && resultRowId === undefined) return call;
        return {
          ...call,
          ...(rowId !== undefined ? { rowId } : {}),
          ...(resultRowId !== undefined ? { resultRowId } : {}),
        };
      }),
    })),
  };
}
