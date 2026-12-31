import { Fragment } from 'react';
import { t } from '@/lib/i18n';
import {
  cacheHitRatio,
  formatRate,
  type LiveStats,
} from '@/lib/sessionStats.logic';
import { cacheHitBand, meterColor, rateBand } from '@/lib/meterBands.logic';

interface SessionStatsRowProps {
  stats: LiveStats;
  compact?: boolean;
}

interface Segment {
  /** Uncolored lead-in, e.g. `cache hit `. */
  label?: string;
  text: string;
  /** Band color of a reading; absent for plain counts. */
  color?: string;
  /** Tooltip flag for a reading the provider never billed (`est`). */
  title?: string;
  /** Terminal readings stay on screen, dimmed, until the next turn replaces them. */
  faint?: boolean;
}

/** Renders `N turns · M steps · cache hit …% · X tok/s`. The rate segment is
 *  the live meter reading (`TokenRateMeter`); it is omitted while the meter
 *  has no evidence, never a `0 tok/s` placeholder. Canonical rules:
 *  `docs/design/webui.md` → "Composer stats semantics" and "Composer meter
 *  colors". */
export default function SessionStatsRow({ stats, compact = false }: SessionStatsRowProps) {
  const segments: Segment[] = [
    {
      text: `${t('agent.stats.turns').replace('{count}', String(stats.turns))} ${t('agent.stats.steps').replace('{count}', String(stats.steps))}`,
    },
  ];
  const cachePercent = Math.round(cacheHitRatio(stats) * 100);
  // The template ends in the reading; only the reading is colored.
  const [cacheLabel = '', cacheUnit = ''] = t('agent.stats.cache_hit').split('{percent}');
  segments.push({
    label: cacheLabel,
    text: `${cachePercent}${cacheUnit}`,
    // Before any usage arrives 0% is not a bad reading, just no reading.
    color: stats.input > 0 ? meterColor(cacheHitBand(cachePercent)) : undefined,
  });
  if (stats.rate !== null) {
    const rate = formatRate(stats.rate);
    segments.push({
      text: t('agent.stats.rate').replace('{rate}', rate),
      color: meterColor(rateBand(Number(rate))),
      title: stats.rateBilled ? undefined : t('agent.stats.rate_est'),
      faint: stats.rateMuted,
    });
  }

  return (
    <div
      className={compact
        ? 'min-w-0 overflow-hidden text-[11px] font-mono leading-none'
        : 'flex min-w-0 flex-1 items-center text-[11px] font-mono'}
      style={{ color: 'var(--pc-text-muted)' }}
    >
      <span className="tabular-nums truncate block">
        {segments.map((segment, i) => (
          <Fragment key={i}>
            {i > 0 ? ' · ' : null}
            {segment.label}
            <span
              className={segment.color ? 'font-semibold' : undefined}
              style={{ color: segment.color, opacity: segment.faint ? 0.6 : undefined }}
              title={segment.title}
            >
              {segment.text}
            </span>
          </Fragment>
        ))}
      </span>
    </div>
  );
}
