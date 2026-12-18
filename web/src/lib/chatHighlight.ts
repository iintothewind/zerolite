import { common } from 'lowlight';
import dockerfile from 'highlight.js/lib/languages/dockerfile';
import nginx from 'highlight.js/lib/languages/nginx';
import powershell from 'highlight.js/lib/languages/powershell';
import properties from 'highlight.js/lib/languages/properties';
import scala from 'highlight.js/lib/languages/scala';

/**
 * Languages the chat highlights. lowlight's `common` set already has bash,
 * python, javascript, typescript, rust, java, c, c++, json, toml, yaml, ini,
 * sql, go, kotlin, markdown, diff and xml/html; scala, dockerfile and a few
 * infra formats are added on top.
 */
export const chatHighlightLanguages = { ...common, dockerfile, nginx, powershell, properties, scala };

/** Fence names models commonly write that highlight.js does not know. */
export const chatHighlightAliases = {
  bash: ['sh', 'shell', 'zsh', 'console'],
  dockerfile: ['docker'],
  ini: ['conf', 'cfg'],
  javascript: ['node'],
  properties: ['props'],
  rust: ['rs'],
  yaml: ['yml'],
};

/** Fences that are shown as plain text on purpose. */
export const chatHighlightPlainText = ['txt', 'text', 'plain', 'plaintext', 'log', 'mermaid'];
