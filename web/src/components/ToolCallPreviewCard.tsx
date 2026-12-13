import { useLayoutEffect, useMemo, useRef } from 'react';
import { Loader2, PenLine } from 'lucide-react';
import { Card, Badge } from '@/components/ui';
import { t } from '@/lib/i18n';
import {
  formatReceived,
  previewView,
  type ToolCallPreview,
} from '@/lib/toolCallPreview.logic';

interface ToolCallPreviewCardProps {
  preview: ToolCallPreview;
  compact?: boolean;
}

/** A tool call whose arguments are still arriving: the field being written,
 *  tail only, pinned to its newest line, with the size received so far. The
 *  text is model output, so it renders as plain text, never as markup. */
export default function ToolCallPreviewCard({ preview, compact }: ToolCallPreviewCardProps) {
  const view = useMemo(() => previewView(preview.raw), [preview.raw]);
  const bodyRef = useRef<HTMLPreElement>(null);

  // Follow the newest line, as a terminal would.
  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [view.tail]);

  return (
    <Card padded={false} className={`bg-pc-elevated text-xs ${compact ? 'p-2' : 'p-3'}`}>
      <div className="flex min-w-0 items-center gap-2">
        <PenLine className="h-4 w-4 flex-shrink-0 text-pc-accent" />
        <span className="font-mono text-pc-text">{preview.name}</span>
        {view.subject && (
          <span className="min-w-0 truncate font-mono text-pc-text-secondary" title={view.subject}>
            {view.subject}
          </span>
        )}
        <span className="ml-auto flex flex-shrink-0 items-center gap-2">
          <span className="tabular-nums text-pc-text-muted">
            {t('tool_preview.received')
              .replace('{size}', formatReceived(view.receivedChars))
              .replace('{lines}', String(view.lines))}
          </span>
          <Badge tone="neutral">
            <Loader2 className="h-3 w-3 animate-spin" />
            {preview.settled ? t('tool_preview.waiting') : t('tool_preview.writing')}
          </Badge>
        </span>
      </div>
      {view.tail && (
        <pre
          ref={bodyRef}
          className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap break-words rounded-[var(--radius-sm)] bg-pc-code p-2 font-mono text-[11px] leading-relaxed text-pc-text-secondary"
        >
          {view.clipped ? '…\n' : ''}
          {view.tail}
        </pre>
      )}
    </Card>
  );
}
