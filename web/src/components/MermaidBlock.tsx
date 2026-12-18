import { useEffect, useId, useRef, useState } from 'react';
import { useTheme } from '@/hooks/useTheme';
import { t } from '@/lib/i18n';
import { mermaidInitConfig } from '@/lib/mermaidTheme';

type MermaidApi = typeof import('mermaid').default;

// One lazy chunk, loaded the first time a diagram appears.
let mermaidPromise: Promise<MermaidApi> | null = null;
function loadMermaid(): Promise<MermaidApi> {
  mermaidPromise ??= import('mermaid').then((m) => m.default);
  return mermaidPromise;
}

// Tool-step text updates while a turn runs (the live answer itself is plain
// text until it is committed). Wait for the text to settle before parsing so
// a diagram is drawn once, not on every update.
const SETTLE_MS = 350;
// A parse error is shown only when the text has stopped changing this long:
// a half-written diagram is always an error.
const ERROR_MS = 1500;
// Start drawing a little before the diagram scrolls into view, so a long chat
// with many diagrams does not lay them all out on open.
const NEAR_VIEWPORT = '600px 0px';

/** True once the element has come near the viewport; stays true after that. */
function useNearViewport(ref: React.RefObject<HTMLElement | null>): boolean {
  const [near, setNear] = useState(false);
  useEffect(() => {
    if (near) return;
    const el = ref.current;
    if (!el || typeof IntersectionObserver === 'undefined') {
      setNear(true);
      return;
    }
    const io = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setNear(true);
          io.disconnect();
        }
      },
      { rootMargin: NEAR_VIEWPORT },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [near, ref]);
  return near;
}

function CodeFallback({ source, error }: { source: string; error?: string | null }) {
  return (
    <>
      {error ? (
        <div className="chat-mermaid-error" role="alert">
          {t('chat.mermaid_error')}: {error}
        </div>
      ) : null}
      <pre>
        <code className="language-mermaid">{source}</code>
      </pre>
    </>
  );
}

/** First line of mermaid's message, which names the line and the unexpected token. */
function firstLines(message: string): string {
  return message.trim().split('\n').slice(0, 4).join('\n');
}

/**
 * A ```mermaid fence. Draws the diagram when the source parses; until then
 * (streaming) and whenever it does not parse, the fence stays a plain code
 * block, so a bad diagram never breaks the message. The result is mermaid's
 * own `securityLevel: 'strict'` SVG.
 */
export default function MermaidBlock({ source }: { source: string }) {
  const { resolvedTheme } = useTheme();
  const scheme = resolvedTheme === 'light' ? 'light' : 'dark';
  const id = `mmd-${useId().replace(/[^a-zA-Z0-9]/g, '')}`;
  const [svg, setSvg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showSource, setShowSource] = useState(false);
  const boxRef = useRef<HTMLDivElement>(null);
  const near = useNearViewport(boxRef);

  useEffect(() => {
    if (!near) return;
    let cancelled = false;
    let errorTimer: number | undefined;
    const fail = (message: string) => {
      if (cancelled) return;
      setSvg(null);
      errorTimer = window.setTimeout(() => {
        if (!cancelled) setError(firstLines(message));
      }, ERROR_MS - SETTLE_MS);
    };
    const timer = window.setTimeout(() => {
      void (async () => {
        try {
          const mermaid = await loadMermaid();
          mermaid.initialize(mermaidInitConfig(scheme));
          // `suppressErrors: false` throws mermaid's own message, which names
          // the line and the token it did not expect; `parse` also keeps
          // mermaid from leaving an error node in the page.
          await mermaid.parse(source);
          const out = await mermaid.render(id, source);
          if (cancelled) return;
          setError(null);
          setSvg(out.svg);
        } catch (e) {
          fail(e instanceof Error ? e.message : String(e));
        }
      })();
    }, SETTLE_MS);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      window.clearTimeout(errorTimer);
    };
  }, [near, source, scheme, id]);

  return (
    <div className="chat-mermaid" ref={boxRef}>
      {svg === null ? (
        <CodeFallback source={source} error={error} />
      ) : (
        <>
          <button type="button" className="chat-mermaid-toggle" onClick={() => setShowSource((v) => !v)}>
            {showSource ? t('chat.mermaid_show_diagram') : t('chat.mermaid_show_source')}
          </button>
          {showSource ? (
            <CodeFallback source={source} />
          ) : (
            <div className="chat-mermaid-svg" dangerouslySetInnerHTML={{ __html: svg }} />
          )}
        </>
      )}
    </div>
  );
}
