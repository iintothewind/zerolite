# Chat markdown rendering

> **Status: specification.** How the dashboard renders markdown in the chat
> stream, and why. For the merge rule, see `docs/merge_update_rules.md`.
> Decisions here are precedent: cite them as `chat-markdown RN` in merge reports.

## Decision record

- **R1: One renderer for every chat surface.** `web/src/components/ChatMarkdown.tsx`
  is used by the answer bubble (`AgentChat.tsx`) and the tool-call steps
  (`ToolCallGroup.tsx`). Steps used to pass only `img`, so links there replaced
  the chat page. Do not bring back a per-surface `ReactMarkdown`.
- **R2: Raw HTML is never parsed.** `remarkNoHtml` disables micromark's
  `htmlFlow` and `htmlText`. A line-leading `<pre>`, `<script>`, `<style>` or
  `<textarea>` with no closing tag otherwise starts an HTML block that runs to
  the end of the message, and everything after it stops rendering as markdown.
  Autolinks (`<https://x>`) are a separate construct and keep working.
- **R3: Links open in a new tab** (`noopener noreferrer`); `#` anchors keep
  default navigation.
- **R4: Highlighting is `rehype-highlight` with lowlight `common` plus scala,
  dockerfile, nginx, powershell and properties** (`lib/chatHighlight.ts`),
  `detect: false`. Colors are `--hl-*` variables with a dark and a light set,
  chosen by `data-scheme` on `<html>` (`ThemeContext.applyAll`); no fixed
  highlight.js theme, because the dashboard has light color themes.
- **R5: Math is `remark-math` + `rehype-katex`** with `throwOnError: false`.
  `vite.config.ts` strips the woff and ttf sources from KaTeX's stylesheet, so
  only woff2 is emitted (about 1.1 MB less in the embedded dashboard).
- **R6: Mermaid is lazy, strict and themed.** `MermaidBlock` imports `mermaid`
  on first use, `securityLevel: 'strict'`, `theme: 'base'` with the `ocean`
  (light) and `midnight` (dark) palettes copied from the rasp-config
  `mermaid_ink` skill (`lib/mermaidTheme.ts`; keep in step). Text is parsed
  350 ms after it stops changing; until it parses, and when it does not, the
  fence stays a code block. A parse error is shown above it only after 1.5 s of
  no change, because a streaming diagram is invalid at every token.
- **R7: A render error reaches the user, not the agent.** Sending it back to
  the agent needs a gateway uplink and touches every chat message; it was left
  out on purpose.
