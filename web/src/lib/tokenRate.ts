/**
 * The composer's instantaneous decode-speed meter.
 *
 * While text streams, the reading is the speed over a trailing window of
 * streamed arrivals. Silence (prefill, tool execution, stalls) adds no
 * samples, so the reading holds instead of decaying. When a request's
 * `usage` frame arrives, the reading becomes that request's billed decode
 * speed: `output_tokens ÷ (usage arrival − first streamed token)`.
 */

const WINDOW_MS = 3_000; // trailing window of streamed arrivals
const MIN_SPAN_MS = 1_000; // evidence gate: arrival span needed for a reading

export class TokenRateMeter {
  readonly #count: (text: string) => number;
  /** Arrivals in the current request, oldest first, trimmed to the window. */
  #samples: { t: number; tokens: number }[] = [];
  /** Time of the first non-empty push in the current request. */
  #firstAt: number | null = null;
  /** A request span is open. */
  #open = false;
  /** Set by `end`, cleared by `begin`/`reset`: text pushed between a request's
   *  end and the next request's begin is post-hoc (already billed, no arrival
   *  timing) and is ignored. */
  #closed = false;
  #reading: number | null = null;
  #billed = false;

  constructor(count: (text: string) => number) {
    this.#count = count;
  }

  /** Opens a request span. The reading holds across spans within a turn. */
  begin(_nowMs: number = Date.now()): void {
    this.#open = true;
    this.#closed = false;
    this.#samples = [];
    this.#firstAt = null;
  }

  push(text: string, nowMs: number = Date.now()): void {
    if (text.length === 0 || this.#closed) return;
    if (!this.#open) this.begin(nowMs);
    const tokens = this.#count(text);
    if (this.#firstAt === null) this.#firstAt = nowMs;
    const samples = this.#samples;
    samples.push({ t: nowMs, tokens });
    let drop = 0;
    while (samples[drop]!.t < nowMs - WINDOW_MS) drop++;
    if (drop > 0) samples.splice(0, drop);
    const span = nowMs - samples[0]!.t;
    if (samples.length < 2 || span < MIN_SPAN_MS) return;
    // The first sample's tokens were generated before the window opened; this
    // also neutralizes a provider's large first buffered chunk.
    let sum = 0;
    for (let i = 1; i < samples.length; i++) sum += samples[i]!.tokens;
    this.#reading = (sum * 1000) / span;
    this.#billed = false;
  }

  /** Closes the request span. A finite positive `outputTokens` with ≥1s since
   *  the first streamed token bills the request's decode speed; otherwise the
   *  previous reading holds. */
  end(outputTokens: number | undefined, nowMs: number = Date.now()): void {
    if (!this.#open) return;
    if (
      outputTokens !== undefined &&
      Number.isFinite(outputTokens) &&
      outputTokens > 0 &&
      this.#firstAt !== null &&
      nowMs - this.#firstAt >= MIN_SPAN_MS
    ) {
      this.#reading = (outputTokens * 1000) / (nowMs - this.#firstAt);
      this.#billed = true;
    }
    this.#open = false;
    this.#closed = true;
    this.#samples = [];
    this.#firstAt = null;
  }

  reset(): void {
    this.#samples = [];
    this.#firstAt = null;
    this.#open = false;
    this.#closed = false;
    this.#reading = null;
    this.#billed = false;
  }

  rate(): number | null {
    return this.#reading;
  }

  /** True when the current reading came from a `usage` frame. */
  get billed(): boolean {
    return this.#billed;
  }
}

export function estimateTokens(text: string): number {
  if (!text) return 0;
  let tokens = 0;
  let nonWs = 0;
  let ws = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    const cjk =
      (code >= 0x4e00 && code <= 0x9fff) ||
      (code >= 0x3040 && code <= 0x30ff) ||
      (code >= 0xff00 && code <= 0xffef) ||
      (code >= 0x3400 && code <= 0x4dbf);
    if (/\s/.test(text[i]!)) {
      ws += 1;
    } else if (cjk) {
      tokens += 1.2;
    } else {
      nonWs += 1;
    }
  }
  tokens += nonWs / 4;
  // Whitespace feeds the ratio like any other character: a quarter token.
  tokens += ws / 4;
  return tokens;
}
