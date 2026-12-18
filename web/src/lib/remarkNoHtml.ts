import type { Processor } from 'unified';

/**
 * remark plugin: never parse raw HTML.
 *
 * Chat text is model output, not HTML. CommonMark treats a line-leading
 * `<pre>`, `<script>`, `<style>` or `<textarea>` as an HTML block that runs to
 * its closing tag, or to the end of the message when there is none, and
 * react-markdown then prints the whole block as literal text, so everything
 * after the tag stops being rendered as markdown. Other line-leading tags
 * (`<div>`, `<a ...>`) do the same up to the next blank line.
 *
 * Disabling the `htmlFlow` and `htmlText` constructs makes `<tag>` ordinary
 * text, escaped on output. Autolinks (`<https://x>`) are a separate construct
 * and keep working.
 */
export default function remarkNoHtml(this: Processor): void {
  const data = this.data() as { micromarkExtensions?: unknown[] };
  (data.micromarkExtensions ??= []).push({ disable: { null: ['htmlFlow', 'htmlText'] } });
}
