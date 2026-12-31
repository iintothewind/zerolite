// Color bands for the composer meters. Canonical rule: `docs/design/webui.md`
// → "Composer meter colors". Callers pass the number as displayed (rounded),
// so a reading never shows one band's number in another band's color.

export type MeterBand = 'coral' | 'amber' | 'mint' | 'sky' | 'neon';

/** Decode speed in tok/s: faster is better, `neon` from 100 up. */
export function rateBand(rate: number): MeterBand {
  if (rate < 10) return 'coral';
  if (rate < 30) return 'amber';
  if (rate < 50) return 'mint';
  if (rate < 100) return 'sky';
  return 'neon';
}

/** Cache hit in percent: the rate thresholds, capped at `sky`. */
export function cacheHitBand(percent: number): MeterBand {
  return percent >= 100 ? 'sky' : rateBand(percent);
}

/** Context occupancy in percent: fuller is worse. */
export function contextBand(percent: number): MeterBand {
  if (percent < 30) return 'mint';
  if (percent < 60) return 'sky';
  if (percent < 80) return 'amber';
  return 'coral';
}

/** The theme variable for a band (`index.css`, one set per scheme). */
export function meterColor(band: MeterBand): string {
  return `var(--pc-meter-${band})`;
}
