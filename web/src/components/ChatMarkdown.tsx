import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import rehypeHighlight from 'rehype-highlight';
import rehypeKatex from 'rehype-katex';
import remarkGfm from 'remark-gfm';
import remarkMath from 'remark-math';
import 'katex/dist/katex.min.css';
import ChatImage from '@/components/ChatImage';
import MermaidBlock from '@/components/MermaidBlock';
import { chatHighlightAliases, chatHighlightLanguages, chatHighlightPlainText } from '@/lib/chatHighlight';
import remarkNoHtml from '@/lib/remarkNoHtml';

// Open chat links in a new tab so navigation never replaces the live chat
// page. In-page anchors (e.g. GFM footnote refs) keep default navigation.
function ChatLink({ node: _node, href, ...props }: React.AnchorHTMLAttributes<HTMLAnchorElement> & { node?: unknown }) {
  return href?.startsWith('#') ? (
    <a {...props} href={href} />
  ) : (
    <a {...props} href={href} target="_blank" rel="noopener noreferrer" />
  );
}

function textOf(node: ReactNode): string {
  if (typeof node === 'string') return node;
  if (Array.isArray(node)) return node.map(textOf).join('');
  if (isValidElement(node)) return textOf((node.props as { children?: ReactNode }).children);
  return '';
}

/** A fenced block is `<pre><code class="language-x">`; pick out mermaid ones. */
function ChatPre({ node: _node, children, ...props }: React.HTMLAttributes<HTMLPreElement> & { node?: unknown }) {
  const only = Children.toArray(children)[0] as ReactElement<{ className?: string; children?: ReactNode }> | undefined;
  if (isValidElement(only) && /\blanguage-mermaid\b/.test(only.props.className ?? '')) {
    return <MermaidBlock source={textOf(only.props.children).replace(/\n$/, '')} />;
  }
  return <pre {...props}>{children}</pre>;
}

export const chatMarkdownComponents: Components = {
  a: ChatLink,
  img: ChatImage,
  pre: ChatPre,
};

const remarkPlugins = [remarkNoHtml, remarkGfm, remarkMath];
const rehypePlugins: React.ComponentProps<typeof ReactMarkdown>['rehypePlugins'] = [
  // `throwOnError: false` shows a bad or half-streamed formula as its source.
  [rehypeKatex, { throwOnError: false, strict: 'ignore' }],
  [
    rehypeHighlight,
    {
      languages: chatHighlightLanguages,
      aliases: chatHighlightAliases,
      plainText: chatHighlightPlainText,
      detect: false,
    },
  ],
];

/**
 * The one markdown renderer for chat text: the answer bubble and the
 * tool-call steps both use it, so links, images, code, math and diagrams
 * behave the same everywhere.
 */
export default function ChatMarkdown({ children }: { children: string }) {
  return (
    <ReactMarkdown remarkPlugins={remarkPlugins} rehypePlugins={rehypePlugins} components={chatMarkdownComponents}>
      {children}
    </ReactMarkdown>
  );
}
