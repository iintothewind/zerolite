/**
 * Drop HTML comments from chat markdown.
 *
 * Raw HTML is not parsed in chat (`remarkNoHtml`), so `<!-- note -->` would be
 * shown as literal text. A comment is never meant to be seen, so it is removed
 * before parsing, also when it spans lines. Comments inside fenced code and
 * code spans (`` `<!-- x -->` ``) are kept as written. An unclosed `<!--` is
 * left alone so nothing after it disappears.
 */
const FENCE = /^ {0,3}(`{3,}|~{3,})/;

export function stripHtmlComments(markdown: string): string {
  if (!markdown.includes('<!--')) return markdown;
  const lines = markdown.split('\n');
  const out: string[] = [];
  let fence: string | null = null;
  // A comment opened on an earlier line: the text before it, and the original
  // lines, so an unclosed one can be put back unchanged.
  let pending: { before: string; lines: string[] } | null = null;

  for (const line of lines) {
    if (pending) {
      const end = line.indexOf('-->');
      if (end < 0) {
        pending.lines.push(line);
        continue;
      }
      if (pending.before.trim() !== '') out.push(pending.before);
      pending = null;
      const rest = stripLine(line.slice(end + 3)).text;
      if (rest.trim() !== '') out.push(rest);
      continue;
    }
    if (fence) {
      out.push(line);
      if (line.trim().startsWith(fence) && line.trim().slice(fence.length).trim() === '') fence = null;
      continue;
    }
    const m = FENCE.exec(line);
    if (m) {
      fence = m[1] ?? '```';
      out.push(line);
      continue;
    }
    const { text, open } = stripLine(line);
    if (open !== null) {
      pending = { before: text, lines: [line] };
      continue;
    }
    // A line that held only a comment goes away entirely.
    if (text.trim() === '' && line.trim() !== '') continue;
    out.push(text);
  }
  if (pending) out.push(...pending.lines);
  return out.join('\n');
}

/** Remove the comments of one line; `open` is set when one does not close. */
function stripLine(s: string): { text: string; open: string | null } {
  let text = '';
  let i = 0;
  while (i < s.length) {
    const ch = s[i];
    if (ch === '`') {
      let n = 1;
      while (s[i + n] === '`') n++;
      const close = s.indexOf('`'.repeat(n), i + n);
      const end = close >= 0 ? close + n : i + n;
      text += s.slice(i, end);
      i = end;
      continue;
    }
    if (s.startsWith('<!--', i)) {
      const end = s.indexOf('-->', i + 4);
      if (end < 0) return { text, open: s.slice(i) };
      i = end + 3;
      continue;
    }
    text += ch;
    i += 1;
  }
  return { text, open: null };
}
