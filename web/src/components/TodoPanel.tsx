import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type RefObject,
} from 'react';
import { ListTodo, X } from 'lucide-react';
import { t } from '@/lib/i18n';
import { useFocusTrap } from '@/hooks/useFocusTrap';
import {
  todoLabel,
  todoLayoutForWidth,
  todoProgress,
  type TodoItem,
  type TodoLayout,
  type TodoStatus,
} from '@/lib/todoPlan.logic';
import css from './TodoPanel.module.css';

/** Sheet geometry, as fractions of the pane height. */
const SHEET_HEIGHT = 0.92;
const SHEET_HALF_OFFSET = 0.42;

/** Container for the Progress panel, picked from the chat pane's own width
 *  (the pane may be one of two split panes, so the window width is wrong). */
export function useTodoLayout(rootRef: RefObject<HTMLElement | null>): {
  layout: TodoLayout;
  paneHeight: number;
} {
  const [state, setState] = useState<{ layout: TodoLayout; paneHeight: number }>({
    layout: 'sheet',
    paneHeight: 0,
  });

  useLayoutEffect(() => {
    const el = rootRef.current;
    if (!el) return;
    const measure = () => {
      const { width, height } = el.getBoundingClientRect();
      const layout = todoLayoutForWidth(width);
      setState((prev) =>
        prev.layout === layout && Math.abs(prev.paneHeight - height) < 1
          ? prev
          : { layout, paneHeight: height },
      );
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [rootRef]);

  return state;
}

const STATUS_CLASS: Record<TodoStatus, string | undefined> = {
  completed: css.completed,
  in_progress: css.inProgress,
  pending: css.pending,
};

export function TodoTimeline({ items, roomy }: { items: TodoItem[]; roomy: boolean }) {
  return (
    <ol className={roomy ? `${css.timeline} ${css.roomy}` : css.timeline}>
      {items.map((item, i) => (
        <li
          // Items carry no id; the list is replaced wholesale on every call.
          key={i}
          className={STATUS_CLASS[item.status]}
          aria-current={item.status === 'in_progress' ? 'step' : undefined}
        >
          <span className={css.node} aria-hidden="true" />
          {todoLabel(item)}
        </li>
      ))}
    </ol>
  );
}

export function TodoToggleButton({
  items,
  pressed,
  touch,
  onClick,
}: {
  items: TodoItem[];
  pressed: boolean;
  touch: boolean;
  onClick: () => void;
}) {
  if (items.length === 0) return null;
  const { done, total } = todoProgress(items);
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={pressed}
      aria-label={t('todo.toggle')}
      title={t('todo.toggle')}
      className={`flex shrink-0 items-center gap-1.5 px-2 h-7 rounded-[var(--radius-md)] text-xs font-medium border border-pc-border bg-pc-elevated text-pc-text-secondary transition-colors hover:text-pc-text hover:border-pc-border-strong focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)] aria-pressed:border-pc-accent/40 aria-pressed:bg-pc-accent/15 aria-pressed:text-pc-accent${
        touch ? " relative after:absolute after:-inset-2 after:content-['']" : ''
      }`}
    >
      <ListTodo className="h-4 w-4" />
      <span className="tabular-nums">{done}/{total}</span>
    </button>
  );
}

interface TodoPanelProps {
  items: TodoItem[];
  layout: TodoLayout;
  paneHeight: number;
  open: boolean;
  onClose: () => void;
}

/** One element for every layout, so the scroll position survives a
 *  breakpoint crossing: a docked sidebar, a right drawer, or a bottom sheet.
 *  Overlays (drawer, sheet) anchor to the nearest positioned ancestor. */
export function TodoPanel({ items, layout, paneHeight, open, onClose }: TodoPanelProps) {
  const panelRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const closeRef = useRef<HTMLButtonElement>(null);
  const drag = useRef<{ startY: number; start: number; off: number } | null>(null);
  const [expand, setExpand] = useState<'half' | 'full'>('half');
  const [dragging, setDragging] = useState(false);
  const [fade, setFade] = useState({ top: false, bottom: false });

  const hasItems = items.length > 0;
  const overlay = layout !== 'sidebar';
  const sheet = layout === 'sheet';
  const active = overlay && open && hasItems;

  useFocusTrap(panelRef, { onClose, enabled: active, preventDefaultOnEscape: true });

  useEffect(() => {
    if (active) closeRef.current?.focus({ preventScroll: true });
  }, [active]);

  // Each opening starts at half height.
  useEffect(() => {
    if (!open) setExpand('half');
  }, [open]);

  // The sheet's offset is written to the element directly, because a drag
  // writes it there too; React would not rewrite an unchanged style value.
  const sheetTransform = !open
    ? 'translateY(100%)'
    : expand === 'full'
      ? 'translateY(0)'
      : `translateY(${SHEET_HALF_OFFSET * paneHeight}px)`;
  useLayoutEffect(() => {
    const el = panelRef.current;
    if (!el || dragging) return;
    el.style.transform = sheet ? sheetTransform : '';
  }, [sheet, sheetTransform, dragging, hasItems]);

  const updateFade = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    const top = el.scrollTop > 1;
    const bottom = el.scrollTop + el.clientHeight < el.scrollHeight - 1;
    setFade((prev) => (prev.top === top && prev.bottom === bottom ? prev : { top, bottom }));
  }, []);

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    el.addEventListener('scroll', updateFade, { passive: true });
    let observer: ResizeObserver | undefined;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(updateFade);
      observer.observe(el);
    }
    return () => {
      el.removeEventListener('scroll', updateFade);
      observer?.disconnect();
    };
  }, [hasItems, updateFade]);

  // Keep the current task in view when the plan changes or the panel opens.
  // Assign scrollTop directly: scrollIntoView would also scroll the page.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const current = el.querySelector<HTMLElement>('li[aria-current="step"]');
    if (current) {
      const top = current.offsetTop;
      if (top < el.scrollTop || top > el.scrollTop + el.clientHeight - 40) {
        el.scrollTop = top - el.clientHeight / 3;
      }
    }
    updateFade();
  }, [items, open, layout, updateFade]);

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!sheet || !open || (e.target as Element).closest('button')) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    const start = expand === 'full' ? 0 : SHEET_HALF_OFFSET * paneHeight;
    drag.current = { startY: e.clientY, start, off: start };
    setDragging(true);
  };

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = drag.current;
    const el = panelRef.current;
    if (!d || !el) return;
    d.off = Math.min(Math.max(d.start + e.clientY - d.startY, 0), SHEET_HEIGHT * paneHeight);
    el.style.transform = `translateY(${d.off}px)`;
  };

  const onPointerUp = () => {
    const d = drag.current;
    if (!d) return;
    drag.current = null;
    if (d.off < (SHEET_HALF_OFFSET / 2) * paneHeight) setExpand('full');
    else if (d.off > SHEET_HALF_OFFSET * paneHeight + (0.5 * paneHeight) / 3) onClose();
    else setExpand('half');
    setDragging(false);
  };

  if (!hasItems) return null;

  const { done, total } = todoProgress(items);
  const dragHandlers = sheet
    ? {
        onPointerDown,
        onPointerMove,
        onPointerUp,
        onPointerCancel: onPointerUp,
        style: { touchAction: 'none' as const },
      }
    : {};

  let panelClass: string;
  if (layout === 'sidebar') {
    panelClass = `flex w-[280px] shrink-0 flex-col border-l border-pc-border bg-pc-surface${open ? '' : ' hidden'}`;
  } else if (layout === 'drawer') {
    panelClass = `absolute inset-y-0 right-0 z-[41] flex w-[min(320px,85%)] flex-col border-l border-pc-border-strong bg-pc-surface shadow-[var(--pc-shadow-md)] pt-[env(safe-area-inset-top)] pb-[env(safe-area-inset-bottom)] transition-transform duration-[260ms] motion-reduce:transition-none${open ? '' : ' translate-x-full'}`;
  } else {
    panelClass = `absolute inset-x-0 bottom-0 z-[41] flex flex-col rounded-t-[var(--radius-lg)] border-t border-pc-border-strong bg-pc-surface shadow-[var(--pc-shadow-md)] pb-[env(safe-area-inset-bottom)] ${
      dragging ? 'transition-none' : 'transition-transform duration-[260ms] motion-reduce:transition-none'
    }`;
  }

  const fadeClass = `${fade.top ? ` ${css.fadeTop}` : ''}${fade.bottom ? ` ${css.fadeBottom}` : ''}`;

  return (
    <>
      {overlay && (
        <div
          aria-hidden="true"
          onClick={onClose}
          className={`absolute inset-0 z-40 bg-black/45 transition-opacity motion-reduce:transition-none${
            open ? '' : ' opacity-0 pointer-events-none'
          }`}
        />
      )}
      <div
        ref={panelRef}
        role={overlay ? 'dialog' : 'complementary'}
        aria-modal={overlay ? true : undefined}
        aria-label={t('todo.progress')}
        inert={overlay && !open}
        className={panelClass}
        style={sheet ? { height: SHEET_HEIGHT * paneHeight } : undefined}
      >
        {sheet && (
          <div className="flex h-6 shrink-0 cursor-grab items-center justify-center" {...dragHandlers}>
            <span className="h-1 w-9 rounded-full bg-pc-border-strong" />
          </div>
        )}
        <div
          className={`flex shrink-0 items-center gap-2 ${overlay ? 'pl-4 pr-2 pb-1' : 'px-4 pt-3 pb-2'}${layout === 'drawer' ? ' pt-1.5' : ''}`}
          {...dragHandlers}
        >
          <span className="text-[11px] font-semibold uppercase tracking-wide text-pc-text-muted">
            {t('todo.progress')}
          </span>
          <span className="ml-auto text-[11px] font-medium tabular-nums text-pc-text-muted">
            {done}/{total}
          </span>
          {overlay && (
            <button
              ref={closeRef}
              type="button"
              onClick={onClose}
              aria-label={t('common.close')}
              className="flex h-11 w-11 shrink-0 items-center justify-center rounded-[var(--radius-md)] text-pc-text-secondary transition-colors hover:bg-[var(--pc-hover)] hover:text-pc-text focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]"
            >
              <X className="h-4 w-4" />
            </button>
          )}
        </div>
        <div
          ref={scrollRef}
          className={`relative flex-1 min-h-0 overflow-y-auto overscroll-contain px-4 pb-4 ${css.scroll}${fadeClass}`}
          // At half height the sheet's lower part is off-screen; end the
          // scroll area at the screen edge so every item and the fade show.
          style={sheet && expand === 'half' ? { marginBottom: SHEET_HALF_OFFSET * paneHeight } : undefined}
        >
          <TodoTimeline items={items} roomy={overlay} />
        </div>
      </div>
    </>
  );
}
