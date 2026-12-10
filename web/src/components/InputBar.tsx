import { Loader2, Plus, Send, Square } from 'lucide-react';
import {
  type ChangeEvent,
  type CompositionEvent,
  type KeyboardEvent,
  type RefObject,
  useEffect,
  useRef,
} from 'react';
import ContextRing from '@/components/ContextRing';
import EffortPicker from '@/components/EffortPicker';
import SessionStatsRow from '@/components/SessionStatsRow';
import { t } from '@/lib/i18n';
import { chatInputFocusOwner, nextChatInputRefocus } from '@/pages/chatInputRefocus.logic';
import type { EffortLevel } from '@/lib/effort.logic';
import type { LiveStats } from '@/lib/sessionStats.logic';
import type { ContextInputSource } from '@/contexts/contextMeter.logic';
import css from './InputBar.module.css';

interface InputBarProps {
  connected: boolean;
  /** The composer may send: the socket is open, or the first message will open it. */
  canSend: boolean;
  /** Image attachments are offered (operator accounts only). */
  canAttach: boolean;
  /** No socket yet; the first message starts the conversation. */
  startsConversationOnSend: boolean;
  hydrated: boolean;
  typing: boolean;
  uploading: boolean;
  input: string;
  inputRef: RefObject<HTMLTextAreaElement | null>;
  fileInputRef: RefObject<HTMLInputElement | null>;
  contextInputTokens: number | null;
  /** The effective context window: the meter denominator. */
  contextEffectiveWindow: number | null;
  /** The trim budget: where proactive trimming engages, and what it retains to. */
  contextTrimBudgetTokens: number | null;
  /** Provenance of the meter's numerator: provider / estimate / calibrated. */
  contextInputSource: ContextInputSource;
  liveStats: LiveStats;
  /** Reasoning levels the current model supports; empty hides the picker. */
  effortLevels: EffortLevel[];
  effort: EffortLevel;
  onEffortChange: (level: EffortLevel) => void;
  onInputChange: (e: ChangeEvent<HTMLTextAreaElement>) => void;
  onKeyDown: (e: KeyboardEvent<HTMLTextAreaElement>) => void;
  onCompositionStart: (e: CompositionEvent<HTMLTextAreaElement>) => void;
  onCompositionEnd: (e: CompositionEvent<HTMLTextAreaElement>) => void;
  onSend: () => void;
  onAbort: () => void;
  onUpload: (files: Iterable<File>) => Promise<void>;
}

/**
 * Composer card: textarea + toolbar (`+`, status/stats, context ring, send).
 * Visual style mirrors deepseek-harness InputBar; behaviour stays in the parent.
 */
export function InputBar(props: InputBarProps) {
  const {
    connected,
    canSend,
    canAttach,
    startsConversationOnSend,
    hydrated,
    typing,
    uploading,
    input,
    inputRef,
    fileInputRef,
    contextInputTokens,
    contextEffectiveWindow,
    contextTrimBudgetTokens,
    contextInputSource,
    liveStats,
    effortLevels,
    effort,
    onEffortChange,
    onInputChange,
    onKeyDown,
    onCompositionStart,
    onCompositionEnd,
    onSend,
    onAbort,
    onUpload,
  } = props;

  const placeholder = !canSend
    ? t('agent.connecting')
    : !hydrated
      ? t('agent.session_loading')
      : typing
        ? t('agent.running')
        : t('agent.type_message');

  const sendDisabled = !canSend || !hydrated || !input.trim();

  // The message box is disabled for the whole turn, which drops the focus
  // onSend gave it. Give it back when the turn ends, unless this pane is
  // hidden or the user focused something else meanwhile.
  const refocusArmedRef = useRef(false);
  const composerActionRef = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const el = inputRef.current;
    const action = nextChatInputRefocus({
      armed: refocusArmedRef.current,
      typing,
      // Same readiness as the textarea's `disabled` prop, minus `typing`.
      inputEnabled: canSend && hydrated,
      inputVisible: el !== null && el.getClientRects().length > 0,
      focusOwner: chatInputFocusOwner(
        document.activeElement,
        document.body,
        el,
        composerActionRef.current?.querySelector('button') ?? null,
      ),
    });
    if (action === 'arm') refocusArmedRef.current = true;
    if (action === 'focus' || action === 'skip') refocusArmedRef.current = false;
    if (action === 'focus') el?.focus();
  }, [typing, canSend, hydrated, inputRef]);

  const statusTitle = typing
    ? t('agent.running')
    : connected
      ? t('agent.connected_status')
      : startsConversationOnSend
        ? t('agent.ready_status')
        : t('agent.disconnected_status');

  return (
    <div className={css.root}>
      <div className={css.card}>
        {canAttach && (
          <input
            ref={fileInputRef}
            type="file"
            accept="image/*"
            multiple
            className="hidden"
            onChange={(e) => {
              if (e.target.files) {
                void onUpload(e.target.files);
              }
              e.target.value = '';
            }}
          />
        )}
        <div className={css.scroll}>
          <textarea
            ref={inputRef}
            rows={1}
            value={input}
            onChange={onInputChange}
            onKeyDown={onKeyDown}
            onCompositionStart={onCompositionStart}
            onCompositionEnd={onCompositionEnd}
            placeholder={placeholder}
            disabled={!canSend || typing || !hydrated}
            className={css.input}
            style={{ minHeight: '40px', maxHeight: '200px' }}
          />
        </div>
        <div className={css.row}>
          <div className={css.tools}>
            {canAttach && (
              <button
                type="button"
                onClick={() => fileInputRef.current?.click()}
                disabled={uploading}
                className={css.attach}
                aria-label={t('agent.attach_image')}
                title={t('agent.attach_image')}
              >
                {uploading
                  ? <Loader2 className="animate-spin" strokeWidth={2} />
                  : <Plus strokeWidth={2} />}
              </button>
            )}
          </div>
          <div className={css.mid}>
            <span
              className={`status-dot shrink-0 ${css.statusDot}`}
              title={statusTitle}
              style={typing
                ? { background: 'var(--pc-accent)', boxShadow: '0 0 6px var(--pc-accent)' }
                : connected
                  ? { background: 'var(--color-status-success)', boxShadow: '0 0 6px var(--color-status-success)' }
                  : startsConversationOnSend
                    ? { background: 'var(--pc-text-faint)' }
                    : { background: 'var(--color-status-error)', boxShadow: '0 0 6px var(--color-status-error)' }
              }
            />
            <SessionStatsRow stats={liveStats} compact />
          </div>
          <div className={css.trailing}>
            <EffortPicker levels={effortLevels} value={effort} onChange={onEffortChange} />
            <ContextRing
              used={contextInputTokens}
              max={contextEffectiveWindow}
              trimBudget={contextTrimBudgetTokens}
              source={contextInputSource}
            />
            {/* Stop and Send render as one <button> slot; the refocus effect
                reads it here so pressing Stop still returns focus to the box. */}
            <span ref={composerActionRef} className="contents">
            {typing ? (
              <button
                type="button"
                onClick={onAbort}
                className={css.stop}
                aria-label={t('agent.stop')}
                title={t('agent.stop')}
              >
                <Square fill="currentColor" strokeWidth={2} />
              </button>
            ) : (
              <button
                type="button"
                onClick={onSend}
                disabled={sendDisabled}
                className={css.send}
                aria-label={t('agent.send')}
              >
                <Send strokeWidth={2} />
              </button>
            )}
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}

export default InputBar;
