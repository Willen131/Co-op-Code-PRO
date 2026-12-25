import { useGT } from "gt-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { formatCompactTokenCount } from "../composerTelemetry.logic";
import type { TelemetryJumpTarget, TelemetryTurnTrend } from "../composerTelemetryDialog.logic";
import { formatCompactDuration, isJumpTargetActionable, UNAVAILABLE_DASH } from "./telemetryFormat";
import { TELEMETRY_BG_CLASS, TELEMETRY_CSS_VAR, TELEMETRY_TEXT_CLASS } from "./telemetryTokens";

interface TelemetryTurnTrendsChartProps {
  readonly turnTrends: readonly TelemetryTurnTrend[];
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}

interface ChartPoint {
  readonly turn: TelemetryTurnTrend;
  readonly x: number;
  readonly tokens: number;
  readonly hasSplit: boolean;
  readonly cachedY: number;
  readonly cachedH: number;
  readonly uncachedY: number;
  readonly uncachedH: number;
  readonly fallbackY: number;
  readonly fallbackH: number;
  readonly cacheY: number | null;
}

const CHART_W = 620;
const CHART_H = 144;
const PAD_L = 44;
const PAD_R = 36;
const PAD_T = 20;
const PAD_B = 22;
const STACK_GAP = 1.5;

function resolveTurnTokens(turn: TelemetryTurnTrend): number {
  if (turn.totalTurnTokens > 0) return turn.totalTurnTokens;
  const io = (turn.inputTokens ?? 0) + (turn.outputTokens ?? 0);
  if (io > 0) return io;
  return turn.usedTokens ?? 0;
}

function resolveTurnBarTotal(turn: TelemetryTurnTrend): number {
  const cached = turn.cachedInputTokens;
  const uncached = turn.uncachedInputTokens;
  if (cached != null && uncached != null && (cached > 0 || uncached > 0)) {
    return cached + uncached;
  }
  return resolveTurnTokens(turn);
}

function TrendHoverCard({ point }: { readonly point: ChartPoint }) {
  const gt = useGT();
  const { turn } = point;
  const leftPct = (point.x / CHART_W) * 100;
  const positionStyle =
    leftPct < 55
      ? { left: `${Math.min(60, leftPct + 3).toFixed(1)}%` }
      : { right: `${Math.min(60, 100 - leftPct + 3).toFixed(1)}%` };

  return (
    <div
      data-slot="telemetry-trend-hover-card"
      className="pointer-events-none absolute top-1 z-10 min-w-40 max-w-56 rounded-lg border border-border-strong bg-card/95 px-2.5 py-2 text-2xs tabular-nums shadow-float-pill"
      style={positionStyle}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="font-medium text-text-primary">
          {gt("Turn {turn}", { turn: turn.turnOrdinal })}
        </span>
        <span className="flex items-center gap-1.5">
          {turn.durationMs !== null && turn.durationMs > 0 ? (
            <span className="text-text-muted">{formatCompactDuration(turn.durationMs)}</span>
          ) : null}
          {turn.compacted ? (
            <span className={cn("font-medium", TELEMETRY_TEXT_CLASS.warning)}>{gt("Compact")}</span>
          ) : null}
          {turn.hasAnomaly ? (
            <span className={cn("font-medium", TELEMETRY_TEXT_CLASS.error)}>{gt("Anomaly")}</span>
          ) : null}
        </span>
      </div>
      <div className="mt-1.5 flex flex-wrap items-center gap-x-2.5 gap-y-1 text-text-muted">
        {turn.cachedInputTokens != null ? (
          <span className="inline-flex items-center gap-1">
            <span
              aria-hidden="true"
              className={cn("size-1.5 rounded-full", TELEMETRY_BG_CLASS.cached)}
            />
            <span>{gt("Cached")}</span>
            <span className="font-medium text-text-primary">
              {formatCompactTokenCount(turn.cachedInputTokens)}
            </span>
          </span>
        ) : null}
        {turn.uncachedInputTokens != null ? (
          <span className="inline-flex items-center gap-1">
            <span
              aria-hidden="true"
              className={cn("size-1.5 rounded-full", TELEMETRY_BG_CLASS.uncached)}
            />
            <span>{gt("Uncached")}</span>
            <span className="font-medium text-text-primary">
              {formatCompactTokenCount(turn.uncachedInputTokens)}
            </span>
          </span>
        ) : null}
        {turn.outputTokens !== null && turn.outputTokens > 0 ? (
          <span className="inline-flex items-center gap-1">
            <span
              aria-hidden="true"
              className={cn("size-1.5 rounded-full", TELEMETRY_BG_CLASS.output)}
            />
            <span>{gt("Output")}</span>
            <span className="font-medium text-text-primary">
              {formatCompactTokenCount(turn.outputTokens)}
            </span>
          </span>
        ) : null}
        {turn.cachedInputTokens == null && turn.uncachedInputTokens == null ? (
          <span className="font-medium text-text-primary">
            {point.tokens > 0 ? formatCompactTokenCount(point.tokens) : UNAVAILABLE_DASH}
          </span>
        ) : null}
      </div>
      <div className="mt-1 flex items-center justify-between gap-2 text-text-muted">
        <span>{gt("Cache hit")}</span>
        <span
          className={cn(
            "font-medium",
            turn.warning ? TELEMETRY_TEXT_CLASS.error : "text-text-primary",
          )}
        >
          {turn.cacheHitPercent !== null
            ? `${Math.round(turn.cacheHitPercent)}%`
            : UNAVAILABLE_DASH}
        </span>
      </div>
    </div>
  );
}

function buildChartPoints(
  turnTrends: readonly TelemetryTurnTrend[],
  maxTokens: number,
  colW: number,
  plotH: number,
): readonly ChartPoint[] {
  const baseY = PAD_T + plotH;
  return turnTrends.map((turn, idx) => {
    const x = PAD_L + (idx + 0.5) * colW;
    const cached = turn.cachedInputTokens;
    const uncached = turn.uncachedInputTokens;
    const hasSplit = cached != null && uncached != null && (cached > 0 || uncached > 0);
    const tokens = hasSplit ? cached + uncached : resolveTurnTokens(turn);
    const totalH = Math.max(0, (tokens / maxTokens) * plotH);

    let cachedH = 0;
    let cachedY = baseY;
    let uncachedH = 0;
    let uncachedY = baseY;
    let fallbackH = 0;
    let fallbackY = baseY;

    if (hasSplit) {
      if (cached > 0 && uncached > 0) {
        const gap = totalH > STACK_GAP + 2 ? STACK_GAP : Math.min(STACK_GAP, totalH * 0.25);
        const usableH = Math.max(0, totalH - gap);
        cachedH = (cached / tokens) * usableH;
        uncachedH = (uncached / tokens) * usableH;
        cachedY = baseY - cachedH;
        uncachedY = cachedY - gap - uncachedH;
      } else if (cached > 0) {
        cachedH = totalH;
        cachedY = baseY - totalH;
      } else {
        uncachedH = totalH;
        uncachedY = baseY - totalH;
      }
    } else {
      fallbackH = totalH;
      fallbackY = baseY - totalH;
    }

    const cachePct =
      turn.cacheHitPercent !== null ? Math.min(100, Math.max(0, turn.cacheHitPercent)) : null;

    return {
      turn,
      x,
      tokens,
      hasSplit,
      cachedY,
      cachedH,
      uncachedY,
      uncachedH,
      fallbackY,
      fallbackH,
      cacheY: cachePct !== null ? PAD_T + plotH * (1 - cachePct / 100) : null,
    };
  });
}

export function TelemetryTurnTrendsChart({
  turnTrends,
  onJumpToTarget,
}: TelemetryTurnTrendsChartProps) {
  const gt = useGT();
  const [hoveredId, setHoveredId] = useState<string | null>(null);

  if (turnTrends.length < 2) return null;

  const plotW = CHART_W - PAD_L - PAD_R;
  const plotH = CHART_H - PAD_T - PAD_B;
  const baseY = PAD_T + plotH;
  const maxTokens = Math.max(1, ...turnTrends.map(resolveTurnBarTotal));
  const colW = plotW / turnTrends.length;
  const barW = Math.max(4, Math.min(20, colW * 0.55));
  const points = buildChartPoints(turnTrends, maxTokens, colW, plotH);

  const lineSegments: string[] = [];
  let currentPath: string[] = [];
  for (const pt of points) {
    if (pt.cacheY !== null) {
      currentPath.push(`${pt.x.toFixed(1)},${pt.cacheY.toFixed(1)}`);
    } else if (currentPath.length > 0) {
      if (currentPath.length >= 2) lineSegments.push(currentPath.join(" "));
      currentPath = [];
    }
  }
  if (currentPath.length >= 2) lineSegments.push(currentPath.join(" "));

  const hoveredPoint =
    hoveredId !== null ? (points.find((pt) => pt.turn.turnId === hoveredId) ?? null) : null;
  const yTicks = [0, 0.5, 1] as const;

  return (
    <section data-slot="telemetry-turn-trends" className="space-y-2 py-4">
      <h3 className="text-xs font-medium text-text-primary">{gt("Turn trends")}</h3>
      <div className="relative" onMouseLeave={() => setHoveredId(null)}>
        {hoveredPoint !== null ? <TrendHoverCard point={hoveredPoint} /> : null}
        <svg
          role="img"
          aria-label={gt("Turn token usage and cache hit rate")}
          viewBox={`0 0 ${CHART_W} ${CHART_H}`}
          className="h-36 w-full select-none overflow-visible"
        >
          {yTicks.map((ratio) => {
            const y = PAD_T + plotH * (1 - ratio);
            return (
              <g key={ratio}>
                <line
                  x1={PAD_L}
                  y1={y}
                  x2={PAD_L + plotW}
                  y2={y}
                  stroke="var(--border-hairline)"
                  strokeWidth={1}
                />
                <text
                  x={PAD_L - 6}
                  y={y + 3}
                  textAnchor="end"
                  fill="var(--text-muted)"
                  fontSize={9}
                >
                  {ratio === 0 ? "0" : formatCompactTokenCount(Math.round(maxTokens * ratio))}
                </text>
                <text
                  x={PAD_L + plotW + 6}
                  y={y + 3}
                  textAnchor="start"
                  fill="var(--text-muted)"
                  fontSize={9}
                >
                  {`${Math.round(ratio * 100)}%`}
                </text>
              </g>
            );
          })}

          {points.map((pt) => {
            const isHovered = hoveredId === pt.turn.turnId;
            const barOpacity = isHovered ? 0.95 : 0.72;
            const canJump =
              onJumpToTarget !== undefined && isJumpTargetActionable(pt.turn.jumpTarget);
            return (
              <g key={pt.turn.turnId}>
                {pt.hasSplit ? (
                  <>
                    {pt.cachedH > 0 ? (
                      <rect
                        x={pt.x - barW / 2}
                        y={pt.cachedY}
                        width={barW}
                        height={pt.cachedH}
                        rx={1.5}
                        fill={TELEMETRY_CSS_VAR.cached}
                        fillOpacity={barOpacity}
                      />
                    ) : null}
                    {pt.uncachedH > 0 ? (
                      <rect
                        x={pt.x - barW / 2}
                        y={pt.uncachedY}
                        width={barW}
                        height={pt.uncachedH}
                        rx={1.5}
                        fill={TELEMETRY_CSS_VAR.uncached}
                        fillOpacity={barOpacity}
                      />
                    ) : null}
                  </>
                ) : pt.fallbackH > 0 ? (
                  <rect
                    x={pt.x - barW / 2}
                    y={pt.fallbackY}
                    width={barW}
                    height={pt.fallbackH}
                    rx={1.5}
                    fill={TELEMETRY_CSS_VAR.blue}
                    fillOpacity={barOpacity}
                  />
                ) : null}

                {pt.turn.compacted ? (
                  <g pointerEvents="none">
                    <line
                      x1={pt.x}
                      y1={PAD_T}
                      x2={pt.x}
                      y2={baseY}
                      stroke={TELEMETRY_CSS_VAR.warning}
                      strokeWidth={1.2}
                      strokeDasharray="3 2"
                    />
                    <g transform={`translate(${pt.x}, ${PAD_T - 9})`}>
                      <path
                        d="M-5 -2.5 L-2 0 L-5 2.5 M5 -2.5 L2 0 L5 2.5 M0 -3.5 L0 3.5"
                        fill="none"
                        stroke={TELEMETRY_CSS_VAR.warning}
                        strokeWidth={1.25}
                        strokeLinecap="round"
                        strokeLinejoin="round"
                      />
                    </g>
                  </g>
                ) : null}

                {pt.turn.hasAnomaly ? (
                  <circle
                    cx={pt.x}
                    cy={baseY + 9}
                    r={2.5}
                    fill={TELEMETRY_CSS_VAR.error}
                    pointerEvents="none"
                  />
                ) : null}

                <rect
                  x={pt.x - colW / 2 + 1}
                  y={PAD_T + 1}
                  width={Math.max(1, colW - 2)}
                  height={Math.max(1, plotH - 2)}
                  rx={3}
                  fill="transparent"
                  role={canJump ? "button" : undefined}
                  tabIndex={canJump ? 0 : undefined}
                  aria-label={gt("Turn {turn}", { turn: pt.turn.turnOrdinal })}
                  className={
                    canJump
                      ? "cursor-pointer outline-none focus-visible:fill-text-muted/10 focus-visible:stroke-ring focus-visible:stroke-2"
                      : undefined
                  }
                  onMouseEnter={() => setHoveredId(pt.turn.turnId)}
                  onFocus={() => setHoveredId(pt.turn.turnId)}
                  onBlur={() => setHoveredId((prev) => (prev === pt.turn.turnId ? null : prev))}
                  onClick={canJump ? () => onJumpToTarget(pt.turn.jumpTarget) : undefined}
                  onKeyDown={
                    canJump
                      ? (event) => {
                          if (event.key === "Enter" || event.key === " ") {
                            event.preventDefault();
                            onJumpToTarget(pt.turn.jumpTarget);
                          }
                        }
                      : undefined
                  }
                />
              </g>
            );
          })}

          {lineSegments.map((pts) => (
            <polyline
              key={pts}
              points={pts}
              fill="none"
              stroke={TELEMETRY_CSS_VAR.cached}
              strokeWidth={1.75}
              strokeLinejoin="round"
              strokeLinecap="round"
              pointerEvents="none"
            />
          ))}

          {points.map((pt) => {
            if (pt.cacheY === null && !pt.turn.warning) return null;
            const cy = pt.cacheY ?? PAD_T + plotH * 0.5;
            if (pt.turn.warning) {
              return (
                <circle
                  key={`warn-${pt.turn.turnId}`}
                  cx={pt.x}
                  cy={cy}
                  r={3.5}
                  fill={TELEMETRY_CSS_VAR.error}
                  pointerEvents="none"
                />
              );
            }
            const isHovered = hoveredId === pt.turn.turnId;
            return (
              <circle
                key={`dot-${pt.turn.turnId}`}
                cx={pt.x}
                cy={cy}
                r={isHovered ? 3 : 2}
                fill={TELEMETRY_CSS_VAR.cached}
                pointerEvents="none"
              />
            );
          })}
        </svg>
      </div>
    </section>
  );
}
