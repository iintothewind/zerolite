/**
 * Keep prices and shell variables out of inline math.
 *
 * `remark-math` pairs any two single `$` in a paragraph, so "costs $5 and
 * $10" or "set $HOME and $PATH" turned the text between them into a KaTeX
 * formula. Before parsing, every single `$` that cannot open inline math under
 * Pandoc's rule is escaped (`\$`, a literal dollar):
 *
 * - the opening `$` is followed by a non-space character;
 * - the closing `$` is the next unescaped `$` on the same line, has a
 *   non-space character before it and no digit, ASCII letter, `_` or `{`
 *   right after it (stricter than Pandoc, for text without spaces).
 *
 * `$x$`, `$a^2+b^2=c^2$` and `$$…$$` are untouched. Fenced and indented code,
 * inline code spans and autolinks are left as written, so a backslash never
 * shows up in code. Inline math spanning lines is not recognised (rare in
 * model output); such a `$` stays literal.
 */

const FENCE = /^ {0,3}(`{3,}|~{3,})/;
const LIST_ITEM = /^ {0,3}(?:[-*+]|\d{1,9}[.)])(?:[ \t]|$)/;
const AUTOLINK = /^<[a-zA-Z][a-zA-Z0-9+.-]{1,31}:[^\s<>]*>/;
const SPACE = /\s/;
// Pandoc only forbids a digit after the closer. A letter, `_` or `{` is
// refused too: in Chinese text there is no space before the next variable
// ("$HOME、$PATH", "变量$HOME和$PATH"), and "**$HOME** and **$PATH**" puts a
// `*` there, so the `$` of the second variable would otherwise close the first.
const NOT_AFTER_CLOSER = /[0-9A-Za-z_{]/;

function indentWidth(line: string): number {
  let w = 0;
  for (const ch of line) {
    if (ch === ' ') w += 1;
    else if (ch === '\t') w += 4 - (w % 4);
    else break;
  }
  return w;
}

/** Index of the `$` that closes the one at `open`, or -1. */
function findCloser(s: string, open: number): number {
  const first = s[open + 1];
  if (first === undefined || SPACE.test(first)) return -1;
  for (let j = open + 1; j < s.length; j++) {
    const ch = s[j];
    if (ch === '\\') {
      j++;
      continue;
    }
    if (ch === '`') return -1;
    if (ch === '$') {
      if (s[j + 1] === '$') return -1;
      const before = s[j - 1] ?? '';
      const after = s[j + 1];
      if (SPACE.test(before) || (after !== undefined && NOT_AFTER_CLOSER.test(after))) return -1;
      return j;
    }
  }
  return -1;
}

function fixLine(s: string): string {
  let out = '';
  let i = 0;
  while (i < s.length) {
    const ch = s[i];
    if (ch === '\\') {
      out += s.slice(i, i + 2);
      i += 2;
      continue;
    }
    if (ch === '`') {
      let n = 1;
      while (s[i + n] === '`') n++;
      const fence = '`'.repeat(n);
      const close = s.indexOf(fence, i + n);
      const end = close >= 0 ? close + n : i + n;
      out += s.slice(i, end);
      i = end;
      continue;
    }
    if (ch === '<') {
      const m = AUTOLINK.exec(s.slice(i));
      if (m) {
        out += m[0];
        i += m[0].length;
        continue;
      }
    }
    if (ch === '$') {
      if (s[i + 1] === '$') {
        const close = s.indexOf('$$', i + 2);
        const end = close >= 0 ? close + 2 : i + 2;
        out += s.slice(i, end);
        i = end;
        continue;
      }
      const close = findCloser(s, i);
      if (close >= 0) {
        out += s.slice(i, close + 1);
        i = close + 1;
        continue;
      }
      out += '\\$';
      i += 1;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

export function escapeNonMathDollars(markdown: string): string {
  if (!markdown.includes('$')) return markdown;
  const lines = markdown.split('\n');
  let fence: string | null = null;
  let displayMath = false;
  let indentedCode = false;
  let prevBlank = true;
  let inList = false;

  for (let k = 0; k < lines.length; k++) {
    const line = lines[k] ?? '';
    const trimmed = line.trim();

    if (fence) {
      if (trimmed.startsWith(fence) && trimmed.slice(fence.length).trim() === '') fence = null;
      continue;
    }
    const fenceMatch = FENCE.exec(line);
    if (fenceMatch) {
      fence = fenceMatch[1] ?? '```';
      prevBlank = false;
      indentedCode = false;
      continue;
    }
    if (displayMath) {
      if (trimmed.includes('$$')) displayMath = false;
      continue;
    }
    if (trimmed === '') {
      prevBlank = true;
      continue;
    }

    const indent = indentWidth(line);
    if (indent >= 4 && !inList && (prevBlank || indentedCode)) {
      indentedCode = true;
      prevBlank = false;
      continue;
    }
    indentedCode = false;
    if (indent < 4) {
      if (LIST_ITEM.test(line)) inList = true;
      else if (prevBlank && indent === 0) inList = false;
    }
    prevBlank = false;

    // A `$$` block opened on its own line (or with text after it) and not
    // closed on the same line runs until the next line holding `$$`.
    if (trimmed.startsWith('$$') && !trimmed.slice(2).includes('$$')) {
      displayMath = true;
      continue;
    }
    if (line.includes('$')) lines[k] = fixLine(line);
  }
  return lines.join('\n');
}
