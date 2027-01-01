import { useGT } from "gt-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { formatCompactTokenCount, telemetryOutputRate } from "../composerTelemetry.logic";
import type { TelemetryJumpTarget, TelemetryTurnTrend } from "../composerTelemetryDialog.logic";
import {
  formatCompactDuration,
  formatSpeedDescription,
  isJumpTargetActionable,
  UNAVAILABLE_DASH,
} from "./telemetryFormat";
import { TELEMETRY_BG_CLASS, TELEMETRY_CSS_VAR, TELEMETRY_TEXT_CLASS } from "./telemetryTokens";

interface TelemetryTurnTrendsChartProps {
  readonly turnTrends: readonly TelemetryTurnTrend[];
  readonly onJumpToTarget?: ((target: TelemetryJumpTarget) => void) | undefined;
}

interface BarSegment {
  readonly id: "cached" | "uncached" | "input" | "output";
  readonly y: number;
  readonly height: number;
  readonly fill: string;
}

interface ChartPoint {
  readonly turn: TelemetryTurnTrend;
  readonly x: number;
  readonly tokens: number;
  readonly segments: readonly BarSegment[];
  readonly cacheY: number | null;
}

const CHART_W = 620;
const CHART_H = 144;
const PAD_L = 44;
const PAD_R = 36;
const PAD_T = 20;
const PAD_B = 22;
const STACK_GAP = 1.5;

function resolveTurnBarParts(turn: TelemetryTurnTrend): readonly {
  readonly id: BarSegment["id"];
  readonly tokens: number;
  readonly fill: string;
}[] {
  const output = turn.outputTokens != null && turn.outputTokens > 0 ? turn.outputTokens : 0;
  const cached = turn.cachedInputTokens;
  const cacheCreation = turn.cacheCreationTokens ?? 0;
  const uncached = turn.uncachedInputTokens;
  if (cached != null && uncached != null && (cached > 0 || cacheCreation > 0 || uncached > 0)) {
    const parts: {
      readonly id: BarSegment["id"];
      readonly tokens: number;
      readonly fill: string;
    }[] = [];
    if (cached > 0) parts.push({ id: "cached", tokens: cached, fill: TELEMETRY_CSS_VAR.cached });
    if (cacheCreation > 0) {
      parts.push({ id: "input", tokens: cacheCreation, fill: TELEMETRY_CSS_VAR.blue });
    }
    if (uncached > 0)
      parts.push({ id: "uncached", tokens: uncached, fill: TELEMETRY_CSS_VAR.uncached });
    if (output > 0) parts.push({ id: "output", tokens: output, fill: TELEMETRY_CSS_VAR.output });
    return parts;
  }
  const input = turn.inputTokens != null && turn.inputTokens > 0 ? turn.inputTokens : 0;
  if (input > 0 || output > 0) {
    const parts: {
      readonly id: BarSegment["id"];
      readonly tokens: number;
      readonly fill: string;
    }[] = [];
    if (input > 0) parts.push({ id: "input", tokens: input, fill: TELEMETRY_CSS_VAR.blue });
    if (output > 0) parts.push({ id: "output", tokens: output, fill: TELEMETRY_CSS_VAR.output });
    return parts;
  }
  const fallback = turn.totalTurnTokens > 0 ? turn.totalTurnTokens : (turn.usedTokens ?? 0);
  return fallback > 0 ? [{ id: "input", tokens: fallback, fill: TELEMETRY_CSS_VAR.blue }] : [];
}

function resolveTurnBarTotal(turn: TelemetryTurnTrend): number {
  return resolveTurnBarParts(turn).reduce((sum, part) => sum + part.tokens, 0);
}

function formatTtftMs(ms: number): string {
  return ms < 1_000 ? `${Math.round(ms)}ms` : `${(ms / 1_000).toFixed(1)}s`;
}

function TrendHoverCard({ point }: { readonly point: ChartPoint }) {
  const gt = useGT();
  const { turn } = point;
  const rate = telemetryOutputRate(turn.outputTokens, turn.outputDurationMs);
  const leftPct = (point.x / CHART_W) * 100;
  const positionStyle =
    leftPct < 55
      ? { left: `${Math.min(60, leftPct + 3).toFixed(1)}%` }
      : { right: `${Math.min(60, 100 - leftPct + 3).toFixed(1)}%` };

  return (
    <div
      data-slot="telemetry-trend-hover-card"
      className="pointer-events-none absolute top-1 z-10 min-w-40 max-w-72 rounded-lg border border-border-strong bg-card/95 px-2.5 py-2 text-2xs tabular-nums shadow-float-pill"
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
      {turn.ttftMs != null || rate !== null ? (
        <div className="mt-1 flex flex-wrap items-center justify-between gap-2 text-text-muted">
          {turn.ttftMs != null ? (
            <span>
              TTFT{" "}
              <span className="font-medium text-text-primary">{formatTtftMs(turn.ttftMs)}</span>
            </span>
          ) : null}
          {rate !== null ? (
            <span className="font-medium text-text-primary">{rate.toFixed(1)} tok/s</span>
          ) : null}
        </div>
      ) : null}
      {rate !== null ? <p className="mt-1 text-text-muted">{formatSpeedDescription(gt)}</p> : null}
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
    const parts = resolveTurnBarParts(turn);
    const tokens = parts.reduce((sum, part) => sum + part.tokens, 0);
    const totalH = Math.max(0, (tokens / maxTokens) * plotH);
    const gapCount = Math.max(0, parts.length - 1);
    const gap =
      gapCount === 0
        ? 0
        : totalH > STACK_GAP * gapCount + parts.length
          ? STACK_GAP
          : Math.min(STACK_GAP, (totalH * 0.25) / gapCount);
    const usableH = Math.max(0, totalH - gap * gapCount);
    const segments: BarSegment[] = [];
    let cursorY = baseY;
    for (let i = 0; i < parts.length; i += 1) {
      const part = parts[i]!;
      const height = tokens > 0 ? (part.tokens / tokens) * usableH : 0;
      const y = cursorY - height;
      if (height > 0) {
        segments.push({ id: part.id, y, height, fill: part.fill });
      }
      cursorY = y - gap;
    }

    const cachePct =
      turn.cacheHitPercent !== null ? Math.min(100, Math.max(0, turn.cacheHitPercent)) : null;

    return {
      turn,
      x,
      tokens,
      segments,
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
                {pt.segments.map((segment) => (
                  <rect
                    key={segment.id}
                    data-bar-segment={segment.id}
                    x={pt.x - barW / 2}
                    y={segment.y}
                    width={barW}
                    height={segment.height}
                    rx={1.5}
                    fill={segment.fill}
                    fillOpacity={barOpacity}
                  />
                ))}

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
