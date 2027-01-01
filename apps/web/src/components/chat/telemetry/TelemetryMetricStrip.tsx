import { useGT } from "gt-react";
import { ClockIcon, DatabaseIcon, GaugeIcon, RepeatIcon, ZapIcon } from "lucide-react";
import type { ReactNode } from "react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../../ui/tooltip";
import { formatCompactTokenCount, type ComposerTelemetryModel } from "../composerTelemetry.logic";
import type { ComposerTelemetryDialogViewModel } from "../composerTelemetryDialog.logic";
import { RingGauge } from "./TelemetryRingGauge";
import { Sparkline } from "./TelemetrySparkline";
import { StackedBar } from "./TelemetryStackedBar";
import {
  formatCompactDuration,
  formatOtherTimeDescription,
  formatScopeDescription,
  formatSpeedDescription,
  formatTtftDescription,
  UNAVAILABLE_DASH,
} from "./telemetryFormat";
import {
  getCacheHitThresholdTone,
  getContextThresholdTone,
  TELEMETRY_BG_CLASS,
  TELEMETRY_TEXT_CLASS,
  TELEMETRY_TIMING_CATEGORY,
} from "./telemetryTokens";

interface TelemetryMetricStripProps {
  readonly viewModel: ComposerTelemetryDialogViewModel;
  readonly model: ComposerTelemetryModel;
}

function formatTooltipDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return UNAVAILABLE_DASH;
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const totalSeconds = Math.round(ms / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}h${String(minutes).padStart(2, "0")}m${String(seconds).padStart(2, "0")}s`;
  }
  if (minutes > 0) {
    return `${minutes}m${String(seconds).padStart(2, "0")}s`;
  }
  return `${seconds}s`;
}

interface MetricTileProps {
  readonly icon: ReactNode;
  readonly label: string;
  readonly tooltip: ReactNode | null;
  readonly children: ReactNode;
}

function MetricTile({ icon, label, tooltip, children }: MetricTileProps) {
  const inner = (
    <>
      <div className="flex items-center gap-1 text-2xs text-text-muted">
        {icon}
        <span className="truncate">{label}</span>
      </div>
      {children}
    </>
  );
  const tileClass =
    "flex min-w-0 flex-col justify-between gap-1.5 rounded-lg bg-telemetry-tile px-2.5 py-2";
  if (tooltip === null) {
    return <div className={tileClass}>{inner}</div>;
  }
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <div
            tabIndex={0}
            className={cn(
              tileClass,
              "cursor-default focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60",
            )}
          />
        }
      >
        {inner}
      </TooltipTrigger>
      <TooltipPopup side="bottom">
        <div className="text-2xs tabular-nums">{tooltip}</div>
      </TooltipPopup>
    </Tooltip>
  );
}

export function TelemetryMetricStrip({ viewModel, model }: TelemetryMetricStripProps) {
  const gt = useGT();
  const { metricStrip, context, header } = viewModel;

  const turnsTooltip = formatScopeDescription(header, gt);

  const contextPercent = metricStrip.isCompactedPending ? null : metricStrip.contextPercent;
  const contextTone = getContextThresholdTone(contextPercent);
  const contextValue =
    contextPercent !== null && Number.isFinite(contextPercent)
      ? `${context.estimated ? "≈" : ""}${Math.round(contextPercent)}%`
      : UNAVAILABLE_DASH;
  const contextTooltip =
    context.hasWindow && context.usedTokens !== null
      ? context.description.summaryTooltip
      : context.isCompactedPending
        ? context.description.pendingLimitCaption !== null
          ? `${gt("Context usage updates after the next reply.")} · ${context.description.pendingLimitCaption}`
          : gt("Context usage updates after the next reply.")
        : context.hasUsedOnly && context.usedTokens !== null
          ? `${context.estimated ? "≈" : ""}${formatCompactTokenCount(context.usedTokens)} · ${gt("Context window size unavailable")}`
          : gt("Context window size unavailable");

  const cachePercent = metricStrip.cacheHitRatePercent ?? null;
  const cacheTone = getCacheHitThresholdTone(cachePercent);
  const cacheValue = metricStrip.cacheHitRateLabel ?? UNAVAILABLE_DASH;
  const cacheTooltip =
    model.totalInputTokens > 0
      ? gt("{cached} cached / {total} input tokens", {
          cached: model.totalCachedInputTokens.toLocaleString(),
          total: model.totalInputTokens.toLocaleString(),
        })
      : null;

  const recentSpeedSeries = metricStrip.recentSpeedSeries ?? [];
  const ttftMs = metricStrip.averageTtftMs ?? metricStrip.latestTtftMs ?? null;
  const ttftLabel = ttftMs !== null ? `TTFT ${formatTooltipDuration(ttftMs)}` : null;
  const speedTooltip = (
    <div className="flex flex-col gap-1">
      {model.outputDurationSecondsLabel !== null ? (
        <span>
          {gt("{tokens} output tokens over {duration}", {
            tokens: model.timedOutputTokens.toLocaleString(),
            duration: model.outputDurationSecondsLabel,
          })}
        </span>
      ) : null}
      <span className="text-text-muted">{formatSpeedDescription(gt)}</span>
      {ttftLabel !== null ? (
        <>
          <span>{ttftLabel}</span>
          <span className="text-text-muted">{formatTtftDescription(gt)}</span>
        </>
      ) : null}
    </div>
  );

  const timingLabels = {
    model: gt("Model"),
    tool: gt("Tools"),
    approval: gt("Approvals & subagents"),
    other: gt("Other"),
  } as const;
  const timingSegments = metricStrip.timingSegments ?? [];
  const durationSegments = timingSegments.map((segment) => ({
    id: segment.id,
    percent: segment.percent,
    colorToken: TELEMETRY_TIMING_CATEGORY[segment.id],
  }));
  const hasTimingBreakdown = timingSegments.some((segment) => segment.durationMs > 0);
  const durationTooltip = hasTimingBreakdown ? (
    <div className="flex flex-col gap-0.5">
      {timingSegments.map((segment) => (
        <div key={segment.id} className="flex items-center justify-between gap-3">
          <span className="inline-flex items-center gap-1.5">
            <span
              aria-hidden="true"
              className={cn(
                "size-1.5 shrink-0 rounded-full",
                TELEMETRY_BG_CLASS[TELEMETRY_TIMING_CATEGORY[segment.id]],
              )}
            />
            <span>{timingLabels[segment.id]}</span>
          </span>
          <span>{formatTooltipDuration(segment.durationMs)}</span>
        </div>
      ))}
      {timingSegments.some((segment) => segment.id === "other") ? (
        <span className="text-text-muted">{formatOtherTimeDescription(gt)}</span>
      ) : null}
    </div>
  ) : null;

  return (
    <div
      data-slot="telemetry-metric-strip"
      className="grid grid-cols-5 gap-2 px-6 py-2.5 max-sm:grid-cols-2 max-sm:px-4"
    >
      <MetricTile
        icon={<RepeatIcon aria-hidden="true" className="size-3 shrink-0" />}
        label={gt("Turns")}
        tooltip={turnsTooltip}
      >
        <div className="flex flex-col gap-0.5 tabular-nums">
          <span className="text-base font-semibold leading-none text-text-primary">
            {metricStrip.turnCount}
          </span>
          <span className="truncate text-2xs leading-tight text-text-muted">
            {gt("{count} steps", { count: metricStrip.stepCount })}
          </span>
        </div>
      </MetricTile>

      <MetricTile
        icon={<GaugeIcon aria-hidden="true" className="size-3 shrink-0" />}
        label={gt("Context")}
        tooltip={contextTooltip}
      >
        <div className="flex items-center gap-2">
          <RingGauge
            variant="full"
            size={28}
            strokeWidth={3}
            value={contextPercent}
            tone={contextTone}
            ariaLabel={gt("Context")}
          />
          <span
            className={cn(
              "truncate text-base font-semibold leading-none tabular-nums",
              TELEMETRY_TEXT_CLASS[contextTone],
            )}
          >
            {contextValue}
          </span>
        </div>
      </MetricTile>

      <MetricTile
        icon={<DatabaseIcon aria-hidden="true" className="size-3 shrink-0" />}
        label={gt("Cache")}
        tooltip={cacheTooltip}
      >
        <div className="flex items-center gap-2">
          <RingGauge
            variant="full"
            size={28}
            strokeWidth={3}
            value={cachePercent}
            tone={cacheTone}
            ariaLabel={gt("Cache")}
          />
          <span
            className={cn(
              "truncate text-base font-semibold leading-none tabular-nums",
              TELEMETRY_TEXT_CLASS[cacheTone],
            )}
          >
            {cacheValue}
          </span>
        </div>
      </MetricTile>

      <MetricTile
        icon={<ZapIcon aria-hidden="true" className="size-3 shrink-0" />}
        label={gt("Speed")}
        tooltip={speedTooltip}
      >
        <div className="flex flex-col gap-1">
          <div className="flex items-baseline gap-1 tabular-nums">
            <span className="truncate text-base font-semibold leading-none text-text-primary">
              {metricStrip.tokensPerSecondLabel ?? UNAVAILABLE_DASH}
            </span>
            {metricStrip.tokensPerSecondLabel !== null ? (
              <span className="shrink-0 text-2xs text-text-muted">t/s</span>
            ) : null}
          </div>
          <Sparkline
            points={recentSpeedSeries}
            width={56}
            height={16}
            colorToken="blue"
            ariaLabel={gt("Speed")}
          />
        </div>
      </MetricTile>

      <MetricTile
        icon={<ClockIcon aria-hidden="true" className="size-3 shrink-0" />}
        label={gt("Duration")}
        tooltip={durationTooltip}
      >
        <div className="flex flex-col gap-1.5">
          <span className="truncate text-base font-semibold leading-none tabular-nums text-text-primary">
            {formatCompactDuration(metricStrip.totalDurationMs)}
          </span>
          <StackedBar variant="thin" segments={durationSegments} ariaLabel={gt("Duration")} />
        </div>
      </MetricTile>
    </div>
  );
}
