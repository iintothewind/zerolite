export const CONTEXT_BAR_WIDTH = 16;

export interface ContextBarState {
  used: number;
  denominator: number;
  percent: number;
  /** Number of filled cells in a {@link CONTEXT_BAR_WIDTH}-cell bar. */
  filled: number;
  trimMarkerIndex: number | null;
}

/**
 * Build the provider-route-aware state shared by the context meter UI.
 *
 * The denominator is the **effective context window** — the model's capacity
 * clamped by `[context].request_token_ceiling`. The trim budget (the token
 * count at which a trim engages, and the size it retains to) is NOT a limit:
 * it only marks where trimming starts, so it is drawn as a marker inside the
 * bar.
 */
export function resolveContextBarState(
  contextEffectiveWindow: number | null,
  contextTrimBudgetTokens: number | null,
  contextInputTokens: number | null,
  barWidth = CONTEXT_BAR_WIDTH,
): ContextBarState | null {
  const denominator = contextEffectiveWindow;
  if (!denominator || denominator <= 0 || barWidth <= 0) return null;

  const used = contextInputTokens ?? 0;
  const percent = Math.min((used / denominator) * 100, 100);
  const filled = Math.round((percent / 100) * barWidth);
  let trimMarkerIndex: number | null = null;
  if (
    denominator &&
    contextTrimBudgetTokens !== null &&
    contextTrimBudgetTokens > 0 &&
    contextTrimBudgetTokens < denominator
  ) {
    trimMarkerIndex = Math.min(
      Math.round((contextTrimBudgetTokens / denominator) * barWidth),
      barWidth - 1,
    );
  }

  return { used, denominator, percent, filled, trimMarkerIndex };
}
