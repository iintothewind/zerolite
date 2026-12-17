import { createContext, useContext, useEffect, useRef, useState } from 'react';
import { ChevronDown, X, Columns2, Square, Bot, Loader2 } from 'lucide-react';
import { t } from '@/lib/i18n';
import { getAvailableAgents, getMapKeys } from '@/lib/api';
import { useNavAccess } from '@/hooks/useNavAccess';

/** Per-pane indicator state surfaced in the chat switcher. */
export interface TabIndicator {
  /** Agent is mid-turn (streaming) — accent pulse dot. */
  streaming: boolean;
  /** New messages arrived while the tab was not visible — accent unread dot. */
  unread: boolean;
}

export type WorkspaceLayout = 'tabs' | 'split';

/** One tab as the bar renders it: identity, agent, and display label. */
export interface ChatTabView {
  /** Stable pane identity. An agent open twice yields two keys, one alias. */
  key: string;
  alias: string;
  /** Alias, numbered when the same agent is open more than once. */
  label: string;
}

/** What the workspace hands every pane: the open chats and how to change them. */
export interface ChatWorkspaceControls {
  /** Open panes, in tab order. */
  tabs: ChatTabView[];
  /** Currently active pane key. */
  activeKey: string;
  /** Per-pane streaming / unread indicators, keyed by tab key. */
  indicators: Record<string, TabIndicator>;
  layout: WorkspaceLayout;
  /** True while fewer than two chats are open, so split has nothing to show. */
  splitDisabled: boolean;
  onSelect: (key: string) => void;
  onClose: (key: string) => void;
  onOpen: (alias: string) => void;
  onToggleLayout: () => void;
}

/** Set by ChatWorkspace; absent when a chat is rendered on its own. */
export const ChatWorkspaceContext = createContext<ChatWorkspaceControls | null>(null);
/** The key of the pane a chat header belongs to. */
export const ChatPaneKeyContext = createContext<string>('');

/**
 * The agent name at the left of a chat's header, as a drawer.
 *
 * With a single chat open it is just the robot icon and the name. Once a
 * second chat exists it becomes a dropdown holding what used to be the tab
 * bar: the open chats (switch, close), a picker to open another agent, and the
 * tabs / split layout toggle. That bar cost a full row of height on every
 * chat.
 *
 * Chats are identified by pane key rather than alias, so one agent can be open
 * several times over different conversations; the picker therefore offers
 * every configured agent, including ones already open.
 */
export function ChatSwitcher({ alias }: { alias: string }) {
  const ctx = useContext(ChatWorkspaceContext);
  const paneKey = useContext(ChatPaneKeyContext);
  const [open, setOpen] = useState(false);
  const [allAgents, setAllAgents] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const operator = useNavAccess().operatorPages;

  // Close on outside click or Escape.
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [open]);

  const plainName = (
    <>
      <Bot className="h-4 w-4 shrink-0 text-pc-accent" />
      <span className="min-w-0 max-w-[5.5rem] sm:max-w-[12rem] truncate text-sm font-medium text-pc-text" title={alias}>
        {alias}
      </span>
    </>
  );
  if (!ctx || ctx.tabs.length <= 1) {
    return <div className="flex min-w-0 items-center gap-1.5 sm:gap-2">{plainName}</div>;
  }

  const { tabs, activeKey, indicators, layout, splitDisabled, onSelect, onClose, onOpen, onToggleLayout } = ctx;
  const self = tabs.find((tab) => tab.key === paneKey);
  const label = self?.label ?? alias;
  // Something elsewhere wants attention: a dot on the trigger, since the
  // other chats are no longer visible as tabs.
  const othersBusy = tabs.some((tab) => tab.key !== paneKey && (indicators[tab.key]?.streaming || indicators[tab.key]?.unread));

  // Enumerate configured agents when the drawer opens. Aliases come straight
  // from the config map key `agents` — the same source the Dashboard and
  // agents list use — so the picker never drifts from real configuration. A
  // signed-in account without the operator dashboard gets only the enabled
  // agents it may chat with.
  function toggle() {
    const next = !open;
    setOpen(next);
    if (!next) return;
    setLoading(true);
    setError(false);
    const aliases = operator
      ? getMapKeys('agents').then((r) => r.keys)
      : getAvailableAgents().then((agents) => agents.filter((a) => a.enabled).map((a) => a.alias));
    aliases
      .then(setAllAgents)
      .catch(() => setError(true))
      .finally(() => setLoading(false));
  }

  const openCounts = new Map<string, number>();
  for (const tb of tabs) openCounts.set(tb.alias, (openCounts.get(tb.alias) ?? 0) + 1);
  const splitLabel = layout === 'split' ? t('workspace.layout_tabs') : t('workspace.layout_split');

  return (
    <div ref={rootRef} className="relative flex min-w-0 items-center">
      <button
        type="button"
        data-chat-switcher=""
        onClick={toggle}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t('workspace.switch_chat')}
        title={t('workspace.switch_chat')}
        className="relative inline-flex min-w-0 items-center gap-1.5 sm:gap-2 h-7 -ml-1.5 pl-1.5 pr-1 rounded-[var(--radius-md)] transition-colors hover:bg-[var(--pc-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--pc-focus)]"
      >
        <StatusDot
          streaming={indicators[paneKey]?.streaming}
          unread={false}
          active={paneKey === activeKey}
        />
        <Bot className="h-4 w-4 shrink-0 text-pc-accent" />
        <span className="min-w-0 max-w-[5.5rem] sm:max-w-[12rem] truncate text-sm font-medium text-pc-text">
          {label}
        </span>
        <ChevronDown
          className="h-3.5 w-3.5 shrink-0 text-pc-text-muted"
          style={{ transform: open ? 'rotate(180deg)' : undefined, transition: 'transform 0.15s' }}
        />
        {othersBusy && !open && (
          <span aria-hidden className="absolute -top-0.5 -right-0.5 h-2 w-2 rounded-full bg-pc-accent" />
        )}
      </button>

      {open && (
        <div className="absolute left-0 top-full mt-1.5 z-50 w-64 max-w-[80vw] max-h-[70vh] overflow-y-auto rounded-[var(--radius-md)] border border-pc-border bg-pc-elevated py-1 shadow-[var(--pc-shadow-md)]">
          <div
            role="tablist"
            aria-label={t('workspace.tablist_label')}
            aria-orientation="vertical"
          >
            {tabs.map((tab) => {
              const active = tab.key === activeKey;
              const ind = indicators[tab.key];
              return (
                <div
                  key={tab.key}
                  className={[
                    'group flex items-center gap-1 pr-1.5 text-xs transition-colors',
                    active ? 'bg-pc-accent/10 text-pc-accent' : 'text-pc-text hover:bg-[var(--pc-hover)]',
                  ].join(' ')}
                >
                  <button
                    type="button"
                    role="tab"
                    id={`chat-tab-${tab.key}`}
                    aria-selected={active}
                    aria-controls={`chat-panel-${tab.key}`}
                    onClick={() => { onSelect(tab.key); setOpen(false); }}
                    className="flex min-w-0 flex-1 items-center gap-2 pl-3 py-2 text-left focus-visible:outline-none focus-visible:bg-[var(--pc-hover)]"
                  >
                    <StatusDot streaming={ind?.streaming} unread={ind?.unread} active={active} />
                    <Bot className="h-3.5 w-3.5 shrink-0" aria-hidden />
                    <span className="truncate">{tab.label}</span>
                  </button>
                  <button
                    type="button"
                    aria-label={t('workspace.close_chat')}
                    title={t('workspace.close_chat')}
                    onClick={() => onClose(tab.key)}
                    className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[var(--radius-sm)] text-pc-text-muted transition-colors hover:bg-status-error/15 hover:text-status-error"
                  >
                    <X className="h-3 w-3" />
                  </button>
                </div>
              );
            })}
          </div>

          <div className="my-1 border-t border-pc-border" role="presentation" />
          <div className="px-3 pt-1 pb-0.5 text-[10px] font-semibold uppercase tracking-wider text-pc-text-faint">
            {t('workspace.open_chat')}
          </div>
          <div role="menu" aria-label={t('workspace.open_chat')}>
            {loading && (
              <div className="flex items-center gap-2 px-3 py-2 text-xs text-pc-text-muted">
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
                {t('common.loading')}
              </div>
            )}
            {!loading && error && (
              <div className="px-3 py-2 text-xs text-status-error">{t('workspace.picker_error')}</div>
            )}
            {!loading && !error && allAgents.length === 0 && (
              <div className="px-3 py-2 text-xs text-pc-text-muted">{t('workspace.no_agents')}</div>
            )}
            {!loading && !error && allAgents.map((name) => (
              <button
                key={name}
                type="button"
                role="menuitem"
                onClick={() => { onOpen(name); setOpen(false); }}
                className="flex w-full items-center gap-2 px-3 py-2 text-left text-xs text-pc-text transition-colors hover:bg-[var(--pc-hover)] focus-visible:outline-none focus-visible:bg-[var(--pc-hover)]"
              >
                <Bot className="h-3.5 w-3.5 text-pc-accent shrink-0" aria-hidden />
                <span className="truncate">{name}</span>
                {/* Say what picking this will do, so choosing an agent that
                    is already open does not look like a no-op. */}
                {(openCounts.get(name) ?? 0) > 0 && (
                  <span className="ml-auto shrink-0 text-[11px] text-pc-text-muted">
                    {t('workspace.open_another')}
                  </span>
                )}
              </button>
            ))}
          </div>

          <div className="my-1 border-t border-pc-border" role="presentation" />
          <button
            type="button"
            onClick={() => { onToggleLayout(); setOpen(false); }}
            disabled={splitDisabled}
            aria-pressed={layout === 'split'}
            aria-label={splitLabel}
            className="flex w-full items-center gap-2 px-3 py-2 text-left text-xs text-pc-text transition-colors hover:bg-[var(--pc-hover)] disabled:opacity-40 disabled:pointer-events-none"
          >
            {layout === 'split' ? <Square className="h-3.5 w-3.5" /> : <Columns2 className="h-3.5 w-3.5" />}
            {splitLabel}
          </button>
        </div>
      )}
    </div>
  );
}

/**
 * Tab status dot:
 * - streaming → pulsing accent dot (agent is mid-turn)
 * - unread (and not streaming) → solid accent dot
 * - otherwise → a faint idle dot so tab metrics stay aligned
 */
function StatusDot({ streaming, unread, active }: { streaming?: boolean; unread?: boolean; active: boolean }) {
  if (streaming) {
    return (
      <span className="relative inline-flex h-2 w-2 shrink-0" aria-hidden>
        <span className="absolute inline-flex h-full w-full rounded-full bg-pc-accent opacity-60 animate-ping" />
        <span className="relative inline-flex h-2 w-2 rounded-full bg-pc-accent" />
      </span>
    );
  }
  if (unread) {
    return <span className="inline-flex h-2 w-2 shrink-0 rounded-full bg-pc-accent" aria-hidden />;
  }
  return (
    <span
      className={['inline-flex h-2 w-2 shrink-0 rounded-full', active ? 'bg-pc-accent/40' : 'bg-pc-text-faint/40'].join(' ')}
      aria-hidden
    />
  );
}

export default ChatSwitcher;
