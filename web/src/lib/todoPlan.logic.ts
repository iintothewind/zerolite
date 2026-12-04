// The agent's TodoWrite plan, derived from the chat transcript. Pure module
// (no React, no path aliases) so the Node test runner can load it directly.
import type { ToolCall } from './toolCall.ts';

export const TODO_WRITE_TOOL = 'TodoWrite';

export type TodoStatus = 'pending' | 'in_progress' | 'completed';

export interface TodoItem {
  content: string;
  status: TodoStatus;
  activeForm?: string;
}

/** Container the Progress panel uses at a given pane width. */
export type TodoLayout = 'sidebar' | 'drawer' | 'sheet';

function isStatus(value: unknown): value is TodoStatus {
  return value === 'pending' || value === 'in_progress' || value === 'completed';
}

/** Mirrors `parse_entries` in crates/zeroclaw-runtime/src/tools/todo_write.rs:
 *  null unless args is an object whose `todos` is an array and every item is
 *  an object with non-empty string `content` and a known `status`.
 *  `activeForm` is kept only when a non-empty string; `priority` is ignored. */
export function parseTodoArgs(args: unknown): TodoItem[] | null {
  if (typeof args !== 'object' || args === null || !('todos' in args)) return null;
  const { todos } = args;
  if (!Array.isArray(todos)) return null;
  const out: TodoItem[] = [];
  for (const entry of todos as unknown[]) {
    if (typeof entry !== 'object' || entry === null) return null;
    const { content, status, activeForm } = entry as Partial<Record<keyof TodoItem, unknown>>;
    if (typeof content !== 'string' || content === '' || !isStatus(status)) return null;
    out.push(
      typeof activeForm === 'string' && activeForm !== ''
        ? { content, status, activeForm }
        : { content, status },
    );
  }
  return out;
}

/** The newest parseable TodoWrite plan in the transcript (may be `[]`), or
 *  null when there is none. An unparseable newer call was rejected by the
 *  runtime too, so an older parseable plan is still the current one. */
export function latestTodoPlan(messages: readonly { toolCall?: ToolCall }[]): TodoItem[] | null {
  for (let i = messages.length - 1; i >= 0; i--) {
    const call = messages[i]?.toolCall;
    if (call?.name !== TODO_WRITE_TOOL) continue;
    const plan = parseTodoArgs(call.args);
    if (plan !== null) return plan;
  }
  return null;
}

/** in_progress → activeForm ?? content; otherwise content. */
export function todoLabel(item: TodoItem): string {
  return item.status === 'in_progress' ? (item.activeForm ?? item.content) : item.content;
}

export function todoProgress(items: readonly TodoItem[]): {
  done: number;
  total: number;
  current: TodoItem | undefined;
} {
  let done = 0;
  let current: TodoItem | undefined;
  for (const item of items) {
    if (item.status === 'completed') done++;
    else if (item.status === 'in_progress' && current === undefined) current = item;
  }
  return { done, total: items.length, current };
}

/** Pane width → container; thresholds match Tailwind's `sm` and `lg`. */
export function todoLayoutForWidth(width: number): TodoLayout {
  if (width >= 1024) return 'sidebar';
  if (width >= 640) return 'drawer';
  return 'sheet';
}
