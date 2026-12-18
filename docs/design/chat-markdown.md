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
  default navigation. react-markdown's URL filter empties `javascript:`,
  `data:` and other unsafe schemes; such a link renders as plain text
  (`chat-link-blocked`), because `<a href="">` would still open the chat page.
- **R4: Highlighting is `rehype-highlight` with lowlight `common` plus scala,
  dockerfile, nginx, powershell and properties** (`lib/chatHighlight.ts`),
  `detect: false`. Colors are `--hl-*` variables with a dark and a light set,
  chosen by `data-scheme` on `<html>` (`ThemeContext.applyAll`); no fixed
  highlight.js theme, because the dashboard has light color themes.
- **R5: Math is `remark-math` + `rehype-katex`** with `throwOnError: false`,
  `trust: false` (no `\href`, `\url`, `\html*`) and `maxSize: 20` em, so a
  `\rule` cannot blow up the bubble.
  `vite.config.ts` strips the woff and ttf sources from KaTeX's stylesheet, so
  only woff2 is emitted (about 1.1 MB less in the embedded dashboard).
- **R6: Mermaid is lazy, strict and themed.** `MermaidBlock` imports `mermaid`
  on first use, `securityLevel: 'strict'`, `theme: 'base'` with the `ocean`
  (light) and `midnight` (dark) palettes copied from the rasp-config
  `mermaid_ink` skill (`lib/mermaidTheme.ts`; keep in step). The `secure` list
  adds the theme keys (`theme`, `themeVariables`, `themeCSS`, `fontFamily`,
  `altFontFamily`, `darkMode`) to mermaid's defaults, so a diagram's own
  `%%{init}%%` or frontmatter cannot inject CSS that loads external URLs.
  A diagram is drawn only once it comes near the viewport
  (`IntersectionObserver`, 600 px margin), so opening a long chat does not lay
  out every diagram. The live answer is plain text until it is committed; only
  tool-step text changes under a diagram, so text is parsed 350 ms after it
  stops changing and a parse error is shown after 1.5 s of no change. Until it
  parses, and when it does not, the fence stays a code block.
- **R7: A render error reaches the user, not the agent.** Sending it back to
  the agent needs a gateway uplink and touches every chat message; it was left
  out on purpose.
- **R8: A single `$` must look like math to be math.** `remark-math` pairs any
  two single dollars, so "costs $5 and $10" and "$HOME and $PATH" became
  formulas. `lib/mathDollars.ts` escapes, before parsing, every single `$` that
  fails a stricter Pandoc rule: a non-space after the opener, and a closer that
  is the next `$` on the same line with a non-space before it and no digit,
  ASCII letter, `_` or `{` after it. The extra characters cover text with no
  space before the next variable ("$HOME、$PATH", "**$HOME** and **$PATH**");
  math next to Chinese text ("其中$x$是变量") still renders. Fenced and
  indented code, code spans, autolinks and `$$` are untouched.
- **R9: HTML comments are dropped before parsing** (`lib/htmlComments.ts`),
  also across lines; with R2 they would otherwise show as text. Comments in
  code stay; an unclosed `<!--` is left as written.
