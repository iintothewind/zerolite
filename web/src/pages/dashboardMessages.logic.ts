import type { MessageSearchKind, MessageSearchSort } from '../types/api.ts';

const SORTS: readonly MessageSearchSort[] = ['relevance', 'newest', 'oldest', 'size'];
const KINDS: readonly MessageSearchKind[] = ['chat', 'tool'];

/** `sort` URL param; anything unknown reads as relevance. */
export function parseMessageSort(raw: string | null): MessageSearchSort {
  return SORTS.find((sort) => sort === raw) ?? 'relevance';
}

/** `kinds` URL param: known kinds in canonical order; none → chat only. */
export function parseMessageKinds(raw: string | null): MessageSearchKind[] {
  const given = (raw ?? '').split(',').map((kind) => kind.trim());
  const kinds = KINDS.filter((kind) => given.includes(kind));
  return kinds.length > 0 ? kinds : ['chat'];
}

/** `kinds` URL param value; the default (chat only) is omitted. */
export function serializeMessageKinds(kinds: readonly MessageSearchKind[]): string {
  return kinds.length === 1 && kinds[0] === 'chat' ? '' : kinds.join(',');
}

/** Comma list of agent aliases: trimmed, non-empty, deduped, order kept. */
export function parseAgentList(raw: string | null): string[] {
  const agents: string[] = [];
  for (const part of (raw ?? '').split(',')) {
    const agent = part.trim();
    if (agent && !agents.includes(agent)) agents.push(agent);
  }
  return agents;
}

export function shortSessionId(id: string): string {
  return id.length > 12 ? `${id.slice(0, 8)}…` : id;
}

/** Snippet split into plain and highlighted (`<b>…</b>`) parts, empties dropped. */
export function snippetParts(snippet: string): { text: string; hit: boolean }[] {
  return snippet
    .split(/<b>(.*?)<\/b>/s)
    .map((text, i) => ({ text, hit: i % 2 === 1 }))
    .filter((part) => part.text !== '');
}
