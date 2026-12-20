import { useLayoutEffect, useRef } from 'react';

/** Distance from the bottom, in pixels, within which the box still counts
 *  as following the newest line. */
const FOLLOW_SLACK_PX = 8;

/** The thinking text of an answer that is still arriving: a few lines high
 *  and pinned to its newest line, as the tool-call preview is. Scrolling up
 *  stops the following until the reader returns to the bottom. The text is
 *  model output, so it renders as plain text, never as markup. */
export default function LiveThinkingTail({ text }: { text: string }) {
  const bodyRef = useRef<HTMLPreElement>(null);
  const following = useRef(true);

  useLayoutEffect(() => {
    const el = bodyRef.current;
    if (el && following.current) el.scrollTop = el.scrollHeight;
  }, [text]);

  return (
    <pre
      ref={bodyRef}
      onScroll={(event) => {
        const el = event.currentTarget;
        following.current = el.scrollHeight - el.scrollTop - el.clientHeight <= FOLLOW_SLACK_PX;
      }}
      className="text-xs mt-1 whitespace-pre-wrap break-words leading-snug overflow-auto max-h-24 p-1.5 rounded-[var(--radius-sm)] text-pc-text-muted bg-pc-code"
    >
      {text}
    </pre>
  );
}
