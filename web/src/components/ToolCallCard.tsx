import { useState } from 'react';
import type { LucideIcon } from 'lucide-react';
import {
  Terminal, FileText, FilePlus, FileEdit, Search, FolderSearch,
  Globe, ExternalLink, Download, Wifi, Database, GitBranch,
  Image, Camera, Calculator, Wrench, CheckCircle2, Loader2, Check, ListTodo,
} from 'lucide-react';
import { Card, Badge } from '@/components/ui';
import { t } from '@/lib/i18n';
import { isPendingCall, type ToolCall } from '@/lib/toolCall';
import { copyText } from '@/lib/clipboard';
import { formatMessageId, messageTooltip } from '@/lib/messageMeta.logic';
import { TODO_WRITE_TOOL, parseTodoArgs, todoLabel, todoProgress } from '@/lib/todoPlan.logic';

interface ToolCallCardProps {
  toolCall: ToolCall;
}

const TOOL_ICON_MAP: Record<string, LucideIcon> = {
  shell: Terminal,
  file_read: FileText,
  file_write: FilePlus,
  file_edit: FileEdit,
  content_search: Search,
  glob_search: FolderSearch,
  browser: Globe,
  browser_open: ExternalLink,
  text_browser: Globe,
  web_search_tool: Search,
  web_fetch: Download,
  http_request: Wifi,
  memory_store: Database,
  memory_recall: Database,
  git_operations: GitBranch,
  image_gen: Image,
  screenshot: Camera,
  calculator: Calculator,
  TodoWrite: ListTodo,
};

const INLINE_THRESHOLD = 80;
const PREVIEW_MAX_CHARS = 100;

function getIcon(name: string): LucideIcon {
  return TOOL_ICON_MAP[name] ?? Wrench;
}

function truncate(text: string, max: number): string {
  if (text.length <= max) return text;
  return text.slice(0, max) + '...';
}

export default function ToolCallCard({ toolCall }: ToolCallCardProps) {
  const Icon = getIcon(toolCall.name);
  // A call whose output is stored on the server is finished, fetched or not.
  const resolved = !isPendingCall(toolCall);
  const [idCopied, setIdCopied] = useState(false);
  const rowId = toolCall.rowId;

  const argsStr = toolCall.args != null
    ? JSON.stringify(toolCall.args, null, 2)
    : null;

  const output = toolCall.output ?? '';
  const isInline = output.length <= INLINE_THRESHOLD;
  // A TodoWrite call shows its plan as one line; its output only repeats it.
  const plan = toolCall.name === TODO_WRITE_TOOL ? parseTodoArgs(toolCall.args) : null;
  const progress = plan && todoProgress(plan);

  return (
    <Card
      padded={false}
      className="bg-pc-elevated p-3 text-xs"
      title={messageTooltip({
        id: rowId,
        resultId: toolCall.resultRowId,
        created: toolCall.createdAt ? new Date(toolCall.createdAt) : undefined,
      })}
    >
      <div className="flex items-center gap-2">
        <Icon className="h-4 w-4 flex-shrink-0 text-pc-accent" />
        <span className="font-mono text-pc-text truncate">{toolCall.name}</span>
        {rowId !== undefined && (
          <button
            type="button"
            onClick={() => {
              void copyText(formatMessageId(rowId)).then((ok) => {
                if (!ok) return;
                setIdCopied(true);
                setTimeout(() => setIdCopied(false), 2000);
              });
            }}
            aria-label={t('agent.copy_message_id')}
            className="flex-shrink-0 select-none font-mono text-[10px] leading-none tabular-nums text-pc-text-muted hover:text-pc-text"
          >
            {idCopied ? <Check className="h-3 w-3 text-status-success" /> : formatMessageId(rowId)}
          </button>
        )}
        <span className="ml-auto flex-shrink-0">
          {resolved ? (
            <Badge tone="ok">
              <CheckCircle2 className="h-3 w-3" />
              {t('tool_call.done')}
            </Badge>
          ) : (
            <Badge tone="neutral">
              <Loader2 className="h-3 w-3 animate-spin" />
              {t('tool_call.running')}
            </Badge>
          )}
        </span>
      </div>

      {progress && (
        <div className="mt-1.5 flex min-w-0 items-center gap-1.5 text-pc-text-secondary">
          {progress.total === 0 ? (
            t('todo.cleared')
          ) : (
            <>
              <span className="tabular-nums">{progress.done}/{progress.total}</span>
              {progress.current && (
                <span className="truncate text-pc-text">· {todoLabel(progress.current)}</span>
              )}
            </>
          )}
        </div>
      )}

      {argsStr && (
        <details className="mt-2 group">
          <summary className="cursor-pointer select-none text-pc-text-muted hover:text-pc-text-secondary">
            {t('tool_call.args')}
          </summary>
          <pre className="mt-1.5 overflow-auto rounded-[var(--radius-sm)] bg-pc-code p-2 font-mono text-[11px] leading-relaxed text-pc-text-secondary">
            {argsStr}
          </pre>
        </details>
      )}

      {progress ? null : toolCall.output === undefined && toolCall.storedOutput ? (
        <div className="mt-2 text-[11px] text-pc-text-muted">
          {toolCall.storedOutput.failed
            ? t('tool_call.output_unavailable')
            : t('tool_call.output_loading')}
        </div>
      ) : resolved && (
        isInline ? (
          output && (
            <div className="mt-2 overflow-auto rounded-[var(--radius-sm)] bg-pc-code p-2 font-mono text-[11px] leading-relaxed text-pc-text-secondary">
              {output}
            </div>
          )
        ) : (
          <details className="mt-2">
            <summary className="cursor-pointer select-none truncate text-pc-text-muted hover:text-pc-text-secondary">
              {truncate(output, PREVIEW_MAX_CHARS)}
            </summary>
            <pre className="mt-1.5 overflow-auto rounded-[var(--radius-sm)] bg-pc-code p-2 font-mono text-[11px] leading-relaxed text-pc-text-secondary">
              {output}
            </pre>
          </details>
        )
      )}
    </Card>
  );
}
